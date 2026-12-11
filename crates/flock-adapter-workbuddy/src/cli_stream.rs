//! Headless WorkBuddy built-in CLI (`Electron` + `cli/bin/codebuddy`) command builder,
//! scoped `--mcp-config` RAII generator, required env builder, and Claude-compatible
//! `--output-format stream-json` NDJSON stream parser.
//!
//! Strictly Zero-Interference:
//! - NEVER passes `--model`, `--provider`, `--api-key`, `--settings`, or `--permission-mode`.
//! - Passes `--mcp-config <temp_peer_mcp.json>` (cleaned up via RAII [`TempPeerMcpConfig`])
//!   so `workbuddy_cli` / `workbuddy_ai_cli` report their true `peer_id` without clobbering
//!   `~/.workbuddy/mcp.json` or `~/.workbuddy-ai/mcp.json`.
//! - Surfaces `"Authentication required. Please use /login"` clearly without ever touching
//!   `keyblob`, `wbipc`, or `CodeBuddyExtension/` auth files.

use crate::layout::{WorkBuddyCliLauncher, WorkBuddyLayout};
use flock_core::{FlockError, Result, StreamDeltaKind, StreamDeltaPayload, WsUiEvent};
use serde_json::{Map, Value};
use std::collections::{HashMap, HashSet};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;
use tempfile::NamedTempFile;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, BufReader};
use tokio::process::Command;
use tokio::sync::broadcast;

/// Default headless WorkBuddy CLI execution timeout (5 minutes).
pub const DEFAULT_WORKBUDDY_CLI_TIMEOUT: Duration = Duration::from_secs(300);

/// Canonical 9 Flock MCP tools allowed during headless WorkBuddy CLI runs.
pub const WORKBUDDY_FLOCK_MCP_ALLOWED_TOOLS: &str = "mcp__flock__flock_roster,mcp__flock__flock_list_sessions,mcp__flock__flock_sessiongraph,mcp__flock__flock_send,mcp__flock__flock_room_history,mcp__flock__flock_report_status,mcp__flock__flock_mcp_list,mcp__flock__flock_mcp_schema,mcp__flock__flock_mcp_call";

/// Safe read-only built-in tools additionally allowed in headless WorkBuddy CLI runs.
pub const WORKBUDDY_READONLY_BUILTIN_TOOLS: &str = "Read,Glob,Grep";

/// Exact error substring emitted by WorkBuddy CLI when user authentication is missing/expired.
pub const WORKBUDDY_AUTH_REQUIRED_MARKER: &str = "Authentication required. Please use /login";

/// Returns the canonical `--allowedTools` CSV list for headless WorkBuddy CLI runs.
pub fn workbuddy_headless_allowed_tools() -> String {
    format!("{WORKBUDDY_FLOCK_MCP_ALLOWED_TOOLS},{WORKBUDDY_READONLY_BUILTIN_TOOLS}")
}

/// RAII-managed temporary `--mcp-config` JSON file routing a headless CLI peer
/// (`workbuddy_cli` or `workbuddy_ai_cli`) to its true `peer_id` without mutating `mcp.json`.
pub struct TempPeerMcpConfig {
    file: NamedTempFile,
}

impl TempPeerMcpConfig {
    /// Creates a temporary `--mcp-config` JSON file on disk with `0o600` permissions (on Unix).
    /// Automatically deleted when the returned guard is dropped.
    pub fn create(flock_addr: &str, peer_id: &str, token: Option<&str>) -> Result<Self> {
        let mut url = format!("http://{flock_addr}/mcp?peer={peer_id}");
        if let Some(tok) = token.map(str::trim).filter(|s| !s.is_empty()) {
            url.push_str(&format!("&token={tok}"));
        }

        let mut flock_obj = Map::new();
        flock_obj.insert("type".to_string(), Value::String("http".to_string()));
        flock_obj.insert("url".to_string(), Value::String(url));

        let mut servers = Map::new();
        servers.insert("flock".to_string(), Value::Object(flock_obj));

        let mut root = Map::new();
        root.insert("mcpServers".to_string(), Value::Object(servers));

        let mut file = tempfile::Builder::new()
            .prefix("flock-workbuddy-mcp-")
            .suffix(".json")
            .tempfile()?;
        let payload = serde_json::to_vec_pretty(&Value::Object(root))?;
        file.write_all(&payload)?;
        file.write_all(b"\n")?;
        file.flush()?;

        Ok(Self { file })
    }

