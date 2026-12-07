use flock_core::{FlockError, HarnessKind, Result, StreamDeltaKind};
use serde_json::Value;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::process::Command;

/// Default execution timeout for headless CLI invocations (5 minutes).
pub const DEFAULT_CLI_TIMEOUT: Duration = Duration::from_secs(300);

/// Returns `true` if the harness is a locally invocable CLI agent.
pub fn is_cli_harness(kind: HarnessKind) -> bool {
    matches!(
        kind,
        HarnessKind::ClaudeCode
            | HarnessKind::Codex
            | HarnessKind::OpenCode
            | HarnessKind::GeminiCli
    )
}

/// Maps a [`HarnessKind`] to its corresponding SessionGraph `source` identifier.
pub fn sessiongraph_source_for_harness(kind: HarnessKind) -> Option<&'static str> {
    match kind {
        HarnessKind::ClaudeCode => Some("claude"),
        HarnessKind::Codex => Some("codex"),
        HarnessKind::OpenCode => Some("opencode"),
        HarnessKind::GeminiCli => Some("gemini"),
        HarnessKind::DshDesktop => Some("dsh"),
        HarnessKind::Antigravity => Some("antigravity"),
        HarnessKind::Remote => None,
    }
}

/// Comma-separated Flock MCP tools allowed during headless Claude Code runs.
///
/// Zero-Interference Invariant: strictly grants Flock's own communication/discovery
/// tools (`mcp__flock__*`) plus read-only built-ins (`Read,Glob,Grep`), and never alters
/// model, provider, preset, permission-mode, or workspace edit/bash permissions.
pub const CLAUDE_FLOCK_MCP_ALLOWED_TOOLS: &str = "mcp__flock__flock_roster,mcp__flock__flock_list_sessions,mcp__flock__flock_sessiongraph,mcp__flock__flock_send,mcp__flock__flock_room_history,mcp__flock__flock_report_status";

/// Safe read-only built-in tools additionally allowed in headless Claude Code runs.
pub const CLAUDE_READONLY_BUILTIN_TOOLS: &str = "Read,Glob,Grep";

fn claude_headless_allowed_tools() -> String {
    format!("{CLAUDE_FLOCK_MCP_ALLOWED_TOOLS},{CLAUDE_READONLY_BUILTIN_TOOLS}")
}

/// Declarative template metadata for a CLI harness.
///
/// Zero-Interference Invariant: templates NEVER pass model, provider, API key,
/// or preset flags — each CLI uses its own user-configured defaults.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CliHarnessTemplate {
    pub kind: HarnessKind,
    pub binary_name: &'static str,
    pub binary_aliases: &'static [&'static str],
    pub sessiongraph_source: &'static str,
}

impl CliHarnessTemplate {
    pub fn for_harness(kind: HarnessKind) -> Option<Self> {
        match kind {
            HarnessKind::Antigravity => Some(Self {
                kind,
                binary_name: "agy",
                binary_aliases: &["agy"],
                sessiongraph_source: "antigravity",
            }),
            HarnessKind::ClaudeCode => Some(Self {
                kind,
                binary_name: "claude",
                binary_aliases: &["claude"],
                sessiongraph_source: "claude",
            }),
            HarnessKind::Codex => Some(Self {
                kind,
                binary_name: "codex",
                binary_aliases: &["codex"],
                sessiongraph_source: "codex",
            }),
            HarnessKind::OpenCode => Some(Self {
                kind,
                binary_name: "opencode",
                binary_aliases: &["opencode", "opencode-cli"],
                sessiongraph_source: "opencode",
            }),
            HarnessKind::GeminiCli => Some(Self {
                kind,
                binary_name: "gemini",
                binary_aliases: &["gemini"],
                sessiongraph_source: "gemini",
            }),
            _ => None,
        }
    }

    /// Builds argv for non-interactive headless execution without any shell interpolation.
    pub fn build_args(&self, mode: &CliInvocationMode, prompt: &str) -> Vec<String> {
        let mut args = Vec::new();
        match self.kind {
            HarnessKind::Antigravity => {
                // Headless `agy -p` fallback when Antigravity Desktop App is closed.
                // Zero-Interference: never pass --model, --settings, --mode, or --dangerously-skip-permissions.
                args.push("-p".to_string());
                if let Some(dir) = mode.cwd() {
                    args.push("--add-dir".to_string());
                    args.push(dir.to_string());
                }
                args.push("--output-format".to_string());
                args.push("stream-json".to_string());
                if let CliInvocationMode::Existing { session_id, .. } = mode {
                    args.push("--resume".to_string());
                    args.push(session_id.clone());
                }
                if prompt.starts_with('-') {
                    args.push("--".to_string());
                }
                args.push(prompt.to_string());
            }
            HarnessKind::ClaudeCode => {
                // Verified via `claude --help` and empirical Windows `claude -p` tests:
                // -p/--print (boolean), --allowedTools <tools...> and --add-dir <dir> (variadic,
                // so both MUST appear before --output-format and never right before <prompt>),
                // --output-format stream-json --verbose --include-partial-messages,
                // -n/--name <name>, --resume <id>.
                // Zero-Interference: never pass --permission-mode, --model, or Write/Edit/Bash.
                args.push("-p".to_string());
                args.push("--allowedTools".to_string());
                args.push(claude_headless_allowed_tools());
                if let Some(dir) = mode.cwd() {
                    args.push("--add-dir".to_string());
                    args.push(dir.to_string());
                }
                args.push("--output-format".to_string());
                args.push("stream-json".to_string());
                args.push("--verbose".to_string());
                args.push("--include-partial-messages".to_string());
                match mode {
                    CliInvocationMode::New { title, .. } => {
                        if let Some(t) = title.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                            args.push("--name".to_string());
                            args.push(t.to_string());
                        }
                    }
                    CliInvocationMode::Existing { session_id, .. } => {
                        args.push("--resume".to_string());
                        args.push(session_id.clone());
                    }
                }
                if prompt.starts_with('-') {
                    args.push("--".to_string());
                }
                args.push(prompt.to_string());
            }
            HarnessKind::Codex => {
                // OpenAI Codex CLI headless convention:
                // New:      codex exec --skip-git-repo-check --json <prompt>
                // Existing: codex exec resume <session_id> --skip-git-repo-check --json <prompt>
                args.push("exec".to_string());
                match mode {
                    CliInvocationMode::New { .. } => {
                        args.push("--skip-git-repo-check".to_string());
                        args.push("--json".to_string());
                    }
                    CliInvocationMode::Existing { session_id, .. } => {
                        args.push("resume".to_string());
                        args.push(session_id.clone());
                        args.push("--skip-git-repo-check".to_string());
                        args.push("--json".to_string());
                    }
                }
                if prompt.starts_with('-') {
                    args.push("--".to_string());
                }
                args.push(prompt.to_string());
            }
            HarnessKind::OpenCode => {
                // Verified via `opencode run --help`:
                // New:      opencode run --format json --thinking [--title <t>] [--dir <cwd>] <prompt>
                // Existing: opencode run --format json --thinking --session <id> [--dir <cwd>] <prompt>
                args.push("run".to_string());
                args.push("--format".to_string());
                args.push("json".to_string());
                args.push("--thinking".to_string());
                match mode {
                    CliInvocationMode::New { cwd, title } => {
                        if let Some(t) = title.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                            args.push("--title".to_string());
                            args.push(t.to_string());
                        }
                        if let Some(dir) = cwd.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                            args.push("--dir".to_string());
                            args.push(dir.to_string());
                        }
                    }
                    CliInvocationMode::Existing { session_id, cwd } => {
                        args.push("--session".to_string());
                        args.push(session_id.clone());
                        if let Some(dir) = cwd.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                            args.push("--dir".to_string());
                            args.push(dir.to_string());
                        }
                    }
                }
                if prompt.starts_with('-') {
                    args.push("--".to_string());
                }
                args.push(prompt.to_string());
            }
            HarnessKind::GeminiCli => {
                // Verified via `gemini --help`:
                // New:      gemini -p <prompt> --output-format stream-json
                // Existing: gemini --resume <id> -p <prompt> --output-format stream-json
                if let CliInvocationMode::Existing { session_id, .. } = mode {
                    args.push("--resume".to_string());
                    args.push(session_id.clone());
                }
                args.push("-p".to_string());
                args.push(prompt.to_string());
                args.push("--output-format".to_string());
                args.push("stream-json".to_string());
            }
            _ => {}
        }
        args
    }
}

/// Whether the CLI invocation starts a new session or resumes an existing one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CliInvocationMode {
    New {
        cwd: Option<String>,
        title: Option<String>,
    },
    Existing {
        session_id: String,
        cwd: Option<String>,
    },
}

impl CliInvocationMode {
    pub fn cwd(&self) -> Option<&str> {
        match self {
            Self::New { cwd, .. } | Self::Existing { cwd, .. } => {
                cwd.as_deref().map(str::trim).filter(|s| !s.is_empty())
            }
        }
    }

    pub fn title(&self) -> Option<&str> {
        match self {
            Self::New { title, .. } => title.as_deref().map(str::trim).filter(|s| !s.is_empty()),
            Self::Existing { .. } => None,
        }
    }
}

/// Parameters for a single headless CLI execution.
#[derive(Debug, Clone)]
pub struct CliRunRequest {
    pub peer_id: String,
    pub harness_kind: HarnessKind,
    pub mode: CliInvocationMode,
    pub prompt: String,
    pub timeout: Option<Duration>,
}

/// Parsed output from a completed CLI execution.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CliRunOutput {
    pub reply_text: String,
    pub session_id: Option<String>,
    pub exit_code: i32,
}

/// Real-time event emitted while reading a headless CLI's stdout line-by-line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CliStreamEvent {
    SessionDiscovered(String),
    Delta {
        kind: StreamDeltaKind,
        delta: String,
        call_id: Option<String>,
        tool_name: Option<String>,
        tool_input: Option<String>,
        tool_output: Option<String>,
        is_error: Option<bool>,
    },
}

/// RAII guard holding an active CLI session slot. Automatically releases on drop.
pub struct CliSessionBusyGuard {
    active_sessions: Arc<Mutex<HashSet<(String, String)>>>,
    key: (String, String),
}

impl Drop for CliSessionBusyGuard {
    fn drop(&mut self) {
        if let Ok(mut guard) = self.active_sessions.lock() {
            guard.remove(&self.key);
        }
    }
}

/// Universal headless CLI runner with binary resolution, timeout enforcement,
/// structured output parsing, and per-session busy state tracking.
pub struct CliRunner {
    binary_overrides: HashMap<HarnessKind, PathBuf>,
    search_system_path: bool,
    default_timeout: Duration,
    active_sessions: Arc<Mutex<HashSet<(String, String)>>>,
}

impl Default for CliRunner {
    fn default() -> Self {
        Self::new()
    }
}

