use crate::state::{AdapterHandle, HubState};
use axum::{
    extract::{
        ws::{Message, WebSocket, WebSocketUpgrade},
        Path, State,
    },
    response::IntoResponse,
};
use flock_core::{
    now_unix_secs, RunState, SessionFilter, SessionRef, SessionsBatchPayload, UiSnapshotPayload,
    WsAdapterMessage, WsUiEvent,
};
use futures_util::{SinkExt, StreamExt};
use std::collections::HashMap;
use std::sync::Arc;
use tokio::sync::{broadcast, mpsc, Mutex};
use uuid::Uuid;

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
    let pending_rpcs = Arc::new(Mutex::new(HashMap::new()));

    let handle = AdapterHandle {
        conn_id,
        peer_id: peer_id.clone(),
        tx,
        pending_rpcs: Arc::clone(&pending_rpcs),
    };

    {
        let mut map = state.adapters.write().await;
        map.insert(peer_id.clone(), handle);
    }

    state.broadcast_peer_update(&peer_id).await;
    state.queue_notify.notify_one();

    let (mut ws_tx, mut ws_rx) = socket.split();

    loop {
        tokio::select! {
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
                        if let Err(e) = process_adapter_message(&state, &peer_id, &pending_rpcs, &text).await {
                            tracing::warn!(peer = %peer_id, "invalid adapter WS message: {e}");
                        }
                    }
                    Some(Ok(Message::Ping(data))) => {
                        if ws_tx.send(Message::Pong(data)).await.is_err() {
                            break;
                        }
                    }
                    Some(Ok(Message::Close(_))) | None => break,
                    Some(Ok(_)) => {}
                    Some(Err(e)) => {
                        tracing::debug!(peer = %peer_id, "adapter WS error: {e}");
                        break;
                    }
                }
            }
        }
    }

    // Cleanup only if this connection is still the active one
    let removed = {
        let mut map = state.adapters.write().await;
        if map.get(&peer_id).is_some_and(|h| h.conn_id == conn_id) {
            map.remove(&peer_id);
            true
        } else {
            false
        }
    };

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
    pending_rpcs: &Arc<Mutex<HashMap<String, tokio::sync::oneshot::Sender<crate::state::RpcResult>>>>,
    raw: &str,
) -> flock_core::Result<()> {
    let msg: WsAdapterMessage = serde_json::from_str(raw)?;
    match msg {
        WsAdapterMessage::Hello { .. } => {
            state.broadcast_peer_update(peer_id).await;
        }
        WsAdapterMessage::SessionsSnapshot { mut sessions, .. } => {
            for s in &mut sessions {
                s.peer_id = peer_id.to_string();
            }
            state.store.replace_peer_sessions(peer_id, &sessions)?;
            state.broadcast_ui(WsUiEvent::SessionsBatch(SessionsBatchPayload {
                peer_id: peer_id.to_string(),
                sessions,
            }));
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
                session_id,
                title,
                workspace_path,
                run_state,
                updated_at: now_unix_secs(),
                summary,
            };
            state.store.upsert_session(&session)?;
            if let Ok(Some(stored)) = state.store.get_session(peer_id, &session.session_id) {
                state.broadcast_ui(WsUiEvent::SessionUpdated(stored));
            } else {
                state.broadcast_ui(WsUiEvent::SessionUpdated(session));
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
                    session_id,
                    room_id: Some(room_id),
                    message_id,
                    kind,
                    delta,
                    call_id,
                    tool_name,
                    tool_input,
                    tool_output,
                    is_error,
                }));
            }
        }
        WsAdapterMessage::TurnCompleted {
            session_id,
            room_id: _,
            content: _,
            ..
        } => {
            // Ensure session is marked Idle if turn completed (SessionStateChanged usually accompanies this)
            if let Ok(Some(mut existing)) = state.store.get_session(peer_id, &session_id) {
                existing.run_state = RunState::Idle;
                existing.updated_at = now_unix_secs();
                let _ = state.store.upsert_session(&existing);
                state.broadcast_ui(WsUiEvent::SessionUpdated(existing));
            }
            state.queue_notify.notify_one();
        }
        WsAdapterMessage::ApprovalBlocked {
            session_id,
            room_id,
            reason,
            request_id,
            ..
        } => {
            let existing = state.store.get_session(peer_id, &session_id).ok().flatten();
            let updated = SessionRef {
                peer_id: peer_id.to_string(),
                session_id: session_id.clone(),
                title: existing.as_ref().and_then(|s| s.title.clone()),
                workspace_path: existing.as_ref().and_then(|s| s.workspace_path.clone()),
                run_state: RunState::WaitingApproval,
                updated_at: now_unix_secs(),
                summary: existing.and_then(|s| s.summary),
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
                        session_id,
                        room_id: Some(room_id),
                        reason,
                        request_id,
                    },
                ));
            }
            state.queue_notify.notify_one();
        }
        WsAdapterMessage::RpcResponse {
            id,
            ok,
            result,
            error,
        } => {
            if let Some(tx) = pending_rpcs.lock().await.remove(&id) {
                if ok {
                    let _ = tx.send(Ok(result.unwrap_or(serde_json::Value::Null)));
                } else {
                    let _ = tx.send(Err(error.unwrap_or_else(|| "unknown rpc error".to_string())));
                }
            }
        }
        WsAdapterMessage::Ping { ts } => {
            if let Some(handle) = state.adapters.read().await.get(peer_id).cloned() {
                let _ = handle.tx.send(WsAdapterMessage::Pong { ts }).await;
            }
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

async fn build_ui_snapshot(state: &Arc<HubState>) -> flock_core::Result<UiSnapshotPayload> {
    let peers = state.build_peer_summaries().await?;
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
    Ok(UiSnapshotPayload {
        paused: state.store.is_paused()?,
        peers,
        sessions,
        rooms: state.store.list_rooms()?,
        deliveries: state.store.list_deliveries(None, 200)?,
    })
}
