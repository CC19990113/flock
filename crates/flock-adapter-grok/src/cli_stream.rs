//! Headless Grok Build / Cursor Agent CLI command builder, Windows `.cmd` shim unwrapper,
//! and `--output-format stream-json --stream-partial-output` NDJSON stream parser.
//!
//! Strictly Zero-Interference:
//! - NEVER passes `--model`, `--api-key`, `--endpoint`/`-e`, or provider overrides.
//! - Uses `agent -p --output-format stream-json --stream-partial-output --approve-mcps --trust
//!   [--workspace <cwd>] [--add-dir <cwd>] [--resume <session_id>] "<prompt>"`
//!   (prepending `"agent"` when invoking the `grok-build` / `cursor` app wrapper).

use crate::layout::{is_app_wrapper_binary, is_windows_batch_file, unwrap_windows_cmd_shim};
use flock_core::{FlockError, Result, StreamDeltaKind, StreamDeltaPayload, WsUiEvent};
use serde_json::Value;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::process::Command;
use tokio::sync::broadcast;

/// Default headless Grok Build CLI execution timeout (5 minutes).
pub const DEFAULT_GROK_CLI_TIMEOUT: Duration = Duration::from_secs(300);

/// Mode for headless Grok Build CLI (`agent -p`) invocation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GrokCliMode {
    New {
        cwd: Option<String>,
    },
    Resume {
        session_id: String,
        cwd: Option<String>,
    },
}

impl GrokCliMode {
    pub fn cwd(&self) -> Option<&str> {
        match self {
            Self::New { cwd } | Self::Resume { cwd, .. } => {
                cwd.as_deref().map(str::trim).filter(|s| !s.is_empty())
            }
        }
    }
}

/// Builds argv for headless Grok Build / Cursor Agent CLI invocation.
///
/// Per-invocation model override: only emits `--model <m>` when `model` is explicitly provided;
/// never modifies local config files, and never emits `--api-key`, `--endpoint`, `-e`,
/// or provider overrides.
pub fn build_grok_args(
    mode: &GrokCliMode,
    prompt: &str,
    use_wrapper_subcommand: bool,
    use_stdin: bool,
    skip_permissions: bool,
) -> Vec<String> {
    build_grok_args_with_model(
        mode,
        prompt,
        use_wrapper_subcommand,
        use_stdin,
        skip_permissions,
        None,
    )
}

pub fn build_grok_args_with_model(
    mode: &GrokCliMode,
    prompt: &str,
    use_wrapper_subcommand: bool,
    use_stdin: bool,
    skip_permissions: bool,
    model: Option<&str>,
) -> Vec<String> {
    let mut args = Vec::new();
    if use_wrapper_subcommand {
        args.push("agent".to_string());
    }
    args.extend([
        "-p".to_string(),
        "--output-format".to_string(),
        "stream-json".to_string(),
        "--stream-partial-output".to_string(),
        "--approve-mcps".to_string(),
        "--trust".to_string(),
    ]);
    if let Some(m) = model.map(str::trim).filter(|s| !s.is_empty()) {
        args.push("--model".to_string());
        args.push(m.to_string());
    }
    if skip_permissions {
        args.push("--force".to_string());
    }

    if let Some(dir) = mode.cwd() {
        args.push("--workspace".to_string());
        args.push(dir.to_string());
        args.push("--add-dir".to_string());
        args.push(dir.to_string());
    }

    if let GrokCliMode::Resume { session_id, .. } = mode {
        args.push("--resume".to_string());
        args.push(session_id.trim().to_string());
    }

    if !use_stdin {
        if prompt.starts_with('-') {
            args.push("--".to_string());
        }
        args.push(prompt.to_string());
    }

    args
}

/// Aggregated result returned after parsing a full `agent -p --output-format stream-json` stream.
#[derive(Debug, Clone)]
pub struct GrokStreamSummary {
    pub session_id: Option<String>,
    pub final_response: Option<String>,
    pub is_error: bool,
    pub error_message: Option<String>,
}

/// Incremental NDJSON parser for `agent -p --output-format stream-json --stream-partial-output`.
#[derive(Debug)]
pub struct GrokStreamParser {
    peer_id: String,
    session_id: String,
    room_id: Option<String>,
    message_id: Option<String>,
    discovered_session_id: Option<String>,
    parsed_any_json: bool,
    emitted_any_delta: bool,
    saw_thinking_delta: bool,
    saw_assistant_text: bool,
    text_chunks: Vec<String>,
    authoritative_result: Option<String>,
    is_error: bool,
    error_message: Option<String>,
}

