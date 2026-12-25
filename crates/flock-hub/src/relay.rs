//! Standalone WSS rendezvous. This service has no HubState, database, federation
//! credentials or Noise keys. Only the first binary record is routing metadata.
use anyhow::{Context, Result, bail, ensure};
use futures_util::{SinkExt, StreamExt};
use rustls_pki_types::{CertificateDer, PrivateKeyDer, pem::PemObject};
use std::collections::HashMap;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{OwnedSemaphorePermit, Semaphore, oneshot};
use tokio::time::{Instant, timeout};
use tokio_rustls::{TlsAcceptor, server::TlsStream};
use tokio_tungstenite::{
    WebSocketStream, accept_hdr_async_with_config,
    tungstenite::{
        Message,
        handshake::server::{ErrorResponse, Request, Response},
        protocol::WebSocketConfig,
    },
};

pub(crate) const PATH: &str = "/v1/relay";
pub(crate) const LISTEN: u8 = 0;
pub(crate) const DIAL: u8 = 1;
pub(crate) const READY: &[u8] = b"\x01";
pub(crate) const RECORD_MAX: usize = 65_535;
pub(crate) const IDLE: Duration = Duration::from_secs(45);
const IO_TIMEOUT: Duration = Duration::from_secs(10);
const MAX_CONNECTIONS: usize = 512;

pub(crate) fn ws_config() -> WebSocketConfig {
    WebSocketConfig::default()
        .read_buffer_size(8192)
        .write_buffer_size(8192)
        .max_write_buffer_size(2 * RECORD_MAX)
        .max_frame_size(Some(RECORD_MAX))
        .max_message_size(Some(RECORD_MAX))
}

pub(crate) fn access_token(path: &Path) -> Result<String> {
    let raw = std::fs::read_to_string(path)
        .with_context(|| format!("cannot read relay access token file {}", path.display()))?;
    let token = raw.trim();
    ensure!(
        token.len() == 64 && token.bytes().all(|b| b.is_ascii_hexdigit()),
        "relay access token must be 64 hex digits (openssl rand -hex 32)"
    );
    Ok(token.to_owned())
}

type Socket = WebSocketStream<TlsStream<TcpStream>>;
struct Peer {
    socket: Socket,
    _permit: OwnedSemaphorePermit,
}

type Route = [u8; 32];
struct Slot {
    role: u8,
    // None reserves both ends of a live pair until forwarding finishes.
    partner: Option<oneshot::Sender<Peer>>,
}
type Rooms = Arc<Mutex<HashMap<Route, Slot>>>;

struct Registration(Rooms, Route);
impl Drop for Registration {
    fn drop(&mut self) {
        self.0.lock().unwrap().remove(&self.1);
    }
}

/// Serve only the relay protocol. The TLS key and relay access token are
/// independent of the federation credentials used inside the encrypted link.
pub async fn serve(
    listener: TcpListener,
    cert: &Path,
    key: &Path,
    token_file: &Path,
) -> Result<()> {
    let certs = CertificateDer::pem_file_iter(cert)?.collect::<Result<Vec<_>, _>>()?;
    let key = PrivateKeyDer::from_pem_file(key)?;
    let config = rustls::ServerConfig::builder()
        .with_no_client_auth()
        .with_single_cert(certs, key)?;
    let tls = TlsAcceptor::from(Arc::new(config));
    let bearer = Arc::new(format!("Bearer {}", access_token(token_file)?));
    let rooms = Rooms::default();
    let capacity = Arc::new(Semaphore::new(MAX_CONNECTIONS));
    eprintln!(
        "Flock WSS relay listening on {}{PATH}",
        listener.local_addr()?
    );
    loop {
        let (tcp, _) = match listener.accept().await {
            Ok(conn) => conn,
            Err(_) => {
                // Transient OS accept errors (e.g. EMFILE/ECONNABORTED) must not
                // tear down all active federated links served by this relay.
                tokio::time::sleep(Duration::from_millis(50)).await;
                continue;
            }
        };
        let Ok(permit) = capacity.clone().try_acquire_owned() else {
            continue;
        };
        let (tls, bearer, rooms) = (tls.clone(), bearer.clone(), rooms.clone());
        tokio::spawn(async move {
            // Never log handshake headers, routing IDs, frame data or peer errors.
            if let Ok(Ok((socket, role, id))) = timeout(IO_TIMEOUT, accept(tcp, tls, bearer)).await
            {
                let peer = Peer {
                    socket,
                    _permit: permit,
                };
                let _ = rendezvous(rooms, id, role, peer).await;
            }
        });
    }
}

