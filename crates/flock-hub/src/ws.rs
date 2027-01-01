use crate::state::{HubState, SyncSnapshot, progress_advances};
use async_trait::async_trait;
use axum::{
    extract::{
        Path, State,
        ws::{Message, WebSocket, WebSocketUpgrade},
    },
    http::StatusCode,
    response::{IntoResponse, Response},
};
use flock_core::{
    FlockError, Result, RunState, SessionFilter, SessionGraphProgressPayload, SessionRef,
    SessionsBatchPayload, UiSnapshotPayload, WsAdapterMessage, WsAdapterTransport, WsUiEvent,
    now_unix_secs,
};
use futures_util::{SinkExt, StreamExt};
use serde_json::Value;
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex as StdMutex};
use std::time::Duration;
use tokio::sync::{Notify, RwLock, broadcast, mpsc, oneshot};
use uuid::Uuid;

pub type RpcResult = std::result::Result<Value, String>;

/// Default interval between server-initiated `WsAdapterMessage::Ping` frames.
pub const DEFAULT_WS_PING_INTERVAL: Duration = Duration::from_secs(20);
/// Default watchdog deadline with no inbound frame/pong before closing a dead half-open socket.
pub const DEFAULT_WS_PONG_TIMEOUT: Duration = Duration::from_secs(30);

const TIMESTAMP_MS_THRESHOLD: i64 = 100_000_000_000; // 1e11

/// Normalizes a session timestamp into Unix seconds.
///
/// Timestamps `> 100_000_000_000` are treated as Unix milliseconds and divided by `1_000`;
/// non-positive timestamps fall back to `now_unix_secs()`.
pub(crate) fn normalize_ws_timestamp_secs(ts: i64) -> i64 {
    if ts <= 0 {
        now_unix_secs()
    } else if ts > TIMESTAMP_MS_THRESHOLD {
        ts / 1_000
    } else {
        ts
    }
}

#[derive(Clone)]
pub struct AdapterHandle {
    pub conn_id: Uuid,
    pub peer_id: String,
    pub tx: mpsc::Sender<WsAdapterMessage>,
    pub pending_rpcs: Arc<StdMutex<HashMap<String, oneshot::Sender<RpcResult>>>>,
    pub adapter_version: Option<String>,
    pub capabilities: Vec<String>,
    disconnected: Arc<AtomicBool>,
    close_notify: Arc<Notify>,
}

impl AdapterHandle {
    fn fail_all_pending(&self) {
        self.disconnected.store(true, Ordering::Release);
        self.pending_rpcs
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clear();
    }
}

/// RAII guard that unconditionally removes an in-flight `rpc_id` from `pending_rpcs`
/// even when the `send_rpc` future is cancelled/dropped mid-await.
struct PendingRpcGuard {
    pending_rpcs: Arc<StdMutex<HashMap<String, oneshot::Sender<RpcResult>>>>,
    rpc_id: String,
}

impl Drop for PendingRpcGuard {
    fn drop(&mut self) {
        self.pending_rpcs
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&self.rpc_id);
    }
}

// Both bundled and out-of-process DSH adapters use the Hub's RPC transport.
// Capture the prompt before sending it: completion can beat the RPC response.
// Only identifiers travel back from the socket. Routing comes from the stored
// parent, never from a recent message or an untrusted callback.
#[derive(Clone)]
struct InjectedTurn {
    request_id: String,
    message_id: String,
    room_id: String,
    started_at: i64,
}

impl InjectedTurn {
    fn from_prompt(params: &Value) -> Option<Self> {
        Some(Self {
            request_id: params.get("request_id")?.as_str()?.to_owned(),
            message_id: params.get("message_id")?.as_str()?.to_owned(),
            room_id: params.get("room_id")?.as_str()?.to_owned(),
            started_at: flock_core::now_unix_ms(),
        })
    }

    fn matches(&self, frame: &Value) -> bool {
        // Legacy clients only report the room and session.
        [
            ("room_id", &self.room_id),
            ("message_id", &self.message_id),
            ("request_id", &self.request_id),
        ]
        .iter()
        .all(|(field, expected)| {
            frame
                .get(field)
                .is_none_or(|id| id.is_null() || id.as_str() == Some(expected.as_str()))
        })
    }
}

type NativeSession = (String, String);
type InjectedTurns = StdMutex<HashMap<NativeSession, InjectedTurn>>;

struct InjectionGuard<'a> {
    turns: &'a InjectedTurns,
    key: NativeSession,
    request_id: String,
    committed: bool,
}

impl Drop for InjectionGuard<'_> {
    fn drop(&mut self) {
        if !self.committed {
            let mut turns = self.turns.lock().unwrap_or_else(|e| e.into_inner());
            if turns
                .get(&self.key)
                .is_some_and(|t| t.request_id == self.request_id)
            {
                turns.remove(&self.key);
            }
        }
    }
}

/// Generic WebSocket adapter connection bus backing `/ws/adapter/:peer_id` and implementing
/// [`flock_core::WsAdapterTransport`].
pub struct WsAdapterBus {
    adapters: RwLock<HashMap<String, AdapterHandle>>,
    injected: InjectedTurns,
    ping_interval: Duration,
    pong_timeout: Duration,
}

impl Default for WsAdapterBus {
    fn default() -> Self {
        Self::new()
    }
}

impl WsAdapterBus {
    pub fn new() -> Self {
        Self::with_keepalive(DEFAULT_WS_PING_INTERVAL, DEFAULT_WS_PONG_TIMEOUT)
    }

    pub fn with_keepalive(ping_interval: Duration, pong_timeout: Duration) -> Self {
        Self {
            adapters: RwLock::new(HashMap::new()),
            injected: StdMutex::default(),
            ping_interval,
            pong_timeout,
        }
    }

    pub fn ping_interval(&self) -> Duration {
        self.ping_interval
    }

    pub fn pong_timeout(&self) -> Duration {
        self.pong_timeout
    }

