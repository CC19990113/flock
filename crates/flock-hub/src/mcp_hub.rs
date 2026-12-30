use crate::process_logs::{process, stderr_summary};
use crate::stdio_cmd::resolve_stdio_command;
use chrono::Utc;
use flock_assets::{
    AssetPaths, CachedMcpServerTools, CachedMcpTool, ManagedMcpServer, McpCacheFile,
    McpServerRuntimeState, McpTransport, load_mcp_cache, load_mcp_library, save_mcp_cache,
};
use flock_core::{FlockError, Result};
use flock_store::{Diagnostic, LogLevel, record_diagnostic};
use futures_util::future::join_all;
use reqwest::header::{ACCEPT, CONTENT_TYPE, HeaderMap, HeaderName, HeaderValue};
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet, VecDeque};
use std::process::Stdio;
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::{Arc, Mutex as StdMutex};
use std::time::{Duration, Instant};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdin, Command};
use tokio::sync::{Mutex, RwLock, oneshot};

const MCP_PROTOCOL_VERSION: &str = "2024-11-05";

pub(crate) const SSE_HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(15);
const MAX_TOOL_PAGES: usize = 256;

type PendingRequests = Arc<StdMutex<HashMap<i64, oneshot::Sender<Value>>>>;

// The map is never locked across an await. Drop also runs on cancellation
// during a write, POST or response wait.
struct PendingRequest<'a> {
    map: &'a PendingRequests,
    id: i64,
}

impl<'a> PendingRequest<'a> {
    fn register(map: &'a PendingRequests, id: i64) -> (Self, oneshot::Receiver<Value>) {
        let (tx, rx) = oneshot::channel();
        map.lock().unwrap_or_else(|e| e.into_inner()).insert(id, tx);
        (Self { map, id }, rx)
    }
}

impl Drop for PendingRequest<'_> {
    fn drop(&mut self) {
        self.map
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&self.id);
    }
}

fn deliver_response(pending: &PendingRequests, value: Value) {
    if let Some(id) = value.get("id").and_then(Value::as_i64)
        && let Some(tx) = pending
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&id)
    {
        let _ = tx.send(value);
    }
}

// A bare JoinHandle detaches its reader on handshake failure or cancellation.
struct SseReader(tokio::task::JoinHandle<()>);

impl Drop for SseReader {
    fn drop(&mut self) {
        self.0.abort();
    }
}

enum ClientBackend {
    Stdio {
        stdin: ChildStdin,
        child: Box<Child>,
        pending: PendingRequests,
        stderr_tail: Arc<Mutex<VecDeque<String>>>,
        _reader_task: tokio::task::JoinHandle<()>,
        _stderr_task: tokio::task::JoinHandle<()>,
    },
    Http {
        url: String,
        headers: HeaderMap,
        session_id: Option<String>,
        http: reqwest::Client,
    },
    Sse {
        post_url: String,
        headers: HeaderMap,
        http: reqwest::Client,
        pending: PendingRequests,
        reader: SseReader,
    },
}

struct LiveMcpConnection {
    backend: ClientBackend,
    next_id: AtomicI64,
    last_used: Instant,
    keep_alive: bool,
    idle_timeout: Duration,
}