impl CliRunner {
    /// Creates a production [`CliRunner`] resolving binaries from `PATH` and standard user/Homebrew paths.
    pub fn new() -> Self {
        Self {
            binary_overrides: HashMap::new(),
            search_system_path: true,
            default_timeout: DEFAULT_CLI_TIMEOUT,
            active_sessions: Arc::new(Mutex::new(HashSet::new())),
        }
    }

    /// Creates a [`CliRunner`] with explicit binary overrides (useful for deterministic tests).
    pub fn with_overrides(
        binary_overrides: HashMap<HarnessKind, PathBuf>,
        search_system_path: bool,
        default_timeout: Duration,
    ) -> Self {
        Self {
            binary_overrides,
            search_system_path,
            default_timeout,
            active_sessions: Arc::new(Mutex::new(HashSet::new())),
        }
    }

    pub fn default_timeout(&self) -> Duration {
        self.default_timeout
    }

    /// Resolves the executable path for `kind`, checking explicit overrides first,
    /// then `PATH`, `~/.local/bin`, `/usr/local/bin`, and `/opt/homebrew/bin`.
    pub fn resolve_binary(&self, kind: HarnessKind) -> Option<PathBuf> {
        let template = CliHarnessTemplate::for_harness(kind)?;
        if let Some(override_path) = self.binary_overrides.get(&kind) {
            return is_executable_file(override_path).then(|| override_path.clone());
        }
        if !self.search_system_path {
            return None;
        }
        template
            .binary_aliases
            .iter()
            .find_map(|alias| find_binary_in_search_paths(alias))
    }

    /// Returns `true` if a runnable binary exists for `kind`.
    pub fn is_available(&self, kind: HarnessKind) -> bool {
        self.resolve_binary(kind).is_some()
    }

    /// Attempts to mark `(peer_id, session_id)` as busy. Returns `None` if already busy.
    pub fn try_acquire_session(
        &self,
        peer_id: &str,
        session_id: &str,
    ) -> Option<CliSessionBusyGuard> {
        let key = (peer_id.to_string(), session_id.to_string());
        let mut guard = self.active_sessions.lock().ok()?;
        if !guard.insert(key.clone()) {
            return None;
        }
        Some(CliSessionBusyGuard {
            active_sessions: Arc::clone(&self.active_sessions),
            key,
        })
    }

    /// Returns `true` if `(peer_id, session_id)` currently has an in-flight CLI run.
    pub fn is_session_busy(&self, peer_id: &str, session_id: &str) -> bool {
        self.active_sessions
            .lock()
            .map(|guard| guard.contains(&(peer_id.to_string(), session_id.to_string())))
            .unwrap_or(false)
    }

    /// Returns all currently busy session IDs for `peer_id`.
    pub fn busy_sessions_for_peer(&self, peer_id: &str) -> HashSet<String> {
        self.active_sessions
            .lock()
            .map(|guard| {
                guard
                    .iter()
                    .filter(|(p, _)| p == peer_id)
                    .map(|(_, s)| s.clone())
                    .collect()
            })
            .unwrap_or_default()
    }

    /// Executes the target CLI non-interactively via `tokio::process::Command` (no shell).
    pub async fn run(&self, req: CliRunRequest) -> Result<CliRunOutput> {
        self.run_streaming(req, |_| {}).await
    }

    /// Executes the target CLI non-interactively and streams parsed thinking, tool-call,
    /// tool-result, and text events line-by-line as stdout arrives.
    pub async fn run_streaming<F>(&self, req: CliRunRequest, mut on_event: F) -> Result<CliRunOutput>
    where
        F: FnMut(CliStreamEvent) + Send,
    {
        let template = CliHarnessTemplate::for_harness(req.harness_kind).ok_or_else(|| {
            FlockError::InvalidRequest(format!(
                "harness '{}' does not support CLI runner execution",
                req.harness_kind
            ))
        })?;

        let binary = self.resolve_binary(req.harness_kind).ok_or_else(|| {
            FlockError::Internal(format!(
                "CLI binary '{}' for harness '{}' is not installed or not executable",
                template.binary_name, req.harness_kind
            ))
        })?;

        let args = template.build_args(&req.mode, &req.prompt);
        let search_dirs = if self.search_system_path {
            collect_cli_search_dirs()
        } else {
            Vec::new()
        };
        let spawn = prepare_cli_spawn(
            &binary,
            req.harness_kind,
            &req.mode,
            &req.prompt,
            args,
            &search_dirs,
            cfg!(windows),
        );
        let timeout = req.timeout.unwrap_or(self.default_timeout);

        let mut cmd = Command::new(&spawn.program);
        cmd.args(&spawn.args)
            .stdin(if spawn.stdin_payload.is_some() {
                Stdio::piped()
            } else {
                Stdio::null()
            })
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        #[cfg(windows)]
        {
            cmd.creation_flags(0x0800_0000);
        }

        if let Some(cwd) = req.mode.cwd() {
            let cwd_path = Path::new(cwd);
            if cwd_path.is_dir() {
                cmd.current_dir(cwd_path);
            } else {
                tracing::debug!(
                    peer = %req.peer_id,
                    cwd = %cwd,
                    "cli_runner: requested cwd does not exist on disk; inheriting process cwd"
                );
            }
        }

        tracing::info!(
            peer = %req.peer_id,
            harness = %req.harness_kind,
            binary = %binary.display(),
            program = %spawn.program.display(),
            uses_stdin = spawn.stdin_payload.is_some(),
            cwd = ?req.mode.cwd(),
            timeout_secs = timeout.as_secs(),
            "cli_runner: spawning headless CLI"
        );

        let mut child = cmd.spawn().map_err(|e| {
            FlockError::Internal(format!(
                "failed to spawn CLI '{}' ({}): {e}",
                template.binary_name,
                spawn.program.display()
            ))
        })?;

        if let Some(payload) = spawn.stdin_payload {
            if let Some(mut child_stdin) = child.stdin.take() {
                tokio::spawn(async move {
                    let _ = child_stdin.write_all(payload.as_bytes()).await;
                    let _ = child_stdin.flush().await;
                    drop(child_stdin);
                });
            }
        }

        let stdout = child.stdout.take().ok_or_else(|| {
            FlockError::Internal(format!(
                "failed to capture stdout for CLI '{}'",
                template.binary_name
            ))
        })?;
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
            String::from_utf8_lossy(&buf).to_string()
        });

        let mut parser = CliStreamParserState::new(req.harness_kind);
        let mut raw_stdout = String::new();

        let io_result = tokio::time::timeout(timeout, async {
            let mut lines = BufReader::new(stdout).lines();
            while let Some(line) = lines.next_line().await? {
                if !raw_stdout.is_empty() {
                    raw_stdout.push('\n');
                }
                raw_stdout.push_str(&line);
                parser.feed_line(&line, &mut on_event);
            }
            let status = child.wait().await?;
            Ok::<_, std::io::Error>(status)
        })
        .await;

        let status = match io_result {
            Ok(Ok(status)) => status,
            Ok(Err(e)) => {
                let _ = child.kill().await;
                stderr_task.abort();
                return Err(FlockError::Internal(format!(
                    "failed waiting for CLI '{}': {e}",
                    template.binary_name
                )));
            }
            Err(_) => {
                let _ = child.kill().await;
                stderr_task.abort();
                return Err(FlockError::Internal(format!(
                    "CLI '{}' timed out after {}s",
                    template.binary_name,
                    timeout.as_secs()
                )));
            }
        };

        let stderr_text = stderr_task.await.unwrap_or_default();
        let exit_code = status.code().unwrap_or(-1);

        if !status.success() {
            if req.harness_kind == HarnessKind::Codex
                && is_codex_active_writer_conflict(&stderr_text, &raw_stdout)
            {
                if let CliInvocationMode::Existing {
                    ref session_id,
                    ref cwd,
                } = req.mode
                {
                    tracing::info!(
                        peer = %req.peer_id,
                        session_id = %session_id,
                        "cli_runner: codex exec resume hit active writer lock; falling back to `codex queue --resume`"
                    );
                    return self
                        .run_codex_queue_fallback(
                            &binary,
                            &search_dirs,
                            &req.peer_id,
                            session_id,
                            cwd.as_deref(),
                            &req.prompt,
                        )
                        .await;
                }
            }

            let detail = first_non_empty_excerpt(&stderr_text)
                .or_else(|| first_non_empty_excerpt(&raw_stdout))
                .unwrap_or_else(|| "no error output".to_string());
            return Err(FlockError::Internal(format!(
                "CLI '{}' exited with code {exit_code}: {detail}",
                template.binary_name
            )));
        }

        // If raw stdout wasn't JSONL (e.g. single pretty JSON object or plain text),
        // fall back to `parse_cli_stdout` so single-document and plain-text outputs keep working.
        let parsed = if parser.parsed_any_json && serde_json::from_str::<Value>(raw_stdout.trim()).is_err() {
            parser.finish()?
        } else {
            let single = parse_cli_stdout(req.harness_kind, &raw_stdout)?;
            if !parser.emitted_any_delta && !single.reply_text.is_empty() {
                if let Some(ref sid) = single.session_id {
                    on_event(CliStreamEvent::SessionDiscovered(sid.clone()));
                }
                on_event(CliStreamEvent::Delta {
                    kind: StreamDeltaKind::Text,
                    delta: single.reply_text.clone(),
                    call_id: None,
                    tool_name: None,
                    tool_input: None,
                    tool_output: None,
                    is_error: None,
                });
            }
            single
        };

        Ok(CliRunOutput {
            reply_text: parsed.reply_text,
            session_id: parsed.session_id,
            exit_code,
        })
    }

    /// Falls back to `codex queue --thread <id> --message <prompt> --resume` when
    /// `codex exec resume` fails due to an active writer lock held by Codex Desktop.
    async fn run_codex_queue_fallback(
        &self,
        binary: &Path,
        search_dirs: &[PathBuf],
        peer_id: &str,
        session_id: &str,
        cwd: Option<&str>,
        prompt: &str,
    ) -> Result<CliRunOutput> {
        let raw_args = build_codex_queue_args(session_id, prompt);
        let (program, spawn_args) = if is_windows_batch_file(binary) {
            if let Some((prog, mut prefix_args)) =
                unwrap_windows_cmd_shim(binary, search_dirs, cfg!(windows))
            {
                prefix_args.extend(raw_args);
                (prog, prefix_args)
            } else {
                let sanitized = raw_args
                    .into_iter()
                    .map(|a| a.replace("\r\n", " ").replace(['\r', '\n'], " "))
                    .collect();
                (binary.to_path_buf(), sanitized)
            }
        } else {
            (binary.to_path_buf(), raw_args)
        };

        let mut cmd = Command::new(&program);
        cmd.args(&spawn_args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        #[cfg(windows)]
        {
            cmd.creation_flags(0x0800_0000);
        }

        if let Some(dir) = cwd.map(str::trim).filter(|s| !s.is_empty()) {
            let cwd_path = Path::new(dir);
            if cwd_path.is_dir() {
                cmd.current_dir(cwd_path);
            }
        }

        tracing::info!(
            peer = %peer_id,
            session_id = %session_id,
            program = %program.display(),
            cwd = ?cwd,
            "cli_runner: spawning `codex queue --resume` fallback"
        );

        let output = tokio::time::timeout(Duration::from_secs(30), cmd.output())
            .await
            .map_err(|_| {
                FlockError::Internal("codex queue fallback timed out after 30s".to_string())
            })?
            .map_err(|e| {
                FlockError::Internal(format!(
                    "failed to spawn codex queue fallback ({}): {e}",
                    program.display()
                ))
            })?;

        if !output.status.success() {
            let stderr_text = String::from_utf8_lossy(&output.stderr);
            let stdout_text = String::from_utf8_lossy(&output.stdout);
            let detail = first_non_empty_excerpt(&stderr_text)
                .or_else(|| first_non_empty_excerpt(&stdout_text))
                .unwrap_or_else(|| "no error output".to_string());
            let code = output.status.code().unwrap_or(-1);
            return Err(FlockError::Internal(format!(
                "codex queue fallback exited with code {code}: {detail}"
            )));
        }

        // The live Codex Desktop session consumes the queued message asynchronously and
        // responds through `flock_send`, so return empty `reply_text` here.
        Ok(CliRunOutput {
            reply_text: String::new(),
            session_id: Some(session_id.to_string()),
            exit_code: 0,
        })
    }
}

