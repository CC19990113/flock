use flock_core::{now_unix_ms, ChatMessage, FlockError, Result};
use flock_store::FlockStore;
use std::collections::{HashMap, VecDeque};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::{Mutex, Notify};

/// Default long-poll timeout for Antigravity native background wakeup (seconds).
pub const DEFAULT_ANTIGRAVITY_WAIT_SECS: u64 = 300;

/// Default long-poll timeout for universal room / pull-inbox callers (seconds),
/// kept under typical 60s–120s MCP client RPC timeouts.
pub const DEFAULT_PULL_INBOX_WAIT_SECS: u64 = 55;

/// Maximum allowed wait duration for `flock_wait_inbox`.
pub const MAX_WAIT_INBOX_SECS: u64 = 600;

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

/// Daemon-wide pull-inbox and room long-poll hub supporting all 9 Flock peers.
#[derive(Default)]
pub struct HubInbox {
    room_notifiers: Mutex<HashMap<String, Arc<Notify>>>,
    peer_queues: Mutex<HashMap<String, VecDeque<ChatMessage>>>,
    peer_notifiers: Mutex<HashMap<String, Arc<Notify>>>,
    active_room_waiters: Arc<std::sync::Mutex<HashMap<String, usize>>>,
    active_peer_waiters: Arc<std::sync::Mutex<HashMap<String, usize>>>,
}

impl HubInbox {
    pub fn new() -> Self {
        Self::default()
    }

    async fn room_notify(&self, room_id: &str) -> Arc<Notify> {
        let mut map = self.room_notifiers.lock().await;
        map.entry(room_id.to_string())
            .or_insert_with(|| Arc::new(Notify::new()))
            .clone()
    }

    async fn peer_notify(&self, peer_id: &str) -> Arc<Notify> {
        let mut map = self.peer_notifiers.lock().await;
        map.entry(peer_id.to_string())
            .or_insert_with(|| Arc::new(Notify::new()))
            .clone()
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
        if messages.is_empty() {
            return;
        }
        {
            let mut queues = self.peer_queues.lock().await;
            let q = queues.entry(peer_id.to_string()).or_default();
            for m in messages {
                if !q.iter().any(|existing| existing.id == m.id) {
                    q.push_back(m);
                }
            }
            while q.len() > 200 {
                q.pop_front();
            }
        }
        let notify = self.peer_notify(peer_id).await;
        notify.notify_waiters();
    }

    async fn try_drain_peer(&self, peer_id: &str) -> Vec<ChatMessage> {
        let mut queues = self.peer_queues.lock().await;
        queues
            .get_mut(peer_id)
            .map(|q| q.drain(..).collect())
            .unwrap_or_default()
    }

    async fn remove_room_messages_from_peer_queue(&self, peer_id: &str, msg_ids: &[String]) {
        if msg_ids.is_empty() {
            return;
        }
        let mut queues = self.peer_queues.lock().await;
        if let Some(q) = queues.get_mut(peer_id) {
            q.retain(|m| !msg_ids.iter().any(|id| id == &m.id));
        }
    }

    /// Long-polls a peer's pull-inbox queue until messages addressed to `peer_id` arrive or timeout elapses.
    pub async fn wait_peer_inbox(&self, peer_id: &str, timeout_secs: u64) -> HubWaitResult {
        let immediate = self.try_drain_peer(peer_id).await;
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
        let deadline = tokio::time::Instant::now() + Duration::from_secs(timeout_secs.max(1));

        loop {
            let notified = notify.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();

            let drained = self.try_drain_peer(peer_id).await;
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
                    let final_check = self.try_drain_peer(peer_id).await;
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
        after_message_id: Option<&str>,
        timeout_secs: u64,
    ) -> Result<HubWaitResult> {
        if store.get_room(room_id)?.is_none() {
            return Err(FlockError::NotFound(format!("unknown room '{room_id}'")));
        }

        let anchor_id = after_message_id
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .or_else(|| {
                store
                    .list_room_messages(room_id, 1)
                    .ok()
                    .and_then(|mut v| v.pop())
                    .map(|m| m.id)
            });

        let anchor_created_at = match anchor_id.as_deref() {
            Some(aid) => store.get_message(aid)?.map(|m| m.created_at),
            None => Some(now_unix_ms().saturating_sub(1)),
        };

        let notify = self.room_notify(room_id).await;
        let _guard = self.register_room_waiter(room_id);
        let deadline = tokio::time::Instant::now() + Duration::from_secs(timeout_secs.max(1));

        loop {
            let notified = notify.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();

            let matched = collect_room_messages_after(
                store,
                room_id,
                anchor_id.as_deref(),
                anchor_created_at,
                exclude_peer,
            )?;
            if !matched.is_empty() {
                if let Some(peer) = exclude_peer {
                    let ids: Vec<String> = matched.iter().map(|m| m.id.clone()).collect();
                    self.remove_room_messages_from_peer_queue(peer, &ids).await;
                }
                return Ok(HubWaitResult {
                    room_id: Some(room_id.to_string()),
                    peer_id: exclude_peer.map(str::to_string),
                    messages: matched,
                    timed_out: false,
                });
            }

            tokio::select! {
                _ = &mut notified => {}
                _ = tokio::time::sleep_until(deadline) => {
                    let final_matched = collect_room_messages_after(
                        store,
                        room_id,
                        anchor_id.as_deref(),
                        anchor_created_at,
                        exclude_peer,
                    )?;
                    if !final_matched.is_empty() {
                        if let Some(peer) = exclude_peer {
                            let ids: Vec<String> = final_matched.iter().map(|m| m.id.clone()).collect();
                            self.remove_room_messages_from_peer_queue(peer, &ids).await;
                        }
                        return Ok(HubWaitResult {
                            room_id: Some(room_id.to_string()),
                            peer_id: exclude_peer.map(str::to_string),
                            messages: final_matched,
                            timed_out: false,
                        });
                    }
                    return Ok(HubWaitResult {
                        room_id: Some(room_id.to_string()),
                        peer_id: exclude_peer.map(str::to_string),
                        messages: Vec::new(),
                        timed_out: true,
                    });
                }
            }
        }
    }
}

fn collect_room_messages_after(
    store: &FlockStore,
    room_id: &str,
    anchor_id: Option<&str>,
    anchor_created_at: Option<i64>,
    exclude_peer: Option<&str>,
) -> Result<Vec<ChatMessage>> {
    let msgs = store.list_room_messages(room_id, 200)?;
    let slice = match anchor_id {
        Some(aid) => {
            if let Some(pos) = msgs.iter().position(|m| m.id == aid) {
                &msgs[pos + 1..]
            } else if let Some(ts) = anchor_created_at {
                let start = msgs.partition_point(|m| m.created_at <= ts);
                &msgs[start..]
            } else {
                &msgs[..]
            }
        }
        None => match anchor_created_at {
            Some(ts) => {
                let start = msgs.partition_point(|m| m.created_at <= ts);
                &msgs[start..]
            }
            None => &msgs[..],
        },
    };

    let filtered = slice
        .iter()
        .filter(|m| {
            exclude_peer
                .map(|p| m.from_peer != p)
                .unwrap_or(true)
        })
        .cloned()
        .collect();
    Ok(filtered)
}