impl LiveMcpConnection {
    async fn request(
        &mut self,
        method: &str,
        params: Option<Value>,
        timeout: Duration,
    ) -> Result<Value> {
        self.last_used = Instant::now();
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let mut payload = json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": method,
        });
        if let Some(p) = params {
            payload["params"] = p;
        }

        match &mut self.backend {
            ClientBackend::Stdio {
                stdin,
                child,
                pending,
                stderr_tail,
                ..
            } => {
                let (_pending, rx) = PendingRequest::register(pending, id);
                let mut line = serde_json::to_string(&payload)?;
                line.push('\n');
                let exchange = async {
                    stdin.write_all(line.as_bytes()).await.map_err(|e| {
                        FlockError::Internal(format!("failed writing to MCP stdio stdin: {e}"))
                    })?;
                    stdin.flush().await?;
                    Ok::<_, FlockError>(rx.await)
                };
                let resp = match tokio::time::timeout(timeout, exchange).await {
                    Ok(Ok(Ok(val))) => val,
                    Ok(Err(err)) => return Err(err),
                    Ok(Ok(Err(_))) => {
                        if let Some(pid) = child.id() {
                            if let Ok(Some(status)) = child.try_wait() {
                                record_diagnostic(Diagnostic::exited("mcp", pid, status));
                            } else {
                                process("mcp", pid, LogLevel::Error, "protocol closed before reply");
                            }
                        }
                        let tail = stderr_tail.lock().await;
                        let stderr_msg: Vec<String> = tail.iter().cloned().collect();
                        return Err(FlockError::Internal(format!(
                            "MCP stdio process closed before replying ({})",
                            if stderr_msg.is_empty() {
                                "no stderr".to_string()
                            } else {
                                stderr_msg.join(" | ")
                            }
                        )));
                    }
                    Err(_) => {
                        return Err(FlockError::Internal(format!(
                            "MCP request `{method}` timed out after {}s",
                            timeout.as_secs()
                        )));
                    }
                };
                extract_jsonrpc_result(resp, id)
            }
            ClientBackend::Http {
                url,
                headers,
                session_id,
                http,
            } => {
                let mut req = http
                    .post(url.as_str())
                    .headers(headers.clone())
                    .header(ACCEPT, "application/json, text/event-stream")
                    .header(CONTENT_TYPE, "application/json")
                    .timeout(timeout)
                    .json(&payload);
                if let Some(sid) = session_id.as_ref() {
                    req = req.header("mcp-session-id", sid.as_str());
                }
                let resp = req.send().await.map_err(|e| {
                    FlockError::Internal(format!("MCP HTTP request `{method}` failed: {e}"))
                })?;
                if let Some(sid) = resp
                    .headers()
                    .get("mcp-session-id")
                    .and_then(|v| v.to_str().ok())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    *session_id = Some(sid.to_string());
                }
                if !resp.status().is_success() {
                    let status = resp.status();
                    let body = resp.text().await.unwrap_or_default();
                    return Err(FlockError::Internal(format!(
                        "MCP HTTP {} returned {}: {}",
                        url,
                        status,
                        body.chars().take(400).collect::<String>()
                    )));
                }
                let rpc_val = read_http_response(resp, id).await?;
                extract_jsonrpc_result(rpc_val, id)
            }
            ClientBackend::Sse {
                post_url,
                headers,
                http,
                pending,
                ..
            } => {
                let (_pending, rx) = PendingRequest::register(pending, id);
                let exchange = async {
                    let resp = http
                        .post(post_url.as_str())
                        .headers(headers.clone())
                        .header(CONTENT_TYPE, "application/json")
                        .json(&payload)
                        .send()
                        .await
                        .map_err(|e| {
                            FlockError::Internal(format!("MCP SSE POST `{method}` failed: {e}"))
                        })?;
                    if !resp.status().is_success() {
                        let st = resp.status();
                        let body = resp.text().await.unwrap_or_default();
                        return Err(FlockError::Internal(format!(
                            "MCP SSE POST failed ({st}): {}",
                            body.chars().take(300).collect::<String>()
                        )));
                    }
                    // Some servers return an inline response instead of an SSE event.
                    if content_type(&resp).contains("application/json") {
                        let body = resp.bytes().await.map_err(|e| {
                            FlockError::Internal(format!("failed reading MCP SSE POST: {e}"))
                        })?;
                        if !body.trim_ascii().is_empty() {
                            return parse_rpc_json(&body);
                        }
                    }
                    rx.await.map_err(|_| {
                        FlockError::Internal("MCP SSE stream closed before response arrived".into())
                    })
                };
                let rpc_val = tokio::time::timeout(timeout, exchange)
                    .await
                    .map_err(|_| {
                        FlockError::Internal(format!(
                            "MCP SSE request `{method}` timed out after {}s",
                            timeout.as_secs()
                        ))
                    })??;
                extract_jsonrpc_result(rpc_val, id)
            }
        }
    }

    async fn notify(&mut self, method: &str, params: Option<Value>) -> Result<()> {
        let mut payload = json!({
            "jsonrpc": "2.0",
            "method": method,
        });
        if let Some(p) = params {
            payload["params"] = p;
        }
        match &mut self.backend {
            ClientBackend::Stdio { stdin, .. } => {
                let mut line = serde_json::to_string(&payload)?;
                line.push('\n');
                stdin.write_all(line.as_bytes()).await?;
                let _ = stdin.flush().await;
                Ok(())
            }
            ClientBackend::Http {
                url,
                headers,
                session_id,
                http,
            } => {
                let mut req = http
                    .post(url.as_str())
                    .headers(headers.clone())
                    .header(ACCEPT, "application/json, text/event-stream")
                    .header(CONTENT_TYPE, "application/json")
                    .timeout(Duration::from_secs(10))
                    .json(&payload);
                if let Some(sid) = session_id.as_ref() {
                    req = req.header("mcp-session-id", sid.as_str());
                }
                let _ = req.send().await;
                Ok(())
            }
            ClientBackend::Sse {
                post_url,
                headers,
                http,
                ..
            } => {
                let _ = http
                    .post(post_url.as_str())
                    .headers(headers.clone())
                    .header(CONTENT_TYPE, "application/json")
                    .timeout(Duration::from_secs(10))
                    .json(&payload)
                    .send()
                    .await;
                Ok(())
            }
        }
    }

    async fn shutdown(&mut self) {
        if let ClientBackend::Stdio { child, .. } = &mut self.backend {
            let pid = child.id();
            let _ = child.kill().await;
            if let (Some(pid), Ok(Some(status))) = (pid, child.try_wait()) {
                record_diagnostic(Diagnostic::exited("mcp", pid, status));
            }
        } else if let ClientBackend::Sse { reader, .. } = &mut self.backend {
            reader.0.abort();
        }
    }
}

fn extract_jsonrpc_result(resp: Value, id: i64) -> Result<Value> {
    if resp.get("id").and_then(Value::as_i64) != Some(id) {
        return Err(FlockError::Internal(format!(
            "MCP response ID mismatch, expected {id}"
        )));
    }
    if let Some(err) = resp.get("error") {
        let msg = err
            .get("message")
            .and_then(Value::as_str)
            .map(str::to_string)
            .unwrap_or_else(|| err.to_string());
        return Err(FlockError::InvalidRequest(format!("MCP error: {msg}")));
    }
    resp.get("result")
        .cloned()
        .ok_or_else(|| FlockError::Internal(format!("MCP response {id} missing result")))
}

