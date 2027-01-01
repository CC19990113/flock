use crate::state::HubState;
use flock_core::{
    ChatMessage, DeliveryRecord, DeliveryStatus, FlockError, GoalDetail, GoalTaskStatus,
    PeerEndpoint, Result, RunState, SessionStrategy, WsUiEvent, now_unix_ms,
};
use flock_store::{FlockStore, LOCAL_PULL_PENDING, LOCAL_PULL_TAKEN};
use serde_json::{Value, json};
use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::{Mutex, Notify};

/// Default long-poll timeout for Antigravity native background wakeup (seconds).
pub const DEFAULT_ANTIGRAVITY_WAIT_SECS: u64 = 300;

/// Default long-poll timeout for universal room / pull-inbox callers (seconds),
/// kept under typical 60s–120s MCP client RPC timeouts.
pub const DEFAULT_PULL_INBOX_WAIT_SECS: u64 = 55;

/// Maximum allowed wait duration for `flock_wait_inbox` (30 minutes).
pub const MAX_WAIT_INBOX_SECS: u64 = 1800;

/// Response returned when waiting on a room or peer pull-inbox.
#[derive(Debug, Clone)]
pub struct HubWaitResult {
    pub room_id: Option<String>,
    pub peer_id: Option<String>,
    pub messages: Vec<ChatMessage>,
    pub timed_out: bool,
}

/// Formats room messages with transient direction metadata while preserving the legacy
/// ChatMessage fields. Delivery rows are the only source for target and action claims.
pub fn format_room_messages(
    store: &FlockStore,
    messages: &[ChatMessage],
    observer: Option<&str>,
) -> Vec<Value> {
    let deliveries = messages
        .first()
        .and_then(|message| {
            store
                .list_deliveries_filtered(None, None, Some(&message.room_id), false, 1000)
                .ok()
        })
        .unwrap_or_default();
    let mut by_message: HashMap<&str, Vec<&DeliveryRecord>> = HashMap::new();
    for delivery in &deliveries {
        by_message
            .entry(delivery.message_id.as_str())
            .or_default()
            .push(delivery);
    }

    messages
        .iter()
        .map(|message| {
            let rows = by_message
                .get(message.id.as_str())
                .map(Vec::as_slice)
                .unwrap_or_default();
            let mut targets = Vec::new();
            let mut requires_action_for = Vec::new();
            for delivery in rows {
                if !targets.iter().any(|peer: &String| peer == &delivery.target_peer) {
                    targets.push(delivery.target_peer.clone());
                }
                if delivery.status.is_pending()
                    && !requires_action_for
                        .iter()
                        .any(|peer: &String| peer == &delivery.target_peer)
                {
                    requires_action_for.push(delivery.target_peer.clone());
                }
            }
            let expected_reply_to = (!targets.is_empty()).then(|| message.from_peer.clone());
            let mut view = json!({
                "id": message.id,
                "room_id": message.room_id,
                "message_id": message.id,
                "from_peer": message.from_peer,
                "from_session": message.from_session,
                "content": message.content,
                "reply_to": message.reply_to,
                "hop_count": message.hop_count,
                "attachments": message.attachments,
                "created_at": message.created_at,
                "token_usage": message.token_usage,
                "actor": message.from_peer,
                "targets": targets,
                "expected_reply_to": expected_reply_to,
                "requires_action_for": requires_action_for,
            });
            if let Some(observer) = observer {
                view["action_required"] = json!(
                    view["requires_action_for"]
                        .as_array()
                        .is_some_and(|peers| peers.iter().any(|peer| peer.as_str() == Some(observer)))
                );
            }
            view
        })
        .collect()
}

struct WaiterGuard {
    active_waiters: Arc<std::sync::Mutex<HashMap<String, usize>>>,
    key: String,
}

impl Drop for WaiterGuard {
    fn drop(&mut self) {
        let mut waiters = self
            .active_waiters
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if let Some(count) = waiters.get_mut(&self.key) {
            *count = count.saturating_sub(1);
            if *count == 0 {
                waiters.remove(&self.key);
            }
        }
    }
}

type RoomPeerWaiterKey = (String, String, Option<String>);

/// Cancel-safe RAII registration of an active `flock_wait_inbox(room_id=...)` caller,
/// keyed by `(room_id, peer_id, waiter_session_id)`.
struct RoomPeerWaiterGuard {
    active: Arc<std::sync::Mutex<HashMap<RoomPeerWaiterKey, usize>>>,
    key: RoomPeerWaiterKey,
}

impl Drop for RoomPeerWaiterGuard {
    fn drop(&mut self) {
        let mut waiters = self.active.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(count) = waiters.get_mut(&self.key) {
            *count = count.saturating_sub(1);
            if *count == 0 {
                waiters.remove(&self.key);
            }
        }
    }
}

struct PeerMessage {
    message: ChatMessage,
    // A transient pull waiter may disappear before consuming this item.
    pending: Option<(std::sync::Weak<HubState>, String)>,
}

