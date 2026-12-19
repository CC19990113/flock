use crate::federation::{
    build_local_peer_descriptors, process_federation_frame, FederationLinkConn, MaybeTlsStream,
    FED_WS_PING_INTERVAL, FED_WS_PONG_TIMEOUT,
};
use crate::state::HubState;
use axum::extract::ws::{Message as AxumWsMessage, WebSocket};
use flock_core::{now_unix_ms, FederationFrame, FlockError, Result, WsUiEvent};
use futures_util::{SinkExt, StreamExt};
use serde::{de::DeserializeOwned, Serialize};
use std::sync::atomic::Ordering;
use std::sync::Arc;
use tokio::sync::mpsc;
use tokio_tungstenite::tungstenite::protocol::Message as TungsteniteMessage;
use tokio_tungstenite::WebSocketStream;

/// Maximum serialized federation frame size over length-prefixed Iroh streams (16 MiB).
pub const MAX_FED_FRAME_BYTES: usize = 16 * 1024 * 1024;

/// Maximum serialized pairing envelope size over `b"flock/pair/1"` streams (64 KiB).
pub const MAX_PAIR_FRAME_BYTES: usize = 64 * 1024;

/// Writes a length-prefixed JSON payload (`u32` big-endian length + UTF-8 JSON bytes)
/// to an Iroh QUIC [`iroh::endpoint::SendStream`].
pub async fn write_length_prefixed_json<T: Serialize>(
    send: &mut iroh::endpoint::SendStream,
    value: &T,
    max_bytes: usize,
) -> Result<()> {
    let bytes = serde_json::to_vec(value)
        .map_err(|e| FlockError::Internal(format!("serialize iroh frame failed: {e}")))?;
    if bytes.len() > max_bytes {
        return Err(FlockError::InvalidRequest(format!(
            "iroh frame size {} exceeds limit {}",
            bytes.len(),
            max_bytes
        )));
    }
    let len_be = (bytes.len() as u32).to_be_bytes();
    send.write_all(&len_be)
        .await
        .map_err(|e| FlockError::Internal(format!("iroh write frame header failed: {e}")))?;
    send.write_all(&bytes)
        .await
        .map_err(|e| FlockError::Internal(format!("iroh write frame payload failed: {e}")))?;
    Ok(())
}

/// Reads a single length-prefixed JSON payload from an Iroh QUIC [`iroh::endpoint::RecvStream`].
/// Returns `Ok(None)` on clean EOF before any header bytes are read.
pub async fn read_length_prefixed_json<T: DeserializeOwned>(
    recv: &mut iroh::endpoint::RecvStream,
    max_bytes: usize,
) -> Result<Option<T>> {
    let mut len_buf = [0u8; 4];
    let mut filled = 0usize;
    while filled < 4 {
        match recv
            .read(&mut len_buf[filled..])
            .await
            .map_err(|e| FlockError::Internal(format!("iroh read frame header failed: {e}")))?
        {
            Some(0) | None if filled == 0 => return Ok(None),
            Some(0) | None => {
                return Err(FlockError::Internal(
                    "iroh stream closed mid-frame header".to_string(),
                ));
            }
            Some(n) => filled += n,
        }
    }
    let len = u32::from_be_bytes(len_buf) as usize;
    if len == 0 || len > max_bytes {
        return Err(FlockError::InvalidRequest(format!(
            "invalid iroh frame length {len} (max {max_bytes})"
        )));
    }
    let mut payload = vec![0u8; len];
    recv.read_exact(&mut payload)
        .await
        .map_err(|e| FlockError::Internal(format!("iroh read frame payload failed: {e}")))?;
    let val = serde_json::from_slice::<T>(&payload)
        .map_err(|e| FlockError::InvalidRequest(format!("invalid iroh JSON frame: {e}")))?;
    Ok(Some(val))
}

/// Determines the current transport kind (`"iroh_direct"` vs `"iroh_relay"`) and RTT
/// from an established [`iroh::endpoint::Connection`].
pub fn inspect_iroh_connection_path(conn: &iroh::endpoint::Connection) -> (&'static str, Option<u64>) {
    let paths = conn.paths();
    let selected = paths
        .iter()
        .find(|p| p.is_selected())
        .or_else(|| paths.iter().find(|p| p.is_ip()))
        .or_else(|| paths.iter().next());
    match selected {
        Some(path) => {
            let kind = if path.is_ip() {
                "iroh_direct"
            } else {
                "iroh_relay"
            };
            let rtt_ms = path.rtt().as_millis() as u64;
            let rtt = (rtt_ms < 60_000).then_some(rtt_ms);
            (kind, rtt)
        }
        None => ("iroh_relay", None),
    }
}

