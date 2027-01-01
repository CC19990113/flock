//! [`CodexRuntimeAdapter`] implementing [`flock_core::HarnessRuntimeAdapter`].
//!
//! Features:
//! - CLI-native (`supports_cli: true`, `supports_gui: false`, `supports_live_stream: true`);
//!   respects `DispatchPreference::AppOnly` by reporting offline / deferring cleanly.
//! - Merges `FlockStore` sessions with fast local Codex rollout & `session_index.jsonl` metadata.
//! - New room sessions when permitted, with workspace matching for reuse-only peers.
//! - Cancel-safe RAII [`BusySessionGuard`] tracking in-flight dispatches and restoring `RunState::Idle`
//!   even on error or future cancellation/drop.
//! - Anti-echo (`sentViaFlockSend` tracking via both `on_outbound_message` and `FlockStore` room history)
//!   to suppress duplicate stdout `direct_reply` when `flock_send` already posted during the turn.

use crate::app_server::{
    CodexAppServerError, CodexAppServerRequest, DEFAULT_APP_SERVER_HANDSHAKE_TIMEOUT,
    ElicitationHandler, InteractiveApprovalCallback, PolicyElicitationHandler,
    run_codex_app_server_with_title,
};
use crate::cli_stream::{
    CodexCliMode, CodexCliRunOutcome, DEFAULT_CODEX_CLI_TIMEOUT, is_codex_missing_thread_error,
    run_codex_cli_tracked, run_codex_queue_fallback,
};
use crate::layout::{CHATGPT_PEER_ID, CodexLayout, normalize_workspace_key};
use crate::session_log::{codex_fallback_id, parse_codex_log_file, read_codex_titles};
use crate::sessiongraph::{locate_codex_session_log, scan_codex_sessions};
use async_trait::async_trait;
use flock_core::{
    AdapterCapabilities, AdapterDispatchOutcome, AdapterDispatchRequest, AdapterRoutingContext,
    ChatMessage, CodexPermissionMode, DispatchPreference, FlockError, HarnessKind,
    HarnessRuntimeAdapter, PeerProfile, Result, RunState, SessionFilter, SessionRef,
    SessionStrategy, WsUiEvent, now_unix_ms, now_unix_secs,
};
use flock_store::FlockStore;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex as StdMutex};
use std::time::Duration;
use tokio::sync::{Notify, Semaphore, broadcast};

/// Maximum simultaneous app-server handshakes unless overridden by the environment.
pub const DEFAULT_CODEX_MAX_CONCURRENT_STARTS: usize = 4;
/// Maximum simultaneous Codex turns across all transports by default.
pub const DEFAULT_CODEX_MAX_CONCURRENT: usize = 30;
const MAX_CONCURRENT_STARTS: usize = 32;
const MAX_CONCURRENT_TURNS: usize = 64;

fn parse_clamped_u64(raw: Option<&str>, default: u64, min: u64, max: u64) -> u64 {
    raw.and_then(|s| s.trim().parse::<u64>().ok())
        .map_or(default, |n| n.clamp(min, max))
}

fn resolve_handshake_timeout(default: Duration) -> Duration {
    let raw = std::env::var("FLOCK_CODEX_HANDSHAKE_TIMEOUT_SECS").ok();
    Duration::from_secs(parse_clamped_u64(raw.as_deref(), default.as_secs(), 5, 300))
}

fn semaphore_from_env(name: &str, default: usize, max: usize) -> Arc<Semaphore> {
    let raw = std::env::var(name).ok();
    let permits = parse_clamped_u64(raw.as_deref(), default as u64, 1, max as u64);
    Arc::new(Semaphore::new(permits as usize))
}

/// Cancel-safe RAII guard holding active `(peer_id, session_key)` busy slot(s) (both the
/// initial dispatch key and any mid-flight discovered `thread_id`) and restoring `RunState::Idle`
/// when dropped (including on cancellation or error).
pub struct BusySessionGuard {
    active_sessions: Arc<StdMutex<HashSet<(String, String)>>>,
    key: (String, String),
    peer_id: String,
    workspace_path: Option<String>,
    // Only slots successfully reserved by this guard are released on drop.
    owned: StdMutex<Vec<String>>,
    store: Option<FlockStore>,
    ui_tx: Option<broadcast::Sender<WsUiEvent>>,
    queue_notify: Option<Arc<Notify>>,
}

tokio::task_local! {
    /// The Hub scopes this callback to one dispatch attempt, independent of UI listeners.
    pub static SESSION_DISCOVERED: Arc<dyn Fn(&str) + Send + Sync>;
}

impl BusySessionGuard {
    fn set_actual_session_id(&self, sid: &str) -> bool {
        self.claim_session_id(sid, |_| {})
    }

    fn claim_session_id(&self, sid: &str, on_claim: impl FnOnce(&str)) -> bool {
        let sid = sid.trim();
        if sid.is_empty() {
            return false;
        }
        let mut owned = self.owned.lock().unwrap_or_else(|e| e.into_inner());
        if owned.iter().any(|id| id == sid) {
            return true;
        }
        if sid != self.key.1
            && !self
                .active_sessions
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .insert((self.peer_id.clone(), sid.to_owned()))
        {
            return false;
        }
        owned.push(sid.to_owned());
        drop(owned);
        on_claim(sid);
        emit_session_state_with(
            self.store.as_ref(),
            self.ui_tx.as_ref(),
            &self.peer_id,
            sid,
            self.workspace_path.as_deref(),
            RunState::Busy,
        );
        true
    }
}

impl CodexRuntimeAdapter {
    fn try_acquire_busy_guard(
        &self,
        peer_id: &str,
        session_key: &str,
        workspace_path: Option<String>,
        is_new_placeholder: bool,
    ) -> Option<BusySessionGuard> {
        let key = (peer_id.to_string(), session_key.to_string());
        {
            let mut set = self
                .active_sessions
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            if !set.insert(key.clone()) {
                return None;
            }
        }
        Some(BusySessionGuard {
            active_sessions: Arc::clone(&self.active_sessions),
            key,
            peer_id: peer_id.to_string(),
            workspace_path,
            owned: StdMutex::new(if is_new_placeholder {
                Vec::new()
            } else {
                vec![session_key.to_owned()]
            }),
            store: self.store.clone(),
            ui_tx: self.ui_tx.clone(),
            queue_notify: self.queue_notify.clone(),
        })
    }
}

impl Drop for BusySessionGuard {
    fn drop(&mut self) {
        let owned = self.owned.get_mut().unwrap_or_else(|e| e.into_inner());
        // Keep slots reserved until the final Idle has been published.
        for sid in owned.iter() {
            emit_session_state_with(
                self.store.as_ref(),
                self.ui_tx.as_ref(),
                &self.peer_id,
                sid,
                self.workspace_path.as_deref(),
                RunState::Idle,
            );
        }
        {
            let mut set = self
                .active_sessions
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            set.remove(&self.key);
            for sid in owned.drain(..) {
                set.remove(&(self.peer_id.clone(), sid));
            }
        }

        if let Some(ref notify) = self.queue_notify {
            notify.notify_one();
        }
    }
}

/// Transport used by [`CodexRuntimeAdapter`] to drive a headless Codex turn.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CodexTransportMode {
    /// Bidirectional `codex app-server` (answers Computer Use elicitations); transparently falls
    /// back to `codex exec --json` when the binary does not speak the app-server protocol.
    #[default]
    AppServerFirst,
    /// `codex app-server` only (no `codex exec` fallback).
    AppServerOnly,
    /// Legacy one-way `codex exec --json` only.
    ExecOnly,
}

/// Builds the elicitation policy for a dispatch to `peer`. When unset, the adapter applies
/// [`PolicyElicitationHandler`] with `peer.permissions.elicitation_policy`.
pub type ElicitationHandlerFactory =
    Arc<dyn Fn(&PeerProfile) -> Arc<dyn ElicitationHandler> + Send + Sync>;

type SessionFileCache = StdMutex<HashMap<PathBuf, (i64, i64, SessionRef)>>;
type TitlesCache = StdMutex<Option<(i64, i64, HashMap<String, String>)>>;

