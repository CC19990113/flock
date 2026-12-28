use crate::federation::{
    build_local_peer_descriptors, process_federation_frame, FederationLinkConn, MaybeTlsStream,
    FED_WS_PING_INTERVAL, FED_WS_PONG_TIMEOUT,
};
use crate::state::HubState;
use axum::extract::ws::{Message as AxumWsMessage, WebSocket};
use flock_core::{now_unix_ms, FederationFrame, FlockError, Result};
use futures_util::{SinkExt, StreamExt};
use serde::{de::DeserializeOwned, Serialize};
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::tcp::OwnedWriteHalf;
use tokio::net::TcpStream;
use tokio::sync::mpsc;
use tokio_tungstenite::tungstenite::protocol::Message as TungsteniteMessage;
use tokio_tungstenite::WebSocketStream;

/// Maximum serialized federation frame size over Iroh or the encrypted WSS relay (16 MiB).
pub const MAX_FED_FRAME_BYTES: usize = 16 * 1024 * 1024;

/// Maximum serialized pairing envelope size over Iroh or the encrypted WSS relay (64 KiB).
pub const MAX_PAIR_FRAME_BYTES: usize = 64 * 1024;

/// Maximum time any single frame write on a federation link may block before the link is torn down.
/// Prevents a stalled/half-open TCP or QUIC writer from freezing `drive_federation_link`'s watchdog.
pub const FED_LINK_WRITE_TIMEOUT: Duration = Duration::from_secs(10);

const FED_LINK_CLOSE_TIMEOUT: Duration = Duration::from_secs(2);

/// Writes a length-prefixed JSON payload (`u32` big-endian length + UTF-8 JSON bytes).
pub async fn write_length_prefixed_json<W, T>(
    writer: &mut W,
    value: &T,
    max_bytes: usize,
) -> Result<()>
where
    W: AsyncWrite + Unpin,
    T: Serialize,
{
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
    writer
        .write_all(&len_be)
        .await
        .map_err(|e| FlockError::Internal(format!("iroh write frame header failed: {e}")))?;
    writer
        .write_all(&bytes)
        .await
        .map_err(|e| FlockError::Internal(format!("iroh write frame payload failed: {e}")))?;
    writer
        .flush()
        .await
        .map_err(|e| FlockError::Internal(format!("iroh flush frame failed: {e}")))?;
    Ok(())
}

/// Reads a single length-prefixed JSON payload. Returns `Ok(None)` on clean EOF before any
/// header bytes are read.
pub async fn read_length_prefixed_json<R, T>(
    reader: &mut R,
    max_bytes: usize,
) -> Result<Option<T>>
where
    R: AsyncRead + Unpin,
    T: DeserializeOwned,
{
    let mut len_buf = [0u8; 4];
    let mut filled = 0usize;
    while filled < 4 {
        let n = reader
            .read(&mut len_buf[filled..])
            .await
            .map_err(|e| FlockError::Internal(format!("iroh read frame header failed: {e}")))?;
        if n == 0 {
            if filled == 0 {
                return Ok(None);
            }
            return Err(FlockError::Internal(
                "iroh stream closed mid-frame header".to_string(),
            ));
        }
        filled += n;
    }
    let len = u32::from_be_bytes(len_buf) as usize;
    if len == 0 || len > max_bytes {
        return Err(FlockError::InvalidRequest(format!(
            "invalid iroh frame length {len} (max {max_bytes})"
        )));
    }
    let mut payload = vec![0u8; len];
    reader
        .read_exact(&mut payload)
        .await
        .map_err(|e| FlockError::Internal(format!("iroh read frame payload failed: {e}")))?;
    let val = serde_json::from_slice::<T>(&payload)
        .map_err(|e| FlockError::InvalidRequest(format!("invalid iroh JSON frame: {e}")))?;
    Ok(Some(val))
}

