//! Headless Pi Coding Agent CLI (`@earendil-works/pi-coding-agent` v1.12.0) command builder and
//! `--mode json` NDJSON parser.
//!
//! Strictly Zero-Interference & Pi CLI safety invariants:
//! - **CRITICAL 1**: NEVER emits `--model`, `--provider`, `--api-key`, `--no-mcp`, `--no-session`,
//!   `--base-url`, `--proxy`, or permission-bypass flags (`--yolo`, `-y`, `--auto`).
//! - **CRITICAL 2**: Working directory is ALWAYS applied via `Command::current_dir(cwd)`.
//! - **CRITICAL 3**: Prompt is always separated with `--` so prompts beginning with `-` are never
//!   parsed as CLI options.
//! - Parses ONLY `stdout` JSONL (`stderr` carries diagnostics/logs and is drained solely for
//!   failure diagnostics, never fed to [`PiStreamParser`]).
//! - Records are split strictly on LF (`\n`, optional preceding `\r`), matching `docs/json.md`
//!   (Unicode U+2028/U+2029 inside JSON strings are never treated as record boundaries).

use crate::layout::{
    PiLayout, is_windows_batch_file, unwrap_windows_cmd_shim, validate_session_id,
};
use flock_core::{FlockError, Result, StreamDeltaKind, StreamDeltaPayload, WsUiEvent};
use serde_json::Value;
use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::process::Stdio;
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, BufReader};
use tokio::process::Command;
use tokio::sync::broadcast;

/// Default headless Pi CLI execution timeout (5 minutes).
pub const DEFAULT_PI_CLI_TIMEOUT: Duration = Duration::from_secs(300);

/// Mode for headless Pi CLI invocation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PiCliMode {
    New {
        cwd: Option<String>,
        name: Option<String>,
        append_system_prompt: Option<String>,
    },
    Resume {
        session_id: String,
        cwd: Option<String>,
        append_system_prompt: Option<String>,
    },
}

impl PiCliMode {
    pub fn cwd(&self) -> Option<&str> {
        match self {
            Self::New { cwd, .. } | Self::Resume { cwd, .. } => {
                cwd.as_deref().map(str::trim).filter(|s| !s.is_empty())
            }
        }
    }
}

/// Builds argv for headless `pi` CLI invocation (v1.12.0).
///
/// - New: `["-p", "--mode", "json", ("--name", title)?, ("--append-system-prompt", ctx)?, "--", prompt]`
/// - Resume: `["-p", "--mode", "json", "--session-id", session_id, ("--append-system-prompt", ctx)?, "--", prompt]`
///
/// Zero-Interference invariants:
/// - `_skip_permissions` is intentionally ignored.
/// - Per-invocation model override: only emits `--model <m>` when `model` is explicitly provided;
///   never modifies local config files.
/// - NEVER emits `--provider`, `--api-key`, `--no-mcp`, `--no-session`, `--base-url`,
///   `--proxy`, `--yolo`, `-y`, or `--auto`.
/// - Working directory is passed exclusively via `Command::current_dir`.
pub fn build_pi_args(mode: &PiCliMode, prompt: &str, _skip_permissions: bool) -> Vec<String> {
    build_pi_args_with_model(mode, prompt, _skip_permissions, None)
}

pub fn build_pi_args_with_model(
    mode: &PiCliMode,
    prompt: &str,
    _skip_permissions: bool,
    model: Option<&str>,
) -> Vec<String> {
    let mut args = Vec::with_capacity(13);
    args.push("-p".to_string());
    args.push("--mode".to_string());
    args.push("json".to_string());
    if let Some(m) = model.map(str::trim).filter(|s| !s.is_empty()) {
        args.push("--model".to_string());
        args.push(m.to_string());
    }

    match mode {
        PiCliMode::New {
            name,
            append_system_prompt,
            ..
        } => {
            if let Some(title) = name.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                args.push("--name".to_string());
                args.push(title.to_string());
            }
            if let Some(ctx) = append_system_prompt
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                args.push("--append-system-prompt".to_string());
                args.push(ctx.to_string());
            }
        }
        PiCliMode::Resume {
            session_id,
            append_system_prompt,
            ..
        } => {
            args.push("--session-id".to_string());
            args.push(session_id.trim().to_string());
            if let Some(ctx) = append_system_prompt
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                args.push("--append-system-prompt".to_string());
                args.push(ctx.to_string());
            }
        }
    }

    args.push("--".to_string());
    args.push(prompt.to_string());
    args
}

/// Aggregated result returned after parsing a full `pi -p --mode json` NDJSON stream.
#[derive(Debug, Clone)]
pub struct PiStreamSummary {
    pub session_id: Option<String>,
    pub session_cwd: Option<String>,
    pub session_name: Option<String>,
    pub final_response: Option<String>,
    pub is_error: bool,
    pub error_message: Option<String>,
    pub aborted: bool,
    pub usage: Option<Value>,
    pub sent_via_flock_send: bool,
}