async fn accept(
    tcp: TcpStream,
    tls: TlsAcceptor,
    bearer: Arc<String>,
) -> Result<(Socket, u8, Route)> {
    tcp.set_nodelay(true)?;
    let stream = tls.accept(tcp).await?;
    let check = |req: &Request, res: Response| {
        let auth = req
            .headers()
            .get("authorization")
            .and_then(|v| v.to_str().ok());
        if req.uri() != PATH
            || req.headers().contains_key("origin")
            || !auth.is_some_and(|v| crate::auth::constant_time_eq(v, &bearer))
        {
            let mut denied = ErrorResponse::new(None);
            *denied.status_mut() = axum::http::StatusCode::FORBIDDEN;
            return Err(denied);
        }
        Ok(res)
    };
    let mut socket = accept_hdr_async_with_config(stream, check, Some(ws_config())).await?;
    let Some(Ok(Message::Binary(data))) = socket.next().await else {
        bail!("missing registration")
    };
    ensure!(
        data.len() == 33 && matches!(data[0], LISTEN | DIAL),
        "bad registration"
    );
    Ok((socket, data[0], data[1..].try_into()?))
}

async fn rendezvous(rooms: Rooms, id: Route, role: u8, mut peer: Peer) -> Result<()> {
    let mut partner = {
        let mut map = rooms.lock().unwrap();
        if let Some(slot) = map.get_mut(&id) {
            ensure!(role != slot.role, "duplicate role");
            let sender = slot.partner.take().context("route in use")?;
            let _ = sender.send(peer);
            return Ok(());
        }
        let (tx, rx) = oneshot::channel();
        map.insert(
            id,
            Slot {
                role,
                partner: Some(tx),
            },
        );
        rx
    };
    let _registration = Registration(rooms, id);
    let mut last_seen = Instant::now();
    let mut ping = tokio::time::interval(Duration::from_secs(15));
    let mut other = loop {
        tokio::select! {
            result = &mut partner => break result?,
            _ = tokio::time::sleep_until(last_seen + IDLE) => return Ok(()),
            _ = ping.tick() => {
                timeout(IO_TIMEOUT, peer.socket.send(Message::Ping(Default::default()))).await??;
            }
            msg = peer.socket.next() => match msg {
                Some(Ok(Message::Pong(_))) => last_seen = Instant::now(),
                _ => return Ok(()),
            }
        }
    };
    let (a, b) = (&mut peer.socket, &mut other.socket);
    for ws in [&mut *a, &mut *b] {
        timeout(IO_TIMEOUT, ws.send(Message::binary(READY))).await??;
    }
    loop {
        // A single bounded write at a time provides backpressure in both directions.
        let (msg, dest) = tokio::select! {
            msg = a.next() => (msg, &mut *b),
            msg = b.next() => (msg, &mut *a),
            _ = tokio::time::sleep(IDLE) => break,
        };
        match msg {
            Some(Ok(Message::Binary(data))) if data.len() >= 16 => {
                timeout(IO_TIMEOUT, dest.send(Message::Binary(data))).await??;
            }
            Some(Ok(Message::Ping(_) | Message::Pong(_))) => {}
            _ => break,
        }
    }
    Ok(())
}
