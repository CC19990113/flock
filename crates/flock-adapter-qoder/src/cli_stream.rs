//! Headless `qoder` / `qodercli` / `qoderclicn` CLI command builder, Windows `.cmd`/`.bat` shim
//! unwrapper, and `--output-format stream-json` NDJSON stream parser.
//!
//! Strictly Zero-Interference:
//! - NEVER passes `--allowed-mcp-server-names` (so user's other MCP servers remain visible).
//! - NEVER passes `--model`, `--provider`, `--api-key`, `--base-url`, or proxy flags.
//! - Uses `-p <prompt> --output-format stream-json [-w <cwd>] [-r <session_id>]
//!   [--dangerously-skip-permissions] --allowed-tools <mcp__flock__flock_* tools>`.
//! - Only emits `--dangerously-skip-permissions` when `skip_permissions == true`.

use crate::layout::{QoderCliCommand, is_windows_batch_file, unwrap_windows_cmd_shim};
use crate::session_log::{tool_call_id, tool_result_is_error, tool_result_payload};
use flock_core::{FlockError, Result, StreamDeltaKind, StreamDeltaPayload, WsUiEvent};
use serde_json::Value;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, BufReader};
use tokio::process::Command;
use tokio::sync::broadcast;

/// Default headless Qoder CLI execution timeout (5 minutes).
pub const DEFAULT_QODER_CLI_TIMEOUT: Duration = Duration::from_secs(300);

// Reaping the child needs its own budget after the command deadline expires.
const KILL_TIMEOUT: Duration = Duration::from_secs(5);

/// Comma-separated Flock MCP tools allowed during headless Qoder CLI runs.
///
/// Zero-Interference Invariant: explicitly grants only Flock's managed `mcp__flock__flock_*` tools
/// via `--allowed-tools` and NEVER passes `--allowed-mcp-server-names` (which would hide the
/// user's other configured MCP servers).
pub const QODER_FLOCK_MCP_ALLOWED_TOOLS: &str = "mcp__flock__flock_roster,mcp__flock__flock_list_sessions,mcp__flock__flock_sessiongraph,mcp__flock__flock_memory,mcp__flock__flock_send,mcp__flock__flock_wait_inbox,mcp__flock__flock_room_history,mcp__flock__flock_report_status,mcp__flock__flock_mcp_list,mcp__flock__flock_mcp_schema,mcp__flock__flock_mcp_call,mcp__flock__flock_goal";

/// Mode for headless `qoder -p` invocation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum QoderCliMode {
    New {
        cwd: Option<String>,
    },
    Resume {
        session_id: String,
        cwd: Option<String>,
    },
}

impl QoderCliMode {
    pub fn cwd(&self) -> Option<&str> {
        match self {
            Self::New { cwd } | Self::Resume { cwd, .. } => {
                cwd.as_deref().map(str::trim).filter(|s| !s.is_empty())
            }
        }
    }
}

/// Builds argv for headless `qoder -p <prompt> --output-format stream-json`.
///
/// Zero-Interference Invariant:
/// - NEVER emits `--allowed-mcp-server-names` (would mask user's other MCP servers).
/// - Per-invocation model override: only emits `--model <m>` when `model` is explicitly provided;
///   never modifies local config files.
/// - NEVER emits `--provider`, `--api-key`, `--base-url`, or proxy flags.
/// - Emits `--dangerously-skip-permissions` ONLY when `skip_permissions` is `true`.
pub fn build_qoder_args(mode: &QoderCliMode, prompt: &str, skip_permissions: bool) -> Vec<String> {
    build_qoder_args_with_model(mode, prompt, skip_permissions, None)
}

