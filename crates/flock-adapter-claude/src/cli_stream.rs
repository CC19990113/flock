//! Headless `claude` CLI command builder, Windows `.cmd` shim unwrapper, and
//! `--output-format stream-json` NDJSON stream parser.
//!
//! Strictly Zero-Interference:
//! - NEVER passes `--model`, `--provider`, `--api-key`, `--settings`, `--permission-mode`,
//!   or `Write`/`Edit`/`Bash` tool flags.
//! - Uses `claude -p --allowedTools <9 flock MCP tools + Read,Glob,Grep> [--add-dir <cwd>]
//!   --output-format stream-json --verbose --include-partial-messages [--name <title> | --resume <id>]`.

use crate::jsonl::{LineBuffer, MAX_LINE_BYTES};
use crate::layout::{is_windows_batch_file, unwrap_windows_cmd_shim};
use crate::message::{assistant_blocks, is_noise_event, is_noise_text, nonempty_field};
use crate::tool_result;
use flock_core::subprocess::{
    ProcessGroupGuard, configure_isolated_process_group, scrub_flock_internal_env,
};
use flock_core::{FlockError, Result, StreamDeltaKind, StreamDeltaPayload, WsUiEvent};
use serde_json::Value;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdin, Command};
use tokio::sync::broadcast;

/// Close stdin when the protocol permits it. A reaped leader may still have
/// workers holding pipes open, so keep the group guard until shutdown finishes.
async fn terminate_process_tree(
    child: &mut Child,
    group: ProcessGroupGuard,
    stdin: Option<ChildStdin>,
    grace: Duration,
) {
    if let Some(mut stdin) = stdin {
        let _ = stdin.shutdown().await;
        drop(stdin);
        let _ = tokio::time::timeout(grace, child.wait()).await;
    }
    #[cfg(unix)]
    if child.id().is_some() || group.is_alive() {
        group.terminate();
        let deadline = tokio::time::Instant::now() + Duration::from_millis(500);
        let _ = tokio::time::timeout_at(deadline, child.wait()).await;
        if child.id().is_some() || group.is_alive() {
            tokio::time::sleep_until(deadline).await;
            group.kill();
        }
    }
    group.disarm();

    if child.id().is_some() {
        let _ = child.kill().await;
        let _ = child.wait().await;
    }
}

async fn wait_for_exit(
    child: &mut Child,
    group: ProcessGroupGuard,
    budget: Duration,
) -> std::io::Result<std::process::ExitStatus> {
    let result = tokio::time::timeout(budget, child.wait()).await;
    terminate_process_tree(child, group, None, Duration::ZERO).await;
    result.unwrap_or_else(|_| Err(std::io::ErrorKind::TimedOut.into()))
}

/// Default headless `claude` CLI execution timeout (5 minutes).
pub const DEFAULT_CLAUDE_CLI_TIMEOUT: Duration = Duration::from_secs(300);

/// Comma-separated Flock MCP tools allowed during headless Claude Code runs.
///
/// Zero-Interference Invariant: strictly grants Flock's own 10 communication/gateway/discovery
/// tools (`mcp__flock__*`) plus read-only built-ins (`Read,Glob,Grep`), and never alters
/// model, provider, preset, permission-mode, or workspace edit/bash permissions.
pub const CLAUDE_FLOCK_MCP_ALLOWED_TOOLS: &str = "mcp__flock__flock_roster,mcp__flock__flock_list_sessions,mcp__flock__flock_sessiongraph,mcp__flock__flock_send,mcp__flock__flock_wait_inbox,mcp__flock__flock_room_history,mcp__flock__flock_report_status,mcp__flock__flock_mcp_list,mcp__flock__flock_mcp_schema,mcp__flock__flock_mcp_call,mcp__flock__flock_goal";

/// Safe read-only built-in tools additionally allowed in headless Claude Code runs.
pub const CLAUDE_READONLY_BUILTIN_TOOLS: &str = "Read,Glob,Grep";