fn content_type(resp: &reqwest::Response) -> String {
    resp.headers()
        .get(CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default()
        .to_ascii_lowercase()
}

fn parse_rpc_json(bytes: &[u8]) -> Result<Value> {
    serde_json::from_slice(bytes)
        .map_err(|e| FlockError::Internal(format!("invalid JSON from MCP server: {e}")))
}

// Decode only complete lines. Chunks can split a UTF-8 scalar, a CRLF pair
// or a multi-line event at any byte.
#[derive(Default)]
struct SseDecoder {
    line: Vec<u8>,
    event: String,
    data: String,
    after_cr: bool,
}

impl SseDecoder {
    fn push(&mut self, bytes: &[u8]) -> Vec<(String, String)> {
        let mut events = Vec::new();
        for &byte in bytes {
            let skip = self.after_cr && byte == b'\n';
            self.after_cr = byte == b'\r';
            if skip {
                continue;
            }
            if !matches!(byte, b'\n' | b'\r') {
                self.line.push(byte);
                continue;
            }
            if self.line.is_empty() {
                if !self.data.is_empty() {
                    self.data.pop(); // final newline appended by the data field
                    events.push((
                        std::mem::take(&mut self.event),
                        std::mem::take(&mut self.data),
                    ));
                } else {
                    self.event.clear();
                }
                continue;
            }
            let line = String::from_utf8_lossy(&self.line);
            if let Some(name) = line.strip_prefix("event:") {
                self.event = name.trim().to_owned();
            } else if let Some(data) = line.strip_prefix("data:") {
                self.data.push_str(data.strip_prefix(' ').unwrap_or(data));
                self.data.push('\n');
            }
            self.line.clear();
        }
        events
    }

    fn response(&mut self, bytes: &[u8], id: i64) -> Option<Value> {
        self.push(bytes)
            .into_iter()
            .filter_map(|(_, data)| serde_json::from_str::<Value>(&data).ok())
            .find(|value| value.get("id").and_then(Value::as_i64) == Some(id))
    }
}

async fn read_http_response(mut resp: reqwest::Response, id: i64) -> Result<Value> {
    let mut streaming = content_type(&resp).contains("text/event-stream");
    let mut decoder = SseDecoder::default();
    let mut body = Vec::new();
    while let Some(chunk) = resp
        .chunk()
        .await
        .map_err(|e| FlockError::Internal(format!("failed reading MCP HTTP response: {e}")))?
    {
        let bytes: &[u8] = if streaming {
            chunk.as_ref()
        } else {
            body.extend_from_slice(&chunk);
            // Preserve support for servers that omit the SSE content type.
            if !body.starts_with(b"data:") && !body.starts_with(b"event:") {
                continue;
            }
            streaming = true;
            &body
        };
        if let Some(value) = decoder.response(bytes, id) {
            return Ok(value);
        }
    }
    if !streaming {
        return parse_rpc_json(&body);
    }
    decoder.response(b"\n\n", id).ok_or_else(|| {
        FlockError::Internal(format!("MCP SSE stream ended without response ID {id}"))
    })
}

fn build_header_map(headers: &std::collections::BTreeMap<String, String>) -> Result<HeaderMap> {
    let mut map = HeaderMap::new();
    for (k, v) in headers {
        let name = HeaderName::from_bytes(k.as_bytes())
            .map_err(|e| FlockError::InvalidRequest(format!("invalid header name `{k}`: {e}")))?;
        let val = HeaderValue::from_str(v).map_err(|e| {
            FlockError::InvalidRequest(format!("invalid header value for `{k}`: {e}"))
        })?;
        map.insert(name, val);
    }
    Ok(map)
}

fn same_origin(base: &reqwest::Url, url: &reqwest::Url) -> bool {
    base.scheme() == url.scheme()
        && base.host_str() == url.host_str()
        && base.port_or_known_default() == url.port_or_known_default()
}

fn resolve_sse_endpoint(base_url: &reqwest::Url, data: &str) -> Result<String> {
    let endpoint = base_url
        .join(data.trim())
        .map_err(|e| FlockError::Internal(format!("invalid MCP SSE endpoint: {e}")))?;
    if data.trim().is_empty() || !same_origin(base_url, &endpoint) {
        return Err(FlockError::Internal(
            "MCP SSE endpoint must be non-empty and have the same origin as the server".into(),
        ));
    }
    Ok(endpoint.to_string())
}

async fn connect_and_initialize(
    server: &ManagedMcpServer,
    http: &reqwest::Client,
) -> Result<LiveMcpConnection> {
    let timeout = Duration::from_secs(server.call_timeout_secs.max(10));
    let idle_timeout = Duration::from_secs(server.idle_timeout_secs.max(30));

    let backend = match &server.transport {
        McpTransport::Stdio {
            command,
            args,
            env,
            cwd,
        } => {
            let (program, resolved_args) = resolve_stdio_command(command, args);
            let mut cmd = Command::new(&program);
            cmd.args(&resolved_args)
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .kill_on_drop(true);
            if let Some(dir) = cwd.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                cmd.current_dir(dir);
            }
            for (k, v) in env {
                cmd.env(k, v);
            }
            #[cfg(windows)]
            {
                const CREATE_NO_WINDOW: u32 = 0x08000000;
                cmd.creation_flags(CREATE_NO_WINDOW);
            }
            let mut child = cmd.spawn().map_err(|e| {
                process("mcp", 0, LogLevel::Error, &format!("spawn failed ({:?})", e.kind()));
                FlockError::Internal(format!(
                    "failed spawning MCP `{}` ({}): {e}",
                    server.id,
                    program.display()
                ))
            })?;
            let stdin = child
                .stdin
                .take()
                .ok_or_else(|| FlockError::Internal("MCP child missing piped stdin".to_string()))?;
            let stdout = child.stdout.take().ok_or_else(|| {
                FlockError::Internal("MCP child missing piped stdout".to_string())
            })?;
            let stderr = child.stderr.take().ok_or_else(|| {
                FlockError::Internal("MCP child missing piped stderr".to_string())
            })?;

            let pid = child.id().unwrap_or_default();
            process("mcp", pid, LogLevel::Info, "spawned");
            let pending = PendingRequests::default();
            let stderr_tail = Arc::new(Mutex::new(VecDeque::with_capacity(20)));

            let pending_reader = Arc::clone(&pending);
            let reader_task = tokio::spawn(async move {
                let mut lines = BufReader::new(stdout).lines();
                while let Ok(Some(line)) = lines.next_line().await {
                    let trimmed = line.trim();
                    if trimmed.is_empty() {
                        continue;
                    }
                    if let Ok(val) = serde_json::from_str::<Value>(trimmed) {
                        deliver_response(&pending_reader, val);
                    }
                }
                pending_reader
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .clear();
            });

            let tail_clone = Arc::clone(&stderr_tail);
            let stderr_task = tokio::spawn(async move {
                let mut lines = BufReader::new(stderr);
                while let Some(line) = stderr_summary(&mut lines).await {
                    process("mcp", pid, LogLevel::Warn, line);
                    let mut guard = tail_clone.lock().await;
                    if guard.len() >= 20 {
                        guard.pop_front();
                    }
                    guard.push_back(line.to_owned());
                }
            });

            ClientBackend::Stdio {
                stdin,
                child: Box::new(child),
                pending,
                stderr_tail,
                _reader_task: reader_task,
                _stderr_task: stderr_task,
            }
        }
        McpTransport::Http { url, headers } => ClientBackend::Http {
            url: url.clone(),
            headers: build_header_map(headers)?,
            session_id: None,
            http: http.clone(),
        },
        McpTransport::Sse { url, headers } => {
            let hdrs = build_header_map(headers)?;
            let base_url = reqwest::Url::parse(url)
                .map_err(|e| FlockError::InvalidRequest(format!("invalid MCP SSE url: {e}")))?;
            // The shared client follows redirects. Pin both the stream and every POST
            // to the configured origin before forwarding any server headers.
            let origin = base_url.clone();
            let http = reqwest::Client::builder()
                .redirect(reqwest::redirect::Policy::custom(move |attempt| {
                    if same_origin(&origin, attempt.url()) {
                        reqwest::redirect::Policy::default().redirect(attempt)
                    } else {
                        attempt.error("cross-origin MCP SSE redirect")
                    }
                }))
                .build()
                .map_err(|e| FlockError::Internal(format!("MCP SSE client failed: {e}")))?;
            let deadline = tokio::time::Instant::now() + SSE_HANDSHAKE_TIMEOUT;
            let request = http
                .get(base_url.clone())
                .headers(hdrs.clone())
                .header(ACCEPT, "text/event-stream")
                .send();
            let resp = tokio::time::timeout_at(deadline, request)
                .await
                .map_err(|_| FlockError::Internal("MCP SSE connection timed out".into()))?
                .map_err(|e| {
                    FlockError::Internal(format!("MCP SSE connect `{url}` failed: {e}"))
                })?;
            if !resp.status().is_success() {
                return Err(FlockError::Internal(format!(
                    "MCP SSE connect `{url}` returned {}",
                    resp.status()
                )));
            }

            let (ep_tx, ep_rx) = oneshot::channel::<Result<String>>();
            let pending = PendingRequests::default();
            let pending_clone = Arc::clone(&pending);

            let reader = SseReader(tokio::spawn(async move {
                let mut resp = resp;
                let mut decoder = SseDecoder::default();
                let mut ep_tx = Some(ep_tx);

                while let Ok(Some(bytes)) = resp.chunk().await {
                    for (event, data) in decoder.push(&bytes) {
                        if event == "endpoint" {
                            if let Some(tx) = ep_tx.take() {
                                let endpoint = resolve_sse_endpoint(&base_url, &data);
                                let rejected = endpoint.is_err();
                                if tx.send(endpoint).is_err() || rejected {
                                    return;
                                }
                            }
                        } else if let Ok(val) = serde_json::from_str::<Value>(&data) {
                            deliver_response(&pending_clone, val);
                        }
                    }
                }
                if let Some(tx) = ep_tx.take() {
                    let _ = tx.send(Err(FlockError::Internal(
                        "SSE stream ended before endpoint event".into(),
                    )));
                }
                pending_clone
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .clear();
            }));

            let post_url = tokio::time::timeout_at(deadline, ep_rx)
                .await
                .map_err(|_| {
                    FlockError::Internal(format!(
                        "timed out waiting for MCP SSE endpoint event from {url}"
                    ))
                })?
                .map_err(|_| FlockError::Internal("MCP SSE handshake aborted".to_string()))??;

            ClientBackend::Sse {
                post_url,
                headers: hdrs,
                http,
                pending,
                reader,
            }
        }
    };

    let mut conn = LiveMcpConnection {
        backend,
        next_id: AtomicI64::new(1),
        last_used: Instant::now(),
        keep_alive: server.keep_alive,
        idle_timeout,
    };

    conn.request(
        "initialize",
        Some(json!({
            "protocolVersion": MCP_PROTOCOL_VERSION,
            "capabilities": {},
            "clientInfo": {
                "name": "flock-mcp-gateway",
                "version": env!("CARGO_PKG_VERSION"),
            }
        })),
        timeout,
    )
    .await?;
    conn.notify("notifications/initialized", None).await?;
    Ok(conn)
}

