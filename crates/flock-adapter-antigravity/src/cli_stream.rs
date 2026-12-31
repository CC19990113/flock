//! Headless `agy` CLI command builder and NDJSON stream parser.
//!
//! Strictly Zero-Interference by default:
//! - NEVER passes `--model`, `--settings`, or `--profile`.
//! - Only emits `--mode auto --dangerously-skip-permissions` when the peer explicitly enables
//!   `skip_permissions = true`.
//! - Parses Antigravity's native `agy -p --output-format stream-json` NDJSON protocol:
//!   `init` -> `step_update` (`user_input` | `agent_response` | `tool` | `checkpoint`,
//!   `text_delta`, `tool_info`, `subagent_info`) -> `result` (`conversation_id`, `status`,
//!   `response`, `usage`).

use crate::layout::validate_session_id;
use flock_core::{FlockError, Result, StreamDeltaKind, StreamDeltaPayload, WsUiEvent};
use serde_json::Value;
use std::collections::HashSet;
use std::path::Path;
use std::process::Stdio;
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, BufReader};
use tokio::process::Command;
use tokio::sync::broadcast;

/// Default headless `agy` CLI execution timeout (5 minutes).
pub const DEFAULT_AGY_CLI_TIMEOUT: Duration = Duration::from_secs(300);

/// Mode for headless `agy -p --output-format stream-json` invocation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AgyCliMode {
    New {
        cwd: Option<String>,
        project_id: Option<String>,
    },
    Resume {
        session_id: String,
        cwd: Option<String>,
    },
}

impl AgyCliMode {
    pub fn cwd(&self) -> Option<&str> {
        match self {
            Self::New { cwd, .. } | Self::Resume { cwd, .. } => {
                cwd.as_deref().map(str::trim).filter(|s| !s.is_empty())
            }
        }
    }

    pub fn project_id(&self) -> Option<&str> {
        match self {
            Self::New { project_id, .. } => project_id
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty()),
            Self::Resume { .. } => None,
        }
    }
}

/// Builds argv for `agy -p=<prompt> --output-format stream-json [--project <id>] [--add-dir <cwd>] [--resume <id>]`.
///
/// Attaching the prompt directly to `-p=<prompt>` prevents `agy` from consuming
/// a following flag (such as `--output-format`) as the `-p` value and handles
/// prompts starting with `-` without needing a `--` separator.
///
/// Per-invocation model override: only emits `--model <m>` when `model` is explicitly provided;
/// never writes local config files, and never emits `--settings` or `--profile`. Only emits
/// `--mode auto --dangerously-skip-permissions` when `skip_permissions` is explicitly `true`.
pub fn build_agy_args(mode: &AgyCliMode, prompt: &str, skip_permissions: bool) -> Vec<String> {
    build_agy_args_with_model(mode, prompt, skip_permissions, None)
}

pub fn build_agy_args_with_model(
    mode: &AgyCliMode,
    prompt: &str,
    skip_permissions: bool,
    model: Option<&str>,
) -> Vec<String> {
    let mut args = vec![
        format!("-p={prompt}"),
        "--output-format".to_string(),
        "stream-json".to_string(),
    ];

    if let Some(m) = model.map(str::trim).filter(|s| !s.is_empty()) {
        args.push("--model".to_string());
        args.push(m.to_string());
    }

    if skip_permissions {
        args.push("--mode".to_string());
        args.push("auto".to_string());
        args.push("--dangerously-skip-permissions".to_string());
    }

    if let Some(pid) = mode.project_id() {
        args.push("--project".to_string());
        args.push(pid.to_string());
    }

    if let Some(dir) = mode.cwd() {
        args.push("--add-dir".to_string());
        args.push(dir.to_string());
    }

    if let AgyCliMode::Resume { session_id, .. } = mode
        && validate_session_id(session_id)
    {
        args.push("--resume".to_string());
        args.push(session_id.clone());
    }

    args
}

/// Aggregated result returned after parsing a full `agy --output-format stream-json` stream.
#[derive(Debug, Clone)]
pub struct AgyStreamSummary {
    pub conversation_id: Option<String>,
    pub final_response: Option<String>,
    pub status: Option<String>,
    pub is_error: bool,
    pub error_message: Option<String>,
    pub usage: Option<Value>,
}

