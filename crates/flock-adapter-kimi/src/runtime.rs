//! [`KimiRuntimeAdapter`] implementing [`flock_core::HarnessRuntimeAdapter`].
//!
//! Features:
//! - CLI-first headless streaming (`supports_gui: false`, `supports_cli: true`,
//!   `supports_live_stream: true`); `DispatchPreference::AppOnly` defers cleanly with an
//!   explicit explanation since Kimi Code has no GUI auto-submit / app-only dispatch channel.
//! - Merges `FlockStore` sessions with strictly read-only `<kimi_home>` (`session_index.jsonl`,
//!   `sessions/*/*/state.json`, `wire.jsonl`) and legacy `~/.kimi/sessions/` fallback.
//! - Workspace-aligned `resolve_auto_session` routing (never hijacks another workspace's session).
//! - Cancel-safe RAII [`BusySessionGuard`] tracking in-flight dispatches, binding `session_id`
//!   early on `session.started`, and restoring `RunState::Idle` even on drop.
//! - Dual echo suppression (`outcome.sent_via_flock_send` from `mcp__flock__flock_send` tool
//!   result + `on_outbound_message` / `FlockStore` room history).

use crate::cli_stream::{DEFAULT_KIMI_CLI_TIMEOUT, KimiCliMode, run_kimi_cli};
use crate::layout::{KIMI_PEER_ID, KimiLayout, is_executable_file, is_windows_batch_file};
use crate::session_log::{
    display_text, parse_kimi_log_file, read_kimi_session_index, read_kimi_session_index_checked,
    read_kimi_session_state, session_dir_from_log_path,
};
use crate::sessiongraph::{list_local_kimi_sessions, locate_kimi_session_log};
use crate::workspace::workspace_matches;
use async_trait::async_trait;
use flock_core::paths::user_home_dir;
use flock_core::{
    AdapterCapabilities, AdapterDispatchOutcome, AdapterDispatchRequest, AdapterRoutingContext,
    ChatMessage, DispatchPreference, HarnessKind, HarnessRuntimeAdapter, PeerProfile, Result,
    RunState, SessionFilter, SessionRef, SessionStrategy, WsUiEvent, now_unix_ms, now_unix_secs,
};
use flock_store::FlockStore;
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::{Arc, Mutex as StdMutex};
use std::time::Duration;
use tokio::sync::{Notify, broadcast};

/// Cancel-safe RAII guard holding active `(peer_id, session_key)` busy slot(s) and restoring
/// `RunState::Idle` when dropped (including on cancellation or error).
pub struct BusySessionGuard {
    active_sessions: Arc<StdMutex<HashSet<(String, String)>>>,
    owned_keys: StdMutex<Vec<(String, String)>>,
    peer_id: String,
    workspace_path: Option<String>,
    store: Option<FlockStore>,
    ui_tx: Option<broadcast::Sender<WsUiEvent>>,
    queue_notify: Option<Arc<Notify>>,
    is_new_placeholder: bool,
}

impl BusySessionGuard {
    fn claim_session(&self, sid: &str) -> bool {
        let key = (self.peer_id.clone(), sid.to_owned());
        if sid.is_empty()
            || !self
                .active_sessions
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .insert(key.clone())
        {
            return false;
        }
        self.owned_keys
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(key);
        true
    }

    fn on_session_discovered(&self, sid: &str) {
        let sid = sid.trim();
        if self.claim_session(sid) {
            emit_session_state_with(
                self.store.as_ref(),
                self.ui_tx.as_ref(),
                &self.peer_id,
                sid,
                self.workspace_path.as_deref(),
                RunState::Busy,
            );
        }
    }
}

impl Drop for BusySessionGuard {
    fn drop(&mut self) {
        let keys = self.owned_keys.get_mut().unwrap_or_else(|e| e.into_inner());
        // Publish Idle before releasing ownership so a newer Busy cannot be overwritten.
        for (peer_id, sid) in keys.iter().skip(usize::from(self.is_new_placeholder)) {
            emit_session_state_with(
                self.store.as_ref(),
                self.ui_tx.as_ref(),
                peer_id,
                sid,
                self.workspace_path.as_deref(),
                RunState::Idle,
            );
        }
        {
            let mut active = self
                .active_sessions
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            for key in keys {
                active.remove(key);
            }
        }

        if let Some(ref notify) = self.queue_notify {
            notify.notify_one();
        }
    }
}

