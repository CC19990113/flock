//! Headless Kimi Code CLI (`MoonshotAI/kimi-code`) command builder and
//! `--output-format stream-json` NDJSON parser.
//!
//! Strictly Zero-Interference & Kimi Code CLI safety invariants:
//! - **CRITICAL 1**: NEVER emits `--yolo`, `-y`, `--auto`, or `--plan`! In `MoonshotAI/kimi-code`,
//!   combining `--prompt` with `--yolo` / `--auto` exits immediately with an error
//!   (`Cannot combine --prompt with --yolo`), because non-interactive `--prompt` mode already
//!   auto-approves tool execution natively. `skip_permissions` is accepted for trait/API parity
//!   and is intentionally a no-op here.
//! - **CRITICAL 2**: NEVER emits `-w`! In `kimi-code`, `-w` means `--worktree`, NOT working
//!   directory. Working directory is ALWAYS applied via `Command::current_dir(cwd)`.
//! - **CRITICAL 3**: NEVER emits legacy `kimi-cli` flags (`--print`, `--mcp-config-file`) and
//!   NEVER emits `--model`, `--provider`, `--api-key`, or proxy override flags.
//! - Parses ONLY `stdout` JSONL (`stderr` carries thinking/debug logs and is drained solely for
//!   failure diagnostics, never fed to [`KimiStreamParser`]).

use crate::layout::{
    KimiLayout, is_windows_batch_file, unwrap_windows_cmd_shim, validate_session_id,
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

/// Default headless Kimi Code CLI execution timeout (5 minutes).
pub const DEFAULT_KIMI_CLI_TIMEOUT: Duration = Duration::from_secs(300);

/// Mode for headless Kimi Code CLI invocation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum KimiCliMode {
    New {
        cwd: Option<String>,
    },
    Resume {
        session_id: String,
        cwd: Option<String>,
    },
}

impl KimiCliMode {
    pub fn cwd(&self) -> Option<&str> {
        match self {
            Self::New { cwd } | Self::Resume { cwd, .. } => {
                cwd.as_deref().map(str::trim).filter(|s| !s.is_empty())
            }
        }
    }
}

/// Builds argv for headless `MoonshotAI/kimi-code` CLI invocation.
///
/// - New: `["--prompt", prompt, "--output-format", "stream-json"]`
/// - Resume: `["--session", session_id, "--prompt", prompt, "--output-format", "stream-json"]`
///
/// Zero-Interference & Kimi CLI safety invariants:
/// - `_skip_permissions` is intentionally ignored: `--prompt` already auto-approves tool execution
///   in `kimi-code`, and combining `--prompt` with `--yolo` / `-y` / `--auto` / `--plan` causes
///   `kimi` to fail immediately.
/// - NEVER emits `-w` (`--worktree`), `--print`, `--mcp-config-file`, `--provider`,
///   `--api-key`, or proxy flags. Working directory is passed exclusively via
///   `Command::current_dir`.
/// - Per-invocation model override: only emits `--model <m>` when `model` is explicitly provided;
///   never modifies local config files.
pub fn build_kimi_args(mode: &KimiCliMode, prompt: &str, _skip_permissions: bool) -> Vec<String> {
    build_kimi_args_with_model(mode, prompt, _skip_permissions, None)
}

pub fn build_kimi_args_with_model(
    mode: &KimiCliMode,
    prompt: &str,
    _skip_permissions: bool,
    model: Option<&str>,
) -> Vec<String> {
    let mut args = Vec::with_capacity(8);
    if let KimiCliMode::Resume { session_id, .. } = mode {
        args.push("--session".to_string());
        args.push(session_id.trim().to_string());
    }
    if let Some(m) = model.map(str::trim).filter(|s| !s.is_empty()) {
        args.push("--model".to_string());
        args.push(m.to_string());
    }
    args.push("--prompt".to_string());
    args.push(prompt.to_string());
    args.push("--output-format".to_string());
    args.push("stream-json".to_string());
    args
}

/// Aggregated result returned after parsing a full Kimi `--output-format stream-json` stream.
#[derive(Debug, Clone)]
pub struct KimiStreamSummary {
    pub session_id: Option<String>,
    pub final_response: Option<String>,
    pub is_error: bool,
    pub error_message: Option<String>,
    pub sent_via_flock_send: bool,
}

