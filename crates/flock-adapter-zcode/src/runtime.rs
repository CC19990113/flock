//! [`ZCodeRuntimeAdapter`] implementing [`flock_core::HarnessRuntimeAdapter`].
//!
//! Features:
//! - Dual-capability declaration (`supports_gui: true`, `supports_cli: true`,
//!   `supports_live_stream: true`); `zcode://` deeplinks cannot auto-submit or stream output,
//!   so incoming turns execute via headless `zcode` CLI or bundled `ZCode.app` + `glm/zcode.cjs`,
//!   and `DispatchPreference::AppOnly` defers cleanly with an explicit explanation.
//! - Merges `FlockStore` sessions with strictly read-only `<zcode_home>/cli/db/db.sqlite`
//!   sessions.
//! - Workspace-aligned `resolve_auto_session` routing (never hijacks another workspace's session).
//! - Cancel-safe RAII [`BusySessionGuard`] tracking in-flight dispatches, binding `sessionId`
//!   early on the first stream event, and restoring `RunState::Idle` even on drop.
//! - Anti-echo (`skip_stdout_if_sent_via_flock_send` via tool result tracking,
//!   `on_outbound_message`, and `FlockStore` room history).

use crate::cli_stream::{DEFAULT_ZCODE_CLI_TIMEOUT, ZCodeCliMode, run_zcode_cli};
use crate::layout::{
    ZCODE_PEER_ID, ZCodeCliCommand, ZCodeLayout, is_executable_file,
    resolve_bundle_resources_from_root, workspace_path_key,
};
use crate::session_log::{ZCodeDbError, session_workspace, wal_path, with_snapshot};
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

type ActiveSessions = Arc<StdMutex<HashSet<(String, String)>>>;

/// Cancel-safe RAII guard holding active `(peer_id, session_key)` busy slot(s) and restoring
/// `RunState::Idle` when dropped (including on cancellation or error).
pub struct BusySessionGuard {
    active_sessions: ActiveSessions,
    owned_keys: StdMutex<Vec<(String, String)>>,
    peer_id: String,
    workspace_path: Option<String>,
    store: Option<FlockStore>,
    ui_tx: Option<broadcast::Sender<WsUiEvent>>,
    queue_notify: Option<Arc<Notify>>,
    is_new_placeholder: bool,
}