    pub fn path(&self) -> &Path {
        self.file.path()
    }
}

/// Mode for headless WorkBuddy CLI invocation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WorkBuddyCliMode {
    New { cwd: Option<String> },
    Resume {
        session_id: String,
        cwd: Option<String>,
    },
}

impl WorkBuddyCliMode {
    pub fn cwd(&self) -> Option<&str> {
        match self {
            Self::New { cwd } | Self::Resume { cwd, .. } => {
                cwd.as_deref().map(str::trim).filter(|s| !s.is_empty())
            }
        }
    }
}

/// Execution target for headless WorkBuddy CLI (either unpacked app launcher or direct binary override).
#[derive(Debug, Clone)]
pub enum WorkBuddyCliExec {
    Launcher(WorkBuddyCliLauncher),
    DirectBinary(PathBuf),
}

/// Builds the required headless environment variables for WorkBuddy CLI execution:
/// - `ELECTRON_RUN_AS_NODE=1`
/// - `CODEBUDDY_FORCE_LITE_WB_BUNDLE=1`
/// - `CODEBUDDY_CONFIG_DIR=<workbuddy_home>`
/// - `ACC_PRODUCT_CONFIG_PATH=<newest snapshot or fallback product.json>` (when resolved)
pub fn build_workbuddy_env(
    layout: &WorkBuddyLayout,
    resources_dir: Option<&Path>,
) -> Vec<(&'static str, String)> {
    let mut env = vec![
        ("ELECTRON_RUN_AS_NODE", "1".to_string()),
        ("CODEBUDDY_FORCE_LITE_WB_BUNDLE", "1".to_string()),
        (
            "CODEBUDDY_CONFIG_DIR",
            layout.workbuddy_home.to_string_lossy().into_owned(),
        ),
    ];
    if let Some(cfg_path) = layout.resolve_acc_product_config_path(resources_dir) {
        env.push((
            "ACC_PRODUCT_CONFIG_PATH",
            cfg_path.to_string_lossy().into_owned(),
        ));
    }
    env
}

/// Builds argv for headless WorkBuddy CLI:
/// `-p --output-format stream-json --verbose --include-partial-messages [--resume <sid>]
/// [--add-dir <cwd>] --allowedTools <9 mcp__flock__* + Read,Glob,Grep> --mcp-config <temp_peer_mcp.json> <prompt>`.
///
/// Zero-Interference Invariant: NEVER emits `--model`, `--provider`, or API keys.
pub fn build_workbuddy_args(
    mode: &WorkBuddyCliMode,
    mcp_config_path: &Path,
    prompt: &str,
) -> Vec<String> {
    let mut args = vec![
        "-p".to_string(),
        "--output-format".to_string(),
        "stream-json".to_string(),
        "--verbose".to_string(),
        "--include-partial-messages".to_string(),
    ];

    if let WorkBuddyCliMode::Resume { session_id, .. } = mode {
        args.push("--resume".to_string());
        args.push(session_id.trim().to_string());
    }

    if let Some(dir) = mode.cwd() {
        args.push("--add-dir".to_string());
        args.push(dir.to_string());
    }

    args.push("--allowedTools".to_string());
    args.push(workbuddy_headless_allowed_tools());
    args.push("--mcp-config".to_string());
    args.push(mcp_config_path.to_string_lossy().into_owned());

    if prompt.starts_with('-') {
        args.push("--".to_string());
    }
    args.push(prompt.to_string());
    args
}

/// Aggregated result returned after parsing a full WorkBuddy `stream-json` NDJSON stream.
#[derive(Debug, Clone)]
pub struct WorkBuddyStreamSummary {
    pub session_id: Option<String>,
    pub final_response: Option<String>,
    pub is_error: bool,
    pub error_message: Option<String>,
}

