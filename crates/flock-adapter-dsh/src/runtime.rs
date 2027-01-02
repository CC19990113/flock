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
//!   and keeps standalone fallback replies tied to the exact parent and session.

use crate::layout::DshLayout;
use async_trait::async_trait;
use flock_core::{
    AdapterCapabilities, AdapterDispatchOutcome, AdapterDispatchRequest, AdapterRoutingContext,
    ChannelMessage, ChatMessage, DispatchPreference, FlockError, HarnessKind,
    HarnessRuntimeAdapter, PeerProfile, Result, RunState, SessionFilter, SessionRef,
    SessionStrategy, WsAdapterMessage, WsAdapterTransport, WsUiEvent, now_unix_ms, now_unix_secs,
};
use flock_store::FlockStore;
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex as StdMutex};
use std::time::{Duration, Instant};
use tokio::sync::{Mutex as AsyncMutex, Notify, broadcast};
use uuid::Uuid;

const LIST_SESSIONS_RPC_TIMEOUT: Duration = Duration::from_secs(3);
const CREATE_SESSION_RPC_TIMEOUT: Duration = Duration::from_secs(10);
const INJECT_PROMPT_RPC_TIMEOUT: Duration = Duration::from_secs(15);
const LIST_CACHE_TTL: Duration = Duration::from_secs(5);

tokio::task_local! {
    /// Bind a created session before the plugin can call a tool or finish.
    pub static SESSION_DISCOVERED: Arc<dyn Fn(&str) -> Result<()> + Send + Sync>;
}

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
    room_id: String,
    reply_to: Option<String>,
    hop_count: u32,
    posted_replies: HashSet<String>,
    idle_received: bool,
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

type ChannelNotify =
    dyn Fn(String, String) -> Pin<Box<dyn Future<Output = ()> + Send>> + Send + Sync;

/// Runtime adapter for DeepSeek Harness Desktop communicating over [`WsAdapterTransport`].
pub struct DshRuntimeAdapter {
    layout: DshLayout,
    ws: Arc<dyn WsAdapterTransport>,
    store: Option<FlockStore>,
    ui_tx: Option<broadcast::Sender<WsUiEvent>>,
    queue_notify: Option<Arc<Notify>>,
    channel_notify: Option<Box<ChannelNotify>>,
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
            channel_notify: None,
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

    /// Wake room waiters after a fallback reply has been persisted and published.
    pub fn with_room_notify<F, Fut>(self, notify: F) -> Self
    where
        F: Fn(String) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = ()> + Send + 'static,
    {
        self.with_channel_notify(move |room, _| notify(room))
    }

    /// Wake only waiters in the channel containing the original message.
    pub fn with_channel_notify<F, Fut>(mut self, notify: F) -> Self
    where
        F: Fn(String, String) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = ()> + Send + 'static,
    {
        self.channel_notify = Some(Box::new(move |room, channel| {
            Box::pin(notify(room, channel))
        }));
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

    fn reserve_target(
        &self,
        peer: &str,
        sid: &str,
    ) -> std::result::Result<InflightGuard, AdapterDispatchOutcome> {
        InflightGuard::try_acquire(&self.inflight, peer, sid)
            .ok_or_else(|| dispatch_busy(sid.to_owned()))
    }

    fn publish_busy(&self, guard: &ActiveDispatchRollbackGuard<'_>, session: SessionRef) {
        // Keep the check and publication serialized with completion.
        let active = self
            .active_dispatches
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if active
            .get(&guard.key)
            .is_some_and(|d| d.dispatch_id == guard.dispatch_id && !d.idle_received)
        {
            if let Some(ref store) = self.store {
                let _ = store.upsert_session(&session);
            }
            self.broadcast_ui(WsUiEvent::SessionUpdated(session));
        }
    }

    async fn cancel_remote(&self, peer_id: &str, sid: &str) -> Result<()> {
        let key = inflight_key(peer_id, sid);
        let id = self
            .active_dispatches
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(&key)
            .map(|d| d.dispatch_id);
        if !self.ws.is_connected(peer_id).await {
            return Err(FlockError::Internal(
                "DSH is disconnected, cancellation not confirmed".into(),
            ));
        }
        let result = self
            .ws
            .send_rpc(
                peer_id,
                "cancel_session",
                json!({ "session_id": sid }),
                Duration::from_secs(5),
            )
            .await?;
        if result.get("cancelled").and_then(Value::as_bool) != Some(true)
            || result.get("session_id").is_some_and(|id| id != sid)
        {
            return Err(FlockError::Internal(
                "DSH cancellation not confirmed".into(),
            ));
        }
        {
            let mut active = self
                .active_dispatches
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            if active.get(&key).is_some_and(|d| Some(d.dispatch_id) == id) {
                active.remove(&key);
            }
        }
        self.invalidate_list_cache(peer_id).await;
        Ok(())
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
        if self.is_inflight(&peer.id, session_key)
            || self
                .active_dispatches
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .contains_key(&inflight_key(&peer.id, session_key))
        {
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
        if flock_core::validate_model_override(req.model.as_deref())?.is_some() {
            return Err(FlockError::InvalidRequest(
                "dsh_desktop does not support per-invocation model override via Flock WS RPC (selectModel is not exposed); omit `model` to keep the session default"
                    .to_string(),
            ));
        }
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
                token_usage: None,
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
                token_usage: None,
            });
        }

