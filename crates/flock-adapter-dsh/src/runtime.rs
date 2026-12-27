//! [`DshRuntimeAdapter`] implementing [`flock_core::HarnessRuntimeAdapter`] over
//! [`flock_core::WsAdapterTransport`].
//!
//! Features:
//! - Strictly GUI/WebSocket-backed (`supports_gui: true, supports_cli: false, supports_live_stream: true`);
//!   respects `DispatchPreference::CliOnly` by reporting offline / refusing dispatch.
//! - Cancel-safe RAII [`InflightGuard`] preventing concurrent double-dispatch or duplicate session
//!   creation across `(peer_id, session_key)` including `__new__:{room_id}` keys.
//! - Live `list_sessions` RPC with 3s timeout, 5s TTL cache, ms->secs timestamp normalization, and
//!   store persistence/merging.
//! - Workspace-aware `resolve_auto_session` routing (same-workspace Idle -> same-workspace active ->
//!   `None` for new workspace-aligned session if `allow_new_session` -> global Idle -> global active).
//! - Echo-safe `TurnCompleted` reply fallback: marks session `Idle`, broadcasts `SessionUpdated`,
//!   and persists `content` as a room reply ONLY when DSH has not already posted via `flock_send`.

use crate::layout::DshLayout;
use async_trait::async_trait;
use flock_core::{
    AdapterCapabilities, AdapterDispatchOutcome, AdapterDispatchRequest, AdapterRoutingContext,
    ChatMessage, DispatchPreference, FlockError, HarnessKind, HarnessRuntimeAdapter, PeerProfile,
    Result, RunState, SessionFilter, SessionRef, SessionStrategy, WsAdapterMessage,
    WsAdapterTransport, WsUiEvent, now_unix_ms, now_unix_secs,
};
use flock_store::FlockStore;
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex as StdMutex};
use std::time::{Duration, Instant};
use tokio::sync::{Mutex as AsyncMutex, Notify, broadcast};
use uuid::Uuid;

const LIST_SESSIONS_RPC_TIMEOUT: Duration = Duration::from_secs(3);
const CREATE_SESSION_RPC_TIMEOUT: Duration = Duration::from_secs(10);
const INJECT_PROMPT_RPC_TIMEOUT: Duration = Duration::from_secs(15);
const LIST_CACHE_TTL: Duration = Duration::from_secs(5);
/// Normalizes a DSH session timestamp into Unix seconds.
///
/// DSH may report timestamps in seconds, milliseconds, microseconds, or nanoseconds.
/// Positive values are normalized by the shared session-log helper. The historical
/// runtime contract for missing or invalid timestamps is preserved by falling back
/// to the current Unix time in seconds.
pub fn normalize_dsh_timestamp_secs(ts: i64) -> i64 {
    if ts <= 0 {
        return now_unix_secs();
    }
    let normalized = crate::session_log::normalize_dsh_timestamp_secs(ts);
    if normalized > 0 {
        normalized
    } else {
        now_unix_secs()
    }
}

/// Cancel-safe RAII guard that keeps a `(peer_id, session_key)` slot locked in `inflight`
/// for the lifetime of an active dispatch and unconditionally releases it on drop/cancellation.
pub struct InflightGuard {
    inflight: Arc<StdMutex<HashSet<String>>>,
    key: String,
}

impl InflightGuard {
    /// Attempts to acquire the inflight lock for `(peer_id, session_key)`.
    /// Returns `None` if an identical dispatch is already in flight.
    pub fn try_acquire(
        inflight: &Arc<StdMutex<HashSet<String>>>,
        peer_id: &str,
        session_key: &str,
    ) -> Option<Self> {
        let key = inflight_key(peer_id, session_key);
        let mut set = inflight.lock().unwrap_or_else(|e| e.into_inner());
        if set.insert(key.clone()) {
            Some(Self {
                inflight: Arc::clone(inflight),
                key,
            })
        } else {
            None
        }
    }
}

impl Drop for InflightGuard {
    fn drop(&mut self) {
        let mut set = self.inflight.lock().unwrap_or_else(|e| e.into_inner());
        set.remove(&self.key);
    }
}

