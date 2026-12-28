//! Headless ZCode CLI command builder (`zcode` standalone or bundled `ZCode` with
//! `ELECTRON_RUN_AS_NODE=1` + `glm/zcode.cjs`) and `--output-format stream-json` NDJSON parser.
//!
//! Strictly Zero-Interference:
//! - NEVER passes `--model`, provider, API key, `--settings`, or endpoint overrides.
//! - Uses `--cwd <cwd> [--resume <session_id>] --mode <yolo|guarded> --output-format stream-json -p <prompt>`
//!   (`yolo` when `skip_permissions = true`, `guarded` when `skip_permissions = false`).
//! - For bundled `ZCode.app` / `ZCode.exe` execution, points `ZCODE_BUILTIN_PROVIDER_CONFIG_FILE`
//!   at a writable file (so refresh locks never hit `EPERM` inside signed `.app` bundles) and
//!   preserves `<zcode_home>/v2/provider_config.json` as `ZCODE_PERSONAL_PROVIDER_CONFIG_FILE`.

use crate::layout::{ZCodeCliCommand, ZCodeLayout};
use flock_core::{FlockError, Result, StreamDeltaKind, StreamDeltaPayload, WsUiEvent};
use serde_json::Value;
use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::process::Stdio;
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, BufReader};
use tokio::process::Command;
use tokio::sync::broadcast;

/// Default headless ZCode CLI execution timeout (5 minutes).
pub const DEFAULT_ZCODE_CLI_TIMEOUT: Duration = Duration::from_secs(300);

// Reaping the child needs its own budget after the command deadline expires.
const KILL_TIMEOUT: Duration = Duration::from_secs(5);

/// Mode for headless ZCode CLI invocation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ZCodeCliMode {
    New {
        cwd: Option<String>,
    },
    Resume {
        session_id: String,
        cwd: Option<String>,
    },
}

impl ZCodeCliMode {
    pub fn cwd(&self) -> Option<&str> {
        match self {
            Self::New { cwd } | Self::Resume { cwd, .. } => {
                cwd.as_deref().map(str::trim).filter(|s| !s.is_empty())
            }
        }
    }
}

/// Builds argv (after optional `zcode.cjs`) for headless ZCode CLI invocation.
///
/// Zero-Interference Invariant: NEVER emits `--model`, `--provider`, `--api-key`, or proxy flags.
/// Passes `--mode yolo` when `skip_permissions` is `true`, otherwise `--mode guarded`.
pub fn build_zcode_args(mode: &ZCodeCliMode, prompt: &str, skip_permissions: bool) -> Vec<String> {
    let mut args = Vec::new();
    if let Some(dir) = mode.cwd() {
        args.push("--cwd".to_string());
        args.push(dir.to_string());
    }
    if let ZCodeCliMode::Resume { session_id, .. } = mode {
        args.push("--resume".to_string());
        args.push(session_id.trim().to_string());
    }
    args.push("--mode".to_string());
    args.push(if skip_permissions { "yolo" } else { "guarded" }.to_string());
    args.push("--output-format".to_string());
    args.push("stream-json".to_string());
    args.push("-p".to_string());
    args.push(prompt.to_string());
    args
}

/// Aggregated result returned after parsing a full ZCode `--output-format stream-json` stream.
#[derive(Debug, Clone)]
pub struct ZCodeStreamSummary {
    pub session_id: Option<String>,
    pub final_response: Option<String>,
    pub is_error: bool,
    pub error_message: Option<String>,
    pub sent_via_flock_send: bool,
}

/// Incremental NDJSON parser for ZCode `--output-format stream-json`.
#[derive(Debug)]
pub struct ZCodeStreamParser {
    peer_id: String,
    session_id: String,
    room_id: Option<String>,
    message_id: Option<String>,
    discovered_session_id: Option<String>,
    parsed_any_json: bool,
    emitted_any_delta: bool,
    saw_text_delta: bool,
    text_chunks: Vec<String>,
    authoritative_result: Option<String>,
    tool_names: HashMap<String, String>,
    emitted_tool_calls: HashSet<String>,
    sent_via_flock_send: bool,
    is_error: bool,
    error_message: Option<String>,
}