/// Returns the canonical `--allowedTools` CSV list for headless Claude Code runs.
pub fn claude_headless_allowed_tools() -> String {
    format!("{CLAUDE_FLOCK_MCP_ALLOWED_TOOLS},{CLAUDE_READONLY_BUILTIN_TOOLS}")
}

/// Mode for headless `claude -p` invocation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ClaudeCliMode {
    New {
        title: Option<String>,
        cwd: Option<String>,
    },
    Resume {
        session_id: String,
        cwd: Option<String>,
    },
}

impl ClaudeCliMode {
    pub fn cwd(&self) -> Option<&str> {
        match self {
            Self::New { cwd, .. } | Self::Resume { cwd, .. } => {
                cwd.as_deref().map(str::trim).filter(|s| !s.is_empty())
            }
        }
    }
}

/// Builds argv for headless `claude -p --output-format stream-json --verbose --include-partial-messages`.
///
/// Per-invocation model override: only emits `--model <m>` when `model` is explicitly provided;
/// never modifies local config files, and never emits `--provider`, `--api-key`, `--settings`,
/// `--permission-mode`, or write/bash tools; only emits `--dangerously-skip-permissions`
/// when `skip_permissions` is explicitly `true`.
pub fn build_claude_args(
    mode: &ClaudeCliMode,
    prompt: &str,
    use_stdin: bool,
    skip_permissions: bool,
) -> Vec<String> {
    build_claude_args_with_model(mode, prompt, use_stdin, skip_permissions, None)
}

pub fn build_claude_args_with_model(
    mode: &ClaudeCliMode,
    prompt: &str,
    use_stdin: bool,
    skip_permissions: bool,
    model: Option<&str>,
) -> Vec<String> {
    let mut args = vec![
        "-p".to_string(),
        "--allowedTools".to_string(),
        claude_headless_allowed_tools(),
    ];

    if let Some(m) = model.map(str::trim).filter(|s| !s.is_empty()) {
        args.push("--model".to_string());
        args.push(m.to_string());
    }

    if skip_permissions {
        args.push("--dangerously-skip-permissions".to_string());
    }

    if let Some(dir) = mode.cwd() {
        args.push("--add-dir".to_string());
        args.push(dir.to_string());
    }

    args.push("--output-format".to_string());
    args.push("stream-json".to_string());
    args.push("--verbose".to_string());
    args.push("--include-partial-messages".to_string());

    match mode {
        ClaudeCliMode::New { title, .. } => {
            if let Some(t) = title.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                args.push("--name".to_string());
                args.push(t.to_string());
            }
        }
        ClaudeCliMode::Resume { session_id, .. } => {
            args.push("--resume".to_string());
            args.push(session_id.trim().to_string());
        }
    }

    if !use_stdin {
        if prompt.starts_with('-') {
            args.push("--".to_string());
        }
        args.push(prompt.to_string());
    }

    args
}

/// Aggregated result returned after parsing a full `claude -p --output-format stream-json` stream.
#[derive(Debug, Clone)]
pub struct ClaudeStreamSummary {
    pub session_id: Option<String>,
    pub final_response: Option<String>,
    pub is_error: bool,
    pub error_message: Option<String>,
}

/// Incremental NDJSON parser for `claude -p --output-format stream-json --verbose --include-partial-messages`.
#[derive(Debug)]
pub struct ClaudeStreamParser {
    peer_id: String,
    session_id: String,
    room_id: Option<String>,
    message_id: Option<String>,
    discovered_session_id: Option<String>,
    parsed_any_json: bool,
    emitted_any_delta: bool,
    saw_partial_stream: bool,
    streamed_body: bool,
    claude_blocks: HashMap<usize, (Option<String>, Option<String>)>,
    streamed_tool_starts: HashSet<String>,
    streamed_tool_inputs: HashSet<String>,
    streamed_text_buf: String,
    text_chunks: Vec<String>,
    authoritative_result: Option<String>,
    is_error: bool,
    error_message: Option<String>,
}