type SessionScanCache = StdMutex<Option<(std::time::Instant, (i64, i64), Vec<SessionRef>)>>;

/// Runtime adapter for Kimi Code CLI (`MoonshotAI/kimi-code`).
pub struct KimiRuntimeAdapter {
    layout: KimiLayout,
    store: Option<FlockStore>,
    ui_tx: Option<broadcast::Sender<WsUiEvent>>,
    queue_notify: Option<Arc<Notify>>,
    binary_override: Option<PathBuf>,
    search_system_path: bool,
    path_env: Option<String>,
    cli_timeout: Duration,
    active_sessions: Arc<StdMutex<HashSet<(String, String)>>>,
    sent_via_flock_send: StdMutex<HashMap<(String, String), i64>>,
    scan_cache: Arc<SessionScanCache>,
}

impl Default for KimiRuntimeAdapter {
    fn default() -> Self {
        Self::new()
    }
}

impl KimiRuntimeAdapter {
    /// Creates a production [`KimiRuntimeAdapter`] resolving layout and `PATH` from env.
    pub fn new() -> Self {
        let layout = KimiLayout::from_env();
        Self {
            layout,
            store: None,
            ui_tx: None,
            queue_notify: None,
            binary_override: None,
            search_system_path: true,
            path_env: std::env::var("PATH").ok(),
            cli_timeout: flock_core::resolve_cli_idle_timeout(DEFAULT_KIMI_CLI_TIMEOUT),
            active_sessions: Arc::new(StdMutex::new(HashSet::new())),
            sent_via_flock_send: StdMutex::new(HashMap::new()),
            scan_cache: Arc::new(StdMutex::new(None)),
        }
    }