pub fn build_qoder_args_with_model(
    mode: &QoderCliMode,
    prompt: &str,
    skip_permissions: bool,
    model: Option<&str>,
) -> Vec<String> {
    let mut args = vec![
        "-p".to_string(),
        prompt.to_string(),
        "--output-format".to_string(),
        "stream-json".to_string(),
    ];

    if let Some(m) = model.map(str::trim).filter(|s| !s.is_empty()) {
        args.push("--model".to_string());
        args.push(m.to_string());
    }

    if let Some(dir) = mode.cwd() {
        args.push("-w".to_string());
        args.push(dir.to_string());
    }

    if let QoderCliMode::Resume { session_id, .. } = mode {
        args.push("-r".to_string());
        args.push(session_id.trim().to_string());
    }

    if skip_permissions {
        args.push("--dangerously-skip-permissions".to_string());
    }

    args.push("--allowed-tools".to_string());
    args.push(QODER_FLOCK_MCP_ALLOWED_TOOLS.to_string());

    args
}

/// Aggregated result returned after parsing a full Qoder `--output-format stream-json` stream.
#[derive(Debug, Clone)]
pub struct QoderStreamSummary {
    pub session_id: Option<String>,
    pub final_response: Option<String>,
    pub is_error: bool,
    pub error_message: Option<String>,
    pub sent_via_flock_send: bool,
}

/// Tolerant incremental NDJSON parser for `qoder -p --output-format stream-json`.
///
/// Handles:
/// - `system` (`init` / `session_start`) -> extracts `session_id`
/// - `stream_event` (both nested `event.{type, delta}` and flat `delta`: `text_delta`,
///   `thinking_delta`, `input_json_delta`, `content_block_start`)
/// - `assistant` (`message.content[]` blocks of `text`/`thinking`/`tool_use`, or string content)
/// - `tool_use` / `tool_call` (top-level)
/// - `tool_result` (top-level) & `user` (`message.content[]` `tool_result` blocks)
/// - `result` (success/error summary) & `error`
/// - `flock_send` echo-suppression detection (`sent_via_flock_send`)
#[derive(Debug)]
pub struct QoderStreamParser {
    peer_id: String,
    session_id: String,
    room_id: Option<String>,
    message_id: Option<String>,
    discovered_session_id: Option<String>,
    parsed_any_json: bool,
    emitted_any_delta: bool,
    saw_partial_stream: bool,
    stream_blocks: HashMap<usize, (Option<String>, Option<String>)>,
    tool_names: HashMap<String, String>,
    streamed_tool_starts: HashSet<String>,
    streamed_tool_inputs: HashSet<String>,
    streamed_text_buf: String,
    text_chunks: Vec<String>,
    authoritative_result: Option<String>,
    sent_via_flock_send: bool,
    is_error: bool,
    error_message: Option<String>,
}

impl QoderStreamParser {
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
            stream_blocks: HashMap::new(),
            tool_names: HashMap::new(),
            streamed_tool_starts: HashSet::new(),
            streamed_tool_inputs: HashSet::new(),
            streamed_text_buf: String::new(),
            text_chunks: Vec::new(),
            authoritative_result: None,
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

    /// Parses one NDJSON stdout line from `qoder --output-format stream-json` and emits zero or
    /// more [`StreamDeltaPayload`]s.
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

        let ev_type = val.get("type").and_then(Value::as_str).unwrap_or("");
        // A tool can fail and still be followed by a successful final result.
        if ev_type != "tool_result"
            && (val.get("is_error").and_then(Value::as_bool) == Some(true)
                || (ev_type == "result" && tool_result_is_error(&val) == Some(true))
                || val
                    .get("subtype")
                    .and_then(Value::as_str)
                    .is_some_and(|st| st.starts_with("error")))
        {
            self.is_error = true;
            if let Some(err) = extract_error_text(&val) {
                self.error_message = Some(err);
            }
        }