#[derive(Debug, Clone)]
struct ActiveDispatch {
    dispatch_id: Uuid,
    peer_id: String,
    room_id: String,
    reply_to: Option<String>,
    hop_count: u32,
    started_at_ms: i64,
    reply_already_posted: bool,
}

/// RAII rollback guard that removes a newly-registered `ActiveDispatch` entry if
/// `inject_prompt` fails or the dispatch future is cancelled/dropped mid-await.
struct ActiveDispatchRollbackGuard<'a> {
    active_dispatches: &'a StdMutex<HashMap<String, ActiveDispatch>>,
    key: String,
    dispatch_id: Uuid,
    armed: bool,
}

impl<'a> ActiveDispatchRollbackGuard<'a> {
    fn new(
        active_dispatches: &'a StdMutex<HashMap<String, ActiveDispatch>>,
        key: String,
        dispatch_id: Uuid,
    ) -> Self {
        Self {
            active_dispatches,
            key,
            dispatch_id,
            armed: true,
        }
    }

    fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for ActiveDispatchRollbackGuard<'_> {
    fn drop(&mut self) {
        if self.armed {
            let mut active = self
                .active_dispatches
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            if active
                .get(&self.key)
                .is_some_and(|entry| entry.dispatch_id == self.dispatch_id)
            {
                active.remove(&self.key);
            }
        }
    }
}

/// Runtime adapter for DeepSeek Harness Desktop communicating over [`WsAdapterTransport`].
pub struct DshRuntimeAdapter {
    layout: DshLayout,
    ws: Arc<dyn WsAdapterTransport>,
    store: Option<FlockStore>,
    ui_tx: Option<broadcast::Sender<WsUiEvent>>,
    queue_notify: Option<Arc<Notify>>,
    inflight: Arc<StdMutex<HashSet<String>>>,
    list_cache: AsyncMutex<HashMap<String, (Instant, Vec<SessionRef>)>>,
    active_dispatches: StdMutex<HashMap<String, ActiveDispatch>>,
}

impl DshRuntimeAdapter {
    /// Creates a new [`DshRuntimeAdapter`] backed by the given [`DshLayout`] and [`WsAdapterTransport`].
    pub fn new(layout: DshLayout, ws: Arc<dyn WsAdapterTransport>) -> Self {
        Self {
            layout,
            ws,
            store: None,
            ui_tx: None,
            queue_notify: None,
            inflight: Arc::new(StdMutex::new(HashSet::new())),
            list_cache: AsyncMutex::new(HashMap::new()),
            active_dispatches: StdMutex::new(HashMap::new()),
        }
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

    pub fn layout(&self) -> &DshLayout {
        &self.layout
    }

    /// Returns `true` if a dispatch is currently in flight for `(peer_id, session_key)`.
    pub fn is_inflight(&self, peer_id: &str, session_key: &str) -> bool {
        let key = inflight_key(peer_id, session_key);
        self.inflight
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .contains(&key)
    }

    /// Invalidates the short-lived `list_sessions` RPC cache for `peer_id`.
    pub async fn invalidate_list_cache(&self, peer_id: &str) {
        self.list_cache.lock().await.remove(peer_id);
    }

    async fn fetch_live_sessions_cached(&self, peer_id: &str) -> Option<Vec<SessionRef>> {
        if !self.ws.is_connected(peer_id).await {
            return None;
        }

        {
            let cache = self.list_cache.lock().await;
            if let Some((fetched_at, cached)) = cache.get(peer_id)
                && fetched_at.elapsed() < LIST_CACHE_TTL
            {
                return Some(cached.clone());
            }
        }

        match self
            .ws
            .send_rpc(
                peer_id,
                "list_sessions",
                json!({}),
                LIST_SESSIONS_RPC_TIMEOUT,
            )
            .await
        {
            Ok(val) => {
                let sessions = parse_list_sessions_rpc(peer_id, &val);
                if let Some(ref store) = self.store {
                    for s in &sessions {
                        let _ = store.upsert_session(s);
                    }
                }
                self.list_cache
                    .lock()
                    .await
                    .insert(peer_id.to_string(), (Instant::now(), sessions.clone()));
                Some(sessions)
            }
            Err(err) => {
                tracing::warn!(peer_id, error = %err, "DSH list_sessions RPC failed; falling back to store");
                None
            }
        }
    }

    fn load_store_sessions(&self, peer_id: &str) -> Vec<SessionRef> {
        self.store
            .as_ref()
            .and_then(|s| s.list_sessions(Some(peer_id)).ok())
            .unwrap_or_default()
    }

    fn broadcast_ui(&self, event: WsUiEvent) {
        if let Some(ref tx) = self.ui_tx {
            let _ = tx.send(event);
        }
    }

    fn notify_queue(&self) {
        if let Some(ref notify) = self.queue_notify {
            notify.notify_one();
        }
    }

    fn has_peer_replied_in_store(&self, room_id: &str, peer_id: &str, since_ms: i64) -> bool {
        let Some(ref store) = self.store else {
            return false;
        };
        let Ok(messages) = store.list_room_messages(room_id, 50) else {
            return false;
        };
        messages
            .iter()
            .any(|m| m.from_peer == peer_id && m.created_at >= since_ms)
    }
}

#[async_trait]
impl HarnessRuntimeAdapter for DshRuntimeAdapter {
    fn kind(&self) -> HarnessKind {
        HarnessKind::DshDesktop
    }

