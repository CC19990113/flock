//! Headless CodeBuddy CLI command builder, RAII `--mcp-config` guard, Windows `.cmd` shim
//! unwrapper, and `--output-format stream-json` NDJSON stream parser.
//!
//! Strictly Zero-Interference:
//! - NEVER passes `--model`, `--agent`, `--agent-mode`, `--api-key`, `--settings`,
//!   `--permission-mode`, `-y`, `--dangerously-skip-permissions`, or API key env vars.
//! - Uses `buddycn --cli -- -p --output-format stream-json [-r <session_id>] [--add-dir <cwd>]
//!   [--allowedTools <11 mcp__flock__* + Read,Glob,Grep>] [--mcp-config <temp_peer_mcp.json>] <prompt>`
//!   (or direct `-p ...` without `--cli --` for standalone `codebuddy` / `cbc` CLIs).
//! - For IDE wrapper CLIs (`CodeBuddyCliCapability::IdeWrapperWithCliFlag`, e.g. `buddycn --cli`),
//!   omits `--mcp-config <temp_peer_mcp.json>` whenever shared `~/.codebuddy/mcp.json` already has an
//!   enabled, token-synced `mcpServers.flock` entry, because `HeadlessCliHost` connects to
//!   `codebuddy-ide-host-mcp-proxy` which already loads `~/.codebuddy/mcp.json` (passing both causes
//!   `Duplicate tool names found across MCP servers`). For standalone CLIs or when `mcp.json` lacks
//!   an active synced `flock` entry, supplies `--mcp-config <temp_peer_mcp.json>` via RAII
//!   [`TempMcpConfigGuard`].

use crate::installer::{build_codebuddy_mcp_entry, codebuddy_mcp_url, is_shared_mcp_flock_active};
use crate::layout::{
    CodeBuddyCliCapability, CodeBuddyVariant, is_windows_batch_file, probe_cli_capability_with_dirs,
    unwrap_windows_cmd_shim,
};
use crate::session_log::{is_tool_result, tool_result_text};
use crate::sessiongraph::locate_codebuddy_session_log;
use flock_core::{FlockError, Result, StreamDeltaKind, StreamDeltaPayload, WsUiEvent};
use serde_json::{Map, Value};
use std::collections::{HashMap, HashSet};
use std::fs;
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;
use tempfile::NamedTempFile;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::process::Command;
use tokio::sync::broadcast;

/// Default headless CodeBuddy CLI execution timeout (5 minutes).
pub const DEFAULT_CODEBUDDY_CLI_TIMEOUT: Duration = Duration::from_secs(300);

/// Comma-separated Flock MCP tools allowed during headless CodeBuddy CLI runs.
pub const CODEBUDDY_FLOCK_MCP_ALLOWED_TOOLS: &str = "mcp__flock__flock_roster,mcp__flock__flock_list_sessions,mcp__flock__flock_sessiongraph,mcp__flock__flock_send,mcp__flock__flock_wait_inbox,mcp__flock__flock_room_history,mcp__flock__flock_report_status,mcp__flock__flock_mcp_list,mcp__flock__flock_mcp_schema,mcp__flock__flock_mcp_call,mcp__flock__flock_goal";

/// Safe read-only built-in tools additionally allowed in headless CodeBuddy CLI runs.
pub const CODEBUDDY_READONLY_BUILTIN_TOOLS: &str = "Read,Glob,Grep";

/// Returns the canonical `--allowedTools` CSV list for headless CodeBuddy CLI runs.
pub fn codebuddy_headless_allowed_tools() -> String {
    format!("{CODEBUDDY_FLOCK_MCP_ALLOWED_TOOLS},{CODEBUDDY_READONLY_BUILTIN_TOOLS}")
}

/// Mode for headless CodeBuddy CLI invocation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CodeBuddyCliMode {
    New {
        cwd: Option<String>,
    },
    Resume {
        session_id: String,
        cwd: Option<String>,
    },
}