/// Runtime adapter for OpenAI Codex CLI (`codex app-server`, falling back to `codex exec`).
pub struct CodexRuntimeAdapter {
    layout: CodexLayout,
    store: Option<FlockStore>,
    ui_tx: Option<broadcast::Sender<WsUiEvent>>,
    queue_notify: Option<Arc<Notify>>,
    binary_override: Option<PathBuf>,
    search_system_path: bool,
    path_env: Option<String>,
    cli_timeout: Duration,
    transport_mode: CodexTransportMode,
    app_server_handshake_timeout: Duration,
    startup_semaphore: Arc<Semaphore>,
    turn_semaphore: Arc<Semaphore>,
    elicitation_factory: Option<ElicitationHandlerFactory>,
    interactive_approval: Option<InteractiveApprovalCallback>,
    active_sessions: Arc<StdMutex<HashSet<(String, String)>>>,
    /// `(room_id, peer_id) -> latest outbound message timestamp_ms` recorded via `on_outbound_message`.
    sent_via_flock_send: StdMutex<HashMap<(String, String), i64>>,
    /// Incremental parse cache keyed by rollout file path: `(mtime_ms, size_bytes, session_ref)`.
    session_file_cache: Arc<SessionFileCache>,
    /// Cached `session_index.jsonl` titles keyed by `(mtime_ms, size_bytes)`.
    titles_cache: Arc<TitlesCache>,
}

impl CodexRuntimeAdapter {
    /// Creates a production [`CodexRuntimeAdapter`] resolving `$CODEX_HOME` and `PATH` from env.
    pub fn new() -> Self {
        let layout = CodexLayout::from_env();
        Self {
            layout,
            store: None,
            ui_tx: None,
            queue_notify: None,
            binary_override: None,
            search_system_path: true,
            path_env: std::env::var("PATH").ok(),
            cli_timeout: flock_core::resolve_cli_idle_timeout(DEFAULT_CODEX_CLI_TIMEOUT),
            transport_mode: CodexTransportMode::default(),
            app_server_handshake_timeout: resolve_handshake_timeout(
                DEFAULT_APP_SERVER_HANDSHAKE_TIMEOUT,
            ),
            startup_semaphore: semaphore_from_env(
                "FLOCK_CODEX_MAX_CONCURRENT_STARTS",
                DEFAULT_CODEX_MAX_CONCURRENT_STARTS,
                MAX_CONCURRENT_STARTS,
            ),
            turn_semaphore: semaphore_from_env(
                "FLOCK_CODEX_MAX_CONCURRENT",
                DEFAULT_CODEX_MAX_CONCURRENT,
                MAX_CONCURRENT_TURNS,
            ),
            elicitation_factory: None,
            interactive_approval: None,
            active_sessions: Arc::new(StdMutex::new(HashSet::new())),
            sent_via_flock_send: StdMutex::new(HashMap::new()),
            session_file_cache: Arc::new(StdMutex::new(HashMap::new())),
            titles_cache: Arc::new(StdMutex::new(None)),
        }
    }

    pub fn with_layout(mut self, layout: CodexLayout) -> Self {
        self.layout = layout;
        self
    }

    pub fn with_store(mut self, store: FlockStore) -> Self {
        self.store = Some(store);
        self
    }

    pub fn with_ui_tx(mut self, ui_tx: broadcast::Sender<WsUiEvent>) -> Self {
        self.ui_tx = Some(ui_tx);
        self
    }

    pub fn with_queue_notify(mut self, queue_notify: Arc<Notify>) -> Self {
        self.queue_notify = Some(queue_notify);
        self
    }

    /// Overrides the `codex` binary path (and disables system PATH lookup when `search_system_path` is false).
    pub fn with_binary_override(
        mut self,
        binary: Option<PathBuf>,
        search_system_path: bool,
    ) -> Self {
        self.binary_override = binary;
        self.search_system_path = search_system_path;
        if !search_system_path {
            self.path_env = None;
        }
        self
    }

    pub fn with_cli_timeout(mut self, timeout: Duration) -> Self {
        self.cli_timeout = timeout;
        self
    }

    /// Selects the headless transport (default [`CodexTransportMode::AppServerFirst`]).
    pub fn with_transport_mode(mut self, mode: CodexTransportMode) -> Self {
        self.transport_mode = mode;
        self
    }

    /// Overrides how long to wait for `initialize` before returning a retryable error.
    pub fn with_app_server_handshake_timeout(mut self, timeout: Duration) -> Self {
        self.app_server_handshake_timeout = timeout;
        self
    }

    /// Overrides simultaneous app-server handshakes and total turns across all transports.
    pub fn with_concurrency_limits(mut self, max_starts: usize, max_turns: usize) -> Self {
        self.startup_semaphore =
            Arc::new(Semaphore::new(max_starts.clamp(1, MAX_CONCURRENT_STARTS)));
        self.turn_semaphore = Arc::new(Semaphore::new(max_turns.clamp(1, MAX_CONCURRENT_TURNS)));
        self
    }

    /// Installs a custom per-peer MCP elicitation handler factory, overriding the default
    /// `peer.permissions.elicitation_policy` evaluation.
    pub fn with_elicitation_handler_factory(mut self, factory: ElicitationHandlerFactory) -> Self {
        self.elicitation_factory = Some(factory);
        self
    }

    /// Installs an optional async room approval callback for bidirectional Codex `app-server`
    /// approval RPCs (`elicitation`, `commandExecution`, `fileChange`, `permissions`).
    pub fn with_interactive_approval(mut self, callback: InteractiveApprovalCallback) -> Self {
        self.interactive_approval = Some(callback);
        self
    }

    pub fn transport_mode(&self) -> CodexTransportMode {
        self.transport_mode
    }

    pub fn layout(&self) -> &CodexLayout {
        &self.layout
    }

    fn effective_extra_bin_dirs(&self) -> Vec<PathBuf> {
        if !self.search_system_path {
            return Vec::new();
        }
        // Recompute dynamically so binaries/MSIX packages installed after daemon start are found immediately.
        self.layout.codex_bin_search_dirs()
    }

    /// Resolves the `codex` executable path, honoring `binary_override` first.
    pub fn resolve_codex_binary(&self) -> Option<PathBuf> {
        if let Some(ref bin) = self.binary_override {
            return crate::layout::is_executable_file(bin).then(|| bin.clone());
        }
        if !self.search_system_path {
            return None;
        }
        let extra_bin_dirs = self.effective_extra_bin_dirs();
        self.layout
            .find_codex_binary(self.path_env.as_deref(), &extra_bin_dirs, true)
    }

    fn search_dirs(&self) -> Vec<PathBuf> {
        let mut dirs = Vec::new();
        if let Some(ref p) = self.path_env {
            dirs.extend(std::env::split_paths(p));
        }
        dirs.extend(self.effective_extra_bin_dirs());
        dirs
    }

    /// Returns `true` if `(peer_id, session_key)` currently has an in-flight dispatch.
    pub fn is_session_busy(&self, peer_id: &str, session_key: &str) -> bool {
        self.active_sessions
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .contains(&(peer_id.to_string(), session_key.to_string()))
    }

    fn was_sent_via_flock_send(&self, room_id: &str, peer_id: &str, since_ms: i64) -> bool {
        let in_memory = self
            .sent_via_flock_send
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(&(room_id.to_string(), peer_id.to_string()))
            .is_some_and(|&ts| ts >= since_ms);
        if in_memory {
            return true;
        }
        if let Some(ref store) = self.store
            && let Ok(msgs) = store.list_room_messages(room_id, 50)
        {
            return msgs
                .iter()
                .any(|m| m.from_peer == peer_id && m.created_at >= since_ms);
        }
        false
    }