/// Unified frame-level transport backing a [`FederationLinkConn`].
pub enum FederationFrameTransport {
    InboundWs(WebSocket),
    Relay(crate::federation_relay::Link),
    OutboundWs(WebSocketStream<MaybeTlsStream>),
    IrohBridge {
        stream: TcpStream,
        bridge_conn_id: String,
        initial_kind: String,
        initial_rtt: Option<u64>,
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
    Relay(crate::federation_relay::Writer),
    InboundWs(futures_util::stream::SplitSink<WebSocket, AxumWsMessage>),
    OutboundWs(futures_util::stream::SplitSink<WebSocketStream<MaybeTlsStream>, TungsteniteMessage>),
    IrohBridge(OwnedWriteHalf),
}

async fn send_ws_frame<M>(
    tx: &mut (impl futures_util::Sink<M> + Unpin),
    frame: &impl Serialize,
    message: impl FnOnce(String) -> M,
) -> bool {
    match serde_json::to_string(frame) {
        Ok(text) => tx.send(message(text)).await.is_ok(),
        Err(_) => false,
    }
}

impl TransportSender {
    async fn send_frame(&mut self, frame: &FederationFrame) -> bool {
        let fut = async {
            match self {
                Self::InboundWs(tx) => {
                    send_ws_frame(tx, frame, |text| AxumWsMessage::Text(text.into())).await
                }
                Self::OutboundWs(tx) => {
                    send_ws_frame(tx, frame, |text| TungsteniteMessage::Text(text.into())).await
                }
                Self::Relay(writer) => match serde_json::to_vec(frame) {
                    Ok(data) => writer.send(&data).await.is_ok(),
                    Err(_) => false,
                },
                Self::IrohBridge(writer) => {
                    write_length_prefixed_json(writer, frame, MAX_FED_FRAME_BYTES)
                        .await
                        .is_ok()
                }
            }
        };
        tokio::time::timeout(FED_LINK_WRITE_TIMEOUT, fut)
            .await
            .unwrap_or(false)
    }

    async fn send_ws_pong(&mut self, payload: Vec<u8>) -> bool {
        let fut = async {
            match self {
                Self::InboundWs(tx) => tx.send(AxumWsMessage::Pong(payload.into())).await.is_ok(),
                Self::OutboundWs(tx) => tx
                    .send(TungsteniteMessage::Pong(payload.into()))
                    .await
                    .is_ok(),
                Self::IrohBridge(_) | Self::Relay(_) => true,
            }
        };
        tokio::time::timeout(FED_LINK_CLOSE_TIMEOUT, fut)
            .await
            .unwrap_or(false)
    }

    async fn close_gracefully(&mut self) {
        let fut = async {
            match self {
                Self::InboundWs(tx) => {
                    let _ = tx.send(AxumWsMessage::Close(None)).await;
                }
                Self::OutboundWs(tx) => {
                    let _ = tx.send(TungsteniteMessage::Close(None)).await;
                }
                Self::Relay(writer) => writer.close().await,
                Self::IrohBridge(writer) => {
                    let _ = writer.shutdown().await;
                }
            }
        };
        let _ = tokio::time::timeout(FED_LINK_CLOSE_TIMEOUT, fut).await;
    }
}

// A cancelled link driver never reaches the normal loop epilogue.
struct ActiveBridge<'a> {
    gateway: &'a crate::federation_iroh::IrohGateway,
    id: String,
    conn: &'a Arc<FederationLinkConn>,
}

impl<'a> ActiveBridge<'a> {
    fn register(
        gateway: &'a crate::federation_iroh::IrohGateway,
        id: String,
        conn: &'a Arc<FederationLinkConn>,
        outbound_hub_id: Option<String>,
    ) -> Self {
        gateway.register_active_link(id.clone(), Arc::clone(conn), outbound_hub_id);
        Self { gateway, id, conn }
    }
}

impl Drop for ActiveBridge<'_> {
    fn drop(&mut self) {
        self.gateway.unregister_active_link(&self.id, self.conn);
    }
}

