use crate::state::HubState;
use flock_core::{
    ChatMessage, DeliveryRecord, DeliveryStatus, FlockError, GoalDetail, GoalTaskStatus,
    MAIN_CHANNEL_ID, PeerEndpoint, Result, RunState, SessionStrategy, WsUiEvent, now_unix_ms,
};
use flock_store::{AWAITING_DISPATCH_START, FlockStore, LOCAL_PULL_PENDING, LOCAL_PULL_TAKEN};
use serde_json::{Value, json};
use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::Notify;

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
    // Evidence is tied to this poll, never inferred from the last stored ACK.
    receipts: WaitReceipts,
}

#[derive(Debug, Default, Clone)]
struct WaitReceipts {
    owner: std::sync::Weak<HubState>,
    peer: Option<String>,
    session: Option<String>,
    channel: Option<String>,
    claimed: HashSet<String>,
    offered: Vec<DeliveryRecord>,
}

impl HubWaitResult {
    pub async fn acknowledge(
        &mut self,
        state: &Arc<HubState>,
        channel_id: &str,
        session: Option<&str>,
    ) {
        let (Some(peer), Some(room)) = (&self.peer_id, &self.room_id) else {
            return;
        };
        let session = session.map(str::trim).filter(|s| !s.is_empty());
        // Two stores may contain byte-identical rows. Only the reader's Hub,
        // stream and session can turn its observation into a receipt.
        if !std::ptr::eq(self.receipts.owner.as_ptr(), Arc::as_ptr(state))
            || self.receipts.peer.as_ref() != Some(peer)
            || self.receipts.session.as_deref() != session
            || self.receipts.channel.as_deref() != Some(channel_id)
        {
            return;
        }
        let offers = std::mem::take(&mut self.receipts.offered);
        // Use the version observed by this reader. Re-querying IDs after an
        // intervening cancellation/retry could acknowledge a different attempt.
        let claimed = acknowledge_offers(state, peer, session, room, channel_id, offers);
        self.receipts.claimed.extend(claimed);
        clear_consumed(state, peer, session, &self.receipts.claimed).await;
    }

    pub fn formatted(&self, store: &FlockStore) -> Vec<Value> {
        let own = self.receipts.peer == self.peer_id
            && self
                .receipts
                .owner
                .upgrade()
                .is_some_and(|state| std::ptr::eq(&state.store, store));
        project_messages(store, &self.messages, self.peer_id.as_deref(), |m, _| {
            own && self.receipts.claimed.contains(&m.id)
        })
    }
}

/// Plain history conveys whom the message targets, never a fresh instruction.
pub fn format_room_messages(
    store: &FlockStore,
    messages: &[ChatMessage],
    observer: Option<&str>,
) -> Vec<Value> {
    project_messages(store, messages, observer, |_, _| false)
}

/// The native listener has taken these messages from its own session inbox.
pub fn format_native_messages(
    store: &FlockStore,
    messages: &[ChatMessage],
    peer: &str,
    session: &str,
) -> Vec<Value> {
    project_messages(store, messages, Some(peer), |_, rows| {
        rows.iter().any(|d| {
            d.target_peer == peer
                && d.target_session.as_deref() == Some(session)
                && !matches!(d.status, DeliveryStatus::Cancelled | DeliveryStatus::Failed)
        })
    })
}

/// Use the same persisted evidence for history, live messages, delivery
/// updates and reconnect snapshots. Legacy rows have no inferred request.
pub(crate) fn room_request_views(
    store: &FlockStore,
    room: &str,
    ids: &[String],
) -> Result<HashMap<String, Value>> {
    let requests = store.room_requests_for_messages(room, ids)?;
    if requests.is_empty() {
        return Ok(HashMap::new());
    }
    let owners: Vec<_> = requests
        .values()
        .flat_map(|r| [r.request_id.as_str(), r.root_request_id.as_str()])
        .collect();
    let outcomes = store
        .room_request_outcomes(room, &owners)
        .unwrap_or_else(|error| {
            tracing::warn!(%error, "could not project request outcomes");
            HashMap::new()
        });
    requests
        .into_iter()
        .map(|(id, request)| {
            let mut view = serde_json::to_value(&request)?;
            if let Some(current) = outcomes.get(&request.request_id) {
                view["request_status"] = current.status.into();
                view["request_status_rev"] = current.revision.into();
                if current.status == "stopped" {
                    view["request_stopped"] = true.into();
                }
            }
            if let Some(root) = outcomes.get(&request.root_request_id) {
                view["root_request_status"] = root.status.into();
                view["root_request_status_rev"] = root.revision.into();
            }
            Ok((id, view))
        })
        .collect()
}

fn project_messages(
    store: &FlockStore,
    messages: &[ChatMessage],
    observer: Option<&str>,
    claimed: impl Fn(&ChatMessage, &[DeliveryRecord]) -> bool,
) -> Vec<Value> {
    // Pull pages can span rooms. Restrict both dimensions of the lookup so
    // neither high volume nor a similarly named room can hide a recipient.
    let mut pages: HashMap<&str, Vec<String>> = HashMap::new();
    for message in messages {
        pages
            .entry(&message.room_id)
            .or_default()
            .push(message.id.clone());
    }
    let mut by_message: HashMap<(String, String), Vec<DeliveryRecord>> = HashMap::new();
    let mut requests = HashMap::new();
    for (room, ids) in pages {
        if let Ok(views) = room_request_views(store, room, &ids) {
            requests.extend(views);
        }
        let keys: Vec<_> = ids.iter().map(String::as_str).collect();
        if let Ok(rows) = store.list_deliveries_for_messages(room, &keys) {
            for delivery in rows {
                by_message
                    .entry((delivery.room_id.clone(), delivery.message_id.clone()))
                    .or_default()
                    .push(delivery);
            }
        }
    }
    messages
        .iter()
        .map(|message| {
            let key = (message.room_id.clone(), message.id.clone());
            let rows = by_message.get(&key).map_or(&[][..], Vec::as_slice);
            let action = observer.is_some() && claimed(message, rows);
            project_message(store, message, rows, requests.get(&message.id), action)
        })
        .collect()
}