    fn scan_local_sessions_cached(
        layout: &CodexLayout,
        peer_id: &str,
        file_cache: &SessionFileCache,
        titles_cache: &TitlesCache,
    ) -> Vec<SessionRef> {
        let discovered = scan_codex_sessions(&layout.codex_home);
        if discovered.is_empty() {
            if let Ok(mut guard) = file_cache.lock() {
                guard.clear();
            }
            return Vec::new();
        }

        let index_path = layout.codex_home.join("session_index.jsonl");
        let index_stamp = std::fs::metadata(&index_path).ok().map(|m| {
            let mtime = m
                .modified()
                .ok()
                .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                .map(|d| d.as_millis() as i64)
                .unwrap_or(0);
            (mtime, m.len() as i64)
        });
        let titles = {
            let cached = titles_cache.lock().ok().and_then(|guard| {
                let (mtime, size, map) = guard.as_ref()?;
                let (cur_mtime, cur_size) = index_stamp?;
                (*mtime == cur_mtime && *size == cur_size).then(|| map.clone())
            });
            if let Some(map) = cached {
                map
            } else {
                let fresh = read_codex_titles(&layout.codex_home);
                if let Some((mtime, size)) = index_stamp
                    && let Ok(mut guard) = titles_cache.lock()
                {
                    *guard = Some((mtime, size, fresh.clone()));
                }
                fresh
            }
        };

        let mut cache_guard = file_cache.lock().ok();
        let mut live_paths = HashSet::with_capacity(discovered.len());
        let mut out = Vec::with_capacity(discovered.len());

        for d in discovered {
            live_paths.insert(d.file_path.clone());
            if let Some(guard) = cache_guard.as_ref()
                && let Some((c_mtime, c_size, c_ref)) = guard.get(&d.file_path)
                && *c_mtime == d.mtime
                && *c_size == d.size
            {
                let mut cloned = c_ref.clone();
                cloned.peer_id = peer_id.to_string();
                if let Some(t) = titles.get(&cloned.session_id) {
                    cloned.title = Some(t.clone());
                }
                out.push(cloned);
                continue;
            }

            let Ok(parsed) = parse_codex_log_file(&d.file_path) else {
                continue;
            };
            // A delegated rollout may repeat the parent's native ID. Never
            // replace the resumable parent with the child's workspace or summary.
            if parsed.parent_session.is_some() && parsed.session_id == parsed.parent_session {
                continue;
            }
            let sid = parsed
                .session_id
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
                .unwrap_or_else(|| codex_fallback_id(&d.file_path));

            let base_title = parsed
                .first_user_text
                .as_deref()
                .and_then(crate::session_log::fallback_title_from_text);
            let workspace_path = (!parsed.cwd.trim().is_empty()).then_some(parsed.cwd);
            let updated_ms = parsed.last_at.max(d.mtime);
            let updated_at = if updated_ms > 100_000_000_000 {
                updated_ms / 1_000
            } else {
                updated_ms
            };
            let summary = parsed
                .last_assistant_text
                .or(parsed.first_user_text)
                .map(|s| s.chars().take(160).collect());

            let cached_ref = SessionRef {
                peer_id: peer_id.to_string(),
                session_id: sid.clone(),
                title: base_title,
                workspace_path,
                run_state: RunState::Idle,
                updated_at,
                summary,

                stalled: false,
                busy_since: None,
            };
            if let Some(guard) = cache_guard.as_mut() {
                guard.insert(d.file_path, (d.mtime, d.size, cached_ref.clone()));
            }
            let mut emitted = cached_ref;
            if let Some(t) = titles.get(&sid) {
                emitted.title = Some(t.clone());
            }
            out.push(emitted);
        }

        if let Some(guard) = cache_guard.as_mut() {
            guard.retain(|path, _| live_paths.contains(path));
        }
        out
    }

    fn emit_session_state(
        &self,
        peer_id: &str,
        session_id: &str,
        workspace_path: Option<&str>,
        run_state: RunState,
    ) {
        emit_session_state_with(
            self.store.as_ref(),
            self.ui_tx.as_ref(),
            peer_id,
            session_id,
            workspace_path,
            run_state,
        );
    }
}

/// Borrowed per-dispatch inputs shared by all transports.
struct TurnInputs<'a> {
    codex_bin: &'a Path,
    search_dirs: &'a [PathBuf],
    mode: &'a CodexCliMode,
    prompt: &'a str,
    peer_id: &'a str,
    initial_session_id: &'a str,
    room_id: Option<String>,
    message_id: Option<String>,
    on_session_discovered: &'a (dyn Fn(&str) + Send + Sync),
    elicitation_handler: &'a dyn ElicitationHandler,
    timeout: Duration,
    permission_mode: CodexPermissionMode,
    model: Option<&'a str>,
    new_title: Option<&'a str>,
}

impl CodexRuntimeAdapter {
    async fn run_exec(
        &self,
        t: &TurnInputs<'_>,
        turn_started: &mut bool,
    ) -> Result<CodexCliRunOutcome> {
        run_codex_cli_tracked(
            t.codex_bin,
            t.search_dirs,
            t.mode,
            t.prompt,
            t.peer_id,
            t.initial_session_id,
            t.room_id.clone(),
            t.message_id.clone(),
            self.ui_tx.as_ref(),
            Some(t.on_session_discovered),
            t.timeout,
            t.permission_mode,
            t.model,
            turn_started,
        )
        .await
    }

    /// Runs one turn over the configured transport, applying `codex exec` (legacy binary) and
    /// `codex queue --resume` (active-writer lock) fallbacks.
    async fn run_turn(
        &self,
        t: TurnInputs<'_>,
        turn_started: &mut bool,
    ) -> Result<CodexCliRunOutcome> {
        // Always queue for a turn first. Keep this permit through any exec or queue fallback.
        let _turn_permit = self
            .turn_semaphore
            .clone()
            .acquire_owned()
            .await
            .map_err(|_| FlockError::Internal("Codex turn semaphore closed".into()))?;
        if self.transport_mode == CodexTransportMode::ExecOnly {
            return self.run_exec(&t, turn_started).await;
        }

        let startup_permit = self
            .startup_semaphore
            .clone()
            .acquire_owned()
            .await
            .map_err(|_| FlockError::Internal("Codex startup semaphore closed".into()))?;
        let startup_slot = Arc::new(StdMutex::new(Some(startup_permit)));
        let on_handshake_complete = || {
            let mut slot = startup_slot.lock().unwrap_or_else(|e| e.into_inner());
            drop(slot.take());
        };
        let result = run_codex_app_server_with_title(
            CodexAppServerRequest {
                codex_bin: t.codex_bin,
                search_dirs: t.search_dirs,
                mode: t.mode,
                prompt: t.prompt,
                peer_id: t.peer_id,
                initial_session_id: t.initial_session_id,
                room_id: t.room_id.clone(),
                message_id: t.message_id.clone(),
                ui_tx: self.ui_tx.as_ref(),
                on_handshake_complete: Some(&on_handshake_complete),
                on_session_discovered: Some(t.on_session_discovered),
                elicitation_handler: Some(t.elicitation_handler),
                interactive_approval: self.interactive_approval.as_ref(),
                timeout: t.timeout,
                handshake_timeout: self.app_server_handshake_timeout,
                skip_permissions: t.permission_mode,
                model: t.model,
            },
            t.new_title,
        )
        .await;
        // If initialize failed, release the startup permit before running a fallback.
        drop(startup_slot);

        match result {
            Ok(outcome) => Ok(outcome),
            Err(e @ CodexAppServerError::HandshakeTimeout(_)) => {
                *turn_started = false;
                Err(e.into())
            }
            Err(CodexAppServerError::ActiveWriterConflict(detail)) => match t.mode {
                CodexCliMode::Resume { session_id, cwd } => {
                    if t.model.is_some() {
                        return Err(FlockError::InvalidRequest(format!(
                            "codex thread '{session_id}' has an active writer; `codex queue --resume` fallback does not support per-invocation `--model` override ({detail})"
                        )));
                    }
                    tracing::info!(
                        peer = %t.peer_id,
                        session_id = %session_id,
                        detail = %detail,
                        "codex app-server resume hit active writer lock; falling back to `codex queue --resume`"
                    );
                    *turn_started = true;
                    run_codex_queue_fallback(
                        t.codex_bin,
                        t.search_dirs,
                        session_id,
                        cwd.as_deref(),
                        t.prompt,
                    )
                    .await
                }
                CodexCliMode::New { .. } => {
                    Err(CodexAppServerError::ActiveWriterConflict(detail).into())
                }
            },
            Err(CodexAppServerError::Unsupported(detail))
                if self.transport_mode == CodexTransportMode::AppServerFirst =>
            {
                tracing::info!(
                    peer = %t.peer_id,
                    detail = %detail,
                    "codex app-server unavailable before turn start; falling back to `codex exec --json`"
                );
                self.run_exec(&t, turn_started).await
            }
            Err(e) => {
                *turn_started = matches!(e, CodexAppServerError::Failed(_));
                Err(e.into())
            }
        }
    }
}