        match ev_type {
            "error" => {
                let err =
                    extract_error_text(&val).unwrap_or_else(|| "qoder stream error".to_string());
                self.is_error = true;
                self.error_message = Some(err.clone());
                let mut delta = self.make_delta(StreamDeltaKind::Status, err);
                delta.is_error = Some(true);
                deltas.push(delta);
            }
            "system" => {
                // `system` (`init` / `session_start`) primarily delivers `session_id` (already
                // captured above). Only surface status if it carries an explicit error.
                if self.is_error
                    && let Some(ref err) = self.error_message
                {
                    let mut delta = self.make_delta(StreamDeltaKind::Status, err.clone());
                    delta.is_error = Some(true);
                    deltas.push(delta);
                }
            }
            "stream_event" => {
                self.handle_stream_event(&val, &mut deltas);
            }
            "assistant" => {
                self.handle_assistant_event(&val, &mut deltas);
            }
            "tool_use" | "tool_call" => {
                self.handle_tool_use_object(&val, &mut deltas);
            }
            "tool_result" => {
                self.handle_tool_result_object(&val, &mut deltas);
            }
            "user" => {
                if let Some(blocks) = val
                    .get("message")
                    .and_then(|m| m.get("content"))
                    .and_then(Value::as_array)
                {
                    for block in blocks {
                        if block.get("type").and_then(Value::as_str) == Some("tool_result") {
                            self.handle_tool_result_object(block, &mut deltas);
                        }
                    }
                }
            }
            "result" => {
                if !self.is_error
                    && let Some(res) = extract_text_from_fields(
                        &val,
                        &["result", "response", "text", "message"],
                    )
                {
                    if !self.saw_partial_stream && self.text_chunks.is_empty() {
                        deltas.push(self.make_delta(StreamDeltaKind::Text, res.clone()));
                    }
                    self.authoritative_result = Some(res);
                } else if self.is_error {
                    let err = self
                        .error_message
                        .clone()
                        .or_else(|| extract_error_text(&val))
                        .unwrap_or_else(|| "qoder execution error".to_string());
                    self.error_message = Some(err.clone());
                    let mut delta = self.make_delta(StreamDeltaKind::Status, err);
                    delta.is_error = Some(true);
                    deltas.push(delta);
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

    fn handle_stream_event(&mut self, val: &Value, deltas: &mut Vec<StreamDeltaPayload>) {
        // Support both nested `val.event` (Claude/Anthropic stream_event envelope) and flat `val`.
        let ev = val.get("event").unwrap_or(val);
        self.saw_partial_stream = true;
        let inner_type = ev.get("type").and_then(Value::as_str).unwrap_or("");
        let index = ev.get("index").and_then(Value::as_u64).unwrap_or(0) as usize;

        match inner_type {
            "content_block_start" => {
                if let Some(cb) = ev.get("content_block")
                    && cb.get("type").and_then(Value::as_str) == Some("tool_use")
                {
                    let call_id = tool_call_id(cb);
                    let name = cb
                        .get("name")
                        .or_else(|| cb.get("tool_name"))
                        .and_then(Value::as_str)
                        .map(str::to_string);
                    self.stream_blocks
                        .insert(index, (call_id.clone(), name.clone()));
                    if let Some(ref cid) = call_id {
                        self.streamed_tool_starts.insert(cid.clone());
                        if let Some(ref n) = name {
                            self.tool_names.insert(cid.clone(), n.clone());
                        }
                    }
                    let mut delta = self.make_delta(StreamDeltaKind::ToolCall, String::new());
                    delta.call_id = call_id;
                    delta.tool_name = name;
                    deltas.push(delta);
                }
            }
            "content_block_delta" => {
                if let Some(delta_obj) = ev.get("delta") {
                    self.handle_delta_object(index, delta_obj, deltas);
                }
            }
            _ => {
                // Flat stream_event with top-level `delta` object
                if let Some(delta_obj) = ev.get("delta") {
                    self.handle_delta_object(index, delta_obj, deltas);
                }
            }
        }
    }

    fn handle_delta_object(
        &mut self,
        index: usize,
        delta_obj: &Value,
        deltas: &mut Vec<StreamDeltaPayload>,
    ) {
        match delta_obj.get("type").and_then(Value::as_str).unwrap_or("") {
            "text_delta" => {
                if let Some(t) = delta_obj
                    .get("text")
                    .or_else(|| delta_obj.get("delta"))
                    .and_then(Value::as_str)
                    && !t.is_empty()
                {
                    self.streamed_text_buf.push_str(t);
                    deltas.push(self.make_delta(StreamDeltaKind::Text, t.to_string()));
                }
            }
            "thinking_delta" => {
                if let Some(t) = delta_obj
                    .get("thinking")
                    .or_else(|| delta_obj.get("text"))
                    .or_else(|| delta_obj.get("delta"))
                    .and_then(Value::as_str)
                    && !t.is_empty()
                {
                    deltas.push(self.make_delta(StreamDeltaKind::Thinking, t.to_string()));
                }
            }
            "input_json_delta" => {
                if let Some(partial) = delta_obj
                    .get("partial_json")
                    .or_else(|| delta_obj.get("delta"))
                    .and_then(Value::as_str)
                    && !partial.is_empty()
                {
                    let (call_id, tool_name) = self
                        .stream_blocks
                        .get(&index)
                        .cloned()
                        .unwrap_or((None, None));
                    if let Some(ref cid) = call_id {
                        self.streamed_tool_inputs.insert(cid.clone());
                    }
                    let mut delta = self.make_delta(StreamDeltaKind::ToolCall, String::new());
                    delta.call_id = call_id;
                    delta.tool_name = tool_name;
                    delta.tool_input = Some(partial.to_string());
                    deltas.push(delta);
                }
            }
            _ => {}
        }
    }

    fn handle_assistant_event(&mut self, val: &Value, deltas: &mut Vec<StreamDeltaPayload>) {
        if let Some(content) = val.get("message").and_then(|m| m.get("content")) {
            if let Some(blocks) = content.as_array() {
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
                                deltas.push(self.make_delta(
                                    StreamDeltaKind::Thinking,
                                    t.to_string(),
                                ));
                            }
                        }
                        "tool_use" => {
                            self.handle_tool_use_object(block, deltas);
                        }
                        "text" => {
                            if let Some(t) = block.get("text").and_then(Value::as_str)
                                && !t.trim().is_empty()
                            {
                                self.text_chunks.push(t.to_string());
                                if !self.saw_partial_stream {
                                    deltas.push(self.make_delta(
                                        StreamDeltaKind::Text,
                                        t.to_string(),
                                    ));
                                }
                            }
                        }
                        _ => {}
                    }
                }
                return;
            }
            if let Some(s) = content.as_str()
                && !s.trim().is_empty()
            {
                self.text_chunks.push(s.to_string());
                if !self.saw_partial_stream {
                    deltas.push(self.make_delta(StreamDeltaKind::Text, s.to_string()));
                }
                return;
            }
        }

