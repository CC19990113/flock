use crate::state::HubState;
use async_trait::async_trait;
use axum::{
    extract::{
        ws::{Message, WebSocket, WebSocketUpgrade},
        Path, State,
    },
    response::IntoResponse,
};
use flock_core::{
    now_unix_secs, FlockError, Result, RunState, SessionFilter, SessionRef, SessionsBatchPayload,
    UiSnapshotPayload, WsAdapterMessage, WsAdapterTransport, WsUiEvent,
};
use futures_util::{SinkExt, StreamExt};
use serde_json::Value;
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex as StdMutex};
use std::time::Duration;
use tokio::sync::{broadcast, mpsc, oneshot, Notify, RwLock};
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

/// Generic WebSocket adapter connection bus backing `/ws/adapter/:peer_id` and implementing
/// [`flock_core::WsAdapterTransport`].
pub struct WsAdapterBus {
    adapters: RwLock<HashMap<String, AdapterHandle>>,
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
        if let Some(handle) = map.get_mut(peer_id) {
            if handle.conn_id == conn_id {
                handle.adapter_version = adapter_version;
                handle.capabilities = capabilities;
            }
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

        let msg = WsAdapterMessage::RpcRequest {
            id: rpc_id.clone(),
            method: method.to_string(),
            params,
        };

        if handle.tx.send(msg).await.is_err() {
            return Err(FlockError::Internal(format!(
                "RPC {method} on peer '{peer_id}' failed: adapter disconnected"
            )));
        }

        match tokio::time::timeout(timeout, rx).await {
            Ok(Ok(Ok(val))) => Ok(val),
            Ok(Ok(Err(err))) => Err(FlockError::Internal(format!(
                "RPC {method} on peer '{peer_id}' failed: {err}"
            ))),
            Ok(Err(_)) => Err(FlockError::Internal(format!(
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

        handle.tx.send(msg).await.map_err(|_| {
            FlockError::Internal(format!("adapter disconnected for peer '{peer_id}'"))
        })
    }
}

pub async fn ws_adapter_handler(
    Path(peer_id): Path<String>,
    ws: WebSocketUpgrade,
    State(state): State<Arc<HubState>>,
) -> impl IntoResponse {
    ws.on_upgrade(move |socket| handle_adapter_socket(socket, peer_id, state))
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
    let mut next_ping = tokio::time::Instant::now() + ping_every;

    loop {
        let watchdog_deadline = last_inbound + pong_timeout;
        let ping_select = async {
            if state.is_sleeping() {
                state.sleep_wake_notify.notified().await;
            } else {
                tokio::time::sleep_until(next_ping).await;
            }
        };
        let watchdog_select = async {
            if state.is_sleeping() {
                std::future::pending::<()>().await;
            } else {
                tokio::time::sleep_until(watchdog_deadline).await;
            }
        };
        tokio::select! {
            _ = close_notify.notified() => {
                let _ = ws_tx.send(Message::Close(None)).await;
                break;
            }
            _ = watchdog_select => {
                tracing::warn!(peer = %peer_id, "adapter WS keepalive timeout; closing dead socket");
                let _ = ws_tx.send(Message::Close(None)).await;
                break;
            }
            _ = ping_select => {
                if state.is_sleeping() {
                    last_inbound = tokio::time::Instant::now();
                    next_ping = tokio::time::Instant::now() + ping_every;
                    continue;
                }
                next_ping = tokio::time::Instant::now() + ping_every;
                let ping_msg = WsAdapterMessage::Ping { ts: now_unix_secs() };
                if let Ok(text) = serde_json::to_string(&ping_msg) {
                    if ws_tx.send(Message::Text(text.into())).await.is_err() {
                        break;
                    }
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
        if let Ok(sessions) = state.store.list_sessions(Some(&peer_id)) {
            if !sessions.is_empty() {
                state.broadcast_ui(WsUiEvent::SessionsBatch(SessionsBatchPayload {
                    peer_id: peer_id.clone(),
                    sessions,
                }));
            }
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
    let runtime_adapter = state
        .store
        .get_peer(peer_id)
        .ok()
        .flatten()
        .and_then(|peer| state.runtime_adapter(peer.harness_kind));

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
            let rid = room_id.clone();
            let body = content.clone();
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
                crate::goal::on_session_turn_completed(st, &pid, &sid, rid.as_deref(), &body)
                    .await;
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
                state.broadcast_ui(WsUiEvent::ApprovalBlocked(
                    flock_core::ApprovalBlockedPayload {
                        peer_id: peer_id.to_string(),
                        session_id: session_id.clone(),
                        room_id: Some(room_id),
                        reason: reason.clone(),
                        request_id: request_id.clone(),
                    },
                ));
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
                    let _ = tx.send(Err(
                        error.take().unwrap_or_else(|| "unknown rpc error".to_string())
                    ));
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
    ws.on_upgrade(move |socket| handle_ui_socket(socket, state))
}

async fn handle_ui_socket(socket: WebSocket, state: Arc<HubState>) {
    let mut rx = state.ui_tx.subscribe();
    state.ui_sub_notify.notify_one();
    let (mut ws_tx, mut ws_rx) = socket.split();

    // Send initial snapshot
    if let Ok(snapshot) = build_ui_snapshot(&state).await {
        if let Ok(text) = serde_json::to_string(&WsUiEvent::Snapshot(snapshot)) {
            if ws_tx.send(Message::Text(text.into())).await.is_err() {
                return;
            }
        }
    }

    loop {
        tokio::select! {
            ev = rx.recv() => {
                match ev {
                    Ok(event) => {
                        if let Ok(text) = serde_json::to_string(&event) {
                            if ws_tx.send(Message::Text(text.into())).await.is_err() {
                                break;
                            }
                        }
                    }
                    Err(broadcast::error::RecvError::Lagged(_)) => continue,
                    Err(broadcast::error::RecvError::Closed) => break,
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
    sessions.sort_by(|a, b| b.updated_at.cmp(&a.updated_at));
    let remote_waiting_deliveries = state.store.count_remote_waiting_deliveries(None)?;
    let stalled_sessions = sessions.iter().filter(|s| s.stalled).cloned().collect();
    let blocked_deliveries = state.store.list_blocked_deliveries(50)?;
    Ok(UiSnapshotPayload {
        paused: state.store.is_paused()?,
        peers,
        sessions,
        rooms: state.store.list_rooms()?,
        deliveries: state.store.list_deliveries(None, 200)?,
        goals: state.store.list_goal_details(None)?,
        sleeping,
        idle_sleep_minutes,
        remote_waiting_deliveries,
        stalled_sessions,
        blocked_deliveries,
    })
}