    fn capabilities(&self) -> AdapterCapabilities {
        AdapterCapabilities {
            supports_gui: true,
            supports_cli: false,
            supports_live_stream: true,
            supports_hooks: false,
            supports_native_wait_inbox: false,
            supports_pull_inbox: true,
        }
    }

    async fn is_online(&self, peer: &PeerProfile) -> bool {
        if peer.permissions.dispatch_preference == DispatchPreference::CliOnly {
            return false;
        }
        self.ws.is_connected(&peer.id).await
    }

    async fn can_push_inbound(&self, _peer: &PeerProfile) -> bool {
        // DSH receives inbound pushes over its WebSocket bridge; temporary disconnects must queue rather than fake Pull-Inbox delivery.
        true
    }

    async fn list_sessions(
        &self,
        peer: &PeerProfile,
        filter: &SessionFilter,
    ) -> Result<Vec<SessionRef>> {
        let mut merged: HashMap<String, SessionRef> = HashMap::new();

        for stored in self.load_store_sessions(&peer.id) {
            merge_session_entry(&mut merged, stored, false);
        }

        if let Some(live) = self.fetch_live_sessions_cached(&peer.id).await {
            for s in live {
                merge_session_entry(&mut merged, s, true);
            }
        }

        let mut sessions: Vec<SessionRef> = merged.into_values().collect();
        apply_session_filter(&mut sessions, filter);
        Ok(sessions)
    }

    async fn resolve_auto_session(
        &self,
        peer: &PeerProfile,
        ctx: &AdapterRoutingContext,
    ) -> Result<Option<String>> {
        let sessions = self
            .list_sessions(
                peer,
                &SessionFilter {
                    limit: Some(200),
                    ..SessionFilter::default()
                },
            )
            .await?;

        let caller_ws = ctx
            .caller_workspace
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty());

        if let Some(ws) = caller_ws {
            // 1. Idle session matching caller workspace.
            if let Some(s) = sessions.iter().find(|s| {
                s.run_state == RunState::Idle
                    && s.workspace_path
                        .as_deref()
                        .is_some_and(|w| workspace_matches(w, ws))
            }) {
                return Ok(Some(s.session_id.clone()));
            }
            // 2. Active (non-Offline) session matching caller workspace.
            if let Some(s) = sessions.iter().find(|s| {
                s.run_state != RunState::Offline
                    && s.workspace_path
                        .as_deref()
                        .is_some_and(|w| workspace_matches(w, ws))
            }) {
                return Ok(Some(s.session_id.clone()));
            }
            // 3. No session in caller workspace -> return None when allow_new_session is enabled
            //    so the delivery queue spawns a workspace-aligned session.
            if peer.permissions.allow_new_session {
                return Ok(None);
            }
        }

        // 3b. No usable caller workspace (or no match): start a new session instead of
        //     hijacking an unrelated Idle session.
        if peer.permissions.allow_new_session {
            return Ok(None);
        }

