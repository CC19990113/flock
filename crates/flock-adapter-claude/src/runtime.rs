//! [`ClaudeRuntimeAdapter`] implementing [`flock_core::HarnessRuntimeAdapter`].
//!
//! Features:
//! - Dual-capability declaration (`supports_gui: true`, `supports_cli: true`,
//!   `supports_live_stream: true`); Claude.app has no external window injection protocol, so
//!   incoming turns execute via headless `claude` CLI sharing `~/.claude/projects/` sessions, and
//!   `DispatchPreference::AppOnly` defers cleanly with an explicit explanation.
//! - Merges `FlockStore` sessions with local `~/.claude/projects/**/*.jsonl` session metadata.
//! - Workspace-aligned `resolve_auto_session` routing (never hijacks another workspace's session).
//! - Cancel-safe RAII [`BusySessionGuard`] tracking in-flight dispatches, binding `session_id`
//!   early on the `init` stream event, and restoring `RunState::Idle` even on cancellation/drop.
//! - Anti-echo (`sentViaFlockSend` tracking via both `on_outbound_message` and `FlockStore` room
//!   history) to suppress duplicate stdout `direct_reply` when `flock_send` already posted.

use crate::cli_stream::{ClaudeCliMode, DEFAULT_CLAUDE_CLI_TIMEOUT, run_claude_cli};
use crate::layout::{CLAUDE_PEER_ID, ClaudeLayout};
use crate::session_log::{SUBAGENT_SEPARATOR, fallback_title_from_text, parse_claude_log_file};
use crate::sessiongraph::{locate_claude_session_log, scan_claude_sessions};
use crate::workspace::{normalize_workspace, workspace_key};
use async_trait::async_trait;
use flock_core::paths::user_home_dir;
use flock_core::{
    AdapterCapabilities, AdapterDispatchOutcome, AdapterDispatchRequest, AdapterRoutingContext,
    ChatMessage, DispatchPreference, HarnessKind, HarnessRuntimeAdapter, PeerProfile, Result,
    RunState, SessionFilter, SessionRef, SessionStrategy, WsUiEvent, now_unix_ms, now_unix_secs,
};
use flock_store::FlockStore;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex as StdMutex};
use std::time::Duration;
use tokio::sync::{Notify, broadcast};

type SessionFileCache = StdMutex<HashMap<PathBuf, (i64, i64, SessionRef)>>;

/// Cancel-safe RAII guard holding active `(peer_id, session_key)` busy slot(s) (both the
/// initial dispatch key and any mid-flight `init`-event `session_id`) and restoring
/// `RunState::Idle` when dropped (including on cancellation or error).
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

impl ClaudeRuntimeAdapter {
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

/// Runtime adapter for Claude (`Claude.app` outbound + headless `claude` CLI inbound).
pub struct ClaudeRuntimeAdapter {
    layout: ClaudeLayout,
    store: Option<FlockStore>,
    ui_tx: Option<broadcast::Sender<WsUiEvent>>,
    queue_notify: Option<Arc<Notify>>,
    binary_override: Option<PathBuf>,
    search_system_path: bool,
    path_env: Option<String>,
    cli_timeout: Duration,
    active_sessions: Arc<StdMutex<HashSet<(String, String)>>>,
    /// `(room_id, peer_id) -> latest outbound message timestamp_ms` recorded via `on_outbound_message`.
    sent_via_flock_send: StdMutex<HashMap<(String, String), i64>>,
    /// Incremental parse cache keyed by JSONL file path: `(mtime_ms, size_bytes, session_ref)`.
    session_file_cache: Arc<SessionFileCache>,
}

impl ClaudeRuntimeAdapter {
    /// Creates a production [`ClaudeRuntimeAdapter`] resolving `$CLAUDE_CONFIG_DIR` and `PATH` from env.
    pub fn new() -> Self {
        let layout = ClaudeLayout::from_env();
        Self {
            layout,
            store: None,
            ui_tx: None,
            queue_notify: None,
            binary_override: None,
            search_system_path: true,
            path_env: std::env::var("PATH").ok(),
            cli_timeout: flock_core::resolve_cli_idle_timeout(DEFAULT_CLAUDE_CLI_TIMEOUT),
            active_sessions: Arc::new(StdMutex::new(HashSet::new())),
            sent_via_flock_send: StdMutex::new(HashMap::new()),
            session_file_cache: Arc::new(StdMutex::new(HashMap::new())),
        }
    }