impl Default for CodexRuntimeAdapter {
    fn default() -> Self {
        Self::new()
    }
}

#[async_trait]
impl HarnessRuntimeAdapter for CodexRuntimeAdapter {
    fn kind(&self) -> HarnessKind {
        HarnessKind::ChatGpt
    }

    fn capabilities(&self) -> AdapterCapabilities {
        AdapterCapabilities {
            supports_gui: true,
            supports_cli: true,
            supports_live_stream: true,
            supports_hooks: false,
            supports_native_wait_inbox: false,
            supports_pull_inbox: true,
        }
    }

    async fn is_online(&self, peer: &PeerProfile) -> bool {
        if peer.permissions.dispatch_preference == DispatchPreference::AppOnly {
            return false;
        }
        self.resolve_codex_binary().is_some()
    }

    async fn can_push_inbound(&self, _peer: &PeerProfile) -> bool {
        // ChatGPT / Codex CLI supports headless inbound CLI dispatch.
        true
    }

    async fn list_sessions(
        &self,
        peer: &PeerProfile,
        filter: &SessionFilter,
    ) -> Result<Vec<SessionRef>> {
        let mut by_id: HashMap<String, SessionRef> = HashMap::new();

        // 1. Seed from FlockStore (lowest priority)
        if let Some(ref store) = self.store
            && let Ok(stored) = store.list_sessions(Some(&peer.id))
        {
            for mut s in stored {
                s.peer_id = peer.id.clone();
                by_id.insert(s.session_id.clone(), s);
            }
        }

        // 2. Merge local Codex rollout logs + session_index.jsonl metadata (incrementally cached off-runtime)
        let layout = self.layout.clone();
        let peer_id_owned = peer.id.clone();
        let file_cache = Arc::clone(&self.session_file_cache);
        let titles_cache = Arc::clone(&self.titles_cache);
        let locals = tokio::task::spawn_blocking(move || {
            Self::scan_local_sessions_cached(&layout, &peer_id_owned, &file_cache, &titles_cache)
        })
        .await
        .unwrap_or_default();
        for local in locals {
            merge_session_entry(&mut by_id, local);
        }

        // 3. Overlay live busy state
        for s in by_id.values_mut() {
            if self.is_session_busy(&peer.id, &s.session_id) {
                s.run_state = RunState::Busy;
            }
        }

        let mut sessions: Vec<SessionRef> = by_id.into_values().collect();
        apply_session_filter(&mut sessions, filter);
        Ok(sessions)
    }

    async fn resolve_auto_session(
        &self,
        peer: &PeerProfile,
        ctx: &AdapterRoutingContext,
    ) -> Result<Option<String>> {
        // The Hub resolves room and reply affinity before consulting the adapter.
        if peer.permissions.allow_new_session || !peer.permissions.allow_reuse_session {
            return Ok(None);
        }
        let mut sessions = self.list_sessions(peer, &SessionFilter::default()).await?;
        if let Some(store) = &self.store {
            sessions.retain(|s| {
                store
                    .other_active_rooms_for_session(&ctx.room_id, &peer.id, &s.session_id)
                    .is_ok_and(|rooms| rooms.is_empty())
            });
        }
        let target_ws = ctx
            .caller_workspace
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty());

        if let Some(ws) = target_ws {
            // Strictly align with caller workspace: never hijack a session from another repo.
            if let Some(idle_match) = sessions.iter().find(|s| {
                s.run_state == RunState::Idle
                    && s.workspace_path
                        .as_deref()
                        .is_some_and(|w| workspace_matches(w, ws))
            }) {
                return Ok(Some(idle_match.session_id.clone()));
            }
            if let Some(any_match) = sessions.iter().find(|s| {
                s.run_state != RunState::Offline
                    && s.workspace_path
                        .as_deref()
                        .is_some_and(|w| workspace_matches(w, ws))
            }) {
                return Ok(Some(any_match.session_id.clone()));
            }
            return Ok(None);
        }