fn project_message(
    store: &FlockStore,
    message: &ChatMessage,
    rows: &[DeliveryRecord],
    request: Option<&Value>,
    action: bool,
) -> Value {
    let mut targets = Vec::new();
    let mut pending = Vec::new();
    for delivery in rows {
        if !targets.contains(&delivery.target_peer) {
            targets.push(delivery.target_peer.clone());
        }
        if delivery.status.is_pending() && !pending.contains(&delivery.target_peer) {
            pending.push(delivery.target_peer.clone());
        }
    }
    // The immediate addressee replies to the author. Request metadata also
    // records where the coordinator should deliver the final result.
    let expected_reply_to = (!targets.is_empty()).then_some(&message.from_peer);
    let channel = store
        .message_channel_id(&message.room_id, &message.id)
        .ok()
        .flatten();
    let mut view = json!({
        "id": message.id,
        "message_id": message.id,
        "room_id": message.room_id,
        "channel_id": channel,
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
        "requires_action_for": pending,
        "pending_for": pending,
        "action_required": action,
        "claimed_now": action,
        "deliveries": rows,
    });
    if let Some(Value::Object(fields)) = request {
        view.as_object_mut()
            .expect("message object")
            .extend(fields.clone());
    }
    view
}

type Waiters<K> = Arc<std::sync::Mutex<HashMap<K, usize>>>;
type PeerWaiterKey = (String, Option<String>);
type Notifiers<K> = std::sync::Mutex<HashMap<K, Arc<Notify>>>;

// A poll can be parked indefinitely after its first Pending. Never queue
// behind such a poll for an async map lock: in a busy task it can yield
// before registering, blocking the publisher that would wake the readers.
// Only clone the notifier under this lock. All waits happen after release.
fn notifier<K: Eq + std::hash::Hash>(registry: &Notifiers<K>, key: K) -> Arc<Notify> {
    let mut map = registry.lock().unwrap_or_else(|e| e.into_inner());
    if map.len() >= 64 {
        map.retain(|_, notify| Arc::strong_count(notify) > 1);
    }
    map.entry(key)
        .or_insert_with(|| Arc::new(Notify::new()))
        .clone()
}

#[derive(Clone, PartialEq, Eq, Hash)]
struct RoomPeerWaiterKey {
    store: usize,
    room: String,
    channel: String,
    peer: String,
    session: Option<String>,
    after: Option<String>,
}

struct WaiterGuard<K: Eq + std::hash::Hash> {
    active_waiters: Waiters<K>,
    key: K,
    wake_pull: Option<Arc<Notify>>,
}

impl<K: Eq + std::hash::Hash + Clone> WaiterGuard<K> {
    fn register(active_waiters: &Waiters<K>, key: K) -> Self {
        let mut waiters = active_waiters.lock().unwrap_or_else(|e| e.into_inner());
        *waiters.entry(key.clone()).or_insert(0) += 1;
        Self {
            active_waiters: Arc::clone(active_waiters),
            key,
            wake_pull: None,
        }
    }
}

impl<K: Eq + std::hash::Hash> Drop for WaiterGuard<K> {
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
        drop(waiters);
        // A concurrent Pull may have deferred to this reader just before
        // the HTTP request was dropped, timed out or returned a partial page.
        if let Some(wake) = &self.wake_pull {
            wake.notify_waiters();
        }
    }
}

// A reader may start before the inbox is attached. Its borrow keeps the store
// in place for the lifetime of the registration; never dereference this key.
fn waiter_store_id(store: &FlockStore) -> usize {
    std::ptr::from_ref(store).addr()
}

#[derive(Clone)]
struct PeerMessage {
    message: ChatMessage,
    // A transient pull waiter may disappear before consuming this item.
    pending: Option<DeliveryRecord>,
}

#[derive(Clone, Copy)]
struct AckWindow {
    version: i64,
    expires: tokio::time::Instant,
}

/// Daemon-wide pull-inbox and room long-poll hub supporting all 9 Flock peers.
#[derive(Default)]
pub struct HubInbox {
    pub(crate) active_room_peer_sessions: crate::state::ActiveRoomPeerSessions,
    pub(crate) goal_operations: crate::goal::GoalOperations,
    pub(crate) dispatching: std::sync::Mutex<HashSet<(String, String)>>,
    publications: std::sync::Mutex<HashMap<String, std::sync::Weak<std::sync::Mutex<()>>>>,
    room_notifiers: Notifiers<(String, String)>,
    // The inbox is constructed before its owning HubState. Both room and peer
    // reads need the same delivery lock and ACK path as the queue worker.
    delivery_state: std::sync::OnceLock<std::sync::Weak<HubState>>,
    peer_queues: std::sync::Mutex<HashMap<String, VecDeque<PeerMessage>>>,
    peer_notifiers: Notifiers<String>,
    cloud_peer_notifiers: Notifiers<String>,
    active_room_waiters: Waiters<String>,
    active_peer_waiters: Waiters<PeerWaiterKey>,
    active_room_peer_waiters: Waiters<RoomPeerWaiterKey>,
    room_ack_deadlines: std::sync::Mutex<HashMap<String, AckWindow>>,
}

impl HubInbox {
    pub fn new() -> Self {
        Self::default()
    }

    // There is one store-less peer queue API per inbox. Never let a second
    // publisher stage items (or mark them Delivered) under the first one's lock.
    pub(crate) fn attach_delivery_state(&self, state: &Arc<HubState>) -> Result<()> {
        self.delivery_state.get_or_init(|| Arc::downgrade(state));
        if !self.is_owner(state) {
            return Err(FlockError::Internal(
                "inbox already belongs to another hub state".into(),
            ));
        }
        Ok(())
    }