fn is_codex_active_writer_conflict(stderr: &str, stdout: &str) -> bool {
    let matches_text = |text: &str| {
        let lower = text.to_ascii_lowercase();
        lower.contains("already has an active writer") || lower.contains("thread-store conflict")
    };
    matches_text(stderr) || matches_text(stdout)
}

fn build_codex_queue_args(session_id: &str, prompt: &str) -> Vec<String> {
    vec![
        "queue".to_string(),
        "--thread".to_string(),
        session_id.to_string(),
        "--message".to_string(),
        prompt.to_string(),
        "--resume".to_string(),
    ]
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedCliStdout {
    pub reply_text: String,
    pub session_id: Option<String>,
}

struct CliStreamParserState {
    kind: HarnessKind,
    parsed_any_json: bool,
    emitted_any_delta: bool,
    session_id: Option<String>,
    authoritative_result: Option<String>,
    text_chunks: Vec<String>,
    streamed_text_buf: String,
    error_message: Option<String>,
    saw_partial_stream: bool,
    claude_blocks: HashMap<usize, (Option<String>, Option<String>)>,
    streamed_tool_starts: HashSet<String>,
    streamed_tool_inputs: HashSet<String>,
    emitted_len_by_key: HashMap<String, usize>,
    started_tools: HashSet<String>,
    finished_tools: HashSet<String>,
}

impl CliStreamParserState {
    fn new(kind: HarnessKind) -> Self {
        Self {
            kind,
            parsed_any_json: false,
            emitted_any_delta: false,
            session_id: None,
            authoritative_result: None,
            text_chunks: Vec::new(),
            streamed_text_buf: String::new(),
            error_message: None,
            saw_partial_stream: false,
            claude_blocks: HashMap::new(),
            streamed_tool_starts: HashSet::new(),
            streamed_tool_inputs: HashSet::new(),
            emitted_len_by_key: HashMap::new(),
            started_tools: HashSet::new(),
            finished_tools: HashSet::new(),
        }
    }

    fn emit_delta<F: FnMut(CliStreamEvent)>(
        &mut self,
        on_event: &mut F,
        kind: StreamDeltaKind,
        delta: String,
        call_id: Option<String>,
        tool_name: Option<String>,
        tool_input: Option<String>,
        tool_output: Option<String>,
        is_error: Option<bool>,
    ) {
        self.emitted_any_delta = true;
        on_event(CliStreamEvent::Delta {
            kind,
            delta,
            call_id,
            tool_name,
            tool_input,
            tool_output,
            is_error,
        });
    }

    fn emit_unseen_suffix<F: FnMut(CliStreamEvent)>(
        &mut self,
        on_event: &mut F,
        key: &str,
        kind: StreamDeltaKind,
        full_text: &str,
    ) {
        let prev = self.emitted_len_by_key.get(key).copied().unwrap_or(0);
        if full_text.len() > prev && full_text.is_char_boundary(prev) {
            let suffix = &full_text[prev..];
            if !suffix.is_empty() {
                self.emitted_len_by_key.insert(key.to_owned(), full_text.len());
                self.emit_delta(
                    on_event,
                    kind,
                    suffix.to_owned(),
                    None,
                    None,
                    None,
                    None,
                    None,
                );
            }
        }
    }

    fn feed_line<F: FnMut(CliStreamEvent)>(&mut self, raw_line: &str, on_event: &mut F) {
        let line = raw_line.trim();
        if line.is_empty() {
            return;
        }
        let Ok(val) = serde_json::from_str::<Value>(line) else {
            return;
        };
        self.parsed_any_json = true;

        if let Some(sid) = extract_session_id(&val) {
            if self.session_id.as_deref() != Some(sid.as_str()) {
                self.session_id = Some(sid.clone());
                on_event(CliStreamEvent::SessionDiscovered(sid));
            }
        }

        if val.get("is_error").and_then(Value::as_bool) == Some(true) {
            self.error_message = extract_error_text(&val);
        }

        match self.kind {
            HarnessKind::Antigravity | HarnessKind::ClaudeCode => self.feed_claude(&val, on_event),
            HarnessKind::Codex => self.feed_codex(&val, on_event),
            HarnessKind::OpenCode => self.feed_opencode(&val, on_event),
            HarnessKind::GeminiCli => self.feed_gemini(&val, on_event),
            _ => {
                if let Some(res) = extract_text_from_fields(&val, &["result", "response", "text"]) {
                    self.text_chunks.push(res.clone());
                    self.emit_delta(on_event, StreamDeltaKind::Text, res, None, None, None, None, None);
                }
            }
        }
    }

    fn feed_claude<F: FnMut(CliStreamEvent)>(&mut self, val: &Value, on_event: &mut F) {
        let ev_type = val.get("type").and_then(Value::as_str).unwrap_or("");
        if ev_type == "stream_event" {
            let Some(ev) = val.get("event") else {
                return;
            };
            self.saw_partial_stream = true;
            let inner_type = ev.get("type").and_then(Value::as_str).unwrap_or("");
            let index = ev.get("index").and_then(Value::as_u64).unwrap_or(0) as usize;
            match inner_type {
                "content_block_start" => {
                    if let Some(cb) = ev.get("content_block") {
                        if cb.get("type").and_then(Value::as_str) == Some("tool_use") {
                            let call_id = cb.get("id").and_then(Value::as_str).map(str::to_string);
                            let name = cb.get("name").and_then(Value::as_str).map(str::to_string);
                            self.claude_blocks
                                .insert(index, (call_id.clone(), name.clone()));
                            if let Some(ref cid) = call_id {
                                self.streamed_tool_starts.insert(cid.clone());
                            }
                            self.emit_delta(
                                on_event,
                                StreamDeltaKind::ToolCall,
                                String::new(),
                                call_id,
                                name,
                                None,
                                None,
                                None,
                            );
                        }
                    }
                }
                "content_block_delta" => {
                    if let Some(delta_obj) = ev.get("delta") {
                        match delta_obj.get("type").and_then(Value::as_str).unwrap_or("") {
                            "text_delta" => {
                                if let Some(t) = delta_obj.get("text").and_then(Value::as_str) {
                                    if !t.is_empty() {
                                        self.streamed_text_buf.push_str(t);
                                        self.emit_delta(
                                            on_event,
                                            StreamDeltaKind::Text,
                                            t.to_string(),
                                            None,
                                            None,
                                            None,
                                            None,
                                            None,
                                        );
                                    }
                                }
                            }
                            "thinking_delta" => {
                                if let Some(t) = delta_obj.get("thinking").and_then(Value::as_str) {
                                    if !t.is_empty() {
                                        self.emit_delta(
                                            on_event,
                                            StreamDeltaKind::Thinking,
                                            t.to_string(),
                                            None,
                                            None,
                                            None,
                                            None,
                                            None,
                                        );
                                    }
                                }
                            }
                            "input_json_delta" => {
                                if let Some(partial) =
                                    delta_obj.get("partial_json").and_then(Value::as_str)
                                {
                                    if !partial.is_empty() {
                                        let (call_id, tool_name) = self
                                            .claude_blocks
                                            .get(&index)
                                            .cloned()
                                            .unwrap_or((None, None));
                                        if let Some(ref cid) = call_id {
                                            self.streamed_tool_inputs.insert(cid.clone());
                                        }
                                        self.emit_delta(
                                            on_event,
                                            StreamDeltaKind::ToolCall,
                                            String::new(),
                                            call_id,
                                            tool_name,
                                            Some(partial.to_string()),
                                            None,
                                            None,
                                        );
                                    }
                                }
                            }
                            _ => {}
                        }
                    }
                }
                _ => {}
            }
            return;
        }

        if ev_type == "result" {
            if let Some(res) = extract_text_from_fields(val, &["result", "response", "text"]) {
                self.authoritative_result = Some(res);
            }
            return;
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
                            if !self.saw_partial_stream {
                                if let Some(t) = block
                                    .get("thinking")
                                    .or_else(|| block.get("text"))
                                    .and_then(Value::as_str)
                                {
                                    if !t.trim().is_empty() {
                                        self.emit_delta(
                                            on_event,
                                            StreamDeltaKind::Thinking,
                                            t.to_string(),
                                            None,
                                            None,
                                            None,
                                            None,
                                            None,
                                        );
                                    }
                                }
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
                                    self.emit_delta(
                                        on_event,
                                        StreamDeltaKind::ToolCall,
                                        String::new(),
                                        call_id,
                                        Some(name),
                                        input_str,
                                        None,
                                        None,
                                    );
                                }
                            }
                        }
                        "text" => {
                            if let Some(t) = block.get("text").and_then(Value::as_str) {
                                if !t.trim().is_empty() {
                                    self.text_chunks.push(t.to_string());
                                    if !self.saw_partial_stream {
                                        self.emit_delta(
                                            on_event,
                                            StreamDeltaKind::Text,
                                            t.to_string(),
                                            None,
                                            None,
                                            None,
                                            None,
                                            None,
                                        );
                                    }
                                }
                            }
                        }
                        _ => {}
                    }
                }
            }
            return;
        }

        if ev_type == "user" {
            if let Some(blocks) = val
                .get("message")
                .and_then(|m| m.get("content"))
                .and_then(Value::as_array)
            {
                for block in blocks {
                    if block.get("type").and_then(Value::as_str) == Some("tool_result") {
                        let call_id = block
                            .get("tool_use_id")
                            .and_then(Value::as_str)
                            .map(str::to_string);
                        let output = block
                            .get("content")
                            .map(extract_any_text)
                            .unwrap_or_default();
                        let is_error = block.get("is_error").and_then(Value::as_bool);
                        self.emit_delta(
                            on_event,
                            StreamDeltaKind::ToolResult,
                            String::new(),
                            call_id,
                            None,
                            None,
                            Some(output),
                            is_error,
                        );
                    }
                }
            }
            return;
        }

        if let Some(res) = extract_text_from_fields(val, &["result", "response"]) {
            self.authoritative_result = Some(res);
        }
    }

    fn feed_codex<F: FnMut(CliStreamEvent)>(&mut self, val: &Value, on_event: &mut F) {
        let ev_type = val.get("type").and_then(Value::as_str).unwrap_or("");
        if matches!(ev_type, "item.started" | "item.updated" | "item.completed") {
            let Some(item) = val.get("item") else {
                return;
            };
            let item_type = item.get("type").and_then(Value::as_str).unwrap_or("");
            let item_id = item
                .get("id")
                .or_else(|| item.get("call_id"))
                .and_then(Value::as_str)
                .unwrap_or(item_type)
                .to_string();

            match item_type {
                "reasoning" => {
                    let txt = extract_content_text(item)
                        .or_else(|| extract_text_from_fields(item, &["text", "summary"]))
                        .unwrap_or_else(|| extract_codex_summary_array(item));
                    if !txt.is_empty() {
                        let key = format!("reasoning:{item_id}");
                        self.emit_unseen_suffix(on_event, &key, StreamDeltaKind::Thinking, &txt);
                    }
                }
                "agent_message" | "message" | "assistant_message" => {
                    if let Some(txt) = extract_content_text(item)
                        .or_else(|| extract_text_from_fields(item, &["text", "output"]))
                    {
                        let key = format!("text:{item_id}");
                        self.emit_unseen_suffix(on_event, &key, StreamDeltaKind::Text, &txt);
                        if ev_type == "item.completed" {
                            self.text_chunks.push(txt);
                        }
                    }
                }
                "command_execution" | "mcp_tool_call" | "function_call" | "custom_tool_call"
                | "web_search_call" => {
                    let tool_name = item
                        .get("name")
                        .or_else(|| item.get("tool"))
                        .and_then(Value::as_str)
                        .unwrap_or(if item_type == "command_execution" {
                            "shell"
                        } else if item_type == "web_search_call" {
                            "web_search"
                        } else {
                            item_type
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
                        self.emit_delta(
                            on_event,
                            StreamDeltaKind::ToolCall,
                            String::new(),
                            Some(item_id.clone()),
                            Some(tool_name.clone()),
                            tool_input,
                            None,
                            None,
                        );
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
                        .or_else(|| item.get("status").and_then(Value::as_str).map(|s| s == "failed"));
                    if (ev_type == "item.completed" || output.is_some())
                        && self.finished_tools.insert(item_id.clone())
                    {
                        if output.is_some() || ev_type == "item.completed" {
                            self.emit_delta(
                                on_event,
                                StreamDeltaKind::ToolResult,
                                String::new(),
                                Some(item_id),
                                Some(tool_name),
                                None,
                                output.or_else(|| Some(String::new())),
                                is_err,
                            );
                        }
                    }
                }
                _ => {}
            }
        } else if let Some(res) =
            extract_text_from_fields(val, &["result", "response", "text", "output"])
        {
            self.text_chunks.push(res.clone());
            self.emit_delta(on_event, StreamDeltaKind::Text, res, None, None, None, None, None);
        }
    }

    fn feed_opencode<F: FnMut(CliStreamEvent)>(&mut self, val: &Value, on_event: &mut F) {
        let ev_type = val.get("type").and_then(Value::as_str).unwrap_or("");
        let part = val.get("part");
        let part_type = part
            .and_then(|p| p.get("type"))
            .and_then(Value::as_str)
            .unwrap_or("");

        if ev_type == "reasoning" || part_type == "reasoning" {
            if let Some(txt) = part
                .and_then(|p| extract_text_from_fields(p, &["text", "thinking", "delta"]))
                .or_else(|| extract_text_from_fields(val, &["text", "thinking", "delta"]))
            {
                self.emit_delta(
                    on_event,
                    StreamDeltaKind::Thinking,
                    txt,
                    None,
                    None,
                    None,
                    None,
                    None,
                );
            }
            return;
        }

        if matches!(ev_type, "tool_use" | "tool") || part_type == "tool" {
            let p = part.unwrap_or(val);
            let call_id = p
                .get("callID")
                .or_else(|| p.get("call_id"))
                .or_else(|| p.get("id"))
                .and_then(Value::as_str)
                .unwrap_or("opencode-tool")
                .to_string();
            let tool_name = p
                .get("tool")
                .or_else(|| p.get("name"))
                .and_then(Value::as_str)
                .unwrap_or("tool")
                .to_string();
            let state = p.get("state");
            let tool_input = state
                .and_then(|s| s.get("input"))
                .or_else(|| p.get("input"))
                .map(extract_any_text)
                .filter(|s| !s.trim().is_empty());
            if self.started_tools.insert(call_id.clone()) {
                self.emit_delta(
                    on_event,
                    StreamDeltaKind::ToolCall,
                    String::new(),
                    Some(call_id.clone()),
                    Some(tool_name.clone()),
                    tool_input,
                    None,
                    None,
                );
            }
            let status = state
                .and_then(|s| s.get("status"))
                .and_then(Value::as_str)
                .unwrap_or("");
            let output = state
                .and_then(|s| s.get("output").or_else(|| s.get("error")))
                .or_else(|| p.get("output"))
                .map(extract_any_text);
            let is_err = if status == "error" || state.and_then(|s| s.get("error")).is_some() {
                Some(true)
            } else if status == "completed" {
                Some(false)
            } else {
                None
            };
            if (matches!(status, "completed" | "error") || output.is_some())
                && self.finished_tools.insert(call_id.clone())
            {
                self.emit_delta(
                    on_event,
                    StreamDeltaKind::ToolResult,
                    String::new(),
                    Some(call_id),
                    Some(tool_name),
                    None,
                    output,
                    is_err,
                );
            }
            return;
        }

        if ev_type == "text" {
            if let Some(txt) = part
                .and_then(|p| extract_text_from_fields(p, &["text", "content"]))
                .or_else(|| extract_text_from_fields(val, &["text", "result", "response"]))
            {
                self.text_chunks.push(txt.clone());
                self.emit_delta(
                    on_event,
                    StreamDeltaKind::Text,
                    txt,
                    None,
                    None,
                    None,
                    None,
                    None,
                );
            }
        } else if let Some(res) = extract_text_from_fields(val, &["result", "response"]) {
            self.authoritative_result = Some(res);
        }
    }

    fn feed_gemini<F: FnMut(CliStreamEvent)>(&mut self, val: &Value, on_event: &mut F) {
        let ev_type = val.get("type").and_then(Value::as_str).unwrap_or("");
        match ev_type {
            "result" => {
                if let Some(res) = extract_text_from_fields(val, &["response", "result", "text"]) {
                    self.authoritative_result = Some(res);
                }
            }
            "thought" | "thinking" => {
                if let Some(t) = extract_text_from_fields(val, &["thought", "thinking", "content", "text"]) {
                    self.emit_delta(
                        on_event,
                        StreamDeltaKind::Thinking,
                        t,
                        None,
                        None,
                        None,
                        None,
                        None,
                    );
                }
            }
            "tool_use" => {
                let call_id = val
                    .get("tool_id")
                    .or_else(|| val.get("call_id"))
                    .or_else(|| val.get("id"))
                    .and_then(Value::as_str)
                    .map(str::to_string);
                let tool_name = val
                    .get("tool_name")
                    .or_else(|| val.get("name"))
                    .and_then(Value::as_str)
                    .unwrap_or("tool")
                    .to_string();
                let tool_input = val
                    .get("parameters")
                    .or_else(|| val.get("input"))
                    .or_else(|| val.get("args"))
                    .map(extract_any_text)
                    .filter(|s| !s.trim().is_empty());
                self.emit_delta(
                    on_event,
                    StreamDeltaKind::ToolCall,
                    String::new(),
                    call_id,
                    Some(tool_name),
                    tool_input,
                    None,
                    None,
                );
            }
            "tool_result" => {
                let call_id = val
                    .get("tool_id")
                    .or_else(|| val.get("call_id"))
                    .or_else(|| val.get("id"))
                    .and_then(Value::as_str)
                    .map(str::to_string);
                let output = val
                    .get("output")
                    .or_else(|| val.get("result"))
                    .or_else(|| val.get("error"))
                    .map(extract_any_text)
                    .unwrap_or_default();
                let is_err = val
                    .get("status")
                    .and_then(Value::as_str)
                    .map(|s| s == "error")
                    .or_else(|| val.get("is_error").and_then(Value::as_bool));
                self.emit_delta(
                    on_event,
                    StreamDeltaKind::ToolResult,
                    String::new(),
                    call_id,
                    val.get("tool_name").and_then(Value::as_str).map(str::to_string),
                    None,
                    Some(output),
                    is_err,
                );
            }
            "message" if val.get("role").and_then(Value::as_str) == Some("assistant") => {
                if let Some(thought) = extract_text_from_fields(val, &["thought", "thinking"]) {
                    self.emit_delta(
                        on_event,
                        StreamDeltaKind::Thinking,
                        thought,
                        None,
                        None,
                        None,
                        None,
                        None,
                    );
                }
                let is_delta = val.get("delta").and_then(Value::as_bool) == Some(true);
                let raw_txt = if is_delta {
                    val.get("content")
                        .or_else(|| val.get("text"))
                        .and_then(Value::as_str)
                        .map(str::to_string)
                } else {
                    extract_content_text(val)
                        .or_else(|| extract_text_from_fields(val, &["content", "text"]))
                };
                if let Some(txt) = raw_txt {
                    if !txt.is_empty() {
                        if is_delta {
                            self.streamed_text_buf.push_str(&txt);
                        } else {
                            self.text_chunks.push(txt.clone());
                        }
                        self.emit_delta(
                            on_event,
                            StreamDeltaKind::Text,
                            txt,
                            None,
                            None,
                            None,
                            None,
                            None,
                        );
                    }
                }
            }
            _ => {
                if let Some(res) = extract_text_from_fields(val, &["response", "result"]) {
                    self.authoritative_result = Some(res);
                }
            }
        }
    }

    fn finish(self) -> Result<ParsedCliStdout> {
        if let Some(err) = self.error_message {
            return Err(FlockError::Internal(format!("CLI reported error: {err}")));
        }

        let reply_text = self
            .authoritative_result
            .or_else(|| {
                if !self.text_chunks.is_empty() {
                    let joined = self
                        .text_chunks
                        .into_iter()
                        .map(|s| s.trim().to_string())
                        .filter(|s| !s.is_empty())
                        .collect::<Vec<_>>()
                        .join("\n");
                    (!joined.is_empty()).then_some(joined)
                } else if !self.streamed_text_buf.trim().is_empty() {
                    Some(self.streamed_text_buf.trim().to_string())
                } else {
                    None
                }
            })
            .unwrap_or_default();

        Ok(ParsedCliStdout {
            reply_text,
            session_id: self.session_id,
        })
    }
}

/// Parses structured JSON / JSONL (stream-json) output from CLI runners with safe plain-text fallback.
pub fn parse_cli_stdout(kind: HarnessKind, stdout: &str) -> Result<ParsedCliStdout> {
    let trimmed = stdout.trim();
    if trimmed.is_empty() {
        return Ok(ParsedCliStdout {
            reply_text: String::new(),
            session_id: None,
        });
    }

    // 1. Try parsing the entire output as a single JSON document (Claude `--output-format json`, Gemini `--output-format json`).
    if let Ok(val) = serde_json::from_str::<Value>(trimmed) {
        return parse_single_json_value(kind, &val, trimmed);
    }

    // 2. Try parsing as newline-delimited JSON events (Codex `exec --json`, OpenCode `run --format json`, Claude/Gemini `stream-json`).
    let mut parser = CliStreamParserState::new(kind);
    for raw_line in trimmed.lines() {
        parser.feed_line(raw_line, &mut |_| {});
    }

    if let Some(ref err) = parser.error_message {
        return Err(FlockError::Internal(format!("CLI reported error: {err}")));
    }

    if parser.parsed_any_json {
        return parser.finish();
    }

    // 3. Safe plain-text fallback
    Ok(ParsedCliStdout {
        reply_text: trimmed.to_string(),
        session_id: None,
    })
}

fn parse_single_json_value(
    _kind: HarnessKind,
    val: &Value,
    raw_fallback: &str,
) -> Result<ParsedCliStdout> {
    if val.get("is_error").and_then(Value::as_bool) == Some(true) {
        let err = extract_error_text(val).unwrap_or_else(|| "unknown CLI error".to_string());
        return Err(FlockError::Internal(format!("CLI reported error: {err}")));
    }

    let session_id = extract_session_id(val);
    let reply_text = extract_text_from_fields(val, &["result", "response", "text", "output"])
        .or_else(|| val.get("message").and_then(extract_content_text))
        .or_else(|| val.get("part").and_then(|p| extract_text_from_fields(p, &["text"])))
        .or_else(|| extract_content_text(val))
        .unwrap_or_else(|| {
            if let Some(s) = val.as_str() {
                s.to_string()
            } else {
                raw_fallback.to_string()
            }
        });

    Ok(ParsedCliStdout {
        reply_text: reply_text.trim().to_string(),
        session_id,
    })
}

fn extract_session_id(val: &Value) -> Option<String> {
    for key in [
        "session_id",
        "sessionId",
        "sessionID",
        "conversation_id",
        "conversationId",
        "thread_id",
        "threadId",
    ] {
        if let Some(s) = val
            .get(key)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            return Some(s.to_string());
        }
    }
    for container in ["part", "session", "metadata"] {
        if let Some(inner) = val.get(container) {
            for key in [
                "session_id",
                "sessionId",
                "sessionID",
                "conversation_id",
                "conversationId",
                "id",
                "thread_id",
            ] {
                if let Some(s) = inner
                    .get(key)
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    return Some(s.to_string());
                }
            }
        }
    }
    None
}

