//! Federation endpoint for the blind WSS relay. TLS authenticates the relay.
//! Noise authenticates the other hub using a different secret for each invite
//! or federation direction. Neither secret is sent in the WSS handshake.
use crate::{
    HubState,
    federation::{self, FederationLinkConn, FederationManager},
    federation_transport::{
        self, FederationFrameTransport, MAX_FED_FRAME_BYTES, MAX_PAIR_FRAME_BYTES,
    },
    relay::{self, DIAL, LISTEN, RECORD_MAX},
};
use anyhow::{Context, Result, bail, ensure};
use flock_core::{FlockError, InviteRedeemWireRequest, InviteRedeemWireResponse, relay_origin};
use futures_util::{
    SinkExt, StreamExt,
    stream::{SplitSink, SplitStream},
};
use rustls::pki_types::{CertificateDer, ServerName, pem::PemObject};
use std::{
    collections::HashMap,
    path::Path,
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::{net::TcpStream, sync::watch, time::timeout};
use tokio_rustls::{TlsConnector, client::TlsStream};
use tokio_tungstenite::{
    WebSocketStream, client_async_with_config,
    tungstenite::{Message, client::IntoClientRequest},
};

const CONNECT_TIMEOUT: Duration = Duration::from_secs(12);
const CHUNK: usize = RECORD_MAX - 16 - 1; // Noise authentication tag + encrypted continuation bit
type Socket = WebSocketStream<TlsStream<TcpStream>>;
type Session = Arc<Mutex<snow::TransportState>>;

pub struct Link {
    pub(crate) writer: Writer,
    pub(crate) reader: Reader,
}

pub(crate) struct Writer(SplitSink<Socket, Message>, Session);
pub(crate) struct Reader(SplitStream<Socket>, Session);

impl Writer {
    pub async fn send(&mut self, data: &[u8]) -> Result<()> {
        ensure!(
            !data.is_empty() && data.len() <= MAX_FED_FRAME_BYTES,
            "invalid relay payload size"
        );
        let mut chunks = data.chunks(CHUNK).peekable();
        while let Some(chunk) = chunks.next() {
            let mut plain = Vec::with_capacity(chunk.len() + 1);
            plain.push(u8::from(chunks.peek().is_some()));
            plain.extend_from_slice(chunk);
            let mut ciphertext = vec![0; plain.len() + 16];
            self.1
                .lock()
                .unwrap()
                .write_message(&plain, &mut ciphertext)?;
            self.0.send(Message::binary(ciphertext)).await?;
        }
        Ok(())
    }

    pub async fn close(&mut self) {
        let _ = self.0.close().await;
    }
}

impl Reader {
    pub async fn receive(&mut self, limit: usize) -> Result<Vec<u8>> {
        let mut frame = Vec::new();
        loop {
            let record = binary(&mut self.0).await?;
            let mut plain = vec![0; record.len()];
            let n = self.1.lock().unwrap().read_message(&record, &mut plain)?;
            ensure!(
                n > 1 && frame.len() + n - 1 <= limit,
                "invalid relay frame size"
            );
            frame.extend_from_slice(&plain[1..n]);
            match plain[0] {
                0 => return Ok(frame),
                1 if n == CHUNK + 1 && frame.len() < limit => (),
                _ => bail!("invalid relay fragment"),
            }
        }
    }
}

async fn binary(
    stream: &mut (
             impl futures_util::Stream<Item = tokio_tungstenite::tungstenite::Result<Message>> + Unpin
         ),
) -> Result<Vec<u8>> {
    loop {
        match timeout(relay::IDLE, stream.next()).await? {
            Some(Ok(Message::Binary(data))) => return Ok(data.to_vec()),
            // Tungstenite automatically responds to pings on the next read.
            Some(Ok(Message::Ping(_) | Message::Pong(_))) => (),
            _ => bail!("relay closed"),
        }
    }
}

fn tls_config(config_path: &Path) -> Result<Arc<rustls::ClientConfig>> {
    let path = config_path.with_file_name("relay-ca.pem");
    if !path.try_exists()? {
        return Ok(federation::shared_tls_config());
    }
    // Private roots apply only to this relay. Keep hostname and validity checks.
    let mut roots = rustls::RootCertStore::empty();
    for cert in CertificateDer::pem_file_iter(path)? {
        roots.add(cert?)?;
    }
    ensure!(!roots.is_empty(), "empty relay-ca.pem");
    Ok(Arc::new(
        rustls::ClientConfig::builder()
            .with_root_certificates(roots)
            .with_no_client_auth(),
    ))
}

pub(crate) fn validate_config(config_path: &Path, raw: &str) -> flock_core::Result<String> {
    let origin = relay_origin(raw).ok_or_else(|| {
        FlockError::InvalidRequest("relay_url must be a bare wss://host[:port] origin".into())
    })?;
    relay::access_token(&config_path.with_file_name("relay.token"))
        .and_then(|_| tls_config(config_path))
        .map_err(|e| FlockError::InvalidRequest(e.to_string()))?;
    Ok(origin)
}

pub(crate) fn valid_secret(secret: &str, invite: bool) -> bool {
    let prefix = if invite { "flk_inv_" } else { "flk_fed_" };
    secret
        .strip_prefix(prefix)
        .is_some_and(|body| body.len() == 64 && body.bytes().all(|b| b.is_ascii_hexdigit()))
}

async fn register(
    manager: &FederationManager,
    origin: &str,
    role: u8,
    route: &[u8; 32],
) -> Result<Socket> {
    // Only an administrator-configured origin may receive the access token.
    // Never follow an invite, callback URL, or redirect to a different relay.
    let cfg = manager.config_snapshot().await;
    ensure!(
        cfg.enabled
            && cfg.relay_url.as_deref() == Some(origin)
            && relay_origin(origin).as_deref() == Some(origin),
        "relay disabled or origin mismatch"
    );
    let url = url::Url::parse(origin)?;
    let host = url
        .host_str()
        .context("no relay host")?
        .trim_matches(['[', ']']);
    let token = relay::access_token(&manager.config_path.with_file_name("relay.token"))?;
    let connector = TlsConnector::from(tls_config(&manager.config_path)?);
    let tcp = TcpStream::connect((host, url.port().unwrap_or(443))).await?;
    tcp.set_nodelay(true)?;
    let tls = connector
        .connect(ServerName::try_from(host.to_owned())?, tcp)
        .await?;
    let mut req = format!("{origin}{}", relay::PATH).into_client_request()?;
    req.headers_mut()
        .insert("authorization", format!("Bearer {token}").parse()?);
    let (mut socket, _) = client_async_with_config(req, tls, Some(relay::ws_config())).await?;
    let mut record = vec![role];
    record.extend_from_slice(route);
    socket.send(Message::binary(record)).await?;
    Ok(socket)
}

async fn handshake(mut socket: Socket, secret: &str, role: u8) -> Result<Link> {
    let key = blake3::derive_key("flock relay v1 Noise PSK", secret.as_bytes());
    let builder = snow::Builder::new("Noise_NNpsk0_25519_ChaChaPoly_SHA256".parse()?)
        .prologue(b"flock relay v1")?
        .psk(0, &key)?;
    let mut noise = if role == DIAL {
        builder.build_initiator()?
    } else {
        builder.build_responder()?
    };
    let mut buf = [0; 128];
    while !noise.is_handshake_finished() {
        if noise.is_my_turn() {
            let n = noise.write_message(&[], &mut buf)?;
            socket.send(Message::binary(buf[..n].to_vec())).await?;
        } else {
            let record = binary(&mut socket).await?;
            ensure!(
                record.len() <= buf.len() && noise.read_message(&record, &mut buf)? == 0,
                "invalid Noise handshake"
            );
        }
    }
    let session = Arc::new(Mutex::new(noise.into_transport_mode()?));
    let (tx, rx) = socket.split();
    let mut link = Link {
        writer: Writer(tx, session.clone()),
        reader: Reader(rx, session),
    };
    // Confirm fresh transport keys before replacing any live inbound connection.
    if role == DIAL {
        link.writer.send(b"open").await?;
        ensure!(
            link.reader.receive(2).await? == b"ok",
            "relay peer rejected"
        );
    } else {
        ensure!(
            link.reader.receive(4).await? == b"open",
            "missing key confirmation"
        );
        link.writer.send(b"ok").await?;
    }
    Ok(link)
}

async fn open(manager: &FederationManager, origin: &str, secret: &str, role: u8) -> Result<Link> {
    let route = blake3::derive_key("flock relay v1 rendezvous", secret.as_bytes());
    let mut socket = timeout(CONNECT_TIMEOUT, register(manager, origin, role, &route)).await??;
    ensure!(
        binary(&mut socket).await? == relay::READY,
        "bad relay response"
    );
    timeout(CONNECT_TIMEOUT, handshake(socket, secret, role)).await?
}

fn relay_failure(error: anyhow::Error) -> FlockError {
    use tokio_tungstenite::tungstenite::Error as WsError;
    if let Some(WsError::Http(response)) = error.downcast_ref::<WsError>()
        && matches!(response.status().as_u16(), 401 | 403)
    {
        return FlockError::PermissionDenied("relay access denied".into());
    }
    if error.is::<tokio::time::error::Elapsed>() {
        return FlockError::Internal("relay operation timed out".into());
    }
    // Errors may contain request headers or a response body. Report only the stage.
    FlockError::Internal("relay transport or protocol failed".into())
}

pub(crate) async fn dial(
    manager: &FederationManager,
    origin: &str,
    token: &str,
) -> flock_core::Result<(String, FederationFrameTransport)> {
    if !valid_secret(token, false) {
        return Err(FlockError::InvalidRequest(
            "relay requires a generated federation token".into(),
        ));
    }
    let link = timeout(CONNECT_TIMEOUT, open(manager, origin, token, DIAL))
        .await
        .map_err(|_| FlockError::Internal("relay connection timed out".into()))?
        .map_err(relay_failure)?;
    Ok((origin.to_owned(), FederationFrameTransport::Relay(link)))
}

pub(crate) async fn redeem(
    manager: &FederationManager,
    origin: &str,
    request: &InviteRedeemWireRequest,
) -> flock_core::Result<InviteRedeemWireResponse> {
    if !valid_secret(&request.secret, true) {
        return Err(FlockError::InvalidRequest(
            "invalid relay invite format".into(),
        ));
    }
    let attempt = async {
        let mut link = open(manager, origin, &request.secret, DIAL).await?;
        let data = serde_json::to_vec(request)?;
        ensure!(data.len() <= MAX_PAIR_FRAME_BYTES, "invite too large");
        link.writer.send(&data).await?;
        let data = link.reader.receive(MAX_PAIR_FRAME_BYTES).await?;
        let response: InviteRedeemWireResponse = serde_json::from_slice(&data)?;
        ensure!(valid_secret(&response.issued_token, false), "invalid token");
        Ok::<_, anyhow::Error>(response)
    };
    timeout(CONNECT_TIMEOUT, attempt)
        .await
        .map_err(|_| FlockError::Internal("relay invite timed out".into()))?
        .map_err(relay_failure)
}

#[derive(Default)]
pub(crate) struct Listeners {
    // Dropping the sender cancels both pending and established registrations.
    workers: HashMap<(String, String), watch::Sender<()>>,
}

impl Listeners {
    pub async fn reconcile(&mut self, state: &Arc<HubState>) -> Option<String> {
        let cfg = state.federation.config_snapshot().await;
        let Some(origin) = cfg
            .relay_url
            .filter(|url| cfg.enabled && relay_origin(url).is_some())
        else {
            self.workers.clear();
            return None;
        };
        let mut desired = HashMap::new();
        for token in cfg.inbound_tokens {
            if token
                .remote_node_id
                .as_deref()
                .is_some_and(|id| !id.trim().is_empty())
                && valid_secret(&token.token, false)
            {
                desired.insert((origin.clone(), token.id), (token.token, None));
            }
        }
        for (id, secret, expires_at) in state.federation.relay_invites().await {
            desired.insert((origin.clone(), id), (secret, Some(expires_at)));
        }
        self.workers
            .retain(|key, cancel| desired.contains_key(key) && !cancel.is_closed());
        for (key, (secret, expires_at)) in desired {
            self.workers.entry(key).or_insert_with_key(|(origin, _)| {
                let (tx, rx) = watch::channel(());
                tokio::spawn(listen(
                    state.clone(),
                    origin.clone(),
                    secret,
                    expires_at,
                    rx,
                ));
                tx
            });
        }
        Some(origin)
    }
}

async fn listen(
    state: Arc<HubState>,
    origin: String,
    secret: String,
    expires_at: Option<i64>,
    mut cancel: watch::Receiver<()>,
) {
    let expiry = async {
        if let Some(ts) = expires_at {
            let ms = ts.saturating_sub(flock_core::now_unix_ms()).max(0);
            tokio::time::sleep(Duration::from_millis(ms as u64)).await;
        } else {
            std::future::pending::<()>().await;
        }
    };
    tokio::pin!(expiry);
    let mut delay = 1;
    loop {
        let attempt = tokio::select! {
            biased;
            _ = cancel.changed() => return,
            _ = &mut expiry => return,
            result = open(&state.federation, &origin, &secret, LISTEN) => result,
        };
        if let Ok(link) = attempt {
            delay = 1;
            if expires_at.is_some() {
                // Redemption consumes the invite and cancels its registration.
                // Finish the authenticated response even if that happens mid-write.
                let _ = timeout(CONNECT_TIMEOUT, serve_invite(&state, &secret, link)).await;
            } else {
                serve_link(&state, &origin, &secret, link, &mut cancel).await;
            }
        } else {
            delay = (delay * 2).min(30);
        }
        tokio::select! {
            _ = cancel.changed() => return,
            _ = &mut expiry => return,
            _ = tokio::time::sleep(Duration::from_secs(delay)) => (),
        }
    }
}

async fn serve_invite(state: &Arc<HubState>, secret: &str, mut link: Link) -> Result<()> {
    let data = link.reader.receive(MAX_PAIR_FRAME_BYTES).await?;
    let request: InviteRedeemWireRequest = serde_json::from_slice(&data)?;
    ensure!(
        crate::auth::constant_time_eq(&request.secret, secret)
            && valid_secret(&request.callback_token, false),
        "invalid invite"
    );
    let response = state
        .federation
        .handle_incoming_invite_redeem(state, request, None)
        .await?;
    let data = serde_json::to_vec(&response)?;
    ensure!(
        data.len() <= MAX_PAIR_FRAME_BYTES,
        "oversize invite response"
    );
    link.writer.send(&data).await?;
    link.writer.close().await;
    Ok(())
}

async fn serve_link(
    state: &Arc<HubState>,
    origin: &str,
    token: &str,
    link: Link,
    cancel: &mut watch::Receiver<()>,
) {
    let manager = &state.federation;
    let Ok(caller) = manager.verify_inbound_federation_token(token).await else {
        return;
    };
    let Some(node_id) = caller.remote_node_id else {
        return;
    };
    let (mut raw, rx) = FederationLinkConn::new(
        Some(origin.to_owned()),
        Some(caller.token_id),
        Some(node_id.clone()),
    );
    raw.scopes = Some(caller.scopes);
    let conn = Arc::new(raw);
    *conn.remote_node_id.write().await = Some(node_id.clone());
    let old = manager
        .inbound_conns
        .write()
        .await
        .insert(node_id, conn.clone());
    if let Some(old) = old {
        old.fail_all_pending();
        old.close_notify.notify_one();
    }
    // Close a race with revocation between authentication and registration.
    if manager.verify_inbound_federation_token(token).await.is_ok() {
        tokio::select! {
            _ = cancel.changed() => (),
            _ = federation_transport::drive_federation_link(
                state.clone(), conn.clone(), rx, None, true, FederationFrameTransport::Relay(link),
            ) => (),
        }
    }
    federation::cleanup_inbound_conn(state, &conn).await;
}

#[cfg(test)]
#[tokio::test]
async fn iroh_relay_audit_relay_transport_timeout_and_denial() {
    let closed = std::io::Error::from(std::io::ErrorKind::UnexpectedEof);
    assert!(matches!(
        relay_failure(closed.into()),
        FlockError::Internal(_)
    ));
    let elapsed = timeout(Duration::ZERO, std::future::pending::<()>())
        .await
        .unwrap_err();
    assert!(
        matches!(relay_failure(elapsed.into()), FlockError::Internal(msg) if msg.contains("timed out"))
    );
    let forbidden = tokio_tungstenite::tungstenite::http::Response::builder()
        .status(403)
        .body(None)
        .unwrap();
    let denied = tokio_tungstenite::tungstenite::Error::Http(forbidden);
    assert!(matches!(
        relay_failure(denied.into()),
        FlockError::PermissionDenied(_)
    ));
}

#[cfg(test)]
mod tests;
