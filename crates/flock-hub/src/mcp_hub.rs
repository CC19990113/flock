use crate::stdio_cmd::resolve_stdio_command;
use chrono::Utc;
use flock_assets::{
    AssetPaths, CachedMcpServerTools, CachedMcpTool, ManagedMcpServer, McpCacheFile,
    McpServerRuntimeState, McpTransport, load_mcp_cache, load_mcp_library, save_mcp_cache,
};
use flock_core::{FlockError, Result};
use futures_util::future::join_all;
use reqwest::header::{ACCEPT, CONTENT_TYPE, HeaderMap, HeaderName, HeaderValue};
use serde_json::{Value, json};
use std::collections::{HashMap, VecDeque};
use std::process::Stdio;
use std::sync::Arc;
use std::sync::atomic::{AtomicI64, Ordering};
use std::time::{Duration, Instant};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdin, Command};
use tokio::sync::{Mutex, RwLock, oneshot};

const MCP_PROTOCOL_VERSION: &str = "2024-11-05";

enum ClientBackend {
    Stdio {
        stdin: ChildStdin,
        child: Child,
        pending: Arc<Mutex<HashMap<i64, oneshot::Sender<std::result::Result<Value, String>>>>>,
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
        pending: Arc<Mutex<HashMap<i64, oneshot::Sender<std::result::Result<Value, String>>>>>,
        _sse_task: tokio::task::JoinHandle<()>,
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
                pending,
                stderr_tail,
                ..
            } => {
                let (tx, rx) = oneshot::channel();
                pending.lock().await.insert(id, tx);
                let mut line = serde_json::to_string(&payload)?;
                line.push('\n');
                if let Err(e) = stdin.write_all(line.as_bytes()).await {
                    pending.lock().await.remove(&id);
                    return Err(FlockError::Internal(format!(
                        "failed writing to MCP stdio stdin: {e}"
                    )));
                }
                let _ = stdin.flush().await;

                let resp = match tokio::time::timeout(timeout, rx).await {
                    Ok(Ok(Ok(val))) => val,
                    Ok(Ok(Err(err_msg))) => {
                        return Err(FlockError::InvalidRequest(format!("MCP error: {err_msg}")));
                    }
                    Ok(Err(_)) => {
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
                        pending.lock().await.remove(&id);
                        return Err(FlockError::Internal(format!(
                            "MCP request `{method}` timed out after {}s",
                            timeout.as_secs()
                        )));
                    }
                };
                extract_jsonrpc_result(resp)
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
                let status = resp.status();
                let ctype = resp
                    .headers()
                    .get(CONTENT_TYPE)
                    .and_then(|v| v.to_str().ok())
                    .unwrap_or("")
                    .to_ascii_lowercase();
                let body = resp.text().await.map_err(|e| {
                    FlockError::Internal(format!("failed reading MCP HTTP response: {e}"))
                })?;
                if !status.is_success() {
                    return Err(FlockError::Internal(format!(
                        "MCP HTTP {} returned {}: {}",
                        url,
                        status,
                        body.chars().take(400).collect::<String>()
                    )));
                }
                let rpc_val = if ctype.contains("text/event-stream") || body.starts_with("event:") || body.starts_with("data:") {
                    parse_sse_rpc_response(&body, id)?
                } else if body.trim().is_empty() {
                    json!({ "jsonrpc": "2.0", "id": id, "result": {} })
                } else {
                    serde_json::from_str(&body).map_err(|e| {
                        FlockError::Internal(format!("invalid JSON from MCP HTTP server: {e}"))
                    })?
                };
                extract_jsonrpc_result(rpc_val)
            }
            ClientBackend::Sse {
                post_url,
                headers,
                http,
                pending,
                ..
            } => {
                let (tx, rx) = oneshot::channel();
                pending.lock().await.insert(id, tx);
                let resp = http
                    .post(post_url.as_str())
                    .headers(headers.clone())
                    .header(CONTENT_TYPE, "application/json")
                    .timeout(timeout)
                    .json(&payload)
                    .send()
                    .await
                    .map_err(|e| {
                        FlockError::Internal(format!("MCP SSE POST `{method}` failed: {e}"))
                    })?;
                if !resp.status().is_success() {
                    let st = resp.status();
                    let body = resp.text().await.unwrap_or_default();
                    pending.lock().await.remove(&id);
                    return Err(FlockError::Internal(format!(
                        "MCP SSE POST failed ({st}): {}",
                        body.chars().take(300).collect::<String>()
                    )));
                }
                // Some SSE servers respond inline on POST if JSON, otherwise over SSE stream
                let ctype = resp
                    .headers()
                    .get(CONTENT_TYPE)
                    .and_then(|v| v.to_str().ok())
                    .unwrap_or("")
                    .to_ascii_lowercase();
                if ctype.contains("application/json") {
                    if let Ok(val) = resp.json::<Value>().await {
                        if val.get("id").is_some() {
                            pending.lock().await.remove(&id);
                            return extract_jsonrpc_result(val);
                        }
                    }
                }
                let rpc_val = match tokio::time::timeout(timeout, rx).await {
                    Ok(Ok(Ok(val))) => val,
                    Ok(Ok(Err(err_msg))) => {
                        return Err(FlockError::InvalidRequest(format!("MCP error: {err_msg}")));
                    }
                    Ok(Err(_)) => {
                        return Err(FlockError::Internal(
                            "MCP SSE stream closed before response arrived".to_string(),
                        ));
                    }
                    Err(_) => {
                        pending.lock().await.remove(&id);
                        return Err(FlockError::Internal(format!(
                            "MCP SSE request `{method}` timed out after {}s",
                            timeout.as_secs()
                        )));
                    }
                };
                extract_jsonrpc_result(rpc_val)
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
            let _ = child.kill().await;
        } else if let ClientBackend::Sse { _sse_task, .. } = &mut self.backend {
            _sse_task.abort();
        }
    }
}