fn extract_text_from_fields(val: &Value, fields: &[&str]) -> Option<String> {
    for field in fields {
        if let Some(s) = val
            .get(*field)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            return Some(s.to_string());
        }
    }
    None
}

fn extract_content_text(val: &Value) -> Option<String> {
    match val.get("content") {
        Some(Value::String(s)) if !s.trim().is_empty() => Some(s.trim().to_string()),
        Some(Value::Array(blocks)) => {
            let parts: Vec<&str> = blocks
                .iter()
                .filter_map(|b| {
                    let btype = b.get("type").and_then(Value::as_str).unwrap_or("text");
                    if !matches!(btype, "text" | "output_text") {
                        return None;
                    }
                    b.get("text")
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                })
                .collect();
            (!parts.is_empty()).then(|| parts.join("\n"))
        }
        _ => None,
    }
}

fn extract_any_text(val: &Value) -> String {
    match val {
        Value::String(s) => s.clone(),
        Value::Array(items) => {
            let parts: Vec<String> = items
                .iter()
                .filter_map(|item| match item {
                    Value::String(s) if !s.is_empty() => Some(s.clone()),
                    Value::Object(_) => item
                        .get("text")
                        .and_then(Value::as_str)
                        .map(str::to_string),
                    _ => None,
                })
                .collect();
            if parts.is_empty() {
                serde_json::to_string(val).unwrap_or_default()
            } else {
                parts.join("\n")
            }
        }
        Value::Object(_) => serde_json::to_string(val).unwrap_or_default(),
        Value::Null => String::new(),
        other => other.to_string(),
    }
}