    pub fn with_layout(mut self, layout: KimiLayout) -> Self {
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

    /// Overrides the Kimi CLI binary path (and disables system PATH lookup when
    /// `search_system_path` is false).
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

    pub fn layout(&self) -> &KimiLayout {
        &self.layout
    }

    /// Resolves the headless `kimi` CLI executable path.
    pub fn resolve_kimi_cli(&self) -> Option<PathBuf> {
        if let Some(ref bin) = self.binary_override {
            return (is_executable_file(bin) || (cfg!(windows) && is_windows_batch_file(bin) && bin.is_file()))
                .then(|| bin.clone());
        }
        if !self.search_system_path {
            return None;
        }
        let path_os = self.path_env.as_ref().map(std::ffi::OsString::from);
        self.layout.find_cli(path_os.as_ref(), &[], true)
    }

    /// Returns `true` if `(peer_id, session_key)` currently has an in-flight dispatch.
    pub fn is_session_busy(&self, peer_id: &str, session_key: &str) -> bool {
        self.active_sessions
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .contains(&(peer_id.to_string(), session_key.to_string()))
    }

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
            owned_keys: StdMutex::new(vec![key]),
            peer_id: peer_id.to_string(),
            workspace_path,
            store: self.store.clone(),
            ui_tx: self.ui_tx.clone(),
            queue_notify: self.queue_notify.clone(),
            is_new_placeholder,
        })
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
        layout: &KimiLayout,
        peer_id: &str,
        scan_cache: &SessionScanCache,
    ) -> Vec<SessionRef> {
        let root = layout.sessions_dir();
        let meta = std::fs::metadata(&root).ok();
        let fp = (
            meta.as_ref()
                .and_then(|m| m.modified().ok())
                .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                .map(|d| d.as_millis() as i64)
                .unwrap_or(-1),
            meta.map(|m| m.len() as i64).unwrap_or(-1),
        );
        if let Ok(guard) = scan_cache.lock()
            && let Some((ts, cached_fp, sessions)) = guard.as_ref()
            && ts.elapsed() < Duration::from_secs(10)
            && *cached_fp == fp
        {
            return sessions
                .iter()
                .map(|s| {
                    let mut c = s.clone();
                    c.peer_id = peer_id.to_string();
                    c
                })
                .collect();
        }
        let fresh: Vec<SessionRef> = list_local_kimi_sessions(layout)
            .into_iter()
            .map(|s| SessionRef {
                peer_id: peer_id.to_string(),
                session_id: s.session_id,
                title: s.title,
                workspace_path: s.workspace_path,
                run_state: RunState::Idle,
                updated_at: normalize_epoch_secs(s.updated_at_ms),
                summary: s.summary,
            
                stalled: false,
                busy_since: None,
            })
            .collect();
        if let Ok(mut guard) = scan_cache.lock() {
            *guard = Some((std::time::Instant::now(), fp, fresh.clone()));
        }
        fresh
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

#[async_trait]
impl HarnessRuntimeAdapter for KimiRuntimeAdapter {
    fn kind(&self) -> HarnessKind {
        HarnessKind::Kimi
    }

    fn capabilities(&self) -> AdapterCapabilities {
        AdapterCapabilities {
            supports_gui: false,
            supports_cli: true,
            supports_live_stream: true,
            supports_hooks: false,
            supports_native_wait_inbox: false,
            supports_pull_inbox: true,
        }
    }

    async fn is_online(&self, _peer: &PeerProfile) -> bool {
        self.resolve_kimi_cli().is_some()
    }

    async fn can_push_inbound(&self, _peer: &PeerProfile) -> bool {
        self.resolve_kimi_cli().is_some()
    }

    async fn list_sessions(
        &self,
        peer: &PeerProfile,
        filter: &SessionFilter,
    ) -> Result<Vec<SessionRef>> {
        let mut by_id: HashMap<String, SessionRef> = HashMap::new();

        if let Some(ref store) = self.store
            && let Ok(stored) = store.list_sessions(Some(&peer.id))
        {
            for s in stored {
                merge_session_entry(&mut by_id, s);
            }
        }

        let layout = self.layout.clone();
        let peer_id_owned = peer.id.clone();
        let scan_cache = Arc::clone(&self.scan_cache);
        let locals = tokio::task::spawn_blocking(move || {
            Self::scan_local_sessions_cached(&layout, &peer_id_owned, &scan_cache)
        })
        .await
        .unwrap_or_default();
        for local in locals {
            merge_session_entry(&mut by_id, local);
        }

        let mut sessions: Vec<SessionRef> = by_id.into_values().collect();
        for s in &mut sessions {
            if self.is_session_busy(&peer.id, &s.session_id) {
                s.run_state = RunState::Busy;
            }
        }

        apply_session_filter(&mut sessions, filter);
        Ok(sessions)
    }

    async fn resolve_auto_session(
        &self,
        peer: &PeerProfile,
        ctx: &AdapterRoutingContext,
    ) -> Result<Option<String>> {
        let sessions = self.list_sessions(peer, &SessionFilter::default()).await?;
        let target_ws = ctx
            .caller_workspace
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty());

        if let Some(ws) = target_ws {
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
        if let Some(active) = sessions.iter().find(|s| s.run_state != RunState::Offline)
        {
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
        let index = read_kimi_session_index(&self.layout.kimi_home);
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
                refreshed.push(stored);
                continue;
            }
            if let Some(log_path) = locate_kimi_session_log(&self.layout, sid) {
                let sdir = session_dir_from_log_path(&log_path);
                let state = sdir.as_deref().and_then(read_kimi_session_state);
                let parsed = if log_path.extension().is_some_and(|ext| ext == "jsonl") {
                    parse_kimi_log_file(&log_path).ok()
                } else {
                    None
                };
                let workspace_path = state
                    .as_ref()
                    .and_then(|s| s.cwd.clone())
                    .or_else(|| {
                        index
                            .get(sid)
                            .map(|e| e.work_dir.clone())
                            .filter(|s| !s.trim().is_empty())
                    })
                    .or_else(|| {
                        parsed
                            .as_ref()
                            .map(|p| p.cwd.clone())
                            .filter(|s| !s.trim().is_empty())
                    });
                let title = state
                    .as_ref()
                    .and_then(|s| s.title.clone())
                    .or_else(|| parsed.as_ref()?.title.as_deref().map(display_text));
                let summary = parsed
                    .as_ref()
                    .and_then(|p| p.last_assistant_text.as_deref())
                    .map(display_text)
                    .or_else(|| state.as_ref().and_then(|s| s.last_prompt.clone()));
                let ts_ms = state
                    .as_ref()
                    .map(|s| s.updated_at.max(s.created_at))
                    .unwrap_or(0)
                    .max(parsed.as_ref().map(|p| p.last_at).unwrap_or(0));
                refreshed.push(SessionRef {
                    peer_id: peer.id.clone(),
                    session_id: sid.clone(),
                    title,
                    workspace_path,
                    run_state: if busy { RunState::Busy } else { RunState::Idle },
                    updated_at: normalize_epoch_secs(ts_ms),
                    summary,
                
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
                    "Kimi Code does not support GUI auto-submit or app-only dispatch; switch dispatch_preference to cli_only or app_first so incoming turns execute via headless `kimi` CLI"
                        .to_string(),
                ),
                direct_reply: None,
                token_usage: None,
            });
        }

        let Some(cli_bin) = self.resolve_kimi_cli() else {
            return Ok(AdapterDispatchOutcome {
                actual_session_id: req.session_key,
                channel: "cli".to_string(),
                delivered: false,
                defer_reason: Some("Kimi Code CLI (`kimi`) not found".to_string()),
                direct_reply: None,
                token_usage: None,
            });
        };

        let cwd = resolve_dispatch_cwd(&req, &self.layout);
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
                    "Kimi Code session '{}' is currently busy",
                    req.session_key
                )),
                direct_reply: None,
                token_usage: None,
            });
        };

        let dispatch_started_at = now_unix_ms();
        let pre_index_ids = if req.is_new_session {
            snapshot_session_ids(&self.layout)
        } else {
            None
        };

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
            KimiCliMode::New { cwd: cwd.clone() }
        } else {
            KimiCliMode::Resume {
                session_id: req.session_key.clone(),
                cwd: cwd.clone(),
            }
        };

        let first_msg = req.messages.first();
        let on_session_discovered = |sid: &str| guard.on_session_discovered(sid);

        let effective_timeout = req
            .timeout_secs
            .map(Duration::from_secs)
            .unwrap_or(self.cli_timeout);

        let model = flock_core::validate_model_override(req.model.as_deref())?;
        let outcome = run_kimi_cli(
            &cli_bin,
            &self.layout,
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
            .or_else(|| {
                discover_new_session_from_index(
                    &self.layout,
                    pre_index_ids.as_ref(),
                    cwd.as_deref(),
                )
            })
            .unwrap_or_else(|| {
                if req.is_new_session {
                    format!("{KIMI_PEER_ID}-{}", uuid::Uuid::new_v4())
                } else {
                    req.session_key.clone()
                }
            });
        guard.claim_session(actual_session_id.trim());

        let direct_reply = if outcome.sent_via_flock_send
            || self.was_sent_via_flock_send(&req.room_id, &req.peer.id, dispatch_started_at)
        {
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

fn snapshot_session_ids(layout: &KimiLayout) -> Option<HashSet<String>> {
    Some(
        read_kimi_session_index_checked(&layout.kimi_home)?
            .into_keys()
            .collect(),
    )
}

fn discover_new_session_from_index(
    layout: &KimiLayout,
    pre_existing: Option<&HashSet<String>>,
    cwd: Option<&str>,
) -> Option<String> {
    let pre_existing = pre_existing?;
    let post_index = read_kimi_session_index_checked(&layout.kimi_home)?;
    // A truncated or replaced append-only index cannot establish identity.
    if !pre_existing.iter().all(|id| post_index.contains_key(id)) {
        return None;
    }
    let mut candidates = post_index.into_values().filter(|entry| {
        !pre_existing.contains(&entry.session_id)
            && cwd.is_none_or(|target| workspace_matches(&entry.work_dir, target))
    });
    let first = candidates.next()?;
    candidates.next().is_none().then_some(first.session_id)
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

fn resolve_dispatch_cwd(req: &AdapterDispatchRequest, layout: &KimiLayout) -> Option<String> {
    match &req.strategy {
        SessionStrategy::New { cwd, .. } => cwd
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string),
        _ => None,
    }
    .or_else(|| {
        req.caller_workspace
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
    })
    .or_else(|| {
        if !req.is_new_session {
            let index = read_kimi_session_index(&layout.kimi_home);
            if let Some(e) = index.get(&req.session_key)
                && !e.work_dir.trim().is_empty()
            {
                return Some(e.work_dir.clone());
            }
            if let Some(log_path) = locate_kimi_session_log(layout, &req.session_key) {
                if let Some(sdir) = session_dir_from_log_path(&log_path)
                    && let Some(st) = read_kimi_session_state(&sdir)
                    && let Some(c) = st.cwd.filter(|s| !s.trim().is_empty())
                {
                    return Some(c);
                }
                if log_path.extension().is_some_and(|ext| ext == "jsonl")
                    && let Ok(parsed) = parse_kimi_log_file(&log_path)
                    && !parsed.cwd.trim().is_empty()
                {
                    return Some(parsed.cwd);
                }
            }
            None
        } else {
            None
        }
    })
    .or_else(|| Some(user_home_dir().to_string_lossy().into_owned()))
}

fn normalize_epoch_secs(ts: i64) -> i64 {
    if ts > 100_000_000_000 {
        ts / 1_000
    } else {
        ts
    }
}

fn format_dispatch_prompt(req: &AdapterDispatchRequest) -> String {
    let mut out = format!("[Flock room={}]", req.room_id);
    if let Some(ref ws) = req.caller_workspace {
        out.push_str(&format!(" [caller_workspace={ws}]"));
    }
    for (index, m) in req.messages.iter().enumerate() {
        let from_session = m
            .from_session
            .as_deref()
            .filter(|sid| !sid.trim().is_empty());
        if let Some(sid) = from_session {
            out.push_str(&format!(
                "\n\nFrom {} (session={}, msg_id={}):\n{}",
                m.from_peer, sid, m.id, m.content
            ));
        } else {
            out.push_str(&format!(
                "\n\nFrom {} (msg_id={}):\n{}",
                m.from_peer, m.id, m.content
            ));
        }
        if !m.attachments.is_empty() {
            out.push_str("\nAttachments:");
            for att in &m.attachments {
                out.push_str(&format!("\n- {}", att.name));
                if let Some(ref uri) = att.uri {
                    out.push_str(&format!(" ({uri})"));
                }
            }
        }
        if index + 1 == req.messages.len() {
            let reply_peer = if m.from_peer.eq_ignore_ascii_case("human")
                || m.from_peer
                    .trim()
                    .to_ascii_lowercase()
                    .starts_with("remote:")
            {
                "human"
            } else {
                m.from_peer.as_str()
            };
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
                req.room_id, m.id, reply_peer, session_hint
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
mod busy_tests {
    use super::*;

    #[test]
    fn dispatch_prompt_includes_reply_routing_instructions() {
        let store = FlockStore::open_in_memory().unwrap();
        let peer = store.get_peer(KIMI_PEER_ID).unwrap().unwrap();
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
        let peer = store.get_peer(KIMI_PEER_ID).unwrap().unwrap();
        let adapter = KimiRuntimeAdapter::new()
            .with_layout(KimiLayout::from_roots(tmp.path(), tmp.path()))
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
    fn final_sid_cannot_release_another_dispatch() {
        let (tx, mut rx) = broadcast::channel(8);
        let adapter = KimiRuntimeAdapter::new().with_ui_tx(tx);
        let owner = adapter
            .try_acquire_busy_guard("peer", "held", None, false)
            .unwrap();
        let guard = adapter
            .try_acquire_busy_guard("peer", "placeholder", None, true)
            .unwrap();
        guard.on_session_discovered("held");
        assert!(!guard.claim_session("held"));
        drop(guard);
        assert!(adapter.is_session_busy("peer", "held"));
        assert!(!adapter.is_session_busy("peer", "placeholder"));
        assert!(rx.try_recv().is_err());
        drop(owner);
        assert!(!adapter.is_session_busy("peer", "held"));
    }

    #[test]
    fn drop_releases_every_owned_sid_once() {
        let (tx, mut rx) = broadcast::channel(8);
        let adapter = KimiRuntimeAdapter::new().with_ui_tx(tx);
        let guard = adapter
            .try_acquire_busy_guard("peer", "original", None, false)
            .unwrap();
        for sid in ["first", "second", "first"] {
            guard.on_session_discovered(sid);
            assert!(adapter.is_session_busy("peer", sid));
        }
        assert!(guard.claim_session("final"));
        drop(guard);
        for sid in ["original", "first", "second", "final"] {
            assert!(!adapter.is_session_busy("peer", sid));
        }
        for (sid, state) in [
            ("first", RunState::Busy),
            ("second", RunState::Busy),
            ("original", RunState::Idle),
            ("first", RunState::Idle),
            ("second", RunState::Idle),
            ("final", RunState::Idle),
        ] {
            let WsUiEvent::SessionUpdated(session) = rx.try_recv().unwrap() else {
                panic!("expected session state");
            };
            assert_eq!(session.session_id, sid);
            assert_eq!(session.run_state, state);
        }
        assert!(rx.try_recv().is_err());
    }
}

#[cfg(test)]
mod index_tests {
    use super::*;
    use std::fs;

    #[test]
    fn incomplete_index_on_either_side_disables_recovery() {
        let dir = tempfile::tempdir().unwrap();
        let layout = KimiLayout::from_kimi_home(dir.path());
        fs::create_dir_all(dir.path().join("sessions/one")).unwrap();
        let index = dir.path().join("session_index.jsonl");
        let missing = snapshot_session_ids(&layout);
        fs::write(&index, "").unwrap();
        let empty = snapshot_session_ids(&layout);
        assert!(empty.as_ref().unwrap().is_empty());
        let row = r#"{"sessionId":"one","sessionDir":"sessions/one","workDir":"/repo"}"#;
        fs::write(&index, format!("{row}\n{{")).unwrap();
        let partial = snapshot_session_ids(&layout);
        assert!(partial.is_none());
        assert!(read_kimi_session_index(dir.path()).contains_key("one"));
        let recover = |ids| discover_new_session_from_index(&layout, ids, Some("/repo"));
        assert_eq!(recover(empty.as_ref()), None);
        fs::write(&index, row).unwrap();
        assert_eq!(recover(missing.as_ref()), None);
        assert_eq!(recover(partial.as_ref()), None);
        assert_eq!(recover(empty.as_ref()).as_deref(), Some("one"));
    }

    #[test]
    fn recovery_requires_one_new_session_in_the_requested_workspace() {
        let dir = tempfile::tempdir().unwrap();
        let layout = KimiLayout::from_kimi_home(dir.path());
        let index = dir.path().join("session_index.jsonl");
        let row = |sid: &str, cwd: &str| {
            let session = format!("sessions/{sid}");
            fs::create_dir_all(dir.path().join(&session)).unwrap();
            format!(
                "{}\n",
                serde_json::json!({"sessionId":sid,"sessionDir":session,"workDir":cwd})
            )
        };
        let old = row("old", "/repo");
        let other = row("other", "/other");
        let first = row("first", "/repo");
        let second = row("second", "/repo");
        fs::write(&index, &old).unwrap();
        let before = snapshot_session_ids(&layout);
        let recover = |cwd| discover_new_session_from_index(&layout, before.as_ref(), cwd);
        fs::write(&index, format!("{old}{other}")).unwrap();
        assert_eq!(recover(Some("/repo")), None);
        fs::write(&index, format!("{old}{other}{first}")).unwrap();
        assert_eq!(recover(Some("/repo")).as_deref(), Some("first"));
        assert_eq!(recover(None), None);
        fs::write(&index, format!("{old}{first}{second}")).unwrap();
        assert_eq!(recover(Some("/repo")), None);
    }
}