        if let Some(idle) = sessions.iter().find(|s| s.run_state == RunState::Idle) {
            return Ok(Some(idle.session_id.clone()));
        }
        if let Some(active) = sessions.iter().find(|s| s.run_state != RunState::Offline) {
            return Ok(Some(active.session_id.clone()));
        }
        Ok(None)
    }

    async fn refresh_session_states(
        &self,
        peer: &PeerProfile,
        session_ids: &[String],
    ) -> Result<Vec<SessionRef>> {
        let titles = read_codex_titles(&self.layout.codex_home);
        let mut refreshed = Vec::new();
        for sid in session_ids {
            let busy = self.is_session_busy(&peer.id, sid);
            if let Some(ref store) = self.store
                && let Ok(Some(mut stored)) = store.get_session(&peer.id, sid)
            {
                if busy && stored.run_state != RunState::WaitingApproval {
                    stored.run_state = RunState::Busy;
                } else if stored.run_state == RunState::Busy {
                    // A restarted Hub has no live dispatch for this persisted Busy state.
                    stored.run_state = RunState::Idle;
                    stored.stalled = false;
                    stored.busy_since = None;
                }
                if stored.title.is_none() {
                    stored.title = titles.get(sid).cloned();
                }
                refreshed.push(stored);
                continue;
            }
            if let Some(path) = locate_codex_session_log(&self.layout.codex_home, sid)
                && let Ok(parsed) = parse_codex_log_file(&path)
            {
                let updated_at = if parsed.last_at > 100_000_000_000 {
                    parsed.last_at / 1_000
                } else {
                    parsed.last_at
                };
                refreshed.push(SessionRef {
                    peer_id: peer.id.clone(),
                    session_id: sid.clone(),
                    title: titles.get(sid).cloned(),
                    workspace_path: (!parsed.cwd.trim().is_empty()).then_some(parsed.cwd),
                    run_state: if busy { RunState::Busy } else { RunState::Idle },
                    updated_at,
                    summary: parsed.last_assistant_text,

                    stalled: false,
                    busy_since: None,
                });
            }
        }
        Ok(refreshed)
    }

    async fn is_session_idle(&self, peer: &PeerProfile, session_key: &str) -> Result<bool> {
        if self.is_session_busy(&peer.id, session_key) {
            return Ok(false);
        }
        if let Some(ref store) = self.store
            && let Ok(Some(stored)) = store.get_session(&peer.id, session_key)
        {
            return Ok(stored.run_state == RunState::Idle);
        }
        Ok(true)
    }

    async fn dispatch(&self, req: AdapterDispatchRequest) -> Result<AdapterDispatchOutcome> {
        if req.peer.permissions.dispatch_preference == DispatchPreference::AppOnly {
            return Ok(AdapterDispatchOutcome {
                actual_session_id: req.session_key,
                channel: "app".to_string(),
                delivered: false,
                defer_reason: Some(
                    "ChatGPT Desktop GUI does not support direct prompt injection yet; switch dispatch_preference to app_first or cli_only"
                        .to_string(),
                ),
                direct_reply: None,
                token_usage: None,
            });
        }

        let Some(codex_bin) = self.resolve_codex_binary() else {
            return Ok(AdapterDispatchOutcome {
                actual_session_id: req.session_key,
                channel: "cli".to_string(),
                delivered: false,
                defer_reason: Some("Codex CLI (`codex`) binary not found".to_string()),
                direct_reply: None,
                token_usage: None,
            });
        };

        let cwd = resolve_dispatch_cwd(&req, &self.layout.codex_home);
        let Some(guard) = self.try_acquire_busy_guard(
            &req.peer.id,
            &req.session_key,
            cwd.clone(),
            req.is_new_session,
        ) else {
            return Ok(AdapterDispatchOutcome {
                actual_session_id: req.session_key.clone(),
                channel: "cli".to_string(),
                delivered: false,
                defer_reason: Some(format!(
                    "Codex session '{}' is currently busy",
                    req.session_key
                )),
                direct_reply: None,
                token_usage: None,
            });
        };

        let dispatch_started_at = now_unix_ms();
        if !req.is_new_session {
            self.emit_session_state(
                &req.peer.id,
                &req.session_key,
                cwd.as_deref(),
                RunState::Busy,
            );
        }

        let room = self
            .store
            .as_ref()
            .and_then(|store| store.get_room(&req.room_id).ok().flatten());
        let title = flock_core::new_room_session_title(
            &req.strategy,
            &req.room_id,
            room.as_ref().map(|r| r.title.as_str()),
        );
        let mut created = req.is_new_session;
        let prompt = format_dispatch_prompt(&req);
        let mode = if req.is_new_session {
            CodexCliMode::New { cwd: cwd.clone() }
        } else {
            CodexCliMode::Resume {
                session_id: req.session_key.clone(),
                cwd: cwd.clone(),
            }
        };

        let first_msg = req.messages.first();
        let search_dirs = self.search_dirs();
        let on_session_discovered = |sid: &str| {
            guard.claim_session_id(sid, |id| {
                let _ = SESSION_DISCOVERED.try_with(|report| report(id));
            });
        };

        let elicitation_handler: Arc<dyn ElicitationHandler> = match self.elicitation_factory {
            Some(ref factory) => factory(&req.peer),
            None => Arc::new(PolicyElicitationHandler::new(
                req.peer.permissions.elicitation_policy,
            )),
        };

        let effective_timeout = req
            .timeout_secs
            .map(Duration::from_secs)
            .unwrap_or(self.cli_timeout);
        let model = flock_core::validate_model_override(req.model.as_deref())?;
        let permission_mode = req.peer.permissions.effective_codex_permission_mode();
        let mut turn_started = false;
        let turn_result = self
            .run_turn(
                TurnInputs {
                    codex_bin: &codex_bin,
                    search_dirs: &search_dirs,
                    mode: &mode,
                    prompt: &prompt,
                    peer_id: &req.peer.id,
                    initial_session_id: &req.session_key,
                    room_id: Some(req.room_id.clone()),
                    message_id: first_msg.map(|m| m.id.clone()),
                    on_session_discovered: &on_session_discovered,
                    elicitation_handler: elicitation_handler.as_ref(),
                    timeout: effective_timeout,
                    permission_mode,
                    model: model.as_deref(),
                    new_title: req.is_new_session.then_some(title.as_str()),
                },
                &mut turn_started,
            )
            .await;

        let outcome = match turn_result {
            Ok(outcome) => outcome,
            Err(err)
                if !req.is_new_session
                    && matches!(req.strategy, SessionStrategy::Auto)
                    && req.peer.permissions.allow_new_session
                    && !turn_started
                    // A handshake timeout may include unrelated thread errors in stderr.
                    && matches!(&err, FlockError::Internal(msg)
                        if is_codex_missing_thread_error(msg)) =>
            {
                tracing::warn!(
                    peer = %req.peer.id,
                    stale_session = %req.session_key,
                    error = %err,
                    "codex thread missing on Auto dispatch; falling back to new session"
                );
                created = true;
                let fresh_mode = CodexCliMode::New { cwd: cwd.clone() };
                self.run_turn(
                    TurnInputs {
                        codex_bin: &codex_bin,
                        search_dirs: &search_dirs,
                        mode: &fresh_mode,
                        prompt: &prompt,
                        peer_id: &req.peer.id,
                        initial_session_id: &req.session_key,
                        room_id: Some(req.room_id.clone()),
                        message_id: first_msg.map(|m| m.id.clone()),
                        on_session_discovered: &on_session_discovered,
                        elicitation_handler: elicitation_handler.as_ref(),
                        timeout: effective_timeout,
                        permission_mode,
                        model: model.as_deref(),
                        new_title: Some(&title),
                    },
                    &mut turn_started,
                )
                .await?
            }
            Err(err) => return Err(err),
        };

        let actual_session_id = outcome
            .session_id
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| {
                if req.is_new_session {
                    format!("{CHATGPT_PEER_ID}-{}", uuid::Uuid::new_v4())
                } else {
                    req.session_key.clone()
                }
            });
        if !guard.set_actual_session_id(&actual_session_id) {
            return Err(flock_core::FlockError::Internal(
                "returned session is already active".into(),
            ));
        }

        // Anti-echo: if Codex already posted into the room via `flock_send` during this turn,
        // suppress duplicate stdout `direct_reply`.
        let direct_reply = if outcome.used_queue_fallback
            || self.was_sent_via_flock_send(&req.room_id, &req.peer.id, dispatch_started_at)
        {
            None
        } else {
            outcome.reply_text
        };

        // The busy guard has already registered the discovered thread.
        if created
            && let Some(store) = &self.store
            && let Ok(Some(mut session)) = store.get_session(&req.peer.id, &actual_session_id)
        {
            session.title = Some(title);
            let _ = store.upsert_session(&session);
        }

        drop(guard);

        Ok(AdapterDispatchOutcome {
            actual_session_id,
            channel: "cli".to_string(),
            delivered: true,
            defer_reason: None,
            direct_reply,
            token_usage: None,
        })
    }

    async fn on_outbound_message(&self, peer_id: &str, message: &ChatMessage) {
        let key = (message.room_id.clone(), peer_id.to_string());
        let mut map = self
            .sent_via_flock_send
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let entry = map.entry(key).or_insert(message.created_at);
        if message.created_at > *entry {
            *entry = message.created_at;
        }
    }
}

fn emit_session_state_with(
    store: Option<&FlockStore>,
    ui_tx: Option<&broadcast::Sender<WsUiEvent>>,
    peer_id: &str,
    session_id: &str,
    workspace_path: Option<&str>,
    run_state: RunState,
) {
    let mut session = SessionRef {
        peer_id: peer_id.to_string(),
        session_id: session_id.to_string(),
        title: None,
        workspace_path: workspace_path.map(str::to_string),
        run_state,
        updated_at: now_unix_secs(),
        summary: None,

        stalled: false,
        busy_since: None,
    };
    if let Some(store) = store {
        if let Ok(Some(mut stored)) = store.get_session(peer_id, session_id) {
            stored.run_state = run_state;
            stored.updated_at = now_unix_secs();
            if stored.workspace_path.is_none() {
                stored.workspace_path = workspace_path.map(str::to_string);
            }
            let _ = store.upsert_session(&stored);
            session = stored;
        } else {
            let _ = store.upsert_session(&session);
        }
    }
    if let Some(tx) = ui_tx {
        let _ = tx.send(WsUiEvent::SessionUpdated(session));
    }
}

fn resolve_dispatch_cwd(req: &AdapterDispatchRequest, codex_home: &Path) -> Option<String> {
    let explicit = match &req.strategy {
        SessionStrategy::New { cwd, .. } => cwd.as_deref(),
        _ => None,
    };
    explicit
        .and_then(flock_core::local_workspace_dir)
        .map(str::to_owned)
        .or_else(|| {
            if req.is_new_session {
                return None;
            }
            let parsed = locate_codex_session_log(codex_home, &req.session_key)
                .and_then(|p| parse_codex_log_file(&p).ok())?;
            flock_core::local_workspace_dir(&parsed.cwd).map(str::to_owned)
        })
        .or_else(|| {
            req.caller_workspace
                .as_deref()
                .and_then(flock_core::local_workspace_dir)
                .map(str::to_owned)
        })
}

