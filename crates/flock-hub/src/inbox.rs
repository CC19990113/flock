use crate::state::HubState;
use flock_core::{
    ChatMessage, DeliveryRecord, DeliveryStatus, FlockError, GoalDetail, GoalTaskStatus,
    MAIN_CHANNEL_ID, PeerEndpoint, Result, RunState, SessionStrategy, WsUiEvent, now_unix_ms,
};
use flock_store::FlockStore;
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

// A reader may start before the inbox is attached. Its borrow keeps the store
// in place for the lifetime of the registration; never dereference this key.
fn waiter_store_id(store: &FlockStore) -> usize {
    std::ptr::from_ref(store).addr()
}

type RoomPeerWaiterKey = (usize, String, String, String, Option<String>);

/// Cancel-safe RAII registration of an active `flock_wait_inbox(room_id=...)` caller,
/// keyed by `(store, room_id, channel_id, peer_id, waiter_session_id)`.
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
    pending: Option<String>,
}

/// Daemon-wide pull-inbox and room long-poll hub supporting all 9 Flock peers.
#[derive(Default)]
pub struct HubInbox {
    pub(crate) active_room_peer_sessions: crate::state::ActiveRoomPeerSessions,
    pub(crate) goal_operations: crate::goal::GoalOperations,
    pub(crate) dispatching: std::sync::Mutex<HashSet<(String, String)>>,
    publications: std::sync::Mutex<HashMap<String, std::sync::Weak<std::sync::Mutex<()>>>>,
    room_notifiers: Mutex<HashMap<(String, String), Arc<Notify>>>,
    // The inbox is constructed before its owning HubState. Both room and peer
    // reads need the same delivery lock and ACK path as the queue worker.
    delivery_state: std::sync::OnceLock<std::sync::Weak<HubState>>,
    peer_queues: std::sync::Mutex<HashMap<String, VecDeque<PeerMessage>>>,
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
        self.channel_notify(room_id, MAIN_CHANNEL_ID).await
    }

    async fn channel_notify(&self, room_id: &str, channel_id: &str) -> Arc<Notify> {
        let mut map = self.room_notifiers.lock().await;
        if map.len() >= 64 {
            map.retain(|_, notify| Arc::strong_count(notify) > 1);
        }
        map.entry((room_id.to_owned(), channel_id.to_owned()))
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
        store: &FlockStore,
        room_id: &str,
        channel_id: &str,
        peer_id: &str,
        session_id: Option<&str>,
    ) -> RoomPeerWaiterGuard {
        let key: RoomPeerWaiterKey = (
            waiter_store_id(store),
            room_id.to_string(),
            channel_id.to_string(),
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
    /// With `explicit_session`, only waiters that are session-agnostic or registered for that
    /// exact session count.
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
            .any(|((store, r, c, p, wsid), count)| {
                *count > 0
                    && owner
                        .as_ref()
                        .is_none_or(|s| *store == waiter_store_id(&s.store))
                    && r == room_id
                    && c == channel_id
                    && p == peer_id
                    && (explicit.is_none() || wsid.is_none() || wsid.as_deref() == explicit)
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
            .contains_key(&(
                waiter_store_id(store),
                room_id.into(),
                channel_id,
                peer_id.into(),
                Some(session_id.into()),
            ))
    }

    pub(crate) fn awaiting_room_ack(&self, state: &HubState, id: &str) -> bool {
        if !self.is_owner(state) {
            return false;
        }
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
        channel_id: &str,
        state: &HubState,
    ) -> bool {
        self.active_room_peer_waiters
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .any(|((store, room, channel, peer, session), count)| {
                *count > 0
                    && *store == waiter_store_id(&state.store)
                    && room == &delivery.room_id
                    && channel == channel_id
                    && peer == &delivery.target_peer
                    && visible_to_waiter(self, &state.store, delivery, session.as_deref(), message)
            })
            || self.awaiting_room_ack(state, &delivery.id)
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

    /// Legacy publishers (including goals) write to main.
    pub async fn notify_room(&self, room_id: &str) {
        let notify = self.room_notify(room_id).await;
        notify.notify_waiters();
    }

    pub async fn notify_channel(&self, room_id: &str, channel_id: &str) {
        self.channel_notify(room_id, channel_id)
            .await
            .notify_waiters();
    }

    /// Owner-local push, also usable with a standalone inbox. Store-backed
    /// publishers must attach their state before publishing to this queue.
    pub async fn push_peer_messages(&self, peer_id: &str, messages: Vec<ChatMessage>) {
        self.enqueue_peer(peer_id, messages, None);
        self.notify_peer(peer_id).await;
    }

    // The publisher stages the unread copy before releasing the room lock,
    // then wakes waiters after publication (no await while holding the lock).
    pub(crate) fn stage_pull_message(&self, peer_id: &str, message: ChatMessage) {
        self.enqueue_peer(peer_id, vec![message], None);
    }

    pub(crate) async fn notify_peer(&self, peer_id: &str) {
        self.peer_notify(peer_id).await.notify_waiters();
    }

    pub(crate) async fn offer_delivery(&self, d: &DeliveryRecord, message: ChatMessage) {
        self.enqueue_peer(&d.target_peer, vec![message], Some(d.id.clone()));
        self.notify_peer(&d.target_peer).await;
    }

    fn enqueue_peer(&self, peer_id: &str, messages: Vec<ChatMessage>, pending: Option<String>) {
        if messages.is_empty() {
            return;
        }
        let mut queues = self.peer_queues.lock().unwrap_or_else(|e| e.into_inner());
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

    fn try_drain_peer(&self, peer_id: &str) -> Vec<ChatMessage> {
        let batch = self
            .peer_queues
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(peer_id)
            .unwrap_or_default();
        batch
            .into_iter()
            .filter_map(|entry| {
                if let Some(id) = entry.pending {
                    let state = self.delivery_state()?;
                    let publication = self.publication(&entry.message.room_id);
                    let _publication_guard = publication.lock().unwrap_or_else(|e| e.into_inner());
                    let _guard = state.lock_delivery_updates();
                    if self.awaiting_room_ack(&state, &id) {
                        return None;
                    }
                    let d = state.store.get_delivery(&id).ok()??;
                    // The original waiter may have left and the queue worker may
                    // since have bound this Auto offer to a specific session.
                    if !d.status.is_pending()
                        || d.target_session.is_some()
                        || !matches!(d.session_strategy, SessionStrategy::Auto)
                        || !matches!(
                            state.store.get_peer(peer_id).ok()??.endpoint,
                            PeerEndpoint::Local
                        )
                        || !visible_to_waiter(self, &state.store, &d, None, &entry.message)
                    {
                        return None;
                    }
                    ack_delivery(&state, &d, None, now_unix_ms())?;
                }
                Some(entry.message)
            })
            .collect()
    }

    // Pull-only deliveries are marked Delivered on enqueue. The live queue entry
    // is their single unread copy, shared by room and peer consumers.
    fn take_peer_message(&self, store: &FlockStore, peer_id: &str, message_id: &str) -> bool {
        // A standalone inbox still supports direct push/drain, but a room
        // reader cannot prove ownership of its copies before attachment.
        if self.owner_for(store).is_none() {
            return false;
        }
        let mut queues = self.peer_queues.lock().unwrap_or_else(|e| e.into_inner());
        let Some(queue) = queues.get_mut(peer_id) else {
            return false;
        };
        let Some(index) = queue
            .iter()
            .position(|entry| entry.message.id == message_id)
        else {
            return false;
        };
        // A stale offer for a pending push is not another unread copy.
        queue
            .remove(index)
            .is_some_and(|entry| entry.pending.is_none())
    }

    /// Long-polls a peer's pull-inbox queue until messages addressed to `peer_id` arrive or timeout elapses.
    pub async fn wait_peer_inbox(&self, peer_id: &str, timeout_secs: u64) -> HubWaitResult {
        let immediate = self.try_drain_peer(peer_id);
        if !immediate.is_empty() {
            return HubWaitResult {
                room_id: None,
                peer_id: Some(peer_id.to_string()),
                messages: immediate,
                timed_out: false,
            };
        }

        let notify = self.peer_notify(peer_id).await;
        let _guard = self.register_peer_waiter(peer_id);
        let deadline = tokio::time::Instant::now()
            + Duration::from_secs(timeout_secs.clamp(1, MAX_WAIT_INBOX_SECS));

        loop {
            let notified = notify.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();

            let drained = self.try_drain_peer(peer_id);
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
                    let final_check = self.try_drain_peer(peer_id);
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

        let notify = self.channel_notify(room_id, channel_id).await;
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
                self.register_room_peer_waiter(store, room_id, channel_id, pid, waiter_session_id)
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

            let messages = {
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

fn visible_to_waiter(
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
    delivery_id: &str,
    session: Option<&str>,
    message: &ChatMessage,
) -> bool {
    // The queue may have claimed or retargeted the delivery since the page scan.
    let _guard = state.lock_delivery_updates();
    let Ok(Some(current)) = state.store.get_delivery(delivery_id) else {
        return false;
    };
    current.status.is_pending()
        && visible_to_waiter(&state.hub_inbox, &state.store, &current, session, message)
        && ack_delivery(state, &current, session, now_unix_ms()).is_some()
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
) -> Result<Vec<ChatMessage>> {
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
    let Some(first) = messages.get(start) else {
        return Ok(Vec::new());
    };
    let Some(peer) = exclude_peer else {
        return Ok(messages
            .into_iter()
            .skip(start)
            .filter(|m| !m.id.starts_with(flock_core::FEDERATION_HISTORY_ID_PREFIX))
            .take(ROOM_WAIT_PAGE)
            .collect());
    };

    // Keep untargeted room events visible. For messages addressed to this peer,
    // apply the same session predicate used for ACK and pull-queue removal.
    let mut limit = ROOM_WAIT_PAGE;
    let deliveries = loop {
        let rows = store.list_channel_deliveries(room_id, channel_id, Some(peer), limit + 1)?;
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
    // Only local targeted replies are single-consumer. History, observers and
    // untargeted room events keep their normal cursor semantics.
    let local = messages[start..].iter().any(|m| m.reply_to.is_some())
        && store
            .get_peer(peer)?
            .is_some_and(|p| matches!(p.endpoint, PeerEndpoint::Local));
    let owner = inbox.owner_for(store);
    let foreign = owner.is_none() && inbox.delivery_state.get().is_some();
    let mut acknowledged = false;
    let mut reserve = Vec::new();
    let page: Vec<_> = messages
        .into_iter()
        .skip(start)
        .filter(|m| !m.id.starts_with(flock_core::FEDERATION_HISTORY_ID_PREFIX))
        .filter(|m| {
            let Some(rows) = by_message.get(m.id.as_str()) else {
                // A missing row in a different database is not evidence that a
                // reply is an untargeted event. Keep ordinary history readable.
                if m.from_peer == peer || (foreign && local && m.reply_to.is_some()) {
                    return false;
                }
                inbox.take_peer_message(store, peer, &m.id);
                return true;
            };
            let mut visible = false;
            let mut delivered = false;
            for d in rows {
                if !visible_to_waiter(inbox, store, d, session, m) {
                    continue;
                }
                if local && m.reply_to.is_some() {
                    // A worker or Stop hook that has already claimed the reply
                    // owns it. Delivered is readable only via a live pull copy.
                    if d.status == DeliveryStatus::Delivered {
                        delivered = true;
                        continue;
                    }
                    // Never fall back to a delayed ACK without the owning delivery lock.
                    let Some(state) = &owner else {
                        continue;
                    };
                    if !d.status.is_pending() || inbox.awaiting_room_ack(state, &d.id) {
                        continue;
                    }
                    let claimed = claim_room_reply(state, &d.id, session, m);
                    acknowledged |= claimed;
                    visible |= claimed;
                    continue;
                }
                if owner.is_some() && d.status.is_pending() {
                    reserve.push(d.id.clone());
                }
                visible = true;
            }
            if !visible && !delivered {
                return false;
            }
            let pulled = inbox.take_peer_message(store, peer, &m.id);
            visible || pulled
        })
        .take(ROOM_WAIT_PAGE)
        .collect();
    // Only the attached store may create or expire reservations. In particular,
    // a read before attachment must not reserve an ID for a future owner.
    let Some(state) = owner else {
        return Ok(page);
    };
    if acknowledged {
        let peer = peer.to_owned();
        tokio::spawn(async move { state.broadcast_peer_update(&peer).await });
    }
    // Other room events retain the separate, recoverable ACK protocol.
    let now = tokio::time::Instant::now();
    let mut deadlines = inbox
        .room_ack_deadlines
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    deadlines.retain(|_, until| *until > now);
    for id in reserve {
        deadlines.entry(id).or_insert(now + Duration::from_secs(1));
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
    let updated = state
        .store
        .update_delivery(
            &d.id,
            DeliveryStatus::Delivered,
            session.or(d.target_session.as_deref()),
            None,
            Some(None),
            Some(None),
            Some(Some(now)),
        )
        .ok()??;
    if state.hub_inbox.is_owner(state) {
        state
            .hub_inbox
            .room_ack_deadlines
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&d.id);
    }
    let updated = state
        .store
        .set_delivery_wait_reason(&updated.id, None)
        .ok()
        .flatten()
        .unwrap_or(updated);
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
    // Validate even caller-supplied IDs before reserving an ACK or removing a
    // message from an adapter inbox. A cursor from another stream is not an ACK.
    let message_ids: Vec<_> = message_ids
        .iter()
        .filter(|id| {
            state
                .store
                .message_channel_id(room_id, id)
                .ok()
                .flatten()
                .as_deref()
                == Some(channel_id)
        })
        .cloned()
        .collect();
    if message_ids.is_empty() {
        return;
    }
    let id_set: HashSet<&str> = message_ids.iter().map(String::as_str).collect();
    let mut updated_any = false;

    {
        let publication = state.hub_inbox.publication(room_id);
        let _publication_guard = publication.lock().unwrap_or_else(|e| e.into_inner());
        let _guard = state.lock_delivery_updates();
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
            if !matches_waiter(&state.hub_inbox, &state.store, &d, session_opt) {
                continue;
            }
            updated_any |= ack_delivery(state, &d, session_opt, now).is_some();
        }
    }

    if trimmed_peer == "antigravity" {
        state
            .antigravity_adapter()
            .inbox()
            .remove_messages_by_id(session_opt, &message_ids)
            .await;
    }

    if updated_any {
        state.broadcast_peer_update(trimmed_peer).await;
    }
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