        let Some(_inflight_guard) =
            InflightGuard::try_acquire(&self.inflight, &req.peer.id, &req.session_key)
        else {
            return Ok(dispatch_busy(req.session_key));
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
            let sid = extract_session_id(&created)
                .filter(|sid| !is_new_session_key(sid))
                .ok_or_else(|| {
                    FlockError::InvalidRequest(
                        "DSH create_session RPC response missing a valid session_id".to_string(),
                    )
                })?;
            flock_core::check_created_workspace(cwd.as_deref(), &created)?;
            let resp_title = created
                .get("title")
                .and_then(Value::as_str)
                .map(str::to_string)
                .or(title);
            let resp_cwd = ["workspace_path", "cwd"]
                .into_iter()
                .find_map(|key| created[key].as_str().filter(|s| !s.trim().is_empty()))
                .map(str::to_string)
                .or(cwd);
            (resp_title, resp_cwd, sid)
        } else {
            (None, None, req.session_key.clone())
        };

        // Also guard the resolved `target_session` while injecting if it differs from `req.session_key`
        // (e.g. `__new__:{room_id}` -> concrete `session-...`).
        let _resolved_guard = if target_session != req.session_key {
            match self.reserve_target(&req.peer.id, &target_session) {
                Ok(guard) => Some(guard),
                Err(deferred) => return Ok(deferred),
            }
        } else {
            None
        };

