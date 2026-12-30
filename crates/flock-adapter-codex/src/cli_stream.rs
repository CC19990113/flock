//! Headless `codex` CLI command builder, Windows `.cmd` shim unwrapper, active-writer
//! `codex queue` fallback, and `--json` NDJSON stream parser.
//!
//! Strictly Zero-Interference by default:
//! - Only explicit overrides add model or permission options to the invocation.
//! - Only full bypass disables both approvals and sandboxing.
//! - Uses `codex exec --skip-git-repo-check --json` for new sessions and
//!   `codex exec resume <session_id> --skip-git-repo-check --json` for existing sessions.

use crate::layout::{is_windows_batch_file, unwrap_windows_cmd_shim};
use flock_core::subprocess::{
    ProcessGroupGuard, configure_isolated_process_group, scrub_flock_internal_env,
};
use flock_core::{
    CodexPermissionMode, FlockError, Result, StreamDeltaKind, StreamDeltaPayload, WsUiEvent,
};
use serde_json::Value;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdin, Command};
use tokio::sync::broadcast;

/// Close stdin when the protocol permits it. A reaped leader may still have
/// workers holding pipes open, so keep the group guard until shutdown finishes.
pub(crate) async fn terminate_process_tree(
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

/// Default headless `codex` CLI execution timeout (5 minutes).
pub const DEFAULT_CODEX_CLI_TIMEOUT: Duration = Duration::from_secs(300);

/// Timeout for `codex queue --resume` active-writer fallback (30 seconds).
pub const DEFAULT_CODEX_QUEUE_TIMEOUT: Duration = Duration::from_secs(30);

/// Mode for headless `codex exec` invocation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CodexCliMode {
    New {
        cwd: Option<String>,
    },
    Resume {
        session_id: String,
        cwd: Option<String>,
    },
}

impl CodexCliMode {
    pub fn cwd(&self) -> Option<&str> {
        match self {
            Self::New { cwd } | Self::Resume { cwd, .. } => {
                cwd.as_deref().map(str::trim).filter(|s| !s.is_empty())
            }
        }
    }
}

/// Builds argv for headless `codex exec` / `codex exec resume`.
///
/// Per-invocation model override: only emits `--model <m>` when `model` is explicitly provided;
/// never modifies local config files, and never emits `--provider`, `--profile`, `-p`,
/// `--config`, `-c`, or `--api-key`. Only emits `--dangerously-bypass-approvals-and-sandbox`
/// when `skip_permissions` is explicitly `true`.
pub fn build_codex_args(
    mode: &CodexCliMode,
    prompt: &str,
    use_stdin: bool,
    skip_permissions: bool,
) -> Vec<String> {
    build_codex_args_with_model(mode, prompt, use_stdin, skip_permissions, None)
}

pub fn build_codex_args_with_model(
    mode: &CodexCliMode,
    prompt: &str,
    use_stdin: bool,
    skip_permissions: bool,
    model: Option<&str>,
) -> Vec<String> {
    build_codex_args_with_permission_mode(mode, prompt, use_stdin, skip_permissions.into(), model)
}

fn build_codex_args_with_permission_mode(
    mode: &CodexCliMode,
    prompt: &str,
    use_stdin: bool,
    permission_mode: CodexPermissionMode,
    model: Option<&str>,
) -> Vec<String> {
    let mut args = vec!["exec".to_string()];
    // Apply overrides at the exec level so resume gets the same sandbox and reviewer.
    let overrides: &[&str] = match permission_mode {
        CodexPermissionMode::Never => &["approval_policy=never"],
        CodexPermissionMode::ApproveForMe => &[
            "approval_policy=on-request",
            "approvals_reviewer=auto_review",
            "sandbox_mode=workspace-write",
        ],
        _ => &[],
    };
    for setting in overrides {
        args.push("--config".into());
        args.push((*setting).into());
    }
    if let CodexCliMode::Resume { session_id, .. } = mode {
        args.push("resume".to_string());
        args.push(session_id.trim().to_string());
    }
    if let Some(m) = model.map(str::trim).filter(|s| !s.is_empty()) {
        args.push("--model".to_string());
        args.push(m.to_string());
    }
    if permission_mode == CodexPermissionMode::DangerouslyBypass {
        args.push("--dangerously-bypass-approvals-and-sandbox".to_string());
    }
    args.push("--skip-git-repo-check".to_string());
    args.push("--json".to_string());

    if use_stdin {
        args.push("-".to_string());
    } else {
        if prompt.starts_with('-') {
            args.push("--".to_string());
        }
        args.push(prompt.to_string());
    }
    args
}