impl CodeBuddyCliMode {
    pub fn cwd(&self) -> Option<&str> {
        match self {
            Self::New { cwd } | Self::Resume { cwd, .. } => {
                cwd.as_deref().map(str::trim).filter(|s| !s.is_empty())
            }
        }
    }
}

/// Builds the JSON payload for the ephemeral `--mcp-config <temp_peer_mcp.json>` file:
/// `{"mcpServers":{"flock":{"type":"http","url":"http://127.0.0.1:47200/mcp?peer=<peer_id>&token=<token>"}}}`.
pub fn build_temp_mcp_config_json(variant: CodeBuddyVariant, token: &str) -> Value {
    let url = codebuddy_mcp_url(variant, token);
    let entry = build_codebuddy_mcp_entry(&url);
    let mut servers = Map::new();
    servers.insert("flock".to_string(), entry);
    let mut root = Map::new();
    root.insert("mcpServers".to_string(), Value::Object(servers));
    Value::Object(root)
}

/// RAII guard owning a temporary `--mcp-config` file that is removed automatically on drop.
pub struct TempMcpConfigGuard {
    file: NamedTempFile,
}

impl TempMcpConfigGuard {
    /// Creates a private temp `--mcp-config` file for `variant` and `token`.
    pub fn create(variant: CodeBuddyVariant, token: &str) -> Result<Self> {
        let mut file = tempfile::Builder::new()
            .prefix("flock-codebuddy-mcp-")
            .suffix(".json")
            .tempfile()
            .map_err(|e| {
                FlockError::Internal(format!("failed to create temp CodeBuddy mcp-config: {e}"))
            })?;
        let payload = serde_json::to_vec_pretty(&build_temp_mcp_config_json(variant, token))?;
        file.write_all(&payload)?;
        file.write_all(b"\n")?;
        file.flush()?;
        Ok(Self { file })
    }

    pub fn path(&self) -> &Path {
        self.file.path()
    }
}

/// Returns `true` when `--mcp-config <temp_peer_mcp.json>` should be omitted to avoid duplicate
/// `mcp__flock__*` tool collisions with `codebuddy-ide-host-mcp-proxy`.
///
/// `IdeWrapperWithCliFlag` (`buddycn --cli`, modern `buddy --cli`) routes through the IDE's
/// `HeadlessCliHost`, which attaches `codebuddy-ide-host-mcp-proxy` loading `~/.codebuddy/mcp.json`.
/// Standalone CLIs (`codebuddy`, `cbc`) have no IDE host proxy and always need `--mcp-config`.
pub fn should_omit_temp_mcp_config(
    capability: CodeBuddyCliCapability,
    shared_mcp_json: Option<&Path>,
    expected_token: &str,
) -> bool {
    if capability != CodeBuddyCliCapability::IdeWrapperWithCliFlag {
        return false;
    }
    let Some(path) = shared_mcp_json else {
        return false;
    };
    let token = (!expected_token.trim().is_empty()).then_some(expected_token);
    is_shared_mcp_flock_active(path, token)
}

/// Builds argv for headless CodeBuddy CLI invocation.
///
/// Per-invocation model override: only emits `--model <m>` when `model` is explicitly provided;
/// never modifies local config files, and never emits `--agent`, `--agent-mode`, `--api-key`,
/// `--settings`, `--permission-mode`, `-y`, or write/bash tools; only emits
/// `--dangerously-skip-permissions` when `skip_permissions` is explicitly `true`.
pub fn build_codebuddy_args(
    mode: &CodeBuddyCliMode,
    prompt: &str,
    capability: CodeBuddyCliCapability,
    mcp_config_path: Option<&Path>,
    use_stdin: bool,
    skip_permissions: bool,
) -> Result<Vec<String>> {
    build_codebuddy_args_with_model(
        mode,
        prompt,
        capability,
        mcp_config_path,
        use_stdin,
        skip_permissions,
        None,
    )
}