fn extract_codex_summary_array(item: &Value) -> String {
    let Some(arr) = item.get("summary").and_then(Value::as_array) else {
        return String::new();
    };
    arr.iter()
        .filter_map(|v| v.get("text").and_then(Value::as_str))
        .collect::<Vec<_>>()
        .join("\n")
}

fn extract_error_text(val: &Value) -> Option<String> {
    extract_text_from_fields(val, &["error", "result", "message"])
        .or_else(|| {
            val.get("error")
                .and_then(|e| extract_text_from_fields(e, &["message", "detail"]))
        })
}

fn first_non_empty_excerpt(text: &str) -> Option<String> {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return None;
    }
    let excerpt: String = trimmed.chars().take(400).collect();
    Some(excerpt)
}

fn collect_cli_search_dirs() -> Vec<PathBuf> {
    let mut candidates: Vec<PathBuf> = Vec::new();
    if let Some(path_var) = std::env::var_os("PATH") {
        candidates.extend(std::env::split_paths(&path_var));
    }
    let home = flock_core::paths::user_home_dir();
    candidates.extend(flock_core::paths::extra_cli_bin_dirs(&home));
    candidates
}

fn find_binary_in_search_paths(binary_name: &str) -> Option<PathBuf> {
    let candidates = collect_cli_search_dirs();
    find_binary_in_dirs(binary_name, &candidates, cfg!(windows))
}

pub(crate) fn resolve_stdio_command(command: &str, args: &[String]) -> (PathBuf, Vec<String>) {
    let resolved = find_binary_in_search_paths(command).unwrap_or_else(|| PathBuf::from(command));
    #[cfg(windows)]
    {
        if is_windows_batch_file(&resolved) {
            let candidates = collect_cli_search_dirs();
            if let Some((prog, new_args)) =
                unwrap_windows_cmd_shim(&resolved, args, &candidates, true)
            {
                return (prog, new_args);
            }
        }
    }
    (resolved, args.to_vec())
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct ResolvedCliSpawn {
    program: PathBuf,
    args: Vec<String>,
    stdin_payload: Option<String>,
}

fn is_windows_batch_file(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|ext| ext.eq_ignore_ascii_case("cmd") || ext.eq_ignore_ascii_case("bat"))
}

fn collect_cmd_tokens(content: &str) -> Vec<&str> {
    // Collect double-quoted tokens first, then whitespace tokens.
    let mut tokens = Vec::new();
    let mut rest = content;
    while let Some(start) = rest.find('"') {
        let after = &rest[start + 1..];
        if let Some(end) = after.find('"') {
            tokens.push(&after[..end]);
            rest = &after[end + 1..];
        } else {
            break;
        }
    }
    tokens.extend(content.split_whitespace());
    tokens
}

fn resolve_dp0_target(
    cmd_dir: &Path,
    tokens: &[&str],
    extensions: &[&str],
    skip_file_names: &[&str],
) -> Option<PathBuf> {
    for tok in tokens {
        let clean = tok.trim_matches('"').trim();
        let lower = clean.to_ascii_lowercase();
        if !extensions.iter().any(|ext| lower.ends_with(ext)) {
            continue;
        }
        let rel = if let Some(idx) = lower.find("%dp0%") {
            &clean[idx + 5..]
        } else if let Some(idx) = lower.find("%~dp0") {
            &clean[idx + 5..]
        } else {
            continue;
        };

        let mut candidate = cmd_dir.to_path_buf();
        for seg in rel.split(['\\', '/']) {
            match seg {
                "" | "." => {}
                ".." => {
                    candidate.pop();
                }
                other => candidate.push(other),
            }
        }
        if candidate.is_file() {
            let skipped = candidate
                .file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|name| {
                    skip_file_names
                        .iter()
                        .any(|skip| name.eq_ignore_ascii_case(skip))
                });
            if !skipped {
                return Some(candidate);
            }
        }
    }
    None
}

fn unwrap_node_cmd_shim_from_content(
    cmd_dir: &Path,
    content: &str,
    tokens: &[&str],
    search_dirs: &[PathBuf],
    windows_mode: bool,
) -> Option<(PathBuf, Vec<String>)> {
    if !content.to_ascii_lowercase().contains("node") {
        return None;
    }

    let script = resolve_dp0_target(cmd_dir, tokens, &[".js", ".mjs", ".cjs"], &[])?;
    let local_node = cmd_dir.join(if windows_mode { "node.exe" } else { "node" });
    let node_bin = if (windows_mode && local_node.is_file())
        || (!windows_mode && is_executable_file(&local_node))
    {
        local_node
    } else {
        find_binary_in_dirs("node", search_dirs, windows_mode)?
    };

    Some((node_bin, vec![script.to_string_lossy().into_owned()]))
}

#[cfg(test)]
fn unwrap_node_cmd_shim(
    cmd_path: &Path,
    search_dirs: &[PathBuf],
    windows_mode: bool,
) -> Option<(PathBuf, Vec<String>)> {
    let cmd_dir = cmd_path.parent()?;
    let bytes = std::fs::read(cmd_path).ok()?;
    let limit = bytes.len().min(32 * 1024);
    let content = String::from_utf8_lossy(&bytes[..limit]);
    let tokens = collect_cmd_tokens(&content);
    unwrap_node_cmd_shim_from_content(cmd_dir, &content, &tokens, search_dirs, windows_mode)
}

