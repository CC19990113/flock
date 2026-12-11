//! [`WorkBuddyRuntimeAdapter`] implementing [`flock_core::HarnessRuntimeAdapter`]
//! for all 4 WorkBuddy peers (`workbuddy`, `workbuddy_cli`, `workbuddy_ai`, `workbuddy_ai_cli`).
//!
//! Features:
//! - App peers (`workbuddy`, `workbuddy_ai`) declare `supports_gui = true, supports_cli = false`
//!   and refuse inbound dispatch with an actionable message suggesting the sibling CLI peer
//!   (`workbuddy_cli` / `workbuddy_ai_cli`).
//! - CLI peers (`workbuddy_cli`, `workbuddy_ai_cli`) declare `supports_gui = false,
//!   supports_cli = true, supports_live_stream = true`, executing the built-in CLI launcher
//!   with scoped `--mcp-config <temp_peer_mcp.json>` (RAII cleaned), early `BusySessionGuard`
//!   binding on `system:init` `session_id`, and `sent_via_flock_send` anti-echo.
//! - Merges `FlockStore` sessions with local `workbuddy.db` + `projects/**/*.jsonl`.

use crate::cli_stream::{
    DEFAULT_WORKBUDDY_CLI_TIMEOUT, WorkBuddyCliExec, WorkBuddyCliMode, run_workbuddy_cli,
};
use crate::layout::{WorkBuddyLayout, WorkBuddyMode, WorkBuddyPeer, is_executable_file};
use crate::session_log::{
    fallback_title_from_text, parse_workbuddy_log_file, scan_workbuddy_db_sessions,
    workbuddy_fallback_id,
};
use crate::sessiongraph::{locate_workbuddy_session_log, scan_workbuddy_sessions_with_layout};
use async_trait::async_trait;
use flock_core::paths::{
    flock_addr, flock_home, load_or_create_auth_token, read_auth_token, user_home_dir,
};
use flock_core::{
    AdapterCapabilities, AdapterDispatchOutcome, AdapterDispatchRequest, AdapterRoutingContext,
    ChatMessage, DispatchPreference, HarnessKind, HarnessRuntimeAdapter, HarnessTarget,
    PeerProfile, Result, RunState, SessionFilter, SessionRef, SessionStrategy, WsUiEvent,
    now_unix_ms, now_unix_secs,
};
use flock_sessiongraph::DiscoveredPayload;
use flock_store::FlockStore;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex as StdMutex};
use std::time::Duration;
use tokio::sync::{Notify, broadcast};

/// Cancel-safe RAII guard holding active `(peer_id, session_key)` busy slot(s) (both the
/// initial dispatch key and any mid-flight `system:init`-event `session_id`) and restoring
/// `RunState::Idle` when dropped (including on cancellation or error).
pub struct BusySessionGuard {
    active_sessions: Arc<StdMutex<HashSet<(String, String)>>>,
    key: (String, String),
    peer_id: String,
    workspace_path: Option<String>,
    discovered_sid: Arc<StdMutex<Option<String>>>,
    actual_session_id: Option<String>,
    store: Option<FlockStore>,
    ui_tx: Option<broadcast::Sender<WsUiEvent>>,
    queue_notify: Option<Arc<Notify>>,
    is_new_placeholder: bool,
}

impl BusySessionGuard {
    fn set_actual_session_id(&mut self, sid: String) {
        if !sid.trim().is_empty() {
            self.actual_session_id = Some(sid);
        }
    }

    fn discovered_sid_handle(&self) -> Arc<StdMutex<Option<String>>> {
        Arc::clone(&self.discovered_sid)
    }
}

impl Drop for BusySessionGuard {
    fn drop(&mut self) {
        let disc = self
            .discovered_sid
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();

        {
            let mut set = self
                .active_sessions
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            set.remove(&self.key);
            if let Some(ref sid) = disc {
                set.remove(&(self.peer_id.clone(), sid.clone()));
            }
            if let Some(ref sid) = self.actual_session_id {
                set.remove(&(self.peer_id.clone(), sid.clone()));
            }
        }

        let target_sid = self
            .actual_session_id
            .as_deref()
            .filter(|s| !s.trim().is_empty())
            .or_else(|| disc.as_deref().filter(|s| !s.trim().is_empty()))
            .or_else(|| (!self.is_new_placeholder).then_some(self.key.1.as_str()));

        if let Some(sid) = target_sid {
            emit_session_state_with(
                self.store.as_ref(),
                self.ui_tx.as_ref(),
                &self.peer_id,
                sid,
                self.workspace_path.as_deref(),
                RunState::Idle,
            );
        }

        if let Some(ref notify) = self.queue_notify {
            notify.notify_one();
        }
    }
}