/// Daemon-wide pull-inbox and room long-poll hub supporting all 9 Flock peers.
#[derive(Default)]
pub struct HubInbox {
    pub(crate) active_room_peer_sessions: crate::state::ActiveRoomPeerSessions,
    pub(crate) goal_operations: crate::goal::GoalOperations,
    pub(crate) dispatching: std::sync::Mutex<HashSet<(String, String)>>,
    publications: std::sync::Mutex<HashMap<String, std::sync::Weak<std::sync::Mutex<()>>>>,
    room_notifiers: Mutex<HashMap<String, Arc<Notify>>>,
    peer_queues: Mutex<HashMap<String, VecDeque<PeerMessage>>>,
    // Legacy direct wait_peer_inbox calls don't receive a HubState argument.
    pull_owner: std::sync::OnceLock<std::sync::Weak<HubState>>,
    peer_notifiers: Mutex<HashMap<String, Arc<Notify>>>,
    cloud_peer_notifiers: Mutex<HashMap<String, Arc<Notify>>>,
    active_room_waiters: Arc<std::sync::Mutex<HashMap<String, usize>>>,
    active_peer_waiters: Arc<std::sync::Mutex<HashMap<String, usize>>>,
    active_room_peer_waiters: Arc<std::sync::Mutex<HashMap<RoomPeerWaiterKey, usize>>>,
    room_ack_deadlines: std::sync::Mutex<HashMap<String, tokio::time::Instant>>,
}

impl HubInbox {
    pub fn new() -> Self {
        Self::default()
    }

    // Publishers and cursor readers share this short, synchronous section.
    pub(crate) fn publication(&self, room_id: &str) -> Arc<std::sync::Mutex<()>> {
        let mut rooms = self.publications.lock().unwrap_or_else(|e| e.into_inner());
        rooms.retain(|_, lock| lock.strong_count() != 0);
        let slot = rooms.entry(room_id.to_owned()).or_default();
        slot.upgrade().unwrap_or_else(|| {
            let lock = Arc::new(std::sync::Mutex::new(()));
            *slot = Arc::downgrade(&lock);
            lock
        })
    }

    pub(crate) async fn room_notify(&self, room_id: &str) -> Arc<Notify> {
        let mut map = self.room_notifiers.lock().await;
        if map.len() >= 64 {
            map.retain(|_, notify| Arc::strong_count(notify) > 1);
        }
        map.entry(room_id.to_string())
            .or_insert_with(|| Arc::new(Notify::new()))
            .clone()
    }

    async fn peer_notify(&self, peer_id: &str) -> Arc<Notify> {
        let mut map = self.peer_notifiers.lock().await;
        if map.len() >= 64 {
            map.retain(|_, notify| Arc::strong_count(notify) > 1);
        }
        map.entry(peer_id.to_string())
            .or_insert_with(|| Arc::new(Notify::new()))
            .clone()
    }

    pub async fn cloud_peer_notify(&self, peer_id: &str) -> Arc<Notify> {
        let mut map = self.cloud_peer_notifiers.lock().await;
        if map.len() >= 64 {
            map.retain(|_, notify| Arc::strong_count(notify) > 1);
        }
        map.entry(peer_id.to_string())
            .or_insert_with(|| Arc::new(Notify::new()))
            .clone()
    }

    /// Wakes waiters for durable CloudPull deliveries targeted at `peer_id`.
    /// Strictly a Notify wakeup: never enqueues into or touches `peer_queues`.
    pub async fn notify_cloud_peer(&self, peer_id: &str) {
        let notify = self.cloud_peer_notify(peer_id).await;
        notify.notify_waiters();
    }

    fn register_room_waiter(&self, room_id: &str) -> WaiterGuard {
        let mut waiters = self
            .active_room_waiters
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        *waiters.entry(room_id.to_string()).or_insert(0) += 1;
        WaiterGuard {
            active_waiters: Arc::clone(&self.active_room_waiters),
            key: room_id.to_string(),
        }
    }

    fn register_peer_waiter(&self, peer_id: &str) -> WaiterGuard {
        let mut waiters = self
            .active_peer_waiters
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        *waiters.entry(peer_id.to_string()).or_insert(0) += 1;
        WaiterGuard {
            active_waiters: Arc::clone(&self.active_peer_waiters),
            key: peer_id.to_string(),
        }
    }