    pub fn with_layout(mut self, layout: ClaudeLayout) -> Self {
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

    /// Overrides the `claude` binary path (and disables system PATH lookup when `search_system_path` is false).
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

    pub fn layout(&self) -> &ClaudeLayout {
        &self.layout
    }

    fn effective_extra_bin_dirs(&self) -> Vec<PathBuf> {
        if !self.search_system_path {
            return Vec::new();
        }
        // Recompute dynamically so binaries/extensions installed after daemon start are found immediately.
        self.layout.claude_bin_search_dirs()
    }

    /// Resolves the `claude` executable path, honoring `binary_override` first.
    pub fn resolve_claude_binary(&self) -> Option<PathBuf> {
        if let Some(ref bin) = self.binary_override {
            return crate::layout::is_executable_file(bin).then(|| bin.clone());
        }
        if !self.search_system_path {
            return None;
        }
        let extra_bin_dirs = self.effective_extra_bin_dirs();
        self.layout
            .find_claude_binary(self.path_env.as_deref(), &extra_bin_dirs, true)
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
        layout: &ClaudeLayout,
        peer_id: &str,
        file_cache: &SessionFileCache,
    ) -> Vec<SessionRef> {
        let discovered = scan_claude_sessions(&layout.claude_home);
        if discovered.is_empty() {
            if let Ok(mut guard) = file_cache.lock() {
                guard.clear();
            }
            return Vec::new();
        }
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
                out.push(cloned);
                continue;
            }
            let Ok(parsed) = parse_claude_log_file(&d.file_path) else {
                continue;
            };
            let sid = parsed.effective_id(&d.id_fallback);

            let title = parsed
                .title
                .as_deref()
                .map(str::trim)
                .filter(|t| !t.is_empty())
                .map(str::to_owned)
                .or_else(|| {
                    parsed
                        .first_user_text
                        .as_deref()
                        .and_then(fallback_title_from_text)
                });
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

            let item = SessionRef {
                peer_id: peer_id.to_string(),
                session_id: sid,
                title,
                workspace_path,
                run_state: RunState::Idle,
                updated_at,
                summary,

                stalled: false,
                busy_since: None,
            };
            if let Some(guard) = cache_guard.as_mut() {
                guard.insert(d.file_path, (d.mtime, d.size, item.clone()));
            }
            out.push(item);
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

impl Default for ClaudeRuntimeAdapter {
    fn default() -> Self {
        Self::new()
    }
}

#[async_trait]
impl HarnessRuntimeAdapter for ClaudeRuntimeAdapter {
    fn kind(&self) -> HarnessKind {
        HarnessKind::Claude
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
        self.resolve_claude_binary().is_some()
    }

    async fn can_push_inbound(&self, _peer: &PeerProfile) -> bool {
        // Claude Code supports headless inbound CLI dispatch.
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
                s.workspace_path = s.workspace_path.as_deref().and_then(normalize_workspace);
                by_id.insert(s.session_id.clone(), s);
            }
        }

        // 2. Merge local ~/.claude/projects/**/*.jsonl metadata (incrementally cached off-runtime)
        let layout = self.layout.clone();
        let peer_id_owned = peer.id.clone();
        let file_cache = Arc::clone(&self.session_file_cache);
        let locals = tokio::task::spawn_blocking(move || {
            Self::scan_local_sessions_cached(&layout, &peer_id_owned, &file_cache)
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
        let mut sessions = self.list_sessions(peer, &SessionFilter::default()).await?;
        // Child transcript identities are searchable but are not CLI resume IDs.
        sessions.retain(|s| !s.session_id.contains(SUBAGENT_SEPARATOR));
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
            if !peer.permissions.allow_new_session
                && let Some(any_match) = sessions.iter().find(|s| {
                    s.run_state != RunState::Offline
                        && s.workspace_path
                            .as_deref()
                            .is_some_and(|w| workspace_matches(w, ws))
                })
            {
                return Ok(Some(any_match.session_id.clone()));
            }
            return Ok(None);
        }

        // No caller workspace: never hijack an unrelated Idle session when a fresh
        // session may be spawned instead.
        if peer.permissions.allow_new_session {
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
        let mut refreshed = Vec::new();
        for sid in session_ids {
            let busy = self.is_session_busy(&peer.id, sid);
            if let Some(ref store) = self.store
                && let Ok(Some(mut stored)) = store.get_session(&peer.id, sid)
            {
                stored.workspace_path = stored
                    .workspace_path
                    .as_deref()
                    .and_then(normalize_workspace);
                if busy && stored.run_state != RunState::WaitingApproval {
                    stored.run_state = RunState::Busy;
                } else if stored.run_state == RunState::Busy {
                    // A restarted Hub has no live dispatch for this persisted Busy state.
                    stored.run_state = RunState::Idle;
                    stored.stalled = false;
                    stored.busy_since = None;
                }
                refreshed.push(stored);
                continue;
            }
            if let Some(path) = locate_claude_session_log(&self.layout.claude_home, sid)
                && let Ok(parsed) = parse_claude_log_file(&path)
            {
                let updated_at = if parsed.last_at > 100_000_000_000 {
                    parsed.last_at / 1_000
                } else {
                    parsed.last_at
                };
                let title = parsed.title.or_else(|| {
                    parsed
                        .first_user_text
                        .as_deref()
                        .and_then(fallback_title_from_text)
                });
                refreshed.push(SessionRef {
                    peer_id: peer.id.clone(),
                    session_id: sid.clone(),
                    title,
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
                    "Claude.app has no external window injection protocol; switch dispatch_preference to app_first or cli_only so incoming turns run via Claude Code CLI sharing ~/.claude/projects/"
                        .to_string(),
                ),
                direct_reply: None,
                token_usage: None,
            });
        }

        if !req.is_new_session && req.session_key.contains(SUBAGENT_SEPARATOR) {
            return Ok(AdapterDispatchOutcome {
                actual_session_id: req.session_key,
                channel: "cli".to_string(),
                delivered: false,
                defer_reason: Some(
                    "Claude subagent transcripts cannot be resumed independently".to_string(),
                ),
                direct_reply: None,
                token_usage: None,
            });
        }

        let Some(claude_bin) = self.resolve_claude_binary() else {
            return Ok(AdapterDispatchOutcome {
                actual_session_id: req.session_key,
                channel: "cli".to_string(),
                delivered: false,
                defer_reason: Some("Claude Code CLI (`claude`) binary not found".to_string()),
                direct_reply: None,
                token_usage: None,
            });
        };

        let cwd = resolve_dispatch_cwd(&req, &self.layout.claude_home);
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
                    "Claude session '{}' is currently busy",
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

        let prompt = format_dispatch_prompt(&req);
        let mode = if req.is_new_session {
            let title = match &req.strategy {
                SessionStrategy::New { title, .. } => title.clone(),
                _ => None,
            };
            ClaudeCliMode::New {
                title,
                cwd: cwd.clone(),
            }
        } else {
            ClaudeCliMode::Resume {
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

        let effective_timeout = req
            .timeout_secs
            .map(Duration::from_secs)
            .unwrap_or(self.cli_timeout);
        let model = flock_core::validate_model_override(req.model.as_deref())?;
        let outcome = run_claude_cli(
            &claude_bin,
            &search_dirs,
            &mode,
            &prompt,
            &req.peer.id,
            &req.session_key,
            Some(req.room_id.clone()),
            first_msg.map(|m| m.id.clone()),
            self.ui_tx.as_ref(),
            Some(&on_session_discovered),
            effective_timeout,
            req.peer.permissions.skip_permissions,
            model.as_deref(),
        )
        .await?;

        let actual_session_id = outcome
            .session_id
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| {
                if req.is_new_session {
                    format!("{CLAUDE_PEER_ID}-{}", uuid::Uuid::new_v4())
                } else {
                    req.session_key.clone()
                }
            });
        if !guard.set_actual_session_id(&actual_session_id) {
            return Err(flock_core::FlockError::Internal(
                "returned session is already active".into(),
            ));
        }

        // Anti-echo (`skip_stdout_if_sent_via_flock_send`): if Claude already posted into the
        // room via `flock_send` during this turn, suppress duplicate stdout `direct_reply`.
        let direct_reply =
            if self.was_sent_via_flock_send(&req.room_id, &req.peer.id, dispatch_started_at) {
                None
            } else {
                outcome.reply_text
            };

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

fn resolve_dispatch_cwd(req: &AdapterDispatchRequest, claude_home: &Path) -> Option<String> {
    match &req.strategy {
        SessionStrategy::New { cwd, .. } => cwd.as_deref().and_then(normalize_workspace),
        _ => None,
    }
    .or_else(|| {
        req.caller_workspace
            .as_deref()
            .and_then(normalize_workspace)
    })
    .or_else(|| {
        if !req.is_new_session {
            locate_claude_session_log(claude_home, &req.session_key)
                .and_then(|p| parse_claude_log_file(&p).ok())
                .map(|parsed| parsed.cwd)
                .filter(|s| !s.trim().is_empty())
        } else {
            None
        }
    })
    .or_else(|| Some(user_home_dir().to_string_lossy().into_owned()))
}

fn prompt_field(value: &str) -> String {
    value.replace('\r', "\\r").replace('\n', "\\n")
}

fn format_dispatch_prompt(req: &AdapterDispatchRequest) -> String {
    let room_id = prompt_field(&req.room_id);
    let mut out = format!("[Flock room={room_id}]");
    if let Some(ref ws) = req.caller_workspace {
        out.push_str(&format!(" [caller_workspace={}]", prompt_field(ws)));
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
    matches!((workspace_key(a), workspace_key(b)), (Some(a), Some(b)) if a == b)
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
        let needle = q.trim().to_ascii_lowercase();
        sessions.retain(|s| {
            s.session_id.to_ascii_lowercase().contains(&needle)
                || s.title
                    .as_deref()
                    .is_some_and(|t| t.to_ascii_lowercase().contains(&needle))
                || s.workspace_path
                    .as_deref()
                    .is_some_and(|w| w.to_ascii_lowercase().contains(&needle))
                || s.summary
                    .as_deref()
                    .is_some_and(|sum| sum.to_ascii_lowercase().contains(&needle))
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

    if let Some(offset) = filter.offset
        && offset > 0
    {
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

    #[test]
    fn dispatch_prompt_includes_reply_routing_instructions() {
        let store = FlockStore::open_in_memory().unwrap();
        let peer = store.get_peer(CLAUDE_PEER_ID).unwrap().unwrap();
        let prompt = format_dispatch_prompt(&AdapterDispatchRequest {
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
                from_peer: "antigravity".to_string(),
                from_session: Some("sender-sid".to_string()),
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
        });

        assert!(prompt.contains("From antigravity (session=sender-sid, msg_id=msg-1):"));
        assert!(prompt.contains("room_id=\"room-1\""));
        assert!(prompt.contains("reply_to=\"msg-1\""));
        assert!(prompt.contains("targets=[{\"peer_id\": \"antigravity\"}]"));
        assert!(prompt.contains("{\"kind\":\"existing\",\"session_id\":\"sender-sid\"}"));
        assert!(prompt.contains("Never pass {\"kind\":\"new\"} for a reply."));
    }

    #[tokio::test]
    async fn refresh_recovers_only_orphaned_busy_sessions() {
        let tmp = tempfile::tempdir().unwrap();
        let store = FlockStore::open_in_memory().unwrap();
        let peer = store.get_peer(CLAUDE_PEER_ID).unwrap().unwrap();
        let adapter = ClaudeRuntimeAdapter::new()
            .with_layout(ClaudeLayout::from_roots(tmp.path(), tmp.path()))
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
    fn effective_extra_bin_dirs_reflects_layout_dynamically_and_respects_override_isolation() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("home");
        let claude_home = home.join(".claude");
        let layout = ClaudeLayout::from_roots(home.clone(), claude_home);

        let runtime = ClaudeRuntimeAdapter::new().with_layout(layout);
        let dirs = runtime.effective_extra_bin_dirs();
        assert!(dirs.iter().any(|p| p == &home.join(".local").join("bin")));

        let isolated = ClaudeRuntimeAdapter::new()
            .with_layout(ClaudeLayout::from_roots(home.clone(), home.join(".claude")))
            .with_binary_override(None, false);
        assert!(isolated.effective_extra_bin_dirs().is_empty());
        assert!(isolated.resolve_claude_binary().is_none());
    }

    #[test]
    fn switching_sessions_restores_original_and_discovered_ids() {
        let (tx, mut rx) = broadcast::channel(16);
        let adapter = ClaudeRuntimeAdapter::new().with_ui_tx(tx);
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
        let adapter = ClaudeRuntimeAdapter::new().with_ui_tx(tx);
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