impl ClaudeStreamParser {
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
            streamed_body: false,
            claude_blocks: HashMap::new(),
            streamed_tool_starts: HashSet::new(),
            streamed_tool_inputs: HashSet::new(),
            streamed_text_buf: String::new(),
            text_chunks: Vec::new(),
            authoritative_result: None,
            is_error: false,
            error_message: None,
        }
    }

    /// Returns the discovered Claude `session_id`, if emitted by the stream (e.g. on `init`).
    pub fn discovered_session_id(&self) -> Option<&str> {
        self.discovered_session_id.as_deref()
    }

    pub fn parsed_any_json(&self) -> bool {
        self.parsed_any_json
    }

    pub fn emitted_any_delta(&self) -> bool {
        self.emitted_any_delta
    }

    /// Parses one NDJSON stdout line from `claude --output-format stream-json` and emits
    /// zero or more [`StreamDeltaPayload`]s.
    pub fn parse_line(&mut self, line: &str) -> Vec<StreamDeltaPayload> {
        if line.len() > MAX_LINE_BYTES {
            return Vec::new();
        }
        let trimmed = line.trim();
        if trimmed.is_empty() {
            return Vec::new();
        }
        let Ok(val) = serde_json::from_str::<Value>(trimmed) else {
            return Vec::new();
        };
        self.parsed_any_json = true;
        if !val.is_object() || is_noise_event(&val)
            || val.get("event").is_some_and(is_noise_event)
            // A child event cannot rebind the live parent or supply its final answer.
            || val.get("isSidechain").and_then(Value::as_bool)
                .unwrap_or_else(|| nonempty_field(&val, "agentId").is_some())
        {
            return Vec::new();
        }

        if let Some(sid) = extract_session_id(&val) {
            self.discovered_session_id = Some(sid.clone());
            self.session_id = sid;
        }

        let mut deltas = Vec::new();

        let ev_type = val.get("type").and_then(Value::as_str).unwrap_or("");
        // A failed tool invocation is a delta, not a terminal CLI failure.
        if !matches!(ev_type, "user" | "tool_result")
            && val.get("is_error").and_then(Value::as_bool) == Some(true)
        {
            self.is_error = true;
            if let Some(err) = extract_error_text(&val) {
                self.error_message = Some(err);
            }
        }

        if ev_type == "error" {
            let err = extract_error_text(&val).unwrap_or_else(|| "claude stream error".to_string());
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
                "message_start" => self.streamed_body = false,
                "content_block_start" => {
                    if let Some(cb) = ev.get("content_block")
                        && !is_noise_event(cb)
                        && cb.get("type").and_then(Value::as_str) == Some("tool_use")
                    {
                        let call_id = cb.get("id").and_then(Value::as_str).map(str::to_string);
                        let name = cb.get("name").and_then(Value::as_str).map(str::to_string);
                        self.claude_blocks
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
                    if let Some(delta_obj) = ev.get("delta").filter(|v| !is_noise_event(v)) {
                        match delta_obj.get("type").and_then(Value::as_str).unwrap_or("") {
                            "text_delta" => {
                                if let Some(t) = delta_obj.get("text").and_then(Value::as_str)
                                    && !t.is_empty()
                                    && !is_noise_text(t)
                                {
                                    self.streamed_body = true;
                                    self.streamed_text_buf.push_str(t);
                                    deltas.push(
                                        self.make_delta(StreamDeltaKind::Text, t.to_string()),
                                    );
                                }
                            }
                            "thinking_delta" => {
                                if let Some(t) = delta_obj.get("thinking").and_then(Value::as_str)
                                    && !t.is_empty()
                                    && !is_noise_text(t)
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
                                        .claude_blocks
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
                if self.streamed_text_buf.is_empty() && self.text_chunks.is_empty() {
                    deltas.push(self.make_delta(StreamDeltaKind::Text, res.clone()));
                    self.emitted_any_delta = true;
                }
                self.authoritative_result = Some(res);
            }
            return deltas;
        }

        if ev_type == "assistant" {
            if let Some(content) = val.pointer("/message/content") {
                for (kind, block) in assistant_blocks(content) {
                    match kind {
                        "thinking" => {
                            if !self.saw_partial_stream
                                && let Some(t) = block
                                    .get("thinking")
                                    .or_else(|| block.get("text"))
                                    .and_then(Value::as_str)
                                && !t.trim().is_empty()
                                && !is_noise_text(t)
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
                            if let Some(t) = block
                                .as_str()
                                .or_else(|| block.get("text").and_then(Value::as_str))
                                && !t.trim().is_empty()
                                && !is_noise_text(t)
                            {
                                self.text_chunks.push(t.to_string());
                                if !self.streamed_body {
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

        if matches!(ev_type, "user" | "tool_result") {
            for result in tool_result::results(&val) {
                let mut delta = self.make_delta(StreamDeltaKind::ToolResult, String::new());
                delta.call_id = result.call_id.map(str::to_owned);
                delta.tool_name = result.name.map(str::to_owned);
                delta.tool_output = Some(result.output);
                delta.is_error = result.is_error;
                deltas.push(delta);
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

    /// Consumes the parser and returns the final [`ClaudeStreamSummary`].
    pub fn finish(self) -> ClaudeStreamSummary {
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

        ClaudeStreamSummary {
            session_id: self.discovered_session_id,
            final_response,
            is_error: self.is_error,
            error_message: self.error_message,
        }
    }
}

/// Outcome returned by [`run_claude_cli`].
#[derive(Debug, Clone)]
pub struct ClaudeCliRunOutcome {
    pub session_id: Option<String>,
    pub reply_text: Option<String>,
}

/// Executes `claude -p --output-format stream-json --verbose --include-partial-messages`
/// as a subprocess, streaming parsed [`StreamDeltaPayload`] events to `ui_tx` as they arrive
/// and firing `on_session_discovered` immediately when `session_id` is observed (e.g. on `init`).
#[allow(clippy::too_many_arguments)]
pub async fn run_claude_cli(
    claude_bin: &Path,
    search_dirs: &[PathBuf],
    mode: &ClaudeCliMode,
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
) -> Result<ClaudeCliRunOutcome> {
    let is_batch = is_windows_batch_file(claude_bin);
    let unwrapped = if is_batch {
        unwrap_windows_cmd_shim(claude_bin, search_dirs, cfg!(windows))
    } else {
        None
    };

    // On Windows, if a `.cmd`/`.bat` shim could not be unwrapped to `node.exe <js>` or `.exe`,
    // avoid BatBadBut (`\r`/`\n` rejection) by delivering the prompt on stdin.
    let use_stdin = cfg!(windows)
        && is_batch
        && unwrapped.is_none()
        && (prompt.contains('\n') || prompt.contains('\r'));

    let raw_args = build_claude_args_with_model(mode, prompt, use_stdin, skip_permissions, model);
    let (program, spawn_args) = match unwrapped {
        Some((prog, mut prefix_args)) => {
            prefix_args.extend(raw_args);
            (prog, prefix_args)
        }
        None => (claude_bin.to_path_buf(), raw_args),
    };

    let mut cmd = Command::new(&program);
    cmd.args(&spawn_args)
        .stdin(if use_stdin {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .env("FLOCK_WORKER_PEER", "claude")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    scrub_flock_internal_env(cmd.as_std_mut());
    configure_isolated_process_group(cmd.as_std_mut());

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
            "failed to spawn claude CLI ({}): {e}",
            program.display()
        ))
    })?;

    let group = ProcessGroupGuard::new(child.id());
    if use_stdin && let Some(mut child_stdin) = child.stdin.take() {
        let payload = prompt.to_string();
        tokio::spawn(async move {
            let _ = child_stdin.write_all(payload.as_bytes()).await;
            let _ = child_stdin.flush().await;
            drop(child_stdin);
        });
    }

    let Some(stdout) = child.stdout.take() else {
        terminate_process_tree(&mut child, group, None, Duration::ZERO).await;
        return Err(FlockError::Internal(
            "claude stdout pipe unavailable".into(),
        ));
    };
    let stderr = child.stderr.take();

    // Drain stderr concurrently (bounded to 256 KiB) so pipe buffers never deadlock.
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

    let mut parser = ClaudeStreamParser::new(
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
    let mut idle_deadline = started + timeout;
    let mut stdout = BufReader::new(stdout);
    let mut lines = LineBuffer::default();

    loop {
        let step_deadline = idle_deadline.min(overall_deadline);
        match tokio::time::timeout_at(step_deadline, lines.read_async(&mut stdout)).await {
            Ok(Ok(Some(line))) => {
                idle_deadline = tokio::time::Instant::now() + timeout;
                let deltas = parser.parse_line(line);
                // Plain-text fallback only. Never echo a partial JSON record or
                // retain a second copy of the entire stream for diagnostics.
                if !parser.parsed_any_json()
                    && !line.trim_start().starts_with(['{', '['])
                    && raw_stdout.len() < MAX_LINE_BYTES
                {
                    if !raw_stdout.is_empty() {
                        raw_stdout.push('\n');
                    }
                    let room = MAX_LINE_BYTES - raw_stdout.len();
                    raw_stdout.push_str(&line[..line.floor_char_boundary(room.min(line.len()))]);
                }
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
                terminate_process_tree(&mut child, group, None, Duration::ZERO).await;
                stderr_task.abort();
                return Err(FlockError::Internal(format!(
                    "claude process wait error: {e}"
                )));
            }
            Err(_) => {
                terminate_process_tree(&mut child, group, None, Duration::ZERO).await;
                stderr_task.abort();
                let now = tokio::time::Instant::now();
                if now >= overall_deadline {
                    return Err(FlockError::Internal(format!(
                        "claude CLI timed out after {}s overall",
                        overall_cap.as_secs()
                    )));
                }
                return Err(FlockError::Internal(format!(
                    "claude CLI timed out after {}s without output",
                    timeout.as_secs()
                )));
            }
        }
    }

    let wait_budget = timeout.min(Duration::from_secs(30));
    let status = wait_for_exit(&mut child, group, wait_budget)
        .await
        .map_err(|e| {
            stderr_task.abort();
            if e.kind() == std::io::ErrorKind::TimedOut {
                FlockError::Internal(format!(
                    "claude CLI timed out after {}s waiting for exit",
                    wait_budget.as_secs()
                ))
            } else {
                FlockError::Internal(format!("claude process wait error: {e}"))
            }
        })?;

    let stderr_text = finish_stderr(stderr_task).await;

    if !status.success() {
        let parsed_err = parser.error_message.clone();
        let detail = parsed_err
            .filter(|s| !s.trim().is_empty())
            .or_else(|| first_non_empty_excerpt(&stderr_text))
            .or_else(|| first_non_empty_excerpt(&raw_stdout))
            .unwrap_or_else(|| format!("exit status {status}"));
        return Err(FlockError::Internal(format!("claude CLI failed: {detail}")));
    }

    let parsed_any_json = parser.parsed_any_json();
    let emitted_any_delta = parser.emitted_any_delta();
    let summary = parser.finish();

    if summary.is_error {
        let detail = summary
            .error_message
            .filter(|s| !s.trim().is_empty())
            .or_else(|| first_non_empty_excerpt(&stderr_text))
            .unwrap_or_else(|| "claude CLI reported stream error".to_string());
        return Err(FlockError::Internal(format!("claude CLI failed: {detail}")));
    }

    // Fallback when `claude` emits plain text instead of `--output-format stream-json` NDJSON (e.g., stub scripts).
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

    Ok(ClaudeCliRunOutcome {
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
            if !s.trim().is_empty() && !is_noise_text(&s) {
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

// Grandchildren may retain a stderr descriptor after the CLI exits.
async fn finish_stderr(mut task: tokio::task::JoinHandle<String>) -> String {
    match tokio::time::timeout(Duration::from_secs(2), &mut task).await {
        Ok(result) => result.unwrap_or_default(),
        Err(_) => {
            task.abort();
            String::new()
        }
    }
}

#[cfg(all(test, unix))]
mod pipe_tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    #[tokio::test]
    async fn timeout_terminates_the_worker_group() {
        let dir = tempfile::tempdir().unwrap();
        let script = dir.path().join("cli");
        std::fs::write(&script, "#!/bin/sh\nsleep 30 & echo $! > worker\nwait\n").unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o700)).unwrap();
        let mode = ClaudeCliMode::New {
            cwd: Some(dir.path().display().to_string()),
            title: None,
        };
        let err = run_claude_cli(
            &script,
            &[],
            &mode,
            "hi",
            "p",
            "new",
            None,
            None,
            None,
            None,
            Duration::from_secs(4),
            false,
            None,
        )
        .await
        .unwrap_err();
        assert!(err.to_string().contains("timed out"), "{err}");
        let worker = std::fs::read_to_string(dir.path().join("worker")).unwrap();
        let pid: u32 = worker.trim().parse().unwrap();
        tokio::time::timeout(Duration::from_secs(2), async {
            while std::process::Command::new("/bin/kill")
                .args(["-0", &pid.to_string()])
                .stderr(Stdio::null())
                .status()
                .unwrap()
                .success()
            {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("worker survived timeout");
    }

    #[tokio::test]
    async fn inherited_stderr_does_not_block_after_exit() {
        let dir = tempfile::tempdir().unwrap();
        let script = dir.path().join("cli");
        std::fs::write(
            &script,
            "#!/bin/sh\nsleep 5 </dev/null >/dev/null &\necho done\n",
        )
        .unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o700)).unwrap();
        let mode = ClaudeCliMode::New {
            cwd: None,
            title: None,
        };
        let outcome = tokio::time::timeout(
            Duration::from_secs(4),
            run_claude_cli(
                &script,
                &[],
                &mode,
                "hello",
                "p",
                "new",
                None,
                None,
                None,
                None,
                Duration::from_secs(3),
                false,
                None,
            ),
        )
        .await
        .expect("stderr held dispatch open")
        .unwrap();
        assert_eq!(outcome.reply_text.as_deref(), Some("done"));
    }
}

#[cfg(test)]
#[test]
fn message_start_alone_does_not_hide_text() {
    let mut parser = ClaudeStreamParser::new("p", "s", None, None);
    parser.parse_line(r#"{"type":"stream_event","event":{"type":"message_start"}}"#);
    let text = r#"{"type":"assistant","message":{"content":[{"type":"text","text":"answer"}]}}"#;
    assert_eq!(parser.parse_line(text)[0].delta, "answer");
    parser.parse_line(r#"{"type":"stream_event","event":{"type":"content_block_delta","delta":{"type":"text_delta","text":"answer"}}}"#);
    assert!(parser.parse_line(text).is_empty());
}

#[cfg(test)]
#[test]
fn claude_args_model_override_preserves_default_and_injects_when_set() {
    let mode = ClaudeCliMode::New { cwd: None, title: None };
    let base = build_claude_args(&mode, "hello", false, false);
    assert_eq!(build_claude_args_with_model(&mode, "hello", false, false, None), base);
    assert!(!base.iter().any(|a| a == "--model"));

    let with_m = build_claude_args_with_model(&mode, "hello", false, false, Some("my-model-1"));
    assert!(with_m.windows(2).any(|w| w == ["--model", "my-model-1"]));
}