impl GrokStreamParser {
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
            saw_thinking_delta: false,
            saw_assistant_text: false,
            text_chunks: Vec::new(),
            authoritative_result: None,
            is_error: false,
            error_message: None,
        }
    }

    /// Returns the discovered Grok Build `session_id`, if emitted by the stream (e.g. `system:init`).
    pub fn discovered_session_id(&self) -> Option<&str> {
        self.discovered_session_id.as_deref()
    }

    pub fn parsed_any_json(&self) -> bool {
        self.parsed_any_json
    }

    pub fn emitted_any_delta(&self) -> bool {
        self.emitted_any_delta
    }

    /// Parses one NDJSON stdout line from `agent --output-format stream-json` and emits
    /// zero or more [`StreamDeltaPayload`]s.
    pub fn parse_line(&mut self, line: &str) -> Vec<StreamDeltaPayload> {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            return Vec::new();
        }
        let Ok(val) = serde_json::from_str::<Value>(trimmed) else {
            return Vec::new();
        };
        if !val.is_object() {
            return Vec::new();
        }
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
        let subtype = val.get("subtype").and_then(Value::as_str).unwrap_or("");

        match ev_type {
            "error" => {
                let err =
                    extract_error_text(&val).unwrap_or_else(|| "grok stream error".to_string());
                self.is_error = true;
                self.error_message = Some(err.clone());
                let mut delta = self.make_delta(StreamDeltaKind::Status, err);
                delta.is_error = Some(true);
                deltas.push(delta);
            }
            "system" => {
                // `system:init` binds `session_id` above; surface status only for errors/timeouts.
                if subtype == "background_shell_timeout"
                    && let Some(msg) = extract_text_from_fields(&val, &["message", "text"])
                {
                    deltas.push(self.make_delta(StreamDeltaKind::Status, msg));
                }
            }
            "thinking" => {
                let text = val
                    .get("text")
                    .or_else(|| val.get("thinking"))
                    .and_then(Value::as_str)
                    .unwrap_or("");
                match subtype {
                    "delta" => {
                        if !text.is_empty() {
                            self.saw_thinking_delta = true;
                            deltas.push(self.make_delta(
                                StreamDeltaKind::Thinking,
                                text.to_string(),
                            ));
                        }
                    }
                    "completed" => {
                        if !self.saw_thinking_delta && !text.trim().is_empty() {
                            deltas.push(self.make_delta(
                                StreamDeltaKind::Thinking,
                                text.to_string(),
                            ));
                        }
                        self.saw_thinking_delta = false;
                    }
                    _ => {
                        if !text.trim().is_empty() {
                            deltas.push(self.make_delta(
                                StreamDeltaKind::Thinking,
                                text.to_string(),
                            ));
                        }
                    }
                }
            }
            "assistant" => {
                if let Some(blocks) = val
                    .get("message")
                    .and_then(|m| m.get("content"))
                    .and_then(Value::as_array)
                {
                    for block in blocks {
                        match block.get("type").and_then(Value::as_str).unwrap_or("") {
                            "thinking" => {
                                if let Some(t) = block
                                    .get("thinking")
                                    .or_else(|| block.get("text"))
                                    .and_then(Value::as_str)
                                    && !t.trim().is_empty()
                                {
                                    deltas.push(self.make_delta(
                                        StreamDeltaKind::Thinking,
                                        t.to_string(),
                                    ));
                                }
                            }
                            "text" => {
                                if let Some(t) = block.get("text").and_then(Value::as_str)
                                    && !t.is_empty()
                                {
                                    self.saw_assistant_text = true;
                                    self.text_chunks.push(t.to_string());
                                    deltas.push(
                                        self.make_delta(StreamDeltaKind::Text, t.to_string()),
                                    );
                                }
                            }
                            "tool_use" => {
                                let call_id = block
                                    .get("id")
                                    .and_then(Value::as_str)
                                    .map(str::to_string);
                                let name = block
                                    .get("name")
                                    .and_then(Value::as_str)
                                    .unwrap_or("tool")
                                    .to_string();
                                let input_str = block.get("input").and_then(serialize_compact_non_null);
                                let mut delta =
                                    self.make_delta(StreamDeltaKind::ToolCall, String::new());
                                delta.call_id = call_id;
                                delta.tool_name = Some(name);
                                delta.tool_input = input_str;
                                deltas.push(delta);
                            }
                            _ => {}
                        }
                    }
                }
            }
            "tool_call" => {
                if let Some(delta) = self.parse_tool_call_event(&val, subtype) {
                    deltas.push(delta);
                }
            }
            "result" => {
                if subtype == "error" {
                    self.is_error = true;
                    if let Some(err) = extract_error_text(&val) {
                        self.error_message = Some(err);
                    }
                }
                if !self.is_error
                    && let Some(res) = extract_text_from_fields(&val, &["result", "response", "text"])
                {
                    if !self.saw_assistant_text {
                        deltas.push(self.make_delta(StreamDeltaKind::Text, res.clone()));
                    }
                    self.authoritative_result = Some(res);
                }
            }
            _ => {
                if let Some(res) = extract_text_from_fields(&val, &["result", "response"]) {
                    self.authoritative_result = Some(res);
                }
            }
        }

        if !deltas.is_empty() {
            self.emitted_any_delta = true;
        }
        deltas
    }

    fn parse_tool_call_event(&self, val: &Value, subtype: &str) -> Option<StreamDeltaPayload> {
        let call_id = val
            .get("call_id")
            .or_else(|| val.get("callId"))
            .and_then(Value::as_str)
            .map(str::to_string);
        let tc_obj = val.get("tool_call").and_then(Value::as_object)?;
        let (oneof_key, inner) = extract_protobuf_tool_oneof(tc_obj)?;
        let tool_name = resolve_protobuf_tool_name(oneof_key, inner);
        let args_val = inner.get("args");

        if subtype == "completed" {
            let (tool_output, is_error) = extract_protobuf_tool_result(inner);
            let mut delta = self.make_delta(StreamDeltaKind::ToolResult, String::new());
            delta.call_id = call_id;
            delta.tool_name = Some(tool_name);
            delta.tool_output = tool_output;
            delta.is_error = is_error;
            Some(delta)
        } else {
            let tool_input = args_val.and_then(serialize_compact_non_null);
            let mut delta = self.make_delta(StreamDeltaKind::ToolCall, String::new());
            delta.call_id = call_id;
            delta.tool_name = Some(tool_name);
            delta.tool_input = tool_input;
            Some(delta)
        }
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

    /// Consumes the parser and returns the final [`GrokStreamSummary`].
    pub fn finish(self) -> GrokStreamSummary {
        let final_response = self
            .authoritative_result
            .or_else(|| {
                if !self.text_chunks.is_empty() {
                    Some(self.text_chunks.join(""))
                } else {
                    None
                }
            })
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());

        GrokStreamSummary {
            session_id: self.discovered_session_id,
            final_response,
            is_error: self.is_error,
            error_message: self.error_message,
        }
    }
}