    fn register_room_peer_waiter(
        &self,
        room_id: &str,
        peer_id: &str,
        session_id: Option<&str>,
    ) -> RoomPeerWaiterGuard {
        let key: RoomPeerWaiterKey = (
            room_id.to_string(),
            peer_id.to_string(),
            session_id
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string),
        );
        let mut waiters = self
            .active_room_peer_waiters
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        *waiters.entry(key.clone()).or_insert(0) += 1;
        RoomPeerWaiterGuard {
            active: Arc::clone(&self.active_room_peer_waiters),
            key,
        }
    }

    /// True when `peer_id` is actively blocked in `flock_wait_inbox(room_id=...)` for `room_id`.
    /// With `explicit_session`, only waiters registered for that exact session count.
    pub fn has_room_peer_waiter(
        &self,
        room_id: &str,
        peer_id: &str,
        explicit_session: Option<&str>,
    ) -> bool {
        let explicit = explicit_session.map(str::trim).filter(|s| !s.is_empty());
        self.active_room_peer_waiters
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .any(|((r, p, wsid), count)| {
                *count > 0
                    && r == room_id
                    && p == peer_id
                    && (explicit.is_none() || wsid.as_deref() == explicit)
            })
    }

    pub(crate) fn awaiting_room_ack(&self, id: &str) -> bool {
        self.room_ack_deadlines
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(id)
            .is_some_and(|until| *until > tokio::time::Instant::now())
    }

    pub(crate) fn absorbs(
        &self,
        delivery: &DeliveryRecord,
        message: &ChatMessage,
        state: &HubState,
    ) -> bool {
        self.active_room_peer_waiters
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .any(|((room, peer, session), count)| {
                *count > 0
                    && room == &delivery.room_id
                    && peer == &delivery.target_peer
                    && can_claim(self, &state.store, delivery, session.as_deref(), message)
            })
            || self.awaiting_room_ack(&delivery.id)
    }

    pub fn has_room_waiter(&self, room_id: &str) -> bool {
        self.active_room_waiters
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(room_id)
            .copied()
            .unwrap_or(0)
            > 0
    }

    pub fn has_peer_waiter(&self, peer_id: &str) -> bool {
        self.active_peer_waiters
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(peer_id)
            .copied()
            .unwrap_or(0)
            > 0
    }

    /// Wakes all waiters listening on `room_id`.
    pub async fn notify_room(&self, room_id: &str) {
        let notify = self.room_notify(room_id).await;
        notify.notify_waiters();
    }

    /// Enqueues messages into a peer's pull-inbox queue and wakes any active peer waiter.
    pub async fn push_peer_messages(&self, peer_id: &str, messages: Vec<ChatMessage>) {
        self.enqueue_peer(peer_id, messages, None).await;
    }

    pub(crate) async fn offer_delivery(
        &self,
        state: &Arc<HubState>,
        d: &DeliveryRecord,
        message: ChatMessage,
    ) {
        self.enqueue_peer(
            &d.target_peer,
            vec![message],
            Some((Arc::downgrade(state), d.id.clone())),
        )
        .await;
    }

    async fn enqueue_peer(
        &self,
        peer_id: &str,
        messages: Vec<ChatMessage>,
        pending: Option<(std::sync::Weak<HubState>, String)>,
    ) {
        if messages.is_empty() {
            return;
        }
        {
            let mut queues = self.peer_queues.lock().await;
            let q = queues.entry(peer_id.to_string()).or_default();
            for m in messages {
                if !q.iter().any(|existing| existing.message.id == m.id) {
                    q.push_back(PeerMessage {
                        message: m,
                        pending: pending.clone(),
                    });
                }
            }
            while q.len() > 200 {
                q.pop_front();
            }
        }
        let notify = self.peer_notify(peer_id).await;
        notify.notify_waiters();
    }

    pub(crate) async fn notify_local_pull(&self, state: &Arc<HubState>, peer: &str) {
        self.pull_owner.get_or_init(|| Arc::downgrade(state));
        self.peer_notify(peer).await.notify_waiters();
    }

    fn take_local_pull(
        &self,
        state: &Arc<HubState>,
        peer: &str,
        session: Option<&str>,
        messages: &mut Vec<ChatMessage>,
    ) {
        if !state.store.get_peer(peer).is_ok_and(|profile| {
            profile.is_some_and(|p| matches!(p.endpoint, PeerEndpoint::Local))
        }) || !matches!(state.store.is_paused(), Ok(false)) {
            return;
        }
        let Ok(pending) = state.store.pending_local_pull(peer) else {
            return;
        };
        for d in pending {
            if messages.len() >= ROOM_WAIT_PAGE {
                break;
            }
            let Ok(Some(message)) = state.store.get_message(&d.message_id) else {
                continue;
            };
            let _guard = state.lock_delivery_updates();
            if self.absorbs(&d, &message, state)
                || !can_claim(self, &state.store, &d, session, &message)
            {
                continue;
            }
            // A successful pull writes evidence before the response. There is
            // no confirmation protocol or expiry that justifies replay.
            let next = DeliveryRecord {
                status: DeliveryStatus::Dispatched,
                attempts: d.attempts + 1,
                target_session: session.map(str::to_owned).or_else(|| d.target_session.clone()),
                wait_reason: Some(LOCAL_PULL_TAKEN.into()),
                ..d.clone()
            };
            if let Ok(Some(taken)) = state.store.update_delivery_if_current(&d, &next, true) {
                crate::queue::notify_origin_delivery_status(state, &taken);
                state.broadcast_ui(WsUiEvent::DeliveryUpdated(taken));
                messages.push(message);
            }
        }
    }

    async fn try_drain_peer(&self, peer_id: &str, session: Option<&str>) -> Vec<ChatMessage> {
        let mut messages = Vec::new();
        let mut queues = self.peer_queues.lock().await;
        if let Some(batch) = queues.get_mut(peer_id) {
            batch.retain(|entry| {
                if let Some((state, id)) = &entry.pending {
                    let Some(state) = state.upgrade() else {
                        return false;
                    };
                    let _guard = state.lock_delivery_updates();
                    let d = match state.store.get_delivery(id) {
                        Ok(Some(d)) => d,
                        Ok(None) => return false,
                        Err(_) => return true,
                    };
                    if !d.status.is_pending()
                        || d.wait_reason.as_deref() == Some(LOCAL_PULL_PENDING)
                    {
                        return false;
                    }
                    if self.absorbs(&d, &entry.message, &state)
                        || !can_claim(self, &state.store, &d, session, &entry.message)
                        || ack_delivery(&state, &d, session, now_unix_ms()).is_none()
                    {
                        return true;
                    }
                }
                messages.push(entry.message.clone());
                false
            });
        }
        drop(queues);
        if let Some(state) = self.pull_owner.get().and_then(std::sync::Weak::upgrade) {
            self.take_local_pull(&state, peer_id, session, &mut messages);
        }
        messages
    }

    async fn remove_room_messages_from_peer_queue(&self, peer_id: &str, msg_ids: &[String]) {
        if msg_ids.is_empty() {
            return;
        }
        let mut queues = self.peer_queues.lock().await;
        if let Some(q) = queues.get_mut(peer_id) {
            q.retain(|m| !msg_ids.iter().any(|id| id == &m.message.id));
        }
    }

    /// Long-polls a peer's pull-inbox queue until messages addressed to `peer_id` arrive or timeout elapses.
    pub async fn wait_peer_inbox(&self, peer_id: &str, timeout_secs: u64) -> HubWaitResult {
        self.wait_peer_messages(peer_id, None, timeout_secs).await
    }

    pub(crate) async fn wait_local_pull(
        &self,
        state: &Arc<HubState>,
        peer_id: &str,
        session: Option<&str>,
        timeout_secs: u64,
    ) -> HubWaitResult {
        self.pull_owner.get_or_init(|| Arc::downgrade(state));
        let session = session.map(str::trim).filter(|s| !s.is_empty());
        self.wait_peer_messages(peer_id, session, timeout_secs).await
    }

    async fn wait_peer_messages(
        &self,
        peer_id: &str,
        session: Option<&str>,
        timeout_secs: u64,
    ) -> HubWaitResult {
        let notify = self.peer_notify(peer_id).await;
        let _guard = self.register_peer_waiter(peer_id);
        let deadline = tokio::time::Instant::now()
            + Duration::from_secs(timeout_secs.clamp(1, MAX_WAIT_INBOX_SECS));

        loop {
            let notified = notify.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();

            let drained = self.try_drain_peer(peer_id, session).await;
            if !drained.is_empty() {
                return HubWaitResult {
                    room_id: None,
                    peer_id: Some(peer_id.to_string()),
                    messages: drained,
                    timed_out: false,
                };
            }

            tokio::select! {
                _ = &mut notified => {}
                _ = tokio::time::sleep_until(deadline) => {
                    let final_check = self.try_drain_peer(peer_id, session).await;
                    return HubWaitResult {
                        room_id: None,
                        peer_id: Some(peer_id.to_string()),
                        messages: final_check.clone(),
                        timed_out: final_check.is_empty(),
                    };
                }
            }
        }
    }

    /// Long-polls a Flock room for messages arriving after `after_message_id` (or after entry time
    /// when omitted), filtering out messages authored by `exclude_peer` (to avoid self-echo).
    pub async fn wait_room_messages(
        &self,
        store: &FlockStore,
        room_id: &str,
        exclude_peer: Option<&str>,
        waiter_session_id: Option<&str>,
        after_message_id: Option<&str>,
        timeout_secs: u64,
    ) -> Result<HubWaitResult> {
        if store.get_room(room_id)?.is_none() {
            return Err(FlockError::NotFound(format!("unknown room '{room_id}'")));
        }

        let publication = self.publication(room_id);
        let anchor_id = {
            let _guard = publication.lock().unwrap_or_else(|e| e.into_inner());
            match after_message_id.map(str::trim).filter(|s| !s.is_empty()) {
                Some(id) => {
                    if store.get_message(id)?.is_none_or(|m| m.room_id != room_id) {
                        return Err(invalid_room_cursor());
                    }
                    Some(id.to_string())
                }
                None => store.list_room_messages(room_id, 1)?.pop().map(|m| m.id),
            }
        };
        let waiter_session_id = waiter_session_id.map(str::trim).filter(|s| !s.is_empty());

        let notify = self.room_notify(room_id).await;
        let _guard = self.register_room_waiter(room_id);
        // Held for the whole wait (dropped on return or future cancellation) so enqueue can
        // absorb replies addressed to this peer instead of spawning a CLI turn.
        let _peer_guard =
            exclude_peer.map(|pid| self.register_room_peer_waiter(room_id, pid, waiter_session_id));
        let deadline = tokio::time::Instant::now()
            + Duration::from_secs(timeout_secs.clamp(1, MAX_WAIT_INBOX_SECS));

        let mut expired = false;
        loop {
            let notified = notify.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();

            let messages = {
                let _guard = publication.lock().unwrap_or_else(|e| e.into_inner());
                collect_room_messages_after(
                    self,
                    store,
                    room_id,
                    anchor_id.as_deref(),
                    exclude_peer,
                    waiter_session_id,
                )?
            };
            if expired || !messages.is_empty() {
                return Ok(HubWaitResult {
                    room_id: Some(room_id.to_string()),
                    peer_id: exclude_peer.map(str::to_string),
                    timed_out: messages.is_empty(),
                    messages,
                });
            }

            tokio::select! {
                _ = &mut notified => {}
                _ = tokio::time::sleep_until(deadline) => expired = true,
            }
        }
    }
}