fn needs_tool_refresh(cache: &McpCacheFile, server_id: &str) -> bool {
    // Older versions cached cold failures as empty lists. A successful empty list is valid.
    cache
        .servers
        .get(server_id)
        .is_none_or(|entry| entry.tools.is_empty() && entry.last_error.is_some())
}

async fn fetch_tools(
    conn: &Mutex<LiveMcpConnection>,
    timeout: Duration,
) -> Result<Vec<CachedMcpTool>> {
    let mut all_tools = Vec::new();
    let mut seen = HashSet::new();
    let mut params = None;
    for _ in 0..MAX_TOOL_PAGES {
        let page = conn
            .lock()
            .await
            .request("tools/list", params, timeout)
            .await?;
        let tools = page.get("tools").and_then(Value::as_array).ok_or_else(|| {
            FlockError::Internal("MCP tools/list response missing tools array".into())
        })?;
        for t in tools {
            let name = t
                .get("name")
                .and_then(Value::as_str)
                .filter(|name| !name.trim().is_empty())
                .ok_or_else(|| FlockError::Internal("MCP tools/list entry missing name".into()))?;
            let description = t
                .get("description")
                .and_then(Value::as_str)
                .map(str::to_string);
            let input_schema = t
                .get("inputSchema")
                .or_else(|| t.get("input_schema"))
                .cloned()
                .unwrap_or_else(|| json!({ "type": "object" }));
            if !input_schema.is_object() {
                return Err(FlockError::Internal(
                    "MCP tools/list inputSchema must be an object".into(),
                ));
            }
            all_tools.push(CachedMcpTool {
                name: name.to_string(),
                description,
                input_schema,
            });
        }
        match page.get("nextCursor") {
            None | Some(Value::Null) => return Ok(all_tools),
            Some(Value::String(next)) if !next.trim().is_empty() => {
                if !seen.insert(next.clone()) {
                    return Err(FlockError::Internal(
                        "MCP tools/list repeated cursor".into(),
                    ));
                }
                params = Some(json!({"cursor": next}));
            }
            _ => {
                return Err(FlockError::Internal(
                    "MCP tools/list invalid nextCursor".into(),
                ));
            }
        }
    }
    Err(FlockError::Internal(format!(
        "MCP tools/list exceeded the {MAX_TOOL_PAGES} page limit"
    )))
}