/// Incremental NDJSON parser for `pi -p --mode json` `stdout` (`JsonAgentSessionEvent`).
#[derive(Debug)]
pub struct PiStreamParser {
    peer_id: String,
    initial_session_id: String,
    room_id: Option<String>,
    message_id: Option<String>,
    discovered_session_id: Option<String>,
    discovered_cwd: Option<String>,
    session_name: Option<String>,
    parsed_any_json: bool,
    emitted_any_delta: bool,
    text_chunks: Vec<String>,
    turn_streamed_text: bool,
    turn_streamed_thinking: bool,
    latest_assistant_text: Option<String>,
    tool_names: HashMap<String, String>,
    emitted_tool_calls: HashSet<String>,
    emitted_tool_results: HashSet<String>,
    latest_usage: Option<Value>,
    sent_via_flock_send: bool,
    aborted: bool,
    pending_error: Option<String>,
    is_error: bool,
    error_message: Option<String>,
}

impl PiStreamParser {
    pub fn new(
        peer_id: impl Into<String>,
        session_id: impl Into<String>,
        room_id: Option<String>,
        message_id: Option<String>,
    ) -> Self {
        Self {
            peer_id: peer_id.into(),
            initial_session_id: session_id.into(),
            room_id,
            message_id,
            discovered_session_id: None,
            discovered_cwd: None,
            session_name: None,
            parsed_any_json: false,
            emitted_any_delta: false,
            text_chunks: Vec::new(),
            turn_streamed_text: false,
            turn_streamed_thinking: false,
            latest_assistant_text: None,
            tool_names: HashMap::new(),
            emitted_tool_calls: HashSet::new(),
            emitted_tool_results: HashSet::new(),
            latest_usage: None,
            sent_via_flock_send: false,
            aborted: false,
            pending_error: None,
            is_error: false,
            error_message: None,
        }
    }

    pub fn discovered_session_id(&self) -> Option<&str> {
        self.discovered_session_id.as_deref()
    }

    pub fn discovered_cwd(&self) -> Option<&str> {
        self.discovered_cwd.as_deref()
    }

    pub fn session_name(&self) -> Option<&str> {
        self.session_name.as_deref()
    }

