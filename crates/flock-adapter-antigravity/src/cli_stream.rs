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
            Self::New { project_id, .. } => {
                project_id.as_deref().map(str::trim).filter(|s| !s.is_empty())
            }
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
/// Zero-Interference Invariant: never emits `--model`, `--settings`, or `--profile`, and only emits
/// `--mode auto --dangerously-skip-permissions` when `skip_permissions` is explicitly `true`.
pub fn build_agy_args(mode: &AgyCliMode, prompt: &str, skip_permissions: bool) -> Vec<String> {
    let mut args = vec![
        format!("-p={prompt}"),
        "--output-format".to_string(),
        "stream-json".to_string(),
    ];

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

    if let AgyCliMode::Resume { session_id, .. } = mode {
        let trimmed = session_id.trim();
        if !trimmed.is_empty() {
            args.push("--resume".to_string());
            args.push(trimmed.to_string());
        }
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
                        None,
                        None,
                        None,
                        None,
                        None,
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
                let is_err = val.get("is_error").and_then(Value::as_bool).unwrap_or(false)
                    || status
                        .as_deref()
                        .is_some_and(|s| s.eq_ignore_ascii_case("error") || s.eq_ignore_ascii_case("failed"));

                self.status = status;
                self.is_error |= is_err;
                if let Some(err_str) = val
                    .get("error")
                    .and_then(|e| e.as_str().map(str::to_string).or_else(|| e.get("message").and_then(Value::as_str).map(str::to_string)))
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
                        deltas.push(self.make_delta(
                            StreamDeltaKind::Text,
                            resp.to_string(),
                            None,
                            None,
                            None,
                            None,
                            None,
                        ));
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
                deltas.push(self.make_delta(
                    StreamDeltaKind::Status,
                    msg,
                    None,
                    None,
                    None,
                    None,
                    Some(true),
                ));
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
            deltas.push(self.make_delta(
                StreamDeltaKind::Status,
                msg,
                None,
                None,
                None,
                None,
                None,
            ));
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
                    deltas.push(self.make_delta(
                        StreamDeltaKind::Status,
                        msg.to_string(),
                        None,
                        None,
                        None,
                        None,
                        None,
                    ));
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
            deltas.push(self.make_delta(
                StreamDeltaKind::Thinking,
                thinking.to_string(),
                None,
                None,
                None,
                None,
                None,
            ));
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
            deltas.push(self.make_delta(
                StreamDeltaKind::Text,
                text.to_string(),
                None,
                None,
                None,
                None,
                None,
            ));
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
                info.get("status").and_then(Value::as_str).map(|s| {
                    s.eq_ignore_ascii_case("error") || s.eq_ignore_ascii_case("failed")
                })
            });

        let dedup_key = call_id
            .clone()
            .unwrap_or_else(|| tool_name.clone().unwrap_or_default());

        let should_emit_call = tool_name.is_some()
            && (input.is_some() || output.is_none())
            && (dedup_key.is_empty() || self.seen_tool_calls.insert(dedup_key));

        if should_emit_call {
            deltas.push(self.make_delta(
                StreamDeltaKind::ToolCall,
                String::new(),
                call_id.clone(),
                tool_name.clone(),
                input,
                None,
                None,
            ));
        }

        if let Some(out) = output.filter(|s| !s.trim().is_empty()) {
            deltas.push(self.make_delta(
                StreamDeltaKind::ToolResult,
                String::new(),
                call_id,
                tool_name,
                None,
                Some(out),
                is_error,
            ));
        }
    }

    fn make_delta(
        &self,
        kind: StreamDeltaKind,
        delta: String,
        call_id: Option<String>,
        tool_name: Option<String>,
        tool_input: Option<String>,
        tool_output: Option<String>,
        is_error: Option<bool>,
    ) -> StreamDeltaPayload {
        StreamDeltaPayload {
            peer_id: self.peer_id.clone(),
            session_id: self.session_id.clone(),
            room_id: self.room_id.clone(),
            message_id: self.message_id.clone(),
            kind,
            delta,
            call_id,
            tool_name,
            tool_input,
            tool_output,
            is_error,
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
) -> Result<AgyCliRunOutcome> {
    let args = build_agy_args(mode, prompt, skip_permissions);
    #[cfg(windows)]
    let args = if agy_bin
        .extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| ext.eq_ignore_ascii_case("cmd") || ext.eq_ignore_ascii_case("bat"))
    {
        normalize_windows_batch_args(args)
    } else {
        args
    };
    let mut cmd = Command::new(agy_bin);
    cmd.args(&args)
        .stdin(Stdio::null())
        .env_remove("FLOCK_ADMIN_TOKEN")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);

    if let Some(dir) = mode.cwd() {
        let p = Path::new(dir);
        if p.is_dir() {
            cmd.current_dir(p);
        }
    }

    let mut child = cmd.spawn().map_err(|e| {
        FlockError::Internal(format!(
            "failed to spawn agy CLI ({}): {e}",
            agy_bin.display()
        ))
    })?;

    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| FlockError::Internal("agy stdout pipe unavailable".to_string()))?;
    let stderr = child
        .stderr
        .take()
        .ok_or_else(|| FlockError::Internal("agy stderr pipe unavailable".to_string()))?;

    let stderr_task = tokio::spawn(async move {
        let mut buf = Vec::new();
        let mut reader = stderr;
        let _ = reader.read_to_end(&mut buf).await;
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
                stderr_task.abort();
                return Err(FlockError::Internal(format!("agy process wait error: {e}")));
            }
            Err(_) => {
                let _ = child.kill().await;
                stderr_task.abort();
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
            stderr_task.abort();
            return Err(FlockError::Internal(format!("agy process wait error: {e}")));
        }
        Err(_) => {
            let _ = child.kill().await;
            stderr_task.abort();
            return Err(FlockError::Internal(format!(
                "agy CLI timed out after {}s waiting for exit",
                wait_budget.as_secs()
            )));
        }
    };

    let stderr_text = stderr_task.await.unwrap_or_default();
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

/// Rust rejects CR/LF in arguments passed to Windows `.cmd`/`.bat` shims because batch
/// arguments cannot be escaped safely across newlines. Collapse them to spaces before spawn.
#[cfg_attr(not(windows), allow(dead_code))]
fn normalize_windows_batch_args(args: Vec<String>) -> Vec<String> {
    args.into_iter()
        .map(|arg| {
            arg.replace("\r\n", "  ")
                .replace(['\r', '\n'], "  ")
        })
        .collect()
}

fn extract_conversation_id(val: &Value) -> Option<String> {
    val.get("conversation_id")
        .or_else(|| val.get("conversationId"))
        .or_else(|| val.get("session_id"))
        .or_else(|| val.get("sessionId"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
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
mod batch_arg_tests {
    use super::*;

    #[test]
    fn normalize_windows_batch_args_flattens_newlines_without_dropping_content() {
        let args = normalize_windows_batch_args(vec![
            "-p=line1\r\nline2\nline3\rline4".to_string(),
            "--output-format".to_string(),
        ]);
        assert_eq!(args[0], "-p=line1  line2  line3  line4");
        assert_eq!(args[1], "--output-format");
    }
}