pub struct McpHubRuntime {
    pub asset_paths: AssetPaths,
    http: reqwest::Client,
    pool: RwLock<HashMap<String, Arc<Mutex<LiveMcpConnection>>>>,
    runtime_states: RwLock<HashMap<String, McpServerRuntimeState>>,
    cache_lock: Mutex<()>,
}

impl McpHubRuntime {
    pub fn new(asset_paths: AssetPaths, http: reqwest::Client) -> Arc<Self> {
        Arc::new(Self {
            asset_paths,
            http,
            pool: RwLock::new(HashMap::new()),
            runtime_states: RwLock::new(HashMap::new()),
            cache_lock: Mutex::new(()),
        })
    }

    pub fn spawn_idle_reaper_with_sleep(
        self: &Arc<Self>,
        sleeping: Arc<std::sync::atomic::AtomicBool>,
        wake_notify: Arc<tokio::sync::Notify>,
    ) {
        let hub = Arc::clone(self);
        tokio::spawn(async move {
            loop {
                if sleeping.load(std::sync::atomic::Ordering::Acquire) {
                    wake_notify.notified().await;
                    continue;
                }
                tokio::select! {
                    _ = tokio::time::sleep(Duration::from_secs(60)) => {
                        if !sleeping.load(std::sync::atomic::Ordering::Acquire) {
                            hub.reap_idle().await;
                        }
                    }
                    _ = wake_notify.notified() => {}
                }
            }
        });
    }

    pub fn spawn_idle_reaper(self: &Arc<Self>) {
        let sleeping = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let wake_notify = Arc::new(tokio::sync::Notify::new());
        self.spawn_idle_reaper_with_sleep(sleeping, wake_notify);
    }

    /// Disconnects and closes all pooled downstream MCP connections (used when entering deep sleep).
    pub async fn disconnect_all(&self) {
        let ids: Vec<String> = self.pool.read().await.keys().cloned().collect();
        for id in ids {
            let _ = self.disconnect_server(&id).await;
        }
    }

    pub async fn reap_idle(&self) {
        let candidates: Vec<(String, Arc<Mutex<LiveMcpConnection>>)> = {
            let pool = self.pool.read().await;
            if pool.is_empty() {
                return;
            }
            pool.iter()
                .map(|(k, v)| (k.clone(), Arc::clone(v)))
                .collect()
        };

        let mut expired = Vec::new();
        for (id, conn_arc) in candidates {
            if let Ok(conn) = conn_arc.try_lock()
                && !conn.keep_alive
                && conn.last_used.elapsed() >= conn.idle_timeout
            {
                expired.push(id);
            }
        }

        for id in expired {
            let _ = self.disconnect_server(&id).await;
        }
    }