/// Shared event loop for direct WebSockets, the encrypted WSS relay and Iroh.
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

    let _bridge;

    let (mut sender, mut inbound_rx, reader_handle) = match transport {
        FederationFrameTransport::Relay(link) => {
            conn.set_transport_kind("wss-relay").await;
            let mut reader = link.reader;
            let (in_tx, in_rx) = mpsc::channel(2);
            let rh = tokio::spawn(async move {
                while let Ok(data) = reader.receive(MAX_FED_FRAME_BYTES).await {
                    let Ok(text) = String::from_utf8(data) else { break };
                    if in_tx.send(TransportInbound::Text(text)).await.is_err() {
                        break;
                    }
                }
            });
            (TransportSender::Relay(link.writer), in_rx, rh.abort_handle())
        }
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
            (TransportSender::InboundWs(ws_tx), in_rx, rh.abort_handle())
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
            (TransportSender::OutboundWs(ws_tx), in_rx, rh.abort_handle())
        }
        FederationFrameTransport::IrohBridge {
            stream,
            bridge_conn_id,
            initial_kind,
            initial_rtt,
        } => {
            conn.set_transport_kind(&initial_kind).await;
            if let Some(rtt) = initial_rtt {
                conn.latency_ms.store(rtt, Ordering::Relaxed);
            }
            if let Some(ref hid) = outbound_hub_id {
                let mut rt = state.federation.hub_runtime.write().await;
                if let Some(entry) = rt.get_mut(hid) {
                    entry.transport_kind = Some(initial_kind.clone());
                    if initial_rtt.is_some() {
                        entry.latency_ms = initial_rtt;
                    }
                }
            }
            _bridge = ActiveBridge::register(
                &state.federation.iroh,
                bridge_conn_id,
                &conn,
                outbound_hub_id.clone(),
            );

            let (mut read_half, write_half) = stream.into_split();
            let (in_tx, in_rx) = mpsc::channel::<TransportInbound>(128);
            let rh = tokio::spawn(async move {
                loop {
                    match read_length_prefixed_json::<_, serde_json::Value>(
                        &mut read_half,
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
            (
                TransportSender::IrohBridge(write_half),
                in_rx,
                rh.abort_handle(),
            )
        }
    };

    // Supervisor cancellation must also drop the read half, otherwise the
    // relay registration (or direct socket) can survive a disabled hub.
    struct AbortReader(tokio::task::AbortHandle);
    impl Drop for AbortReader {
        fn drop(&mut self) {
            self.0.abort();
        }
    }
    let _reader = AbortReader(reader_handle);
    // The link may already be visible to RPC callers while Hello is being
    // built. Write it first, even if the outbound queue already contains RPCs.
    if !conn.disconnected.load(Ordering::Acquire) && !sender.send_frame(&hello).await {
        conn.fail_all_pending();
    }
    let mut last_inbound = tokio::time::Instant::now();
    conn.last_inbound_ms
        .store(now_unix_ms(), Ordering::Relaxed);
    let mut next_ping = tokio::time::Instant::now() + FED_WS_PING_INTERVAL;

    loop {
        if conn.disconnected.load(Ordering::Acquire) {
            sender.close_gracefully().await;
            break;
        }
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

    conn.fail_all_pending();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn iroh_relay_audit_ws_serialization_error_is_failure() {
        let mut tx = futures_util::sink::drain::<String>();
        let invalid = std::collections::BTreeMap::from([((1, 2), ())]);
        assert!(!send_ws_frame(&mut tx, &invalid, |text| text).await);
        assert!(send_ws_frame(&mut tx, &(), |text| text).await);
    }

    #[test]
    fn iroh_relay_audit_bridge_drop_only_removes_its_own_link() {
        let gateway = crate::federation_iroh::IrohGateway::new(std::path::Path::new(""));
        let old = Arc::new(FederationLinkConn::new(None, None, None).0);
        let new = Arc::new(FederationLinkConn::new(None, None, None).0);
        let first = ActiveBridge::register(&gateway, "bridge".into(), &old, None);
        assert_eq!(Arc::strong_count(&old), 2);
        let second = ActiveBridge::register(&gateway, "bridge".into(), &new, None);
        drop(first);
        assert_eq!(Arc::strong_count(&old), 1);
        assert_eq!(Arc::strong_count(&new), 2);
        drop(second);
        assert_eq!(Arc::strong_count(&new), 1);
    }
}