/// Unified frame-level transport backing a [`FederationLinkConn`].
pub enum FederationFrameTransport {
    InboundWs(WebSocket),
    OutboundWs(WebSocketStream<MaybeTlsStream>),
    IrohBi {
        send: iroh::endpoint::SendStream,
        recv: iroh::endpoint::RecvStream,
        conn: iroh::endpoint::Connection,
    },
}

enum TransportInbound {
    Text(String),
    Ping(Vec<u8>),
    Pong,
    Other,
    Closed,
}

enum TransportSender {
    InboundWs(futures_util::stream::SplitSink<WebSocket, AxumWsMessage>),
    OutboundWs(futures_util::stream::SplitSink<WebSocketStream<MaybeTlsStream>, TungsteniteMessage>),
    Iroh {
        send: iroh::endpoint::SendStream,
        conn: iroh::endpoint::Connection,
    },
}

impl TransportSender {
    async fn send_frame(&mut self, frame: &FederationFrame) -> bool {
        match self {
            Self::InboundWs(tx) => match serde_json::to_string(frame) {
                Ok(text) => tx.send(AxumWsMessage::Text(text.into())).await.is_ok(),
                Err(_) => true,
            },
            Self::OutboundWs(tx) => match serde_json::to_string(frame) {
                Ok(text) => tx.send(TungsteniteMessage::Text(text.into())).await.is_ok(),
                Err(_) => true,
            },
            Self::Iroh { send, .. } => {
                write_length_prefixed_json(send, frame, MAX_FED_FRAME_BYTES)
                    .await
                    .is_ok()
            }
        }
    }

    async fn send_ws_pong(&mut self, payload: Vec<u8>) -> bool {
        match self {
            Self::InboundWs(tx) => tx.send(AxumWsMessage::Pong(payload.into())).await.is_ok(),
            Self::OutboundWs(tx) => tx
                .send(TungsteniteMessage::Pong(payload.into()))
                .await
                .is_ok(),
            Self::Iroh { .. } => true,
        }
    }

    async fn close_gracefully(&mut self) {
        match self {
            Self::InboundWs(tx) => {
                let _ = tx.send(AxumWsMessage::Close(None)).await;
            }
            Self::OutboundWs(tx) => {
                let _ = tx.send(TungsteniteMessage::Close(None)).await;
            }
            Self::Iroh { send, conn } => {
                let _ = send.finish();
                conn.close(0u32.into(), b"closing");
            }
        }
    }
}