    fn is_owner(&self, state: &HubState) -> bool {
        self.delivery_state
            .get()
            .is_some_and(|owner| std::ptr::eq(owner.as_ptr(), state))
    }

    fn delivery_state(&self) -> Option<Arc<HubState>> {
        self.delivery_state.get()?.upgrade()
    }

    fn owner_for(&self, store: &FlockStore) -> Option<Arc<HubState>> {
        self.delivery_state()
            .filter(|state| std::ptr::eq(&state.store, store))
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
        self.channel_notify(room_id, MAIN_CHANNEL_ID)
    }

    fn channel_notify(&self, room_id: &str, channel_id: &str) -> Arc<Notify> {
        notifier(
            &self.room_notifiers,
            (room_id.to_owned(), channel_id.to_owned()),
        )
    }

    fn peer_notify(&self, peer_id: &str) -> Arc<Notify> {
        notifier(&self.peer_notifiers, peer_id.to_owned())
    }

    pub async fn cloud_peer_notify(&self, peer_id: &str) -> Arc<Notify> {
        notifier(&self.cloud_peer_notifiers, peer_id.to_owned())
    }

    /// Wakes waiters for durable CloudPull deliveries targeted at `peer_id`.
    /// Strictly a Notify wakeup: never enqueues into or touches `peer_queues`.
    pub async fn notify_cloud_peer(&self, peer_id: &str) {
        let notify = self.cloud_peer_notify(peer_id).await;
        notify.notify_waiters();
    }

    fn register_room_waiter(&self, room_id: &str) -> WaiterGuard<String> {
        WaiterGuard::register(&self.active_room_waiters, room_id.to_string())
    }

    fn register_room_peer_waiter(
        &self,
        store: &FlockStore,
        room_id: &str,
        channel_id: &str,
        peer_id: &str,
        session_id: Option<&str>,
        after: Option<String>,
    ) -> WaiterGuard<RoomPeerWaiterKey> {
        let key = RoomPeerWaiterKey {
            store: waiter_store_id(store),
            room: room_id.to_owned(),
            channel: channel_id.to_owned(),
            peer: peer_id.to_owned(),
            session: session_id.map(str::to_owned),
            after,
        };
        WaiterGuard::register(&self.active_room_peer_waiters, key)
    }

    /// True when `peer_id` is actively blocked in `flock_wait_inbox(room_id=...)` for `room_id`.
    /// With `explicit_session`, only waiters registered for that exact session count.
    pub fn has_room_peer_waiter(
        &self,
        room_id: &str,
        peer_id: &str,
        explicit_session: Option<&str>,
    ) -> bool {
        self.has_channel_peer_waiter(room_id, MAIN_CHANNEL_ID, peer_id, explicit_session)
    }

    pub fn has_channel_peer_waiter(
        &self,
        room_id: &str,
        channel_id: &str,
        peer_id: &str,
        explicit_session: Option<&str>,
    ) -> bool {
        let explicit = explicit_session.map(str::trim).filter(|s| !s.is_empty());
        let owner = self.delivery_state();
        self.active_room_peer_waiters
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .any(|(key, count)| {
                *count > 0
                    && owner
                        .as_ref()
                        .is_none_or(|s| key.store == waiter_store_id(&s.store))
                    && key.room == room_id
                    && key.channel == channel_id
                    && key.peer == peer_id
                    && (explicit.is_none() || key.session.as_deref() == explicit)
            })
    }

    /// Only a waiter on the delivery's own stream (or its reply parent's
    /// stream before publication) is positive evidence of a live route.
    pub(crate) fn has_exact_message_peer_waiter(
        &self,
        store: &FlockStore,
        room_id: &str,
        message_id: &str,
        peer_id: &str,
        session_id: &str,
    ) -> bool {
        let Ok(Some(channel_id)) = store.message_channel_id(room_id, message_id) else {
            return false;
        };
        self.active_room_peer_waiters
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .keys()
            .any(|key| {
                key.store == waiter_store_id(store)
                    && key.room == room_id
                    && key.channel == channel_id
                    && key.peer == peer_id
                    && key.session.as_deref() == Some(session_id)
            })
    }

    pub(crate) fn awaiting_room_ack(&self, state: &HubState, id: &str) -> bool {
        if !self.is_owner(state) {
            return false;
        }
        let window = self
            .room_ack_deadlines
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(id)
            .copied();
        // A retry, resume or retarget increments the Store version. An old
        // reader must never hold back dispatch of a newer attempt.
        window.is_some_and(|w| {
            w.expires > tokio::time::Instant::now()
                && state
                    .store
                    .get_delivery(id)
                    .is_ok_and(|row| row.is_some_and(|d| d.updated_at == w.version))
        })
    }

    pub(crate) fn absorbs(
        &self,
        delivery: &DeliveryRecord,
        message: &ChatMessage,
        channel_id: &str,
        state: &HubState,
    ) -> bool {
        if self.awaiting_room_ack(state, &delivery.id) {
            return true;
        }
        // Never hold the registrations mutex while checking the Store. A
        // publisher may be checking the same stream under a write transaction.
        let readers: Vec<_> = self
            .active_room_peer_waiters
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .filter_map(|(key, count)| {
                (*count > 0
                    && key.store == waiter_store_id(&state.store)
                    && key.room == delivery.room_id
                    && key.channel == channel_id
                    && key.peer == delivery.target_peer)
                    .then(|| (key.session.clone(), key.after.clone()))
            })
            .collect();
        readers.iter().any(|(sid, after)| {
            after.as_deref().is_none_or(|anchor| {
                state
                    .store
                    .channel_message_follows(&delivery.room_id, channel_id, &message.id, anchor)
                    .unwrap_or(false)
            }) && can_claim(state, channel_id, delivery, sid.as_deref(), message)
        })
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
            .keys()
            .any(|(peer, _)| peer == peer_id)
    }