        if let Some(t) = extract_text_from_fields(val, &["text", "content"]) {
            self.text_chunks.push(t.clone());
            if !self.saw_partial_stream {
                deltas.push(self.make_delta(StreamDeltaKind::Text, t));
            }
        }
    }

    fn handle_tool_use_object(&mut self, obj: &Value, deltas: &mut Vec<StreamDeltaPayload>) {
        let call_id = tool_call_id(obj);
        let name = obj
            .get("name")
            .or_else(|| obj.get("tool_name"))
            .and_then(Value::as_str)
            .unwrap_or("tool")
            .to_string();

        if let Some(ref cid) = call_id {
            self.tool_names.insert(cid.clone(), name.clone());
        }

        let already_input = call_id
            .as_deref()
            .is_some_and(|cid| self.streamed_tool_inputs.contains(cid));
        let already_started = call_id
            .as_deref()
            .is_some_and(|cid| self.streamed_tool_starts.contains(cid));

        if !already_input {
            let input_str = obj
                .get("input")
                .or_else(|| obj.get("arguments"))
                .and_then(serialize_compact_non_null);
            if !already_started || input_str.is_some() {
                if let Some(ref cid) = call_id {
                    self.streamed_tool_starts.insert(cid.clone());
                    if input_str.is_some() {
                        self.streamed_tool_inputs.insert(cid.clone());
                    }
                }
                let mut delta = self.make_delta(StreamDeltaKind::ToolCall, String::new());
                delta.call_id = call_id;
                delta.tool_name = Some(name);
                delta.tool_input = input_str;
                deltas.push(delta);
            }
        }
    }

    fn handle_tool_result_object(&mut self, obj: &Value, deltas: &mut Vec<StreamDeltaPayload>) {
        let call_id = tool_call_id(obj);
        let resolved_name = obj
            .get("name")
            .or_else(|| obj.get("tool_name"))
            .and_then(Value::as_str)
            .map(str::to_string)
            .or_else(|| {
                call_id
                    .as_ref()
                    .and_then(|cid| self.tool_names.get(cid).cloned())
            });
        let output = tool_result_payload(obj)
            .map(extract_any_text)
            .unwrap_or_default();
        let is_error = tool_result_is_error(obj);

        if is_error == Some(true) {
            // Progress emitted before the failure cannot establish recovery.
            self.text_chunks.clear();
            self.streamed_text_buf.clear();
        } else if resolved_name.as_deref().is_some_and(is_flock_send_tool_name) {
            self.sent_via_flock_send = true;
        }

        let mut delta = self.make_delta(StreamDeltaKind::ToolResult, String::new());
        delta.call_id = call_id;
        delta.tool_name = resolved_name;
        delta.tool_output = Some(output);
        delta.is_error = is_error;
        deltas.push(delta);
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

    /// A completed stream requires a nonblank reply or a confirmed Flock send.
    pub fn finish(self) -> QoderStreamSummary {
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

        let missing_reply = final_response.is_none() && !self.sent_via_flock_send;
        QoderStreamSummary {
            session_id: self.discovered_session_id,
            final_response,
            is_error: self.is_error || missing_reply,
            error_message: self.error_message,
            sent_via_flock_send: self.sent_via_flock_send,
        }
    }
}