    /// WS-only dispatch has no runtime adapter to publish Busy. Serialize
    /// with the matching completion, cancellation and failed-request frames
    /// so an early terminal event always wins over a late injection ACK.
    pub(crate) fn mark_dsh_busy_if_pending(
        &self,
        state: &HubState,
        peer: &str,
        sid: &str,
        request_id: &str,
    ) -> Result<()> {
        let turns = self.injected.lock().unwrap_or_else(|e| e.into_inner());
        let key = (peer.to_owned(), sid.to_owned());
        if turns.get(&key).is_none_or(|t| t.request_id != request_id) {
            return Ok(());
        }
        if let Some(mut session) = state.store.get_session(peer, sid)?
            && session.run_state == RunState::Idle
        {
            session.run_state = RunState::Busy;
            session.updated_at = now_unix_secs();
            state.store.upsert_session(&session)?;
            state.broadcast_ui(WsUiEvent::SessionUpdated(session));
        }
        Ok(())
    }

    /// Registers a new adapter socket handle for `peer_id`.
    ///
    /// If an older connection for `peer_id` is replaced, all in-flight RPCs on the replaced
    /// handle fail fast immediately and the old socket loop is signalled to exit cleanly.
    pub async fn register(&self, peer_id: String, handle: AdapterHandle) -> Option<AdapterHandle> {
        let replaced = {
            let mut map = self.adapters.write().await;
            map.insert(peer_id, handle)
        };
        if let Some(ref prev) = replaced {
            prev.fail_all_pending();
            prev.close_notify.notify_one();
        }
        replaced
    }

    /// Unregisters `peer_id` only if `conn_id` is still the active connection, failing any
    /// remaining in-flight RPCs immediately.
    pub async fn unregister(&self, peer_id: &str, conn_id: Uuid) -> bool {
        let removed = {
            let mut map = self.adapters.write().await;
            if map.get(peer_id).is_some_and(|h| h.conn_id == conn_id) {
                map.remove(peer_id)
            } else {
                None
            }
        };
        if let Some(handle) = removed {
            handle.fail_all_pending();
            true
        } else {
            false
        }
    }

    /// Records `Hello` metadata (`adapter_version`, `capabilities`) on the active handle matching `conn_id`.
    pub async fn record_hello(
        &self,
        peer_id: &str,
        conn_id: Uuid,
        adapter_version: Option<String>,
        capabilities: Vec<String>,
    ) {
        let mut map = self.adapters.write().await;
        if let Some(handle) = map.get_mut(peer_id)
            && handle.conn_id == conn_id
        {
            handle.adapter_version = adapter_version;
            handle.capabilities = capabilities;
        }
    }

    /// Returns a snapshot of the active [`AdapterHandle`] for `peer_id`, if connected.
    pub async fn get_handle(&self, peer_id: &str) -> Option<AdapterHandle> {
        self.adapters.read().await.get(peer_id).cloned()
    }

    /// Returns `true` if `conn_id` is still the active connection for `peer_id`.
    pub async fn is_active_connection(&self, peer_id: &str, conn_id: Uuid) -> bool {
        self.adapters
            .read()
            .await
            .get(peer_id)
            .is_some_and(|h| h.conn_id == conn_id)
    }
}

#[async_trait]
impl WsAdapterTransport for WsAdapterBus {
    async fn is_connected(&self, peer_id: &str) -> bool {
        self.adapters.read().await.contains_key(peer_id)
    }

    async fn send_rpc(
        &self,
        peer_id: &str,
        method: &str,
        params: Value,
        timeout: Duration,
    ) -> Result<Value> {
        let handle = self
            .adapters
            .read()
            .await
            .get(peer_id)
            .cloned()
            .ok_or_else(|| FlockError::NotFound(format!("peer '{peer_id}' is not connected")))?;

        let rpc_id = Uuid::new_v4().to_string();
        let (tx, rx) = oneshot::channel();
        {
            let mut pending = handle
                .pending_rpcs
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            if handle.disconnected.load(Ordering::Acquire) {
                return Err(FlockError::Internal(format!(
                    "RPC {method} on peer '{peer_id}' failed: adapter disconnected"
                )));
            }
            pending.insert(rpc_id.clone(), tx);
        }
        let _rpc_guard = PendingRpcGuard {
            pending_rpcs: Arc::clone(&handle.pending_rpcs),
            rpc_id: rpc_id.clone(),
        };

        // Cancel only the generation named at the start of the RPC. Another
        // dispatch can begin while the acknowledgement is in flight.
        let cancellation = (method == "cancel_session")
            .then(|| {
                let key = (
                    peer_id.to_owned(),
                    params["session_id"].as_str()?.to_owned(),
                );
                let turns = self.injected.lock().unwrap_or_else(|e| e.into_inner());
                let id = turns.get(&key)?.request_id.clone();
                Some((key, id))
            })
            .flatten();
        let mut injection = if method == "inject_prompt"
            && params["track_completion"] == true
            && let Some(turn) = InjectedTurn::from_prompt(&params)
            && let Some(sid) = params["session_id"].as_str()
        {
            let key = (peer_id.to_owned(), sid.to_owned());
            let request_id = turn.request_id.clone();
            self.injected
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .insert(key.clone(), turn);
            Some(InjectionGuard {
                turns: &self.injected,
                key,
                request_id,
                committed: false,
            })
        } else {
            None
        };
        let msg = WsAdapterMessage::RpcRequest {
            id: rpc_id.clone(),
            method: method.to_string(),
            params,
        };

        // Poll the reply even while waiting for capacity. Replacing the handle
        // drops its pending senders, including requests not yet in the queue.
        let exchange = async {
            tokio::select! {
                biased;
                result = rx => result.ok(),
                _ = async {
                    if handle.tx.send(msg).await.is_ok() {
                        handle.tx.closed().await;
                    }
                } => None,
            }
        };
        match tokio::time::timeout(timeout, exchange).await {
            Ok(Some(Ok(val))) => {
                if let Some(guard) = &mut injection {
                    guard.committed = true;
                }
                if let Some((key, id)) = cancellation
                    && val["cancelled"] == true
                    && val.get("session_id").is_none_or(|sid| sid == &key.1)
                {
                    let mut turns = self.injected.lock().unwrap_or_else(|e| e.into_inner());
                    if turns.get(&key).is_some_and(|t| t.request_id == id) {
                        turns.remove(&key);
                    }
                }
                Ok(val)
            }
            Ok(Some(Err(err))) => Err(FlockError::Internal(format!(
                "RPC {method} on peer '{peer_id}' failed: {err}"
            ))),
            Ok(None) => Err(FlockError::Internal(format!(
                "RPC {method} on peer '{peer_id}' failed: adapter disconnected"
            ))),
            Err(_) => Err(FlockError::Internal(format!(
                "RPC {method} on peer '{peer_id}' timed out"
            ))),
        }
    }