    /// A registered peer listener can defer an automatic push only when it
    /// could actually take this delivery. Check the Store outside the lock.
    pub(crate) fn can_offer_auto(
        &self,
        state: &HubState,
        delivery: &DeliveryRecord,
        channel: &str,
        message: &ChatMessage,
    ) -> bool {
        if delivery.target_session.is_some()
            || !matches!(delivery.session_strategy, SessionStrategy::Auto)
        {
            return false;
        }
        let sessions: Vec<_> = self
            .active_peer_waiters
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .keys()
            .filter(|(peer, _)| peer == &delivery.target_peer)
            .map(|(_, sid)| sid.clone())
            .collect();
        !sessions.is_empty()
            && state
                .store
                .get_peer(&delivery.target_peer)
                .is_ok_and(|peer| peer.is_some_and(|p| !crate::queue::room_scoped_auto(&p)))
            && sessions
                .iter()
                .any(|sid| can_claim(state, channel, delivery, sid.as_deref(), message))
    }

    /// Legacy publishers (including goals) write to main.
    pub async fn notify_room(&self, room_id: &str) {
        let notify = self.room_notify(room_id).await;
        notify.notify_waiters();
    }

    pub async fn notify_channel(&self, room_id: &str, channel_id: &str) {
        self.channel_notify(room_id, channel_id).notify_waiters();
    }

    /// Owner-local push, also usable with a standalone inbox. Store-backed
    /// publishers must attach their state before publishing to this queue.
    pub async fn push_peer_messages(&self, peer_id: &str, messages: Vec<ChatMessage>) {
        self.enqueue_peer(peer_id, messages, None);
        self.notify_peer(peer_id).await;
    }

    pub(crate) async fn notify_peer(&self, peer_id: &str) {
        self.peer_notify(peer_id).notify_waiters();
    }

    pub(crate) async fn offer_delivery(&self, d: &DeliveryRecord, message: ChatMessage) {
        self.enqueue_peer(&d.target_peer, vec![message], Some(d.clone()));
        self.notify_peer(&d.target_peer).await;
    }