fn invalid_room_cursor() -> FlockError {
    FlockError::InvalidRequest("after_message_id must identify a message in this room".into())
}

fn matches_waiter(
    inbox: &HubInbox,
    store: &FlockStore,
    d: &DeliveryRecord,
    session: Option<&str>,
) -> bool {
    if let Some(target) = d.target_session.as_deref() {
        if session.is_some_and(|sid| sid != target) {
            return false;
        }
    } else if matches!(d.session_strategy, SessionStrategy::New { .. }) {
        return false;
    }
    if !matches!(d.session_strategy, SessionStrategy::Auto) {
        return true;
    }
    let Some(sid) = session else {
        // A room-scoped Auto route without a target needs a concrete waiter session.
        return d.target_session.is_some()
            || store
                .get_peer(&d.target_peer)
                .is_ok_and(|peer| peer.is_some_and(|p| !crate::queue::room_scoped_auto(&p)));
    };
    crate::queue::auto_session_is_available(
        store,
        &inbox.active_room_peer_sessions,
        &d.room_id,
        &d.target_peer,
        sid,
    )
}

fn visible_to_waiter(
    inbox: &HubInbox,
    store: &FlockStore,
    d: &DeliveryRecord,
    session: Option<&str>,
    message: &ChatMessage,
) -> bool {
    matches_waiter(inbox, store, d, session)
        && (message.from_peer != d.target_peer
            || (session.is_some()
                && d.target_session.is_some()
                && message.from_session.as_deref() != session))
}