    async fn send_message(&self, peer_id: &str, msg: WsAdapterMessage) -> Result<()> {
        let handle = self
            .adapters
            .read()
            .await
            .get(peer_id)
            .cloned()
            .ok_or_else(|| FlockError::NotFound(format!("peer '{peer_id}' is not connected")))?;

        handle
            .tx
            .send(msg)
            .await
            .map_err(|_| FlockError::Internal(format!("adapter disconnected for peer '{peer_id}'")))
    }
}

pub async fn ws_adapter_handler(
    Path(peer_id): Path<String>,
    ws: WebSocketUpgrade,
    State(state): State<Arc<HubState>>,
) -> Response {
    if peer_id.is_empty() || peer_id.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return StatusCode::BAD_REQUEST.into_response();
    }

    let canonical_peer_id = match state.store.resolve_peer(&peer_id) {
        Ok(Some(peer)) => peer.id,
        Ok(None) => return StatusCode::NOT_FOUND.into_response(),
        Err(err) => {
            tracing::warn!(requested_peer = %peer_id, error = %err, "failed to resolve adapter peer");
            return StatusCode::INTERNAL_SERVER_ERROR.into_response();
        }
    };

    ws.on_upgrade(move |socket| handle_adapter_socket(socket, canonical_peer_id, state))
}

async fn handle_adapter_socket(socket: WebSocket, peer_id: String, state: Arc<HubState>) {
    let conn_id = Uuid::new_v4();
    let (tx, mut rx) = mpsc::channel::<WsAdapterMessage>(128);
    let pending_rpcs = Arc::new(StdMutex::new(HashMap::new()));
    let disconnected = Arc::new(AtomicBool::new(false));
    let close_notify = Arc::new(Notify::new());

    let handle = AdapterHandle {
        conn_id,
        peer_id: peer_id.clone(),
        tx: tx.clone(),
        pending_rpcs: Arc::clone(&pending_rpcs),
        adapter_version: None,
        capabilities: Vec::new(),
        disconnected: Arc::clone(&disconnected),
        close_notify: Arc::clone(&close_notify),
    };

    state.ws_bus.register(peer_id.clone(), handle.clone()).await;

    state.broadcast_peer_update(&peer_id).await;
    state.queue_notify.notify_one();

    let (mut ws_tx, mut ws_rx) = socket.split();
    let ping_every = state.ws_bus.ping_interval();
    let pong_timeout = state.ws_bus.pong_timeout();
    let mut last_inbound = tokio::time::Instant::now();
    let mut next_ping = last_inbound + ping_every;
    let mut resume_pending = false;

    loop {
        // Subscribe before reading the flag so a concurrent wake cannot be missed.
        let sleep_changed = state.sleep_wake_notify.notified();
        let was_sleeping = state.is_sleeping();
        // A ready socket or queued message can win select over the wake notification.
        // Keep the watchdog disarmed until the wake ping gets its turn.
        resume_pending |= was_sleeping;
        let watchdog_deadline = last_inbound + pong_timeout;
        let ping_select = async {
            if was_sleeping {
                sleep_changed.await;
            } else if !resume_pending {
                tokio::time::sleep_until(next_ping).await;
            }
        };
        tokio::select! {
            _ = close_notify.notified() => {
                let _ = ws_tx.send(Message::Close(None)).await;
                break;
            }
            _ = tokio::time::sleep_until(watchdog_deadline), if !resume_pending => {
                // Sleep may have started while this timer was already armed.
                if state.is_sleeping() {
                    continue;
                }
                tracing::warn!(peer = %peer_id, "adapter WS keepalive timeout; closing dead socket");
                let _ = ws_tx.send(Message::Close(None)).await;
                break;
            }
            _ = ping_select => {
                if state.is_sleeping() {
                    continue;
                }
                let now = tokio::time::Instant::now();
                if resume_pending {
                    last_inbound = now;
                    resume_pending = false;
                }
                next_ping = now + ping_every;
                let ping_msg = WsAdapterMessage::Ping { ts: now_unix_secs() };
                if let Ok(text) = serde_json::to_string(&ping_msg)
                    && ws_tx.send(Message::Text(text.into())).await.is_err()
                {
                    break;
                }
            }
            outgoing = rx.recv() => {
                match outgoing {
                    Some(msg) => {
                        match serde_json::to_string(&msg) {
                            Ok(text) => {
                                if ws_tx.send(Message::Text(text.into())).await.is_err() {
                                    break;
                                }
                            }
                            Err(e) => {
                                tracing::warn!("failed to serialize WsAdapterMessage: {e}");
                            }
                        }
                    }
                    None => break,
                }
            }
            incoming = ws_rx.next() => {
                match incoming {
                    Some(Ok(Message::Text(text))) => {
                        last_inbound = tokio::time::Instant::now();
                        if let Err(e) = process_adapter_message(
                            &state,
                            &peer_id,
                            conn_id,
                            &tx,
                            &pending_rpcs,
                            &text,
                        ).await {
                            tracing::warn!(peer = %peer_id, "invalid adapter WS message: {e}");
                        }
                    }
                    Some(Ok(Message::Ping(data))) => {
                        last_inbound = tokio::time::Instant::now();
                        if ws_tx.send(Message::Pong(data)).await.is_err() {
                            break;
                        }
                    }
                    Some(Ok(Message::Pong(_))) => {
                        last_inbound = tokio::time::Instant::now();
                    }
                    Some(Ok(Message::Close(_))) | None => break,
                    Some(Ok(_)) => {
                        last_inbound = tokio::time::Instant::now();
                    }
                    Some(Err(e)) => {
                        tracing::debug!(peer = %peer_id, "adapter WS error: {e}");
                        break;
                    }
                }
            }
        }
    }

    // Fail-fast any remaining in-flight RPCs on this socket immediately.
    handle.fail_all_pending();

    // Cleanup only if this connection is still the active one.
    let removed = state.ws_bus.unregister(&peer_id, conn_id).await;

    if removed {
        let _ = state.store.mark_peer_sessions_offline(&peer_id);
        if let Ok(sessions) = state.store.list_sessions(Some(&peer_id))
            && !sessions.is_empty()
        {
            state.broadcast_ui(WsUiEvent::SessionsBatch(SessionsBatchPayload {
                peer_id: peer_id.clone(),
                sessions,
            }));
        }
        state.broadcast_peer_update(&peer_id).await;
    }
}