/// Incremental NDJSON parser for Claude-compatible WorkBuddy `--output-format stream-json`.
#[derive(Debug)]
pub struct WorkBuddyStreamParser {
    peer_id: String,
    session_id: String,
    room_id: Option<String>,
    message_id: Option<String>,
    discovered_session_id: Option<String>,
    parsed_any_json: bool,
    emitted_any_delta: bool,
    saw_partial_stream: bool,
    blocks: HashMap<usize, (Option<String>, Option<String>)>,
    streamed_tool_starts: HashSet<String>,
    streamed_tool_inputs: HashSet<String>,
    streamed_text_buf: String,
    text_chunks: Vec<String>,
    authoritative_result: Option<String>,
    is_error: bool,
    error_message: Option<String>,
}

impl WorkBuddyStreamParser {
    pub fn new(
        peer_id: impl Into<String>,
        session_id: impl Into<String>,
        room_id: Option<String>,
        message_id: Option<String>,
    ) -> Self {
        Self {
            peer_id: peer_id.into(),
            session_id: session_id.into(),
            room_id,
            message_id,
            discovered_session_id: None,
            parsed_any_json: false,
            emitted_any_delta: false,
            saw_partial_stream: false,
            blocks: HashMap::new(),
            streamed_tool_starts: HashSet::new(),
            streamed_tool_inputs: HashSet::new(),
            streamed_text_buf: String::new(),
            text_chunks: Vec::new(),
            authoritative_result: None,
            is_error: false,
            error_message: None,
        }
    }

    pub fn discovered_session_id(&self) -> Option<&str> {
        self.discovered_session_id.as_deref()
    }

    pub fn parsed_any_json(&self) -> bool {
        self.parsed_any_json
    }

    pub fn emitted_any_delta(&self) -> bool {
        self.emitted_any_delta
    }

    /// Parses one NDJSON stdout line and emits zero or more [`StreamDeltaPayload`]s.
    pub fn parse_line(&mut self, line: &str) -> Vec<StreamDeltaPayload> {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            return Vec::new();
        }
        let Ok(val) = serde_json::from_str::<Value>(trimmed) else {
            return Vec::new();
        };
        self.parsed_any_json = true;

        if let Some(sid) = extract_session_id(&val) {
            self.discovered_session_id = Some(sid.clone());
            self.session_id = sid;
        }

        let mut deltas = Vec::new();

        if val.get("is_error").and_then(Value::as_bool) == Some(true) {
            self.is_error = true;
            if let Some(err) = extract_error_text(&val) {
                self.error_message = Some(err);
            }
        }

        let ev_type = val.get("type").and_then(Value::as_str).unwrap_or("");

        if ev_type == "error" {
            let err =
                extract_error_text(&val).unwrap_or_else(|| "workbuddy stream error".to_string());
            self.is_error = true;
            self.error_message = Some(err.clone());
            let mut delta = self.make_delta(StreamDeltaKind::Status, err);
            delta.is_error = Some(true);
            deltas.push(delta);
            self.emitted_any_delta = true;
            return deltas;
        }