    pub async fn server_runtime_statuses(&self) -> HashMap<String, McpServerRuntimeState> {
        let pool_ids: HashMap<String, Arc<Mutex<LiveMcpConnection>>> = {
            let pool = self.pool.read().await;
            pool.iter()
                .map(|(k, v)| (k.clone(), Arc::clone(v)))
                .collect()
        };
        let mut states = self.runtime_states.read().await.clone();
        for (id, _) in pool_ids {
            states
                .entry(id)
                .and_modify(|s| s.status = "connected".to_string())
                .or_insert_with(|| McpServerRuntimeState {
                    status: "connected".to_string(),
                    last_used_at: Some(Utc::now().timestamp()),
                    last_error: None,
                });
        }
        states
    }

    async fn get_or_connect(
        &self,
        server: &ManagedMcpServer,
    ) -> Result<Arc<Mutex<LiveMcpConnection>>> {
        {
            let pool = self.pool.read().await;
            if let Some(existing) = pool.get(&server.id) {
                return Ok(Arc::clone(existing));
            }
        }

        match connect_and_initialize(server, &self.http).await {
            Ok(conn) => {
                let arc = Arc::new(Mutex::new(conn));
                self.pool
                    .write()
                    .await
                    .insert(server.id.clone(), Arc::clone(&arc));
                self.runtime_states.write().await.insert(
                    server.id.clone(),
                    McpServerRuntimeState {
                        status: "connected".to_string(),
                        last_used_at: Some(Utc::now().timestamp()),
                        last_error: None,
                    },
                );
                Ok(arc)
            }
            Err(err) => {
                self.runtime_states.write().await.insert(
                    server.id.clone(),
                    McpServerRuntimeState {
                        status: "error".to_string(),
                        last_used_at: Some(Utc::now().timestamp()),
                        last_error: Some(err.to_string()),
                    },
                );
                Err(err)
            }
        }
    }

    pub async fn disconnect_server(&self, server_id: &str) -> Result<bool> {
        let removed = self.pool.write().await.remove(server_id);
        if let Some(conn_arc) = removed {
            let mut conn = conn_arc.lock().await;
            conn.shutdown().await;
            self.runtime_states.write().await.insert(
                server_id.to_string(),
                McpServerRuntimeState {
                    status: "idle".to_string(),
                    last_used_at: Some(Utc::now().timestamp()),
                    last_error: None,
                },
            );
            return Ok(true);
        }
        Ok(false)
    }

    pub async fn refresh_server_tools(&self, server_id: &str) -> Result<Vec<CachedMcpTool>> {
        let lib = load_mcp_library(&self.asset_paths)?;
        let server = lib.servers.get(server_id).cloned().ok_or_else(|| {
            FlockError::NotFound(format!("managed MCP server `{server_id}` not found"))
        })?;

        let timeout = Duration::from_secs(server.call_timeout_secs.max(15));
        let conn_arc = self.get_or_connect(&server).await?;
        let all_tools = match fetch_tools(&conn_arc, timeout).await {
            Ok(tools) => tools,
            Err(err) => {
                let _ = self.disconnect_server(server_id).await;
                // Preserve the last complete list. A cold failure must remain
                // eligible for lazy refresh on the next list/schema request.
                {
                    let _guard = self.cache_lock.lock().await;
                    if let Ok(mut cache) = load_mcp_cache(&self.asset_paths)
                        && let Some(cached) = cache.servers.get_mut(server_id)
                    {
                        cached.last_error = Some(err.to_string());
                        let _ = save_mcp_cache(&self.asset_paths, &cache);
                    }
                }
                self.runtime_states.write().await.insert(
                    server_id.to_string(),
                    McpServerRuntimeState {
                        status: "error".to_string(),
                        last_used_at: Some(Utc::now().timestamp()),
                        last_error: Some(err.to_string()),
                    },
                );
                return Err(err);
            }
        };

        let now = Utc::now().timestamp();
        {
            let _guard = self.cache_lock.lock().await;
            let mut cache: McpCacheFile = load_mcp_cache(&self.asset_paths)?;
            cache.servers.insert(
                server_id.to_string(),
                CachedMcpServerTools {
                    updated_at: now,
                    last_error: None,
                    tools: all_tools.clone(),
                },
            );
            save_mcp_cache(&self.asset_paths, &cache)?;
        }

        self.runtime_states.write().await.insert(
            server_id.to_string(),
            McpServerRuntimeState {
                status: "connected".to_string(),
                last_used_at: Some(now),
                last_error: None,
            },
        );

        Ok(all_tools)
    }

    /// Only authenticated admins may pass `None` to bypass the server allowlist.
    fn server_allowed_for_peer(server: &ManagedMcpServer, peer_id: Option<&str>) -> bool {
        match peer_id.map(str::trim) {
            Some(peer) => {
                !peer.is_empty() && server.enabled_peers.contains(&peer.to_ascii_lowercase())
            }
            None => true,
        }
    }

    pub async fn list_tools_for_peer(
        &self,
        peer_id: Option<&str>,
        server_filter: Option<&str>,
        query: Option<&str>,
    ) -> Result<Value> {
        let lib = load_mcp_library(&self.asset_paths)?;
        let mut cache = load_mcp_cache(&self.asset_paths)?;
        let filter_srv = server_filter.map(str::trim).filter(|s| !s.is_empty());
        let query_lc = query
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_ascii_lowercase);