/// Incremental NDJSON parser for `kimi --prompt ... --output-format stream-json` `stdout`.
#[derive(Debug)]
pub struct KimiStreamParser {
    peer_id: String,
    initial_session_id: String,
    room_id: Option<String>,
    message_id: Option<String>,
    discovered_session_id: Option<String>,
    parsed_any_json: bool,
    emitted_any_delta: bool,
    text_chunks: Vec<String>,
    authoritative_result: Option<String>,
    tool_names: HashMap<String, String>,
    emitted_tool_calls: HashSet<String>,
    sent_via_flock_send: bool,
    is_error: bool,
    error_message: Option<String>,
}

impl KimiStreamParser {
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
            parsed_any_json: false,
            emitted_any_delta: false,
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

    /// Parses one Kimi `stdout` NDJSON line and emits zero or more [`StreamDeltaPayload`]s.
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

        let role = val.get("role").and_then(Value::as_str).unwrap_or("");
        let ev_type = val.get("type").and_then(Value::as_str).unwrap_or("");
        if self.discovered_session_id.is_none() {
            self.discovered_session_id = extract_session_id(&val, role, ev_type).map(str::to_owned);
        }

        let mut deltas = Vec::new();

        // 1. Meta & session lifecycle lines (`session.started`, `session.resume_hint`, `error`)
        if role == "meta"
            || matches!(
                ev_type,
                "session.started" | "session.resume_hint" | "resume_hint"
            )
        {
            if matches!(ev_type, "error" | "session.failed" | "turn.failed")
                || val.get("error").is_some()
            {
                let err = val
                    .get("error")
                    .and_then(extract_error_message)
                    .or_else(|| val.get("payload").and_then(extract_error_message))
                    .or_else(|| extract_error_message(&val))
                    .unwrap_or_else(|| "Kimi stream error".to_string());
                self.is_error = true;
                self.error_message = Some(err.clone());
                let mut delta = self.make_delta(StreamDeltaKind::Status, err);
                delta.is_error = Some(true);
                deltas.push(delta);
            }
            if !deltas.is_empty() {
                self.emitted_any_delta = true;
            }
            return deltas;
        }

        // 2. Primary Kimi assistant line: `{"role":"assistant","content":...,"tool_calls":[...]}`
        if role == "assistant" {
            self.parse_assistant_object(&val, &mut deltas);
            if !deltas.is_empty() {
                self.emitted_any_delta = true;
            }
            return deltas;
        }

        // 3. Primary Kimi tool result line: `{"role":"tool","tool_call_id":"...","content":...}`
        if role == "tool" {
            self.parse_tool_result_object(&val, &mut deltas);
            if !deltas.is_empty() {
                self.emitted_any_delta = true;
            }
            return deltas;
        }