        // 4. Fallback: global Idle session.
        if let Some(s) = sessions.iter().find(|s| s.run_state == RunState::Idle) {
            return Ok(Some(s.session_id.clone()));
        }
        // 5. Fallback: global non-Offline session.
        if let Some(s) = sessions.iter().find(|s| s.run_state != RunState::Offline) {
            return Ok(Some(s.session_id.clone()));
        }

        Ok(None)
    }

    async fn refresh_session_states(
        &self,
        peer: &PeerProfile,
        session_ids: &[String],
    ) -> Result<Vec<SessionRef>> {
        let live = if self.ws.is_connected(&peer.id).await {
            self.fetch_live_sessions_cached(&peer.id)
                .await
                .unwrap_or_else(|| self.load_store_sessions(&peer.id))
        } else {
            self.load_store_sessions(&peer.id)
        };

        if session_ids.is_empty() {
            return Ok(live);
        }

        let wanted: HashSet<&str> = session_ids.iter().map(String::as_str).collect();
        Ok(live
            .into_iter()
            .filter(|s| wanted.contains(s.session_id.as_str()))
            .collect())
    }

    async fn is_session_idle(&self, peer: &PeerProfile, session_key: &str) -> Result<bool> {
        if peer.permissions.dispatch_preference == DispatchPreference::CliOnly {
            return Ok(false);
        }
        if !self.ws.is_connected(&peer.id).await {
            return Ok(false);
        }
        if self.is_inflight(&peer.id, session_key) {
            return Ok(false);
        }
        if is_new_session_key(session_key) {
            return Ok(peer.permissions.allow_new_session);
        }

        if let Some(ref store) = self.store {
            return Ok(store
                .get_session(&peer.id, session_key)?
                .is_some_and(|s| s.run_state == RunState::Idle));
        }

        let cache = self.list_cache.lock().await;
        if let Some((_, sessions)) = cache.get(&peer.id)
            && let Some(found) = sessions.iter().find(|s| s.session_id == session_key)
        {
            return Ok(found.run_state == RunState::Idle);
        }
        Ok(true)
    }

    async fn dispatch(&self, req: AdapterDispatchRequest) -> Result<AdapterDispatchOutcome> {
        if req.peer.permissions.dispatch_preference == DispatchPreference::CliOnly {
            return Ok(AdapterDispatchOutcome {
                actual_session_id: req.session_key,
                channel: "dsh_ws".to_string(),
                delivered: false,
                defer_reason: Some(
                    "DSH Desktop does not support CLI dispatch while dispatch_preference=cli_only"
                        .to_string(),
                ),
                direct_reply: None,
            });
        }

        if !self.ws.is_connected(&req.peer.id).await {
            return Ok(AdapterDispatchOutcome {
                actual_session_id: req.session_key,
                channel: "dsh_ws".to_string(),
                delivered: false,
                defer_reason: Some(format!(
                    "DSH Desktop adapter WebSocket for peer '{}' is not connected",
                    req.peer.id
                )),
                direct_reply: None,
            });
        }

        let Some(_inflight_guard) =
            InflightGuard::try_acquire(&self.inflight, &req.peer.id, &req.session_key)
        else {
            return Ok(AdapterDispatchOutcome {
                actual_session_id: req.session_key,
                channel: "dsh_ws".to_string(),
                delivered: false,
                defer_reason: Some("dispatch already in flight".to_string()),
                direct_reply: None,
            });
        };

        let is_new = req.is_new_session || is_new_session_key(&req.session_key);
        let (created_title, created_cwd, target_session) = if is_new {
            let title = match &req.strategy {
                SessionStrategy::New { title, .. } => title
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string),
                _ => None,
            };
            let cwd = resolve_dispatch_cwd(&req);
            let created = self
                .ws
                .send_rpc(
                    &req.peer.id,
                    "create_session",
                    json!({
                        "title": title,
                        "cwd": cwd,
                    }),
                    CREATE_SESSION_RPC_TIMEOUT,
                )
                .await?;
            let sid = extract_session_id(&created).ok_or_else(|| {
                FlockError::Internal(
                    "DSH create_session RPC response missing session_id".to_string(),
                )
            })?;
            let resp_title = created
                .get("title")
                .and_then(Value::as_str)
                .map(str::to_string)
                .or(title);
            let resp_cwd = created
                .get("workspace_path")
                .or_else(|| created.get("cwd"))
                .and_then(Value::as_str)
                .map(str::to_string)
                .or(cwd);
            (resp_title, resp_cwd, sid)
        } else {
            (None, None, req.session_key.clone())
        };