/// Unwrap a Windows `.cmd`/`.bat` shim directly to a native executable so BatBadBut
/// (`\r`/`\n` rejection in batch arguments) never blocks multiline prompts.
fn unwrap_windows_cmd_shim(
    cmd_path: &Path,
    search_dirs: &[PathBuf],
    windows_mode: bool,
) -> Option<(PathBuf, Vec<String>)> {
    let cmd_dir = cmd_path.parent()?;
    let bytes = std::fs::read(cmd_path).ok()?;
    let limit = bytes.len().min(32 * 1024);
    let content = String::from_utf8_lossy(&bytes[..limit]);
    let tokens = collect_cmd_tokens(&content);

    // Check Node (.js/.mjs/.cjs) shims first so `IF EXIST "%dp0%\node.exe"` never shadows the script.
    if let Some(unwrapped) =
        unwrap_node_cmd_shim_from_content(cmd_dir, &content, &tokens, search_dirs, windows_mode)
    {
        return Some(unwrapped);
    }

    // Native executable (.exe/.com) shims (e.g. npm Claude Code 2.x `"%dp0%\...\claude.exe" %*`).
    // Skip `node.exe`/`node.com` so a broken Node shim with a missing `.js` falls back to Defense 2.
    let exe = resolve_dp0_target(
        cmd_dir,
        &tokens,
        &[".exe", ".com"],
        &["node.exe", "node.com"],
    )?;
    Some((exe, Vec::new()))
}

fn prepare_cli_spawn(
    binary: &Path,
    kind: HarnessKind,
    mode: &CliInvocationMode,
    prompt: &str,
    args: Vec<String>,
    search_dirs: &[PathBuf],
    windows_mode: bool,
) -> ResolvedCliSpawn {
    if is_windows_batch_file(binary) {
        // Defense 1: Unwrap npm/pnpm/yarn `.cmd` shim directly to native `node.exe <script.js>`
        // or native `.exe`/`.com` binary so Windows BatBadBut (no `\r`/`\n` in batch args) never
        // blocks multiline prompts.
        if let Some((program, mut prefix_args)) =
            unwrap_windows_cmd_shim(binary, search_dirs, windows_mode)
        {
            prefix_args.extend(args);
            return ResolvedCliSpawn {
                program,
                args: prefix_args,
                stdin_payload: None,
            };
        }

        // Defense 2: For custom/non-Node `.cmd`/`.bat` files, move multiline prompts onto stdin
        // when the CLI supports stdin, or sanitize newlines out of argv.
        if args.iter().any(|a| a.contains('\n') || a.contains('\r')) {
            match kind {
                HarnessKind::Antigravity | HarnessKind::ClaudeCode => {
                    let mut stdin_args = CliHarnessTemplate::for_harness(kind)
                        .map(|t| t.build_args(mode, ""))
                        .unwrap_or(args);
                    // Remove trailing empty prompt (and `--` if only placed before prompt)
                    if stdin_args.last().is_some_and(|s| s.is_empty()) {
                        stdin_args.pop();
                        if stdin_args.last().is_some_and(|s| s == "--") {
                            stdin_args.pop();
                        }
                    }
                    return ResolvedCliSpawn {
                        program: binary.to_path_buf(),
                        args: stdin_args,
                        stdin_payload: Some(prompt.to_string()),
                    };
                }
                HarnessKind::GeminiCli => {
                    let stdin_args = CliHarnessTemplate::for_harness(kind)
                        .map(|t| t.build_args(mode, ""))
                        .unwrap_or(args);
                    return ResolvedCliSpawn {
                        program: binary.to_path_buf(),
                        args: stdin_args,
                        stdin_payload: Some(prompt.to_string()),
                    };
                }
                HarnessKind::Codex => {
                    let mut stdin_args = CliHarnessTemplate::for_harness(kind)
                        .map(|t| t.build_args(mode, "-"))
                        .unwrap_or(args);
                    if let Some(pos) = stdin_args.iter().position(|s| s == "--") {
                        if stdin_args.get(pos + 1).is_some_and(|s| s == "-") {
                            stdin_args.remove(pos);
                        }
                    }
                    return ResolvedCliSpawn {
                        program: binary.to_path_buf(),
                        args: stdin_args,
                        stdin_payload: Some(prompt.to_string()),
                    };
                }
                _ => {
                    let sanitized = args
                        .into_iter()
                        .map(|a| a.replace("\r\n", " ").replace(['\r', '\n'], " "))
                        .collect();
                    return ResolvedCliSpawn {
                        program: binary.to_path_buf(),
                        args: sanitized,
                        stdin_payload: None,
                    };
                }
            }
        }
    }

    ResolvedCliSpawn {
        program: binary.to_path_buf(),
        args,
        stdin_payload: None,
    }
}

fn find_binary_in_dirs(
    binary_name: &str,
    dirs: &[PathBuf],
    windows_mode: bool,
) -> Option<PathBuf> {
    let mut seen = HashSet::new();
    for dir in dirs {
        if !seen.insert(dir.clone()) {
            continue;
        }
        if windows_mode {
            for ext in [".exe", ".cmd", ".bat", ".com"] {
                let candidate = dir.join(format!("{binary_name}{ext}"));
                if candidate.is_file() {
                    return Some(candidate);
                }
            }
        } else {
            let full = dir.join(binary_name);
            if is_executable_file(&full) {
                return Some(full);
            }
        }
    }
    None
}