/// Returns `true` if `name` refers to Flock's `flock_send` MCP tool (bare or prefixed, e.g.
/// `flock_send`, `mcp__flock__flock_send`, `flock_flock_send`).
pub fn is_flock_send_tool_name(name: &str) -> bool {
    let lower = name.trim().to_ascii_lowercase();
    lower == "flock_send" || lower.ends_with("__flock_send") || lower.ends_with("_flock_send")
}

/// Outcome returned by [`run_qoder_cli`].
#[derive(Debug, Clone)]
pub struct QoderCliRunOutcome {
    pub session_id: Option<String>,
    pub reply_text: Option<String>,
    pub sent_via_flock_send: bool,
}

/// Executes `qoder -p <prompt> --output-format stream-json` as a subprocess, streaming parsed
/// [`StreamDeltaPayload`] events to `ui_tx` as they arrive and firing `on_session_discovered`
/// immediately when `session_id` is observed.
#[allow(clippy::too_many_arguments)]
pub async fn run_qoder_cli(
    qoder_bin: &Path,
    search_dirs: &[PathBuf],
    mode: &QoderCliMode,
    prompt: &str,
    peer_id: &str,
    initial_session_id: &str,
    room_id: Option<String>,
    message_id: Option<String>,
    ui_tx: Option<&broadcast::Sender<WsUiEvent>>,
    on_session_discovered: Option<&(dyn Fn(&str) + Send + Sync)>,
    timeout: Duration,
    skip_permissions: bool,
) -> Result<QoderCliRunOutcome> {
    let cli_cmd = QoderCliCommand::Standalone {
        executable: qoder_bin.to_path_buf(),
    };
    run_qoder_command(
        &cli_cmd,
        search_dirs,
        mode,
        prompt,
        peer_id,
        initial_session_id,
        room_id,
        message_id,
        ui_tx,
        on_session_discovered,
        timeout,
        skip_permissions,
        None,
    )
    .await
}