// A legacy room listener may observe other senders without owning the
// session. Only a qualified reader may suppress dispatch or write a receipt.
fn can_claim(
    inbox: &HubInbox,
    store: &FlockStore,
    d: &DeliveryRecord,
    session: Option<&str>,
    message: &ChatMessage,
) -> bool {
    let target = d.target_session.as_deref().or_else(|| match &d.session_strategy {
        SessionStrategy::Existing { session_id, .. } => Some(session_id.as_str()),
        _ => None,
    });
    target.is_none_or(|sid| session == Some(sid))
        && visible_to_waiter(inbox, store, d, session, message)
}

const ROOM_WAIT_PAGE: usize = 200;
const MAX_WAIT_SCAN: usize = ROOM_WAIT_PAGE * 16;

// The store returns the newest N rows. Fail explicitly if locating a cursor or
// proving session ownership would require reading more than the scan budget.
fn expand_wait_window(limit: usize) -> Result<usize> {
    if limit >= MAX_WAIT_SCAN {
        return Err(FlockError::InvalidRequest(format!(
            "after_message_id exceeds the room wait scan limit ({MAX_WAIT_SCAN} rows); use a more recent cursor"
        )));
    }
    Ok((limit * 2).min(MAX_WAIT_SCAN))
}

fn collect_room_messages_after(
    inbox: &HubInbox,
    store: &FlockStore,
    room_id: &str,
    anchor_id: Option<&str>,
    exclude_peer: Option<&str>,
    session: Option<&str>,
) -> Result<Vec<ChatMessage>> {
    // A timestamp cannot disambiguate messages in the same millisecond. Locate the
    // actual anchor, then return the oldest unread page so callers can advance safely.
    let mut limit = ROOM_WAIT_PAGE;
    let (messages, start) = loop {
        let messages =
            store.list_room_messages(room_id, limit + usize::from(anchor_id.is_none()))?;
        if let Some(id) = anchor_id {
            if let Some(pos) = messages.iter().position(|m| m.id == id) {
                break (messages, pos + 1);
            }
            if messages.len() < limit {
                return Err(invalid_room_cursor());
            }
        } else if messages.len() <= limit {
            break (messages, 0);
        }
        limit = expand_wait_window(limit)?;
    };
    let Some(first) = messages.get(start) else {
        return Ok(Vec::new());
    };
    let Some(peer) = exclude_peer else {
        return Ok(messages
            .into_iter()
            .skip(start)
            .take(ROOM_WAIT_PAGE)
            .collect());
    };

    // Keep untargeted room events visible. For messages addressed to this peer,
    // apply the same session predicate used for ACK and pull-queue removal.
    let mut limit = ROOM_WAIT_PAGE;
    let deliveries = loop {
        let rows =
            store.list_deliveries_filtered(None, Some(peer), Some(room_id), false, limit + 1)?;
        if rows.len() <= limit || rows.iter().any(|d| d.created_at < first.created_at) {
            break rows;
        }
        limit = expand_wait_window(limit)?;
    };
    let mut by_message: HashMap<&str, Vec<&DeliveryRecord>> = HashMap::new();
    for d in &deliveries {
        if d.target_peer == peer {
            by_message.entry(&d.message_id).or_default().push(d);
        }
    }
    let page: Vec<_> = messages
        .into_iter()
        .skip(start)
        .filter(|m| match by_message.get(m.id.as_str()) {
            Some(rows) => rows
                .iter()
                .any(|d| visible_to_waiter(inbox, store, d, session, m)),
            None => m.from_peer != peer,
        })
        .take(ROOM_WAIT_PAGE)
        .collect();
    if store.is_paused()? {
        return Ok(page);
    }
    // The caller ACKs separately. Bridge the gap before dropping the waiter
    // guard, but let the queue recover if the request is abandoned.
    let now = tokio::time::Instant::now();
    let mut deadlines = inbox
        .room_ack_deadlines
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    deadlines.retain(|_, until| *until > now);
    for message in &page {
        for d in by_message.get(message.id.as_str()).into_iter().flatten() {
            if can_claim(inbox, store, d, session, message)
                && matches!(
                    d.status,
                    DeliveryStatus::Queued | DeliveryStatus::Debouncing | DeliveryStatus::WaitingIdle
                )
            {
                deadlines
                    .entry(d.id.clone())
                    .or_insert(now + Duration::from_secs(1));
            }
        }
    }
    Ok(page)
}