async fn process_adapter_message(
    state: &Arc<HubState>,
    peer_id: &str,
    conn_id: Uuid,
    conn_tx: &mpsc::Sender<WsAdapterMessage>,
    pending_rpcs: &Arc<StdMutex<HashMap<String, oneshot::Sender<RpcResult>>>>,
    raw: &str,
) -> Result<()> {
    if !state.ws_bus.is_active_connection(peer_id, conn_id).await {
        tracing::debug!(peer = %peer_id, %conn_id, "ignoring frame from stale replaced adapter socket");
        return Ok(());
    }
    let mut msg: WsAdapterMessage = serde_json::from_str(raw)?;
    if !matches!(
        msg,
        WsAdapterMessage::Ping { .. } | WsAdapterMessage::Pong { .. }
    ) {
        state.touch_activity().await;
    }
    let harness_kind = state.store.get_peer(peer_id)?.map(|peer| peer.harness_kind);
    let runtime_adapter = harness_kind.and_then(|kind| state.runtime_adapter(kind));

    match &mut msg {
        WsAdapterMessage::Hello {
            adapter_version,
            capabilities,
            ..
        } => {
            state
                .ws_bus
                .record_hello(
                    peer_id,
                    conn_id,
                    adapter_version.clone(),
                    capabilities.clone(),
                )
                .await;
            if let Some(ref adapter) = runtime_adapter {
                adapter.on_ws_message(peer_id, &msg).await?;
            }
            state.broadcast_peer_update(peer_id).await;
        }
        WsAdapterMessage::SessionsSnapshot { sessions, .. } => {
            for s in sessions.iter_mut() {
                s.peer_id = peer_id.to_string();
                s.updated_at = normalize_ws_timestamp_secs(s.updated_at);
            }
            let normalized = sessions.clone();
            state.store.replace_peer_sessions(peer_id, &normalized)?;
            state.broadcast_ui(WsUiEvent::SessionsBatch(SessionsBatchPayload {
                peer_id: peer_id.to_string(),
                sessions: normalized,
            }));
            if let Some(ref adapter) = runtime_adapter {
                adapter.on_ws_message(peer_id, &msg).await?;
            }
            state.broadcast_peer_update(peer_id).await;
            state.queue_notify.notify_one();
        }
        WsAdapterMessage::SessionStateChanged {
            session_id,
            run_state,
            title,
            workspace_path,
            summary,
            ..
        } => {
            if harness_kind == Some(flock_core::HarnessKind::DshDesktop)
                && matches!(run_state, RunState::Idle | RunState::Offline)
            {
                let key = (peer_id.to_owned(), session_id.clone());
                if *run_state == RunState::Offline {
                    state
                        .ws_bus
                        .injected
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .remove(&key);
                } else if let Some(failed) = serde_json::from_str::<Value>(raw)?
                    .get("failed_request_id")
                    .and_then(Value::as_str)
                {
                    {
                        let mut turns = state
                            .ws_bus
                            .injected
                            .lock()
                            .unwrap_or_else(|e| e.into_inner());
                        if turns.get(&key).is_none_or(|t| t.request_id != failed) {
                            return Ok(());
                        }
                        turns.remove(&key);
                    }
                    // A terminal error has no assistant output. Release the
                    // adapter's dispatch reservation without completing a Goal.
                    if let Some(adapter) = &runtime_adapter {
                        adapter
                            .on_ws_message(
                                peer_id,
                                &WsAdapterMessage::TurnCompleted {
                                    peer_id: peer_id.into(),
                                    session_id: session_id.clone(),
                                    room_id: None,
                                    content: String::new(),
                                },
                            )
                            .await?;
                    }
                }
            }
            let session = SessionRef {
                peer_id: peer_id.to_string(),
                session_id: session_id.clone(),
                title: title.clone(),
                workspace_path: workspace_path.clone(),
                run_state: *run_state,
                updated_at: normalize_ws_timestamp_secs(now_unix_secs()),
                summary: summary.clone(),

                stalled: false,
                busy_since: None,
            };
            state.store.upsert_session(&session)?;
            if let Ok(Some(stored)) = state.store.get_session(peer_id, &session.session_id) {
                state.broadcast_ui(WsUiEvent::SessionUpdated(stored));
            } else {
                state.broadcast_ui(WsUiEvent::SessionUpdated(session));
            }
            if let Some(ref adapter) = runtime_adapter {
                adapter.on_ws_message(peer_id, &msg).await?;
            }
            state.broadcast_peer_update(peer_id).await;
            state.queue_notify.notify_one();
        }
        WsAdapterMessage::StreamDelta {
            session_id,
            room_id,
            message_id,
            kind,
            delta,
            call_id,
            tool_name,
            tool_input,
            tool_output,
            is_error,
            ..
        } => {
            let valid_room = room_id
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string);
            if let Some(room_id) = valid_room {
                if harness_kind == Some(flock_core::HarnessKind::DshDesktop) {
                    let key = (peer_id.to_owned(), session_id.clone());
                    let turns = state
                        .ws_bus
                        .injected
                        .lock()
                        .unwrap_or_else(|e| e.into_inner());
                    let frame = serde_json::from_str::<Value>(raw)?;
                    if let Some(active) = turns.get(&key) {
                        if !active.matches(&frame) {
                            return Ok(());
                        }
                        *message_id = Some(active.message_id.clone());
                    } else if !frame["request_id"].is_null() {
                        // A cancelled or completed injection no longer owns this stream.
                        return Ok(());
                    }
                }
                state.broadcast_ui(WsUiEvent::StreamDelta(flock_core::StreamDeltaPayload {
                    peer_id: peer_id.to_string(),
                    session_id: session_id.clone(),
                    room_id: Some(room_id),
                    message_id: message_id.clone(),
                    kind: *kind,
                    delta: delta.clone(),
                    call_id: call_id.clone(),
                    tool_name: tool_name.clone(),
                    tool_input: tool_input.clone(),
                    tool_output: tool_output.clone(),
                    is_error: *is_error,
                }));
            }
            if let Some(ref adapter) = runtime_adapter {
                adapter.on_ws_message(peer_id, &msg).await?;
            }
        }
        WsAdapterMessage::TurnCompleted {
            session_id,
            room_id,
            content,
            ..
        } => {
            let pid = peer_id.to_string();
            let sid = session_id.clone();
            let mut rid = room_id.clone();
            let body = content.clone();
            if harness_kind == Some(flock_core::HarnessKind::DshDesktop) {
                let key = (pid.clone(), sid.clone());
                let frame: Value = serde_json::from_str(raw)?;
                let turn = state
                    .ws_bus
                    .injected
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .get(&key)
                    .filter(|t| t.matches(&frame))
                    .cloned();
                let Some(turn) = turn else {
                    // Local, duplicate or stale completions must not release
                    // the session or finish a Goal belonging to another turn.
                    return Ok(());
                };
                rid = Some(turn.room_id.clone());
                if !body.trim().is_empty() {
                    let parent = state
                        .store
                        .get_message(&turn.message_id)?
                        .filter(|m| m.room_id == turn.room_id)
                        .ok_or_else(|| {
                            FlockError::InvalidRequest("missing DSH reply parent".into())
                        })?;
                    let usage = flock_core::TokenUsage::from_provider_json(&frame["token_usage"]);
                    crate::queue::post_direct_reply_if_missing(
                        state,
                        &pid,
                        Some(sid.clone()),
                        &parent.room_id,
                        &parent.id,
                        &parent.from_peer,
                        parent.hop_count,
                        turn.started_at,
                        &body,
                        usage,
                    )
                    .await?;
                }
                let mut turns = state
                    .ws_bus
                    .injected
                    .lock()
                    .unwrap_or_else(|e| e.into_inner());
                if turns
                    .get(&key)
                    .is_none_or(|t| t.request_id != turn.request_id)
                {
                    return Ok(());
                }
                turns.remove(&key);
                // The adapter still owns Busy/Idle and injection ACK ordering.
                // It must never republish a result already handled by the Hub.
                content.clear();
            }
            if let Some(ref adapter) = runtime_adapter {
                adapter.on_ws_message(peer_id, &msg).await?;
            } else {
                // Fallback for custom WS peers without a registered HarnessRuntimeAdapter.
                if let Ok(Some(mut existing)) = state.store.get_session(peer_id, &sid) {
                    existing.run_state = RunState::Idle;
                    existing.updated_at = normalize_ws_timestamp_secs(now_unix_secs());
                    let _ = state.store.upsert_session(&existing);
                    state.broadcast_ui(WsUiEvent::SessionUpdated(existing));
                }
                state.queue_notify.notify_one();
            }
            let st = Arc::clone(state);
            tokio::spawn(async move {
                crate::goal::on_session_turn_completed(st, &pid, &sid, rid.as_deref(), &body).await;
            });
        }
        WsAdapterMessage::ApprovalBlocked {
            session_id,
            room_id,
            reason,
            request_id,
            ..
        } => {
            let existing = state.store.get_session(peer_id, session_id).ok().flatten();
            let updated = SessionRef {
                peer_id: peer_id.to_string(),
                session_id: session_id.clone(),
                title: existing.as_ref().and_then(|s| s.title.clone()),
                workspace_path: existing.as_ref().and_then(|s| s.workspace_path.clone()),
                run_state: RunState::WaitingApproval,
                updated_at: normalize_ws_timestamp_secs(now_unix_secs()),
                summary: existing.and_then(|s| s.summary),

                stalled: false,
                busy_since: None,
            };
            state.store.upsert_session(&updated)?;
            state.broadcast_ui(WsUiEvent::SessionUpdated(updated));
            let valid_room = room_id
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string);
            if let Some(room_id) = valid_room {
                let blocked_payload = flock_core::ApprovalBlockedPayload {
                    peer_id: peer_id.to_string(),
                    session_id: session_id.clone(),
                    room_id: Some(room_id),
                    reason: reason.clone(),
                    request_id: request_id.clone(),
                };
                if let Err(err) = state.approval_broker.record_adapter_blocked(
                    &state.store,
                    &state.ui_tx,
                    &blocked_payload,
                ) {
                    tracing::warn!(%err, peer = %peer_id, "failed to record adapter_blocked room approval");
                }
                state.broadcast_ui(WsUiEvent::ApprovalBlocked(blocked_payload));
            }
            let pid = peer_id.to_string();
            let sid = session_id.clone();
            let rid = room_id.clone();
            let rsn = reason.clone();
            if let Some(ref adapter) = runtime_adapter {
                adapter.on_ws_message(peer_id, &msg).await?;
            }
            state.queue_notify.notify_one();
            let st = Arc::clone(state);
            tokio::spawn(async move {
                crate::goal::on_session_approval_blocked(st, &pid, &sid, rid.as_deref(), &rsn)
                    .await;
            });
        }
        WsAdapterMessage::RpcResponse {
            id,
            ok,
            result,
            error,
        } => {
            let tx = pending_rpcs
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .remove(id.as_str());
            if let Some(tx) = tx {
                if *ok {
                    let _ = tx.send(Ok(result.take().unwrap_or(Value::Null)));
                } else {
                    let _ = tx.send(Err(error
                        .take()
                        .unwrap_or_else(|| "unknown rpc error".to_string())));
                }
            }
        }
        WsAdapterMessage::Ping { ts } => {
            let _ = conn_tx.try_send(WsAdapterMessage::Pong { ts: *ts });
        }
        WsAdapterMessage::Pong { .. } | WsAdapterMessage::RpcRequest { .. } => {}
    }
    Ok(())
}