/// Builds argv for `codex queue --thread <id> --message <prompt> --resume` fallback.
pub fn build_codex_queue_args(session_id: &str, prompt: &str) -> Vec<String> {
    vec![
        "queue".to_string(),
        "--thread".to_string(),
        session_id.trim().to_string(),
        "--message".to_string(),
        prompt.to_string(),
        "--resume".to_string(),
    ]
}

/// Returns `true` if `stderr` or `stdout` indicates an active writer / thread-store lock conflict.
pub fn is_codex_active_writer_conflict(stderr: &str, stdout: &str) -> bool {
    let matches_text = |text: &str| {
        let lower = text.to_ascii_lowercase();
        lower.contains("already has an active writer") || lower.contains("thread-store conflict")
    };
    matches_text(stderr) || matches_text(stdout)
}

/// Returns `true` when an error message indicates the target Codex rollout/thread does not exist.
pub fn is_codex_missing_thread_error(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    lower.contains("no rollout found for thread id") || lower.contains("thread not found")
}

/// Aggregated result returned after parsing a full `codex exec --json` stream.
#[derive(Debug, Clone)]
pub struct CodexStreamSummary {
    pub session_id: Option<String>,
    pub final_response: Option<String>,
    pub is_error: bool,
    pub error_message: Option<String>,
}

/// Incremental NDJSON parser for `codex exec --json` / `codex exec resume --json`.
#[derive(Debug)]
pub struct CodexStreamParser {
    peer_id: String,
    session_id: String,
    room_id: Option<String>,
    message_id: Option<String>,
    discovered_session_id: Option<String>,
    turn_started: bool,
    parsed_any_json: bool,
    emitted_any_delta: bool,
    emitted_len_by_key: HashMap<String, usize>,
    started_tools: HashSet<String>,
    finished_tools: HashSet<String>,
    text_chunks: Vec<String>,
    authoritative_result: Option<String>,
    is_error: bool,
    error_message: Option<String>,
}