impl ZCodeStreamParser {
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
            saw_text_delta: false,
            text_chunks: Vec::new(),
            authoritative_result: None,
            tool_names: HashMap::new(),
            emitted_tool_calls: HashSet::new(),
            sent_via_flock_send: false,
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

    pub fn sent_via_flock_send(&self) -> bool {
        self.sent_via_flock_send
    }

    /// Parses one ZCode NDJSON stdout line and emits zero or more [`StreamDeltaPayload`]s.
    pub fn parse_line(&mut self, line: &str) -> Vec<StreamDeltaPayload> {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            return Vec::new();
        }
        let Ok(val) = serde_json::from_str::<Value>(trimmed) else {
            return Vec::new();
        };
        let ev_type = val.get("type").and_then(Value::as_str).unwrap_or("");
        let payload = val.get("payload").filter(|v| v.is_object());
        let kind = payload.and_then(|p| p.get("kind")).and_then(Value::as_str);
        // Startup diagnostics may themselves be JSON. Only consume protocol frames,
        // including for the early session notification.
        let supported = match ev_type {
            "session.titleUpdated" => payload.is_some_and(|p| p["title"].is_string()),
            "model.streaming" => match kind {
                Some("text_delta" | "reasoning_delta") => {
                    payload.is_some_and(|p| p["delta"].as_str().is_some_and(|s| !s.is_empty()))
                }
                Some("tool_call") => payload.is_some_and(has_tool_identity),
                _ => false,
            },
            "tool.updated" => {
                matches!(kind, Some("scheduled" | "started" | "result" | "error"))
                    && payload.is_some_and(has_tool_identity)
            }
            "permission.requested" => {
                payload.is_some_and(|p| has_tool_identity(p) || p["reason"].is_string())
            }
            "turn.completed" => payload.is_some_and(|p| p["response"].is_string()),
            "result" => val["response"]
                .as_str()
                .is_some_and(|s| !s.trim().is_empty()),
            "turn.failed" | "session.failed" | "error" => true,
            _ => false,
        };
        if !supported {
            return Vec::new();
        }