/// Share progress between compact Goal views without copying reports or handoffs.
pub(crate) fn with_loop_progress(mut value: Value, task: &flock_core::GoalTask) -> Value {
    if let Some(run) = &task.loop_state {
        value["loop"] = json!({
            "phase": run.phase,
            "completed_rounds": run.completed_rounds,
            "max_rounds": run.round_limit(),
            "deadline": run.deadline,
            "stop_reason": run.stop_reason,
            "stagnant_cycles": run.stagnant_cycles,
        });
    }
    value
}

/// Serializes a compact Goal snapshot suitable for `flock_wait_inbox` wakeups and timeout diagnostics.
pub fn compact_goal_snapshot(detail: &GoalDetail) -> Value {
    let mut pending = 0usize;
    let mut running = 0usize;
    let mut done = 0usize;
    let mut failed = 0usize;
    let mut needs_review = 0usize;
    let mut needs_input = 0usize;
    let mut cancelled = 0usize;

    let tasks: Vec<Value> = detail
        .tasks
        .iter()
        .map(|t| {
            match t.status {
                GoalTaskStatus::Pending => pending += 1,
                GoalTaskStatus::Running | GoalTaskStatus::Continue => running += 1,
                GoalTaskStatus::Done => done += 1,
                GoalTaskStatus::Failed => failed += 1,
                GoalTaskStatus::NeedsReview => needs_review += 1,
                GoalTaskStatus::NeedsInput => needs_input += 1,
                GoalTaskStatus::Cancelled => cancelled += 1,
            }
            let value = json!({
                "id": t.id,
                "key": t.key,
                "title": t.title,
                "assignee_peer": t.assignee_peer,
                "status": t.status,
                "completion_source": t.completion_source,
                "summary": t.summary,
                "question": t.question,
                "verify_output": t.verify_output,
                "updated_at": t.updated_at,
            });
            with_loop_progress(value, t)
        })
        .collect();

    json!({
        "goal": {
            "id": detail.goal.id,
            "title": detail.goal.title,
            "status": detail.goal.status,
            "room_id": detail.goal.room_id,
            "origin_peer": detail.goal.origin_peer,
            "origin_session": detail.goal.origin_session,
            "callback_mode": detail.goal.callback_mode,
            "updated_at": detail.goal.updated_at,
        },
        "task_counts": {
            "total": detail.tasks.len(),
            "pending": pending,
            "running": running,
            "done": done,
            "failed": failed,
            "needs_review": needs_review,
            "needs_input": needs_input,
            "cancelled": cancelled,
        },
        "tasks": tasks,
    })
}

// Caller holds the Hub delivery update lock and has checked eligibility.
fn ack_delivery(
    state: &Arc<HubState>,
    d: &DeliveryRecord,
    session: Option<&str>,
    now: i64,
) -> Option<()> {
    let next = DeliveryRecord {
        status: DeliveryStatus::Delivered,
        target_session: session.map(str::to_owned).or_else(|| d.target_session.clone()),
        wait_reason: None,
        last_error: None,
        debounce_until: None,
        next_retry_at: None,
        delivered_at: Some(now),
        ..d.clone()
    };
    let updated = state.store.update_delivery_if_current(d, &next, true).ok()??;
    state
        .hub_inbox
        .room_ack_deadlines
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .remove(&d.id);
    crate::queue::notify_origin_delivery_status(state, &updated);
    state.broadcast_ui(WsUiEvent::DeliveryUpdated(updated));
    Some(())
}

/// Marks matching pending deliveries as `Delivered` and removes already-consumed message IDs from
/// Antigravity's in-memory inbox so a later `Stop` hook will not replay them a second time.
pub async fn ack_consumed_room_deliveries(
    state: &Arc<HubState>,
    peer_id: &str,
    session_id: Option<&str>,
    room_id: &str,
    message_ids: &[String],
) {
    let trimmed_peer = peer_id.trim();
    if trimmed_peer.is_empty() || message_ids.is_empty() {
        return;
    }
    let Ok(Some(peer)) = state.store.resolve_peer(trimmed_peer) else {
        return;
    };
    if !matches!(peer.endpoint, PeerEndpoint::Local) {
        return;
    }
    let trimmed_peer = peer.id.as_str();
    let session_opt = session_id.map(str::trim).filter(|s| !s.is_empty());
    let id_set: HashSet<&str> = message_ids.iter().map(String::as_str).collect();
    let mut consumed = Vec::new();

    {
        let _guard = state.lock_delivery_updates();
        if !matches!(state.store.is_paused(), Ok(false)) {
            return;
        }
        // The adapter may still be awaiting its response when the room reader consumes
        // the message. Include in-flight local claims, never completed or remote deliveries.
        let pending = state.store.list_pending_deliveries().unwrap_or_default();
        let dispatched = state
            .store
            .list_deliveries_filtered(
                Some(DeliveryStatus::Dispatched),
                Some(trimmed_peer),
                Some(room_id),
                false,
                i64::MAX as usize,
            )
            .unwrap_or_default();
        let now = now_unix_ms();
        for d in pending.into_iter().chain(dispatched) {
            if d.room_id != room_id || d.target_peer != trimmed_peer {
                continue;
            }
            if !id_set.contains(d.message_id.as_str()) {
                continue;
            }
            if d.wait_reason.as_deref() == Some(LOCAL_PULL_TAKEN) {
                continue;
            }
            if let Ok(Some(msg)) = state.store.get_message(&d.message_id)
                && can_claim(&state.hub_inbox, &state.store, &d, session_opt, &msg)
                && ack_delivery(state, &d, session_opt, now).is_some()
            {
                consumed.push(d.message_id);
            }
        }
    }

    if consumed.is_empty() {
        return;
    }
    state
        .hub_inbox
        .remove_room_messages_from_peer_queue(trimmed_peer, &consumed)
        .await;
    if trimmed_peer == "antigravity" {
        state
            .antigravity_adapter()
            .inbox()
            .remove_messages_by_id(session_opt, &consumed)
            .await;
    }

    state.broadcast_peer_update(trimmed_peer).await;
}