fn is_executable_file(path: &Path) -> bool {
    let Ok(meta) = std::fs::metadata(path) else {
        return false;
    };
    if !meta.is_file() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        meta.permissions().mode() & 0o111 != 0
    }
    #[cfg(not(unix))]
    {
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_claude_template_args_zero_interference() {
        let tpl = CliHarnessTemplate::for_harness(HarnessKind::ClaudeCode).unwrap();
        let expected_tools = claude_headless_allowed_tools();
        assert!(expected_tools.contains("Read,Glob,Grep"));
        assert!(!expected_tools.contains("Write"));
        assert!(!expected_tools.contains("Edit"));
        assert!(!expected_tools.contains("Bash"));

        let new_args = tpl.build_args(
            &CliInvocationMode::New {
                cwd: Some("/tmp/proj".into()),
                title: Some("Fix build".into()),
            },
            "hello world",
        );
        assert_eq!(
            new_args,
            vec![
                "-p",
                "--allowedTools",
                &expected_tools,
                "--add-dir",
                "/tmp/proj",
                "--output-format",
                "stream-json",
                "--verbose",
                "--include-partial-messages",
                "--name",
                "Fix build",
                "hello world"
            ]
        );

        let new_no_cwd_args = tpl.build_args(
            &CliInvocationMode::New {
                cwd: None,
                title: None,
            },
            "hello",
        );
        assert_eq!(
            new_no_cwd_args,
            vec![
                "-p",
                "--allowedTools",
                &expected_tools,
                "--output-format",
                "stream-json",
                "--verbose",
                "--include-partial-messages",
                "hello"
            ]
        );

        let resume_args = tpl.build_args(
            &CliInvocationMode::Existing {
                session_id: "sess-123".into(),
                cwd: Some("/tmp/proj".into()),
            },
            "-flag-like prompt",
        );
        assert_eq!(
            resume_args,
            vec![
                "-p",
                "--allowedTools",
                &expected_tools,
                "--add-dir",
                "/tmp/proj",
                "--output-format",
                "stream-json",
                "--verbose",
                "--include-partial-messages",
                "--resume",
                "sess-123",
                "--",
                "-flag-like prompt"
            ]
        );

        for args in [&new_args, &new_no_cwd_args, &resume_args] {
            assert!(!args.contains(&"--permission-mode".to_string()));
            assert!(!args.contains(&"--model".to_string()));
            assert!(!args.contains(&"--dangerously-skip-permissions".to_string()));
        }
    }

    #[test]
    fn test_codex_opencode_gemini_template_args() {
        let codex = CliHarnessTemplate::for_harness(HarnessKind::Codex).unwrap();
        assert_eq!(
            codex.build_args(
                &CliInvocationMode::New {
                    cwd: None,
                    title: None,
                },
                "check tests"
            ),
            vec!["exec", "--skip-git-repo-check", "--json", "check tests"]
        );
        assert_eq!(
            codex.build_args(
                &CliInvocationMode::Existing {
                    session_id: "019d2d03-6b7c-7f50-94f2-0df2a1c99a49".into(),
                    cwd: None,
                },
                "continue"
            ),
            vec![
                "exec",
                "resume",
                "019d2d03-6b7c-7f50-94f2-0df2a1c99a49",
                "--skip-git-repo-check",
                "--json",
                "continue"
            ]
        );

        let opencode = CliHarnessTemplate::for_harness(HarnessKind::OpenCode).unwrap();
        assert_eq!(
            opencode.build_args(
                &CliInvocationMode::Existing {
                    session_id: "ses_abc".into(),
                    cwd: Some("/repo".into()),
                },
                "status?"
            ),
            vec![
                "run",
                "--format",
                "json",
                "--thinking",
                "--session",
                "ses_abc",
                "--dir",
                "/repo",
                "status?"
            ]
        );

        let gemini = CliHarnessTemplate::for_harness(HarnessKind::GeminiCli).unwrap();
        assert_eq!(
            gemini.build_args(
                &CliInvocationMode::Existing {
                    session_id: "gem-1".into(),
                    cwd: None,
                },
                "summarize"
            ),
            vec!["--resume", "gem-1", "-p", "summarize", "--output-format", "stream-json"]
        );
    }

    #[tokio::test]
    #[cfg(unix)]
    async fn test_cli_runner_streams_thinking_tools_and_text_line_by_line() {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().unwrap();
        let script = dir.path().join("mock-claude-stream");
        std::fs::write(
            &script,
            r#"#!/bin/sh
printf '%s\n' '{"type":"system","subtype":"init","session_id":"claude-stream-1"}'
printf '%s\n' '{"type":"stream_event","event":{"type":"content_block_delta","index":0,"delta":{"type":"thinking_delta","thinking":"Analyzing "}}}'
printf '%s\n' '{"type":"stream_event","event":{"type":"content_block_start","index":1,"content_block":{"type":"tool_use","id":"tu-1","name":"Read"}}}'
printf '%s\n' '{"type":"stream_event","event":{"type":"content_block_delta","index":1,"delta":{"type":"input_json_delta","partial_json":"{\"path\":\"Cargo.toml\"}"}}}'
printf '%s\n' '{"type":"user","message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"tu-1","content":"name = \"flock\""}]}}'
printf '%s\n' '{"type":"stream_event","event":{"type":"content_block_delta","index":2,"delta":{"type":"text_delta","text":"Done checking."}}}'
printf '%s\n' '{"type":"result","is_error":false,"result":"Done checking.","session_id":"claude-stream-1"}'
"#,
        )
        .unwrap();
        let mut perms = std::fs::metadata(&script).unwrap().permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(&script, perms).unwrap();

        let mut overrides = HashMap::new();
        overrides.insert(HarnessKind::ClaudeCode, script);
        let runner = CliRunner::with_overrides(overrides, false, Duration::from_secs(5));

        let mut events = Vec::new();
        let out = runner
            .run_streaming(
                CliRunRequest {
                    peer_id: "claude".to_string(),
                    harness_kind: HarnessKind::ClaudeCode,
                    mode: CliInvocationMode::New {
                        cwd: None,
                        title: None,
                    },
                    prompt: "audit".to_string(),
                    timeout: None,
                },
                |ev| events.push(ev),
            )
            .await
            .unwrap();

        assert_eq!(out.reply_text, "Done checking.");
        assert_eq!(out.session_id.as_deref(), Some("claude-stream-1"));
        assert!(events.contains(&CliStreamEvent::SessionDiscovered("claude-stream-1".to_string())));
        assert!(events.iter().any(|e| matches!(
            e,
            CliStreamEvent::Delta { kind: StreamDeltaKind::Thinking, delta, .. } if delta == "Analyzing "
        )));
        assert!(events.iter().any(|e| matches!(
            e,
            CliStreamEvent::Delta { kind: StreamDeltaKind::ToolCall, tool_name: Some(n), tool_input: Some(i), .. } if n == "Read" && i.contains("Cargo.toml")
        )));
        assert!(events.iter().any(|e| matches!(
            e,
            CliStreamEvent::Delta { kind: StreamDeltaKind::ToolResult, tool_output: Some(o), .. } if o.contains("flock")
        )));
        assert!(events.iter().any(|e| matches!(
            e,
            CliStreamEvent::Delta { kind: StreamDeltaKind::Text, delta, .. } if delta == "Done checking."
        )));
    }

    #[test]
    fn test_parse_stdout_formats() {
        // Claude single JSON
        let claude = parse_cli_stdout(
            HarnessKind::ClaudeCode,
            r#"{"type":"result","is_error":false,"result":"All checks pass.","session_id":"c-uuid-1"}"#,
        )
        .unwrap();
        assert_eq!(claude.reply_text, "All checks pass.");
        assert_eq!(claude.session_id.as_deref(), Some("c-uuid-1"));

        // Codex JSONL
        let codex = parse_cli_stdout(
            HarnessKind::Codex,
            concat!(
                "{\"type\":\"thread.started\",\"thread_id\":\"codex-99\"}\n",
                "{\"type\":\"item.completed\",\"item\":{\"type\":\"agent_message\",\"text\":\"Fixed bug.\"}}\n"
            ),
        )
        .unwrap();
        assert_eq!(codex.reply_text, "Fixed bug.");
        assert_eq!(codex.session_id.as_deref(), Some("codex-99"));

        // OpenCode JSONL
        let opencode = parse_cli_stdout(
            HarnessKind::OpenCode,
            concat!(
                "{\"type\":\"step_start\",\"sessionID\":\"ses_007\"}\n",
                "{\"type\":\"text\",\"sessionID\":\"ses_007\",\"part\":{\"type\":\"text\",\"text\":\"Done!\"}}\n"
            ),
        )
        .unwrap();
        assert_eq!(opencode.reply_text, "Done!");
        assert_eq!(opencode.session_id.as_deref(), Some("ses_007"));

        // Gemini single JSON
        let gemini = parse_cli_stdout(
            HarnessKind::GeminiCli,
            r#"{"session_id":"gem-42","response":"Summary ready."}"#,
        )
        .unwrap();
        assert_eq!(gemini.reply_text, "Summary ready.");
        assert_eq!(gemini.session_id.as_deref(), Some("gem-42"));

        // Plain text fallback
        let plain = parse_cli_stdout(HarnessKind::ClaudeCode, "Plain reply line\n").unwrap();
        assert_eq!(plain.reply_text, "Plain reply line");
        assert_eq!(plain.session_id, None);
    }

    #[test]
    fn test_busy_guard_lifecycle() {
        let runner = CliRunner::with_overrides(HashMap::new(), false, Duration::from_secs(5));
        assert!(!runner.is_session_busy("claude", "s1"));
        {
            let _g = runner.try_acquire_session("claude", "s1").expect("first acquire");
            assert!(runner.is_session_busy("claude", "s1"));
            assert!(runner.try_acquire_session("claude", "s1").is_none());
        }
        assert!(!runner.is_session_busy("claude", "s1"));
        assert!(runner.try_acquire_session("claude", "s1").is_some());
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn test_cli_runner_enforces_timeout() {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().unwrap();
        let script = dir.path().join("hang-cli");
        std::fs::write(&script, "#!/bin/sh\nsleep 10\n").unwrap();
        let mut perms = std::fs::metadata(&script).unwrap().permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(&script, perms).unwrap();

        let mut overrides = HashMap::new();
        overrides.insert(HarnessKind::GeminiCli, script);
        let runner = CliRunner::with_overrides(overrides, false, Duration::from_millis(150));

        let err = runner
            .run(CliRunRequest {
                peer_id: "gemini".to_string(),
                harness_kind: HarnessKind::GeminiCli,
                mode: CliInvocationMode::New {
                    cwd: None,
                    title: None,
                },
                prompt: "slow prompt".to_string(),
                timeout: None,
            })
            .await
            .expect_err("expected timeout error");
        assert!(
            err.to_string().contains("timed out"),
            "unexpected error: {err}"
        );
    }

    #[test]
    fn test_find_binary_in_dirs_windows_extensions() {
        let tmp = tempfile::tempdir().unwrap();
        let npm_dir = tmp.path().join("npm");
        let bin_dir = tmp.path().join("bin");
        std::fs::create_dir_all(&npm_dir).unwrap();
        std::fs::create_dir_all(&bin_dir).unwrap();

        // Extensionless POSIX shim must be skipped in windows_mode in favor of .cmd
        std::fs::write(npm_dir.join("gemini"), "#!/bin/sh\n").unwrap();
        std::fs::write(npm_dir.join("gemini.cmd"), "@echo off\r\n").unwrap();
        assert_eq!(
            find_binary_in_dirs("gemini", &[npm_dir.clone()], true),
            Some(npm_dir.join("gemini.cmd"))
        );

        // .exe beats .cmd when both exist in the same directory
        std::fs::write(bin_dir.join("claude.cmd"), "@echo off\r\n").unwrap();
        std::fs::write(bin_dir.join("claude.exe"), "MZ").unwrap();
        assert_eq!(
            find_binary_in_dirs("claude", &[bin_dir.clone()], true),
            Some(bin_dir.join("claude.exe"))
        );

        // .bat fallback works when neither .exe nor .cmd exists
        std::fs::write(bin_dir.join("codex.bat"), "@echo off\r\n").unwrap();
        assert_eq!(
            find_binary_in_dirs("codex", &[bin_dir.clone()], true),
            Some(bin_dir.join("codex.bat"))
        );

        // Bare shim alone does NOT count as runnable in windows_mode
        std::fs::write(bin_dir.join("opencode"), "#!/bin/sh\n").unwrap();
        assert_eq!(find_binary_in_dirs("opencode", &[bin_dir], true), None);
    }

    #[cfg(unix)]
    #[test]
    fn test_find_binary_in_dirs_unix_executable_only() {
        use std::os::unix::fs::PermissionsExt;

        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("bin");
        std::fs::create_dir_all(&dir).unwrap();

        let non_exec = dir.join("codex");
        std::fs::write(&non_exec, "#!/bin/sh\n").unwrap();
        assert_eq!(find_binary_in_dirs("codex", &[dir.clone()], false), None);

        let exec = dir.join("claude");
        std::fs::write(&exec, "#!/bin/sh\n").unwrap();
        let mut perms = std::fs::metadata(&exec).unwrap().permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(&exec, perms).unwrap();
        assert_eq!(
            find_binary_in_dirs("claude", &[dir], false),
            Some(exec)
        );
    }

    #[test]
    fn test_unwrap_npm_claude_cmd_shim_resolves_node_and_cli_js() {
        let tmp = tempfile::tempdir().unwrap();
        let npm_dir = tmp.path().join("npm");
        let node_dir = tmp.path().join("nodejs");
        let cli_pkg = npm_dir
            .join("node_modules")
            .join("@anthropic-ai")
            .join("claude-code");
        std::fs::create_dir_all(&cli_pkg).unwrap();
        std::fs::create_dir_all(&node_dir).unwrap();

        let cli_js = cli_pkg.join("cli.js");
        std::fs::write(&cli_js, "console.log('claude');\n").unwrap();
        let node_exe = node_dir.join("node.exe");
        std::fs::write(&node_exe, "MZ").unwrap();

        let claude_cmd = npm_dir.join("claude.cmd");
        std::fs::write(
            &claude_cmd,
            "@ECHO off\r\nGOTO start\r\n:find_dp0\r\nSET dp0=%~dp0\r\nEXIT /b\r\n:start\r\nSETLOCAL\r\nCALL :find_dp0\r\nIF EXIST \"%dp0%\\node.exe\" (\r\n  SET \"_prog=%dp0%\\node.exe\"\r\n) ELSE (\r\n  SET \"_prog=node\"\r\n)\r\nendLocal & \"%_prog%\"  \"%dp0%\\node_modules\\@anthropic-ai\\claude-code\\cli.js\" %*\r\n",
        )
        .unwrap();

        let tpl = CliHarnessTemplate::for_harness(HarnessKind::ClaudeCode).unwrap();
        let prompt = "[Flock message from @dsh in room r1]\nPlease check build.";
        let args = tpl.build_args(
            &CliInvocationMode::New {
                cwd: None,
                title: Some("Check".into()),
            },
            prompt,
        );
        let spawn = prepare_cli_spawn(
            &claude_cmd,
            HarnessKind::ClaudeCode,
            &CliInvocationMode::New {
                cwd: None,
                title: Some("Check".into()),
            },
            prompt,
            args.clone(),
            &[node_dir],
            true,
        );

        assert_eq!(spawn.program, node_exe);
        assert_eq!(spawn.stdin_payload, None);
        assert_eq!(spawn.args[0], cli_js.to_string_lossy());
        assert_eq!(&spawn.args[1..], args.as_slice());
        assert!(spawn.args.last().unwrap().contains('\n'));
    }

    #[test]
    fn test_unwrap_pnpm_cmd_shim_with_tilde_dp0() {
        let tmp = tempfile::tempdir().unwrap();
        let pnpm_dir = tmp.path().join("pnpm");
        let pkg_dir = tmp.path().join("pkg");
        std::fs::create_dir_all(&pnpm_dir).unwrap();
        std::fs::create_dir_all(&pkg_dir).unwrap();

        let local_node = pnpm_dir.join("node.exe");
        std::fs::write(&local_node, "MZ").unwrap();
        let entry_mjs = pkg_dir.join("cli.mjs");
        std::fs::write(&entry_mjs, "export {};\n").unwrap();
        let shim = pnpm_dir.join("gemini.cmd");
        std::fs::write(
            &shim,
            "@IF EXIST \"%~dp0\\node.exe\" (\r\n  @\"%~dp0\\node.exe\" \"%~dp0\\..\\pkg\\cli.mjs\" %*\r\n)\r\n",
        )
        .unwrap();

        let unwrapped = unwrap_node_cmd_shim(&shim, &[], true).expect("pnpm shim unwrapped");
        assert_eq!(unwrapped.0, local_node);
        assert_eq!(unwrapped.1, vec![entry_mjs.to_string_lossy().into_owned()]);
    }

    #[test]
    fn test_unwrap_npm_claude_cmd_shim_resolves_native_exe() {
        let tmp = tempfile::tempdir().unwrap();
        let npm_dir = tmp.path().join("npm");
        let bin_dir = npm_dir
            .join("node_modules")
            .join("@anthropic-ai")
            .join("claude-code")
            .join("bin");
        std::fs::create_dir_all(&bin_dir).unwrap();

        let claude_exe = bin_dir.join("claude.exe");
        std::fs::write(&claude_exe, "MZ").unwrap();

        let claude_cmd = npm_dir.join("claude.cmd");
        std::fs::write(
            &claude_cmd,
            "@ECHO off\r\nGOTO start\r\n:find_dp0\r\nSET dp0=%~dp0\r\nEXIT /b\r\n:start\r\nSETLOCAL\r\nCALL :find_dp0\r\n\"%dp0%\\node_modules\\@anthropic-ai\\claude-code\\bin\\claude.exe\"   %*\r\n",
        )
        .unwrap();

        let tpl = CliHarnessTemplate::for_harness(HarnessKind::ClaudeCode).unwrap();
        let mode = CliInvocationMode::New {
            cwd: None,
            title: Some("Check".into()),
        };
        let prompt = "[Flock message from @dsh in room r1]\nPlease check build.";
        let args = tpl.build_args(&mode, prompt);
        let spawn = prepare_cli_spawn(
            &claude_cmd,
            HarnessKind::ClaudeCode,
            &mode,
            prompt,
            args.clone(),
            &[],
            true,
        );

        assert_eq!(spawn.program, claude_exe);
        assert_eq!(spawn.args, args);
        assert_eq!(spawn.stdin_payload, None);
        assert!(spawn.args.last().unwrap().contains('\n'));
    }

    #[test]
    fn test_unwrap_windows_cmd_shim_tilde_dp0_native_exe_and_com() {
        let tmp = tempfile::tempdir().unwrap();
        let root_dir = tmp.path().join("shim");
        let bin_dir = root_dir.join("bin");
        std::fs::create_dir_all(&bin_dir).unwrap();

        let tool_exe = bin_dir.join("tool.exe");
        std::fs::write(&tool_exe, "MZ").unwrap();
        let exe_shim = root_dir.join("tool.cmd");
        std::fs::write(&exe_shim, "@echo off\r\n\"%~dp0\\bin\\tool.exe\" %*\r\n").unwrap();

        assert_eq!(
            unwrap_windows_cmd_shim(&exe_shim, &[], true),
            Some((tool_exe, Vec::new()))
        );

        let helper_com = bin_dir.join("helper.COM");
        std::fs::write(&helper_com, "MZ").unwrap();
        let com_shim = root_dir.join("helper.cmd");
        std::fs::write(&com_shim, "@echo off\r\n%~dp0\\bin\\helper.COM %*\r\n").unwrap();

        assert_eq!(
            unwrap_windows_cmd_shim(&com_shim, &[], true),
            Some((helper_com, Vec::new()))
        );
    }

    #[test]
    fn test_unwrap_windows_cmd_shim_missing_exe_falls_back_to_defense_2() {
        let tmp = tempfile::tempdir().unwrap();
        let npm_dir = tmp.path().join("npm");
        std::fs::create_dir_all(&npm_dir).unwrap();

        let claude_cmd = npm_dir.join("claude.cmd");
        std::fs::write(
            &claude_cmd,
            "@ECHO off\r\n\"%dp0%\\node_modules\\@anthropic-ai\\claude-code\\bin\\claude.exe\"   %*\r\n",
        )
        .unwrap();

        let tpl = CliHarnessTemplate::for_harness(HarnessKind::ClaudeCode).unwrap();
        let mode = CliInvocationMode::New {
            cwd: None,
            title: None,
        };
        let prompt = "Line 1\nLine 2";
        let args = tpl.build_args(&mode, prompt);
        let spawn = prepare_cli_spawn(
            &claude_cmd,
            HarnessKind::ClaudeCode,
            &mode,
            prompt,
            args,
            &[],
            true,
        );

        assert_eq!(spawn.program, claude_cmd);
        assert_eq!(spawn.stdin_payload.as_deref(), Some(prompt));
        assert!(spawn.args.iter().all(|a| !a.contains('\n') && !a.contains('\r')));
    }

    #[test]
    fn test_batch_fallback_uses_stdin_for_claude_gemini_codex_when_not_node_shim() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("bin");
        std::fs::create_dir_all(&dir).unwrap();

        let custom_cmd = dir.join("custom.cmd");
        std::fs::write(&custom_cmd, "@echo off\r\nmytool.exe %*\r\n").unwrap();
        let prompt = "Line 1\nLine 2";

        for kind in [
            HarnessKind::ClaudeCode,
            HarnessKind::GeminiCli,
            HarnessKind::Codex,
        ] {
            let tpl = CliHarnessTemplate::for_harness(kind).unwrap();
            let mode = CliInvocationMode::New {
                cwd: None,
                title: None,
            };
            let args = tpl.build_args(&mode, prompt);
            let spawn = prepare_cli_spawn(&custom_cmd, kind, &mode, prompt, args, &[], true);
            assert_eq!(spawn.program, custom_cmd);
            assert_eq!(spawn.stdin_payload.as_deref(), Some(prompt));
            assert!(
                spawn.args.iter().all(|a| !a.contains('\n') && !a.contains('\r')),
                "batch argv for {kind} must not contain newlines: {:?}",
                spawn.args
            );
        }
    }

    #[test]
    fn test_opencode_cli_alias_resolution() {
        let tmp = tempfile::tempdir().unwrap();
        let res_dir = tmp.path().join("OpenCode").join("resources");
        std::fs::create_dir_all(&res_dir).unwrap();
        let exe = res_dir.join("opencode-cli.exe");
        std::fs::write(&exe, "MZ").unwrap();

        let tpl = CliHarnessTemplate::for_harness(HarnessKind::OpenCode).unwrap();
        let found = tpl
            .binary_aliases
            .iter()
            .find_map(|alias| find_binary_in_dirs(alias, &[res_dir.clone()], true));
        assert_eq!(found, Some(exe));
    }

    #[test]
    fn test_is_codex_active_writer_conflict_detection() {
        assert!(is_codex_active_writer_conflict(
            "ERROR: thread-store conflict: thread 01a2 already has an active writer (code -32600)",
            ""
        ));
        assert!(is_codex_active_writer_conflict(
            "",
            "Thread 01a2 already has an active writer"
        ));
        assert!(!is_codex_active_writer_conflict(
            "Not inside a trusted directory",
            ""
        ));
    }

    #[tokio::test]
    async fn test_codex_exec_resume_falls_back_to_codex_queue_on_active_writer_conflict() {
        let tmp = tempfile::tempdir().unwrap();
        let queue_log = tmp.path().join("queue_args.txt");

        #[cfg(windows)]
        let script_path = {
            let p = tmp.path().join("mock-codex.cmd");
            let content = format!(
                "@echo off\r\nif \"%~1\"==\"queue\" (\r\n  echo %* > \"{}\"\r\n  echo Queued message mock for thread %~3.\r\n  exit /b 0\r\n)\r\necho thread-store conflict: thread ses-live already has an active writer 1>&2\r\nexit /b 1\r\n",
                queue_log.display()
            );
            std::fs::write(&p, content).unwrap();
            p
        };

        #[cfg(not(windows))]
        let script_path = {
            use std::os::unix::fs::PermissionsExt;
            let p = tmp.path().join("mock-codex.sh");
            let content = format!(
                "#!/bin/sh\nif [ \"$1\" = \"queue\" ]; then\n  printf '%s\\n' \"$*\" > \"{}\"\n  echo \"Queued message mock for thread $3.\"\n  exit 0\nfi\necho \"thread-store conflict: thread ses-live already has an active writer\" >&2\nexit 1\n",
                queue_log.display()
            );
            std::fs::write(&p, content).unwrap();
            std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
            p
        };

        let mut overrides = HashMap::new();
        overrides.insert(HarnessKind::Codex, script_path);
        let runner = CliRunner::with_overrides(overrides, false, Duration::from_secs(10));

        let out = runner
            .run(CliRunRequest {
                peer_id: "codex".to_string(),
                harness_kind: HarnessKind::Codex,
                mode: CliInvocationMode::Existing {
                    session_id: "ses-live".to_string(),
                    cwd: None,
                },
                prompt: "Flock hello".to_string(),
                timeout: Some(Duration::from_secs(10)),
            })
            .await
            .expect("active writer lock should fall back to codex queue");

        assert_eq!(out.reply_text, "");
        assert_eq!(out.session_id.as_deref(), Some("ses-live"));
        assert_eq!(out.exit_code, 0);

        let logged = std::fs::read_to_string(&queue_log).expect("queue fallback should run");
        assert!(logged.contains("queue"), "logged: {logged}");
        assert!(logged.contains("--thread"), "logged: {logged}");
        assert!(logged.contains("ses-live"), "logged: {logged}");
        assert!(logged.contains("--message"), "logged: {logged}");
        assert!(logged.contains("Flock hello"), "logged: {logged}");
        assert!(logged.contains("--resume"), "logged: {logged}");
    }

    #[test]
    fn test_antigravity_cli_template_args_zero_interference() {
        let tpl = CliHarnessTemplate::for_harness(HarnessKind::Antigravity).unwrap();
        assert_eq!(tpl.binary_name, "agy");

        let new_args = tpl.build_args(
            &CliInvocationMode::New {
                cwd: Some("/Users/admin/www/flock".to_string()),
                title: None,
            },
            "hello agy",
        );
        assert_eq!(
            new_args,
            vec![
                "-p",
                "--add-dir",
                "/Users/admin/www/flock",
                "--output-format",
                "stream-json",
                "hello agy",
            ]
        );
        assert!(!new_args.iter().any(|a| a.contains("model") || a.contains("settings")));

        let resume_args = tpl.build_args(
            &CliInvocationMode::Existing {
                session_id: "conv-123".to_string(),
                cwd: None,
            },
            "-prompt",
        );
        assert_eq!(
            resume_args,
            vec![
                "-p",
                "--output-format",
                "stream-json",
                "--resume",
                "conv-123",
                "--",
                "-prompt",
            ]
        );
    }
}