    fn enqueue_peer(
        &self,
        peer_id: &str,
        messages: Vec<ChatMessage>,
        pending: Option<DeliveryRecord>,
    ) {
        if messages.is_empty() {
            return;
        }
        let mut queues = self.peer_queues.lock().unwrap_or_else(|e| e.into_inner());
        let q = queues.entry(peer_id.to_string()).or_default();
        for m in messages {
            if let Some(existing) = q.iter_mut().find(|existing| existing.message.id == m.id) {
                if let Some(fresh) = &pending
                    && existing
                        .pending
                        .as_ref()
                        .is_none_or(|old| old.updated_at < fresh.updated_at)
                {
                    existing.pending = Some(fresh.clone());
                }
            } else {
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

    pub(crate) async fn notify_local_pull(&self, state: &Arc<HubState>, peer: &str) {
        if self.attach_delivery_state(state).is_ok() {
            self.notify_peer(peer).await;
        }
    }

    /// A room waiter may already have scanned the reply while paused. The
    /// queue correctly defers to that waiter, so wake its exact stream too.
    pub(crate) async fn notify_resumed(
        &self,
        state: &Arc<HubState>,
        deliveries: &[DeliveryRecord],
    ) {
        if deliveries.is_empty() || self.attach_delivery_state(state).is_err() {
            return;
        }
        let mut streams = HashSet::new();
        let mut pulls = HashSet::new();
        for row in deliveries
            .iter()
            .filter(|d| d.status == DeliveryStatus::Queued)
        {
            if self.has_room_waiter(&row.room_id)
                && let Ok(Some(channel)) = state
                    .store
                    .message_channel_id(&row.room_id, &row.message_id)
            {
                streams.insert((&row.room_id, channel));
            }
            if row.wait_reason.as_deref() == Some(LOCAL_PULL_PENDING)
                && self.has_peer_waiter(&row.target_peer)
            {
                pulls.insert(&row.target_peer);
            }
        }
        for (room, channel) in streams {
            self.notify_channel(room, &channel).await;
        }
        for peer in pulls {
            self.notify_peer(peer).await;
        }
    }

    fn take_local_pull(
        &self,
        state: &Arc<HubState>,
        peer: &str,
        session: Option<&str>,
        messages: &mut Vec<ChatMessage>,
    ) {
        if !state
            .store
            .get_peer(peer)
            .is_ok_and(|profile| profile.is_some_and(|p| matches!(p.endpoint, PeerEndpoint::Local)))
            || !matches!(state.store.is_paused(), Ok(false))
        {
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
            let Ok(Some(channel)) = state.store.message_channel_id(&d.room_id, &d.message_id)
            else {
                continue;
            };
            if self.absorbs(&d, &message, &channel, state)
                || !can_claim(state, &channel, &d, session, &message)
            {
                continue;
            }
            // A successful pull writes evidence before the response. There is
            // no confirmation protocol or expiry that justifies replay.
            let next = DeliveryRecord {
                status: DeliveryStatus::Dispatched,
                attempts: d.attempts + 1,
                target_session: session
                    .map(str::to_owned)
                    .or_else(|| d.target_session.clone()),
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

    fn try_drain_peer(&self, peer_id: &str, session: Option<&str>) -> HubWaitResult {
        // Never hold the peer cache lock while acquiring a publication or
        // delivery lock. A transient push offer is only a hint. The durable
        // record and its attempt version decide whether the claim succeeds.
        let batch = {
            let mut queues = self.peer_queues.lock().unwrap_or_else(|e| e.into_inner());
            let items = queues.remove(peer_id).unwrap_or_default();
            // Standalone messages are taken immediately. Leave live offers
            // visible until a qualified reader wins the durable claim.
            let pending: VecDeque<_> = items
                .iter()
                .filter(|m| m.pending.is_some())
                .cloned()
                .collect();
            if !pending.is_empty() {
                queues.insert(peer_id.to_owned(), pending);
            }
            items
        };
        let state = self.delivery_state();
        let mut receipts = WaitReceipts::default();
        let mut messages = Vec::new();
        let mut consumed = HashMap::new();
        for entry in batch {
            if let Some(d) = entry.pending {
                let Some(state) = &state else { continue };
                let publication = self.publication(&entry.message.room_id);
                let _publication_guard = publication.lock().unwrap_or_else(|e| e.into_inner());
                let _guard = state.lock_delivery_updates();
                if state.store.get_delivery(&d.id).ok().flatten().as_ref() != Some(&d) {
                    consumed.insert(d.id, d.updated_at);
                    continue;
                }
                let Ok(Some(channel)) = state.store.message_channel_id(&d.room_id, &d.message_id)
                else {
                    continue;
                };
                if d.target_peer != peer_id
                    || !d.status.is_pending()
                    || d.wait_reason.as_deref() == Some(LOCAL_PULL_PENDING)
                    || self.absorbs(&d, &entry.message, &channel, state)
                    || !can_claim(state, &channel, &d, session, &entry.message)
                    || ack_delivery(state, &d, session, now_unix_ms()).is_none()
                {
                    continue;
                }
                consumed.insert(d.id, d.updated_at);
                receipts.claimed.insert(entry.message.id.clone());
            }
            messages.push(entry.message);
        }
        if !consumed.is_empty()
            && let Some(queue) = self
                .peer_queues
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .get_mut(peer_id)
        {
            queue.retain(|entry| {
                entry
                    .pending
                    .as_ref()
                    .is_none_or(|d| consumed.get(&d.id) != Some(&d.updated_at))
            });
        }
        if let Some(state) = state {
            receipts.owner = Arc::downgrade(&state);
            receipts.peer = Some(peer_id.to_owned());
            let before = messages.len();
            self.take_local_pull(&state, peer_id, session, &mut messages);
            receipts
                .claimed
                .extend(messages[before..].iter().map(|m| m.id.clone()));
        }
        HubWaitResult {
            room_id: None,
            peer_id: Some(peer_id.to_owned()),
            timed_out: messages.is_empty(),
            messages,
            receipts,
        }
    }

    /// Long-polls a peer's pull-inbox queue until messages addressed to `peer_id` arrive or timeout elapses.
    pub async fn wait_peer_inbox(&self, peer_id: &str, timeout_secs: u64) -> HubWaitResult {
        self.wait_peer_messages(peer_id, None, timeout_secs).await
    }

    /// A bound local Pull has the same session requirement as a room waiter.
    pub async fn wait_peer_inbox_for_session(
        &self,
        peer_id: &str,
        session: &str,
        timeout_secs: u64,
    ) -> HubWaitResult {
        self.wait_peer_messages(
            peer_id,
            Some(session.trim()).filter(|s| !s.is_empty()),
            timeout_secs,
        )
        .await
    }

    pub(crate) async fn wait_local_pull(
        &self,
        state: &Arc<HubState>,
        peer_id: &str,
        session: Option<&str>,
        timeout_secs: u64,
    ) -> HubWaitResult {
        if self.attach_delivery_state(state).is_err() {
            return HubWaitResult {
                room_id: None,
                peer_id: Some(peer_id.into()),
                messages: vec![],
                timed_out: true,
                receipts: WaitReceipts::default(),
            };
        }
        let session = session.map(str::trim).filter(|s| !s.is_empty());
        self.wait_peer_messages(peer_id, session, timeout_secs)
            .await
    }

    async fn wait_peer_messages(
        &self,
        peer_id: &str,
        session: Option<&str>,
        timeout_secs: u64,
    ) -> HubWaitResult {
        let notify = self.peer_notify(peer_id);
        let _guard = WaiterGuard::register(
            &self.active_peer_waiters,
            (peer_id.to_owned(), session.map(str::to_owned)),
        );
        let deadline = tokio::time::Instant::now()
            + Duration::from_secs(timeout_secs.clamp(1, MAX_WAIT_INBOX_SECS));

        loop {
            let notified = notify.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();

            let drained = self.try_drain_peer(peer_id, session);
            if !drained.timed_out {
                return drained;
            }

            tokio::select! {
                _ = &mut notified => {}
                _ = tokio::time::sleep_until(deadline) => return self.try_drain_peer(peer_id, session),
            }
        }
    }

    /// Wait on the main channel from this cursor or the current tail.
    pub async fn wait_room_messages(
        &self,
        store: &FlockStore,
        room_id: &str,
        exclude_peer: Option<&str>,
        waiter_session_id: Option<&str>,
        after_message_id: Option<&str>,
        timeout_secs: u64,
    ) -> Result<HubWaitResult> {
        self.wait_room_messages_in_channel(
            store,
            room_id,
            MAIN_CHANNEL_ID,
            exclude_peer,
            waiter_session_id,
            after_message_id,
            timeout_secs,
        )
        .await
    }

    /// Unlike room history, a wait without a selector is never a wildcard.
    #[allow(clippy::too_many_arguments)]
    pub async fn wait_room_messages_in_channel(
        &self,
        store: &FlockStore,
        room_id: &str,
        channel_id: &str,
        exclude_peer: Option<&str>,
        waiter_session_id: Option<&str>,
        after_message_id: Option<&str>,
        timeout_secs: u64,
    ) -> Result<HubWaitResult> {
        if store.get_room(room_id)?.is_none() {
            return Err(FlockError::NotFound(format!("unknown room '{room_id}'")));
        }
        if channel_id != MAIN_CHANNEL_ID && store.get_room_channel(room_id, channel_id)?.is_none() {
            return Err(FlockError::InvalidRequest(
                "unknown channel_id in room".into(),
            ));
        }

        let notify = self.channel_notify(room_id, channel_id);
        let wake_pull = match exclude_peer {
            Some(peer) if peer != "human" => Some(self.peer_notify(peer)),
            _ => None,
        };
        let waiter_session_id = waiter_session_id.map(str::trim).filter(|s| !s.is_empty());
        let publication = self.publication(room_id);
        let (anchor_id, _guard, _peer_guard) = {
            let _guard = publication.lock().unwrap_or_else(|e| e.into_inner());
            let anchor = match after_message_id.map(str::trim).filter(|s| !s.is_empty()) {
                Some(id) => {
                    if store.message_channel_id(room_id, id)?.as_deref() != Some(channel_id) {
                        return Err(invalid_room_cursor());
                    }
                    Some(id.to_string())
                }
                None => store
                    .list_room_messages_in_channel(room_id, channel_id, 1)?
                    .pop()
                    .map(|m| m.id),
            };
            // Register before releasing the publication lock: a publisher must not
            // miss this reader in the gap between snapshotting and subscribing.
            let room = self.register_room_waiter(room_id);
            let peer = exclude_peer.map(|pid| {
                let mut guard = self.register_room_peer_waiter(
                    store,
                    room_id,
                    channel_id,
                    pid,
                    waiter_session_id,
                    anchor.clone(),
                );
                guard.wake_pull = wake_pull;
                guard
            });
            (anchor, room, peer)
        };
        let deadline = tokio::time::Instant::now()
            + Duration::from_secs(timeout_secs.clamp(1, MAX_WAIT_INBOX_SECS));

        let mut expired = false;
        loop {
            let notified = notify.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();

            let (messages, receipts) = {
                let _guard = publication.lock().unwrap_or_else(|e| e.into_inner());
                collect_room_messages_after(
                    self,
                    store,
                    room_id,
                    channel_id,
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
                    receipts,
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
    FlockError::InvalidRequest(
        "after_message_id must identify a message in this room and channel".into(),
    )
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

fn can_observe(
    inbox: &HubInbox,
    store: &FlockStore,
    d: &DeliveryRecord,
    session: Option<&str>,
    message: &ChatMessage,
) -> bool {
    if !matches_waiter(inbox, store, d, session) {
        return false;
    }
    if message.reply_to.is_some()
        && matches!(d.session_strategy, SessionStrategy::Auto)
        && let Some(sid) = session
        && let Ok(Some(peer)) = store.get_peer(&d.target_peer)
        && matches!(peer.endpoint, PeerEndpoint::Local)
        && !crate::queue::valid_reply_session(store, &peer, sid)
    {
        return false;
    }
    message.from_peer != d.target_peer
        || (session.is_some()
            && d.target_session.is_some()
            && message.from_session.as_deref() != session)
}

// Stop scans pending rows without consulting room waiters. Commit the read
// before returning the reply, rather than waiting for a second MCP/HTTP ACK.
fn claim_room_reply(
    state: &Arc<HubState>,
    channel: &str,
    expected: &DeliveryRecord,
    session: Option<&str>,
    message: &ChatMessage,
) -> bool {
    // The queue may have claimed or retargeted the delivery since the page scan.
    let _guard = state.lock_delivery_updates();
    let Ok(Some(current)) = state.store.get_delivery(&expected.id) else {
        return false;
    };
    current == *expected
        && available_to_room_reader(&current, message)
        && can_claim(state, channel, &current, session, message)
        && ack_delivery(state, &current, session, now_unix_ms()).is_some()
}

// A legacy room listener may observe other senders without owning the
// session. Only a qualified reader may suppress dispatch or write a receipt.
pub(crate) fn can_claim(
    state: &HubState,
    channel: &str,
    d: &DeliveryRecord,
    session: Option<&str>,
    message: &ChatMessage,
) -> bool {
    let store = &state.store;
    let target = d
        .target_session
        .as_deref()
        .or_else(|| match &d.session_strategy {
            SessionStrategy::Existing { session_id, .. } => Some(session_id.as_str()),
            _ => None,
        });
    if d.target_peer == "human"
        || d.room_id != message.room_id
        || d.message_id != message.id
        || target.is_some_and(|sid| sid.trim().is_empty() || session != Some(sid))
        || session.is_some_and(flock_core::is_new_session_key)
        || !can_observe(&state.hub_inbox, store, d, session, message)
        || !crate::queue::handoff_still_local(state, d).unwrap_or(false)
    {
        return false;
    }
    let (Ok(Some(peer)), Ok(Some(room))) =
        (store.get_peer(&d.target_peer), store.get_room(&d.room_id))
    else {
        return false;
    };
    if !matches!(peer.endpoint, PeerEndpoint::Local)
        || !peer.permissions.can_be_called
        || (!peer.permissions.allow_reuse_session
            && !matches!(d.session_strategy, SessionStrategy::New { .. }))
        || room.archived
        || (!room.members.is_empty()
            && crate::queue::require_room_member(&room, &d.target_peer).is_err())
    {
        return false;
    }
    // Check pinned projects again at ACK. An unbound pre-upgrade Auto
    // delivery still uses the room's current project if one is available.
    if !store.delivery_session_matches(d, session).unwrap_or(false) {
        return false;
    }
    if target.is_none()
        && matches!(d.session_strategy, SessionStrategy::Auto)
        && let Some(project) = room
            .default_cwd
            .as_deref()
            .filter(|p| !flock_core::is_scratch_workspace(p))
        && store.delivery_workspace(d).ok().flatten().is_none()
    {
        let Some(sid) = session else { return false };
        if !store
            .get_session(&peer.id, sid)
            .ok()
            .flatten()
            .and_then(|s| s.workspace_path)
            .is_some_and(|p| flock_core::workspace_paths_match(&p, project))
        {
            return false;
        }
    }
    if channel == MAIN_CHANNEL_ID {
        return true;
    }
    // A remote namesake in a subset is not a route to this Hub's peer.
    let Ok(Some(subset)) = store.get_room_channel(&d.room_id, channel) else {
        return false;
    };
    let local = state.federation.config_snapshot_blocking().node_id;
    serde_json::from_str::<Vec<flock_core::ChannelParticipant>>(&subset.canonical_key_json)
        .is_ok_and(|participants| participants.contains(&(local, peer.id)))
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
    channel_id: &str,
    anchor_id: Option<&str>,
    exclude_peer: Option<&str>,
    session: Option<&str>,
) -> Result<(Vec<ChatMessage>, WaitReceipts)> {
    // A timestamp cannot disambiguate messages in the same millisecond. Locate the
    // actual anchor, then return the oldest unread page so callers can advance safely.
    let mut limit = ROOM_WAIT_PAGE;
    let (messages, start) = loop {
        let messages = store.list_room_messages_in_channel(
            room_id,
            channel_id,
            limit + usize::from(anchor_id.is_none()),
        )?;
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
    let mut receipts = WaitReceipts::default();
    if start >= messages.len() {
        return Ok((Vec::new(), receipts));
    }
    // The human UI observes the stream. A published reply already has a
    // Delivered human row and needs neither an adapter nor a session claim.
    let Some(peer) = exclude_peer.filter(|peer| *peer != "human") else {
        return Ok((
            messages
                .into_iter()
                .skip(start)
                .filter(|m| exclude_peer != Some(m.from_peer.as_str()))
                .filter(|m| !m.id.starts_with(flock_core::FEDERATION_HISTORY_ID_PREFIX))
                .take(ROOM_WAIT_PAGE)
                .collect(),
            receipts,
        ));
    };
    let ids: Vec<_> = messages[start..].iter().map(|m| m.id.as_str()).collect();
    let mut by_message: HashMap<String, Vec<DeliveryRecord>> = HashMap::new();
    for d in store.list_deliveries_for_messages(room_id, &ids)? {
        if d.target_peer == peer {
            by_message.entry(d.message_id.clone()).or_default().push(d);
        }
    }
    let local = store
        .get_peer(peer)?
        .is_some_and(|p| matches!(p.endpoint, PeerEndpoint::Local));
    let owner = inbox.owner_for(store);
    if let Some(state) = &owner {
        receipts.owner = Arc::downgrade(state);
        receipts.peer = Some(peer.to_owned());
        receipts.session = session.map(str::to_owned);
        receipts.channel = Some(channel_id.to_owned());
    }
    let foreign = owner.is_none() && inbox.delivery_state.get().is_some();
    let paused = store.is_paused()? || store.is_room_paused(room_id)?;
    let mut page = Vec::new();
    for message in messages.into_iter().skip(start) {
        if message
            .id
            .starts_with(flock_core::FEDERATION_HISTORY_ID_PREFIX)
        {
            continue;
        }
        let mut visible = false;
        if let Some(rows) = by_message.remove(&message.id) {
            for d in rows {
                if !can_observe(inbox, store, &d, session, &message) {
                    continue;
                }
                let claimable = !paused
                    && owner
                        .as_ref()
                        .is_some_and(|state| can_claim(state, channel_id, &d, session, &message));
                if local && message.reply_to.is_some() {
                    // Deliver a targeted reply once. A failed CAS, detached reader,
                    // observer or paused stream cannot steal it from a live waiter.
                    if claimable
                        && let Some(state) = &owner
                        && available_to_room_reader(&d, &message)
                        && !inbox.awaiting_room_ack(state, &d.id)
                        && claim_room_reply(state, channel_id, &d, session, &message)
                    {
                        receipts.claimed.insert(message.id.clone());
                        visible = true;
                    }
                } else {
                    if claimable && available_to_room_reader(&d, &message) {
                        receipts.offered.push(d);
                    }
                    visible = true;
                }
            }
        } else if message.from_peer != peer && !(foreign && local && message.reply_to.is_some()) {
            visible = true;
        }
        if visible {
            page.push(message);
            if page.len() >= ROOM_WAIT_PAGE {
                break;
            }
        }
    }
    if let Some(state) = owner
        && !receipts.claimed.is_empty()
    {
        let peer = peer.to_owned();
        tokio::spawn(async move { state.broadcast_peer_update(&peer).await });
    }
    // Bridge the separate ACK for ordinary room events. A wrong-session or
    // foreign observer must never suppress the real worker, even briefly.
    if !receipts.offered.is_empty() {
        let now = tokio::time::Instant::now();
        let mut deadlines = inbox
            .room_ack_deadlines
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        deadlines.retain(|_, window| window.expires > now);
        for d in &receipts.offered {
            if d.status.is_pending()
                && deadlines
                    .get(&d.id)
                    .is_none_or(|window| window.version < d.updated_at)
            {
                deadlines.insert(
                    d.id.clone(),
                    AckWindow {
                        version: d.updated_at,
                        expires: now + Duration::from_secs(1),
                    },
                );
            }
        }
    }
    Ok((page, receipts))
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
        target_session: session
            .map(str::to_owned)
            .or_else(|| d.target_session.clone()),
        wait_reason: None,
        last_error: None,
        debounce_until: None,
        next_retry_at: None,
        delivered_at: Some(now),
        ..d.clone()
    };
    let updated = state
        .store
        .update_delivery_if_current(d, &next, true)
        .ok()??;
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

// Targeted replies are consumed by one reader or by the reserved push.
// Ordinary room posts stay visible and can yield an unstarted reservation
// to an exact-version ACK. Never re-offer running or uncertain work.
fn available_to_room_reader(d: &DeliveryRecord, message: &ChatMessage) -> bool {
    d.status.is_pending()
        || (message.reply_to.is_none()
            && d.status == DeliveryStatus::Dispatched
            && d.wait_reason.as_deref() == Some(AWAITING_DISPATCH_START))
}

// An explicit consumption receipt may arrive while a running adapter is
// reporting its outcome. Neither an uncertain result nor a taken Pull qualifies.
fn is_ack_candidate(d: &DeliveryRecord, message: &ChatMessage) -> bool {
    available_to_room_reader(d, message)
        || (d.status == DeliveryStatus::Dispatched && d.wait_reason.is_none())
}

fn acknowledge_offers(
    state: &Arc<HubState>,
    peer: &str,
    session: Option<&str>,
    room: &str,
    channel: &str,
    offers: Vec<DeliveryRecord>,
) -> HashSet<String> {
    let mut claimed = HashSet::new();
    if offers.is_empty() || state.hub_inbox.attach_delivery_state(state).is_err() {
        return claimed;
    }
    let publication = state.hub_inbox.publication(room);
    let _publication_guard = publication.lock().unwrap_or_else(|e| e.into_inner());
    let _guard = state.lock_delivery_updates();
    let now = now_unix_ms();
    for d in offers {
        if d.room_id == room
            && d.target_peer == peer
            && state
                .store
                .message_channel_id(room, &d.message_id)
                .ok()
                .flatten()
                .as_deref()
                == Some(channel)
            && let Ok(Some(message)) = state.store.get_message(&d.message_id)
            && is_ack_candidate(&d, &message)
            && can_claim(state, channel, &d, session, &message)
            && ack_delivery(state, &d, session, now).is_some()
        {
            claimed.insert(d.message_id);
        } else {
            // This offer has been consumed even if the reader changed projects.
            // Release only its own ACK window so a valid waiter can take over.
            let mut deadlines = state
                .hub_inbox
                .room_ack_deadlines
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            if deadlines
                .get(&d.id)
                .is_some_and(|w| w.version == d.updated_at)
            {
                deadlines.remove(&d.id);
                state.queue_notify.notify_one();
            }
        }
    }
    claimed
}

async fn clear_consumed(
    state: &Arc<HubState>,
    peer: &str,
    session: Option<&str>,
    ids: &HashSet<String>,
) {
    if ids.is_empty() || !state.hub_inbox.is_owner(state) {
        return;
    }
    if let Some(queue) = state
        .hub_inbox
        .peer_queues
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get_mut(peer)
    {
        queue.retain(|entry| !ids.contains(&entry.message.id));
    }
    if peer == "antigravity"
        && let Some(session) = session
    {
        let consumed: Vec<_> = ids.iter().cloned().collect();
        state
            .antigravity_adapter()
            .inbox()
            .remove_messages_by_id(Some(session), &consumed)
            .await;
    }
    state.broadcast_peer_update(peer).await;
}

pub async fn ack_consumed_room_deliveries(
    state: &Arc<HubState>,
    peer_id: &str,
    session_id: Option<&str>,
    room_id: &str,
    message_ids: &[String],
) {
    ack_consumed_channel_deliveries(
        state,
        peer_id,
        session_id,
        room_id,
        MAIN_CHANNEL_ID,
        message_ids,
    )
    .await;
}

pub async fn ack_consumed_channel_deliveries(
    state: &Arc<HubState>,
    peer_id: &str,
    session_id: Option<&str>,
    room_id: &str,
    channel_id: &str,
    message_ids: &[String],
) {
    let Ok(Some(peer)) = state.store.resolve_peer(peer_id.trim()) else {
        return;
    };
    if !matches!(peer.endpoint, PeerEndpoint::Local)
        || state.hub_inbox.attach_delivery_state(state).is_err()
    {
        return;
    }
    let session = session_id.map(str::trim).filter(|s| !s.is_empty());
    let ids: Vec<_> = message_ids.iter().map(String::as_str).collect();
    let Ok(rows) = state.store.list_deliveries_for_messages(room_id, &ids) else {
        return;
    };
    // A room reply can have been claimed by the reader before this explicit
    // ACK. Remove only that session's adapter copy without writing a second ACK.
    let mut cleanup = HashSet::new();
    for d in &rows {
        if d.status == DeliveryStatus::Delivered
            && d.target_peer == peer.id
            && state
                .store
                .message_channel_id(room_id, &d.message_id)
                .ok()
                .flatten()
                .as_deref()
                == Some(channel_id)
            && let Ok(Some(msg)) = state.store.get_message(&d.message_id)
            && can_claim(state, channel_id, d, session, &msg)
        {
            cleanup.insert(d.message_id.clone());
        }
    }
    cleanup.extend(acknowledge_offers(
        state, &peer.id, session, room_id, channel_id, rows,
    ));
    clear_consumed(state, &peer.id, session, &cleanup).await;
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
    build_channel_wait_snapshot(state, room_id, MAIN_CHANNEL_ID, caller_peer).await
}

pub async fn build_channel_wait_snapshot(
    state: &Arc<HubState>,
    room_id: &str,
    channel_id: &str,
    caller_peer: Option<&str>,
) -> Value {
    let recent_msgs = state
        .store
        .list_room_messages_in_channel(room_id, channel_id, 30)
        .unwrap_or_default();
    let recent_deliveries = state
        .store
        .list_channel_deliveries(room_id, channel_id, None, 200)
        .unwrap_or_default();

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

    let goal_detail = if channel_id == MAIN_CHANNEL_ID {
        state.store.get_goal_by_room(room_id).ok().flatten()
    } else {
        None
    };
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
        "channel_id": channel_id,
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