        if ev_type == "stream_event" {
            let Some(ev) = val.get("event") else {
                return deltas;
            };
            self.saw_partial_stream = true;
            let inner_type = ev.get("type").and_then(Value::as_str).unwrap_or("");
            let index = ev.get("index").and_then(Value::as_u64).unwrap_or(0) as usize;
            match inner_type {
                "content_block_start" => {
                    if let Some(cb) = ev.get("content_block")
                        && cb.get("type").and_then(Value::as_str) == Some("tool_use")
                    {
                        let call_id = cb.get("id").and_then(Value::as_str).map(str::to_string);
                        let name = cb.get("name").and_then(Value::as_str).map(str::to_string);
                        self.blocks.insert(index, (call_id.clone(), name.clone()));
                        if let Some(ref cid) = call_id {
                            self.streamed_tool_starts.insert(cid.clone());
                        }
                        let mut delta = self.make_delta(StreamDeltaKind::ToolCall, String::new());
                        delta.call_id = call_id;
                        delta.tool_name = name;
                        deltas.push(delta);
                    }
                }
                "content_block_delta" => {
                    if let Some(delta_obj) = ev.get("delta") {
                        match delta_obj.get("type").and_then(Value::as_str).unwrap_or("") {
                            "text_delta" => {
                                if let Some(t) = delta_obj.get("text").and_then(Value::as_str)
                                    && !t.is_empty()
                                {
                                    self.streamed_text_buf.push_str(t);
                                    deltas.push(
                                        self.make_delta(StreamDeltaKind::Text, t.to_string()),
                                    );
                                }
                            }
                            "thinking_delta" => {
                                if let Some(t) = delta_obj.get("thinking").and_then(Value::as_str)
                                    && !t.is_empty()
                                {
                                    deltas.push(
                                        self.make_delta(StreamDeltaKind::Thinking, t.to_string()),
                                    );
                                }
                            }
                            "input_json_delta" => {
                                if let Some(partial) =
                                    delta_obj.get("partial_json").and_then(Value::as_str)
                                    && !partial.is_empty()
                                {
                                    let (call_id, tool_name) = self
                                        .blocks
                                        .get(&index)
                                        .cloned()
                                        .unwrap_or((None, None));
                                    if let Some(ref cid) = call_id {
                                        self.streamed_tool_inputs.insert(cid.clone());
                                    }
                                    let mut delta =
                                        self.make_delta(StreamDeltaKind::ToolCall, String::new());
                                    delta.call_id = call_id;
                                    delta.tool_name = tool_name;
                                    delta.tool_input = Some(partial.to_string());
                                    deltas.push(delta);
                                }
                            }
                            _ => {}
                        }
                    }
                }
                _ => {}
            }
            if !deltas.is_empty() {
                self.emitted_any_delta = true;
            }
            return deltas;
        }

        if ev_type == "result" {
            if !self.is_error
                && let Some(res) = extract_text_from_fields(&val, &["result", "response", "text"])
            {
                if !self.saw_partial_stream && self.text_chunks.is_empty() {
                    deltas.push(self.make_delta(StreamDeltaKind::Text, res.clone()));
                    self.emitted_any_delta = true;
                }
                self.authoritative_result = Some(res);
            }
            return deltas;
        }

        if ev_type == "assistant" {
            if let Some(blocks) = val
                .get("message")
                .and_then(|m| m.get("content"))
                .and_then(Value::as_array)
            {
                for block in blocks {
                    match block.get("type").and_then(Value::as_str).unwrap_or("") {
                        "thinking" => {
                            if !self.saw_partial_stream
                                && let Some(t) = block
                                    .get("thinking")
                                    .or_else(|| block.get("text"))
                                    .and_then(Value::as_str)
                                && !t.trim().is_empty()
                            {
                                deltas.push(
                                    self.make_delta(StreamDeltaKind::Thinking, t.to_string()),
                                );
                            }
                        }
                        "tool_use" => {
                            let call_id =
                                block.get("id").and_then(Value::as_str).map(str::to_string);
                            let name = block
                                .get("name")
                                .and_then(Value::as_str)
                                .unwrap_or("tool")
                                .to_string();
                            let already_input = call_id
                                .as_deref()
                                .is_some_and(|cid| self.streamed_tool_inputs.contains(cid));
                            let already_started = call_id
                                .as_deref()
                                .is_some_and(|cid| self.streamed_tool_starts.contains(cid));
                            if !already_input {
                                let input_str = block.get("input").and_then(|v| {
                                    if v.is_null() {
                                        None
                                    } else if let Some(s) = v.as_str() {
                                        Some(s.to_string())
                                    } else {
                                        serde_json::to_string(v).ok()
                                    }
                                });
                                if !already_started || input_str.is_some() {
                                    if let Some(ref cid) = call_id {
                                        self.streamed_tool_starts.insert(cid.clone());
                                        if input_str.is_some() {
                                            self.streamed_tool_inputs.insert(cid.clone());
                                        }
                                    }
                                    let mut delta =
                                        self.make_delta(StreamDeltaKind::ToolCall, String::new());
                                    delta.call_id = call_id;
                                    delta.tool_name = Some(name);
                                    delta.tool_input = input_str;
                                    deltas.push(delta);
                                }
                            }
                        }
                        "text" => {
                            if let Some(t) = block.get("text").and_then(Value::as_str)
                                && !t.trim().is_empty()
                            {
                                self.text_chunks.push(t.to_string());
                                if !self.saw_partial_stream {
                                    deltas.push(
                                        self.make_delta(StreamDeltaKind::Text, t.to_string()),
                                    );
                                }
                            }
                        }
                        _ => {}
                    }
                }
            }
            if !deltas.is_empty() {
                self.emitted_any_delta = true;
            }
            return deltas;
        }

