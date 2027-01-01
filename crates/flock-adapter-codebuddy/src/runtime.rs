//! [`CodeBuddyRuntimeAdapter`] implementing [`flock_core::HarnessRuntimeAdapter`]
//! across both unified dual-mode CodeBuddy peers (`codebuddy_cn`, `codebuddy`).
//!
//! Features:
//! - Dual-capability declaration (`supports_gui: true`, `supports_cli: true`,
//!   `supports_live_stream: true`): CodeBuddy Desktop IDE has no external window prompt injection
//!   protocol, so `DispatchPreference::AppOnly` defers cleanly, while `AppFirst` and `CliOnly`
//!   dispatch via headless CLI (`buddycn --cli -- -p ...` or standalone `codebuddy` / `cbc`),
//!   dynamically probing `--cli` / `-p` capability before spawning (never hanging or crashing on
//!   older `CodeBuddy.app` `1.106.1` `buddy`) and omitting `--mcp-config` when `buddycn --cli`
//!   already gets `mcpServers.flock` via `codebuddy-ide-host-mcp-proxy` (otherwise supplying an
//!   ephemeral RAII `--mcp-config` file).
//! - Merges `FlockStore` sessions with shared `~/.codebuddy/projects/**/*.jsonl` + strictly
//!   read-only `~/.codebuddy/codebuddy.db`.
//! - Workspace-aligned `resolve_auto_session` routing (never hijacks another workspace's session).
//! - Cancel-safe RAII [`BusySessionGuard`] tracking in-flight dispatches, binding `session_id`
//!   early on the `system:init` stream event, and restoring `RunState::Idle` on drop.
//! - Anti-echo (`sent_via_flock_send` tracking via both `on_outbound_message` and `FlockStore` room
//!   history) to suppress duplicate stdout `direct_reply` when `flock_send` already posted.

use crate::cli_stream::{CodeBuddyCliMode, DEFAULT_CODEBUDDY_CLI_TIMEOUT, run_codebuddy_cli};
use crate::layout::{
    CodeBuddyLayout, CodeBuddyVariant, is_executable_file, probe_cli_capability_with_dirs,
};
use crate::session_log::{
    codebuddy_fallback_id, fallback_title_from_text, parse_codebuddy_log_file,
    read_codebuddy_db_snapshot,
};
use crate::sessiongraph::{locate_codebuddy_session_log, scan_codebuddy_sessions_and_snapshot};
use async_trait::async_trait;
use flock_core::paths::{flock_home, read_auth_token, user_home_dir};
use flock_core::{
    AdapterCapabilities, AdapterDispatchOutcome, AdapterDispatchRequest, AdapterRoutingContext,
    ChatMessage, DispatchPreference, HarnessKind, HarnessRuntimeAdapter, PeerProfile, Result,
    RunState, SessionFilter, SessionRef, SessionStrategy, WsUiEvent, now_unix_ms, now_unix_secs,
};
use flock_sessiongraph::DiscoveredPayload;
use flock_store::FlockStore;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex as StdMutex};
use std::time::Duration;
use tokio::sync::{Notify, broadcast};

/// Cancel-safe RAII guard holding active `(peer_id, session_key)` busy slot(s) (both the
/// initial dispatch key and any mid-flight `init`-event `session_id`) and restoring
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

type CachedSessionScan = (
    std::time::Instant,
    Vec<(PathBuf, i64, i64)>,
    Vec<SessionRef>,
);

/// Parameterized runtime adapter for both unified CodeBuddy peers.
pub struct CodeBuddyRuntimeAdapter {
    variant: CodeBuddyVariant,
    layout: CodeBuddyLayout,
    flock_home: PathBuf,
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
    scan_cache: Arc<StdMutex<Option<CachedSessionScan>>>,
}

impl CodeBuddyRuntimeAdapter {
    /// Creates a production [`CodeBuddyRuntimeAdapter`] for `variant` resolving layout and `PATH` from env.
    pub fn new(variant: CodeBuddyVariant) -> Self {
        Self {
            variant,
            layout: CodeBuddyLayout::from_env(),
            flock_home: flock_home(),
            store: None,
            ui_tx: None,
            queue_notify: None,
            binary_override: None,
            search_system_path: true,
            path_env: std::env::var("PATH").ok(),
            cli_timeout: flock_core::resolve_cli_idle_timeout(DEFAULT_CODEBUDDY_CLI_TIMEOUT),
            active_sessions: Arc::new(StdMutex::new(HashSet::new())),
            sent_via_flock_send: StdMutex::new(HashMap::new()),
            scan_cache: Arc::new(StdMutex::new(None)),
        }
    }