pub async fn ws_ui_handler(
    ws: WebSocketUpgrade,
    State(state): State<Arc<HubState>>,
) -> impl IntoResponse {
    ws.on_upgrade(move |socket| {
        let rx = state.ui_tx.subscribe();
        handle_ui_socket(socket, state, rx)
    })
}

#[derive(Default)]
struct SessionGraphCursor {
    run_seq: u64,
    last: Option<SessionGraphProgressPayload>,
}

impl SessionGraphCursor {
    fn advance(&mut self, snapshot: SyncSnapshot) -> Option<WsUiEvent> {
        let progress = snapshot.progress?;
        if snapshot.run_seq < self.run_seq
            || (snapshot.run_seq == self.run_seq
                && self.last.as_ref().is_some_and(|old| {
                    old.run_id != progress.run_id || !progress_advances(old, &progress)
                }))
        {
            return None;
        }
        self.run_seq = snapshot.run_seq;
        self.last = Some(progress.clone());
        Some(WsUiEvent::SessionGraphProgress(progress))
    }
}

type UiSink = futures_util::stream::SplitSink<WebSocket, Message>;

/// A receipt can change its parent's outcome without a new chat message.
/// Batch snapshot lookups per room and keep the DeliveryRecord wire shape.
fn attach_request_outcomes(state: &HubState, rows: &mut [Value]) {
    let mut rooms: HashMap<String, Vec<String>> = HashMap::new();
    for row in rows.iter() {
        if let (Some(room), Some(id)) = (row["room_id"].as_str(), row["message_id"].as_str()) {
            rooms
                .entry(room.to_owned())
                .or_default()
                .push(id.to_owned());
        }
    }
    for (room, ids) in rooms {
        let Ok(views) = crate::inbox::room_request_views(&state.store, &room, &ids) else {
            continue;
        };
        for row in rows.iter_mut().filter(|r| r["room_id"] == room) {
            let Some(view) = row["message_id"].as_str().and_then(|id| views.get(id)) else {
                continue;
            };
            for key in [
                "request_id",
                "request_status",
                "request_status_rev",
                "root_request_id",
                "root_request_status",
                "root_request_status_rev",
            ] {
                if let Some(value) = view.get(key) {
                    row[key] = value.clone();
                }
            }
        }
    }
}