        if ev_type == "user" {
            if let Some(blocks) = val
                .get("message")
                .and_then(|m| m.get("content"))
                .and_then(Value::as_array)
            {
                for block in blocks {
                    if block.get("type").and_then(Value::as_str) == Some("tool_result") {
                        let call_id = block
                            .get("tool_use_id")
                            .and_then(Value::as_str)
                            .map(str::to_string);
                        let output = block
                            .get("content")
                            .map(extract_any_text)
                            .unwrap_or_default();
                        let is_error = block.get("is_error").and_then(Value::as_bool);
                        let mut delta =
                            self.make_delta(StreamDeltaKind::ToolResult, String::new());
                        delta.call_id = call_id;
                        delta.tool_output = Some(output);
                        delta.is_error = is_error;
                        deltas.push(delta);
                    }
                }
            }
            if !deltas.is_empty() {
                self.emitted_any_delta = true;
            }
            return deltas;
        }

        if let Some(res) = extract_text_from_fields(&val, &["result", "response"]) {
            self.authoritative_result = Some(res);
        }

        if !deltas.is_empty() {
            self.emitted_any_delta = true;
        }
        deltas
    }

    fn make_delta(&self, kind: StreamDeltaKind, delta: String) -> StreamDeltaPayload {
        StreamDeltaPayload {
            peer_id: self.peer_id.clone(),
            session_id: self.session_id.clone(),
            room_id: self.room_id.clone(),
            message_id: self.message_id.clone(),
            kind,
            delta,
            call_id: None,
            tool_name: None,
            tool_input: None,
            tool_output: None,
            is_error: None,
        }
    }

    /// Consumes the parser and returns the final [`WorkBuddyStreamSummary`].
    pub fn finish(self) -> WorkBuddyStreamSummary {
        let final_response = self
            .authoritative_result
            .or_else(|| {
                if !self.text_chunks.is_empty() {
                    Some(self.text_chunks.join("\n"))
                } else if !self.streamed_text_buf.trim().is_empty() {
                    Some(self.streamed_text_buf)
                } else {
                    None
                }
            })
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());

        WorkBuddyStreamSummary {
            session_id: self.discovered_session_id,
            final_response,
            is_error: self.is_error,
            error_message: self.error_message,
        }
    }
}

/// Outcome returned by [`run_workbuddy_cli`].
#[derive(Debug, Clone)]
pub struct WorkBuddyCliRunOutcome {
    pub session_id: Option<String>,
    pub reply_text: Option<String>,
}

/// Checks whether CLI output contains `"Authentication required. Please use /login"` and
/// formats a clear actionable error (never touching `keyblob`, `wbipc`, or `CodeBuddyExtension/`).
pub fn format_workbuddy_auth_error(peer_id: &str, detail: &str) -> Option<FlockError> {
    if detail.contains(WORKBUDDY_AUTH_REQUIRED_MARKER) {
        return Some(FlockError::PermissionDenied(format!(
            "{peer_id} requires sign-in ({WORKBUDDY_AUTH_REQUIRED_MARKER}): open the WorkBuddy app or run `/login` in WorkBuddy CLI to authenticate (Flock never modifies keyblob, wbipc, or CodeBuddyExtension auth files)"
        )));
    }
    None
}