fn prompt_field(value: &str) -> String {
    value.replace('\r', "\\r").replace('\n', "\\n")
}

fn format_dispatch_prompt(req: &AdapterDispatchRequest) -> String {
    let room_id = prompt_field(&req.room_id);
    let mut out = format!("[Flock room={room_id}]");
    if let Some(ws) = req
        .caller_workspace
        .as_deref()
        .and_then(flock_core::local_workspace_dir)
    {
        out.push_str(&format!(" [caller_workspace={}]", prompt_field(&ws)));
    }
    for (index, m) in req.messages.iter().enumerate() {
        let sender = prompt_field(&m.from_peer);
        let msg_id = prompt_field(&m.id);
        let from_session = m
            .from_session
            .as_deref()
            .filter(|sid| !sid.trim().is_empty())
            .map(prompt_field);
        if let Some(ref sid) = from_session {
            out.push_str(&format!(
                "\n\nFrom {sender} (session={sid}, msg_id={msg_id}):\n{}",
                m.content
            ));
        } else {
            out.push_str(&format!("\n\nFrom {sender} (msg_id={msg_id}):\n{}", m.content));
        }
        if let Some(parent) = m.reply_to.as_deref().filter(|s| !s.trim().is_empty()) {
            out.push_str(&format!("\n[Flock source reply_to={}]", prompt_field(parent)));
        }
        if !m.attachments.is_empty() {
            out.push_str("\nAttachments:");
            for att in &m.attachments {
                out.push_str(&format!("\n- {}", prompt_field(&att.name)));
                if let Some(uri) = att.uri.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                    if uri.get(..5).is_some_and(|s| s.eq_ignore_ascii_case("data:")) {
                        out.push_str(" (inline data supplied)");
                    } else {
                        out.push_str(&format!(" ({})", prompt_field(uri)));
                    }
                } else if att.text.as_deref().is_some_and(|s| !s.trim().is_empty()) {
                    out.push_str(" (text supplied)");
                } else {
                    out.push_str(" (unavailable)");
                }
            }
        }
        if index + 1 == req.messages.len() {
            let reply_peer = flock_core::room_reply_target(&sender);
            let session_hint = from_session
                .map(|sid| {
                    format!(
                        "omit session_strategy or pass {{\"kind\":\"existing\",\"session_id\":\"{}\"}}",
                        sid
                    )
                })
                .unwrap_or_else(|| "omit session_strategy to use automatic reply affinity".to_string());
            out.push_str(&format!(
                "\n[Flock reply instructions: call flock_send with room_id=\"{}\", reply_to=\"{}\", targets=[{{\"peer_id\": \"{}\"}}]. {}. Never pass {{\"kind\":\"new\"}} for a reply.]",
                room_id, msg_id, reply_peer, session_hint
            ));
        }
    }
    out
}

fn merge_session_entry(by_id: &mut HashMap<String, SessionRef>, incoming: SessionRef) {
    by_id
        .entry(incoming.session_id.clone())
        .and_modify(|existing| {
            if incoming.updated_at >= existing.updated_at {
                existing.updated_at = incoming.updated_at;
                existing.run_state = incoming.run_state;
            }
            if incoming.title.is_some() {
                existing.title = incoming.title.clone();
            }
            if incoming.workspace_path.is_some() {
                existing.workspace_path = incoming.workspace_path.clone();
            }
            if incoming.summary.is_some() {
                existing.summary = incoming.summary.clone();
            }
        })
        .or_insert(incoming);
}

fn workspace_matches(a: &str, b: &str) -> bool {
    let na = normalize_workspace_key(a);
    let nb = normalize_workspace_key(b);
    !na.is_empty() && (na == nb || (cfg!(target_os = "macos") && na.eq_ignore_ascii_case(&nb)))
}