        if let Some(sid) = val
            .get("sessionId")
            .or_else(|| val.get("session_id"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            self.discovered_session_id = Some(sid.to_string());
            self.session_id = sid.to_string();
        }

        let mut deltas = Vec::new();
        if ev_type == "session.titleUpdated" {
            return deltas;
        }
        self.parsed_any_json = true;

        match ev_type {
            "model.streaming" => {
                if let Some(p) = payload {
                    let kind = p.get("kind").and_then(Value::as_str).unwrap_or("");
                    match kind {
                        "reasoning_delta" => {
                            if let Some(d) = p.get("delta").and_then(Value::as_str)
                                && !d.is_empty()
                            {
                                deltas.push(self.make_delta(
                                    StreamDeltaKind::Thinking,
                                    d.to_string(),
                                ));
                            }
                        }
                        "text_delta" => {
                            if let Some(d) = p.get("delta").and_then(Value::as_str)
                                && !d.is_empty()
                            {
                                self.saw_text_delta = true;
                                self.text_chunks.push(d.to_string());
                                deltas.push(self.make_delta(StreamDeltaKind::Text, d.to_string()));
                            }
                        }
                        "tool_call" => {
                            let call_id = p
                                .get("toolCallId")
                                .and_then(Value::as_str)
                                .map(str::to_string);
                            let tool_name = p
                                .get("toolName")
                                .and_then(Value::as_str)
                                .unwrap_or("tool")
                                .to_string();
                            let should_emit = call_id
                                .as_ref()
                                .is_none_or(|cid| self.emitted_tool_calls.insert(cid.clone()));
                            if let Some(ref cid) = call_id {
                                self.tool_names.insert(cid.clone(), tool_name.clone());
                            }
                            if should_emit {
                                let mut delta =
                                    self.make_delta(StreamDeltaKind::ToolCall, String::new());
                                delta.call_id = call_id;
                                delta.tool_name = Some(tool_name);
                                delta.tool_input =
                                    p.get("input").and_then(serialize_compact_non_null);
                                deltas.push(delta);
                            }
                        }
                        _ => {}
                    }
                }
            }
            "tool.updated" => {
                if let Some(p) = payload {
                    let kind = p.get("kind").and_then(Value::as_str).unwrap_or("");
                    let call_id = p
                        .get("toolCallId")
                        .and_then(Value::as_str)
                        .map(str::to_string);
                    let raw_name = p.get("toolName").and_then(Value::as_str).map(str::to_owned);
                    let resolved_name = raw_name.clone().or_else(|| {
                        call_id
                            .as_ref()
                            .and_then(|cid| self.tool_names.get(cid).cloned())
                    });
                    if let (Some(cid), Some(name)) = (&call_id, &resolved_name) {
                        self.tool_names.insert(cid.clone(), name.clone());
                    }

                    match kind {
                        "scheduled" => {
                            let should_emit = call_id
                                .as_ref()
                                .is_none_or(|cid| self.emitted_tool_calls.insert(cid.clone()));
                            if should_emit {
                                let mut delta =
                                    self.make_delta(StreamDeltaKind::ToolCall, String::new());
                                delta.call_id = call_id;
                                delta.tool_name = Some(resolved_name.unwrap_or_else(|| "tool".into()));
                                delta.tool_input =
                                    p.get("input").and_then(serialize_compact_non_null);
                                deltas.push(delta);
                            }
                        }
                        "started" => {
                            let should_emit = call_id
                                .as_ref()
                                .is_none_or(|cid| self.emitted_tool_calls.insert(cid.clone()));
                            if should_emit {
                                let mut delta =
                                    self.make_delta(StreamDeltaKind::ToolCall, String::new());
                                delta.call_id = call_id;
                                delta.tool_name = Some(resolved_name.unwrap_or_else(|| "tool".into()));
                                deltas.push(delta);
                            }
                        }
                        "result" => {
                            if resolved_name
                                .as_deref()
                                .is_some_and(is_flock_send_tool_name)
                            {
                                self.sent_via_flock_send = true;
                            }
                            let mut delta =
                                self.make_delta(StreamDeltaKind::ToolResult, String::new());
                            delta.call_id = call_id;
                            delta.tool_name = resolved_name;
                            delta.tool_output =
                                p.get("result").and_then(serialize_compact_non_null);
                            delta.is_error = Some(false);
                            deltas.push(delta);
                        }
                        "error" => {
                            let mut delta =
                                self.make_delta(StreamDeltaKind::ToolResult, String::new());
                            delta.call_id = call_id;
                            delta.tool_name = resolved_name;
                            delta.tool_output = p.get("error").and_then(extract_error_message);
                            delta.is_error = Some(true);
                            deltas.push(delta);
                        }
                        _ => {}
                    }
                }
            }
            "permission.requested" => {
                if let Some(p) = payload {
                    let tool = p
                        .get("toolName")
                        .and_then(Value::as_str)
                        .unwrap_or("tool");
                    let reason = p
                        .get("reason")
                        .and_then(Value::as_str)
                        .unwrap_or("permission requested");
                    let mut delta = self.make_delta(
                        StreamDeltaKind::Status,
                        format!("approval requested ({tool}): {reason}"),
                    );
                    delta.call_id = p
                        .get("toolCallId")
                        .and_then(Value::as_str)
                        .map(str::to_string);
                    delta.tool_name = Some(tool.to_string());
                    delta.tool_input = p.get("input").and_then(serialize_compact_non_null);
                    deltas.push(delta);
                }
            }
            "turn.completed" | "result" => {
                let response = if ev_type == "turn.completed" {
                    payload.and_then(|p| p.get("response"))
                } else {
                    val.get("response")
                };
                if let Some(resp) = response
                    .and_then(Value::as_str)
                    .filter(|s| !s.trim().is_empty())
                {
                    if !self.saw_text_delta && self.authoritative_result.is_none() {
                        deltas.push(self.make_delta(StreamDeltaKind::Text, resp.to_string()));
                    }
                    // Prefer turn.completed over a top-level fallback in either order.
                    if ev_type == "turn.completed" || self.authoritative_result.is_none() {
                        self.authoritative_result = Some(resp.to_string());
                    }
                }
            }
            "turn.failed" => {
                let err = payload
                    .and_then(|p| p.get("error"))
                    .and_then(extract_error_message)
                    .unwrap_or_else(|| "ZCode turn failed".to_string());
                self.is_error = true;
                self.error_message = Some(err.clone());
                let mut delta = self.make_delta(StreamDeltaKind::Status, err);
                delta.is_error = Some(true);
                deltas.push(delta);
            }
            "session.failed" | "error" => {
                let err = payload
                    .and_then(extract_error_message)
                    .or_else(|| extract_error_message(&val))
                    .unwrap_or_else(|| "ZCode stream error".to_string());
                self.is_error = true;
                self.error_message = Some(err.clone());
                let mut delta = self.make_delta(StreamDeltaKind::Status, err);
                delta.is_error = Some(true);
                deltas.push(delta);
            }
            _ => {}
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

    /// Consumes the parser and produces a [`ZCodeStreamSummary`].
    pub fn finish(self) -> ZCodeStreamSummary {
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

        ZCodeStreamSummary {
            session_id: self.discovered_session_id,
            final_response,
            is_error: self.is_error,
            error_message: self.error_message,
            sent_via_flock_send: self.sent_via_flock_send,
        }
    }
}

/// Outcome returned by [`run_zcode_cli`].
#[derive(Debug, Clone)]
pub struct ZCodeCliRunOutcome {
    pub session_id: Option<String>,
    pub reply_text: Option<String>,
    pub sent_via_flock_send: bool,
}

/// Executes headless ZCode CLI as a subprocess, streaming parsed [`StreamDeltaPayload`] events
/// to `ui_tx` and firing `on_session_discovered` immediately when `sessionId` arrives.
#[allow(clippy::too_many_arguments)]
pub async fn run_zcode_cli(
    cli_cmd: &ZCodeCliCommand,
    layout: &ZCodeLayout,
    mode: &ZCodeCliMode,
    prompt: &str,
    peer_id: &str,
    initial_session_id: &str,
    room_id: Option<String>,
    message_id: Option<String>,
    ui_tx: Option<&broadcast::Sender<WsUiEvent>>,
    on_session_discovered: Option<&(dyn Fn(&str) + Send + Sync)>,
    timeout: Duration,
    skip_permissions: bool,
) -> Result<ZCodeCliRunOutcome> {
    let raw_args = build_zcode_args(mode, prompt, skip_permissions);
    let mut cmd = match cli_cmd {
        ZCodeCliCommand::Standalone { executable } => {
            let mut c = Command::new(executable);
            if cfg!(windows) && crate::layout::is_windows_batch_file(executable) {
                c.args(raw_args.iter().map(|arg| arg.replace(['\r', '\n'], " ")));
            } else {
                c.args(&raw_args);
            }
            c
        }
        ZCodeCliCommand::BundledElectron {
            executable,
            zcode_cjs,
            bundled_builtin_config,
        } => {
            let mut c = Command::new(executable);
            c.arg(zcode_cjs);
            c.args(&raw_args);
            c.env("ELECTRON_RUN_AS_NODE", "1");
            if let Some(bundled) = bundled_builtin_config {
                c.env("ZCODE_BUILTIN_PROVIDER_BUNDLED_CONFIG_FILE", bundled);
                if let Some(writable) = layout.resolve_writable_builtin_provider_config(bundled) {
                    c.env("ZCODE_BUILTIN_PROVIDER_CONFIG_FILE", writable);
                }
            }
            c
        }
    };

    cmd.env("ZCODE_HOME", &layout.zcode_home);
    cmd.env_remove("FLOCK_ADMIN_TOKEN");
    cmd.env("FLOCK_WORKER_PEER", "zcode");
    let personal_cfg = layout.provider_config_path();
    if personal_cfg.is_file() {
        cmd.env("ZCODE_PERSONAL_PROVIDER_CONFIG_FILE", personal_cfg);
    }

    cmd.stdin(Stdio::null())
        .env_remove("FLOCK_ADMIN_TOKEN")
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

    let program_display = cli_cmd.display_path().to_path_buf();
    let mut child = cmd.spawn().map_err(|e| {
        FlockError::Internal(format!(
            "failed to spawn zcode CLI ({}): {e}",
            program_display.display()
        ))
    })?;

    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| FlockError::Internal("zcode stdout unavailable".to_string()))?;
    let stderr = child
        .stderr
        .take()
        .ok_or_else(|| FlockError::Internal("zcode stderr unavailable".to_string()))?;

    // Dropping the outer future also aborts the pipe reader.
    let mut stderr_task = tokio::task::JoinSet::new();
    stderr_task.spawn(async move {
        let mut buf = Vec::new();
        let mut reader = BufReader::new(stderr);
        let _ = reader.read_to_end(&mut buf).await;
        String::from_utf8_lossy(&buf).into_owned()
    });

    let mut parser = ZCodeStreamParser::new(peer_id, initial_session_id, room_id, message_id);
    let mut last_notified_sid: Option<String> = None;
    let mut plain_lines = Vec::new();
    let ui_tx_cloned = ui_tx.cloned();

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
                let trimmed = line.trim();
                if trimmed.is_empty() {
                    continue;
                }
                idle_deadline = tokio::time::Instant::now() + timeout;
                let prev_parsed = parser.parsed_any_json();
                let deltas = parser.parse_line(trimmed);
                if !prev_parsed && !parser.parsed_any_json() {
                    plain_lines.push(trimmed.to_string());
                }
                if let Some(sid) = parser.discovered_session_id()
                    && last_notified_sid.as_deref() != Some(sid)
                {
                    last_notified_sid = Some(sid.to_owned());
                    if let Some(cb) = on_session_discovered {
                        cb(sid);
                    }
                }
                if let Some(ref tx) = ui_tx_cloned {
                    for delta in deltas {
                        let _ = tx.send(WsUiEvent::StreamDelta(delta));
                    }
                }
            }
            Ok(Ok(None)) => break,
            Ok(Err(e)) => {
                let _ = tokio::time::timeout(KILL_TIMEOUT, child.kill()).await;
                let _ = finish_stderr.await;
                return Err(FlockError::Internal(format!("zcode wait failed: {e}")));
            }
            Err(_) => {
                let now = tokio::time::Instant::now();
                let _ = tokio::time::timeout(KILL_TIMEOUT, child.kill()).await;
                let _ = finish_stderr.await;
                if now >= overall_deadline {
                    return Err(FlockError::Internal(format!(
                        "zcode CLI timed out after {}s overall",
                        overall_cap.as_secs()
                    )));
                }
                return Err(FlockError::Internal(format!(
                    "zcode CLI timed out after {}s without output",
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
            let _ = tokio::time::timeout(KILL_TIMEOUT, child.kill()).await;
            let _ = finish_stderr.await;
            return Err(FlockError::Internal(format!("zcode wait failed: {e}")));
        }
        Err(_) => {
            let _ = tokio::time::timeout(KILL_TIMEOUT, child.kill()).await;
            let _ = finish_stderr.await;
            return Err(FlockError::Internal(format!(
                "zcode CLI timed out after {}s waiting for exit",
                wait_deadline.saturating_duration_since(now).as_secs()
            )));
        }
    };

    let stderr_text = finish_stderr.await;
    let parsed_any_json = parser.parsed_any_json();
    let summary = parser.finish();

    if summary.is_error || !status.success() {
        let detail = summary
            .error_message
            .filter(|s| !s.trim().is_empty())
            .or_else(|| {
                let err = stderr_text.trim();
                (!err.is_empty()).then(|| clip_tail(err, 600))
            })
            .or_else(|| {
                let plain = plain_lines.join("\n");
                (!plain.trim().is_empty()).then(|| clip_tail(&plain, 600))
            })
            .unwrap_or_else(|| format!("exit status {}", status));
        return Err(FlockError::Internal(format!("zcode CLI failed: {detail}")));
    }

    if !parsed_any_json {
        let detail = {
            let plain = plain_lines.join("\n");
            if !plain.trim().is_empty() {
                clip_tail(&plain, 600)
            } else if !stderr_text.trim().is_empty() {
                clip_tail(stderr_text.trim(), 600)
            } else {
                "process exited with no stream-json output".to_string()
            }
        };
        return Err(FlockError::Internal(format!(
            "zcode CLI exited without valid stream-json output: {detail}"
        )));
    }

    let reply_text = summary.final_response;

    Ok(ZCodeCliRunOutcome {
        session_id: summary.session_id,
        reply_text,
        sent_via_flock_send: summary.sent_via_flock_send,
    })
}

fn has_tool_identity(payload: &Value) -> bool {
    ["toolCallId", "toolName"]
        .iter()
        .any(|key| payload[*key].as_str().is_some_and(|s| !s.trim().is_empty()))
}

fn is_flock_send_tool_name(name: &str) -> bool {
    let lower = name.trim().to_ascii_lowercase();
    lower == "flock_send"
        || lower.ends_with("__flock_send")
        || lower.ends_with("_flock_send")
}

fn serialize_compact_non_null(val: &Value) -> Option<String> {
    if val.is_null() {
        return None;
    }
    match val {
        Value::String(s) => {
            let t = s.trim();
            (!t.is_empty()).then(|| t.to_string())
        }
        other => serde_json::to_string(other).ok(),
    }
}

fn extract_error_message(val: &Value) -> Option<String> {
    if let Some(s) = val.as_str() {
        let t = s.trim();
        return (!t.is_empty()).then(|| t.to_string());
    }
    let obj = val.as_object()?;
    for key in ["message", "detail", "reason", "error"] {
        if let Some(sub) = obj.get(key)
            && let Some(msg) = extract_error_message(sub)
        {
            return Some(msg);
        }
    }
    None
}

fn clip_tail(s: &str, max_chars: usize) -> String {
    let total = s.chars().count();
    if total <= max_chars {
        return s.to_string();
    }
    s.chars().skip(total - max_chars).collect()
}

#[cfg(all(test, unix))]
mod stderr_tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    #[tokio::test]
    async fn inherited_stderr_does_not_block_timeout() {
        let dir = tempfile::tempdir().unwrap();
        let executable = dir.path().join("agent");
        let script = r#"#!/bin/sh
sleep 6 >/dev/null &
echo '{"type":"session.titleUpdated","sessionId":"first","payload":{"title":"a"}}'
echo '{"type":"session.titleUpdated","sessionId":"second","payload":{"title":"b"}}'
wait
"#;
        std::fs::write(&executable, script).unwrap();
        std::fs::set_permissions(&executable, std::fs::Permissions::from_mode(0o700)).unwrap();
        let cmd = ZCodeCliCommand::Standalone { executable };
        let layout = ZCodeLayout::from_roots(dir.path(), dir.path());
        let mode = ZCodeCliMode::New { cwd: None };
        let seen = std::sync::Mutex::new(Vec::new());
        let on_session = |sid: &str| seen.lock().unwrap().push(sid.to_owned());
        let run = run_zcode_cli(
            &cmd,
            &layout,
            &mode,
            "hello",
            "zcode",
            "session",
            None,
            None,
            None,
            Some(&on_session),
            Duration::from_secs(1),
            false,
        );
        let error = tokio::time::timeout(Duration::from_secs(3), run)
            .await
            .expect("stderr inherited by a descendant blocked timeout")
            .unwrap_err();
        assert!(error.to_string().contains("without output"));
        assert_eq!(seen.into_inner().unwrap(), ["first", "second"]);
    }
}