tokio::task_local! {
    /// The Hub scopes this callback to one dispatch attempt, independent of UI listeners.
    pub static SESSION_DISCOVERED: Arc<dyn Fn(&str) + Send + Sync>;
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
            let _ = SESSION_DISCOVERED.try_with(|report| report(sid));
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

type SessionScanCache = StdMutex<
    Option<(
        std::time::Instant,
        Vec<(PathBuf, i64, i64)>,
        Vec<SessionRef>,
    )>,
>;

/// Runtime adapter for ZCode (`ZCode.app` + headless `zcode` / `zcode.cjs`).
pub struct ZCodeRuntimeAdapter {
    layout: ZCodeLayout,
    store: Option<FlockStore>,
    ui_tx: Option<broadcast::Sender<WsUiEvent>>,
    queue_notify: Option<Arc<Notify>>,
    binary_override: Option<PathBuf>,
    search_system_path: bool,
    path_env: Option<String>,
    cli_timeout: Duration,
    active_sessions: ActiveSessions,
    sent_via_flock_send: StdMutex<HashMap<(String, String), i64>>,
    scan_cache: Arc<SessionScanCache>,
}

impl Default for ZCodeRuntimeAdapter {
    fn default() -> Self {
        Self::new()
    }
}

impl ZCodeRuntimeAdapter {
    /// Creates a production [`ZCodeRuntimeAdapter`] resolving layout and `PATH` from env.
    pub fn new() -> Self {
        let layout = ZCodeLayout::from_env();
        Self {
            layout,
            store: None,
            ui_tx: None,
            queue_notify: None,
            binary_override: None,
            search_system_path: true,
            path_env: std::env::var("PATH").ok(),
            cli_timeout: flock_core::resolve_cli_idle_timeout(DEFAULT_ZCODE_CLI_TIMEOUT),
            active_sessions: Arc::new(StdMutex::new(HashSet::new())),
            sent_via_flock_send: StdMutex::new(HashMap::new()),
            scan_cache: Arc::new(StdMutex::new(None)),
        }
    }

    pub fn with_layout(mut self, layout: ZCodeLayout) -> Self {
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

    /// Overrides the ZCode CLI binary path (and disables system PATH/bundle lookup when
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
            self.layout.app_bundle_dir = None;
        }
        self
    }

    pub fn with_cli_timeout(mut self, timeout: Duration) -> Self {
        self.cli_timeout = timeout;
        self
    }

    pub fn layout(&self) -> &ZCodeLayout {
        &self.layout
    }

    /// Resolves the headless ZCode CLI command (`binary_override`, standalone `zcode`, or bundled
    /// `ZCode` + `zcode.cjs`).
    pub fn resolve_zcode_cli(&self) -> Option<ZCodeCliCommand> {
        if let Some(ref bin) = self.binary_override {
            if !is_executable_file(bin) {
                return None;
            }
            if let Some((executable, zcode_cjs, bundled_builtin_config)) =
                resolve_bundle_resources_from_root(bin)
            {
                return Some(ZCodeCliCommand::BundledElectron {
                    executable,
                    zcode_cjs,
                    bundled_builtin_config,
                });
            }
            return Some(ZCodeCliCommand::Standalone {
                executable: bin.clone(),
            });
        }
        if !self.search_system_path {
            return None;
        }
        let path_os = self.path_env.as_ref().map(std::ffi::OsString::from);
        self.layout.find_zcode_cli(path_os.as_ref(), &[], true)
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

    fn stat_stamp(path: &std::path::Path) -> (PathBuf, i64, i64) {
        let meta = std::fs::metadata(path).ok();
        let mtime = meta
            .as_ref()
            .and_then(|m| m.modified().ok())
            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
            .map(|d| d.as_millis() as i64)
            .unwrap_or(-1);
        let size = meta.map(|m| m.len() as i64).unwrap_or(-1);
        (path.to_path_buf(), mtime, size)
    }

    fn scan_local_sessions_cached(
        layout: &ZCodeLayout,
        peer_id: &str,
        scan_cache: &SessionScanCache,
    ) -> Vec<SessionRef> {
        let db = layout.cli_db_path();
        let wal = wal_path(&db);
        let fp = vec![Self::stat_stamp(&db), Self::stat_stamp(&wal)];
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
        let fresh = match Self::scan_local_sessions_uncached(layout, peer_id) {
            Ok(sessions) => sessions,
            Err(error) => {
                tracing::warn!(%error, "ZCode session list unavailable");
                return Vec::new();
            }
        };
        if let Ok(mut guard) = scan_cache.lock() {
            *guard = Some((std::time::Instant::now(), fp, fresh.clone()));
        }
        fresh
    }

    fn scan_local_sessions_uncached(
        layout: &ZCodeLayout,
        peer_id: &str,
    ) -> std::result::Result<Vec<SessionRef>, ZCodeDbError> {
        with_snapshot(&layout.cli_db_path(), |reader| {
            let snap = reader.snapshot()?;
            if snap.sessions.is_empty() {
                return Ok(Vec::new());
            }
            let summaries = reader.summaries().unwrap_or_else(|error| {
                tracing::warn!(%error, "ZCode session summaries unavailable");
                HashMap::new()
            });
            Ok(snap
                .sessions
                .into_iter()
                .map(|s| {
                    let updated_at = normalize_epoch_secs(s.time_updated.max(s.time_created));
                    let workspace_path = (!s.cwd.trim().is_empty()).then_some(s.cwd);
                    let summary = summaries.get(&s.id).cloned();
                    SessionRef {
                        peer_id: peer_id.to_string(),
                        session_id: s.id,
                        title: s.title,
                        workspace_path,
                        run_state: RunState::Idle,
                        updated_at,
                        summary,
                        stalled: false,
                        busy_since: None,
                    }
                })
                .collect())
        })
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
impl HarnessRuntimeAdapter for ZCodeRuntimeAdapter {
    fn kind(&self) -> HarnessKind {
        HarnessKind::ZCode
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

    async fn is_online(&self, _peer: &PeerProfile) -> bool {
        self.resolve_zcode_cli().is_some()
    }

    async fn can_push_inbound(&self, _peer: &PeerProfile) -> bool {
        self.resolve_zcode_cli().is_some()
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
        .unwrap_or_else(|error| {
            tracing::warn!(%error, "ZCode session list worker failed");
            Vec::new()
        });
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
        let mut pending = Vec::new();
        let mut refreshed: Vec<_> = session_ids
            .iter()
            .enumerate()
            .map(|(index, sid)| {
                let session = self
                    .store
                    .as_ref()
                    .and_then(|store| store.get_session(&peer.id, sid).ok().flatten());
                if session.is_none() {
                    pending.push((index, sid.clone()));
                }
                session
            })
            .collect();

        if !pending.is_empty() {
            let db_path = self.layout.cli_db_path();
            let peer_id = peer.id.clone();
            let local = tokio::task::spawn_blocking(move || {
                with_snapshot(&db_path, |reader| {
                    let mut sessions = Vec::with_capacity(pending.len());
                    for (index, sid) in &pending {
                        let parsed = match reader.parse_by_id(sid) {
                            Ok(Some(data)) => data,
                            Ok(None) => continue,
                            Err(error) => {
                                tracing::warn!(%error, "ZCode session refresh failed");
                                continue;
                            }
                        };
                        sessions.push((
                            *index,
                            SessionRef {
                                peer_id: peer_id.clone(),
                                session_id: sid.clone(),
                                title: parsed.title,
                                workspace_path: (!parsed.cwd.is_empty()).then_some(parsed.cwd),
                                run_state: RunState::Idle,
                                updated_at: normalize_epoch_secs(
                                    parsed.last_at.max(parsed.created_at),
                                ),
                                summary: parsed.summary_text,
                                stalled: false,
                                busy_since: None,
                            },
                        ));
                    }
                    Ok(sessions)
                })
            })
            .await;
            match local {
                Ok(Ok(sessions)) => {
                    for (index, session) in sessions {
                        refreshed[index] = Some(session);
                    }
                }
                Ok(Err(error)) => tracing::warn!(%error, "ZCode refresh unavailable"),
                Err(error) => tracing::warn!(%error, "ZCode refresh worker failed"),
            }
        }
        let mut sessions: Vec<_> = refreshed.into_iter().flatten().collect();
        for session in &mut sessions {
            if session.run_state == RunState::WaitingApproval {
                continue;
            }
            if self.is_session_busy(&peer.id, &session.session_id) {
                session.run_state = RunState::Busy;
            } else if session.run_state == RunState::Busy {
                // A restarted Hub has no live dispatch for this persisted Busy state.
                session.run_state = RunState::Idle;
                session.stalled = false;
                session.busy_since = None;
            }
        }
        Ok(sessions)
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
        if flock_core::validate_model_override(req.model.as_deref())?.is_some() {
            return Err(flock_core::FlockError::InvalidRequest(
                "zcode does not support per-invocation --model override (CLI 0.18.4 has no --model flag); omit `model` to keep the configured default"
                    .to_string(),
            ));
        }
        if req.peer.permissions.dispatch_preference == DispatchPreference::AppOnly {
            return Ok(AdapterDispatchOutcome {
                actual_session_id: req.session_key,
                channel: "app".to_string(),
                delivered: false,
                defer_reason: Some(
                    "ZCode (`zcode://`) does not support GUI auto-submit or output streaming; switch dispatch_preference to app_first or cli_only so incoming turns execute via headless `zcode` / `zcode.cjs` CLI"
                        .to_string(),
                ),
                direct_reply: None,
                token_usage: None,
            });
        }

        let Some(cli_cmd) = self.resolve_zcode_cli() else {
            return Ok(AdapterDispatchOutcome {
                actual_session_id: req.session_key,
                channel: "cli".to_string(),
                delivered: false,
                defer_reason: Some(
                    "ZCode CLI (`zcode` or bundled `ZCode.app` `zcode.cjs`) not found".to_string(),
                ),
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
                    "ZCode session '{}' is currently busy",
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
            ZCodeCliMode::New { cwd: cwd.clone() }
        } else {
            ZCodeCliMode::Resume {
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
        let outcome = run_zcode_cli(
            &cli_cmd,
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
        )
        .await?;

        let actual_session_id = outcome
            .session_id
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| {
                if req.is_new_session {
                    format!("{ZCODE_PEER_ID}-{}", uuid::Uuid::new_v4())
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

fn resolve_dispatch_cwd(req: &AdapterDispatchRequest, layout: &ZCodeLayout) -> Option<String> {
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
            session_workspace(&layout.cli_db_path(), &req.session_key)
        } else {
            None
        }
    })
    .or_else(|| Some(user_home_dir().to_string_lossy().into_owned()))
}

fn normalize_epoch_secs(ts: i64) -> i64 {
    if ts > 100_000_000_000 { ts / 1_000 } else { ts }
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
    let key = workspace_path_key(a);
    !key.is_empty() && key == workspace_path_key(b)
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
        let peer = store.get_peer(ZCODE_PEER_ID).unwrap().unwrap();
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
        let peer = store.get_peer(ZCODE_PEER_ID).unwrap().unwrap();
        let adapter = ZCodeRuntimeAdapter::new()
            .with_layout(ZCodeLayout::from_roots(tmp.path(), tmp.path()))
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
        let adapter = ZCodeRuntimeAdapter::new().with_ui_tx(tx);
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
        let adapter = ZCodeRuntimeAdapter::new().with_ui_tx(tx);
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

    #[tokio::test]
    async fn dispatch_rejects_explicit_model_override() {
        let adapter = ZCodeRuntimeAdapter::new();
        let err = adapter
            .dispatch(AdapterDispatchRequest {
                peer: PeerProfile {
                    id: "zcode".to_string(),
                    display_name: "ZCode".to_string(),
                    aliases: vec![],
                    harness_kind: HarnessKind::ZCode,
                    capabilities: vec![],
                    description: String::new(),
                    endpoint: flock_core::PeerEndpoint::Local,
                    permissions: flock_core::PeerPermissions::default(),
                },
                room_id: "room-1".to_string(),
                session_key: "sess-1".to_string(),
                strategy: SessionStrategy::Auto,
                messages: vec![],
                caller_workspace: None,
                is_new_session: false,
                timeout_secs: None,
                model: Some("my-model-1".to_string()),
            })
            .await
            .unwrap_err();
        assert!(matches!(err, flock_core::FlockError::InvalidRequest(_)));
    }
}