/// Parameterized runtime adapter for all 4 WorkBuddy peers.
pub struct WorkBuddyRuntimeAdapter {
    peer: WorkBuddyPeer,
    layout: WorkBuddyLayout,
    flock_home: PathBuf,
    flock_addr: String,
    store: Option<FlockStore>,
    ui_tx: Option<broadcast::Sender<WsUiEvent>>,
    queue_notify: Option<Arc<Notify>>,
    app_bundle_override: Option<PathBuf>,
    binary_override: Option<PathBuf>,
    search_system_apps: bool,
    cli_timeout: Duration,
    active_sessions: Arc<StdMutex<HashSet<(String, String)>>>,
    /// `(room_id, peer_id) -> latest outbound message timestamp_ms` recorded via `on_outbound_message`.
    sent_via_flock_send: StdMutex<HashMap<(String, String), i64>>,
}

impl WorkBuddyRuntimeAdapter {
    /// Creates a production [`WorkBuddyRuntimeAdapter`] for `peer`, resolving paths from env.
    pub fn new(peer: WorkBuddyPeer) -> Self {
        let layout = WorkBuddyLayout::from_env(peer.variant());
        Self {
            peer,
            layout,
            flock_home: flock_home(),
            flock_addr: flock_addr(),
            store: None,
            ui_tx: None,
            queue_notify: None,
            app_bundle_override: None,
            binary_override: None,
            search_system_apps: true,
            cli_timeout: DEFAULT_WORKBUDDY_CLI_TIMEOUT,
            active_sessions: Arc::new(StdMutex::new(HashSet::new())),
            sent_via_flock_send: StdMutex::new(HashMap::new()),
        }
    }

    pub fn for_peer(peer: WorkBuddyPeer) -> Self {
        Self::new(peer)
    }

    pub fn for_target(target: HarnessTarget) -> Option<Self> {
        WorkBuddyPeer::from_target(target).map(Self::new)
    }

    pub fn workbuddy() -> Self {
        Self::new(WorkBuddyPeer::WorkBuddy)
    }

    pub fn workbuddy_cli() -> Self {
        Self::new(WorkBuddyPeer::WorkBuddyCli)
    }

    pub fn workbuddy_ai() -> Self {
        Self::new(WorkBuddyPeer::WorkBuddyAi)
    }

    pub fn workbuddy_ai_cli() -> Self {
        Self::new(WorkBuddyPeer::WorkBuddyAiCli)
    }

    pub fn all() -> [Self; 4] {
        [
            Self::workbuddy(),
            Self::workbuddy_cli(),
            Self::workbuddy_ai(),
            Self::workbuddy_ai_cli(),
        ]
    }

    pub const fn peer(&self) -> WorkBuddyPeer {
        self.peer
    }

    pub fn layout(&self) -> &WorkBuddyLayout {
        &self.layout
    }

    pub fn with_layout(mut self, layout: WorkBuddyLayout) -> Self {
        self.layout = layout;
        self
    }

    pub fn with_flock_home(mut self, path: PathBuf) -> Self {
        self.flock_home = path;
        self
    }