        if is_new {
            if let Ok(result) = SESSION_DISCOVERED.try_with(|bind| bind(&target_session)) {
                result?;
            } else if let Some(store) = &self.store
                && !store
                    .other_active_rooms_for_session(&req.room_id, &req.peer.id, &target_session)?
                    .is_empty()
            {
                // A direct dispatch can run outside the Hub queue's task-local scope.
                return Err(FlockError::InvalidRequest(
                    "DSH create_session returned a session active in another room".into(),
                ));
            }
        }
        let first_msg = req.messages.first();
        let channel_id = match (&self.store, first_msg) {
            (Some(store), Some(msg)) => store.message_channel_id(&req.room_id, &msg.id)?,
            _ => None,
        };
        let prompt_text = format_dispatch_prompt(&req, channel_id.as_deref());
        let first_msg_id = first_msg.map(|m| m.id.as_str()).unwrap_or("");
        let first_from_peer = first_msg.map(|m| m.from_peer.as_str()).unwrap_or("human");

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
            if active.contains_key(&dispatch_key) {
                return Ok(dispatch_busy(target_session));
            }
            active.insert(
                dispatch_key.clone(),
                ActiveDispatch {
                    dispatch_id,
                    room_id: req.room_id.clone(),
                    reply_to: first_msg.map(|m| m.id.clone()),
                    hop_count: first_msg.map(|m| m.hop_count).unwrap_or(0),
                    posted_replies: HashSet::new(),
                    idle_received: false,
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
                    "request_id": dispatch_id.to_string(),
                    "track_completion": true,
                    "room_id": req.room_id,
                    "message_id": first_msg_id,
                    "channel_id": channel_id,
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
        self.publish_busy(&active_rollback_guard, busy_session);
        self.invalidate_list_cache(&req.peer.id).await;

        Ok(AdapterDispatchOutcome {
            actual_session_id: target_session,
            channel: "dsh_ws".to_string(),
            delivered: true,
            defer_reason: None,
            direct_reply: None,
            token_usage: None,
        })
    }

    async fn cancel_session(&self, peer: &PeerProfile, session_id: &str) -> Result<()> {
        let sid = session_id.trim();
        if sid.is_empty() {
            return Ok(());
        }
        self.cancel_remote(&peer.id, sid).await
    }

    async fn on_outbound_message(&self, peer_id: &str, message: &ChatMessage) {
        let Some(sid) = message.from_session.as_deref() else {
            return;
        };
        let mut active = self
            .active_dispatches
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if let Some(entry) = active.get_mut(&inflight_key(peer_id, sid))
            && peer_id == message.from_peer
            && entry.room_id == message.room_id
            && entry.reply_to.is_some()
            && entry.reply_to == message.reply_to
        {
            entry
                .posted_replies
                .insert(message.content.trim().to_owned());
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
                {
                    let key = inflight_key(peer_id, session_id);
                    let mut active = self
                        .active_dispatches
                        .lock()
                        .unwrap_or_else(|e| e.into_inner());
                    match run_state {
                        // Idle may precede both the acknowledgement and the final reply.
                        RunState::Idle => {
                            if let Some(dispatch) = active.get_mut(&key) {
                                dispatch.idle_received = true;
                            }
                        }
                        RunState::Offline => {
                            active.remove(&key);
                        }
                        _ => {}
                    }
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
                let reported_room = room_id.as_deref().map(str::trim).filter(|s| !s.is_empty());
                let active = {
                    let key = inflight_key(peer_id, session_id);
                    let mut active = self
                        .active_dispatches
                        .lock()
                        .unwrap_or_else(|e| e.into_inner());
                    let Some(current) = active.get(&key) else {
                        return Ok(());
                    };
                    if reported_room.is_some_and(|room| current.room_id != room) {
                        return Ok(());
                    }
                    let dispatch = active.remove(&key).expect("verified under lock");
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
                    dispatch
                };
                self.invalidate_list_cache(peer_id).await;
                // The Hub owns publication for WS turns. Its acknowledgement
                // carries an empty body so this standalone path never double-writes.
                let content = content.trim();
                if !content.is_empty()
                    && !active.posted_replies.contains(content)
                    && let Some(store) = &self.store
                {
                    let channel_id = match active.reply_to.as_deref() {
                        Some(id) => {
                            store
                                .message_channel_id(&active.room_id, id)?
                                .ok_or_else(|| {
                                    FlockError::InvalidRequest("missing DSH reply parent".into())
                                })?
                        }
                        None => flock_core::MAIN_CHANNEL_ID.to_owned(),
                    };
                    let reply_msg = ChatMessage {
                        id: format!("msg-{}", Uuid::new_v4()),
                        room_id: active.room_id.clone(),
                        from_peer: peer_id.to_string(),
                        from_session: Some(session_id.clone()),
                        content: content.to_owned(),
                        reply_to: active.reply_to,
                        hop_count: active.hop_count.saturating_add(1),
                        attachments: Vec::new(),
                        created_at: now_unix_ms(),
                        token_usage: None,
                    };
                    store.insert_message_in_channel(&reply_msg, &channel_id)?;
                    self.broadcast_ui(WsUiEvent::MessageCreated(ChannelMessage {
                        message: reply_msg,
                        channel_id: channel_id.clone(),
                    }));
                    if let Some(notify) = &self.channel_notify {
                        notify(active.room_id, channel_id).await;
                    }
                }
                self.notify_queue();
                Ok(())
            }
            _ => Ok(()),
        }
    }
}

fn dispatch_busy(session_id: String) -> AdapterDispatchOutcome {
    AdapterDispatchOutcome {
        actual_session_id: session_id,
        channel: "dsh_ws".to_string(),
        delivered: false,
        defer_reason: Some("dispatch already in flight".to_string()),
        direct_reply: None,
        token_usage: None,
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

fn prompt_field(value: &str) -> String {
    value.replace('\r', "\\r").replace('\n', "\\n")
}

fn append_prompt_message(lines: &mut Vec<String>, msg: &ChatMessage) {
    lines.push(format!(
        "From {}: {}",
        prompt_field(&msg.from_peer),
        msg.content
    ));
    let mut source = format!("[Flock source msg_id={}", prompt_field(&msg.id));
    if let Some(sid) = msg.from_session.as_deref().filter(|s| !s.trim().is_empty()) {
        source.push_str(&format!(" from_session={}", prompt_field(sid)));
    }
    if let Some(parent) = msg.reply_to.as_deref().filter(|s| !s.trim().is_empty()) {
        source.push_str(&format!(" reply_to={}", prompt_field(parent)));
    }
    source.push(']');
    lines.push(source);
    if !msg.attachments.is_empty() {
        lines.push("Attachments:".into());
        for att in &msg.attachments {
            let status = if att.uri.as_deref().is_some_and(|s| !s.trim().is_empty()) {
                "URI supplied"
            } else if att.text.as_deref().is_some_and(|s| !s.trim().is_empty()) {
                "text supplied"
            } else {
                "unavailable"
            };
            lines.push(format!("- {} ({status})", prompt_field(&att.name)));
        }
    }
}

fn format_dispatch_prompt(req: &AdapterDispatchRequest, channel_id: Option<&str>) -> String {
    let mut lines = vec![format!("[Flock room {}]", prompt_field(&req.room_id))];
    if let Some(id) = channel_id {
        lines.push(format!("[Flock channel_id={}]", prompt_field(id)));
    }
    for msg in &req.messages {
        append_prompt_message(&mut lines, msg);
    }
    lines.join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dispatch_prompt_keeps_attachment_contents_and_paths_private() {
        let message = ChatMessage {
            id: "current".into(),
            room_id: "room".into(),
            from_peer: "author".into(),
            from_session: Some("origin".into()),
            content: "Review this".into(),
            reply_to: Some("parent".into()),
            hop_count: 1,
            attachments: vec![
                flock_core::Attachment {
                    name: "notes.txt".into(),
                    mime_type: None,
                    uri: Some("file:///local/notes.txt".into()),
                    text: Some("private contents".into()),
                },
                flock_core::Attachment {
                    name: "missing\r\nfile".into(),
                    mime_type: None,
                    uri: Some(" ".into()),
                    text: None,
                },
            ],
            created_at: 1,
            token_usage: None,
        };
        let mut lines = Vec::new();
        append_prompt_message(&mut lines, &message);
        let prompt = lines.join("\n");
        assert!(prompt.contains("From author: Review this"));
        assert!(prompt.contains("msg_id=current from_session=origin reply_to=parent"));
        assert!(prompt.contains("notes.txt"));
        assert!(prompt.contains(r"missing\r\nfile (unavailable)"));
        assert!(!prompt.contains("/local/"));
        assert!(!prompt.contains("private contents"));
    }

    struct MockWs;
    #[async_trait]
    impl WsAdapterTransport for MockWs {
        async fn send_message(&self, _: &str, _: WsAdapterMessage) -> Result<()> {
            panic!("unexpected outbound message")
        }
        async fn is_connected(&self, _: &str) -> bool {
            true
        }
        async fn send_rpc(&self, _: &str, method: &str, _: Value, _: Duration) -> Result<Value> {
            match method {
                "cancel_session" => Err(FlockError::Internal("cancel rejected".into())),
                "create_session" => Ok(json!({"session_id": "foreign"})),
                _ => panic!("unexpected RPC {method}"),
            }
        }
    }

    fn fixture() -> DshRuntimeAdapter {
        let adapter = DshRuntimeAdapter::new(DshLayout::from_dsh_home("unused"), Arc::new(MockWs));
        adapter.active_dispatches.lock().unwrap().insert(
            inflight_key("p", "s"),
            ActiveDispatch {
                dispatch_id: Uuid::new_v4(),
                room_id: "current".into(),
                reply_to: None,
                hop_count: 0,
                posted_replies: HashSet::new(),
                idle_received: false,
            },
        );
        adapter
    }

    fn complete(room: &str) -> WsAdapterMessage {
        WsAdapterMessage::TurnCompleted {
            peer_id: "p".into(),
            session_id: "s".into(),
            room_id: Some(room.into()),
            content: "reply".into(),
        }
    }

    #[test]
    fn occupied_resolved_target_defers() {
        let adapter = fixture();
        let _guard = adapter.reserve_target("p", "s").unwrap();
        let deferred = adapter.reserve_target("p", "s").err().unwrap();
        assert!(!deferred.delivered);
        assert!(adapter.is_inflight("p", "s"));
    }

    #[tokio::test]
    async fn rejected_cancel_keeps_tracking() {
        let adapter = fixture();
        assert!(adapter.cancel_remote("p", "s").await.is_err());
        assert_eq!(adapter.active_dispatches.lock().unwrap().len(), 1);
    }

    #[tokio::test]
    async fn foreign_completion_and_idle_keep_reply_tracking() {
        let (tx, mut rx) = broadcast::channel(4);
        let adapter = fixture().with_ui_tx(tx);
        adapter
            .on_ws_message("p", &complete("other"))
            .await
            .unwrap();
        assert!(rx.try_recv().is_err());
        adapter
            .on_ws_message(
                "p",
                &WsAdapterMessage::SessionStateChanged {
                    peer_id: "p".into(),
                    session_id: "s".into(),
                    run_state: RunState::Idle,
                    title: None,
                    summary: None,
                    workspace_path: None,
                },
            )
            .await
            .unwrap();
        assert!(adapter.active_dispatches.lock().unwrap()[&inflight_key("p", "s")].idle_received);
    }

    #[tokio::test]
    async fn completion_before_ack_never_republishes_busy() {
        let (tx, mut rx) = broadcast::channel(4);
        let adapter = fixture().with_ui_tx(tx);
        let key = inflight_key("p", "s");
        let id = adapter.active_dispatches.lock().unwrap()[&key].dispatch_id;
        let mut guard = ActiveDispatchRollbackGuard::new(&adapter.active_dispatches, key, id);
        adapter
            .on_ws_message("p", &complete("current"))
            .await
            .unwrap();
        let WsUiEvent::SessionUpdated(mut session) = rx.try_recv().unwrap() else {
            panic!()
        };
        assert_eq!(session.run_state, RunState::Idle);
        session.run_state = RunState::Busy;
        guard.disarm();
        adapter.publish_busy(&guard, session);
        assert!(rx.try_recv().is_err());
    }

    #[tokio::test]
    async fn direct_create_rejects_foreign_session_and_releases_both_reservations() {
        let store = FlockStore::open_in_memory().unwrap();
        store.ensure_room(Some("other"), None).unwrap();
        let mut req = dispatch_request();
        req.session_key = "__new__:room-1".into();
        req.is_new_session = true;
        let prior = serde_json::from_value(json!({
            "id": "prior", "room_id": "other", "from_peer": req.peer.id,
            "from_session": "foreign", "content": "Earlier turn", "created_at": 1
        }))
        .unwrap();
        store.insert_message(&prior).unwrap();
        let adapter = DshRuntimeAdapter::new(DshLayout::from_dsh_home("unused"), Arc::new(MockWs))
            .with_store(store);
        let err = adapter.dispatch(req).await.unwrap_err();
        assert!(
            matches!(err, FlockError::InvalidRequest(reason) if reason.contains("another room"))
        );
        assert!(adapter.inflight.lock().unwrap().is_empty());
        assert!(adapter.active_dispatches.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn dispatch_rejects_explicit_model_override() {
        let adapter = DshRuntimeAdapter::new(DshLayout::from_dsh_home("unused"), Arc::new(MockWs));
        let mut req = dispatch_request();
        req.model = Some("my-model-1".to_string());
        let err = adapter.dispatch(req).await.unwrap_err();
        assert!(matches!(err, FlockError::InvalidRequest(_)));
    }

    fn dispatch_request() -> AdapterDispatchRequest {
        AdapterDispatchRequest {
            peer: PeerProfile {
                id: "dsh".to_string(),
                display_name: "DSH".to_string(),
                aliases: vec![],
                harness_kind: HarnessKind::DshDesktop,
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
            model: None,
        }
    }
}