    pub fn cn() -> Self {
        Self::new(CodeBuddyVariant::Cn)
    }

    pub fn all() -> [Self; 1] {
        [Self::cn()]
    }

    pub fn with_layout(mut self, layout: CodeBuddyLayout) -> Self {
        self.layout = layout;
        self
    }

    pub fn with_flock_home(mut self, flock_home: impl Into<PathBuf>) -> Self {
        self.flock_home = flock_home.into();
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

    /// Overrides the CLI binary path (and disables system PATH lookup when `search_system_path` is false).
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

    pub const fn variant(&self) -> CodeBuddyVariant {
        self.variant
    }

    pub fn layout(&self) -> &CodeBuddyLayout {
        &self.layout
    }

    fn effective_extra_bin_dirs(&self) -> Vec<PathBuf> {
        if !self.search_system_path {
            return Vec::new();
        }
        self.layout.all_bin_search_dirs(self.variant)
    }

    /// Resolves the CLI executable for this variant, honoring `binary_override` first.
    pub fn resolve_cli_binary(&self) -> Option<PathBuf> {
        if let Some(ref bin) = self.binary_override {
            return is_executable_file(bin).then(|| bin.clone());
        }
        if !self.search_system_path {
            return None;
        }
        let extra_bin_dirs = self.effective_extra_bin_dirs();
        self.layout.find_cli_binary(
            self.variant,
            self.path_env.as_deref(),
            &extra_bin_dirs,
            true,
        )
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

    fn stat_stamp(path: &Path) -> (PathBuf, i64, i64) {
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
        layout: &CodeBuddyLayout,
        peer_id: &str,
        scan_cache: &StdMutex<Option<CachedSessionScan>>,
    ) -> Vec<SessionRef> {
        let db = layout.db_path();
        let mut wal = db.as_os_str().to_owned();
        wal.push("-wal");
        let wal = PathBuf::from(wal);
        let fp = vec![
            Self::stat_stamp(&db),
            Self::stat_stamp(&wal),
            Self::stat_stamp(&layout.projects_dir()),
        ];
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
        let fresh = Self::scan_local_sessions_uncached(layout, peer_id);
        if let Ok(mut guard) = scan_cache.lock() {
            *guard = Some((std::time::Instant::now(), fp, fresh.clone()));
        }
        fresh
    }

    fn scan_local_sessions_uncached(layout: &CodeBuddyLayout, peer_id: &str) -> Vec<SessionRef> {
        let (outcome, db_snap) = scan_codebuddy_sessions_and_snapshot(layout);
        let discovered = outcome.items;
        let mut out = Vec::with_capacity(discovered.len());
        for d in discovered {
            match d.payload {
                DiscoveredPayload::Preparsed(parsed) => {
                    let updated_ms = parsed.last_at.max(d.mtime);
                    let updated_at = normalize_epoch_secs(updated_ms);
                    let workspace_path =
                        (!parsed.cwd.trim().is_empty()).then_some(parsed.cwd);
                    let summary = parsed
                        .entries
                        .iter()
                        .rev()
                        .find(|e| e.kind == "assistant" || e.kind == "user")
                        .map(|e| e.text.chars().take(160).collect());
                    out.push(SessionRef {
                        peer_id: peer_id.to_string(),
                        session_id: parsed.id,
                        title: parsed.title,
                        workspace_path,
                        run_state: RunState::Idle,
                        updated_at,
                        summary,
                    
                        stalled: false,
                        busy_since: None,
                    });
                }
                DiscoveredPayload::File(path) => {
                    let Ok(parsed) = parse_codebuddy_log_file(&path) else {
                        continue;
                    };
                    let sid = parsed
                        .session_id
                        .as_deref()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(str::to_owned)
                        .unwrap_or_else(|| codebuddy_fallback_id(&path));
                    let db_conv = db_snap.by_id.get(&sid).or_else(|| {
                        db_snap
                            .runtime_to_conv_id
                            .get(&sid)
                            .and_then(|cid| db_snap.by_id.get(cid))
                    });
                    let title = parsed
                        .title
                        .as_deref()
                        .map(str::trim)
                        .filter(|t| !t.is_empty())
                        .map(str::to_owned)
                        .or_else(|| db_conv.and_then(|c| c.title.clone()))
                        .or_else(|| {
                            parsed
                                .first_user_text
                                .as_deref()
                                .and_then(fallback_title_from_text)
                        });
                    let workspace_path = if !parsed.cwd.trim().is_empty() {
                        Some(parsed.cwd)
                    } else if let Some(c) = db_conv.filter(|c| !c.cwd.trim().is_empty()) {
                        Some(c.cwd.clone())
                    } else if !d.workspace_fallback.trim().is_empty() {
                        Some(d.workspace_fallback)
                    } else {
                        None
                    };
                    let updated_ms = parsed
                        .last_at
                        .max(d.mtime)
                        .max(db_conv.map_or(0, |c| c.last_message_at));
                    let updated_at = normalize_epoch_secs(updated_ms);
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
                    
                        stalled: false,
                        busy_since: None,
                    });
                }
                _ => {}
            }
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
impl HarnessRuntimeAdapter for CodeBuddyRuntimeAdapter {
    fn kind(&self) -> HarnessKind {
        self.variant.harness_kind()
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
        self.resolve_cli_binary().is_some()
    }

    async fn can_push_inbound(&self, peer: &PeerProfile) -> bool {
        if peer.permissions.dispatch_preference == DispatchPreference::AppOnly {
            return false;
        }
        let Some(cli_bin) = self.resolve_cli_binary() else {
            return false;
        };
        let search_dirs = self.search_dirs();
        probe_cli_capability_with_dirs(&cli_bin, &search_dirs).supports_headless()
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

        // 2. Merge shared ~/.codebuddy/projects/**/*.jsonl + read-only codebuddy.db (cached off-runtime)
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
        let sessions = self.list_sessions(peer, &SessionFilter::default()).await?;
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
        let db_snap = read_codebuddy_db_snapshot(&self.layout.db_path());
        let mut refreshed = Vec::new();
        for sid in session_ids {
            let stored = self
                .store
                .as_ref()
                .and_then(|store| store.get_session(&peer.id, sid).ok().flatten());
            let busy = self.is_session_busy(&peer.id, sid);
            if let Some(mut stored) = stored {
                if busy {
                    stored.run_state = RunState::Busy;
                } else if stored.run_state == RunState::Busy {
                    // A Hub crash can leave Busy persisted after the dispatch guard is gone.
                    stored.run_state = RunState::Idle;
                    stored.stalled = false;
                    stored.busy_since = None;
                }
                refreshed.push(stored);
                continue;
            }
            if let Some(path) = locate_codebuddy_session_log(&self.layout.codebuddy_home, sid)
                && let Ok(parsed) = parse_codebuddy_log_file(&path)
            {
                let updated_at = normalize_epoch_secs(parsed.last_at);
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
                continue;
            }
            if let Some(conv) = db_snap.by_id.get(sid) {
                refreshed.push(SessionRef {
                    peer_id: peer.id.clone(),
                    session_id: conv.id.clone(),
                    title: conv.title.clone(),
                    workspace_path: (!conv.cwd.trim().is_empty()).then_some(conv.cwd.clone()),
                    run_state: if busy { RunState::Busy } else { RunState::Idle },
                    updated_at: normalize_epoch_secs(conv.last_message_at.max(conv.created_at)),
                    summary: None,
                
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
                defer_reason: Some(format!(
                    "{} ({}) — CodeBuddy IDE does not support external window prompt injection; use AppFirst or CliOnly.",
                    self.variant.display_name(),
                    self.variant.peer_id()
                )),
                direct_reply: None,
                token_usage: None,
            });
        }

        let Some(cli_bin) = self.resolve_cli_binary() else {
            return Ok(AdapterDispatchOutcome {
                actual_session_id: req.session_key,
                channel: "cli".to_string(),
                delivered: false,
                defer_reason: Some(format!(
                    "{} CLI binary not found (searched {})",
                    self.variant.display_name(),
                    self.variant.cli_binary_aliases().join(", ")
                )),
                direct_reply: None,
                token_usage: None,
            });
        };

        let search_dirs = self.search_dirs();
        let capability = probe_cli_capability_with_dirs(&cli_bin, &search_dirs);
        if !capability.supports_headless() {
            return Ok(AdapterDispatchOutcome {
                actual_session_id: req.session_key,
                channel: "cli".to_string(),
                delivered: false,
                defer_reason: Some(format!(
                    "{} binary `{}` lacks headless `--cli` / `-p` support (older IDE wrapper); upgrade CodeBuddy.app or install standalone `codebuddy` / `cbc` CLI.",
                    self.variant.display_name(),
                    cli_bin.display()
                )),
                direct_reply: None,
                token_usage: None,
            });
        }

        let cwd = resolve_dispatch_cwd(&req, &self.layout.codebuddy_home);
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
                    "{} session '{}' is currently busy",
                    self.variant.display_name(),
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
            CodeBuddyCliMode::New { cwd: cwd.clone() }
        } else {
            CodeBuddyCliMode::Resume {
                session_id: req.session_key.clone(),
                cwd: cwd.clone(),
            }
        };

        let first_msg = req.messages.first();
        let on_session_discovered = |sid: &str| guard.on_session_discovered(sid);

        let mcp_token = read_auth_token(&self.flock_home).unwrap_or_default();
        let effective_timeout = req
            .timeout_secs
            .map(Duration::from_secs)
            .unwrap_or(self.cli_timeout);
        let model = flock_core::validate_model_override(req.model.as_deref())?;
        let outcome = run_codebuddy_cli(
            &cli_bin,
            &search_dirs,
            Some(self.layout.codebuddy_home.as_path()),
            self.variant,
            &mcp_token,
            &mode,
            &prompt,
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
                    format!("{}-{}", self.variant.peer_id(), uuid::Uuid::new_v4())
                } else {
                    req.session_key.clone()
                }
            });
        guard.claim_session(actual_session_id.trim());

        // Anti-echo (`sent_via_flock_send`): if CodeBuddy already posted into the room via
        // `flock_send` during this turn, suppress duplicate stdout `direct_reply`.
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

fn resolve_dispatch_cwd(req: &AdapterDispatchRequest, codebuddy_home: &Path) -> Option<String> {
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
            locate_codebuddy_session_log(codebuddy_home, &req.session_key)
                .and_then(|p| parse_codebuddy_log_file(&p).ok())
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

fn normalize_epoch_secs(ts: i64) -> i64 {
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

fn workspace_matches(a: &str, b: &str) -> bool {
    let na = normalize_ws_cmp(a);
    let nb = normalize_ws_cmp(b);
    !na.is_empty() && na == nb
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
        let peer = store
            .get_peer(CodeBuddyVariant::Cn.peer_id())
            .unwrap()
            .unwrap();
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
    async fn refresh_recovers_only_unowned_busy_sessions() {
        let store = FlockStore::open_in_memory().unwrap();
        let peer = store.get_peer(CodeBuddyVariant::Cn.peer_id()).unwrap().unwrap();
        let tmp = tempfile::tempdir().unwrap();
        let adapter = CodeBuddyRuntimeAdapter::cn()
            .with_layout(CodeBuddyLayout::from_codebuddy_home(tmp.path()))
            .with_store(store.clone());
        let mut ids = Vec::new();
        for (sid, state) in [
            ("stale", RunState::Busy),
            ("active", RunState::Busy),
            ("approval", RunState::WaitingApproval),
            ("offline", RunState::Offline),
        ] {
            ids.push(sid.to_owned());
            store
                .upsert_session(&SessionRef {
                    peer_id: peer.id.clone(),
                    session_id: sid.to_owned(),
                    title: None,
                    workspace_path: None,
                    run_state: state,
                    updated_at: 42,
                    summary: None,
                    stalled: state == RunState::Busy,
                    busy_since: (state == RunState::Busy).then_some(40),
                })
                .unwrap();
        }
        let _guard = adapter
            .try_acquire_busy_guard(&peer.id, "active", None, false)
            .unwrap();
        let sessions = adapter.refresh_session_states(&peer, &ids).await.unwrap();
        assert_eq!(sessions[0].run_state, RunState::Idle);
        assert_eq!(sessions[0].busy_since, None);
        assert!(!sessions[0].stalled);
        assert_eq!(sessions[1].run_state, RunState::Busy);
        assert_eq!(sessions[2].run_state, RunState::WaitingApproval);
        assert_eq!(sessions[3].run_state, RunState::Offline);
        // The Hub writes the refreshed state back before checking the queue.
        store.upsert_session(&sessions[0]).unwrap();
        assert!(adapter.is_session_idle(&peer, "stale").await.unwrap());
        assert!(!adapter.is_session_idle(&peer, "active").await.unwrap());
    }

    #[test]
    fn final_sid_cannot_release_another_dispatch() {
        let (tx, mut rx) = broadcast::channel(8);
        let adapter = CodeBuddyRuntimeAdapter::cn().with_ui_tx(tx);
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
        let adapter = CodeBuddyRuntimeAdapter::cn().with_ui_tx(tx);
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