        // 4. Defensive variants (`type: "assistant"`, `type: "tool_result"`, `type: "result"`, `type: "error"`)
        match ev_type {
            "assistant" => {
                if let Some(msg) = val.get("message")
                    && msg.is_object()
                {
                    self.parse_assistant_object(msg, &mut deltas);
                } else {
                    self.parse_assistant_object(&val, &mut deltas);
                }
            }
            "text_delta" | "content_delta" => {
                if let Some(d) = val
                    .get("delta")
                    .or_else(|| val.get("text"))
                    .and_then(Value::as_str)
                    && !d.is_empty()
                {
                    self.text_chunks.push(d.to_string());
                    deltas.push(self.make_delta(StreamDeltaKind::Text, d.to_string()));
                }
            }
            "thinking_delta" | "reasoning_delta" => {
                if let Some(d) = val
                    .get("delta")
                    .or_else(|| val.get("thinking"))
                    .or_else(|| val.get("text"))
                    .and_then(Value::as_str)
                    && !d.is_empty()
                {
                    deltas.push(self.make_delta(StreamDeltaKind::Thinking, d.to_string()));
                }
            }
            "tool_result" | "tool.result" => {
                self.parse_tool_result_object(&val, &mut deltas);
            }
            "result" => {
                if val.get("is_error").and_then(Value::as_bool) == Some(true) {
                    let err = val
                        .get("result")
                        .and_then(extract_error_message)
                        .or_else(|| extract_error_message(&val))
                        .unwrap_or_else(|| "Kimi CLI returned error result".to_string());
                    self.is_error = true;
                    self.error_message = Some(err.clone());
                    let mut delta = self.make_delta(StreamDeltaKind::Status, err);
                    delta.is_error = Some(true);
                    deltas.push(delta);
                } else if let Some(res) = val.get("result").and_then(Value::as_str)
                    && !res.trim().is_empty()
                {
                    if self.text_chunks.is_empty() {
                        deltas.push(self.make_delta(StreamDeltaKind::Text, res.to_string()));
                    }
                    self.authoritative_result = Some(res.to_string());
                }
            }
            "error" | "session.failed" | "turn.failed" => {
                let err = val
                    .get("error")
                    .and_then(extract_error_message)
                    .or_else(|| val.get("payload").and_then(extract_error_message))
                    .or_else(|| extract_error_message(&val))
                    .unwrap_or_else(|| "Kimi CLI stream error".to_string());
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

    fn parse_assistant_object(&mut self, obj: &Value, deltas: &mut Vec<StreamDeltaPayload>) {
        // Optional reasoning/thinking field on assistant object
        for key in ["reasoning_content", "thinking", "reasoning"] {
            if let Some(think) = obj.get(key).and_then(Value::as_str)
                && !think.is_empty()
            {
                deltas.push(self.make_delta(StreamDeltaKind::Thinking, think.to_string()));
            }
        }

        // `content`: either a string or an array of content parts (defensive)
        if let Some(content) = obj.get("content") {
            match content {
                Value::String(s) if !s.is_empty() => {
                    self.text_chunks.push(s.clone());
                    deltas.push(self.make_delta(StreamDeltaKind::Text, s.clone()));
                }
                Value::Array(parts) => {
                    for part in parts {
                        self.parse_content_part(part, deltas);
                    }
                }
                _ => {}
            }
        }

        // OpenAI/Kimi `tool_calls`: `[{"id":"...","type":"function","function":{"name":"...","arguments":"..."}}]`
        if let Some(tool_calls) = obj.get("tool_calls").and_then(Value::as_array) {
            for tc in tool_calls {
                self.parse_tool_call_entry(tc, deltas);
            }
        }
    }

    fn parse_content_part(&mut self, part: &Value, deltas: &mut Vec<StreamDeltaPayload>) {
        if let Some(s) = part.as_str() {
            if !s.is_empty() {
                self.text_chunks.push(s.to_string());
                deltas.push(self.make_delta(StreamDeltaKind::Text, s.to_string()));
            }
            return;
        }
        let kind = part.get("type").and_then(Value::as_str).unwrap_or("");
        match kind {
            "text" | "output_text" => {
                if let Some(text) = part.get("text").and_then(Value::as_str)
                    && !text.is_empty()
                {
                    self.text_chunks.push(text.to_string());
                    deltas.push(self.make_delta(StreamDeltaKind::Text, text.to_string()));
                }
            }
            "think" | "thinking" | "reasoning" => {
                if let Some(think) = part
                    .get("think")
                    .or_else(|| part.get("thinking"))
                    .or_else(|| part.get("text"))
                    .or_else(|| part.get("reasoning"))
                    .and_then(Value::as_str)
                    && !think.is_empty()
                {
                    deltas.push(self.make_delta(StreamDeltaKind::Thinking, think.to_string()));
                }
            }
            "tool_use" | "tool_call" | "function_call" => {
                self.parse_tool_call_entry(part, deltas);
            }
            _ => {
                if let Some(text) = part.get("text").and_then(Value::as_str)
                    && !text.is_empty()
                {
                    self.text_chunks.push(text.to_string());
                    deltas.push(self.make_delta(StreamDeltaKind::Text, text.to_string()));
                }
            }
        }
    }

    fn parse_tool_call_entry(&mut self, tc: &Value, deltas: &mut Vec<StreamDeltaPayload>) {
        let call_id = tc
            .get("id")
            .or_else(|| tc.get("call_id"))
            .or_else(|| tc.get("tool_call_id"))
            .and_then(Value::as_str)
            .map(str::to_string);

        let func = tc.get("function").filter(|v| v.is_object());
        let tool_name = func
            .and_then(|f| f.get("name"))
            .or_else(|| tc.get("name"))
            .or_else(|| tc.get("tool_name"))
            .and_then(Value::as_str)
            .unwrap_or("tool")
            .to_string();

        let tool_input = func
            .and_then(|f| f.get("arguments"))
            .or_else(|| tc.get("input"))
            .or_else(|| tc.get("arguments"))
            .and_then(serialize_compact_non_null);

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

    fn parse_tool_result_object(&mut self, val: &Value, deltas: &mut Vec<StreamDeltaPayload>) {
        let call_id = val
            .get("tool_call_id")
            .or_else(|| val.get("call_id"))
            .or_else(|| val.get("id"))
            .and_then(Value::as_str)
            .map(str::to_string);

        let resolved_name = val
            .get("name")
            .or_else(|| val.get("tool_name"))
            .and_then(Value::as_str)
            .map(str::to_string)
            .or_else(|| {
                call_id
                    .as_ref()
                    .and_then(|cid| self.tool_names.get(cid).cloned())
            });

        let output_text = val
            .get("content")
            .or_else(|| val.get("output"))
            .or_else(|| val.get("result"))
            .and_then(extract_tool_content_text);

        let denied_by_rule = output_text
            .as_deref()
            .is_some_and(|s| s.contains("was denied by permission rule"));
        let is_err = val
            .get("is_error")
            .or_else(|| val.get("isError"))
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

        let mut delta = self.make_delta(StreamDeltaKind::ToolResult, String::new());
        delta.call_id = call_id;
        delta.tool_name = resolved_name;
        delta.tool_output = output_text;
        delta.is_error = Some(is_err);
        deltas.push(delta);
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

    /// Consumes the parser and produces a [`KimiStreamSummary`].
    pub fn finish(self) -> KimiStreamSummary {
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

        KimiStreamSummary {
            session_id: self.discovered_session_id,
            final_response,
            is_error: self.is_error,
            error_message: self.error_message,
            sent_via_flock_send: self.sent_via_flock_send,
        }
    }
}

/// Outcome returned by [`run_kimi_cli`].
#[derive(Debug, Clone)]
pub struct KimiCliRunOutcome {
    pub session_id: Option<String>,
    pub reply_text: Option<String>,
    pub sent_via_flock_send: bool,
}

/// Executes headless Kimi Code CLI (`kimi --prompt ... --output-format stream-json`) as a
/// subprocess, streaming parsed [`StreamDeltaPayload`] events from `stdout` to `ui_tx` and firing
/// `on_session_discovered` immediately when `session.started` / `session.resume_hint` arrives.
///
/// `stderr` (thinking/debug logs) is drained separately and NEVER parsed as stream JSONL.
#[allow(clippy::too_many_arguments)]
pub async fn run_kimi_cli(
    cli_bin: &Path,
    layout: &KimiLayout,
    mode: &KimiCliMode,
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
) -> Result<KimiCliRunOutcome> {
    let raw_args = build_kimi_args_with_model(mode, prompt, skip_permissions, model);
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
    cmd.env("KIMI_CODE_HOME", &layout.kimi_home);

    cmd.stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);

    #[cfg(windows)]
    {
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }

    // Working directory is ALWAYS passed via `current_dir`, NEVER `-w` (`--worktree`).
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
            "failed to spawn kimi CLI ({}): {e}",
            program.display()
        ))
    })?;

    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| FlockError::Internal("kimi stdout unavailable".to_string()))?;
    let stderr = child
        .stderr
        .take()
        .ok_or_else(|| FlockError::Internal("kimi stderr unavailable".to_string()))?;

    // Drain stderr independently (debug/thinking logs are ignored unless CLI fails).
    // Dropping the outer future also aborts the pipe reader.
    let mut stderr_task = tokio::task::JoinSet::new();
    stderr_task.spawn(async move {
        let mut buf = Vec::new();
        let mut reader = BufReader::new(stderr);
        let _ = reader.read_to_end(&mut buf).await;
        String::from_utf8_lossy(&buf).into_owned()
    });

    let mut parser = KimiStreamParser::new(peer_id, initial_session_id, room_id, message_id);
    // A resume already owns its session before any stream event arrives.
    if let KimiCliMode::Resume { session_id, .. } = mode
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
                return Err(FlockError::Internal(format!("kimi wait failed: {e}")));
            }
            Err(_) => {
                let now = tokio::time::Instant::now();
                let _ = tokio::time::timeout_at(overall_deadline, child.kill()).await;
                let _ = finish_stderr.await;
                if now >= overall_deadline {
                    return Err(FlockError::Internal(format!(
                        "kimi CLI timed out after {}s overall",
                        overall_cap.as_secs()
                    )));
                }
                return Err(FlockError::Internal(format!(
                    "kimi CLI timed out after {}s without output",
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
            return Err(FlockError::Internal(format!("kimi wait failed: {e}")));
        }
        Err(_) => {
            let _ = tokio::time::timeout_at(overall_deadline, child.kill()).await;
            let _ = finish_stderr.await;
            return Err(FlockError::Internal(format!(
                "kimi CLI timed out after {}s waiting for exit",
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
        return Err(FlockError::Internal(format!("kimi CLI failed: {detail}")));
    }

    let reply_text = summary.final_response.or_else(|| {
        if !parsed_any_json && !plain_lines.is_empty() {
            Some(plain_lines.join("\n"))
        } else {
            None
        }
    });

    Ok(KimiCliRunOutcome {
        session_id: summary.session_id,
        reply_text,
        sent_via_flock_send: summary.sent_via_flock_send,
    })
}

/// Checks whether a tool name represents Flock's `flock_send` tool (e.g. `mcp__flock__flock_send`).
pub fn is_flock_send_tool_name(name: &str) -> bool {
    let lower = name.trim().to_ascii_lowercase();
    lower == "flock_send"
        || lower.ends_with("__flock_send")
        || lower.ends_with("_flock_send")
}

fn extract_session_id<'a>(val: &'a Value, role: &str, ev_type: &str) -> Option<&'a str> {
    fn valid_id(value: &Value) -> Option<&str> {
        let id = value.as_str()?.trim();
        validate_session_id(id).then_some(id)
    }

    let containers = ["data", "payload", "meta", "resume_hint", "session"];
    for object in std::iter::once(val).chain(containers.iter().filter_map(|key| val.get(*key))) {
        for key in ["session_id", "sessionId"] {
            if let Some(id) = object.get(key).and_then(valid_id) {
                return Some(id);
            }
        }
    }
    // Other event IDs belong to messages, tools or requests.
    if role == "meta" || ev_type == "meta" || ev_type.starts_with("session.") {
        return val.get("session")?.get("id").and_then(valid_id);
    }
    None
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

#[cfg(test)]
mod session_id_tests {
    use super::*;

    #[cfg(unix)]
    async fn resume(script: &str) -> (Result<KimiCliRunOutcome>, broadcast::Receiver<WsUiEvent>) {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().unwrap();
        let bin = dir.path().join("agent");
        std::fs::write(&bin, format!("#!/bin/sh\n{script}\n")).unwrap();
        std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o700)).unwrap();
        let mode = KimiCliMode::Resume {
            session_id: "existing".into(),
            cwd: None,
        };
        let (tx, rx) = broadcast::channel(4);
        let outcome = run_kimi_cli(
            &bin,
            &KimiLayout::from_roots(dir.path(), dir.path()),
            &mode,
            "hello",
            "kimi",
            "existing",
            None,
            None,
            Some(&tx),
            Some(&|sid| assert_eq!(sid, "existing")),
            Duration::from_secs(2),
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
            r#"echo '{"type":"session.started","session":{"id":"other"}}'
echo '{"type":"text_delta","sessionId":"later","delta":"ok"}'"#,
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
        let (outcome, _) = resume(r#"echo '{"role":"assistant","content":"ok"}'"#).await;
        let outcome = outcome.unwrap();
        assert_eq!(outcome.session_id.as_deref(), Some("existing"));
        assert_eq!(outcome.reply_text.as_deref(), Some("ok"));
        for script in [
            "exit 1",
            r#"echo '{"type":"error","message":"cannot resume"}'"#,
            r#"echo '{"role":"meta","type":"session.failed","message":"cannot resume"}'"#,
        ] {
            assert!(resume(script).await.0.is_err(), "{script}");
        }
    }

    #[test]
    fn stream_binds_only_the_first_valid_session_id() {
        let mut parser = KimiStreamParser::new("kimi", "placeholder", None, None);
        for line in [
            r#"{"type":"tool.result","payload":{"id":"tool"}}"#,
            r#"{"role":"meta","data":{"id":"event"},"meta":{"id":"event"}}"#,
            r#"{"type":"session.started","resume_hint":{"id":"hint"}}"#,
            r#"{"role":"assistant","session":{"id":"message"}}"#,
            r#"{"session_id":"../invalid","type":"session.started","session":{"id":"a/b"}}"#,
        ] {
            parser.parse_line(line);
            assert_eq!(parser.discovered_session_id(), None, "{line}");
        }
        parser.parse_line(r#"{"type":"session.started","session":{"id":"first"}}"#);
        assert_eq!(parser.discovered_session_id(), Some("first"));
        parser.parse_line(r#"{"sessionId":"second"}"#);
        let deltas =
            parser.parse_line(r#"{"type":"text_delta","delta":"ok","data":{"id":"event"}}"#);
        assert_eq!(deltas[0].session_id, "first");
        assert_eq!(parser.finish().session_id.as_deref(), Some("first"));
    }

    #[test]
    fn explicit_fields_take_precedence_over_lifecycle_session_objects() {
        for line in [
            r#"{"role":"meta","session":{"id":"valid"}}"#,
            r#"{"type":"meta","session":{"id":"valid"}}"#,
            r#"{"role":"assistant","data":{"sessionId":" valid "}}"#,
            r#"{"type":"session.started","session":{"id":"fallback"},"payload":{"session_id":"valid"}}"#,
        ] {
            let mut parser = KimiStreamParser::new("kimi", "placeholder", None, None);
            parser.parse_line(line);
            assert_eq!(parser.discovered_session_id(), Some("valid"), "{line}");
        }
    }
}

#[cfg(all(test, unix))]
mod stderr_tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    #[tokio::test]
    async fn inherited_stderr_does_not_block_stdout_error() {
        let dir = tempfile::tempdir().unwrap();
        let bin = dir.path().join("agent");
        std::fs::write(&bin, "#!/bin/sh\nsleep 4 >/dev/null &\nprintf '\\377\\n'\n").unwrap();
        std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o700)).unwrap();
        let layout = KimiLayout::from_roots(dir.path(), dir.path());
        let mode = KimiCliMode::New { cwd: None };
        let run = run_kimi_cli(
            &bin,
            &layout,
            &mode,
            "hello",
            "kimi",
            "session",
            None,
            None,
            None,
            None,
            Duration::from_secs(1),
            false,
            None,
        );
        let error = tokio::time::timeout(Duration::from_secs(2), run)
            .await
            .expect("stderr inherited by a descendant blocked stdout error")
            .unwrap_err();
        assert!(error.to_string().contains("wait failed"));
    }

    #[tokio::test]
    async fn inherited_stderr_does_not_block_exit() {
        let dir = tempfile::tempdir().unwrap();
        let bin = dir.path().join("agent");
        std::fs::write(&bin, "#!/bin/sh\nsleep 4 >/dev/null &\necho done\n").unwrap();
        std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o700)).unwrap();
        let layout = KimiLayout::from_roots(dir.path(), dir.path());
        let mode = KimiCliMode::New { cwd: None };
        let run = run_kimi_cli(
            &bin,
            &layout,
            &mode,
            "hello",
            "kimi",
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
    fn kimi_args_model_override_preserves_default_and_injects_when_set() {
        let mode = KimiCliMode::New { cwd: None };
        let base = build_kimi_args(&mode, "hello", false);
        assert_eq!(build_kimi_args_with_model(&mode, "hello", false, None), base);
        assert!(!base.iter().any(|a| a == "--model"));

        let with_m = build_kimi_args_with_model(&mode, "hello", false, Some("my-model-1"));
        assert!(with_m.windows(2).any(|w| w == ["--model", "my-model-1"]));
    }
}