        // Also guard the resolved `target_session` while injecting if it differs from `req.session_key`
        // (e.g. `__new__:{room_id}` -> concrete `session-...`).
        let _resolved_guard = if target_session != req.session_key {
            InflightGuard::try_acquire(&self.inflight, &req.peer.id, &target_session)
        } else {
            None
        };

        let prompt_text = format_dispatch_prompt(&req);
        let first_msg = req.messages.first();
        let first_msg_id = first_msg.map(|m| m.id.as_str()).unwrap_or("");
        let first_from_peer = first_msg.map(|m| m.from_peer.as_str()).unwrap_or("human");
        let dispatch_started_at = now_unix_ms();

        // Register active dispatch before `inject_prompt` so even an immediate `flock_send`
        // callback during RPC execution is tracked properly, guarded with an RAII drop-rollback
        // so errors or future cancellations never leave a stale `ActiveDispatch`.
        let dispatch_key = inflight_key(&req.peer.id, &target_session);
        let dispatch_id = Uuid::new_v4();
        {
            let mut active = self
                .active_dispatches
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            active.insert(
                dispatch_key.clone(),
                ActiveDispatch {
                    dispatch_id,
                    peer_id: req.peer.id.clone(),
                    room_id: req.room_id.clone(),
                    reply_to: first_msg.map(|m| m.id.clone()),
                    hop_count: first_msg.map(|m| m.hop_count).unwrap_or(0),
                    started_at_ms: dispatch_started_at,
                    reply_already_posted: false,
                },
            );
        }
        let mut active_rollback_guard =
            ActiveDispatchRollbackGuard::new(&self.active_dispatches, dispatch_key, dispatch_id);

        self.ws
            .send_rpc(
                &req.peer.id,
                "inject_prompt",
                json!({
                    "session_id": target_session,
                    "text": prompt_text,
                    "request_id": Uuid::new_v4().to_string(),
                    "room_id": req.room_id,
                    "message_id": first_msg_id,
                    "from_peer": first_from_peer,
                }),
                INJECT_PROMPT_RPC_TIMEOUT,
            )
            .await?;

        active_rollback_guard.disarm();

        // Optimistically mark session Busy in store + UI so the very next queue tick cannot
        // double-dispatch before DSH emits `SessionStateChanged(Busy)`.
        let existing = self
            .store
            .as_ref()
            .and_then(|s| s.get_session(&req.peer.id, &target_session).ok().flatten());
        let busy_session = SessionRef {
            peer_id: req.peer.id.clone(),
            session_id: target_session.clone(),
            title: created_title.or_else(|| existing.as_ref().and_then(|s| s.title.clone())),
            workspace_path: created_cwd
                .or_else(|| existing.as_ref().and_then(|s| s.workspace_path.clone())),
            run_state: RunState::Busy,
            updated_at: now_unix_secs(),
            summary: existing.and_then(|s| s.summary),

            stalled: false,
            busy_since: None,
        };
        if let Some(ref store) = self.store {
            let _ = store.upsert_session(&busy_session);
        }
        self.broadcast_ui(WsUiEvent::SessionUpdated(busy_session));
        self.invalidate_list_cache(&req.peer.id).await;