async fn send_ui_snapshot(
    state: &Arc<HubState>,
    cursor: &mut SessionGraphCursor,
    socket: &mut UiSink,
) -> Result<()> {
    // Subscribe before taking this snapshot. Progress queued while the rest of
    // the UI is being assembled will be coalesced against the same authority.
    let ui = build_ui_snapshot(state).await?;
    let sync = state.sessiongraph_snapshot();
    let mut frame = serde_json::to_value(WsUiEvent::Snapshot(ui))?;
    if let Some(rows) = frame["payload"]["deliveries"].as_array_mut() {
        attach_request_outcomes(state, rows);
    }
    frame["payload"]["syncing"] = Value::Bool(sync.syncing);
    frame["payload"]["progress"] = serde_json::to_value(&sync.progress)?;
    frame["payload"]["run_seq"] = sync.run_seq.into();
    send_ui_text(socket, serde_json::to_string(&frame)?).await?;
    // Legacy clients only listen for the existing progress event.
    if let Some(event) = cursor.advance(sync) {
        send_ui_text(socket, serde_json::to_string(&event)?).await?;
    }
    Ok(())
}

async fn send_ui_text(socket: &mut UiSink, text: String) -> Result<()> {
    socket
        .send(Message::Text(text.into()))
        .await
        .map_err(|err| FlockError::Internal(err.to_string()))
}

fn serialize_ui_event(state: &HubState, event: &WsUiEvent) -> Result<String> {
    match event {
        WsUiEvent::DeliveryUpdated(_) => {
            let mut frame = serde_json::to_value(event)?;
            attach_request_outcomes(state, std::slice::from_mut(&mut frame["payload"]));
            return Ok(serde_json::to_string(&frame)?);
        }
        WsUiEvent::MessageCreated(row) | WsUiEvent::MessageUpdated(row) => {
            let mut messages = crate::inbox::format_room_messages(
                &state.store,
                std::slice::from_ref(&row.message),
                None,
            );
            if let Some(mut payload) = messages.pop() {
                // Keep the channel even if the row has aged out since broadcast.
                payload["channel_id"] = Value::String(row.channel_id.clone());
                return Ok(serde_json::to_string(&serde_json::json!({
                    "type": if matches!(event, WsUiEvent::MessageUpdated(_)) {
                        "message_updated"
                    } else {
                        "message_created"
                    },
                    "payload": payload,
                }))?);
            }
        }
        WsUiEvent::StreamDelta(delta) => {
            if let (Some(room), Some(parent)) = (&delta.room_id, &delta.message_id)
                && let Some(channel) = state.store.message_channel_id(room, parent)?
            {
                let mut frame = serde_json::to_value(event)?;
                frame["payload"]["channel_id"] = Value::String(channel);
                return Ok(serde_json::to_string(&frame)?);
            }
        }
        _ => {}
    }
    Ok(serde_json::to_string(event)?)
}