    pub fn latest_usage(&self) -> Option<&Value> {
        self.latest_usage.as_ref()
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

    pub fn aborted(&self) -> bool {
        self.aborted
    }

    /// Parses one Pi `stdout` NDJSON line and emits zero or more [`StreamDeltaPayload`]s.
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

        let ev_type = val.get("type").and_then(Value::as_str).unwrap_or("");
        if self.discovered_session_id.is_none() {
            self.discovered_session_id = extract_session_id(&val, ev_type).map(str::to_owned);
        }

        let mut deltas = Vec::new();

        match ev_type {
            // Bare session header emitted as Line 1 of `--mode json` stdout.
            "session" => {
                self.capture_session_header(&val);
            }
            "entry_appended" => {
                if let Some(entry) = val.get("entry").filter(|v| v.is_object()) {
                    let entry_type = entry.get("type").and_then(Value::as_str).unwrap_or("");
                    match entry_type {
                        "session" => self.capture_session_header(entry),
                        "session_info" => {
                            if let Some(name) = entry
                                .get("name")
                                .and_then(Value::as_str)
                                .map(str::trim)
                                .filter(|s| !s.is_empty())
                            {
                                self.session_name = Some(name.to_string());
                            }
                        }
                        _ => {}
                    }
                }
            }
            "session_info_changed" => {
                self.session_name = val
                    .get("name")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string);
            }
            "agent_start" | "turn_start" => {
                // Lifecycle boundary markers; no UI deltas needed.
            }
            "message_start" => {
                if let Some(msg) = val.get("message").filter(|v| v.is_object()) {
                    let role = msg.get("role").and_then(Value::as_str).unwrap_or("");
                    if role == "assistant" {
                        self.turn_streamed_text = false;
                        self.turn_streamed_thinking = false;
                        self.text_chunks.clear();
                    }
                }
            }
            "message_update" => {
                if let Some(usage) = val.get("usage").filter(|v| v.is_object()) {
                    self.latest_usage = Some(usage.clone());
                }
                if let Some(ev) = val
                    .get("assistantMessageEvent")
                    .filter(|v| v.is_object())
                {
                    self.parse_assistant_message_event(ev, &mut deltas);
                }
            }
            "message_end" => {
                if let Some(msg) = val.get("message").filter(|v| v.is_object()) {
                    self.parse_message_object(msg, &mut deltas);
                }
            }
            "turn_end" => {
                if let Some(msg) = val.get("message").filter(|v| v.is_object()) {
                    self.parse_turn_end_message(msg, &mut deltas);
                }
                if let Some(results) = val.get("toolResults").and_then(Value::as_array) {
                    for tr in results {
                        if tr.is_object() {
                            self.parse_tool_result_entry(tr, &mut deltas);
                        }
                    }
                }
            }
            "agent_end" => {
                let will_retry = val
                    .get("willRetry")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                if will_retry {
                    // Retry is scheduled; do not finalize any transient error yet.
                    return deltas;
                }
                if let Some(messages) = val.get("messages").and_then(Value::as_array) {
                    for msg in messages {
                        if msg.get("role").and_then(Value::as_str) == Some("toolResult") {
                            self.parse_tool_result_entry(msg, &mut deltas);
                        }
                    }
                }
                if let Some(err) = self.pending_error.take() {
                    self.is_error = true;
                    self.error_message = Some(err.clone());
                    let mut delta = self.make_delta(StreamDeltaKind::Status, err);
                    delta.is_error = Some(true);
                    deltas.push(delta);
                }
            }
            "agent_settled" => {
                let aborted = val
                    .get("aborted")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                if aborted {
                    self.aborted = true;
                    let err = self
                        .pending_error
                        .take()
                        .or_else(|| self.error_message.clone())
                        .unwrap_or_else(|| "Pi run was aborted".to_string());
                    self.is_error = true;
                    self.error_message = Some(err.clone());
                    let mut delta = self.make_delta(StreamDeltaKind::Status, err);
                    delta.is_error = Some(true);
                    deltas.push(delta);
                } else if let Some(err) = self.pending_error.take() {
                    self.is_error = true;
                    self.error_message = Some(err.clone());
                    let mut delta = self.make_delta(StreamDeltaKind::Status, err);
                    delta.is_error = Some(true);
                    deltas.push(delta);
                }
            }
            "tool_execution_start" => {
                let call_id = val
                    .get("toolCallId")
                    .or_else(|| val.get("callId"))
                    .and_then(Value::as_str)
                    .map(str::to_string);
                let tool_name = val
                    .get("toolName")
                    .or_else(|| val.get("name"))
                    .and_then(Value::as_str)
                    .unwrap_or("tool")
                    .to_string();
                let tool_input = val.get("args").and_then(serialize_compact_non_null);
                self.emit_tool_call_once(call_id, tool_name, tool_input, &mut deltas);
            }
            "tool_execution_update" => {
                // Keep tool name registered; avoid flooding UI deltas with partial snapshots.
                if let (Some(cid), Some(name)) = (
                    val.get("toolCallId").and_then(Value::as_str),
                    val.get("toolName").and_then(Value::as_str),
                ) {
                    self.tool_names
                        .entry(cid.to_string())
                        .or_insert_with(|| name.to_string());
                }
            }
            "tool_execution_end" => {
                self.parse_tool_result_entry(&val, &mut deltas);
            }
            "auto_retry_end" => {
                let success = val
                    .get("success")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                if success {
                    self.pending_error = None;
                } else if let Some(err) = val
                    .get("finalError")
                    .and_then(extract_error_message)
                    .or_else(|| extract_error_message(&val))
                {
                    self.is_error = true;
                    self.error_message = Some(err.clone());
                    let mut delta = self.make_delta(StreamDeltaKind::Status, err);
                    delta.is_error = Some(true);
                    deltas.push(delta);
                }
            }
            "error" => {
                let err = val
                    .get("error")
                    .and_then(extract_error_message)
                    .or_else(|| extract_error_message(&val))
                    .unwrap_or_else(|| "Pi CLI stream error".to_string());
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

    fn capture_session_header(&mut self, obj: &Value) {
        if self.discovered_session_id.is_none()
            && let Some(id) = obj
                .get("id")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|id| validate_session_id(id))
        {
            self.discovered_session_id = Some(id.to_string());
        }
        if self.discovered_cwd.is_none()
            && let Some(cwd) = obj
                .get("cwd")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
        {
            self.discovered_cwd = Some(cwd.to_string());
        }
    }

    fn parse_assistant_message_event(&mut self, ev: &Value, deltas: &mut Vec<StreamDeltaPayload>) {
        let sub_type = ev.get("type").and_then(Value::as_str).unwrap_or("");
        match sub_type {
            "text_delta" => {
                if let Some(d) = ev.get("delta").and_then(Value::as_str)
                    && !d.is_empty()
                {
                    self.turn_streamed_text = true;
                    self.text_chunks.push(d.to_string());
                    deltas.push(self.make_delta(StreamDeltaKind::Text, d.to_string()));
                }
            }
            "thinking_delta" => {
                if let Some(d) = ev.get("delta").and_then(Value::as_str)
                    && !d.is_empty()
                {
                    self.turn_streamed_thinking = true;
                    deltas.push(self.make_delta(StreamDeltaKind::Thinking, d.to_string()));
                }
            }
            "toolcall_start" => {
                let call_id = ev
                    .get("id")
                    .or_else(|| ev.get("toolCallId"))
                    .and_then(Value::as_str)
                    .map(str::to_string);
                let tool_name = ev
                    .get("toolName")
                    .or_else(|| ev.get("name"))
                    .and_then(Value::as_str)
                    .unwrap_or("tool")
                    .to_string();
                self.emit_tool_call_once(call_id, tool_name, None, deltas);
            }
            "toolcall_end" => {
                if let Some(tc) = ev.get("toolCall").filter(|v| v.is_object()) {
                    let call_id = tc
                        .get("id")
                        .and_then(Value::as_str)
                        .map(str::to_string);
                    let tool_name = tc
                        .get("name")
                        .and_then(Value::as_str)
                        .unwrap_or("tool")
                        .to_string();
                    let tool_input = tc
                        .get("arguments")
                        .or_else(|| tc.get("input"))
                        .and_then(serialize_compact_non_null);
                    self.emit_tool_call_once(call_id, tool_name, tool_input, deltas);
                }
            }
            "error" => {
                let err = ev
                    .get("error")
                    .and_then(extract_error_message)
                    .or_else(|| ev.get("reason").and_then(extract_error_message))
                    .unwrap_or_else(|| "Pi assistant stream error".to_string());
                self.pending_error = Some(err);
            }
            "done" => {
                if ev.get("reason").and_then(Value::as_str) == Some("error") {
                    let err = ev
                        .get("message")
                        .and_then(extract_error_message)
                        .unwrap_or_else(|| "Pi assistant stream ended with error".to_string());
                    self.pending_error = Some(err);
                }
            }
            _ => {}
        }
    }

    fn parse_message_object(&mut self, msg: &Value, deltas: &mut Vec<StreamDeltaPayload>) {
        let role = msg.get("role").and_then(Value::as_str).unwrap_or("");
        match role {
            "assistant" => self.parse_assistant_message(msg, deltas),
            "toolResult" => self.parse_tool_result_entry(msg, deltas),
            _ => {}
        }
    }

    fn parse_assistant_message(&mut self, msg: &Value, deltas: &mut Vec<StreamDeltaPayload>) {
        if let Some(usage) = msg.get("usage").filter(|v| v.is_object()) {
            self.latest_usage = Some(usage.clone());
        }

        let mut collected_text = Vec::new();
        if let Some(content) = msg.get("content") {
            match content {
                Value::String(s) if !s.is_empty() => {
                    collected_text.push(s.clone());
                    if !self.turn_streamed_text {
                        deltas.push(self.make_delta(StreamDeltaKind::Text, s.clone()));
                    }
                }
                Value::Array(parts) => {
                    for part in parts {
                        if let Some(s) = part.as_str() {
                            if !s.is_empty() {
                                collected_text.push(s.to_string());
                                if !self.turn_streamed_text {
                                    deltas.push(self.make_delta(StreamDeltaKind::Text, s.to_string()));
                                }
                            }
                            continue;
                        }
                        let kind = part.get("type").and_then(Value::as_str).unwrap_or("");
                        match kind {
                            "text" | "output_text" => {
                                if let Some(text) = part.get("text").and_then(Value::as_str)
                                    && !text.is_empty()
                                {
                                    collected_text.push(text.to_string());
                                    if !self.turn_streamed_text {
                                        deltas.push(
                                            self.make_delta(StreamDeltaKind::Text, text.to_string()),
                                        );
                                    }
                                }
                            }
                            "thinking" | "think" | "reasoning" => {
                                if !self.turn_streamed_thinking
                                    && let Some(think) = part
                                        .get("thinking")
                                        .or_else(|| part.get("text"))
                                        .or_else(|| part.get("think"))
                                        .and_then(Value::as_str)
                                    && !think.is_empty()
                                {
                                    deltas.push(
                                        self.make_delta(StreamDeltaKind::Thinking, think.to_string()),
                                    );
                                }
                            }
                            "toolCall" | "tool_use" | "tool_call" | "function_call" => {
                                let call_id = part
                                    .get("id")
                                    .or_else(|| part.get("call_id"))
                                    .or_else(|| part.get("toolCallId"))
                                    .and_then(Value::as_str)
                                    .map(str::to_string);
                                let tool_name = part
                                    .get("name")
                                    .or_else(|| part.get("toolName"))
                                    .and_then(Value::as_str)
                                    .unwrap_or("tool")
                                    .to_string();
                                let tool_input = part
                                    .get("arguments")
                                    .or_else(|| part.get("input"))
                                    .and_then(serialize_compact_non_null);
                                self.emit_tool_call_once(call_id, tool_name, tool_input, deltas);
                            }
                            _ => {}
                        }
                    }
                }
                _ => {}
            }
        }

        if !collected_text.is_empty() {
            let joined = collected_text.join("");
            if !joined.trim().is_empty() {
                self.latest_assistant_text = Some(joined);
            }
        } else if !self.text_chunks.is_empty() {
            let joined = self.text_chunks.join("");
            if !joined.trim().is_empty() {
                self.latest_assistant_text = Some(joined);
            }
        }

        let stop_reason = msg.get("stopReason").and_then(Value::as_str).unwrap_or("");
        match stop_reason {
            "aborted" => {
                self.aborted = true;
                let err = msg
                    .get("errorMessage")
                    .and_then(extract_error_message)
                    .unwrap_or_else(|| "Pi run was aborted".to_string());
                self.pending_error = Some(err);
            }
            "error" => {
                let err = msg
                    .get("errorMessage")
                    .and_then(extract_error_message)
                    .unwrap_or_else(|| "Pi assistant returned error".to_string());
                self.pending_error = Some(err);
            }
            "stop" | "toolUse" | "length" => {
                self.pending_error = None;
            }
            _ => {
                if let Some(err) = msg.get("errorMessage").and_then(extract_error_message) {
                    self.pending_error = Some(err);
                } else if self.latest_assistant_text.is_some() {
                    self.pending_error = None;
                }
            }
        }
        self.turn_streamed_text = false;
        self.turn_streamed_thinking = false;
    }

    fn parse_turn_end_message(&mut self, msg: &Value, deltas: &mut Vec<StreamDeltaPayload>) {
        // Only fill in text/tool calls if `message_end` wasn't already received.
        if msg.get("role").and_then(Value::as_str) != Some("assistant") {
            return;
        }
        if self.latest_assistant_text.is_none() {
            self.parse_assistant_message(msg, deltas);
        } else if let Some(parts) = msg.get("content").and_then(Value::as_array) {
            for part in parts {
                let kind = part.get("type").and_then(Value::as_str).unwrap_or("");
                if matches!(kind, "toolCall" | "tool_use" | "tool_call" | "function_call") {
                    let call_id = part
                        .get("id")
                        .or_else(|| part.get("toolCallId"))
                        .and_then(Value::as_str)
                        .map(str::to_string);
                    let tool_name = part
                        .get("name")
                        .or_else(|| part.get("toolName"))
                        .and_then(Value::as_str)
                        .unwrap_or("tool")
                        .to_string();
                    let tool_input = part
                        .get("arguments")
                        .or_else(|| part.get("input"))
                        .and_then(serialize_compact_non_null);
                    self.emit_tool_call_once(call_id, tool_name, tool_input, deltas);
                }
            }
        }
    }

    fn emit_tool_call_once(
        &mut self,
        call_id: Option<String>,
        tool_name: String,
        tool_input: Option<String>,
        deltas: &mut Vec<StreamDeltaPayload>,
    ) {
        if let Some(ref cid) = call_id {
            self.tool_names.insert(cid.clone(), tool_name.clone());
        }
        let should_emit = call_id
            .as_ref()
            .is_none_or(|cid| self.emitted_tool_calls.insert(cid.clone()));
        if should_emit {
            let mut delta = self.make_delta(StreamDeltaKind::ToolCall, String::new());
            delta.call_id = call_id;
            delta.tool_name = Some(tool_name);
            delta.tool_input = tool_input;
            deltas.push(delta);
        }
    }

    fn parse_tool_result_entry(&mut self, val: &Value, deltas: &mut Vec<StreamDeltaPayload>) {
        let call_id = val
            .get("toolCallId")
            .or_else(|| val.get("tool_call_id"))
            .or_else(|| val.get("call_id"))
            .and_then(Value::as_str)
            .map(str::to_string);

        let resolved_name = val
            .get("toolName")
            .or_else(|| val.get("name"))
            .or_else(|| val.get("tool_name"))
            .and_then(Value::as_str)
            .map(str::to_string)
            .or_else(|| {
                call_id
                    .as_ref()
                    .and_then(|cid| self.tool_names.get(cid).cloned())
            });

        let output_text = val
            .get("result")
            .and_then(extract_tool_result_text)
            .or_else(|| val.get("content").and_then(extract_tool_content_text))
            .or_else(|| val.get("output").and_then(extract_tool_content_text));

        let denied_by_rule = output_text
            .as_deref()
            .is_some_and(|s| s.contains("was denied by permission rule"));
        let is_err = val
            .get("isError")
            .or_else(|| val.get("is_error"))
            .and_then(Value::as_bool)
            .unwrap_or(false)
            || denied_by_rule;

        if !is_err
            && resolved_name
                .as_deref()
                .is_some_and(is_flock_send_tool_name)
        {
            self.sent_via_flock_send = true;
        }

        let should_emit = call_id
            .as_ref()
            .is_none_or(|cid| self.emitted_tool_results.insert(cid.clone()));
        if should_emit {
            let mut delta = self.make_delta(StreamDeltaKind::ToolResult, String::new());
            delta.call_id = call_id;
            delta.tool_name = resolved_name;
            delta.tool_output = output_text;
            delta.is_error = Some(is_err);
            deltas.push(delta);
        }
    }

    fn make_delta(&self, kind: StreamDeltaKind, delta: String) -> StreamDeltaPayload {
        StreamDeltaPayload {
            peer_id: self.peer_id.clone(),
            session_id: self
                .discovered_session_id()
                .unwrap_or(&self.initial_session_id)
                .to_owned(),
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

    /// Consumes the parser and produces a [`PiStreamSummary`].
    pub fn finish(mut self) -> PiStreamSummary {
        if let Some(err) = self.pending_error.take()
            && !self.is_error
        {
            self.is_error = true;
            self.error_message = Some(err);
        }

        let final_response = self
            .latest_assistant_text
            .or_else(|| {
                if !self.text_chunks.is_empty() {
                    Some(self.text_chunks.join(""))
                } else {
                    None
                }
            })
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());

        PiStreamSummary {
            session_id: self.discovered_session_id,
            session_cwd: self.discovered_cwd,
            session_name: self.session_name,
            final_response,
            is_error: self.is_error,
            error_message: self.error_message,
            aborted: self.aborted,
            usage: self.latest_usage,
            sent_via_flock_send: self.sent_via_flock_send,
        }
    }
}

/// Outcome returned by [`run_pi_cli`].
#[derive(Debug, Clone)]
pub struct PiCliRunOutcome {
    pub session_id: Option<String>,
    pub session_name: Option<String>,
    pub reply_text: Option<String>,
    pub usage: Option<Value>,
    pub sent_via_flock_send: bool,
}

/// Executes headless Pi Coding Agent CLI (`pi -p --mode json ... -- <prompt>`) as a subprocess,
/// streaming parsed [`StreamDeltaPayload`] events from `stdout` to `ui_tx` and firing
/// `on_session_discovered` immediately when the session header or `entry_appended` arrives.
///
/// `stderr` is drained separately and NEVER parsed as stream JSONL.
#[allow(clippy::too_many_arguments)]
pub async fn run_pi_cli(
    cli_bin: &Path,
    layout: &PiLayout,
    mode: &PiCliMode,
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
) -> Result<PiCliRunOutcome> {
    let raw_args = build_pi_args_with_model(mode, prompt, skip_permissions, model);
    let path_env = std::env::var_os("PATH");
    let unwrapped = if is_windows_batch_file(cli_bin) {
        let search_dirs = layout.shim_search_dirs(path_env.as_ref());
        unwrap_windows_cmd_shim(cli_bin, &search_dirs, cfg!(windows))
    } else {
        None
    };

    let (program, prefix_args) = match unwrapped {
        Some((prog, prefix)) => (prog, prefix),
        None => (cli_bin.to_path_buf(), Vec::new()),
    };

    let mut cmd = Command::new(&program);
    cmd.args(&prefix_args);
    cmd.args(&raw_args);
    cmd.env("PI_CODING_AGENT_DIR", &layout.agent_dir);
    cmd.env("PI_CODING_AGENT_SESSION_DIR", layout.sessions_dir());

    cmd.stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);

    #[cfg(windows)]
    {
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }

    // Working directory is ALWAYS passed via `current_dir`.
    if let Some(dir) = mode.cwd() {
        let p = Path::new(dir);
        if p.is_dir() {
            cmd.current_dir(p);
        }
    }

    flock_core::subprocess::scrub_flock_internal_env(cmd.as_std_mut());
    #[cfg(windows)]
    flock_core::subprocess::validate_windows_batch_args(cmd.as_std())?;
    let mut child = cmd.spawn().map_err(|e| {
        FlockError::Internal(format!(
            "failed to spawn pi CLI ({}): {e}",
            program.display()
        ))
    })?;

    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| FlockError::Internal("pi stdout unavailable".to_string()))?;
    let stderr = child
        .stderr
        .take()
        .ok_or_else(|| FlockError::Internal("pi stderr unavailable".to_string()))?;