/// Incremental NDJSON parser for `agy -p --output-format stream-json`.
#[derive(Debug)]
pub struct AgyStreamParser {
    peer_id: String,
    session_id: String,
    room_id: Option<String>,
    message_id: Option<String>,
    conversation_id: Option<String>,
    accumulated_text: String,
    final_response: Option<String>,
    status: Option<String>,
    is_error: bool,
    error_message: Option<String>,
    usage: Option<Value>,
    seen_tool_calls: HashSet<String>,
}

impl AgyStreamParser {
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
            conversation_id: None,
            accumulated_text: String::new(),
            final_response: None,
            status: None,
            is_error: false,
            error_message: None,
            usage: None,
            seen_tool_calls: HashSet::new(),
        }
    }

    /// Returns the discovered Antigravity conversation ID, if emitted by `init` or `result`.
    pub fn conversation_id(&self) -> Option<&str> {
        self.conversation_id.as_deref()
    }

    /// Parses one NDJSON stdout line from `agy` and emits zero or more [`StreamDeltaPayload`]s.
    pub fn parse_line(&mut self, line: &str) -> Vec<StreamDeltaPayload> {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            return Vec::new();
        }
        let Ok(val) = serde_json::from_str::<Value>(trimmed) else {
            return Vec::new();
        };

        // Capture conversation_id whenever present on any frame.
        if let Some(cid) = extract_conversation_id(&val) {
            self.conversation_id = Some(cid.clone());
            self.session_id = cid;
        }

        let frame_type = val
            .get("type")
            .or_else(|| val.get("event"))
            .and_then(Value::as_str)
            .unwrap_or("");

        let mut deltas = Vec::new();
        match frame_type {
            "init" => {
                if let Some(cid) = self.conversation_id.clone() {
                    deltas.push(self.make_delta(
                        StreamDeltaKind::Status,
                        format!("Initialized Antigravity session {cid}"),
                    ));
                }
            }
            "step_update" => {
                self.parse_step_update(&val, &mut deltas);
            }
            "result" => {
                let status = val
                    .get("status")
                    .and_then(Value::as_str)
                    .map(str::to_string);
                let is_err = val
                    .get("is_error")
                    .and_then(Value::as_bool)
                    .unwrap_or(false)
                    || status.as_deref().is_some_and(|s| {
                        s.eq_ignore_ascii_case("error") || s.eq_ignore_ascii_case("failed")
                    });

                self.status = status;
                self.is_error |= is_err;
                if let Some(err_str) = val
                    .get("error")
                    .and_then(|e| {
                        e.as_str().map(str::to_string).or_else(|| {
                            e.get("message").and_then(Value::as_str).map(str::to_string)
                        })
                    })
                    .filter(|s| !s.trim().is_empty())
                {
                    self.is_error = true;
                    self.error_message = Some(err_str);
                }
                if let Some(usage) = val.get("usage").filter(|u| !u.is_null()) {
                    self.usage = Some(usage.clone());
                }
                if let Some(resp) = val
                    .get("response")
                    .or_else(|| val.get("result"))
                    .or_else(|| val.get("text"))
                    .and_then(Value::as_str)
                    .filter(|s| !s.trim().is_empty())
                {
                    self.final_response = Some(resp.to_string());
                    if self.accumulated_text.trim().is_empty() {
                        self.accumulated_text.push_str(resp);
                        deltas.push(self.make_delta(StreamDeltaKind::Text, resp.to_string()));
                    }
                }
            }
            "error" => {
                self.is_error = true;
                let msg = val
                    .get("message")
                    .or_else(|| val.get("error"))
                    .and_then(Value::as_str)
                    .unwrap_or("agy stream error")
                    .to_string();
                self.error_message = Some(msg.clone());
                deltas.push(StreamDeltaPayload {
                    is_error: Some(true),
                    ..self.make_delta(StreamDeltaKind::Status, msg)
                });
            }
            _ => {}
        }

        deltas
    }

    fn parse_step_update(&mut self, val: &Value, deltas: &mut Vec<StreamDeltaPayload>) {
        let step_kind = val
            .get("step_type")
            .or_else(|| val.get("stepType"))
            .or_else(|| val.get("kind"))
            .or_else(|| val.pointer("/step/type"))
            .and_then(Value::as_str)
            .unwrap_or("");

        // Handle subagent_info updates regardless of step_kind.
        if let Some(sub) = val.get("subagent_info").or_else(|| val.get("subagentInfo")) {
            let name = sub
                .get("name")
                .or_else(|| sub.get("agent_name"))
                .and_then(Value::as_str)
                .unwrap_or("subagent");
            let status = sub
                .get("status")
                .and_then(Value::as_str)
                .unwrap_or("running");
            let task = sub
                .get("task")
                .or_else(|| sub.get("summary"))
                .and_then(Value::as_str)
                .unwrap_or("");
            let msg = if task.is_empty() {
                format!("Subagent {name}: {status}")
            } else {
                format!("Subagent {name} ({status}): {task}")
            };
            deltas.push(self.make_delta(StreamDeltaKind::Status, msg));
        }

        match step_kind {
            "user_input" => {
                // Echo of user prompt; do not stream as model output.
            }
            "agent_response" => {
                self.emit_thinking_and_text(val, deltas);
            }
            "tool" => {
                self.emit_tool_info(val, deltas);
            }
            "checkpoint" => {
                let label = val
                    .get("text_delta")
                    .or_else(|| val.get("summary"))
                    .or_else(|| val.get("label"))
                    .or_else(|| val.get("content"))
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty());
                if let Some(msg) = label {
                    deltas.push(self.make_delta(StreamDeltaKind::Status, msg.to_string()));
                }
            }
            _ => {
                // Fallback when `step_type` is omitted: inspect payload fields directly.
                if val.get("tool_info").is_some() || val.get("toolInfo").is_some() {
                    self.emit_tool_info(val, deltas);
                } else {
                    self.emit_thinking_and_text(val, deltas);
                }
            }
        }
    }

    fn emit_thinking_and_text(&mut self, val: &Value, deltas: &mut Vec<StreamDeltaPayload>) {
        if let Some(thinking) = val
            .get("thinking_delta")
            .or_else(|| val.get("thinkingDelta"))
            .or_else(|| val.get("thinking"))
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
        {
            deltas.push(self.make_delta(StreamDeltaKind::Thinking, thinking.to_string()));
        }

        if let Some(text) = val
            .get("text_delta")
            .or_else(|| val.get("textDelta"))
            .or_else(|| val.get("content"))
            .or_else(|| val.get("text"))
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
        {
            self.accumulated_text.push_str(text);
            deltas.push(self.make_delta(StreamDeltaKind::Text, text.to_string()));
        }
    }

    fn emit_tool_info(&mut self, val: &Value, deltas: &mut Vec<StreamDeltaPayload>) {
        let info = val
            .get("tool_info")
            .or_else(|| val.get("toolInfo"))
            .unwrap_or(val);

        let tool_name = info
            .get("name")
            .or_else(|| info.get("tool_name"))
            .or_else(|| info.get("toolName"))
            .and_then(Value::as_str)
            .map(str::to_string);
        let call_id = info
            .get("call_id")
            .or_else(|| info.get("callId"))
            .or_else(|| info.get("id"))
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .or_else(|| {
                val.get("step_index")
                    .and_then(Value::as_i64)
                    .map(|idx| format!("step-{idx}"))
            });

        let input = info
            .get("args")
            .or_else(|| info.get("arguments"))
            .or_else(|| info.get("input"))
            .and_then(json_to_opt_string);

        let output = info
            .get("output")
            .or_else(|| info.get("result"))
            .or_else(|| info.get("response"))
            .or_else(|| val.get("text_delta"))
            .and_then(json_to_opt_string);

        let is_error = info
            .get("is_error")
            .or_else(|| info.get("isError"))
            .and_then(Value::as_bool)
            .or_else(|| {
                info.get("status")
                    .and_then(Value::as_str)
                    .map(|s| s.eq_ignore_ascii_case("error") || s.eq_ignore_ascii_case("failed"))
            });

        let dedup_key = call_id
            .clone()
            .unwrap_or_else(|| tool_name.clone().unwrap_or_default());

        let should_emit_call = tool_name.is_some()
            && (input.is_some() || output.is_none())
            && (dedup_key.is_empty() || self.seen_tool_calls.insert(dedup_key));

        if should_emit_call {
            deltas.push(StreamDeltaPayload {
                call_id: call_id.clone(),
                tool_name: tool_name.clone(),
                tool_input: input,
                ..self.make_delta(StreamDeltaKind::ToolCall, String::new())
            });
        }

        if let Some(out) = output.filter(|s| !s.trim().is_empty()) {
            deltas.push(StreamDeltaPayload {
                call_id,
                tool_name,
                tool_output: Some(out),
                is_error,
                ..self.make_delta(StreamDeltaKind::ToolResult, String::new())
            });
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

    /// Consumes the parser and returns the final [`AgyStreamSummary`].
    pub fn finish(self) -> AgyStreamSummary {
        let final_response = self.final_response.or_else(|| {
            let trimmed = self.accumulated_text.trim();
            (!trimmed.is_empty()).then(|| trimmed.to_string())
        });
        AgyStreamSummary {
            conversation_id: self.conversation_id,
            final_response,
            status: self.status,
            is_error: self.is_error,
            error_message: self.error_message,
            usage: self.usage,
        }
    }
}

/// Outcome returned by [`run_agy_cli`].
#[derive(Debug, Clone)]
pub struct AgyCliRunOutcome {
    pub conversation_id: Option<String>,
    pub reply_text: Option<String>,
    pub usage: Option<Value>,
}

/// Runs `agy -p --output-format stream-json` as a subprocess, streaming parsed
/// [`StreamDeltaPayload`] events to `ui_tx` as they arrive.
#[allow(clippy::too_many_arguments)]
pub async fn run_agy_cli(
    agy_bin: &Path,
    mode: &AgyCliMode,
    prompt: &str,
    peer_id: &str,
    initial_session_id: &str,
    room_id: Option<String>,
    message_id: Option<String>,
    ui_tx: Option<&broadcast::Sender<WsUiEvent>>,
    timeout: Duration,
    skip_permissions: bool,
    model: Option<&str>,
) -> Result<AgyCliRunOutcome> {
    if let AgyCliMode::Resume { session_id, .. } = mode
        && !validate_session_id(session_id)
    {
        return Err(FlockError::InvalidRequest(
            "Invalid Antigravity session ID".into(),
        ));
    }
    let mut args = build_agy_args_with_model(mode, prompt, skip_permissions, model);
    if cfg!(windows)
        && agy_bin
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("cmd") || ext.eq_ignore_ascii_case("bat"))
    {
        for arg in &mut args {
            *arg = arg.replace(['\r', '\n'], " ");
        }
    }
    let mut cmd = Command::from(flock_core::subprocess::background_command(agy_bin));
    cmd.args(&args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);

    if let Some(dir) = mode.cwd() {
        let p = Path::new(dir);
        if p.is_dir() {
            cmd.current_dir(p);
        }
    }

    flock_core::subprocess::scrub_flock_internal_env(cmd.as_std_mut());
    flock_core::subprocess::configure_isolated_process_group(cmd.as_std_mut());
    let mut child = cmd.spawn().map_err(|e| {
        FlockError::Internal(format!(
            "failed to spawn agy CLI ({}): {e}",
            agy_bin.display()
        ))
    })?;

    let _group = flock_core::subprocess::ProcessGroupGuard::new(child.id());
    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| FlockError::Internal("agy stdout pipe unavailable".to_string()))?;
    let stderr = child
        .stderr
        .take()
        .ok_or_else(|| FlockError::Internal("agy stderr pipe unavailable".to_string()))?;

    // Keep draining after the diagnostic cap so a noisy child cannot block on write.
    let mut stderr_task = tokio::task::JoinSet::new();
    stderr_task.spawn(async move {
        const LIMIT: usize = 256 * 1024;
        let mut buf = Vec::new();
        let mut reader = stderr;
        let mut chunk = [0u8; 4096];
        while let Ok(n) = reader.read(&mut chunk).await {
            if n == 0 {
                break;
            }
            buf.extend_from_slice(&chunk[..n.min(LIMIT - buf.len())]);
        }
        String::from_utf8_lossy(&buf).into_owned()
    });

    let mut parser = AgyStreamParser::new(peer_id, initial_session_id, room_id, message_id);
    let ui_tx_clone = ui_tx.cloned();

    let started = tokio::time::Instant::now();
    let overall_cap = flock_core::cli_wall_cap(timeout);
    let overall_deadline = started + overall_cap;
    let mut idle_deadline = started + timeout;
    let mut lines = BufReader::new(stdout).lines();

    loop {
        let step_deadline = idle_deadline.min(overall_deadline);
        match tokio::time::timeout_at(step_deadline, lines.next_line()).await {
            Ok(Ok(Some(line))) => {
                idle_deadline = tokio::time::Instant::now() + timeout;
                let deltas = parser.parse_line(&line);
                if let Some(ref tx) = ui_tx_clone {
                    for delta in deltas {
                        let _ = tx.send(WsUiEvent::StreamDelta(delta));
                    }
                }
            }
            Ok(Ok(None)) => break,
            Ok(Err(e)) => {
                let _ = child.kill().await;
                return Err(FlockError::Internal(format!("agy process wait error: {e}")));
            }
            Err(_) => {
                let _ = child.kill().await;
                let now = tokio::time::Instant::now();
                if now >= overall_deadline {
                    return Err(FlockError::Internal(format!(
                        "agy CLI timed out after {}s overall",
                        overall_cap.as_secs()
                    )));
                }
                return Err(FlockError::Internal(format!(
                    "agy CLI timed out after {}s without output",
                    timeout.as_secs()
                )));
            }
        }
    }

    let wait_budget = timeout.min(Duration::from_secs(30));
    let status = match tokio::time::timeout(wait_budget, child.wait()).await {
        Ok(Ok(status)) => status,
        Ok(Err(e)) => {
            let _ = child.kill().await;
            return Err(FlockError::Internal(format!("agy process wait error: {e}")));
        }
        Err(_) => {
            let _ = child.kill().await;
            return Err(FlockError::Internal(format!(
                "agy CLI timed out after {}s waiting for exit",
                wait_budget.as_secs()
            )));
        }
    };

    // Descendants can keep the pipe open after the CLI exits. Dropping the
    // JoinSet also cancels its reader on timeout or cancellation of this run.
    let deadline = overall_deadline.min(tokio::time::Instant::now() + Duration::from_millis(250));
    let stderr_text = match tokio::time::timeout_at(deadline, stderr_task.join_next()).await {
        Ok(Some(Ok(text))) => text,
        _ => String::new(),
    };
    let summary = parser.finish();

    if !status.success() || summary.is_error {
        let detail = summary
            .error_message
            .filter(|s| !s.trim().is_empty())
            .or_else(|| {
                let s = stderr_text.trim();
                (!s.is_empty()).then(|| s.to_string())
            })
            .unwrap_or_else(|| format!("exit status {status}"));
        return Err(FlockError::Internal(format!("agy CLI failed: {detail}")));
    }

    Ok(AgyCliRunOutcome {
        conversation_id: summary.conversation_id,
        reply_text: summary.final_response,
        usage: summary.usage,
    })
}