/// Outcome returned by [`run_grok_cli`].
#[derive(Debug, Clone)]
pub struct GrokCliRunOutcome {
    pub session_id: Option<String>,
    pub reply_text: Option<String>,
}

/// Executes headless Grok Build CLI (`agent -p --output-format stream-json --stream-partial-output`)
/// as a subprocess, streaming parsed [`StreamDeltaPayload`] events to `ui_tx` as they arrive
/// and firing `on_session_discovered` immediately when `session_id` is observed (e.g. `system:init`).
#[allow(clippy::too_many_arguments)]
pub async fn run_grok_cli(
    grok_bin: &Path,
    search_dirs: &[PathBuf],
    mode: &GrokCliMode,
    prompt: &str,
    peer_id: &str,
    initial_session_id: &str,
    room_id: Option<String>,
    message_id: Option<String>,
    ui_tx: Option<&broadcast::Sender<WsUiEvent>>,
    on_session_discovered: Option<&(dyn Fn(&str) + Send + Sync)>,
    timeout: Duration,
    skip_permissions: bool,
    model: Option<&str>,
) -> Result<GrokCliRunOutcome> {
    let is_batch = is_windows_batch_file(grok_bin);
    let unwrapped = if is_batch {
        unwrap_windows_cmd_shim(grok_bin, search_dirs, cfg!(windows))
    } else {
        None
    };

    let use_stdin = cfg!(windows)
        && is_batch
        && unwrapped.is_none()
        && (prompt.contains('\n') || prompt.contains('\r'));

    let use_wrapper_subcommand = is_app_wrapper_binary(grok_bin);
    let raw_args = build_grok_args_with_model(
        mode,
        prompt,
        use_wrapper_subcommand,
        use_stdin,
        skip_permissions,
        model,
    );
    let (program, spawn_args) = match unwrapped {
        Some((prog, mut prefix_args)) => {
            prefix_args.extend(raw_args);
            (prog, prefix_args)
        }
        None => (grok_bin.to_path_buf(), raw_args),
    };

    let mut cmd = Command::new(&program);
    cmd.args(&spawn_args)
        .stdin(if use_stdin {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .env("FLOCK_WORKER_PEER", "grok")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);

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

    flock_core::subprocess::scrub_flock_internal_env(cmd.as_std_mut());
    let mut child = cmd.spawn().map_err(|e| {
        FlockError::Internal(format!(
            "failed to spawn grok CLI ({}): {e}",
            program.display()
        ))
    })?;

    let mut stdin_task = tokio::task::JoinSet::new();
    if use_stdin && let Some(mut child_stdin) = child.stdin.take() {
        let payload = prompt.to_string();
        stdin_task.spawn(async move {
            let _ = child_stdin.write_all(payload.as_bytes()).await;
            let _ = child_stdin.flush().await;
            drop(child_stdin);
        });
    }

    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| FlockError::Internal("grok stdout pipe unavailable".to_string()))?;
    let stderr = child.stderr.take();

    // Drain stderr concurrently (bounded to 256 KiB) so pipe buffers never deadlock.
    // Dropping the outer future also aborts the pipe reader.
    let mut stderr_task = tokio::task::JoinSet::new();
    stderr_task.spawn(async move {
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

    let mut parser = GrokStreamParser::new(
        peer_id,
        initial_session_id,
        room_id.clone(),
        message_id.clone(),
    );
    let mut raw_stdout = String::new();
    let mut last_notified_sid: Option<String> = None;
    let ui_tx_clone = ui_tx.cloned();

    let started = tokio::time::Instant::now();
    let overall_cap = flock_core::cli_wall_cap(timeout);
    let overall_deadline = started + overall_cap;
    // A descendant can inherit stderr and keep the pipe open past CLI exit.
    let finish_stderr = async move {
        let deadline =
            overall_deadline.min(tokio::time::Instant::now() + Duration::from_millis(250));
        match tokio::time::timeout_at(deadline, stderr_task.join_next()).await {
            Ok(Some(Ok(text))) => text,
            _ => {
                stderr_task.shutdown().await;
                String::new()
            }
        }
    };
    let mut idle_deadline = started + timeout;
    let mut lines = BufReader::new(stdout).lines();

    loop {
        let step_deadline = idle_deadline.min(overall_deadline);
        match tokio::time::timeout_at(step_deadline, lines.next_line()).await {
            Ok(Ok(Some(line))) => {
                idle_deadline = tokio::time::Instant::now() + timeout;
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
            Ok(Ok(None)) => break,
            Ok(Err(e)) => {
                let _ = tokio::time::timeout_at(overall_deadline, child.kill()).await;
                let _ = finish_stderr.await;
                return Err(FlockError::Internal(format!(
                    "grok process wait error: {e}"
                )));
            }
            Err(_) => {
                let now = tokio::time::Instant::now();
                let _ = tokio::time::timeout_at(overall_deadline, child.kill()).await;
                let _ = finish_stderr.await;
                if now >= overall_deadline {
                    return Err(FlockError::Internal(format!(
                        "grok CLI timed out after {}s overall",
                        overall_cap.as_secs()
                    )));
                }
                return Err(FlockError::Internal(format!(
                    "grok CLI timed out after {}s without output",
                    timeout.as_secs()
                )));
            }
        }
    }

    let now = tokio::time::Instant::now();
    let wait_deadline = idle_deadline
        .min(overall_deadline)
        .min(now + Duration::from_secs(30));
    let status = match tokio::time::timeout_at(wait_deadline, child.wait()).await {
        Ok(Ok(status)) => status,
        Ok(Err(e)) => {
            let _ = tokio::time::timeout_at(overall_deadline, child.kill()).await;
            let _ = finish_stderr.await;
            return Err(FlockError::Internal(format!(
                "grok process wait error: {e}"
            )));
        }
        Err(_) => {
            let _ = tokio::time::timeout_at(overall_deadline, child.kill()).await;
            let _ = finish_stderr.await;
            return Err(FlockError::Internal(format!(
                "grok CLI timed out after {}s waiting for exit",
                wait_deadline.saturating_duration_since(now).as_secs()
            )));
        }
    };

    let stderr_text = finish_stderr.await;

    if !status.success() {
        let parsed_err = parser.error_message.clone();
        let detail = parsed_err
            .filter(|s| !s.trim().is_empty())
            .or_else(|| first_non_empty_excerpt(&stderr_text))
            .or_else(|| first_non_empty_excerpt(&raw_stdout))
            .unwrap_or_else(|| format!("exit status {status}"));
        return Err(FlockError::Internal(format!(
            "grok CLI failed: {detail}"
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
            .unwrap_or_else(|| "grok CLI reported stream error".to_string());
        return Err(FlockError::Internal(format!(
            "grok CLI failed: {detail}"
        )));
    }

    // Fallback when a stub or non-JSON binary emits plain text instead of stream-json NDJSON.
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

    Ok(GrokCliRunOutcome {
        session_id: summary.session_id,
        reply_text: final_reply,
    })
}

fn extract_protobuf_tool_oneof(
    tc_obj: &serde_json::Map<String, Value>,
) -> Option<(&str, &Value)> {
    tc_obj
        .iter()
        .find(|(k, v)| {
            v.is_object() && (k.ends_with("ToolCall") || k.ends_with("_tool_call"))
        })
        .or_else(|| tc_obj.iter().find(|(_, v)| v.is_object()))
        .map(|(k, v)| (k.as_str(), v))
}

fn resolve_protobuf_tool_name(oneof_key: &str, inner: &Value) -> String {
    let args = inner.get("args");
    if oneof_key == "mcpToolCall" || oneof_key == "mcp_tool_call" {
        let tool = args
            .and_then(|a| {
                a.get("toolName")
                    .or_else(|| a.get("tool_name"))
                    .or_else(|| a.get("name"))
            })
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let provider = args
            .and_then(|a| {
                a.get("providerIdentifier")
                    .or_else(|| a.get("provider_identifier"))
                    .or_else(|| a.get("serverName"))
                    .or_else(|| a.get("server_name"))
            })
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty());

        return match (provider, tool) {
            (Some(p), Some(t)) if !t.starts_with("mcp__") => format!("mcp__{p}__{t}"),
            (_, Some(t)) => t.to_string(),
            (Some(p), None) => format!("mcp:{p}"),
            (None, None) => "mcp".to_string(),
        };
    }

    let base = oneof_key
        .strip_suffix("ToolCall")
        .or_else(|| oneof_key.strip_suffix("_tool_call"))
        .unwrap_or(oneof_key);
    if base.is_empty() {
        "tool".to_string()
    } else {
        base.to_string()
    }
}

fn extract_protobuf_tool_result(inner: &Value) -> (Option<String>, Option<bool>) {
    let Some(res) = inner.get("result") else {
        return (None, None);
    };
    if let Some(success) = res.get("success") {
        return (Some(extract_any_text(success)), Some(false));
    }
    for err_key in [
        "error",
        "failure",
        "rejected",
        "timeout",
        "spawnError",
        "permissionDenied",
    ] {
        if let Some(err_val) = res.get(err_key) {
            return (Some(extract_any_text(err_val)), Some(true));
        }
    }
    if res.is_null() {
        (None, None)
    } else {
        (Some(extract_any_text(res)), Some(false))
    }
}

fn serialize_compact_non_null(v: &Value) -> Option<String> {
    if v.is_null() {
        return None;
    }
    if let Some(s) = v.as_str() {
        return Some(s.to_string());
    }
    serde_json::to_string(v).ok()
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

#[cfg(all(test, unix))]
mod stderr_tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    #[tokio::test]
    async fn inherited_stderr_does_not_block_exit() {
        let dir = tempfile::tempdir().unwrap();
        let bin = dir.path().join("agent");
        std::fs::write(&bin, "#!/bin/sh\nsleep 4 >/dev/null &\necho done\n").unwrap();
        std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o700)).unwrap();
        let mode = GrokCliMode::New { cwd: None };
        let run = run_grok_cli(
            &bin,
            &[],
            &mode,
            "hello",
            "grok",
            "session",
            None,
            None,
            None,
            None,
            Duration::from_secs(1),
            false,
            None,
        );
        let outcome = tokio::time::timeout(Duration::from_secs(2), run)
            .await
            .expect("stderr inherited by a descendant blocked exit")
            .unwrap();
        assert_eq!(outcome.reply_text.as_deref(), Some("done"));
    }

    #[test]
    fn grok_args_model_override_preserves_default_and_injects_when_set() {
        let mode = GrokCliMode::New { cwd: None };
        let base = build_grok_args(&mode, "hello", false, false, false);
        assert_eq!(
            build_grok_args_with_model(&mode, "hello", false, false, false, None),
            base
        );
        assert!(!base.iter().any(|a| a == "--model"));

        let with_m = build_grok_args_with_model(&mode, "hello", false, false, false, Some("my-model-1"));
        assert!(with_m.windows(2).any(|w| w == ["--model", "my-model-1"]));
    }
}