    // Drain stderr independently (diagnostics are ignored unless CLI fails).
    let mut stderr_task = tokio::task::JoinSet::new();
    stderr_task.spawn(async move {
        let mut buf = Vec::new();
        let mut reader = BufReader::new(stderr);
        let _ = reader.read_to_end(&mut buf).await;
        String::from_utf8_lossy(&buf).into_owned()
    });

    let mut parser = PiStreamParser::new(peer_id, initial_session_id, room_id, message_id);
    // A resume already owns its session before any stream event arrives.
    if let PiCliMode::Resume { session_id, .. } = mode
        && validate_session_id(session_id)
    {
        parser.discovered_session_id = Some(session_id.trim().to_owned());
    }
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
                let was_unbound = parser.discovered_session_id().is_none();
                let deltas = parser.parse_line(trimmed);
                if !prev_parsed && !parser.parsed_any_json() {
                    plain_lines.push(trimmed.to_string());
                }
                if was_unbound
                    && let Some(sid) = parser.discovered_session_id()
                    && let Some(cb) = on_session_discovered
                {
                    cb(sid);
                }
                if let Some(ref tx) = ui_tx_cloned {
                    for delta in deltas {
                        let _ = tx.send(WsUiEvent::StreamDelta(delta));
                    }
                }
            }
            Ok(Ok(None)) => break,
            Ok(Err(e)) => {
                let _ = tokio::time::timeout_at(overall_deadline, child.kill()).await;
                let _ = finish_stderr.await;
                return Err(FlockError::Internal(format!("pi wait failed: {e}")));
            }
            Err(_) => {
                let now = tokio::time::Instant::now();
                let _ = tokio::time::timeout_at(overall_deadline, child.kill()).await;
                let _ = finish_stderr.await;
                if now >= overall_deadline {
                    return Err(FlockError::Internal(format!(
                        "pi CLI timed out after {}s overall",
                        overall_cap.as_secs()
                    )));
                }
                return Err(FlockError::Internal(format!(
                    "pi CLI timed out after {}s without output",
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
            return Err(FlockError::Internal(format!("pi wait failed: {e}")));
        }
        Err(_) => {
            let _ = tokio::time::timeout_at(overall_deadline, child.kill()).await;
            let _ = finish_stderr.await;
            return Err(FlockError::Internal(format!(
                "pi CLI timed out after {}s waiting for exit",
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
        return Err(FlockError::Internal(format!("pi CLI failed: {detail}")));
    }

    let reply_text = summary.final_response.or_else(|| {
        if !parsed_any_json && !plain_lines.is_empty() {
            Some(plain_lines.join("\n"))
        } else {
            None
        }
    });

    Ok(PiCliRunOutcome {
        session_id: summary.session_id,
        session_name: summary.session_name,
        reply_text,
        usage: summary.usage,
        sent_via_flock_send: summary.sent_via_flock_send,
    })
}

/// Checks whether a tool name represents Flock's `flock_send` tool (e.g. `mcp__flock__flock_send`
/// or `flock_send`).
pub fn is_flock_send_tool_name(name: &str) -> bool {
    let lower = name.trim().to_ascii_lowercase();
    lower == "flock_send"
        || lower.ends_with("__flock_send")
        || lower.ends_with("_flock_send")
}

fn extract_session_id<'a>(val: &'a Value, ev_type: &str) -> Option<&'a str> {
    fn valid_id(value: &Value) -> Option<&str> {
        let id = value.as_str()?.trim();
        validate_session_id(id).then_some(id)
    }

    if ev_type == "session" {
        if let Some(id) = val.get("id").and_then(valid_id) {
            return Some(id);
        }
    }
    if ev_type == "entry_appended"
        && let Some(entry) = val.get("entry")
        && entry.get("type").and_then(Value::as_str) == Some("session")
        && let Some(id) = entry.get("id").and_then(valid_id)
    {
        return Some(id);
    }

    let containers = ["data", "payload", "meta", "session"];
    for object in std::iter::once(val).chain(containers.iter().filter_map(|key| val.get(*key))) {
        for key in ["session_id", "sessionId"] {
            if let Some(id) = object.get(key).and_then(valid_id) {
                return Some(id);
            }
        }
    }
    None
}

fn extract_tool_result_text(val: &Value) -> Option<String> {
    if let Some(obj) = val.as_object() {
        if let Some(content) = obj.get("content") {
            return extract_tool_content_text(content);
        }
        if let Some(text) = obj.get("text").and_then(Value::as_str) {
            let t = text.trim();
            return (!t.is_empty()).then(|| t.to_string());
        }
    }
    extract_tool_content_text(val)
}

fn extract_tool_content_text(val: &Value) -> Option<String> {
    match val {
        Value::Null => None,
        Value::String(s) => {
            let t = s.trim();
            (!t.is_empty()).then(|| t.to_string())
        }
        Value::Array(arr) => {
            let parts: Vec<String> = arr
                .iter()
                .filter_map(|item| {
                    if let Some(s) = item.as_str() {
                        let t = s.trim();
                        (!t.is_empty()).then(|| t.to_string())
                    } else if let Some(t) = item.get("text").and_then(Value::as_str) {
                        let trimmed = t.trim();
                        (!trimmed.is_empty()).then(|| trimmed.to_string())
                    } else {
                        serialize_compact_non_null(item)
                    }
                })
                .collect();
            (!parts.is_empty()).then(|| parts.join("\n"))
        }
        other => serialize_compact_non_null(other),
    }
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
    for key in ["errorMessage", "finalError", "message", "detail", "reason", "error"] {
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

#[cfg(test)]
mod session_id_tests {
    use super::*;

    #[cfg(unix)]
    async fn resume(script: &str) -> (Result<PiCliRunOutcome>, broadcast::Receiver<WsUiEvent>) {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().unwrap();
        let bin = dir.path().join("pi");
        std::fs::write(&bin, format!("#!/bin/sh\n{script}\n")).unwrap();
        std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o700)).unwrap();
        let mode = PiCliMode::Resume {
            session_id: "existing".into(),
            cwd: None,
            append_system_prompt: None,
        };
        let (tx, rx) = broadcast::channel(8);
        let outcome = run_pi_cli(
            &bin,
            &PiLayout::from_roots(dir.path(), dir.path()),
            &mode,
            "hello",
            "pi",
            "existing",
            None,
            None,
            Some(&tx),
            Some(&|sid| assert_eq!(sid, "existing")),
            Duration::from_secs(10),
            false,
            None,
        )
        .await;
        (outcome, rx)
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn resumed_session_cannot_be_redirected_by_the_first_event() {
        let (outcome, mut rx) = resume(
            r#"echo '{"type":"session","version":3,"id":"other","cwd":"/tmp"}'
echo '{"type":"message_update","usage":{},"assistantMessageEvent":{"type":"text_delta","contentIndex":0,"delta":"ok"}}'"#,
        )
        .await;
        let outcome = outcome.unwrap();
        assert_eq!(outcome.session_id.as_deref(), Some("existing"));
        let WsUiEvent::StreamDelta(delta) = rx.try_recv().unwrap() else {
            panic!("expected a text delta");
        };
        assert_eq!(delta.session_id, "existing");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn resume_preserves_the_reply_without_an_id_and_propagates_failures() {
        let (outcome, _) = resume(
            r#"echo '{"type":"message_end","message":{"role":"assistant","content":[{"type":"text","text":"ok"}],"stopReason":"stop"}}'"#,
        )
        .await;
        let outcome = outcome.unwrap();
        assert_eq!(outcome.session_id.as_deref(), Some("existing"));
        assert_eq!(outcome.reply_text.as_deref(), Some("ok"));
        for script in [
            "exit 1",
            r#"echo '{"type":"error","message":"cannot resume"}'"#,
            r#"echo '{"type":"agent_settled","aborted":true}'"#,
            r#"echo '{"type":"auto_retry_end","success":false,"attempt":3,"finalError":"overloaded"}'"#,
        ] {
            assert!(resume(script).await.0.is_err(), "{script}");
        }
    }

    #[test]
    fn stream_binds_only_the_first_valid_session_id() {
        let mut parser = PiStreamParser::new("pi", "placeholder", None, None);
        for line in [
            r#"{"type":"tool_execution_end","toolCallId":"tool-1","toolName":"bash","result":{}}"#,
            r#"{"type":"message_end","message":{"id":"msg-1","role":"assistant","content":[]}}"#,
            r#"{"type":"session","version":3,"id":"../invalid"}"#,
            r#"{"type":"entry_appended","entry":{"type":"custom","id":"custom-1"}}"#,
            r#"{"type":"entry_appended","entry":{"type":"session","id":"a/b"}}"#,
        ] {
            parser.parse_line(line);
            assert_eq!(parser.discovered_session_id(), None, "{line}");
        }
        parser.parse_line(r#"{"type":"session","version":3,"id":"first","cwd":"/repo"}"#);
        assert_eq!(parser.discovered_session_id(), Some("first"));
        assert_eq!(parser.discovered_cwd(), Some("/repo"));
        parser.parse_line(r#"{"type":"entry_appended","entry":{"type":"session","id":"second"}}"#);
        let deltas = parser.parse_line(
            r#"{"type":"message_update","usage":{},"assistantMessageEvent":{"type":"text_delta","contentIndex":0,"delta":"ok"}}"#,
        );
        assert_eq!(deltas[0].session_id, "first");
        assert_eq!(parser.finish().session_id.as_deref(), Some("first"));
    }

    #[test]
    fn transient_error_cleared_by_retry_success_or_subsequent_message() {
        let mut parser = PiStreamParser::new("pi", "placeholder", None, None);
        parser.parse_line(
            r#"{"type":"message_end","message":{"role":"assistant","content":[],"stopReason":"error","errorMessage":"529 overloaded"}}"#,
        );
        parser.parse_line(r#"{"type":"agent_end","messages":[],"willRetry":true}"#);
        parser.parse_line(r#"{"type":"auto_retry_end","success":true,"attempt":2}"#);
        parser.parse_line(
            r#"{"type":"message_end","message":{"role":"assistant","content":[{"type":"text","text":"recovered"}],"stopReason":"stop"}}"#,
        );
        parser.parse_line(r#"{"type":"agent_end","messages":[],"willRetry":false}"#);
        parser.parse_line(r#"{"type":"agent_settled","aborted":false}"#);
        let summary = parser.finish();
        assert!(!summary.is_error);
        assert_eq!(summary.final_response.as_deref(), Some("recovered"));
    }
}

#[cfg(all(test, unix))]
mod stderr_tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    #[tokio::test]
    async fn inherited_stderr_does_not_block_stdout_error() {
        let dir = tempfile::tempdir().unwrap();
        let bin = dir.path().join("pi");
        std::fs::write(&bin, "#!/bin/sh\nsleep 8 >/dev/null &\nprintf '\\377\\n'\n").unwrap();
        std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o700)).unwrap();
        let layout = PiLayout::from_roots(dir.path(), dir.path());
        let mode = PiCliMode::New {
            cwd: None,
            name: None,
            append_system_prompt: None,
        };
        let run = run_pi_cli(
            &bin,
            &layout,
            &mode,
            "hello",
            "pi",
            "session",
            None,
            None,
            None,
            None,
            Duration::from_secs(5),
            false,
            None,
        );
        let error = tokio::time::timeout(Duration::from_secs(6), run)
            .await
            .expect("stderr inherited by a descendant blocked stdout error")
            .unwrap_err();
        assert!(error.to_string().contains("wait failed"));
    }

    #[tokio::test]
    async fn inherited_stderr_does_not_block_exit() {
        let dir = tempfile::tempdir().unwrap();
        let bin = dir.path().join("pi");
        std::fs::write(&bin, "#!/bin/sh\nsleep 8 >/dev/null &\necho done\n").unwrap();
        std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o700)).unwrap();
        let layout = PiLayout::from_roots(dir.path(), dir.path());
        let mode = PiCliMode::New {
            cwd: None,
            name: None,
            append_system_prompt: None,
        };
        let run = run_pi_cli(
            &bin,
            &layout,
            &mode,
            "hello",
            "pi",
            "session",
            None,
            None,
            None,
            None,
            Duration::from_secs(5),
            false,
            None,
        );
        let outcome = tokio::time::timeout(Duration::from_secs(6), run)
            .await
            .expect("stderr inherited by a descendant blocked exit")
            .unwrap();
        assert_eq!(outcome.reply_text.as_deref(), Some("done"));
    }

    #[test]
    fn pi_args_model_override_preserves_default_and_injects_when_set() {
        let mode = PiCliMode::New {
            cwd: None,
            name: None,
            append_system_prompt: None,
        };
        let base = build_pi_args(&mode, "hello", false);
        assert_eq!(build_pi_args_with_model(&mode, "hello", false, None), base);
        assert!(!base.iter().any(|a| a == "--model"));

        let with_m = build_pi_args_with_model(&mode, "hello", false, Some("provider/model-1"));
        assert!(with_m.windows(2).any(|w| w == ["--model", "provider/model-1"]));
    }
}