fn extract_conversation_id(val: &Value) -> Option<String> {
    val.get("conversation_id")
        .or_else(|| val.get("conversationId"))
        .or_else(|| val.get("session_id"))
        .or_else(|| val.get("sessionId"))
        .and_then(Value::as_str)
        .filter(|s| validate_session_id(s))
        .map(str::to_string)
}

fn json_to_opt_string(v: &Value) -> Option<String> {
    if v.is_null() {
        return None;
    }
    if let Some(s) = v.as_str() {
        return (!s.is_empty()).then(|| s.to_string());
    }
    serde_json::to_string(v).ok()
}

#[cfg(test)]
mod model_override_tests {
    use super::*;

    #[cfg(unix)]
    #[tokio::test]
    async fn agy_exit_does_not_wait_for_inherited_stderr() {
        use std::os::unix::fs::PermissionsExt;
        let tmp = tempfile::tempdir().unwrap();
        let bin = tmp.path().join("agy");
        std::fs::write(&bin, "#!/bin/sh\nsleep 4 >/dev/null &\nexit 0\n").unwrap();
        std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o700)).unwrap();
        let mode = AgyCliMode::New { cwd: None, project_id: None };
        let run = run_agy_cli(
            &bin, &mode, "hello", "peer", "", None, None, None,
            Duration::from_secs(5), false, None,
        );
        tokio::time::timeout(Duration::from_secs(2), run)
            .await
            .expect("stderr stayed open after CLI exit")
            .unwrap();
    }

    #[test]
    fn agy_args_model_override_preserves_default_and_injects_when_set() {
        let mode = AgyCliMode::New { cwd: None, project_id: None };
        let base = build_agy_args(&mode, "hello", false);
        assert_eq!(build_agy_args_with_model(&mode, "hello", false, None), base);
        assert!(!base.iter().any(|a| a == "--model"));

        let with_m = build_agy_args_with_model(&mode, "hello", false, Some("my-model-1"));
        assert!(with_m.windows(2).any(|w| w == ["--model", "my-model-1"]));
    }
}