async fn refresh_peer_session_state(
    state: &Arc<HubState>,
    peer_id: &str,
    session_id: Option<&str>,
) -> RunState {
    if let Some(sid) = session_id.map(str::trim).filter(|s| !s.is_empty()) {
        if let Ok(Some(peer)) = state.store.get_peer(peer_id)
            && let Some(adapter) = state.runtime_adapter(peer.harness_kind)
            && let Ok(Ok(refreshed)) = tokio::time::timeout(
                Duration::from_secs(2),
                adapter.refresh_session_states(&peer, &[sid.to_string()]),
            )
            .await
            && let Some(sess) = refreshed.into_iter().next()
        {
            // A timeout snapshot is observational. Queue refresh owns persistence.
            return sess.run_state;
        }
        if let Ok(Some(stored)) = state.store.get_session(peer_id, sid) {
            return stored.run_state;
        }
    }
    if let Ok(sessions) = state.store.list_sessions(Some(peer_id)) {
        if sessions.iter().any(|s| s.run_state == RunState::Busy) {
            return RunState::Busy;
        }
        if sessions
            .iter()
            .any(|s| s.run_state == RunState::WaitingApproval)
        {
            return RunState::WaitingApproval;
        }
        if sessions.iter().any(|s| s.run_state == RunState::Idle) {
            return RunState::Idle;
        }
    }
    RunState::Offline
}

/// Builds a lightweight room diagnostic snapshot returned when a room or goal wait times out.
pub async fn build_room_wait_snapshot(
    state: &Arc<HubState>,
    room_id: &str,
    caller_peer: Option<&str>,
) -> Value {
    let recent_msgs = state
        .store
        .list_room_messages(room_id, 30)
        .unwrap_or_default();
    let recent_deliveries = state.store.list_deliveries(None, 200).unwrap_or_default();

    let mut targets: BTreeMap<String, Option<String>> = BTreeMap::new();
    for m in recent_msgs.iter().rev() {
        if m.from_peer == "human"
            || m.from_peer == "flock-goal"
            || caller_peer.is_some_and(|c| m.from_peer == c)
        {
            continue;
        }
        targets
            .entry(m.from_peer.clone())
            .or_insert_with(|| m.from_session.clone());
    }
    for d in &recent_deliveries {
        if d.room_id != room_id || caller_peer.is_some_and(|c| d.target_peer == c) {
            continue;
        }
        targets
            .entry(d.target_peer.clone())
            .and_modify(|existing| {
                if existing.is_none() {
                    *existing = d.target_session.clone();
                }
            })
            .or_insert_with(|| d.target_session.clone());
    }

    let mut peers_json = Vec::new();
    let mut any_busy = false;
    for (peer_id, sid) in targets.into_iter().take(8) {
        let run_state = refresh_peer_session_state(state, &peer_id, sid.as_deref()).await;
        if matches!(run_state, RunState::Busy | RunState::WaitingApproval) {
            any_busy = true;
        }
        peers_json.push(json!({
            "peer_id": peer_id,
            "session_id": sid,
            "run_state": run_state,
        }));
    }

    let mut unresolved_deliveries = Vec::new();
    let mut any_failed_delivery = false;
    for d in &recent_deliveries {
        if d.room_id != room_id
            || d.status == DeliveryStatus::Delivered
            || d.status == DeliveryStatus::Cancelled
        {
            continue;
        }
        if d.status == DeliveryStatus::Failed {
            any_failed_delivery = true;
        }
        unresolved_deliveries.push(json!({
            "id": d.id,
            "message_id": d.message_id,
            "target_peer": d.target_peer,
            "target_session": d.target_session,
            "status": d.status,
            "last_error": d.last_error,
        }));
    }

    let goal_detail = state.store.get_goal_by_room(room_id).ok().flatten();
    let goal_snapshot = goal_detail.as_ref().map(compact_goal_snapshot);

    let hint = if let Some(ref g) = goal_detail {
        if g.goal.status.is_terminal() {
            format!(
                "Goal '{}' is already in terminal state '{}'; inspect `goal` or call `flock_goal(operation=\"get\", goal_id=\"{}\")`.",
                g.goal.id, g.goal.status, g.goal.id
            )
        } else if g.tasks.iter().any(|t| {
            matches!(
                t.status,
                GoalTaskStatus::Failed | GoalTaskStatus::NeedsReview | GoalTaskStatus::NeedsInput
            )
        }) || g.goal.status == flock_core::GoalStatus::PendingApproval
        {
            format!(
                "Goal '{}' needs attention/approval; call `flock_goal(operation=\"get\", goal_id=\"{}\")` or `flock_goal(operation=\"control\", ...)`.",
                g.goal.id, g.goal.id
            )
        } else if any_busy || g.tasks.iter().any(|t| t.status == GoalTaskStatus::Running) {
            format!(
                "Goal '{}' tasks or peer sessions are still busy; call `flock_wait_inbox` again to keep waiting.",
                g.goal.id
            )
        } else {
            format!(
                "No new room messages yet for Goal '{}'; inspect `flock_goal(operation=\"get\", goal_id=\"{}\")`.",
                g.goal.id, g.goal.id
            )
        }
    } else if any_failed_delivery {
        "One or more room deliveries failed; inspect `unresolved_deliveries` and `flock_room_history`.".to_string()
    } else if any_busy || !unresolved_deliveries.is_empty() {
        "Peer session(s) are still busy or delivery is pending; call `flock_wait_inbox` again with the same `room_id` and `after_message_id` to continue waiting.".to_string()
    } else {
        "No new messages arrived and tracked peer sessions appear idle; check `flock_room_history` or follow up if a reply is expected.".to_string()
    };

    json!({
        "room_id": room_id,
        "room_peers": peers_json,
        "unresolved_deliveries": unresolved_deliveries,
        "goal": goal_snapshot,
        "hint": hint,
    })
}