pub fn build_codebuddy_args_with_model(
    mode: &CodeBuddyCliMode,
    prompt: &str,
    capability: CodeBuddyCliCapability,
    mcp_config_path: Option<&Path>,
    use_stdin: bool,
    skip_permissions: bool,
    model: Option<&str>,
) -> Result<Vec<String>> {
    let mut args = Vec::new();
    match capability {
        CodeBuddyCliCapability::IdeWrapperWithCliFlag => {
            args.push("--cli".to_string());
            args.push("--".to_string());
        }
        CodeBuddyCliCapability::StandaloneDirectCli => {}
        CodeBuddyCliCapability::UnsupportedIdeWrapper => {
            return Err(FlockError::InvalidRequest(
                "CodeBuddy binary is a legacy IDE wrapper lacking headless `--cli` / `-p` support"
                    .to_string(),
            ));
        }
    }

    args.push("-p".to_string());
    args.push("--output-format".to_string());
    args.push("stream-json".to_string());

    if let Some(m) = model.map(str::trim).filter(|s| !s.is_empty()) {
        args.push("--model".to_string());
        args.push(m.to_string());
    }

    if let CodeBuddyCliMode::Resume { session_id, .. } = mode {
        args.push("-r".to_string());
        args.push(session_id.trim().to_string());
    }

    if let Some(dir) = mode.cwd() {
        args.push("--add-dir".to_string());
        args.push(dir.to_string());
    }

    args.push("--allowedTools".to_string());
    args.push(codebuddy_headless_allowed_tools());
    if skip_permissions {
        args.push("--dangerously-skip-permissions".to_string());
    }
    if let Some(mcp_path) = mcp_config_path {
        args.push("--mcp-config".to_string());
        args.push(mcp_path.to_string_lossy().into_owned());
    }

    if !use_stdin {
        args.push("--".to_string());
        args.push(prompt.to_string());
    }

    Ok(args)
}

/// Aggregated result returned after parsing a full CodeBuddy `--output-format stream-json` stream.
#[derive(Debug, Clone)]
pub struct CodeBuddyStreamSummary {
    pub session_id: Option<String>,
    pub final_response: Option<String>,
    pub is_error: bool,
    pub error_message: Option<String>,
}

/// Incremental NDJSON parser for `buddycn --cli -- -p --output-format stream-json`.
#[derive(Debug)]
pub struct CodeBuddyStreamParser {
    peer_id: String,
    session_id: String,
    room_id: Option<String>,
    message_id: Option<String>,
    discovered_session_id: Option<String>,
    parsed_any_json: bool,
    emitted_any_delta: bool,
    saw_partial_stream: bool,
    stream_blocks: HashMap<usize, (Option<String>, Option<String>)>,
    streamed_tool_starts: HashSet<String>,
    streamed_tool_inputs: HashSet<String>,
    streamed_text_buf: String,
    text_chunks: Vec<String>,
    authoritative_result: Option<String>,
    is_error: bool,
    error_message: Option<String>,
}