        // Refresh missing or failed caches for matching servers concurrently.
        let uncached_ids: Vec<String> = lib
            .servers
            .iter()
            .filter(|(id, srv)| {
                Self::server_allowed_for_peer(srv, peer_id)
                    && filter_srv.is_none_or(|target| id.as_str() == target)
                    && needs_tool_refresh(&cache, id)
            })
            .map(|(id, _)| id.clone())
            .collect();
        if !uncached_ids.is_empty() {
            join_all(
                uncached_ids
                    .iter()
                    .map(|sid| self.refresh_server_tools(sid)),
            )
            .await;
            cache = load_mcp_cache(&self.asset_paths)?;
        }

        let runtime = self.server_runtime_statuses().await;
        let mut servers_out = Vec::new();
        let mut tools_out = Vec::new();

        for (id, srv) in &lib.servers {
            if !Self::server_allowed_for_peer(srv, peer_id) {
                continue;
            }
            if filter_srv.is_some_and(|target| id != target) {
                continue;
            }

            let cached = cache.servers.get(id);
            let tool_count = cached.map(|c| c.tools.len()).unwrap_or(0);
            let status = runtime
                .get(id)
                .map(|r| r.status.clone())
                .unwrap_or_else(|| {
                    if cached.is_some() {
                        "cached".to_string()
                    } else {
                        "unindexed".to_string()
                    }
                });
            servers_out.push(json!({
                "server": id,
                "transport": srv.transport.kind_label(),
                "status": status,
                "tool_count": tool_count,
                "cached": cached.is_some(),
            }));

            if let Some(c) = cached {
                for t in &c.tools {
                    if let Some(ref q) = query_lc {
                        let hay = format!(
                            "{} {} {}",
                            id.to_ascii_lowercase(),
                            t.name.to_ascii_lowercase(),
                            t.description.as_deref().unwrap_or("").to_ascii_lowercase()
                        );
                        if !hay.contains(q) {
                            continue;
                        }
                    }
                    tools_out.push(json!({
                        "server": id,
                        "tool": t.name,
                        "description": t.description,
                    }));
                }
            }
        }