async fn handle_ui_socket(
    socket: WebSocket,
    state: Arc<HubState>,
    mut rx: broadcast::Receiver<WsUiEvent>,
) {
    state.ui_sub_notify.notify_one();
    let (mut ws_tx, mut ws_rx) = socket.split();
    let mut cursor = SessionGraphCursor::default();
    if send_ui_snapshot(&state, &mut cursor, &mut ws_tx)
        .await
        .is_err()
    {
        return;
    }

    loop {
        tokio::select! {
            ev = rx.recv() => {
                let event = match ev {
                    Ok(WsUiEvent::SessionGraphProgress(_)) => {
                        // Never replay queued pre-snapshot events after a lag or reconnect.
                        let Some(event) = cursor.advance(state.sessiongraph_snapshot()) else {
                            continue;
                        };
                        event
                    }
                    Ok(event) => event,
                    Err(broadcast::error::RecvError::Lagged(_)) => {
                        if send_ui_snapshot(&state, &mut cursor, &mut ws_tx).await.is_err() {
                            break;
                        }
                        continue;
                    }
                    Err(broadcast::error::RecvError::Closed) => break,
                };
                if let Ok(text) = serialize_ui_event(&state, &event)
                    && send_ui_text(&mut ws_tx, text).await.is_err()
                {
                    break;
                }
            }
            incoming = ws_rx.next() => {
                match incoming {
                    Some(Ok(Message::Ping(data))) => {
                        if ws_tx.send(Message::Pong(data)).await.is_err() {
                            break;
                        }
                    }
                    Some(Ok(Message::Close(_))) | None => break,
                    Some(Ok(_)) => {}
                    Some(Err(_)) => break,
                }
            }
        }
    }
}

async fn build_ui_snapshot(state: &Arc<HubState>) -> Result<UiSnapshotPayload> {
    let sleeping = state.is_sleeping();
    let idle_sleep_minutes = state.idle_sleep_minutes();
    let peers = if sleeping {
        state.build_peer_summaries_passive()?
    } else {
        state.build_peer_summaries().await?
    };
    let mut sessions = Vec::new();
    for peer in &peers {
        let mut peer_sessions = state.store.list_sessions_filtered(
            Some(&peer.profile.id),
            &SessionFilter {
                limit: Some(50),
                ..Default::default()
            },
        )?;
        sessions.append(&mut peer_sessions);
    }
    sessions.sort_by_key(|s| std::cmp::Reverse(s.updated_at));
    let remote_waiting_deliveries = state.store.count_remote_waiting_deliveries(None)?;
    let stalled_sessions = sessions.iter().filter(|s| s.stalled).cloned().collect();
    let blocked_deliveries = state.store.list_blocked_deliveries(50)?;
    Ok(UiSnapshotPayload {
        paused: state.store.is_paused()?,
        peers,
        sessions,
        rooms: state.store.list_rooms()?,
        schedules: state.store.list_schedules()?,
        deliveries: state.store.list_deliveries(None, 200)?,
        goals: state.store.list_goal_details(None)?,
        sleeping,
        idle_sleep_minutes,
        remote_waiting_deliveries,
        stalled_sessions,
        blocked_deliveries,
    })
}

#[cfg(test)]
mod sessiongraph_tests {
    use super::*;
    use crate::state::sessiongraph_tests::{fixture, serve, sync_request};

    #[tokio::test]
    async fn cursor_rejects_regression_duplicates_and_previous_runs() {
        let (_dir, state) = fixture(|| {});
        let start = state.request_sync(sync_request()).unwrap();
        let mut snapshot = state.sessiongraph_snapshot();
        let mut cursor = SessionGraphCursor::default();
        assert!(cursor.advance(snapshot.clone()).is_some());
        assert!(cursor.advance(snapshot.clone()).is_none());
        let mut parsing = snapshot.clone();
        let p = parsing.progress.as_mut().unwrap();
        p.phase = "parsing".into();
        p.processed_sessions = 5;
        assert!(cursor.advance(parsing.clone()).is_some());
        parsing.progress.as_mut().unwrap().processed_sessions = 4;
        assert!(cursor.advance(parsing).is_none());
        assert!(cursor.advance(snapshot.clone()).is_none());
        start.task.unwrap().await.unwrap().unwrap();
        let mut done = state.sessiongraph_snapshot();
        done.progress.as_mut().unwrap().processed_sessions = 5;
        assert!(cursor.advance(done.clone()).is_some());
        assert!(cursor.advance(done.clone()).is_none());
        snapshot.run_seq += 1;
        snapshot.progress.as_mut().unwrap().run_id = "next".into();
        assert!(cursor.advance(snapshot).is_some());
        assert!(cursor.advance(done).is_none());
    }

    #[tokio::test]
    async fn websocket_replays_authoritative_snapshot_on_connect_and_lag() {
        let (_dir, state) = fixture(|| {});
        let start = state.request_sync(sync_request()).unwrap();
        start.task.unwrap().await.unwrap().unwrap();
        let router = axum::Router::new().route(
            "/ws/ui",
            axum::routing::get(move |upgrade: WebSocketUpgrade| async move {
                upgrade.on_upgrade(move |socket| {
                    // A tiny prefilled channel deterministically lags before the first recv.
                    let (tx, rx) = broadcast::channel(1);
                    tx.send(WsUiEvent::FederationUpdated).unwrap();
                    tx.send(WsUiEvent::FederationUpdated).unwrap();
                    handle_ui_socket(socket, state, rx)
                })
            }),
        );
        let addr = serve(router).await;
        let (mut ws, _) = tokio_tungstenite::connect_async(format!("ws://{addr}/ws/ui"))
            .await
            .unwrap();
        for kind in [
            "snapshot",
            "session_graph_progress",
            "snapshot",
            "federation_updated",
        ] {
            let message = tokio::time::timeout(Duration::from_secs(5), ws.next())
                .await
                .unwrap()
                .unwrap()
                .unwrap();
            let frame: Value = serde_json::from_str(message.to_text().unwrap()).unwrap();
            assert_eq!(frame["type"], kind);
            if kind == "snapshot" {
                assert_eq!(frame["payload"]["syncing"], false);
                assert_eq!(frame["payload"]["progress"]["run_id"], start.run_id);
                assert_eq!(frame["payload"]["progress"]["phase"], "done");
                assert_eq!(frame["payload"]["run_seq"], start.run_seq);
            } else if kind == "session_graph_progress" {
                assert_eq!(frame["payload"]["run_id"], start.run_id);
                assert_eq!(frame["payload"]["phase"], "done");
            }
        }
    }
}