impl CodexStreamParser {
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
            turn_started: false,
            parsed_any_json: false,
            emitted_any_delta: false,
            emitted_len_by_key: HashMap::new(),
            started_tools: HashSet::new(),
            finished_tools: HashSet::new(),
            text_chunks: Vec::new(),
            authoritative_result: None,
            is_error: false,
            error_message: None,
        }
    }

    /// Returns the discovered Codex `thread_id` / `session_id`, if emitted by the stream.
    pub fn discovered_session_id(&self) -> Option<&str> {
        self.discovered_session_id.as_deref()
    }

    pub fn parsed_any_json(&self) -> bool {
        self.parsed_any_json
    }

    pub fn emitted_any_delta(&self) -> bool {
        self.emitted_any_delta
    }

    /// Parses one NDJSON stdout line from `codex exec --json` and emits zero or more [`StreamDeltaPayload`]s.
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
            if let Some(err) = extract_error_text(&val) {
                if !is_nonfatal_codex_config_warning(&err) {
                    self.is_error = true;
                    self.error_message = Some(err);
                }
            } else {
                self.is_error = true;
            }
        }

        let ev_type = val.get("type").and_then(Value::as_str).unwrap_or("");
        self.turn_started |= matches!(
            ev_type,
            "turn.started" | "turn.completed" | "turn.failed" | "result"
        ) || ev_type.starts_with("item.")
            || val.get("item").is_some();
        if matches!(ev_type, "turn.failed" | "error") {
            let err = extract_error_text(&val).unwrap_or_else(|| "codex stream error".to_string());
            if is_nonfatal_codex_config_warning(&err) {
                return deltas;
            }
            self.is_error = true;
            self.error_message = Some(err.clone());
            let mut delta = self.make_delta(StreamDeltaKind::Status, err);
            delta.is_error = Some(true);
            deltas.push(delta);
            self.emitted_any_delta = true;
            return deltas;
        }

        if let Some(item) = val.get("item") {
            let item_type = item.get("type").and_then(Value::as_str).unwrap_or("");
            let item_id = item
                .get("id")
                .and_then(Value::as_str)
                .unwrap_or(item_type)
                .to_string();

            match item_type {
                "error" | "warning" => {
                    let msg = extract_item_text(item)
                        .or_else(|| extract_error_text(item))
                        .unwrap_or_default();
                    if is_nonfatal_codex_config_warning(&msg) {
                        return deltas;
                    }
                    if item_type == "error" && !msg.trim().is_empty() {
                        self.is_error = true;
                        self.error_message = Some(msg.clone());
                        let mut delta = self.make_delta(StreamDeltaKind::Status, msg);
                        delta.is_error = Some(true);
                        deltas.push(delta);
                    }
                }
                "reasoning" => {
                    if let Some(txt) = extract_item_text(item) {
                        let key = format!("codex-reason-{item_id}");
                        self.push_unseen_suffix(
                            &key,
                            StreamDeltaKind::Thinking,
                            &txt,
                            &mut deltas,
                        );
                    }
                }
                "agent_message" | "message" | "assistant_message" => {
                    if let Some(txt) = extract_item_text(item) {
                        let key = format!("codex-msg-{item_id}");
                        self.push_unseen_suffix(&key, StreamDeltaKind::Text, &txt, &mut deltas);
                        if ev_type == "item.completed" && !txt.trim().is_empty() {
                            self.text_chunks.push(txt);
                        }
                    }
                }
                "command_execution"
                | "mcp_tool_call"
                | "function_call"
                | "custom_tool_call"
                | "web_search_call" => {
                    let tool_name = item
                        .get("name")
                        .or_else(|| item.get("tool"))
                        .and_then(Value::as_str)
                        .unwrap_or(match item_type {
                            "command_execution" => "shell",
                            "web_search_call" => "web_search",
                            other => other,
                        })
                        .to_string();
                    let tool_input = item
                        .get("command")
                        .or_else(|| item.get("arguments"))
                        .or_else(|| item.get("input"))
                        .or_else(|| item.get("query"))
                        .map(extract_any_text)
                        .filter(|s| !s.trim().is_empty());

                    if self.started_tools.insert(item_id.clone()) {
                        let mut delta = self.make_delta(StreamDeltaKind::ToolCall, String::new());
                        delta.call_id = Some(item_id.clone());
                        delta.tool_name = Some(tool_name.clone());
                        delta.tool_input = tool_input;
                        deltas.push(delta);
                    }

                    let output = item
                        .get("aggregated_output")
                        .or_else(|| item.get("output"))
                        .or_else(|| item.get("result"))
                        .map(extract_any_text)
                        .filter(|s| !s.trim().is_empty());
                    let is_err = item
                        .get("exit_code")
                        .and_then(Value::as_i64)
                        .map(|c| c != 0)
                        .or_else(|| {
                            item.get("status")
                                .and_then(Value::as_str)
                                .map(|s| s.eq_ignore_ascii_case("failed") || s.eq_ignore_ascii_case("error"))
                        });

                    if (ev_type == "item.completed" || output.is_some())
                        && self.finished_tools.insert(item_id.clone())
                        && (output.is_some() || ev_type == "item.completed")
                    {
                        let mut delta = self.make_delta(StreamDeltaKind::ToolResult, String::new());
                        delta.call_id = Some(item_id);
                        delta.tool_name = Some(tool_name);
                        delta.tool_output = output.or_else(|| Some(String::new()));
                        delta.is_error = is_err;
                        deltas.push(delta);
                    }
                }
                _ => {}
            }
        } else if let Some(res) =
            extract_text_from_fields(&val, &["result", "response", "text", "output"])
        {
            if ev_type == "result" {
                self.authoritative_result = Some(res.clone());
            } else {
                self.text_chunks.push(res.clone());
            }
            deltas.push(self.make_delta(StreamDeltaKind::Text, res));
        }

        if !deltas.is_empty() {
            self.emitted_any_delta = true;
        }
        deltas
    }

    fn push_unseen_suffix(
        &mut self,
        key: &str,
        kind: StreamDeltaKind,
        full_text: &str,
        deltas: &mut Vec<StreamDeltaPayload>,
    ) {
        let prev = self.emitted_len_by_key.get(key).copied().unwrap_or(0);
        if full_text.len() > prev && full_text.is_char_boundary(prev) {
            let suffix = &full_text[prev..];
            if !suffix.is_empty() {
                self.emitted_len_by_key
                    .insert(key.to_owned(), full_text.len());
                deltas.push(self.make_delta(kind, suffix.to_owned()));
            }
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

    /// Consumes the parser and returns the final [`CodexStreamSummary`].
    pub fn finish(self) -> CodexStreamSummary {
        let final_response = self
            .authoritative_result
            .or_else(|| {
                if self.text_chunks.is_empty() {
                    None
                } else {
                    Some(self.text_chunks.join("\n"))
                }
            })
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());

        CodexStreamSummary {
            session_id: self.discovered_session_id,
            final_response,
            is_error: self.is_error,
            error_message: self.error_message,
        }
    }
}