/// Executes a resolved [`QoderCliCommand`] (`Standalone` or `BundledElectron`) with
/// activity-resetting idle timeout and `FLOCK_ADMIN_TOKEN` scrubbed.
#[allow(clippy::too_many_arguments)]
pub async fn run_qoder_command(
    cli_cmd: &QoderCliCommand,
    search_dirs: &[PathBuf],
    mode: &QoderCliMode,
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
) -> Result<QoderCliRunOutcome> {
    run_qoder_command_with_delivery(
        cli_cmd,
        search_dirs,
        mode,
        prompt,
        QoderStreamParser::new(peer_id, initial_session_id, room_id, message_id),
        ui_tx,
        on_session_discovered,
        timeout,
        skip_permissions,
        model,
        || false,
    )
    .await
}

// The runtime can independently confirm a room post even if the CLI omitted its tool result.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn run_qoder_command_with_delivery(
    cli_cmd: &QoderCliCommand,
    search_dirs: &[PathBuf],
    mode: &QoderCliMode,
    prompt: &str,
    mut parser: QoderStreamParser,
    ui_tx: Option<&broadcast::Sender<WsUiEvent>>,
    on_session_discovered: Option<&(dyn Fn(&str) + Send + Sync)>,
    timeout: Duration,
    skip_permissions: bool,
    model: Option<&str>,
    was_sent: impl FnOnce() -> bool + Send,
) -> Result<QoderCliRunOutcome> {
    let raw_args = build_qoder_args_with_model(mode, prompt, skip_permissions, model);
    let (program, spawn_args, bundled_electron) = match cli_cmd {
        QoderCliCommand::Standalone { executable } => {
            let is_batch = is_windows_batch_file(executable);
            let unwrapped = if is_batch {
                unwrap_windows_cmd_shim(executable, search_dirs, cfg!(windows))
            } else {
                None
            };
            match unwrapped {
                Some((prog, mut prefix_args)) => {
                    prefix_args.extend(raw_args);
                    (prog, prefix_args, false)
                }
                None => (executable.clone(), raw_args, false),
            }
        }
        QoderCliCommand::BundledElectron {
            executable,
            worker_mjs,
        } => {
            let mut full_args = Vec::with_capacity(raw_args.len() + 1);
            full_args.push(worker_mjs.to_string_lossy().into_owned());
            full_args.extend(raw_args);
            (executable.clone(), full_args, true)
        }
    };

    let mut cmd = Command::new(&program);
    cmd.args(&spawn_args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    if bundled_electron {
        cmd.env("ELECTRON_RUN_AS_NODE", "1");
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

    flock_core::subprocess::scrub_flock_internal_env(cmd.as_std_mut());
    #[cfg(windows)]
    flock_core::subprocess::validate_windows_batch_args(cmd.as_std())?;
    let mut child = cmd.spawn().map_err(|e| {
        FlockError::Internal(format!(
            "failed to spawn qoder CLI ({}): {e}",
            program.display()
        ))
    })?;

    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| FlockError::Internal("qoder stdout pipe unavailable".to_string()))?;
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
                if !line.trim().is_empty() {
                    idle_deadline = tokio::time::Instant::now() + timeout;
                }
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
                let _ = tokio::time::timeout(KILL_TIMEOUT, child.kill()).await;
                let _ = finish_stderr.await;
                return Err(FlockError::Internal(format!(
                    "qoder process wait error: {e}"
                )));
            }
            Err(_) => {
                let now = tokio::time::Instant::now();
                let _ = tokio::time::timeout(KILL_TIMEOUT, child.kill()).await;
                let _ = finish_stderr.await;
                if now >= overall_deadline {
                    return Err(FlockError::Internal(format!(
                        "qoder CLI timed out after {}s overall",
                        overall_cap.as_secs()
                    )));
                }
                return Err(FlockError::Internal(format!(
                    "qoder CLI timed out after {}s without output",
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
            return Err(FlockError::Internal(format!(
                "qoder process wait error: {e}"
            )));
        }
        Err(_) => {
            let _ = tokio::time::timeout(KILL_TIMEOUT, child.kill()).await;
            let _ = finish_stderr.await;
            return Err(FlockError::Internal(format!(
                "qoder CLI timed out after {}s waiting for exit",
                wait_deadline.saturating_duration_since(now).as_secs()
            )));
        }
    };

    let stderr_text = finish_stderr.await;

    finish_command(parser, status, &raw_stdout, &stderr_text, ui_tx, was_sent)
}

fn finish_command(
    mut parser: QoderStreamParser,
    status: std::process::ExitStatus,
    raw_stdout: &str,
    stderr_text: &str,
    ui_tx: Option<&broadcast::Sender<WsUiEvent>>,
    was_sent: impl FnOnce() -> bool,
) -> Result<QoderCliRunOutcome> {
    if !status.success() {
        let detail = parser
            .error_message
            .filter(|s| !s.trim().is_empty())
            .or_else(|| first_non_empty_excerpt(stderr_text))
            .or_else(|| first_non_empty_excerpt(raw_stdout))
            .unwrap_or_else(|| format!("exit status {status}"));
        return Err(FlockError::Internal(format!(
            "qoder CLI failed: {detail}"
        )));
    }

    // Resolve both alternative delivery paths before checking for an empty reply.
    if !parser.parsed_any_json() && !raw_stdout.trim().is_empty() {
        let text = raw_stdout.trim().to_owned();
        if let Some(tx) = ui_tx {
            let delta = parser.make_delta(StreamDeltaKind::Text, text.clone());
            let _ = tx.send(WsUiEvent::StreamDelta(delta));
        }
        parser.authoritative_result = Some(text);
    }
    if !parser.is_error && !parser.sent_via_flock_send {
        parser.sent_via_flock_send = was_sent();
    }

    let stream_failed = parser.is_error;
    let summary = parser.finish();
    if summary.is_error {
        let detail = summary
            .error_message
            .filter(|s| !s.trim().is_empty())
            .or_else(|| first_non_empty_excerpt(stderr_text))
            .unwrap_or_else(|| {
                if stream_failed {
                    "qoder CLI reported stream error".to_owned()
                } else {
                    "qoder CLI returned no reply".to_owned()
                }
            });
        return Err(FlockError::Internal(format!(
            "qoder CLI failed: {detail}"
        )));
    }

    Ok(QoderCliRunOutcome {
        session_id: summary.session_id,
        reply_text: summary.final_response,
        sent_via_flock_send: summary.sent_via_flock_send,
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

fn serialize_compact_non_null(v: &Value) -> Option<String> {
    if v.is_null() {
        return None;
    }
    if let Some(s) = v.as_str() {
        return Some(s.to_string());
    }
    serde_json::to_string(v).ok()
}

fn extract_any_text(val: &Value) -> String {
    if val.is_null() {
        return String::new();
    }
    if let Some(s) = val.as_str() {
        return s.to_string();
    }
    if let Some(arr) = val.as_array() {
        let parts: Vec<String> = arr
            .iter()
            .filter_map(|item| {
                item.get("text")
                    .and_then(Value::as_str)
                    .map(str::to_string)
                    .or_else(|| item.as_str().map(str::to_string))
            })
            .filter(|s| !s.is_empty())
            .collect();
        if !parts.is_empty() {
            return parts.join("\n");
        }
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn command_requires_text_or_confirmed_delivery_after_successful_exit() {
        let parser = || QoderStreamParser::new("qoder", "session", None, None);
        let ok = std::process::ExitStatus::default();
        let missing = finish_command(parser(), ok, " ", "", None, || false).unwrap_err();
        assert!(missing.to_string().contains("no reply"));

        let plain = finish_command(parser(), ok, " plain text\n", "", None, || false).unwrap();
        assert_eq!(plain.reply_text.as_deref(), Some("plain text"));

        let sent = finish_command(parser(), ok, "", "", None, || true).unwrap();
        assert!(sent.sent_via_flock_send);
        assert_eq!(sent.reply_text, None);

        let mut stopped = parser();
        stopped.parse_line(r#"{"type":"error","message":"stopped"}"#);
        let err = finish_command(stopped, ok, "", "", None, || true).unwrap_err();
        assert!(err.to_string().contains("stopped"));
    }

    #[cfg(any(unix, windows))]
    #[test]
    fn nonzero_exit_wins_even_with_a_reply_and_a_confirmed_send() {
        #[cfg(unix)]
        use std::os::unix::process::ExitStatusExt;
        #[cfg(windows)]
        use std::os::windows::process::ExitStatusExt;

        let status = std::process::ExitStatus::from_raw(1 << 8);
        let mut parser = QoderStreamParser::new("qoder", "session", None, None);
        parser.parse_line(r#"{"type":"tool_result","name":"flock_send","is_error":false}"#);
        parser.parse_line(r#"{"type":"result","result":"done"}"#);
        let err = finish_command(parser, status, "", "exit failure", None, || true).unwrap_err();
        assert!(err.to_string().contains("exit failure"));
    }

    #[test]
    fn no_reply_without_a_confirmed_send_is_an_error() {
        for line in [
            "",
            r#"{"type":"system","subtype":"init"}"#,
            r#"{"type":"tool_result","is_error":true,"name":"flock_send"}"#,
            r#"{"type":"result","result":"  "}"#,
        ] {
            let mut parser = QoderStreamParser::new("qoder", "session", None, None);
            parser.parse_line(line);
            let summary = parser.finish();
            assert!(summary.is_error, "{line}");
            assert!(summary.final_response.is_none());
        }

        let mut parser = QoderStreamParser::new("qoder", "session", None, None);
        parser.parse_line(r#"{"type":"tool_result","name":"flock_send","is_error":false}"#);
        let summary = parser.finish();
        assert!(summary.sent_via_flock_send);
        assert!(!summary.is_error);
        assert!(summary.final_response.is_none());
    }

    #[test]
    fn a_failed_tool_needs_a_later_reply_and_cannot_hide_a_terminal_error() {
        let mut parser = QoderStreamParser::new("qoder", "session", None, None);
        parser.parse_line(r#"{"type":"assistant","text":"checking"}"#);
        parser.parse_line(r#"{"type":"tool_result","is_error":true}"#);
        assert!(parser.finish().is_error);

        let mut recovered = QoderStreamParser::new("qoder", "session", None, None);
        recovered.parse_line(r#"{"type":"tool_result","is_error":true}"#);
        recovered.parse_line(r#"{"type":"assistant","text":"recovered"}"#);
        let summary = recovered.finish();
        assert!(!summary.is_error);
        assert_eq!(summary.final_response.as_deref(), Some("recovered"));

        for line in [
            r#"{"type":"error","message":"stopped"}"#,
            r#"{"type":"result","status":"FAILED","result":"stopped"}"#,
            r#"{"type":"result","isError":true,"result":"stopped"}"#,
        ] {
            let mut parser = QoderStreamParser::new("qoder", "session", None, None);
            parser.parse_line(r#"{"type":"tool_result","is_error":true}"#);
            parser.parse_line(line);
            let summary = parser.finish();
            assert!(summary.is_error, "{line}");
            assert_eq!(summary.error_message.as_deref(), Some("stopped"));
        }
    }

    #[test]
    fn qoder_args_model_override_preserves_default_and_injects_when_set() {
        let mode = QoderCliMode::New { cwd: None };
        let base = build_qoder_args(&mode, "hello", false);
        assert_eq!(build_qoder_args_with_model(&mode, "hello", false, None), base);
        assert!(!base.iter().any(|a| a == "--model"));

        let with_m = build_qoder_args_with_model(&mode, "hello", false, Some("my-model-1"));
        assert!(with_m.windows(2).any(|w| w == ["--model", "my-model-1"]));
    }
}