/// Executes headless WorkBuddy CLI (`Electron` + `cli/bin/codebuddy`, or direct binary override)
/// with required env vars and a scoped RAII `--mcp-config` file, streaming parsed
/// [`StreamDeltaPayload`] events to `ui_tx` and firing `on_session_discovered` on `system:init`.
#[allow(clippy::too_many_arguments)]
pub async fn run_workbuddy_cli(
    exec: &WorkBuddyCliExec,
    layout: &WorkBuddyLayout,
    mode: &WorkBuddyCliMode,
    prompt: &str,
    peer_id: &str,
    initial_session_id: &str,
    flock_addr: &str,
    auth_token: Option<&str>,
    room_id: Option<String>,
    message_id: Option<String>,
    ui_tx: Option<&broadcast::Sender<WsUiEvent>>,
    on_session_discovered: Option<&(dyn Fn(&str) + Send + Sync)>,
    timeout: Duration,
) -> Result<WorkBuddyCliRunOutcome> {
    let mcp_cfg = TempPeerMcpConfig::create(flock_addr, peer_id, auth_token)?;
    let cli_args = build_workbuddy_args(mode, mcp_cfg.path(), prompt);

    let (program, spawn_args, resources_dir) = match exec {
        WorkBuddyCliExec::Launcher(launcher) => {
            let mut full_args = vec![launcher.cli_script.to_string_lossy().into_owned()];
            full_args.extend(cli_args);
            (
                launcher.executable.clone(),
                full_args,
                Some(launcher.resources_dir.as_path()),
            )
        }
        WorkBuddyCliExec::DirectBinary(bin) => (bin.clone(), cli_args, None),
    };

    let mut cmd = Command::new(&program);
    cmd.args(&spawn_args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);

    for (k, v) in build_workbuddy_env(layout, resources_dir) {
        cmd.env(k, v);
    }

    #[cfg(windows)]
    {
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }

    if let Some(dir) = mode.cwd() {
        let p = Path::new(dir);
        if p.is_dir() {
            cmd.current_dir(p);
        }
    }

    let mut child = cmd.spawn().map_err(|e| {
        FlockError::Internal(format!(
            "failed to spawn {peer_id} CLI ({}): {e}",
            program.display()
        ))
    })?;

    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| FlockError::Internal(format!("{peer_id} stdout pipe unavailable")))?;
    let stderr = child.stderr.take();

    let stderr_task = tokio::spawn(async move {
        let mut buf = Vec::new();
        if let Some(mut err) = stderr {
            let mut chunk = [0u8; 4096];
            while let Ok(n) = err.read(&mut chunk).await {
                if n == 0 {
                    break;
                }
                if buf.len() < 256 * 1024 {
                    let remaining = (256usize * 1024).saturating_sub(buf.len());
                    buf.extend_from_slice(&chunk[..n.min(remaining)]);
                }
            }
        }
        String::from_utf8_lossy(&buf).into_owned()
    });

    let mut parser = WorkBuddyStreamParser::new(
        peer_id,
        initial_session_id,
        room_id.clone(),
        message_id.clone(),
    );
    let mut raw_stdout = String::new();
    let mut last_notified_sid: Option<String> = None;
    let ui_tx_clone = ui_tx.cloned();

    let stream_fut = async {
        let mut lines = BufReader::new(stdout).lines();
        while let Some(line) = lines.next_line().await? {
            if !raw_stdout.is_empty() {
                raw_stdout.push('\n');
            }
            raw_stdout.push_str(&line);
            let deltas = parser.parse_line(&line);
            if let Some(sid) = parser.discovered_session_id()
                && last_notified_sid.as_deref() != Some(sid)
            {
                last_notified_sid = Some(sid.to_string());
                if let Some(cb) = on_session_discovered {
                    cb(sid);
                }
            }
            if let Some(ref tx) = ui_tx_clone {
                for delta in deltas {
                    let _ = tx.send(WsUiEvent::StreamDelta(delta));
                }
            }
        }
        child.wait().await
    };

    let status = match tokio::time::timeout(timeout, stream_fut).await {
        Ok(Ok(status)) => status,
        Ok(Err(e)) => {
            let _ = child.kill().await;
            stderr_task.abort();
            return Err(FlockError::Internal(format!(
                "{peer_id} process wait error: {e}"
            )));
        }
        Err(_) => {
            let _ = child.kill().await;
            stderr_task.abort();
            return Err(FlockError::Internal(format!(
                "{peer_id} CLI timed out after {}s",
                timeout.as_secs()
            )));
        }
    };

    let stderr_text = stderr_task.await.unwrap_or_default();
    drop(mcp_cfg);

    if let Some(auth_err) = format_workbuddy_auth_error(
        peer_id,
        &format!(
            "{}\n{}\n{}",
            parser.error_message.as_deref().unwrap_or(""),
            stderr_text,
            raw_stdout
        ),
    ) {
        return Err(auth_err);
    }

    if !status.success() {
        let parsed_err = parser.error_message.clone();
        let detail = parsed_err
            .filter(|s| !s.trim().is_empty())
            .or_else(|| first_non_empty_excerpt(&stderr_text))
            .or_else(|| first_non_empty_excerpt(&raw_stdout))
            .unwrap_or_else(|| format!("exit status {status}"));
        return Err(FlockError::Internal(format!(
            "{peer_id} CLI failed: {detail}"
        )));
    }

    let parsed_any_json = parser.parsed_any_json();
    let emitted_any_delta = parser.emitted_any_delta();
    let summary = parser.finish();

    if summary.is_error {
        let detail = summary
            .error_message
            .filter(|s| !s.trim().is_empty())
            .or_else(|| first_non_empty_excerpt(&stderr_text))
            .unwrap_or_else(|| format!("{peer_id} CLI reported stream error"));
        if let Some(auth_err) = format_workbuddy_auth_error(peer_id, &detail) {
            return Err(auth_err);
        }
        return Err(FlockError::Internal(format!(
            "{peer_id} CLI failed: {detail}"
        )));
    }

    let final_reply = if !parsed_any_json {
        let trimmed = raw_stdout.trim();
        if trimmed.is_empty() {
            None
        } else {
            if !emitted_any_delta && let Some(tx) = ui_tx {
                let _ = tx.send(WsUiEvent::StreamDelta(StreamDeltaPayload {
                    peer_id: peer_id.to_string(),
                    session_id: initial_session_id.to_string(),
                    room_id,
                    message_id,
                    kind: StreamDeltaKind::Text,
                    delta: trimmed.to_string(),
                    call_id: None,
                    tool_name: None,
                    tool_input: None,
                    tool_output: None,
                    is_error: None,
                }));
            }
            Some(trimmed.to_string())
        }
    } else {
        summary.final_response
    };

    Ok(WorkBuddyCliRunOutcome {
        session_id: summary.session_id,
        reply_text: final_reply,
    })
}