    pub fn with_flock_addr(mut self, addr: impl Into<String>) -> Self {
        self.flock_addr = addr.into();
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

    pub fn with_app_bundle_override(
        mut self,
        app_bundle: Option<PathBuf>,
        search_system_apps: bool,
    ) -> Self {
        self.app_bundle_override = app_bundle;
        self.search_system_apps = search_system_apps;
        self
    }

    /// Overrides the CLI binary directly (e.g. a stub script in isolated tests) and
    /// sets whether system `/Applications` bundles should still be searched.
    pub fn with_binary_override(
        mut self,
        binary: Option<PathBuf>,
        search_system_apps: bool,
    ) -> Self {
        self.binary_override = binary;
        self.search_system_apps = search_system_apps;
        self
    }

    pub fn with_cli_timeout(mut self, timeout: Duration) -> Self {
        self.cli_timeout = timeout;
        self
    }

    /// Resolves the headless CLI execution target (for `WorkBuddyMode::Cli` peers only).
    pub fn resolve_cli_execution(&self) -> Option<WorkBuddyCliExec> {
        if self.peer.mode() != WorkBuddyMode::Cli {
            return None;
        }
        if let Some(ref bin) = self.binary_override {
            return is_executable_file(bin).then(|| WorkBuddyCliExec::DirectBinary(bin.clone()));
        }
        self.layout
            .resolve_cli_launcher(self.app_bundle_override.as_deref(), self.search_system_apps)
            .map(WorkBuddyCliExec::Launcher)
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
            key,
            peer_id: peer_id.to_string(),
            workspace_path,
            discovered_sid: Arc::new(StdMutex::new(None)),
            actual_session_id: None,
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

    fn scan_local_sessions(&self, peer_id: &str) -> Vec<SessionRef> {
        let discovered = scan_workbuddy_sessions_with_layout(&self.layout);
        if discovered.is_empty() {
            return Vec::new();
        }
        let db_meta_map = scan_workbuddy_db_sessions(&self.layout.workbuddy_db_path());
        let mut out = Vec::with_capacity(discovered.len());

        for d in discovered {
            if let DiscoveredPayload::Preparsed(ref preparsed) = d.payload {
                let updated_at = normalize_unix_secs(preparsed.last_at.max(d.mtime));
                out.push(SessionRef {
                    peer_id: peer_id.to_string(),
                    session_id: preparsed.id.clone(),
                    title: preparsed.title.clone(),
                    workspace_path: (!preparsed.cwd.trim().is_empty())
                        .then(|| preparsed.cwd.clone()),
                    run_state: RunState::Idle,
                    updated_at,
                    summary: preparsed.title.clone(),
                });
                continue;
            }

            let Ok(parsed) = parse_workbuddy_log_file(&d.file_path) else {
                continue;
            };
            let sid = parsed
                .session_id
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
                .unwrap_or_else(|| workbuddy_fallback_id(&d.file_path));
            let db_meta = db_meta_map.get(&sid).or_else(|| db_meta_map.get(&d.id_fallback));

            let title = db_meta
                .and_then(|m| m.effective_title())
                .map(str::to_owned)
                .or_else(|| {
                    parsed
                        .title
                        .as_deref()
                        .map(str::trim)
                        .filter(|t| !t.is_empty())
                        .map(str::to_owned)
                })
                .or_else(|| {
                    parsed
                        .first_user_text
                        .as_deref()
                        .and_then(fallback_title_from_text)
                });
            let workspace_path = if !parsed.cwd.trim().is_empty() {
                Some(parsed.cwd)
            } else if let Some(db_cwd) = db_meta.map(|m| m.cwd.trim()).filter(|s| !s.is_empty()) {
                Some(db_cwd.to_owned())
            } else if !d.workspace_fallback.trim().is_empty() {
                Some(d.workspace_fallback)
            } else {
                None
            };
            let updated_ms = parsed
                .last_at
                .max(db_meta.map(|m| m.updated_at).unwrap_or(0))
                .max(d.mtime);
            let updated_at = normalize_unix_secs(updated_ms);
            let summary = parsed
                .last_assistant_text
                .or(parsed.first_user_text)
                .map(|s| s.chars().take(160).collect());

            out.push(SessionRef {
                peer_id: peer_id.to_string(),
                session_id: sid,
                title,
                workspace_path,
                run_state: RunState::Idle,
                updated_at,
                summary,
            });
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

#[async_trait]
impl HarnessRuntimeAdapter for WorkBuddyRuntimeAdapter {
    fn kind(&self) -> HarnessKind {
        self.peer.harness_kind()
    }

    fn capabilities(&self) -> AdapterCapabilities {
        match self.peer.mode() {
            WorkBuddyMode::App => AdapterCapabilities {
                supports_gui: true,
                supports_cli: false,
                supports_live_stream: false,
                supports_hooks: false,
                supports_native_wait_inbox: false,
            },
            WorkBuddyMode::Cli => AdapterCapabilities {
                supports_gui: false,
                supports_cli: true,
                supports_live_stream: true,
                supports_hooks: false,
                supports_native_wait_inbox: false,
            },
        }
    }

    async fn is_online(&self, peer: &PeerProfile) -> bool {
        if self.peer.mode() == WorkBuddyMode::App {
            return false;
        }
        if peer.permissions.dispatch_preference == DispatchPreference::AppOnly {
            return false;
        }
        self.resolve_cli_execution().is_some()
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
            for mut s in stored {
                s.peer_id = peer.id.clone();
                by_id.insert(s.session_id.clone(), s);
            }
        }

        for local in self.scan_local_sessions(&peer.id) {
            merge_session_entry(&mut by_id, local);
        }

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

        if let Some(idle) = sessions.iter().find(|s| s.run_state == RunState::Idle) {
            return Ok(Some(idle.session_id.clone()));
        }
        if !peer.permissions.allow_new_session
            && let Some(active) = sessions.iter().find(|s| s.run_state != RunState::Offline)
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
        let db_meta_map = scan_workbuddy_db_sessions(&self.layout.workbuddy_db_path());

        for sid in session_ids {
            let busy = self.is_session_busy(&peer.id, sid);
            if let Some(ref store) = self.store
                && let Ok(Some(mut stored)) = store.get_session(&peer.id, sid)
            {
                if busy {
                    stored.run_state = RunState::Busy;
                }
                refreshed.push(stored);
                continue;
            }
            if let Some(path) = locate_workbuddy_session_log(&self.layout.workbuddy_home, sid)
                && let Ok(parsed) = parse_workbuddy_log_file(&path)
            {
                let db_meta = db_meta_map.get(sid);
                let updated_at = normalize_unix_secs(
                    parsed
                        .last_at
                        .max(db_meta.map(|m| m.updated_at).unwrap_or(0)),
                );
                let title = db_meta
                    .and_then(|m| m.effective_title())
                    .map(str::to_owned)
                    .or(parsed.title)
                    .or_else(|| {
                        parsed
                            .first_user_text
                            .as_deref()
                            .and_then(fallback_title_from_text)
                    });
                let workspace_path = if !parsed.cwd.trim().is_empty() {
                    Some(parsed.cwd)
                } else {
                    db_meta
                        .map(|m| m.cwd.trim())
                        .filter(|s| !s.is_empty())
                        .map(str::to_owned)
                };
                refreshed.push(SessionRef {
                    peer_id: peer.id.clone(),
                    session_id: sid.clone(),
                    title,
                    workspace_path,
                    run_state: if busy { RunState::Busy } else { RunState::Idle },
                    updated_at,
                    summary: parsed.last_assistant_text,
                });
            } else if let Some(meta) = db_meta_map.get(sid) {
                refreshed.push(SessionRef {
                    peer_id: peer.id.clone(),
                    session_id: sid.clone(),
                    title: meta.effective_title().map(str::to_owned),
                    workspace_path: (!meta.cwd.trim().is_empty()).then(|| meta.cwd.clone()),
                    run_state: if busy { RunState::Busy } else { RunState::Idle },
                    updated_at: normalize_unix_secs(meta.updated_at.max(meta.created_at)),
                    summary: meta.effective_title().map(str::to_owned),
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
        // GUI App peers (`workbuddy`, `workbuddy_ai`) do not accept headless inbound dispatch;
        // guide callers explicitly to the sibling CLI peer (`workbuddy_cli`, `workbuddy_ai_cli`).
        if self.peer.mode() == WorkBuddyMode::App {
            return Ok(AdapterDispatchOutcome {
                actual_session_id: req.session_key,
                channel: "app".to_string(),
                delivered: false,
                defer_reason: Some(format!(
                    "{} GUI app has no headless inbound dispatch protocol (`supports_cli=false`); dispatch to sibling CLI peer `{}` instead.",
                    self.peer.display_name(),
                    self.peer.sibling_cli().peer_id()
                )),
                direct_reply: None,
            });
        }

        if req.peer.permissions.dispatch_preference == DispatchPreference::AppOnly {
            return Ok(AdapterDispatchOutcome {
                actual_session_id: req.session_key,
                channel: "app".to_string(),
                delivered: false,
                defer_reason: Some(format!(
                    "{} is a headless CLI peer (`supports_gui=false`); switch dispatch_preference to cli_only or app_first.",
                    self.peer.display_name()
                )),
                direct_reply: None,
            });
        }

        let Some(exec) = self.resolve_cli_execution() else {
            return Ok(AdapterDispatchOutcome {
                actual_session_id: req.session_key,
                channel: "cli".to_string(),
                delivered: false,
                defer_reason: Some(format!(
                    "{} built-in CLI launcher (`Electron` + `app.asar.unpacked/cli/bin/codebuddy`) not found inside {}",
                    self.peer.display_name(),
                    self.peer.variant().app_bundle_name()
                )),
                direct_reply: None,
            });
        };

        let cwd = resolve_dispatch_cwd(&req, &self.layout.workbuddy_home);
        let Some(mut guard) = self.try_acquire_busy_guard(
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
                    "{} session '{}' is currently busy",
                    self.peer.display_name(),
                    req.session_key
                )),
                direct_reply: None,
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

        let token = read_auth_token(&self.flock_home)
            .or_else(|| load_or_create_auth_token(&self.flock_home).ok());
        let prompt = format_dispatch_prompt(&req);
        let mode = if req.is_new_session {
            WorkBuddyCliMode::New { cwd: cwd.clone() }
        } else {
            WorkBuddyCliMode::Resume {
                session_id: req.session_key.clone(),
                cwd: cwd.clone(),
            }
        };

        let first_msg = req.messages.first();
        let discovered_handle = guard.discovered_sid_handle();
        let active_sessions_ref = Arc::clone(&self.active_sessions);
        let peer_id_cb = req.peer.id.clone();
        let cwd_cb = cwd.clone();
        let store_cb = self.store.clone();
        let ui_tx_cb = self.ui_tx.clone();
        let on_session_discovered = move |sid: &str| {
            let trimmed = sid.trim();
            if trimmed.is_empty() {
                return;
            }
            {
                let mut disc = discovered_handle.lock().unwrap_or_else(|e| e.into_inner());
                *disc = Some(trimmed.to_string());
            }
            {
                let mut set = active_sessions_ref
                    .lock()
                    .unwrap_or_else(|e| e.into_inner());
                set.insert((peer_id_cb.clone(), trimmed.to_string()));
            }
            emit_session_state_with(
                store_cb.as_ref(),
                ui_tx_cb.as_ref(),
                &peer_id_cb,
                trimmed,
                cwd_cb.as_deref(),
                RunState::Busy,
            );
        };

        let outcome = run_workbuddy_cli(
            &exec,
            &self.layout,
            &mode,
            &prompt,
            &req.peer.id,
            &req.session_key,
            &self.flock_addr,
            token.as_deref(),
            Some(req.room_id.clone()),
            first_msg.map(|m| m.id.clone()),
            self.ui_tx.as_ref(),
            Some(&on_session_discovered),
            self.cli_timeout,
        )
        .await?;

        let actual_session_id = outcome
            .session_id
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| {
                if req.is_new_session {
                    format!("{}-{}", self.peer.peer_id(), uuid::Uuid::new_v4())
                } else {
                    req.session_key.clone()
                }
            });
        guard.set_actual_session_id(actual_session_id.clone());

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

fn resolve_dispatch_cwd(req: &AdapterDispatchRequest, workbuddy_home: &Path) -> Option<String> {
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
            locate_workbuddy_session_log(workbuddy_home, &req.session_key)
                .and_then(|p| parse_workbuddy_log_file(&p).ok())
                .map(|parsed| parsed.cwd)
                .filter(|s| !s.trim().is_empty())
        } else {
            None
        }
    })
    .or_else(|| Some(user_home_dir().to_string_lossy().into_owned()))
}

fn format_dispatch_prompt(req: &AdapterDispatchRequest) -> String {
    let mut out = format!("[Flock room={}]", req.room_id);
    if let Some(ref ws) = req.caller_workspace {
        out.push_str(&format!(" [caller_workspace={ws}]"));
    }
    for m in &req.messages {
        out.push_str(&format!(
            "\n\nFrom {} (msg_id={}):\n{}",
            m.from_peer, m.id, m.content
        ));
        if !m.attachments.is_empty() {
            out.push_str("\nAttachments:");
            for att in &m.attachments {
                out.push_str(&format!("\n- {}", att.name));
                if let Some(ref uri) = att.uri {
                    out.push_str(&format!(" ({uri})"));
                }
            }
        }
    }
    out
}

fn normalize_unix_secs(ts: i64) -> i64 {
    if ts > 100_000_000_000 {
        ts / 1_000
    } else {
        ts
    }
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

fn normalize_ws_cmp(path: &str) -> String {
    let mut norm = path.trim().replace('\\', "/");
    while norm.len() > 1 && norm.ends_with('/') {
        norm.pop();
    }
    if cfg!(any(windows, target_os = "macos")) {
        norm.to_ascii_lowercase()
    } else {
        norm
    }
}

fn workspace_matches(session_ws: &str, target_ws: &str) -> bool {
    let a = normalize_ws_cmp(session_ws);
    let b = normalize_ws_cmp(target_ws);
    !a.is_empty() && a == b
}

fn apply_session_filter(sessions: &mut Vec<SessionRef>, filter: &SessionFilter) {
    if let Some(ref ws) = filter.workspace_path {
        let needle = ws.trim();
        if !needle.is_empty() {
            sessions.retain(|s| {
                s.workspace_path
                    .as_deref()
                    .is_some_and(|w| workspace_matches(w, needle))
            });
        }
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