/// Outcome returned by [`run_codex_cli`].
#[derive(Debug, Clone)]
pub struct CodexCliRunOutcome {
    pub session_id: Option<String>,
    pub reply_text: Option<String>,
    pub used_queue_fallback: bool,
}

/// Executes `codex exec` / `codex exec resume` as a subprocess, streaming parsed
/// [`StreamDeltaPayload`] events to `ui_tx` as they arrive and firing `on_session_discovered`
/// immediately when `thread_id` / `session_id` is observed in the NDJSON stream.
#[allow(clippy::too_many_arguments)]
pub async fn run_codex_cli(
    codex_bin: &Path,
    search_dirs: &[PathBuf],
    mode: &CodexCliMode,
    prompt: &str,
    peer_id: &str,
    initial_session_id: &str,
    room_id: Option<String>,
    message_id: Option<String>,
    ui_tx: Option<&broadcast::Sender<WsUiEvent>>,
    on_session_discovered: Option<&(dyn Fn(&str) + Send + Sync)>,
    timeout: Duration,
    skip_permissions: bool,
) -> Result<CodexCliRunOutcome> {
    run_codex_cli_tracked(
        codex_bin,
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
        skip_permissions.into(),
        None,
        &mut false,
    )
    .await
}

#[allow(clippy::too_many_arguments)]
pub(crate) async fn run_codex_cli_tracked(
    codex_bin: &Path,
    search_dirs: &[PathBuf],
    mode: &CodexCliMode,
    prompt: &str,
    peer_id: &str,
    initial_session_id: &str,
    room_id: Option<String>,
    message_id: Option<String>,
    ui_tx: Option<&broadcast::Sender<WsUiEvent>>,
    on_session_discovered: Option<&(dyn Fn(&str) + Send + Sync)>,
    timeout: Duration,
    permission_mode: CodexPermissionMode,
    model: Option<&str>,
    turn_started: &mut bool,
) -> Result<CodexCliRunOutcome> {
    let is_batch = is_windows_batch_file(codex_bin);
    let unwrapped = if is_batch {
        unwrap_windows_cmd_shim(codex_bin, search_dirs, cfg!(windows))
    } else {
        None
    };

    // On Windows, if a `.cmd`/`.bat` shim could not be unwrapped to `node.exe <js>` or `.exe`,
    // avoid BatBadBut (`\r`/`\n` rejection) by passing `-` and writing prompt to stdin.
    let use_stdin = cfg!(windows)
        && is_batch
        && unwrapped.is_none()
        && (prompt.contains('\n') || prompt.contains('\r'));

    let raw_args =
        build_codex_args_with_permission_mode(mode, prompt, use_stdin, permission_mode, model);
    let (program, spawn_args) = match unwrapped {
        Some((prog, mut prefix_args)) => {
            prefix_args.extend(raw_args);
            (prog, prefix_args)
        }
        None => (codex_bin.to_path_buf(), raw_args),
    };

    let mut cmd = Command::new(&program);
    cmd.args(&spawn_args)
        .stdin(if use_stdin {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .env("FLOCK_WORKER_PEER", "chatgpt")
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
            "failed to spawn codex CLI ({}): {e}",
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
        return Err(FlockError::Internal("codex stdout pipe unavailable".into()));
    };
    // Drain stderr concurrently (bounded to 256 KiB) so pipe buffers never deadlock.
    let stderr_task = spawn_bounded_stderr_drain(child.stderr.take());

    let mut parser = CodexStreamParser::new(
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
                *turn_started |= parser.turn_started;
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
                    "codex process wait error: {e}"
                )));
            }
            Err(_) => {
                terminate_process_tree(&mut child, group, None, Duration::ZERO).await;
                stderr_task.abort();
                let now = tokio::time::Instant::now();
                if now >= overall_deadline {
                    return Err(FlockError::Internal(format!(
                        "codex CLI timed out after {}s overall",
                        overall_cap.as_secs()
                    )));
                }
                return Err(FlockError::Internal(format!(
                    "codex CLI timed out after {}s without output",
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
                    "codex CLI timed out after {}s waiting for exit",
                    wait_budget.as_secs()
                ))
            } else {
                FlockError::Internal(format!("codex process wait error: {e}"))
            }
        })?;

    let stderr_text = finish_stderr(stderr_task).await;

    if !status.success() {
        if !*turn_started
            && is_codex_active_writer_conflict(&stderr_text, &raw_stdout)
            && let CodexCliMode::Resume { session_id, cwd } = mode
        {
            tracing::info!(
                peer = %peer_id,
                session_id = %session_id,
                "codex exec resume hit active writer lock; falling back to `codex queue --resume`"
            );
            *turn_started = true; // Never retry an ambiguous queue submission.
            return run_codex_queue_fallback(
                codex_bin,
                search_dirs,
                session_id,
                cwd.as_deref(),
                prompt,
            )
            .await;
        }

        let parsed_err = parser.error_message.clone();
        let detail = parsed_err
            .filter(|s| !s.trim().is_empty())
            .or_else(|| first_non_empty_excerpt(&stderr_text))
            .or_else(|| first_non_empty_excerpt(&raw_stdout))
            .unwrap_or_else(|| format!("exit status {status}"));
        return Err(FlockError::Internal(format!(
            "codex CLI failed: {detail}"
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
            .unwrap_or_else(|| "codex CLI reported stream error".to_string());
        return Err(FlockError::Internal(format!(
            "codex CLI failed: {detail}"
        )));
    }

    // Fallback when `codex` emits plain text instead of `--json` NDJSON (e.g., stub scripts).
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

    Ok(CodexCliRunOutcome {
        session_id: summary.session_id,
        reply_text: final_reply,
        used_queue_fallback: false,
    })
}

/// Maximum number of stderr bytes retained from a `codex` child process.
pub(crate) const STDERR_CAPTURE_LIMIT: usize = 256 * 1024;

/// Drains a child's stderr concurrently (retaining at most [`STDERR_CAPTURE_LIMIT`] bytes) so the
/// pipe buffer can never fill up and deadlock the child.
pub(crate) fn spawn_bounded_stderr_drain(
    stderr: Option<tokio::process::ChildStderr>,
) -> tokio::task::JoinHandle<String> {
    spawn_bounded_drain(stderr)
}

fn spawn_bounded_drain(
    pipe: Option<impl tokio::io::AsyncRead + Unpin + Send + 'static>,
) -> tokio::task::JoinHandle<String> {
    tokio::spawn(async move {
        let mut buf = Vec::new();
        if let Some(mut reader) = pipe {
            let mut chunk = [0u8; 4096];
            while let Ok(n) = reader.read(&mut chunk).await {
                if n == 0 {
                    break;
                }
                if buf.len() < STDERR_CAPTURE_LIMIT {
                    let remaining = STDERR_CAPTURE_LIMIT.saturating_sub(buf.len());
                    buf.extend_from_slice(&chunk[..n.min(remaining)]);
                }
            }
        }
        String::from_utf8_lossy(&buf).into_owned()
    })
}

/// `codex queue --thread <id> --message <prompt> --resume` fallback used when a resume target
/// already has an active writer (e.g. the ChatGPT Desktop app holds the thread open).
pub(crate) async fn run_codex_queue_fallback(
    codex_bin: &Path,
    search_dirs: &[PathBuf],
    session_id: &str,
    cwd: Option<&str>,
    prompt: &str,
) -> Result<CodexCliRunOutcome> {
    let raw_args = build_codex_queue_args(session_id, prompt);
    let (program, spawn_args) = if is_windows_batch_file(codex_bin) {
        if let Some((prog, mut prefix_args)) =
            unwrap_windows_cmd_shim(codex_bin, search_dirs, cfg!(windows))
        {
            prefix_args.extend(raw_args);
            (prog, prefix_args)
        } else {
            let sanitized = raw_args
                .into_iter()
                .map(|a| a.replace("\r\n", " ").replace(['\r', '\n'], " "))
                .collect();
            (codex_bin.to_path_buf(), sanitized)
        }
    } else {
        (codex_bin.to_path_buf(), raw_args)
    };

    let mut cmd = Command::new(&program);
    cmd.args(&spawn_args)
        .stdin(Stdio::null())
        .env("FLOCK_WORKER_PEER", "chatgpt")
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

    if let Some(dir) = cwd.map(str::trim).filter(|s| !s.is_empty()) {
        let p = Path::new(dir);
        if p.is_dir() {
            cmd.current_dir(p);
        }
    }

    // Keep ownership of the child across timeouts, even when a worker holds a pipe open.
    let mut child = cmd.spawn().map_err(|e| {
        FlockError::Internal(format!(
            "failed to spawn codex queue fallback ({}): {e}",
            program.display()
        ))
    })?;
    let group = ProcessGroupGuard::new(child.id());
    let stdout = spawn_bounded_drain(child.stdout.take());
    let stderr = spawn_bounded_drain(child.stderr.take());
    let status = wait_for_exit(&mut child, group, DEFAULT_CODEX_QUEUE_TIMEOUT)
        .await
        .map_err(|e| {
            stdout.abort();
            stderr.abort();
            if e.kind() == std::io::ErrorKind::TimedOut {
                FlockError::Internal("codex queue fallback timed out after 30s".into())
            } else {
                FlockError::Internal(format!("codex queue fallback wait error: {e}"))
            }
        })?;
    let (stdout_text, stderr_text) = tokio::join!(finish_stderr(stdout), finish_stderr(stderr));
    if !status.success() {
        let detail = first_non_empty_excerpt(&stderr_text)
            .or_else(|| first_non_empty_excerpt(&stdout_text))
            .unwrap_or_else(|| "no error output".to_string());
        let code = status.code().unwrap_or(-1);
        return Err(FlockError::Internal(format!(
            "codex queue fallback exited with code {code}: {detail}"
        )));
    }

    // Active writer consumes the queued prompt asynchronously and responds via `flock_send`.
    Ok(CodexCliRunOutcome {
        session_id: Some(session_id.to_string()),
        reply_text: None,
        used_queue_fallback: true,
    })
}

fn extract_session_id(val: &Value) -> Option<String> {
    val.get("thread_id")
        .or_else(|| val.get("threadId"))
        .or_else(|| val.get("session_id"))
        .or_else(|| val.get("sessionId"))
        .or_else(|| val.get("conversation_id"))
        .or_else(|| val.get("conversationId"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

fn extract_item_text(item: &Value) -> Option<String> {
    if let Some(s) = item
        .get("text")
        .or_else(|| item.get("delta"))
        .or_else(|| item.get("content"))
        .and_then(Value::as_str)
        && !s.is_empty()
    {
        return Some(s.to_string());
    }
    if let Some(arr) = item
        .get("content")
        .or_else(|| item.get("summary"))
        .and_then(Value::as_array)
    {
        let mut parts = Vec::new();
        for part in arr {
            if let Some(t) = part.get("text").and_then(Value::as_str)
                && !t.is_empty()
            {
                parts.push(t.to_string());
            } else if let Some(s) = part.as_str()
                && !s.is_empty()
            {
                parts.push(s.to_string());
            }
        }
        if !parts.is_empty() {
            return Some(parts.join("\n"));
        }
    }
    None
}

pub(crate) fn extract_any_text(val: &Value) -> String {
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
    val.get("message")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

pub(crate) fn is_nonfatal_codex_config_warning(msg: &str) -> bool {
    msg.trim_start().starts_with("Codex is ignoring ") || msg.contains("Codex is ignoring ")
}

pub(crate) fn first_non_empty_excerpt(text: &str) -> Option<String> {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return None;
    }
    let excerpt: String = trimmed.chars().take(400).collect();
    Some(excerpt)
}

// Grandchildren may retain a stderr descriptor after the CLI exits.
pub(crate) async fn finish_stderr(mut task: tokio::task::JoinHandle<String>) -> String {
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
    async fn terminating_group_reaps_child_and_stops_grandchild() {
        let dir = tempfile::tempdir().unwrap();
        for script in [
            "sleep 30 & echo $!; wait",
            "trap '' TERM; sleep 30 & echo $!; wait",
            "trap '' TERM; sleep 30 & echo $!; read -r line",
        ] {
            let mut cmd = Command::new("/bin/sh");
            cmd.args(["-c", script])
                .current_dir(dir.path())
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .kill_on_drop(true);
            configure_isolated_process_group(cmd.as_std_mut());
            let mut child = cmd.spawn().unwrap();
            let group = ProcessGroupGuard::new(child.id());
            let mut lines = BufReader::new(child.stdout.take().unwrap()).lines();
            let pid: u32 = lines.next_line().await.unwrap().unwrap().parse().unwrap();
            let stdin = script.contains("read").then(|| child.stdin.take().unwrap());
            terminate_process_tree(&mut child, group, stdin, Duration::from_millis(250)).await;
            assert!(child.id().is_none(), "child not reaped");
            assert_worker_gone(pid).await;
        }
    }

    #[tokio::test]
    async fn cancellation_kills_the_worker_group() {
        let dir = tempfile::tempdir().unwrap();
        let script = dir.path().join("cli");
        std::fs::write(&script, "#!/bin/sh\nsleep 12 & echo $! > worker\nwait\n").unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o700)).unwrap();
        let mode = CodexCliMode::New {
            cwd: Some(dir.path().display().to_string()),
        };
        let worker = dir.path().join("worker");
        {
            let run = run_codex_cli(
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
                Duration::from_secs(10),
                false,
            );
            let ready = async {
                while std::fs::read_to_string(&worker)
                    .unwrap_or_default()
                    .trim()
                    .is_empty()
                {
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
            };
            tokio::select! {
                _ = ready => (),
                result = run => panic!("unexpected exit: {result:?}"),
            }
        }
        let pid: u32 = std::fs::read_to_string(worker)
            .unwrap()
            .trim()
            .parse()
            .unwrap();
        assert_worker_gone(pid).await;
    }

    #[tokio::test]
    async fn timeout_terminates_the_worker_group() {
        let dir = tempfile::tempdir().unwrap();
        let script = dir.path().join("cli");
        std::fs::write(&script, "#!/bin/sh\nsleep 30 & echo $! > worker\nwait\n").unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o700)).unwrap();
        let mode = CodexCliMode::New {
            cwd: Some(dir.path().display().to_string()),
        };
        let err = run_codex_cli(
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
        )
        .await
        .unwrap_err();
        assert!(err.to_string().contains("timed out"), "{err}");
        let worker = std::fs::read_to_string(dir.path().join("worker")).unwrap();
        let pid: u32 = worker.trim().parse().unwrap();
        assert_worker_gone(pid).await;
    }

    async fn assert_worker_gone(pid: u32) {
        let gone = tokio::time::timeout(Duration::from_secs(2), async {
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
        .await;
        assert!(gone.is_ok(), "worker survived shutdown");
    }

    #[tokio::test]
    async fn queue_fallback_does_not_wait_for_inherited_pipes() {
        let dir = tempfile::tempdir().unwrap();
        let script = dir.path().join("cli");
        std::fs::write(&script, "#!/bin/sh\nsleep 5 &\necho queued\n").unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o700)).unwrap();
        let result = tokio::time::timeout(
            Duration::from_secs(3),
            run_codex_queue_fallback(&script, &[], "s", dir.path().to_str(), "hi"),
        )
        .await
        .expect("inherited pipes held queue open")
        .unwrap();
        assert!(result.used_queue_fallback);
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
        let mode = CodexCliMode::New { cwd: None };
        let outcome = tokio::time::timeout(
            Duration::from_secs(4),
            run_codex_cli(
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
            ),
        )
        .await
        .expect("stderr held dispatch open")
        .unwrap();
        assert_eq!(outcome.reply_text.as_deref(), Some("done"));
    }

    #[tokio::test]
    async fn exec_failure_after_start_cannot_queue_or_restart() {
        let dir = tempfile::tempdir().unwrap();
        let script = dir.path().join("cli");
        std::fs::write(
            &script,
            r#"#!/bin/sh
if [ "$1" = queue ]; then exit 0; fi
echo '{"type":"turn.started"}'
echo 'thread-store conflict: thread not found' >&2
exit 1
"#,
        )
        .unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o700)).unwrap();
        let mode = CodexCliMode::Resume {
            session_id: "s".into(),
            cwd: None,
        };
        let mut started = false;
        let result = run_codex_cli_tracked(
            &script,
            &[],
            &mode,
            "hi",
            "p",
            "s",
            None,
            None,
            None,
            None,
            Duration::from_secs(3),
            CodexPermissionMode::Default,
            None,
            &mut started,
        )
        .await;
        assert!(result.is_err() && started);
    }

    #[test]
    fn codex_args_model_override_preserves_default_and_injects_when_set() {
        for mode in [
            CodexCliMode::New { cwd: None },
            CodexCliMode::Resume {
                session_id: "s-1".into(),
                cwd: None,
            },
        ] {
            let base = build_codex_args(&mode, "hello", false, false);
            assert_eq!(
                build_codex_args_with_model(&mode, "hello", false, false, None),
                base
            );
            assert!(!base.iter().any(|a| a == "--model"));

            let with_m = build_codex_args_with_model(&mode, "hello", false, false, Some("my-model-1"));
            assert!(with_m.windows(2).any(|w| w == ["--model", "my-model-1"]));
        }
    }
}