fn extract_session_id(val: &Value) -> Option<String> {
    val.get("session_id")
        .or_else(|| val.get("sessionId"))
        .or_else(|| val.get("conversation_id"))
        .or_else(|| val.get("conversationId"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

fn extract_any_text(val: &Value) -> String {
    if val.is_null() {
        return String::new();
    }
    if let Some(s) = val.as_str() {
        return s.to_string();
    }
    serde_json::to_string(val).unwrap_or_default()
}

fn extract_text_from_fields(val: &Value, fields: &[&str]) -> Option<String> {
    for key in fields {
        if let Some(v) = val.get(*key) {
            let s = extract_any_text(v);
            if !s.trim().is_empty() {
                return Some(s);
            }
        }
    }
    None
}

fn extract_error_text(val: &Value) -> Option<String> {
    if let Some(err) = val.get("error") {
        if let Some(s) = err.as_str()
            && !s.trim().is_empty()
        {
            return Some(s.trim().to_string());
        }
        if let Some(msg) = err.get("message").and_then(Value::as_str)
            && !msg.trim().is_empty()
        {
            return Some(msg.trim().to_string());
        }
    }
    if let Some(errors) = val.get("errors").and_then(Value::as_array) {
        let joined: Vec<&str> = errors.iter().filter_map(Value::as_str).collect();
        if !joined.is_empty() {
            return Some(joined.join("; "));
        }
    }
    if let Some(res) = val.get("result").and_then(Value::as_str)
        && !res.trim().is_empty()
    {
        return Some(res.trim().to_string());
    }
    val.get("message")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

fn first_non_empty_excerpt(text: &str) -> Option<String> {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return None;
    }
    Some(trimmed.chars().take(400).collect())
}