        Ok(AdapterDispatchOutcome {
            actual_session_id: target_session,
            channel: "dsh_ws".to_string(),
            delivered: true,
            defer_reason: None,
            direct_reply: None,
        })
    }

    async fn cancel_session(&self, peer: &PeerProfile, session_id: &str) -> Result<()> {
        let sid = session_id.trim();
        if sid.is_empty() {
            return Ok(());
        }
        let dispatch_key = inflight_key(&peer.id, sid);
        self.active_dispatches
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&dispatch_key);

        if self.ws.is_connected(&peer.id).await {
            let _ = self
                .ws
                .send_rpc(
                    &peer.id,
                    "cancel_session",
                    json!({ "session_id": sid }),
                    Duration::from_secs(5),
                )
                .await;
            self.invalidate_list_cache(&peer.id).await;
        }
        Ok(())
    }

    async fn on_outbound_message(&self, peer_id: &str, message: &ChatMessage) {
        let mut active = self
            .active_dispatches
            .lock()
            .unwrap_or_else(|e| e.into_inner());

        if let Some(ref sid) = message.from_session {
            let key = inflight_key(peer_id, sid);
            if let Some(entry) = active.get_mut(&key)
                && entry.room_id == message.room_id
            {
                entry.reply_already_posted = true;
                return;
            }
        }

        for entry in active.values_mut() {
            if entry.peer_id == peer_id && entry.room_id == message.room_id {
                entry.reply_already_posted = true;
            }
        }
    }

    async fn on_ws_message(&self, peer_id: &str, message: &WsAdapterMessage) -> Result<()> {
        match message {
            WsAdapterMessage::SessionsSnapshot { .. } => {
                self.invalidate_list_cache(peer_id).await;
                Ok(())
            }
            WsAdapterMessage::SessionStateChanged {
                session_id,
                run_state,
                ..
            } => {
                if matches!(run_state, RunState::Idle | RunState::Offline) {
                    let dispatch_key = inflight_key(peer_id, session_id);
                    self.active_dispatches
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .remove(&dispatch_key);
                }
                self.invalidate_list_cache(peer_id).await;
                Ok(())
            }
            WsAdapterMessage::TurnCompleted {
                session_id,
                room_id,
                content,
                ..
            } => {
                // 1. Mark session Idle in store + broadcast `SessionUpdated`.
                let existing = self
                    .store
                    .as_ref()
                    .and_then(|s| s.get_session(peer_id, session_id).ok().flatten());
                let idle_session = SessionRef {
                    peer_id: peer_id.to_string(),
                    session_id: session_id.clone(),
                    title: existing.as_ref().and_then(|s| s.title.clone()),
                    workspace_path: existing.as_ref().and_then(|s| s.workspace_path.clone()),
                    run_state: RunState::Idle,
                    updated_at: now_unix_secs(),
                    summary: existing.and_then(|s| s.summary),

                    stalled: false,
                    busy_since: None,
                };
                if let Some(ref store) = self.store {
                    let _ = store.upsert_session(&idle_session);
                }
                self.broadcast_ui(WsUiEvent::SessionUpdated(idle_session));
                self.invalidate_list_cache(peer_id).await;

                // 2. Pop any active dispatch tracker for this `(peer_id, session_id)`.
                let dispatch_key = inflight_key(peer_id, session_id);
                let active = self
                    .active_dispatches
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .remove(&dispatch_key);

                // 3. Echo-safe fallback room reply persistence ONLY when an active Flock dispatch
                //    exists for this exact room and DSH did not already reply via `flock_send`.
                let reported_room = room_id.as_deref().map(str::trim).filter(|s| !s.is_empty());
                let trimmed_content = content.trim();

                if let Some(active) = active {
                    let room_matches = match reported_room {
                        Some(rid) => active.room_id == rid,
                        None => true,
                    };
                    if room_matches && !trimmed_content.is_empty() {
                        let rid = active.room_id.as_str();
                        let already_in_store =
                            self.has_peer_replied_in_store(rid, peer_id, active.started_at_ms);

                        if !active.reply_already_posted
                            && !already_in_store
                            && let Some(ref store) = self.store
                        {
                            if store.get_room(rid)?.is_none() {
                                let _ = store.ensure_room(Some(rid), None)?;
                            }
                            let reply_msg = ChatMessage {
                                id: format!("msg-{}", Uuid::new_v4()),
                                room_id: rid.to_string(),
                                from_peer: peer_id.to_string(),
                                from_session: Some(session_id.clone()),
                                content: trimmed_content.to_string(),
                                reply_to: active.reply_to.clone(),
                                hop_count: active.hop_count.saturating_add(1),
                                attachments: Vec::new(),
                                created_at: now_unix_ms(),
                            };
                            store.insert_message(&reply_msg)?;
                            self.broadcast_ui(WsUiEvent::MessageCreated(reply_msg));
                        }
                    }
                }

                self.notify_queue();
                Ok(())
            }
            _ => Ok(()),
        }
    }
}