fn apply_session_filter(sessions: &mut Vec<SessionRef>, filter: &SessionFilter) {
    if let Some(ref ws) = filter.workspace_path
        && !ws.trim().is_empty()
    {
        sessions.retain(|s| {
            s.workspace_path
                .as_deref()
                .is_some_and(|w| workspace_matches(w, ws))
        });
    }
    if let Some(ref q) = filter.query
        && !q.trim().is_empty()
    {
        let q_lower = q.trim().to_ascii_lowercase();
        sessions.retain(|s| {
            s.session_id.to_ascii_lowercase().contains(&q_lower)
                || s.title
                    .as_deref()
                    .is_some_and(|t| t.to_ascii_lowercase().contains(&q_lower))
                || s.workspace_path
                    .as_deref()
                    .is_some_and(|w| w.to_ascii_lowercase().contains(&q_lower))
                || s.summary
                    .as_deref()
                    .is_some_and(|sum| sum.to_ascii_lowercase().contains(&q_lower))
        });
    }
    if let Some(state) = filter.run_state {
        sessions.retain(|s| s.run_state == state);
    }
    sessions.sort_by(|a, b| {
        b.updated_at
            .cmp(&a.updated_at)
            .then_with(|| a.session_id.cmp(&b.session_id))
    });
    if let Some(offset) = filter.offset {
        if offset >= sessions.len() {
            sessions.clear();
        } else {
            sessions.drain(..offset);
        }
    }
    if let Some(limit) = filter.limit {
        sessions.truncate(limit);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn prompt_for_sender(sender: &str, session: Option<&str>) -> String {
        let store = FlockStore::open_in_memory().unwrap();
        let peer = store.get_peer(CHATGPT_PEER_ID).unwrap().unwrap();
        format_dispatch_prompt(&AdapterDispatchRequest {
            peer,
            room_id: "room-1".to_string(),
            session_key: "target".to_string(),
            strategy: SessionStrategy::Existing {
                session_id: "target".to_string(),
                fallback_to_new: false,
            },
            messages: vec![ChatMessage {
                id: "msg-1".to_string(),
                room_id: "room-1".to_string(),
                from_peer: sender.to_string(),
                from_session: session.map(str::to_string),
                content: "request".to_string(),
                reply_to: None,
                hop_count: 1,
                attachments: Vec::new(),
                created_at: 1,
                token_usage: None,
            }],
            caller_workspace: None,
            is_new_session: false,
            timeout_secs: None,
            model: None,
        })
    }

    #[test]
    fn dispatch_prompt_routes_federated_human_to_room_without_losing_sender() {
        let prompt = prompt_for_sender("desktop-2:human", None);
        assert!(prompt.contains("From desktop-2:human (msg_id=msg-1):"));
        assert!(
            prompt
                .contains(r#"room_id="room-1", reply_to="msg-1", targets=[{"peer_id": "human"}]"#)
        );
    }

    #[test]
    fn dispatch_prompt_includes_reply_routing_instructions() {
        let prompt = prompt_for_sender("antigravity", Some("sender-sid"));
        assert!(prompt.contains("From antigravity (session=sender-sid, msg_id=msg-1):"));
        assert!(prompt.contains("room_id=\"room-1\""));
        assert!(prompt.contains("reply_to=\"msg-1\""));
        assert!(prompt.contains("targets=[{\"peer_id\": \"antigravity\"}]"));
        assert!(prompt.contains("{\"kind\":\"existing\",\"session_id\":\"sender-sid\"}"));
        assert!(prompt.contains("Never pass {\"kind\":\"new\"} for a reply."));
    }

    #[tokio::test]
    async fn auto_starts_fresh_even_when_the_workspace_has_idle_sessions() {
        let tmp = tempfile::tempdir().unwrap();
        let store = FlockStore::open_in_memory().unwrap();
        let mut peer = store.get_peer(CHATGPT_PEER_ID).unwrap().unwrap();
        peer.permissions.allow_new_session = true;
        let adapter = CodexRuntimeAdapter::new()
            .with_layout(CodexLayout::from_roots(tmp.path(), tmp.path()))
            .with_store(store);
        let cwd = tmp.path().to_str().unwrap();
        adapter.emit_session_state(&peer.id, "old-idle", Some(cwd), RunState::Idle);
        let chosen = adapter
            .resolve_auto_session(
                &peer,
                &AdapterRoutingContext {
                    room_id: "new-room".into(),
                    caller_workspace: Some(cwd.into()),
                    strategy: SessionStrategy::Auto,
                },
            )
            .await
            .unwrap();
        assert_eq!(chosen, None);
    }

    #[tokio::test]
    async fn refresh_recovers_only_orphaned_busy_sessions() {
        let tmp = tempfile::tempdir().unwrap();
        let store = FlockStore::open_in_memory().unwrap();
        let peer = store.get_peer(CHATGPT_PEER_ID).unwrap().unwrap();
        let adapter = CodexRuntimeAdapter::new()
            .with_layout(CodexLayout::from_roots(tmp.path(), tmp.path()))
            .with_store(store.clone());
        adapter.emit_session_state(&peer.id, "orphan", None, RunState::Busy);
        adapter.emit_session_state(&peer.id, "active", None, RunState::Busy);
        adapter.emit_session_state(&peer.id, "pending", None, RunState::WaitingApproval);
        let _guard = adapter
            .try_acquire_busy_guard(&peer.id, "active", None, false)
            .unwrap();
        let ids = ["orphan", "active", "pending"].map(String::from);
        let sessions = adapter.refresh_session_states(&peer, &ids).await.unwrap();
        assert_eq!(sessions[0].run_state, RunState::Idle);
        assert_eq!(sessions[1].run_state, RunState::Busy);
        assert_eq!(sessions[2].run_state, RunState::WaitingApproval);
        let _pending = adapter
            .try_acquire_busy_guard(&peer.id, "pending", None, false)
            .unwrap();
        let pending = adapter
            .refresh_session_states(&peer, &ids[2..])
            .await
            .unwrap();
        assert_eq!(pending[0].run_state, RunState::WaitingApproval);
        store.upsert_session(&sessions[0]).unwrap();
        assert!(adapter.is_session_idle(&peer, "orphan").await.unwrap());
    }

    #[test]
    fn codex_env_limits_clamp_valid_integers_and_default_invalid_values() {
        assert_eq!(
            DEFAULT_APP_SERVER_HANDSHAKE_TIMEOUT,
            Duration::from_secs(60)
        );
        assert_eq!(DEFAULT_CODEX_MAX_CONCURRENT_STARTS, 4);
        assert_eq!(DEFAULT_CODEX_MAX_CONCURRENT, 30);
        for (default, min, max) in [(60, 5, 300), (4, 1, 32), (30, 1, 64)] {
            let parse = |raw| parse_clamped_u64(raw, default, min, max);
            for raw in [
                None,
                Some(""),
                Some("  "),
                Some("bad"),
                Some("-1"),
                Some("1.5"),
            ] {
                assert_eq!(parse(raw), default);
            }
            assert_eq!(parse(Some("0")), min);
            assert_eq!(parse(Some(" 12 ")), 12);
            assert_eq!(parse(Some("18446744073709551615")), max);
            assert_eq!(parse(Some("18446744073709551616")), default);
        }
    }

    #[test]
    fn concurrency_builder_clamps_both_limits() {
        let adapter = CodexRuntimeAdapter::new().with_concurrency_limits(0, 0);
        assert_eq!(adapter.startup_semaphore.available_permits(), 1);
        assert_eq!(adapter.turn_semaphore.available_permits(), 1);
        let adapter = adapter.with_concurrency_limits(usize::MAX, usize::MAX);
        assert_eq!(adapter.startup_semaphore.available_permits(), 32);
        assert_eq!(adapter.turn_semaphore.available_permits(), 64);
    }

    #[cfg(unix)]
    fn test_turn<'a>(bin: &'a Path, mode: &'a CodexCliMode) -> TurnInputs<'a> {
        TurnInputs {
            codex_bin: bin,
            search_dirs: &[],
            mode,
            prompt: "hi",
            peer_id: "chatgpt",
            initial_session_id: "s",
            room_id: None,
            message_id: None,
            on_session_discovered: &|_| {},
            elicitation_handler: &crate::app_server::DefaultElicitationHandler,
            timeout: Duration::from_secs(10),
            permission_mode: CodexPermissionMode::Default,
            model: None,
            new_title: None,
        }
    }

    #[cfg(unix)]
    fn test_codex(dir: &Path, script: &str) -> (PathBuf, CodexCliMode) {
        use std::os::unix::fs::PermissionsExt;

        let bin = dir.join("codex");
        std::fs::write(&bin, format!("#!/bin/sh\nset -eu\n{script}\n")).unwrap();
        std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o700)).unwrap();
        let mode = CodexCliMode::New {
            cwd: Some(dir.display().to_string()),
        };
        (bin, mode)
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn new_room_title_is_sent_to_codex_and_saved_for_flock() {
        let dir = tempfile::tempdir().unwrap();
        let (bin, _) = test_codex(
            dir.path(),
            r#"
read -r init
printf '%s\n' '{"id":1,"result":{}}'
read -r initialized
read -r thread
printf '%s\n' '{"id":2,"result":{"thread":{"id":"created"}}}'
read -r name
printf '%s\n' "$name" > name.json
printf '%s\n' '{"id":4,"result":{}}'
read -r turn
printf '%s\n' '{"id":3,"result":{"turn":{"id":"t","status":"completed"}}}'
"#,
        );
        let store = FlockStore::open_in_memory().unwrap();
        let room = store
            .ensure_room(Some("room-title"), Some("Build Flock"))
            .unwrap();
        let peer = store.get_peer(CHATGPT_PEER_ID).unwrap().unwrap();
        let adapter = CodexRuntimeAdapter::new()
            .with_layout(CodexLayout::from_roots(dir.path(), dir.path()))
            .with_store(store.clone())
            .with_transport_mode(CodexTransportMode::AppServerOnly)
            .with_binary_override(Some(bin), false);
        adapter
            .dispatch(AdapterDispatchRequest {
                peer,
                room_id: room.id,
                session_key: "__new__".into(),
                strategy: SessionStrategy::Auto,
                messages: vec![],
                caller_workspace: Some(dir.path().display().to_string()),
                is_new_session: true,
                timeout_secs: Some(5),
                model: None,
            })
            .await
            .unwrap();
        let request: serde_json::Value =
            serde_json::from_slice(&std::fs::read(dir.path().join("name.json")).unwrap()).unwrap();
        assert_eq!(request["method"], "thread/name/set");
        assert_eq!(
            request["params"],
            serde_json::json!({"threadId": "created", "name": "[Flock] Build Flock"})
        );
        assert_eq!(
            store
                .get_session(CHATGPT_PEER_ID, "created")
                .unwrap()
                .unwrap()
                .title
                .as_deref(),
            Some("[Flock] Build Flock")
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn permission_mode_reaches_app_server_and_exec() {
        let dir = tempfile::tempdir().unwrap();
        let (bin, mode) = test_codex(
            dir.path(),
            r#"if [ "$1" = exec ]; then
    printf '%s\n' "$@" > args
    exit 0
fi
read -r init
echo '{"id":1,"result":{}}'
read -r initialized
read -r thread
printf '%s\n' "$thread" > request
echo '{"id":2,"result":{"thread":{"id":"s"}}}'
read -r turn
echo '{"id":3,"result":{"turn":{"status":"completed"}}}'"#,
        );
        for transport in [
            CodexTransportMode::AppServerOnly,
            CodexTransportMode::ExecOnly,
        ] {
            let adapter = CodexRuntimeAdapter::new().with_transport_mode(transport);
            let mut input = test_turn(&bin, &mode);
            input.permission_mode = CodexPermissionMode::ApproveForMe;
            adapter.run_turn(input, &mut false).await.unwrap();
        }
        let request: serde_json::Value =
            serde_json::from_slice(&std::fs::read(dir.path().join("request")).unwrap()).unwrap();
        assert_eq!(request["params"]["approvalsReviewer"], "auto_review");
        let args = std::fs::read_to_string(dir.path().join("args")).unwrap();
        assert!(args.contains("approval_policy=on-request"));
        assert!(args.contains("approvals_reviewer=auto_review"));
        assert!(args.contains("sandbox_mode=workspace-write"));
        assert!(!args.contains("bypass"));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn handshake_timeout_is_retryable_without_starting_exec_or_a_turn() {
        let dir = tempfile::tempdir().unwrap();
        let (bin, mode) = test_codex(
            dir.path(),
            r#"if [ "$1" = "exec" ]; then
    : > exec-called
    exit 1
fi
read -r init
: > init-received
echo "still loading" >&2
exec 2>&-
exec sleep 30"#,
        );
        let adapter = CodexRuntimeAdapter::new()
            .with_concurrency_limits(1, 1)
            .with_app_server_handshake_timeout(Duration::from_secs(4));
        let mut turn_started = false;
        let err = adapter
            .run_turn(test_turn(&bin, &mode), &mut turn_started)
            .await
            .unwrap_err();
        assert!(!dir.path().join("exec-called").exists(), "{err}");
        assert!(
            dir.path().join("init-received").exists(),
            "script did not read initialize: {err}"
        );
        assert!(!turn_started);
        assert_eq!(adapter.startup_semaphore.available_permits(), 1);
        assert_eq!(adapter.turn_semaphore.available_permits(), 1);
        assert!(matches!(&err, FlockError::Io(e) if e.kind() == std::io::ErrorKind::TimedOut));
        let msg = err.to_string();
        for hint in [
            "initialize",
            "still loading",
            "retry",
            "high load",
            "FLOCK_CODEX_HANDSHAKE_TIMEOUT_SECS",
        ] {
            assert!(msg.contains(hint), "missing {hint:?} in {msg}");
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn legacy_fallback_and_exec_only_hold_only_the_turn_permit() {
        let dir = tempfile::tempdir().unwrap();
        let (bin, mode) = test_codex(
            dir.path(),
            r#"if [ "$1" = "app-server" ]; then
    echo "unknown subcommand"
    exit 2
fi
echo '{"type":"thread.started","thread_id":"exec-session"}'"#,
        );
        for transport in [
            CodexTransportMode::AppServerFirst,
            CodexTransportMode::ExecOnly,
        ] {
            let adapter = CodexRuntimeAdapter::new()
                .with_concurrency_limits(1, 1)
                .with_transport_mode(transport);
            if transport == CodexTransportMode::ExecOnly {
                // Even an unavailable startup queue must not block exec-only turns.
                adapter.startup_semaphore.close();
            }
            let observed = std::sync::OnceLock::new();
            let on_session = |_: &str| {
                observed
                    .set((
                        adapter.startup_semaphore.available_permits(),
                        adapter.turn_semaphore.available_permits(),
                    ))
                    .unwrap();
            };
            let mut input = test_turn(&bin, &mode);
            input.on_session_discovered = &on_session;
            let outcome = adapter.run_turn(input, &mut false).await.unwrap();
            assert_eq!(outcome.session_id.as_deref(), Some("exec-session"));
            assert_eq!(observed.get(), Some(&(1, 0)));
            assert_eq!(adapter.turn_semaphore.available_permits(), 1);
        }
    }

    #[cfg(unix)]
    async fn check_queued_turns(max_turns: usize) {
        let dir = tempfile::tempdir().unwrap();
        let (bin, mode) = test_codex(
            dir.path(),
            r#"read -r init
echo init >> events
while [ ! -f allow-init ]; do sleep 0.02; done
echo '{"id":1,"result":{}}'
read -r initialized
read -r thread
echo '{"id":2,"result":{"thread":{"id":"s"}}}'
read -r turn
echo running >> events
while [ ! -f finish ]; do sleep 0.02; done
echo done >> events
echo '{"id":3,"result":{"turn":{"status":"completed"}}}'"#,
        );
        let adapter = CodexRuntimeAdapter::new().with_concurrency_limits(1, max_turns);
        let events = || std::fs::read_to_string(dir.path().join("events")).unwrap_or_default();
        let observe = async {
            // The first child can log init before the second turn acquires its permit.
            while adapter.turn_semaphore.available_permits() != 0
                || adapter.startup_semaphore.available_permits() != 0
                || events().is_empty()
            {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            assert_eq!(events(), "init\n");
            std::fs::write(dir.path().join("allow-init"), "").unwrap();
            while events().lines().filter(|s| *s == "running").count() < max_turns {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            assert_eq!(adapter.startup_semaphore.available_permits(), 1);
            assert_eq!(adapter.turn_semaphore.available_permits(), 0);
            std::fs::write(dir.path().join("finish"), "").unwrap();
        };
        let run = || async { adapter.run_turn(test_turn(&bin, &mode), &mut false).await };
        let (one, two, ()) = tokio::time::timeout(Duration::from_secs(8), async {
            tokio::join!(run(), run(), observe)
        })
        .await
        .unwrap_or_else(|_| panic!("turns stalled: {}", events()));
        one.unwrap();
        two.unwrap();
        assert_eq!(adapter.turn_semaphore.available_permits(), max_turns);
        assert_eq!(adapter.startup_semaphore.available_permits(), 1);
        if max_turns == 1 {
            assert_eq!(events(), "init\nrunning\ndone\ninit\nrunning\ndone\n");
        } else {
            assert!(events().ends_with("done\ndone\n"));
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn startup_limit_releases_after_initialize_while_first_turn_runs() {
        check_queued_turns(2).await;
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn turn_limit_queues_second_turn_until_first_finishes() {
        check_queued_turns(1).await;
    }

    #[test]
    fn effective_extra_bin_dirs_reflects_layout_dynamically_and_respects_override_isolation() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("home");
        let codex_home = home.join(".codex");
        let layout = CodexLayout::from_roots(home.clone(), codex_home);

        let runtime = CodexRuntimeAdapter::new().with_layout(layout);
        let dirs = runtime.effective_extra_bin_dirs();
        assert!(dirs.iter().any(|p| p == &home.join(".local").join("bin")));

        let isolated = CodexRuntimeAdapter::new()
            .with_layout(CodexLayout::from_roots(home.clone(), home.join(".codex")))
            .with_binary_override(None, false);
        assert!(isolated.effective_extra_bin_dirs().is_empty());
        assert!(isolated.resolve_codex_binary().is_none());
    }

    #[test]
    fn switching_sessions_restores_original_and_discovered_ids() {
        let (tx, mut rx) = broadcast::channel(16);
        let adapter = CodexRuntimeAdapter::new().with_ui_tx(tx);
        let guard = adapter
            .try_acquire_busy_guard("p", "old", None, false)
            .unwrap();
        assert!(guard.set_actual_session_id("fresh"));
        drop(guard);
        let mut idle = Vec::new();
        while let Ok(WsUiEvent::SessionUpdated(s)) = rx.try_recv() {
            if s.run_state == RunState::Idle {
                idle.push(s.session_id);
            }
        }
        idle.sort();
        assert_eq!(idle, ["fresh", "old"]);
    }

    #[test]
    fn discovery_collision_and_cancellation_release_only_owned_slots() {
        let (tx, mut rx) = broadcast::channel(16);
        let adapter = CodexRuntimeAdapter::new().with_ui_tx(tx);
        let _other = adapter
            .try_acquire_busy_guard("p", "taken", None, false)
            .unwrap();
        let guard = adapter
            .try_acquire_busy_guard("p", "placeholder", None, true)
            .unwrap();
        assert!(guard.set_actual_session_id("first"));
        assert!(guard.set_actual_session_id("second"));
        assert!(guard.set_actual_session_id("first"));
        assert!(!guard.set_actual_session_id("taken"));
        drop(guard);
        assert!(adapter.is_session_busy("p", "taken"));
        for id in ["first", "second", "placeholder"] {
            assert!(!adapter.is_session_busy("p", id));
        }
        for state in [RunState::Busy, RunState::Idle] {
            for id in ["first", "second"] {
                let WsUiEvent::SessionUpdated(s) = rx.try_recv().unwrap() else {
                    panic!()
                };
                assert_eq!(s.session_id, id);
                assert_eq!(s.run_state, state);
            }
        }
        assert!(rx.try_recv().is_err());
    }
}