#[cfg(test)]
mod adapter_tests {
    use super::*;
    use crate::state::sessiongraph_tests::{fixture, serve};
    use tokio::time::timeout;
    use tokio_tungstenite::connect_async;

    async fn adapter_url(state: &Arc<HubState>) -> String {
        let router = axum::Router::new()
            .route(
                "/ws/adapter/{peer_id}",
                axum::routing::get(ws_adapter_handler),
            )
            .with_state(Arc::clone(state));
        format!("ws://{}/ws/adapter", serve(router).await)
    }

    #[tokio::test]
    async fn adapter_upgrade_resolves_aliases_and_rejects_invalid_peers() {
        let (_dir, state) = fixture(|| {});
        let mut peer = state.store.get_peer("dsh").unwrap().unwrap();
        peer.aliases.push("desktop".into());
        state.store.upsert_peer(&peer).unwrap();
        let url = adapter_url(&state).await;
        let (_socket, _) = connect_async(format!("{url}/@DESKTOP")).await.unwrap();
        timeout(Duration::from_secs(2), state.queue_notify.notified())
            .await
            .unwrap();
        let active = state.ws_bus.get_handle("dsh").await.unwrap();
        assert_eq!(active.peer_id, "dsh");
        assert!(!state.ws_bus.is_connected("@DESKTOP").await);

        for (invalid, status) in [
            ("unregistered", StatusCode::NOT_FOUND),
            ("%20", StatusCode::BAD_REQUEST),
            ("dsh%0A", StatusCode::BAD_REQUEST),
        ] {
            assert!(matches!(
                connect_async(format!("{url}/{invalid}")).await,
                Err(tokio_tungstenite::tungstenite::Error::Http(res)) if res.status() == status
            ));
        }
        assert!(
            state
                .ws_bus
                .is_active_connection("dsh", active.conn_id)
                .await
        );
    }

    #[tokio::test]
    async fn adapter_gets_a_fresh_watchdog_window_after_sleep() {
        let (_dir, mut state) = fixture(|| {});
        let ping = Duration::from_millis(200);
        let watchdog = Duration::from_millis(350);
        Arc::get_mut(&mut state).unwrap().ws_bus =
            Arc::new(WsAdapterBus::with_keepalive(ping, watchdog));
        let url = adapter_url(&state).await;
        let (mut socket, _) = connect_async(format!("{url}/dsh")).await.unwrap();

        // Sleep after the first ping, when the old watchdog is due before the next ping.
        let first = timeout(Duration::from_secs(2), socket.next())
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        assert!(first.is_text());
        state.sleeping.store(true, Ordering::Release);
        state.sleep_wake_notify.notify_waiters();
        assert!(
            timeout(watchdog + ping, socket.next()).await.is_err(),
            "frame during sleep"
        );
        state.wake_from_sleep().await;
        // Queue a frame in the same turn as the wake notification. Either branch
        // may win select, but both the wake ping and the next periodic ping are due.
        state
            .ws_bus
            .send_message(
                "dsh",
                WsAdapterMessage::Ping {
                    ts: now_unix_secs(),
                },
            )
            .await
            .unwrap();

        // Withhold the pong so a stale deadline would close the connection.
        for _ in 0..3 {
            let frame = timeout(Duration::from_secs(2), socket.next())
                .await
                .unwrap()
                .unwrap()
                .unwrap();
            assert!(frame.is_text(), "expected a ping, got {frame:?}");
            assert!(matches!(
                serde_json::from_str(frame.to_text().unwrap()).unwrap(),
                WsAdapterMessage::Ping { .. }
            ));
        }
    }
}

#[cfg(test)]
pub(crate) mod rpc_tests {
    use super::*;

    pub(crate) fn channel(peer_id: &str) -> (AdapterHandle, mpsc::Receiver<WsAdapterMessage>) {
        let (tx, rx) = mpsc::channel(1);
        let handle = AdapterHandle {
            conn_id: Uuid::new_v4(),
            peer_id: peer_id.into(),
            tx,
            pending_rpcs: Default::default(),
            adapter_version: None,
            capabilities: vec![],
            disconnected: Default::default(),
            close_notify: Default::default(),
        };
        (handle, rx)
    }

    #[tokio::test]
    async fn rpc_deadline_and_replacement_interrupt_a_full_queue() {
        let bus = WsAdapterBus::new();
        let (handle, mut rx) = channel("local");
        bus.register("local".into(), handle.clone()).await;
        handle
            .tx
            .try_send(WsAdapterMessage::Ping { ts: 1 })
            .unwrap();
        let rpc = |limit| bus.send_rpc("local", "probe", Value::Null, limit);
        let err = tokio::time::timeout(Duration::from_secs(2), rpc(Duration::ZERO))
            .await
            .expect("queue wait exceeded RPC deadline")
            .unwrap_err();
        assert!(err.to_string().contains("timed out"));
        assert!(handle.pending_rpcs.lock().unwrap().is_empty());

        let mut waiting = rpc(Duration::from_secs(30));
        assert!(futures_util::poll!(&mut waiting).is_pending());
        let (next, _next_rx) = channel("local");
        bus.register("local".into(), next).await;
        let err = tokio::time::timeout(Duration::from_secs(2), waiting)
            .await
            .expect("replacement did not release queued RPC")
            .unwrap_err();
        assert!(err.to_string().contains("disconnected"));
        assert!(handle.pending_rpcs.lock().unwrap().is_empty());
        assert!(matches!(rx.try_recv(), Ok(WsAdapterMessage::Ping { .. })));
        assert!(rx.try_recv().is_err());
    }
}