fn inflight_key(peer_id: &str, session_key: &str) -> String {
    format!("{peer_id}::{session_key}")
}

fn is_new_session_key(session_key: &str) -> bool {
    session_key.starts_with("__new__")
}

fn extract_session_id(val: &Value) -> Option<String> {
    val.get("session_id")
        .or_else(|| val.get("sessionId"))
        .or_else(|| val.get("id"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

fn parse_list_sessions_rpc(peer_id: &str, val: &Value) -> Vec<SessionRef> {
    let items = if let Some(arr) = val.as_array() {
        arr.as_slice()
    } else if let Some(arr) = val.get("sessions").and_then(Value::as_array) {
        arr.as_slice()
    } else if let Some(arr) = val.get("items").and_then(Value::as_array) {
        arr.as_slice()
    } else {
        return Vec::new();
    };

    let mut out = Vec::with_capacity(items.len());
    for item in items {
        if let Ok(mut session) = serde_json::from_value::<SessionRef>(item.clone()) {
            session.peer_id = peer_id.to_string();
            session.updated_at = normalize_dsh_timestamp_secs(session.updated_at);
            out.push(session);
        }
    }
    out
}

fn merge_session_entry(
    map: &mut HashMap<String, SessionRef>,
    incoming: SessionRef,
    override_state: bool,
) {
    match map.get_mut(&incoming.session_id) {
        Some(existing) => {
            if incoming.title.is_some() && (override_state || existing.title.is_none()) {
                existing.title = incoming.title;
            }
            if incoming.workspace_path.is_some()
                && (override_state || existing.workspace_path.is_none())
            {
                existing.workspace_path = incoming.workspace_path;
            }
            if incoming.summary.is_some() && (override_state || existing.summary.is_none()) {
                existing.summary = incoming.summary;
            }
            if override_state || incoming.updated_at >= existing.updated_at {
                existing.run_state = incoming.run_state;
            }
            if incoming.updated_at > existing.updated_at {
                existing.updated_at = incoming.updated_at;
            }
        }
        None => {
            map.insert(incoming.session_id.clone(), incoming);
        }
    }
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
    if let Some(state) = filter.run_state {
        sessions.retain(|s| s.run_state == state);
    }
    if let Some(ref q) = filter.query {
        let needle = q.trim().to_ascii_lowercase();
        if !needle.is_empty() {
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
    }
    sessions.sort_by(|a, b| {
        b.updated_at
            .cmp(&a.updated_at)
            .then_with(|| a.session_id.cmp(&b.session_id))
    });
    let offset = filter.offset.unwrap_or(0);
    if offset > 0 {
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

/// Returns `true` if `actual` and `filter` refer to the same workspace or one is a
/// strict subdirectory of the other. Root `"/"` matches only `"/"`, never arbitrary Unix paths.
pub fn workspace_matches(actual: &str, filter: &str) -> bool {
    let a_raw = actual.trim().replace('\\', "/").to_ascii_lowercase();
    let f_raw = filter.trim().replace('\\', "/").to_ascii_lowercase();
    if a_raw.is_empty() || f_raw.is_empty() {
        return false;
    }
    let a = a_raw.trim_end_matches('/');
    let f = f_raw.trim_end_matches('/');
    if a.is_empty() || f.is_empty() {
        return a.is_empty() && f.is_empty();
    }
    a == f || a.starts_with(&format!("{f}/")) || f.starts_with(&format!("{a}/"))
}

fn resolve_dispatch_cwd(req: &AdapterDispatchRequest) -> Option<String> {
    if let SessionStrategy::New {
        cwd: Some(explicit),
        ..
    } = &req.strategy
    {
        let trimmed = explicit.trim();
        if !trimmed.is_empty() {
            return Some(trimmed.to_string());
        }
    }
    req.caller_workspace
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

fn format_dispatch_prompt(req: &AdapterDispatchRequest) -> String {
    let mut lines = vec![format!("[Flock room {}]", req.room_id)];
    for msg in &req.messages {
        lines.push(format!("From {}: {}", msg.from_peer, msg.content));
    }
    lines.join("\n")
}