impl CodeBuddyStreamParser {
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
            streamed_tool_starts: HashSet::new(),
            streamed_tool_inputs: HashSet::new(),
            streamed_text_buf: String::new(),
            text_chunks: Vec::new(),
            authoritative_result: None,
            is_error: false,
            error_message: None,
        }
    }

    /// Returns the discovered CodeBuddy `session_id`, if emitted by the stream (e.g. `system:init`).
    pub fn discovered_session_id(&self) -> Option<&str> {
        self.discovered_session_id.as_deref()
    }

    pub fn parsed_any_json(&self) -> bool {
        self.parsed_any_json
    }

    pub fn emitted_any_delta(&self) -> bool {
        self.emitted_any_delta
    }

    /// Parses one NDJSON stdout line from CodeBuddy `--output-format stream-json` and emits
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

        let ev_type = val.get("type").and_then(Value::as_str).unwrap_or("");
        // A tool may fail and be retried during an otherwise successful turn.
        if !is_tool_result(ev_type) && val.get("is_error").and_then(Value::as_bool) == Some(true) {
            self.is_error = true;
            self.record_error_message(extract_error_text(&val));
        }

        let subtype = val.get("subtype").and_then(Value::as_str).unwrap_or("");

        if ev_type == "error" {
            let err =
                extract_error_text(&val).unwrap_or_else(|| "codebuddy stream error".to_string());
            self.is_error = true;
            self.record_error_message(Some(err.clone()));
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
                        self.stream_blocks
                            .insert(index, (call_id.clone(), name.clone()));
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
                                        .stream_blocks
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
            if matches!(subtype, "error" | "error_during_execution") {
                self.is_error = true;
                self.record_error_message(extract_error_text(&val));
            }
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
                                    let mut delta = self
                                        .make_delta(StreamDeltaKind::ToolCall, String::new());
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

        if ev_type == "user" || is_tool_result(ev_type) {
            let blocks = if ev_type == "user" {
                val.get("message")
                    .and_then(|m| m.get("content"))
                    .or_else(|| val.get("content"))
                    .and_then(Value::as_array)
                    .map_or(&[][..], Vec::as_slice)
            } else {
                std::slice::from_ref(&val)
            };
            for block in blocks {
                if block
                    .get("type")
                    .and_then(Value::as_str)
                    .is_some_and(is_tool_result)
                {
                    let mut delta = self.make_delta(StreamDeltaKind::ToolResult, String::new());
                    delta.call_id = block
                        .get("tool_use_id")
                        .or_else(|| block.get("call_id"))
                        .or_else(|| block.get("callId"))
                        .and_then(Value::as_str)
                        .map(str::to_string);
                    delta.tool_output = Some(tool_result_text(block));
                    delta.is_error = block
                        .get("is_error")
                        .or_else(|| block.get("isError"))
                        .and_then(Value::as_bool);
                    deltas.push(delta);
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

    fn record_error_message(&mut self, candidate: Option<String>) {
        let Some(err) = candidate.map(|s| s.trim().to_string()).filter(|s| !s.is_empty()) else {
            return;
        };
        let replace = match self.error_message.as_deref() {
            None => true,
            Some(existing) => is_generic_error_message(existing) || !is_generic_error_message(&err),
        };
        if replace {
            self.error_message = Some(err);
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

    /// Consumes the parser and returns the final [`CodeBuddyStreamSummary`].
    pub fn finish(self) -> CodeBuddyStreamSummary {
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

        CodeBuddyStreamSummary {
            session_id: self.discovered_session_id,
            final_response,
            is_error: self.is_error,
            error_message: self.error_message,
        }
    }
}

/// Outcome returned by [`run_codebuddy_cli`].
#[derive(Debug, Clone)]
pub struct CodeBuddyCliRunOutcome {
    pub session_id: Option<String>,
    pub reply_text: Option<String>,
}

/// Executes headless CodeBuddy CLI (`--cli -- -p --output-format stream-json` or standalone `-p`)
/// as a subprocess, omitting `--mcp-config` when `IdeWrapperWithCliFlag` already shares an active
/// `mcpServers.flock` via `codebuddy-ide-host-mcp-proxy` and otherwise supplying an ephemeral RAII
/// `--mcp-config <temp_peer_mcp.json>`. Streams parsed [`StreamDeltaPayload`] events to `ui_tx`
/// as they arrive and fires `on_session_discovered` immediately when `session_id` is observed.
#[allow(clippy::too_many_arguments)]
pub async fn run_codebuddy_cli(
    cli_bin: &Path,
    search_dirs: &[PathBuf],
    codebuddy_home: Option<&Path>,
    variant: CodeBuddyVariant,
    mcp_token: &str,
    mode: &CodeBuddyCliMode,
    prompt: &str,
    initial_session_id: &str,
    room_id: Option<String>,
    message_id: Option<String>,
    ui_tx: Option<&broadcast::Sender<WsUiEvent>>,
    on_session_discovered: Option<&(dyn Fn(&str) + Send + Sync)>,
    timeout: Duration,
    skip_permissions: bool,
    model: Option<&str>,
) -> Result<CodeBuddyCliRunOutcome> {
    let capability = probe_cli_capability_with_dirs(cli_bin, search_dirs);
    if !capability.supports_headless() {
        return Err(FlockError::InvalidRequest(format!(
            "{} binary `{}` lacks headless `--cli` / `-p` support (older IDE wrapper); upgrade CodeBuddy.app or install standalone `codebuddy` / `cbc` CLI",
            variant.display_name(),
            cli_bin.display()
        )));
    }

    let shared_mcp_json = codebuddy_home.map(|h| h.join("mcp.json"));
    let omit_mcp_config =
        should_omit_temp_mcp_config(capability, shared_mcp_json.as_deref(), mcp_token);
    let mcp_config_guard = if omit_mcp_config {
        None
    } else {
        Some(TempMcpConfigGuard::create(variant, mcp_token)?)
    };

    let is_batch = is_windows_batch_file(cli_bin);
    let unwrapped = if is_batch {
        unwrap_windows_cmd_shim(cli_bin, search_dirs, cfg!(windows))
    } else {
        None
    };

    let use_stdin = cfg!(windows)
        && is_batch
        && unwrapped.is_none()
        && (prompt.contains('\n') || prompt.contains('\r'));

    let raw_args = build_codebuddy_args_with_model(
        mode,
        prompt,
        capability,
        mcp_config_guard.as_ref().map(TempMcpConfigGuard::path),
        use_stdin,
        skip_permissions,
        model,
    )?;
    let (program, spawn_args) = match unwrapped {
        Some((prog, mut prefix_args)) => {
            prefix_args.extend(raw_args);
            (prog, prefix_args)
        }
        None => (cli_bin.to_path_buf(), raw_args),
    };

    let mut cmd = Command::new(&program);
    cmd.args(&spawn_args)
        .stdin(if use_stdin {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .env_remove("FLOCK_ADMIN_TOKEN")
        .env("FLOCK_WORKER_PEER", "codebuddy_cn")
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

    let mut child = cmd.spawn().map_err(|e| {
        FlockError::Internal(format!(
            "failed to spawn {} CLI ({}): {e}",
            variant.display_name(),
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

    let stdout = child.stdout.take().ok_or_else(|| {
        FlockError::Internal(format!("{} stdout pipe unavailable", variant.display_name()))
    })?;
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

    let mut parser = CodeBuddyStreamParser::new(
        variant.peer_id(),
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
                    "{} process wait error: {e}",
                    variant.display_name()
                )));
            }
            Err(_) => {
                let now = tokio::time::Instant::now();
                let _ = tokio::time::timeout_at(overall_deadline, child.kill()).await;
                let _ = finish_stderr.await;
                if now >= overall_deadline {
                    return Err(FlockError::Internal(format!(
                        "{} CLI timed out after {}s overall",
                        variant.display_name(),
                        overall_cap.as_secs()
                    )));
                }
                return Err(FlockError::Internal(format!(
                    "{} CLI timed out after {}s without output",
                    variant.display_name(),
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
                "{} process wait error: {e}",
                variant.display_name()
            )));
        }
        Err(_) => {
            let _ = tokio::time::timeout_at(overall_deadline, child.kill()).await;
            let _ = finish_stderr.await;
            return Err(FlockError::Internal(format!(
                "{} CLI timed out after {}s waiting for exit",
                variant.display_name(),
                wait_deadline.saturating_duration_since(now).as_secs()
            )));
        }
    };

    let stderr_text = finish_stderr.await;
    drop(mcp_config_guard);

    let parsed_any_json = parser.parsed_any_json();
    let emitted_any_delta = parser.emitted_any_delta();
    let summary = parser.finish();
    let effective_sid = summary.session_id.as_deref().or_else(|| match mode {
        CodeBuddyCliMode::Resume { session_id, .. } => {
            let trimmed = session_id.trim();
            (!trimmed.is_empty()).then_some(trimmed)
        }
        CodeBuddyCliMode::New { .. } => None,
    });

    if !status.success() {
        let detail = enrich_cli_error_detail(
            summary.error_message.as_deref(),
            summary.final_response.as_deref(),
            &stderr_text,
            Some(&raw_stdout),
            effective_sid,
            codebuddy_home,
        )
        .unwrap_or_else(|| format!("exit status {status}"));
        return Err(FlockError::Internal(format!(
            "{} CLI failed: {detail}",
            variant.display_name()
        )));
    }

    if summary.is_error {
        let detail = enrich_cli_error_detail(
            summary.error_message.as_deref(),
            summary.final_response.as_deref(),
            &stderr_text,
            None,
            effective_sid,
            codebuddy_home,
        )
        .unwrap_or_else(|| format!("{} CLI reported stream error", variant.display_name()));
        return Err(FlockError::Internal(format!(
            "{} CLI failed: {detail}",
            variant.display_name()
        )));
    }

    let final_reply = if !parsed_any_json {
        let trimmed = raw_stdout.trim();
        if trimmed.is_empty() {
            None
        } else {
            if !emitted_any_delta && let Some(tx) = ui_tx {
                let _ = tx.send(WsUiEvent::StreamDelta(StreamDeltaPayload {
                    peer_id: variant.peer_id().to_string(),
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

    Ok(CodeBuddyCliRunOutcome {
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

fn extract_error_object_text(err: &Value) -> Option<String> {
    if let Some(s) = err.as_str() {
        let t = s.trim();
        if !t.is_empty() {
            return Some(t.to_string());
        }
        return None;
    }
    let additional = err
        .get("additionalDetails")
        .or_else(|| err.get("details"))
        .or_else(|| err.get("detail"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let message = err
        .get("message")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty());
    match (message, additional) {
        (Some(msg), Some(extra)) if is_generic_error_message(msg) => {
            Some(format!("{msg} ({extra})"))
        }
        (Some(msg), Some(extra)) if !msg.contains(extra) => Some(format!("{msg}: {extra}")),
        (Some(msg), _) => Some(msg.to_string()),
        (None, Some(extra)) => Some(extra.to_string()),
        (None, None) => None,
    }
}

fn extract_error_text(val: &Value) -> Option<String> {
    if let Some(err) = val.get("error")
        && let Some(text) = extract_error_object_text(err)
    {
        return Some(text);
    }
    if let Some(errors) = val.get("errors").and_then(Value::as_array) {
        let joined: Vec<String> = errors
            .iter()
            .filter_map(extract_error_object_text)
            .collect();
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

fn is_generic_error_message(msg: &str) -> bool {
    let norm = msg.trim().trim_end_matches('.').to_ascii_lowercase();
    matches!(
        norm.as_str(),
        "" | "the agent could not complete this request"
            | "codebuddy stream error"
            | "internal error"
            | "internal_error"
    )
}

fn enrich_cli_error_detail(
    parsed_err: Option<&str>,
    stream_text_fallback: Option<&str>,
    stderr_text: &str,
    raw_stdout: Option<&str>,
    session_id: Option<&str>,
    codebuddy_home: Option<&Path>,
) -> Option<String> {
    let parsed = parsed_err.map(str::trim).filter(|s| !s.is_empty());
    if let Some(err) = parsed
        && !is_generic_error_message(err)
    {
        return Some(err.to_string());
    }

    let jsonl_detail = codebuddy_home
        .zip(session_id)
        .and_then(|(home, sid)| locate_codebuddy_session_log(home, sid))
        .and_then(|log_path| extract_session_jsonl_error_detail(&log_path));

    let extra_detail = jsonl_detail
        .or_else(|| {
            stream_text_fallback
                .map(str::trim)
                .filter(|s| !s.is_empty() && !is_generic_error_message(s))
                .and_then(first_non_empty_excerpt)
        })
        .or_else(|| first_non_empty_excerpt(stderr_text));

    match (parsed, extra_detail) {
        (Some(base), Some(extra)) => {
            if extra.contains(base) {
                Some(extra)
            } else {
                Some(format!("{base} ({extra})"))
            }
        }
        (None, Some(extra)) => Some(extra),
        (Some(base), None) => Some(base.to_string()),
        (None, None) => raw_stdout.and_then(first_non_empty_excerpt),
    }
}

/// Inspects the tail of a CodeBuddy session JSONL file for actionable error details
/// (e.g. `acp-terminal-state.error.additionalDetails`, `providerData.error.message`, or
/// incomplete assistant `output_text` messages).
pub fn extract_session_jsonl_error_detail(path: &Path) -> Option<String> {
    let mut file = fs::File::open(path).ok()?;
    let len = file.metadata().ok()?.len();
    const MAX_TAIL_BYTES: u64 = 128 * 1024;
    // Read one extra byte to distinguish an exact line boundary from a partial
    // first line. Bound the read even if the writer appends after metadata().
    let start = len.saturating_sub(MAX_TAIL_BYTES + 1);
    file.seek(SeekFrom::Start(start)).ok()?;
    let mut buf = Vec::new();
    Read::take(file, len - start).read_to_end(&mut buf).ok()?;
    let content = if len > MAX_TAIL_BYTES {
        let newline = buf.iter().position(|&b| b == b'\n')?;
        &buf[newline + 1..]
    } else {
        &buf
    };

    for bytes in content.rsplit(|&b| b == b'\n') {
        let Ok(line) = std::str::from_utf8(bytes) else {
            continue;
        };
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let Ok(val) = serde_json::from_str::<Value>(trimmed) else {
            continue;
        };

        if let Some(err) = val.get("error") {
            if let Some(extra) = err
                .get("additionalDetails")
                .or_else(|| err.get("details"))
                .or_else(|| err.get("detail"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty() && !is_generic_error_message(s))
            {
                return first_non_empty_excerpt(extra);
            }
            if let Some(msg) = err
                .get("message")
                .or_else(|| err.as_str().map(|_| err))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty() && !is_generic_error_message(s))
            {
                return first_non_empty_excerpt(msg);
            }
        }

        if let Some(pd_err) = val
            .get("providerData")
            .and_then(|p| p.get("error"))
            .and_then(extract_error_object_text)
            .filter(|s| !is_generic_error_message(s))
        {
            return first_non_empty_excerpt(&pd_err);
        }

        if val.get("status").and_then(Value::as_str) == Some("incomplete")
            && let Some(items) = val.get("content").and_then(Value::as_array)
        {
            for item in items {
                if let Some(t) = item
                    .get("text")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty() && !is_generic_error_message(s))
                {
                    return first_non_empty_excerpt(t);
                }
            }
        }
    }

    None
}

fn first_non_empty_excerpt(text: &str) -> Option<String> {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return None;
    }
    Some(trimmed.chars().take(600).collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::session_log::{CodeBuddyLogEntryKind, parse_codebuddy_jsonl};
    use serde_json::json;

    #[test]
    fn error_tail_resynchronizes_on_bytes_and_rejects_corrupt_utf8() {
        let tmp = tempfile::TempDir::new().unwrap();
        let path = tmp.path().join("tail.jsonl");
        let limit = 128 * 1024;
        let mut bytes = "start🙂".as_bytes().to_vec();
        // Place the first byte of the read inside an emoji.
        bytes.resize("start".len() + 2 + limit + 1, b' ');
        let valid = "\r\n{\"error\":{\"additionalDetails\":\"检查配置🙂\"}}\r\n";
        let corrupt = b"{\"error\":{\"message\":\"bad \xff\"}}\r\n{\"partial\":\"\xf0";
        let offset = bytes.len() - valid.len() - corrupt.len();
        bytes[offset..offset + valid.len()].copy_from_slice(valid.as_bytes());
        bytes[offset + valid.len()..].copy_from_slice(corrupt);
        fs::write(&path, &bytes).unwrap();
        assert_eq!(
            extract_session_jsonl_error_detail(&path).as_deref(),
            Some("检查配置🙂")
        );

        // A line starting exactly at the tail boundary must not be discarded.
        let mut aligned = b"prefix\n{\"error\":\"boundary\"}\n".to_vec();
        aligned.resize(b"prefix\n".len() + limit, b' ');
        fs::write(&path, &aligned).unwrap();
        assert_eq!(
            extract_session_jsonl_error_detail(&path).as_deref(),
            Some("boundary")
        );
        aligned.resize(aligned.len() + limit, b'x');
        fs::write(&path, aligned).unwrap();
        assert!(extract_session_jsonl_error_detail(&path).is_none());
    }

    #[test]
    fn tool_errors_do_not_override_a_successful_turn() {
        let mut parser = CodeBuddyStreamParser::new("codebuddy_cn", "pending", None, None);
        let deltas = parser.parse_line(
            r#"{"type":"function_call_output","is_error":true,"error":{"message":"retry"}}"#,
        );
        assert_eq!(deltas[0].is_error, Some(true));
        assert_eq!(deltas[0].tool_output.as_deref(), Some("retry"));
        parser.parse_line(r#"{"type":"result","subtype":"success","result":"done"}"#);
        let summary = parser.finish();
        assert!(!summary.is_error);
        assert_eq!(summary.final_response.as_deref(), Some("done"));
    }

    #[test]
    fn nested_tool_results_match_between_stream_work_records_and_index() {
        let content = json!([
            "start",
            {"text":"第一行"},
            {"content":[{"output":{"result":{"message":"done"}}}]},
            {"error":{"message":"reason"}},
            {"type":"image","source":{"data":"omitted"}},
            {"image":"omitted"},
            {"data":"omitted"},
            {"source":{"data":"omitted"}},
            {"inlineData":{"data":"omitted"}},
            {"base64":"omitted"}
        ]);
        let expected =
            "start\n第一行\ndone\nreason\n[image]\n[image]\n[binary]\n[binary]\n[binary]\n[binary]";
        for item in [
            json!({"type":"tool_result","tool_use_id":"call","content":content}),
            json!({"type":"function_call_output","call_id":"call","output":content}),
            json!({"type":"function_call_result","call_id":"call","result":content}),
            json!({"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"call","content":content}]}}),
        ] {
            let line = item.to_string();
            let parsed = parse_codebuddy_jsonl(&line);
            assert_eq!(
                parsed.turns[0].steps[0].tool_output.as_deref(),
                Some(expected)
            );
            let CodeBuddyLogEntryKind::ToolResult { output, .. } = &parsed.entries[0].kind else {
                panic!("missing tool result");
            };
            assert_eq!(output, expected);
            let mut parser = CodeBuddyStreamParser::new("codebuddy_cn", "pending", None, None);
            let deltas = parser.parse_line(&line);
            assert_eq!(deltas.len(), 1);
            assert_eq!(deltas[0].kind, StreamDeltaKind::ToolResult);
            assert_eq!(deltas[0].call_id.as_deref(), Some("call"));
            assert_eq!(deltas[0].tool_output.as_deref(), Some(expected));
        }
    }

    #[test]
    fn codebuddy_args_model_override_preserves_default_and_injects_when_set() {
        let mode = CodeBuddyCliMode::New { cwd: None };
        let base = build_codebuddy_args(
            &mode,
            "hello",
            CodeBuddyCliCapability::StandaloneDirectCli,
            None,
            false,
            false,
        )
        .unwrap();
        let none_m = build_codebuddy_args_with_model(
            &mode,
            "hello",
            CodeBuddyCliCapability::StandaloneDirectCli,
            None,
            false,
            false,
            None,
        )
        .unwrap();
        assert_eq!(none_m, base);
        assert!(!base.iter().any(|a| a == "--model"));

        let with_m = build_codebuddy_args_with_model(
            &mode,
            "hello",
            CodeBuddyCliCapability::StandaloneDirectCli,
            None,
            false,
            false,
            Some("my-model-1"),
        )
        .unwrap();
        assert!(with_m.windows(2).any(|w| w == ["--model", "my-model-1"]));
    }
}