fn extract_jsonrpc_result(resp: Value) -> Result<Value> {
    if let Some(err) = resp.get("error") {
        let msg = err
            .get("message")
            .and_then(Value::as_str)
            .map(str::to_string)
            .unwrap_or_else(|| err.to_string());
        return Err(FlockError::InvalidRequest(format!("MCP error: {msg}")));
    }
    Ok(resp.get("result").cloned().unwrap_or(Value::Null))
}

fn parse_sse_rpc_response(body: &str, target_id: i64) -> Result<Value> {
    let mut last_val: Option<Value> = None;
    for line in body.lines() {
        let trimmed = line.trim();
        let Some(data) = trimmed.strip_prefix("data:") else {
            continue;
        };
        let data = data.trim();
        if data.is_empty() || data == "[DONE]" {
            continue;
        }
        if let Ok(val) = serde_json::from_str::<Value>(data) {
            if val.get("id").and_then(Value::as_i64) == Some(target_id) {
                return Ok(val);
            }
            last_val = Some(val);
        }
    }
    last_val.ok_or_else(|| {
        FlockError::Internal("MCP SSE response did not contain a valid JSON-RPC payload".to_string())
    })
}

fn build_header_map(headers: &std::collections::BTreeMap<String, String>) -> Result<HeaderMap> {
    let mut map = HeaderMap::new();
    for (k, v) in headers {
        let name = HeaderName::from_bytes(k.as_bytes())
            .map_err(|e| FlockError::InvalidRequest(format!("invalid header name `{k}`: {e}")))?;
        let val = HeaderValue::from_str(v)
            .map_err(|e| FlockError::InvalidRequest(format!("invalid header value for `{k}`: {e}")))?;
        map.insert(name, val);
    }
    Ok(map)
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
                FlockError::Internal(format!(
                    "failed spawning MCP `{}` ({}): {e}",
                    server.id,
                    program.display()
                ))
            })?;
            let stdin = child.stdin.take().ok_or_else(|| {
                FlockError::Internal("MCP child missing piped stdin".to_string())
            })?;
            let stdout = child.stdout.take().ok_or_else(|| {
                FlockError::Internal("MCP child missing piped stdout".to_string())
            })?;
            let stderr = child.stderr.take().ok_or_else(|| {
                FlockError::Internal("MCP child missing piped stderr".to_string())
            })?;

            let pending: Arc<
                Mutex<HashMap<i64, oneshot::Sender<std::result::Result<Value, String>>>>,
            > = Arc::new(Mutex::new(HashMap::new()));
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
                        if let Some(id) = val.get("id").and_then(Value::as_i64) {
                            if let Some(tx) = pending_reader.lock().await.remove(&id) {
                                let _ = tx.send(Ok(val));
                            }
                        }
                    }
                }
                let mut map = pending_reader.lock().await;
                for (_, tx) in map.drain() {
                    let _ = tx.send(Err("MCP stdio stream ended".to_string()));
                }
            });

            let tail_clone = Arc::clone(&stderr_tail);
            let stderr_task = tokio::spawn(async move {
                let mut lines = BufReader::new(stderr).lines();
                while let Ok(Some(line)) = lines.next_line().await {
                    let mut guard = tail_clone.lock().await;
                    if guard.len() >= 20 {
                        guard.pop_front();
                    }
                    guard.push_back(line);
                }
            });

            ClientBackend::Stdio {
                stdin,
                child,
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
            let resp = http
                .get(url.as_str())
                .headers(hdrs.clone())
                .header(ACCEPT, "text/event-stream")
                .send()
                .await
                .map_err(|e| {
                    FlockError::Internal(format!("MCP SSE connect `{url}` failed: {e}"))
                })?;
            if !resp.status().is_success() {
                return Err(FlockError::Internal(format!(
                    "MCP SSE connect `{url}` returned {}",
                    resp.status()
                )));
            }

            let base_url = reqwest::Url::parse(url).map_err(|e| {
                FlockError::InvalidRequest(format!("invalid MCP SSE url `{url}`: {e}"))
            })?;
            let (ep_tx, ep_rx) = oneshot::channel::<std::result::Result<String, String>>();
            let pending: Arc<
                Mutex<HashMap<i64, oneshot::Sender<std::result::Result<Value, String>>>>,
            > = Arc::new(Mutex::new(HashMap::new()));
            let pending_clone = Arc::clone(&pending);

            let sse_task = tokio::spawn(async move {
                let mut resp = resp;
                let mut buf = String::new();
                let mut current_event = String::new();
                let mut ep_tx = Some(ep_tx);

                while let Ok(Some(bytes)) = resp.chunk().await {
                    buf.push_str(&String::from_utf8_lossy(&bytes));
                    while let Some(nl) = buf.find('\n') {
                        let line = buf[..nl].trim_end_matches('\r').to_string();
                        buf.drain(..=nl);
                        if line.is_empty() {
                            current_event.clear();
                            continue;
                        }
                        if let Some(ev) = line.strip_prefix("event:") {
                            current_event = ev.trim().to_string();
                        } else if let Some(data) = line.strip_prefix("data:") {
                            let data = data.trim();
                            if current_event == "endpoint" {
                                if let Some(tx) = ep_tx.take() {
                                    let resolved = base_url
                                        .join(data)
                                        .map(|u| u.to_string())
                                        .unwrap_or_else(|_| data.to_string());
                                    let _ = tx.send(Ok(resolved));
                                }
                            } else if let Ok(val) = serde_json::from_str::<Value>(data) {
                                if let Some(id) = val.get("id").and_then(Value::as_i64) {
                                    if let Some(tx) = pending_clone.lock().await.remove(&id) {
                                        let _ = tx.send(Ok(val));
                                    }
                                }
                            }
                        }
                    }
                }
                if let Some(tx) = ep_tx.take() {
                    let _ = tx.send(Err("SSE stream ended before endpoint event".to_string()));
                }
                let mut map = pending_clone.lock().await;
                for (_, tx) in map.drain() {
                    let _ = tx.send(Err("MCP SSE stream closed".to_string()));
                }
            });

            let post_url = tokio::time::timeout(Duration::from_secs(15), ep_rx)
                .await
                .map_err(|_| {
                    FlockError::Internal(format!(
                        "timed out waiting for MCP SSE endpoint event from {url}"
                    ))
                })?
                .map_err(|_| FlockError::Internal("MCP SSE handshake aborted".to_string()))?
                .map_err(FlockError::Internal)?;

            ClientBackend::Sse {
                post_url,
                headers: hdrs,
                http: http.clone(),
                pending,
                _sse_task: sse_task,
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
            pool.iter().map(|(k, v)| (k.clone(), Arc::clone(v))).collect()
        };

        let mut expired = Vec::new();
        for (id, conn_arc) in candidates {
            if let Ok(conn) = conn_arc.try_lock() {
                if !conn.keep_alive && conn.last_used.elapsed() >= conn.idle_timeout {
                    expired.push(id);
                }
            }
        }

        for id in expired {
            let _ = self.disconnect_server(&id).await;
        }
    }

    pub async fn server_runtime_statuses(&self) -> HashMap<String, McpServerRuntimeState> {
        let pool_ids: HashMap<String, Arc<Mutex<LiveMcpConnection>>> = {
            let pool = self.pool.read().await;
            pool.iter().map(|(k, v)| (k.clone(), Arc::clone(v))).collect()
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

    async fn get_or_connect(&self, server: &ManagedMcpServer) -> Result<Arc<Mutex<LiveMcpConnection>>> {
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
        let mut all_tools: Vec<CachedMcpTool> = Vec::new();
        let mut cursor: Option<String> = None;

        loop {
            let params = cursor.as_ref().map(|c| json!({ "cursor": c }));
            let result = {
                let mut conn = conn_arc.lock().await;
                conn.request("tools/list", params, timeout).await
            };
            let res_val = match result {
                Ok(v) => v,
                Err(err) => {
                    let _ = self.disconnect_server(server_id).await;
                    let _guard = self.cache_lock.lock().await;
                    let mut cache = load_mcp_cache(&self.asset_paths)?;
                    cache
                        .servers
                        .entry(server_id.to_string())
                        .or_default()
                        .last_error = Some(err.to_string());
                    let _ = save_mcp_cache(&self.asset_paths, &cache);
                    drop(_guard);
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

            if let Some(tools) = res_val.get("tools").and_then(Value::as_array) {
                for t in tools {
                    let Some(name) = t.get("name").and_then(Value::as_str) else {
                        continue;
                    };
                    let description = t
                        .get("description")
                        .and_then(Value::as_str)
                        .map(str::to_string);
                    let input_schema = t
                        .get("inputSchema")
                        .or_else(|| t.get("input_schema"))
                        .cloned()
                        .unwrap_or_else(|| json!({ "type": "object" }));
                    all_tools.push(CachedMcpTool {
                        name: name.to_string(),
                        description,
                        input_schema,
                    });
                }
            }
            cursor = res_val
                .get("nextCursor")
                .and_then(Value::as_str)
                .map(str::to_string);
            if cursor.is_none() {
                break;
            }
        }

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

    fn server_allowed_for_peer(server: &ManagedMcpServer, peer_id: Option<&str>) -> bool {
        match peer_id.map(str::trim).filter(|s| !s.is_empty()) {
            Some(peer) => server.enabled_peers.contains(&peer.to_ascii_lowercase()),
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

        // Lazily auto-warm ALL uncached servers matching peer_id + optional filter_srv concurrently
        let uncached_ids: Vec<String> = lib
            .servers
            .iter()
            .filter(|(id, srv)| {
                Self::server_allowed_for_peer(srv, peer_id)
                    && filter_srv.is_none_or(|target| id.as_str() == target)
                    && !cache.servers.contains_key(id.as_str())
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
            if let Some(target) = filter_srv {
                if id != target {
                    continue;
                }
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
                            t.description
                                .as_deref()
                                .unwrap_or("")
                                .to_ascii_lowercase()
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
        if !cache.servers.contains_key(server_id) {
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

        // Try once; if pooled connection died unexpectedly, reconnect once and retry
        let conn_arc = self.get_or_connect(&server).await?;
        let first_attempt = {
            let mut conn = conn_arc.lock().await;
            conn.request("tools/call", Some(params.clone()), timeout).await
        };

        let result = match first_attempt {
            Ok(v) => v,
            Err(FlockError::Internal(_)) => {
                let _ = self.disconnect_server(server_id).await;
                let fresh = self.get_or_connect(&server).await?;
                let mut conn = fresh.lock().await;
                conn.request("tools/call", Some(params), timeout).await?
            }
            Err(e) => return Err(e),
        };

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