/// Shared event loop for all federation links (Inbound/Outbound WebSocket & Iroh QUIC).
///
/// Sends our initial `Hello` frame, handles keepalive `Ping`/`Pong` and watchdog timeouts,
/// forwards outbound frames from `rx`, dispatches inbound frames to [`process_federation_frame`],
/// and keeps Iroh path telemetry (`iroh_direct` / `iroh_relay` + RTT) live.
pub(crate) async fn drive_federation_link(
    state: Arc<HubState>,
    conn: Arc<FederationLinkConn>,
    mut rx: mpsc::Receiver<FederationFrame>,
    outbound_hub_id: Option<String>,
    is_inbound_socket: bool,
    transport: FederationFrameTransport,
) {
    // Send our Hello immediately so both sides exchange node metadata and peer snapshots.
    let cfg = state.federation.config_snapshot().await;
    let hello = FederationFrame::Hello {
        node_id: cfg.node_id.clone(),
        display_name: cfg.display_name.clone(),
        os: std::env::consts::OS.to_string(),
        version: env!("CARGO_PKG_VERSION").to_string(),
        callback_url: state.federation.preferred_callback_url(&cfg).await,
        local_peers: build_local_peer_descriptors(&state).await,
    };
    let _ = conn.tx.send(hello).await;

    // Split transport into a cancel-safe inbound channel + sender, and optionally attach Iroh path telemetry.
    let (mut sender, mut inbound_rx, reader_handle, path_watcher_handle) = match transport {
        FederationFrameTransport::InboundWs(socket) => {
            conn.set_transport_kind("ws").await;
            let (ws_tx, mut ws_rx) = socket.split();
            let (in_tx, in_rx) = mpsc::channel::<TransportInbound>(128);
            let rh = tokio::spawn(async move {
                while let Some(item) = ws_rx.next().await {
                    let msg = match item {
                        Ok(AxumWsMessage::Text(text)) => TransportInbound::Text(text.to_string()),
                        Ok(AxumWsMessage::Ping(d)) => TransportInbound::Ping(d.to_vec()),
                        Ok(AxumWsMessage::Pong(_)) => TransportInbound::Pong,
                        Ok(AxumWsMessage::Close(_)) | Err(_) => {
                            let _ = in_tx.send(TransportInbound::Closed).await;
                            return;
                        }
                        _ => TransportInbound::Other,
                    };
                    if in_tx.send(msg).await.is_err() {
                        return;
                    }
                }
                let _ = in_tx.send(TransportInbound::Closed).await;
            });
            (
                TransportSender::InboundWs(ws_tx),
                in_rx,
                rh.abort_handle(),
                None,
            )
        }
        FederationFrameTransport::OutboundWs(ws_stream) => {
            conn.set_transport_kind("ws").await;
            let (ws_tx, mut ws_rx) = ws_stream.split();
            let (in_tx, in_rx) = mpsc::channel::<TransportInbound>(128);
            let rh = tokio::spawn(async move {
                while let Some(item) = ws_rx.next().await {
                    let msg = match item {
                        Ok(TungsteniteMessage::Text(text)) => {
                            TransportInbound::Text(text.to_string())
                        }
                        Ok(TungsteniteMessage::Ping(d)) => TransportInbound::Ping(d.to_vec()),
                        Ok(TungsteniteMessage::Pong(_)) => TransportInbound::Pong,
                        Ok(TungsteniteMessage::Close(_)) | Err(_) => {
                            let _ = in_tx.send(TransportInbound::Closed).await;
                            return;
                        }
                        _ => TransportInbound::Other,
                    };
                    if in_tx.send(msg).await.is_err() {
                        return;
                    }
                }
                let _ = in_tx.send(TransportInbound::Closed).await;
            });
            (
                TransportSender::OutboundWs(ws_tx),
                in_rx,
                rh.abort_handle(),
                None,
            )
        }
        FederationFrameTransport::IrohBi {
            send,
            mut recv,
            conn: iroh_conn,
        } => {
            let (initial_kind, initial_rtt) = inspect_iroh_connection_path(&iroh_conn);
            conn.set_transport_kind(initial_kind).await;
            if let Some(rtt) = initial_rtt {
                conn.latency_ms.store(rtt, Ordering::Relaxed);
            }
            if let Some(ref hid) = outbound_hub_id {
                let mut rt = state.federation.hub_runtime.write().await;
                if let Some(entry) = rt.get_mut(hid) {
                    entry.transport_kind = Some(initial_kind.to_string());
                    if initial_rtt.is_some() {
                        entry.latency_ms = initial_rtt;
                    }
                }
            }

            // Dedicated reader task guarantees 100% cancel-safety for length-prefixed QUIC reads.
            let (in_tx, in_rx) = mpsc::channel::<TransportInbound>(128);
            let rh = tokio::spawn(async move {
                loop {
                    match read_length_prefixed_json::<serde_json::Value>(
                        &mut recv,
                        MAX_FED_FRAME_BYTES,
                    )
                    .await
                    {
                        Ok(Some(val)) => {
                            if let Ok(text) = serde_json::to_string(&val)
                                && in_tx.send(TransportInbound::Text(text)).await.is_err()
                            {
                                return;
                            }
                        }
                        Ok(None) | Err(_) => {
                            let _ = in_tx.send(TransportInbound::Closed).await;
                            return;
                        }
                    }
                }
            });

            // Live path watcher tracks hole-punch upgrade (iroh_relay -> iroh_direct) and RTT.
            let pw_conn = iroh_conn.clone();
            let pw_link = Arc::clone(&conn);
            let pw_state = Arc::clone(&state);
            let pw_hub_id = outbound_hub_id.clone();
            let pw = tokio::spawn(async move {
                let mut stream = pw_conn.paths_stream();
                while let Some(paths) = stream.next().await {
                    let selected = paths
                        .iter()
                        .find(|p| p.is_selected())
                        .or_else(|| paths.iter().find(|p| p.is_ip()))
                        .or_else(|| paths.iter().next());
                    let Some(path) = selected else {
                        continue;
                    };
                    let kind = if path.is_ip() {
                        "iroh_direct"
                    } else {
                        "iroh_relay"
                    };
                    let rtt_ms = path.rtt().as_millis() as u64;
                    if rtt_ms < 60_000 {
                        pw_link.latency_ms.store(rtt_ms, Ordering::Relaxed);
                    }
                    let changed = pw_link.set_transport_kind(kind).await;
                    let resolved_hid = match pw_hub_id.as_ref() {
                        Some(hid) => Some(hid.clone()),
                        None => {
                            let nid = pw_link.remote_node_id.read().await.clone();
                            nid.and_then(|n| {
                                pw_state
                                    .store
                                    .get_remote_hub_by_node_id(&n)
                                    .ok()
                                    .flatten()
                                    .map(|h| h.id)
                            })
                        }
                    };
                    if let Some(hid) = resolved_hid {
                        let mut rt = pw_state.federation.hub_runtime.write().await;
                        if let Some(entry) = rt.get_mut(&hid) {
                            entry.transport_kind = Some(kind.to_string());
                            if rtt_ms < 60_000 {
                                entry.latency_ms = Some(rtt_ms);
                            }
                        }
                    }
                    if changed {
                        pw_state.broadcast_ui(WsUiEvent::FederationUpdated);
                    }
                }
            });

            (
                TransportSender::Iroh {
                    send,
                    conn: iroh_conn,
                },
                in_rx,
                rh.abort_handle(),
                Some(pw.abort_handle()),
            )
        }
    };

    let mut last_inbound = tokio::time::Instant::now();
    conn.last_inbound_ms
        .store(now_unix_ms(), Ordering::Relaxed);
    let mut next_ping = tokio::time::Instant::now() + FED_WS_PING_INTERVAL;

    loop {
        let watchdog = last_inbound + FED_WS_PONG_TIMEOUT;
        tokio::select! {
            _ = conn.close_notify.notified() => {
                sender.close_gracefully().await;
                break;
            }
            _ = tokio::time::sleep_until(watchdog) => {
                sender.close_gracefully().await;
                break;
            }
            _ = tokio::time::sleep_until(next_ping) => {
                next_ping = tokio::time::Instant::now() + FED_WS_PING_INTERVAL;
                let ts = now_unix_ms();
                conn.last_ping_sent_ms.store(ts, Ordering::Relaxed);
                if !sender.send_frame(&FederationFrame::Ping { ts }).await {
                    break;
                }
            }
            outgoing = rx.recv() => {
                let Some(frame) = outgoing else { break };
                if !sender.send_frame(&frame).await {
                    break;
                }
            }
            incoming = inbound_rx.recv() => {
                match incoming {
                    Some(TransportInbound::Text(text)) => {
                        last_inbound = tokio::time::Instant::now();
                        conn.last_inbound_ms.store(now_unix_ms(), Ordering::Relaxed);
                        process_federation_frame(
                            &state,
                            &conn,
                            outbound_hub_id.as_deref(),
                            is_inbound_socket,
                            &text,
                        ).await;
                    }
                    Some(TransportInbound::Ping(payload)) => {
                        last_inbound = tokio::time::Instant::now();
                        conn.last_inbound_ms.store(now_unix_ms(), Ordering::Relaxed);
                        if !sender.send_ws_pong(payload).await {
                            break;
                        }
                    }
                    Some(TransportInbound::Pong) | Some(TransportInbound::Other) => {
                        last_inbound = tokio::time::Instant::now();
                        conn.last_inbound_ms.store(now_unix_ms(), Ordering::Relaxed);
                    }
                    Some(TransportInbound::Closed) | None => break,
                }
            }
        }
    }

    reader_handle.abort();
    if let Some(pw) = path_watcher_handle {
        pw.abort();
    }
    conn.fail_all_pending();
}