        Ok(json!({
            "caller_peer": peer_id,
            "servers": servers_out,
            "tools": tools_out,
        }))
    }

    pub async fn get_tool_schema_for_peer(
        &self,
        peer_id: Option<&str>,
        server_id: &str,
        tool_name: &str,
    ) -> Result<Value> {
        let lib = load_mcp_library(&self.asset_paths)?;
        let server = lib.servers.get(server_id).ok_or_else(|| {
            FlockError::NotFound(format!("managed MCP server `{server_id}` not found"))
        })?;
        if !Self::server_allowed_for_peer(server, peer_id) {
            return Err(FlockError::PermissionDenied(format!(
                "MCP server `{server_id}` is not enabled for peer `{}`",
                peer_id.unwrap_or("unknown")
            )));
        }

        let mut cache = load_mcp_cache(&self.asset_paths)?;
        if needs_tool_refresh(&cache, server_id) {
            self.refresh_server_tools(server_id).await?;
            cache = load_mcp_cache(&self.asset_paths)?;
        }

        let tool = cache
            .servers
            .get(server_id)
            .and_then(|c| c.tools.iter().find(|t| t.name == tool_name))
            .ok_or_else(|| {
                FlockError::NotFound(format!(
                    "tool `{tool_name}` not found on MCP server `{server_id}`"
                ))
            })?;

        Ok(json!({
            "server": server_id,
            "tool": tool.name,
            "description": tool.description,
            "inputSchema": tool.input_schema,
        }))
    }

    pub async fn call_tool_for_peer(
        &self,
        peer_id: Option<&str>,
        server_id: &str,
        tool_name: &str,
        arguments: Value,
    ) -> Result<Value> {
        let lib = load_mcp_library(&self.asset_paths)?;
        let server = lib.servers.get(server_id).cloned().ok_or_else(|| {
            FlockError::NotFound(format!("managed MCP server `{server_id}` not found"))
        })?;
        if !Self::server_allowed_for_peer(&server, peer_id) {
            return Err(FlockError::PermissionDenied(format!(
                "MCP server `{server_id}` is not enabled for peer `{}`",
                peer_id.unwrap_or("unknown")
            )));
        }

        let timeout = Duration::from_secs(server.call_timeout_secs.max(10));
        let params = json!({
            "name": tool_name,
            "arguments": if arguments.is_null() { json!({}) } else { arguments },
        });

        let conn_arc = self.get_or_connect(&server).await?;
        let result = conn_arc
            .lock()
            .await
            .request("tools/call", Some(params), timeout)
            .await;
        // The tool might already have run. Reconnect on the next explicit
        // request without replaying this potentially mutating call.
        if matches!(result, Err(FlockError::Internal(_))) {
            let _ = self.disconnect_server(server_id).await;
        }
        let result = result?;

        self.runtime_states.write().await.insert(
            server_id.to_string(),
            McpServerRuntimeState {
                status: "connected".to_string(),
                last_used_at: Some(Utc::now().timestamp()),
                last_error: None,
            },
        );

        Ok(result)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sse_server(url: String) -> ManagedMcpServer {
        serde_json::from_value(json!({
            "id": "local",
            "transport": { "type": "sse", "url": url },
            "enabled_peers": ["alpha"],
        }))
        .unwrap()
    }

    #[test]
    fn only_admin_can_skip_the_mcp_server_allowlist() {
        let server = sse_server("https://example.org/sse".into());
        let allowed = |peer| McpHubRuntime::server_allowed_for_peer(&server, peer);
        assert!(allowed(None));
        assert!(allowed(Some(" ALPHA ")));
        assert!(!allowed(Some("beta")));
        assert!(!allowed(Some("  ")));
    }

    #[tokio::test]
    async fn sse_handshake_rejects_invalid_endpoints_and_cross_origin_redirects() {
        use axum::{
            Router,
            response::Redirect,
            routing::{get, post},
        };
        use tokio::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = listener.local_addr().unwrap();
        let other = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let foreign = other.local_addr().unwrap();
        let app = Router::new()
            .route(
                "/invalid",
                get(|| async { "event: endpoint\ndata: http://[\n\n" }),
            )
            .route(
                "/foreign",
                get(move || async move { format!("event: endpoint\ndata: //{foreign}/rpc\n\n") }),
            )
            .route(
                "/stream-redirect",
                get(move || async move { Redirect::temporary(&format!("http://{foreign}/sse")) }),
            )
            .route(
                "/redirect",
                get(|| async { "event: endpoint\ndata: /rpc\n\n" }),
            )
            .route(
                "/rpc",
                post(move || async move { Redirect::temporary(&format!("http://{foreign}/rpc")) }),
            );
        let task = tokio::spawn(axum::serve(listener, app).into_future());
        let http = reqwest::Client::builder().no_proxy().build().unwrap();
        for (path, expected) in [
            ("invalid", "invalid MCP SSE endpoint"),
            ("foreign", "origin"),
            ("stream-redirect", "redirect"),
            ("redirect", "redirect"),
        ] {
            let server = sse_server(format!("http://{base}/{path}"));
            tokio::select! {
                _ = other.accept() => panic!("{path} reached a different origin"),
                result = connect_and_initialize(&server, &http) => {
                    let err = result.err().expect("handshake should fail");
                    assert!(err.to_string().contains(expected), "{path}: {err}");
                }
            }
        }
        task.abort();
    }

    #[test]
    fn sse_endpoint_must_resolve_within_the_configured_origin() {
        let base = reqwest::Url::parse("https://example.org/events/sse").unwrap();
        for endpoint in [" ../rpc ", "/rpc", "https://EXAMPLE.org:443/rpc"] {
            assert_eq!(
                resolve_sse_endpoint(&base, endpoint).unwrap(),
                "https://example.org/rpc"
            );
        }
        for endpoint in [
            "   ",
            "http://[",
            "http://example.org:443/rpc",
            "//other.example.org/rpc",
            "https://example.org:8443/rpc",
        ] {
            assert!(
                resolve_sse_endpoint(&base, endpoint).is_err(),
                "{endpoint:?}"
            );
        }
    }

    #[test]
    fn sse_preserves_multibyte_text_and_event_boundaries_at_every_split() {
        let input = concat!(
            ": heartbeat\r\n\r\nevent: endpoint\r\ndata: /rpc\r\n\r\n",
            "data: {\"id\":7,\r\ndata: \"result\":\"中文🐦\"}\r\n\r\n",
        )
        .as_bytes();
        for split in 0..=input.len() {
            let mut decoder = SseDecoder::default();
            let mut events = decoder.push(&input[..split]);
            events.extend(decoder.push(&input[split..]));
            assert_eq!(events.len(), 2, "split at byte {split}");
            assert_eq!(events[0], ("endpoint".into(), "/rpc".into()));
            assert_eq!(
                parse_rpc_json(events[1].1.as_bytes()).unwrap()["result"],
                "中文🐦"
            );
        }
    }

    #[tokio::test]
    async fn cancelled_or_failed_post_releases_pending_and_dropping_connection_stops_reader() {
        let pending = PendingRequests::default();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let (hold, dropped) = oneshot::channel::<()>();
        let reader = SseReader(tokio::spawn(async move {
            let _hold = hold;
            std::future::pending::<()>().await;
        }));
        let mut conn = LiveMcpConnection {
            backend: ClientBackend::Sse {
                post_url: format!("http://{}/rpc", listener.local_addr().unwrap()),
                headers: HeaderMap::new(),
                http: reqwest::Client::builder().no_proxy().build().unwrap(),
                pending: Arc::clone(&pending),
                reader,
            },
            next_id: AtomicI64::new(1),
            last_used: Instant::now(),
            keep_alive: false,
            idle_timeout: Duration::from_secs(30),
        };
        let timeout = Duration::from_secs(5);
        let mut request = Box::pin(conn.request("tools/list", None, timeout));
        assert!(futures_util::poll!(&mut request).is_pending());
        assert_eq!(pending.lock().unwrap().len(), 1);
        drop(request);
        assert!(pending.lock().unwrap().is_empty());

        // Deterministic builder error, with no further network I/O.
        if let ClientBackend::Sse { post_url, .. } = &mut conn.backend {
            post_url.clear();
        }
        assert!(conn.request("tools/list", None, timeout).await.is_err());
        assert!(pending.lock().unwrap().is_empty());
        drop(conn);
        assert!(
            tokio::time::timeout(timeout, dropped)
                .await
                .unwrap()
                .is_err()
        );
    }
}