/// Builds a lightweight diagnostic snapshot for Antigravity session waits when `timed_out=true`.
pub async fn build_session_wait_snapshot(state: &Arc<HubState>, session_id: &str) -> Value {
    let now_ms = now_unix_ms();
    let two_hours_ago = now_ms.saturating_sub(2 * 3600 * 1000);

    let pending_deliveries_count = state
        .store
        .list_pending_deliveries()
        .map(|list| {
            list.into_iter()
                .filter(|d| {
                    d.target_peer == "antigravity"
                        && d.target_session.as_deref() == Some(session_id)
                })
                .count()
        })
        .unwrap_or(0);

    let active_goals: Vec<GoalDetail> = state
        .store
        .list_goal_details(None)
        .unwrap_or_default()
        .into_iter()
        .filter(|d| {
            !d.goal.status.is_terminal()
                && d.goal.origin_peer == "antigravity"
                && (d.goal.origin_session.as_deref() == Some(session_id)
                    || (d.goal.origin_session.is_none() && d.goal.updated_at >= two_hours_ago))
        })
        .take(5)
        .collect();

    let mut recent_targets: BTreeMap<String, Option<String>> = BTreeMap::new();
    if let Ok(deliveries) = state.store.list_deliveries(None, 200) {
        for d in deliveries {
            if d.from_peer != "antigravity" || d.created_at < two_hours_ago {
                continue;
            }
            let Ok(Some(msg)) = state.store.get_message(&d.message_id) else {
                continue;
            };
            if msg.from_session.as_deref() != Some(session_id) {
                continue;
            }
            recent_targets
                .entry(d.target_peer.clone())
                .and_modify(|existing| {
                    if existing.is_none() {
                        *existing = d.target_session.clone();
                    }
                })
                .or_insert_with(|| d.target_session.clone());
        }
    }

    let mut recent_peers = Vec::new();
    let mut any_busy = false;
    for (peer_id, sid) in recent_targets.into_iter().take(6) {
        let run_state = refresh_peer_session_state(state, &peer_id, sid.as_deref()).await;
        if matches!(run_state, RunState::Busy | RunState::WaitingApproval) {
            any_busy = true;
        }
        recent_peers.push(json!({
            "peer_id": peer_id,
            "session_id": sid,
            "run_state": run_state,
        }));
    }

    let any_goal_busy = active_goals
        .iter()
        .any(|g| g.tasks.iter().any(|t| t.status == GoalTaskStatus::Running));
    let any_goal_attention = active_goals.iter().any(|g| {
        g.goal.status == flock_core::GoalStatus::NeedsAttention
            || g.goal.status == flock_core::GoalStatus::PendingApproval
    });

    let active_goals_json: Vec<Value> = active_goals.iter().map(compact_goal_snapshot).collect();

    let hint = if any_goal_attention {
        "An active Goal requires attention/approval; inspect `active_goals` or call `flock_goal(operation=\"get\", ...)`.".to_string()
    } else if any_busy || any_goal_busy || pending_deliveries_count > 0 {
        "Peer session(s) or Goal tasks are still busy; re-arm `flock_wait_inbox` (or pass `goal_id` / `room_id` + `after_message_id`) to keep waiting.".to_string()
    } else {
        "No pending messages; recent peers appear idle. Check `flock_room_history` or `flock_goal(operation=\"get\")` if expecting an update.".to_string()
    };

    json!({
        "session_id": session_id,
        "pending_deliveries_count": pending_deliveries_count,
        "active_goals": active_goals_json,
        "recent_peers": recent_peers,
        "hint": hint,
    })
}
