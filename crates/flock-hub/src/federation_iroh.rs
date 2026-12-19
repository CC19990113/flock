use crate::federation::{cleanup_inbound_conn, FederationLinkConn};
use crate::federation_transport::{
    drive_federation_link, inspect_iroh_connection_path, read_length_prefixed_json,
    write_length_prefixed_json, FederationFrameTransport, MAX_FED_FRAME_BYTES,
    MAX_PAIR_FRAME_BYTES,
};
use crate::state::HubState;
use flock_core::{
    format_iroh_url, fs_util::atomic_write_bytes, is_iroh_url, normalize_federation_url,
    parse_iroh_url, FederationConfig, FederationFrame, FlockError, IrohPairEnvelope,
    IrohPairResponse, IrohRelayMode, PairRequestAck, PairRequestPayload, PairStatusPollResponse,
    Result, WsUiEvent,
};
use iroh::endpoint::{presets, QuicTransportConfig};
use iroh::{Endpoint, EndpointAddr, EndpointId, RelayMap, RelayMode, RelayUrl, SecretKey};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::{Mutex as TokioMutex, Notify, RwLock};
use uuid::Uuid;

/// ALPN for authenticated bidirectional Flock federation links over Iroh QUIC.
pub const ALPN_FEDERATION: &[u8] = b"flock/federation/1";

/// ALPN for 6-digit consent pairing requests & status polls over Iroh QUIC.
pub const ALPN_PAIRING: &[u8] = b"flock/pair/1";

const IROH_CONNECT_TIMEOUT: Duration = Duration::from_secs(12);
const IROH_HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(6);
const IROH_PAIR_TIMEOUT: Duration = Duration::from_secs(10);
const IROH_QUIC_KEEPALIVE: Duration = Duration::from_secs(10);
const IROH_QUIC_IDLE_TIMEOUT: Duration = Duration::from_secs(25);

#[derive(Debug, Clone, PartialEq, Eq)]
struct IrohEndpointFingerprint {
    relay_mode: IrohRelayMode,
    custom_relay_url: Option<String>,
}

#[derive(Debug, Clone, Default)]
pub struct IrohStatusSnapshot {
    pub endpoint_id: Option<String>,
    pub iroh_url: Option<String>,
    pub home_relay: Option<String>,
    pub online: bool,
    pub error: Option<String>,
}

struct ActiveIrohRuntime {
    endpoint: Endpoint,
    fingerprint: IrohEndpointFingerprint,
    accept_abort: tokio::task::AbortHandle,
}

/// Manages Flock's embedded `iroh` QUIC endpoint lifecycle, key persistence,
/// inbound ALPN dispatch, and outbound dialing.
pub struct IrohGateway {
    key_path: PathBuf,
    runtime: RwLock<Option<ActiveIrohRuntime>>,
    reconcile_lock: TokioMutex<()>,
    last_error: RwLock<Option<String>>,
    reconcile_notify: Arc<Notify>,
}

impl IrohGateway {
    pub fn new(config_path: &Path) -> Self {
        let key_path = config_path
            .parent()
            .unwrap_or_else(|| Path::new("."))
            .join("iroh.key");
        Self {
            key_path,
            runtime: RwLock::new(None),
            reconcile_lock: TokioMutex::new(()),
            last_error: RwLock::new(None),
            reconcile_notify: Arc::new(Notify::new()),
        }
    }

    pub fn notify_reconcile(&self) {
        self.reconcile_notify.notify_one();
    }

    pub fn reconcile_notifier(&self) -> Arc<Notify> {
        Arc::clone(&self.reconcile_notify)
    }

    /// Returns a snapshot of the local Iroh endpoint identity, shareable URI, and relay status.
    pub async fn status_snapshot(&self, cfg: &FederationConfig) -> IrohStatusSnapshot {
        let err = self.last_error.read().await.clone();
        let guard = self.runtime.read().await;
        if let Some(ref rt) = *guard {
            let eid = rt.endpoint.id().to_string();
            let home_relay = rt
                .endpoint
                .addr()
                .relay_urls()
                .next()
                .map(|u| u.to_string().trim_end_matches('/').to_string());
            let hint_relay = if cfg.iroh_relay_mode == IrohRelayMode::Custom {
                cfg.iroh_custom_relay_url.as_deref()
            } else {
                None
            };
            let iroh_url = format_iroh_url(&eid, hint_relay);
            return IrohStatusSnapshot {
                endpoint_id: Some(eid),
                iroh_url: Some(iroh_url),
                home_relay,
                online: true,
                error: err,
            };
        }
        drop(guard);

        // Even while stopped (e.g. federation disabled), if a key already exists on disk we can
        // expose the stable EndpointId without binding any network sockets.
        let cached_eid = read_existing_endpoint_id(&self.key_path);
        let hint_relay = if cfg.iroh_relay_mode == IrohRelayMode::Custom {
            cfg.iroh_custom_relay_url.as_deref()
        } else {
            None
        };
        let iroh_url = cached_eid
            .as_deref()
            .map(|id| format_iroh_url(id, hint_relay));
        IrohStatusSnapshot {
            endpoint_id: cached_eid,
            iroh_url,
            home_relay: None,
            online: false,
            error: err,
        }
    }

    /// Returns an `iroh://<EndpointId>?addr=<ip:port>` URL bound to local direct socket address(es).
    /// Useful for deterministic offline / LAN integration tests when relays are disabled.
    pub async fn local_direct_iroh_url(&self) -> Option<String> {
        let guard = self.runtime.read().await;
        let rt = guard.as_ref()?;
        let addr = rt.endpoint.addr();
        let eid = addr.id.to_string();
        let mut raw = format!("iroh://{eid}");
        let mut first = true;
        for ip in addr.ip_addrs() {
            raw.push(if first { '?' } else { '&' });
            first = false;
            raw.push_str(&format!("addr={ip}"));
        }
        Some(normalize_federation_url(&raw))
    }

    /// Reconciles the live `iroh::Endpoint` with current federation config and enabled remote hubs.
    ///
    /// Zero-Interference & Privacy: if federation is disabled (or `iroh_enabled` is false) AND
    /// there is no enabled remote hub using `iroh://`, the endpoint is closed cleanly with zero
    /// background network activity.
    pub async fn reconcile(&self, state: &Arc<HubState>) {
        let _guard = self.reconcile_lock.lock().await;
        let cfg = state.federation.config_snapshot().await;
        let has_enabled_iroh_hub = state
            .store
            .list_remote_hubs()
            .unwrap_or_default()
            .into_iter()
            .any(|h| {
                h.enabled
                    && (is_iroh_url(&h.url) || h.fallback_urls.iter().any(|u| is_iroh_url(u)))
            });

        let should_run = (cfg.enabled && cfg.iroh_enabled) || has_enabled_iroh_hub;
        if !should_run {
            self.shutdown_locked(state).await;
            *self.last_error.write().await = None;
            return;
        }

        let desired_fp = IrohEndpointFingerprint {
            relay_mode: cfg.iroh_relay_mode,
            custom_relay_url: cfg.iroh_custom_relay_url.clone(),
        };

        let already_matching = self
            .runtime
            .read()
            .await
            .as_ref()
            .is_some_and(|rt| rt.fingerprint == desired_fp);
        if already_matching {
            return;
        }

        self.shutdown_locked(state).await;
        match self.start_endpoint_locked(state, &desired_fp).await {
            Ok(()) => {
                *self.last_error.write().await = None;
                state.broadcast_ui(WsUiEvent::FederationUpdated);
            }
            Err(e) => {
                let msg = e.to_string();
                tracing::warn!("iroh gateway bind failed: {msg}");
                *self.last_error.write().await = Some(msg);
                state.broadcast_ui(WsUiEvent::FederationUpdated);
            }
        }
    }

    /// Ensures an `iroh::Endpoint` is active (used for one-shot outbound `iroh://` pairing/probe
    /// even if inbound `iroh_enabled` was toggled off).
    pub async fn ensure_endpoint(&self, state: &Arc<HubState>) -> Result<Endpoint> {
        if let Some(ep) = self
            .runtime
            .read()
            .await
            .as_ref()
            .map(|rt| rt.endpoint.clone())
        {
            return Ok(ep);
        }
        let _guard = self.reconcile_lock.lock().await;
        if let Some(ep) = self
            .runtime
            .read()
            .await
            .as_ref()
            .map(|rt| rt.endpoint.clone())
        {
            return Ok(ep);
        }
        let cfg = state.federation.config_snapshot().await;
        let fp = IrohEndpointFingerprint {
            relay_mode: cfg.iroh_relay_mode,
            custom_relay_url: cfg.iroh_custom_relay_url.clone(),
        };
        self.start_endpoint_locked(state, &fp).await?;
        *self.last_error.write().await = None;
        state.broadcast_ui(WsUiEvent::FederationUpdated);
        self.runtime
            .read()
            .await
            .as_ref()
            .map(|rt| rt.endpoint.clone())
            .ok_or_else(|| FlockError::Internal("iroh endpoint unavailable after start".to_string()))
    }

    async fn shutdown_locked(&self, state: &Arc<HubState>) {
        let prev = self.runtime.write().await.take();
        if let Some(rt) = prev {
            rt.accept_abort.abort();
            rt.endpoint.close().await;
            state.broadcast_ui(WsUiEvent::FederationUpdated);
        }
    }

    async fn start_endpoint_locked(
        &self,
        state: &Arc<HubState>,
        fp: &IrohEndpointFingerprint,
    ) -> Result<()> {
        let secret_key = load_or_create_secret_key(&self.key_path)?;
        let mut quic_builder =
            QuicTransportConfig::builder().keep_alive_interval(IROH_QUIC_KEEPALIVE);
        if let Ok(idle) = IROH_QUIC_IDLE_TIMEOUT.try_into() {
            quic_builder = quic_builder.max_idle_timeout(Some(idle));
        }
        let quic_cfg = quic_builder.build();

        let builder = match fp.relay_mode {
            IrohRelayMode::Default => Endpoint::builder(presets::N0)
                .relay_mode(RelayMode::Default),
            IrohRelayMode::Custom => {
                let raw = fp
                    .custom_relay_url
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| {
                        FlockError::InvalidRequest(
                            "iroh_relay_mode is 'custom' but iroh_custom_relay_url is empty"
                                .to_string(),
                        )
                    })?;
                let relay_url: RelayUrl = raw.parse().map_err(|e| {
                    FlockError::InvalidRequest(format!("invalid iroh_custom_relay_url '{raw}': {e}"))
                })?;
                Endpoint::builder(presets::N0)
                    .relay_mode(RelayMode::Custom(RelayMap::from_iter([relay_url])))
            }
            IrohRelayMode::Disabled => Endpoint::builder(presets::Minimal)
                .relay_mode(RelayMode::Disabled),
        };

        let endpoint = builder
            .secret_key(secret_key)
            .alpns(vec![ALPN_FEDERATION.to_vec(), ALPN_PAIRING.to_vec()])
            .transport_config(quic_cfg)
            .bind()
            .await
            .map_err(|e| FlockError::Internal(format!("bind iroh endpoint failed: {e}")))?;

        tracing::info!(
            endpoint_id = %endpoint.id(),
            relay_mode = %fp.relay_mode.as_str(),
            "iroh federation gateway bound"
        );

        let ep_accept = endpoint.clone();
        let st_accept = Arc::clone(state);
        let accept_task = tokio::spawn(async move {
            run_iroh_accept_loop(ep_accept, st_accept).await;
        });

        *self.runtime.write().await = Some(ActiveIrohRuntime {
            endpoint,
            fingerprint: fp.clone(),
            accept_abort: accept_task.abort_handle(),
        });
        Ok(())
    }

    /// Dials a remote `iroh://<EndpointId>[?relay=...&addr=...]` hub, performs the mandatory
    /// bearer-token first-frame authentication handshake, and returns a ready frame transport.
    pub async fn dial_federation_link(
        &self,
        state: &Arc<HubState>,
        raw_url: &str,
        auth_token: &str,
    ) -> Result<(String, FederationFrameTransport)> {
        let normalized = normalize_federation_url(raw_url);
        let addr = build_iroh_endpoint_addr(&normalized)?;
        let endpoint = self.ensure_endpoint(state).await?;

        let conn = tokio::time::timeout(
            IROH_CONNECT_TIMEOUT,
            endpoint.connect(addr, ALPN_FEDERATION),
        )
        .await
        .map_err(|_| FlockError::Internal(format!("iroh connect timeout to {normalized}")))?
        .map_err(|e| FlockError::Internal(format!("iroh connect to {normalized} failed: {e}")))?;

        let (mut send, mut recv) = tokio::time::timeout(IROH_HANDSHAKE_TIMEOUT, conn.open_bi())
            .await
            .map_err(|_| FlockError::Internal(format!("iroh open_bi timeout to {normalized}")))?
            .map_err(|e| FlockError::Internal(format!("iroh open_bi failed: {e}")))?;

        // QUIC bi-streams are lazy: dialer must write the first frame (`Auth`) before the remote
        // peer's `accept_bi()` resolves.
        tokio::time::timeout(
            IROH_HANDSHAKE_TIMEOUT,
            write_length_prefixed_json(
                &mut send,
                &FederationFrame::Auth {
                    token: auth_token.trim().to_string(),
                },
                MAX_FED_FRAME_BYTES,
            ),
        )
        .await
        .map_err(|_| FlockError::Internal("iroh auth write timeout".to_string()))??;

        let auth_resp: FederationFrame = tokio::time::timeout(
            IROH_HANDSHAKE_TIMEOUT,
            read_length_prefixed_json(&mut recv, MAX_FED_FRAME_BYTES),
        )
        .await
        .map_err(|_| FlockError::Internal("iroh auth response timeout".to_string()))??
        .ok_or_else(|| {
            FlockError::PermissionDenied("remote closed iroh stream before auth reply".to_string())
        })?;

        match auth_resp {
            FederationFrame::AuthResult { ok: true, .. } => Ok((
                normalized,
                FederationFrameTransport::IrohBi { send, recv, conn },
            )),
            FederationFrame::AuthResult {
                ok: false,
                error,
            } => {
                conn.close(1u32.into(), b"auth_rejected");
                Err(FlockError::PermissionDenied(
                    error.unwrap_or_else(|| "remote iroh node rejected auth token".to_string()),
                ))
            }
            _ => {
                conn.close(2u32.into(), b"protocol_error");
                Err(FlockError::Internal(
                    "unexpected first frame from remote iroh node".to_string(),
                ))
            }
        }
    }

    /// Performs a one-shot authenticated `info` + `get_peers` probe against an `iroh://` hub
    /// when no persistent link is currently active.
    pub async fn probe_over_iroh(
        &self,
        state: &Arc<HubState>,
        raw_url: &str,
        auth_token: &str,
    ) -> Result<(String, &'static str, Value, Value)> {
        let (conn_url, transport) = self
            .dial_federation_link(state, raw_url, auth_token)
            .await?;
        let FederationFrameTransport::IrohBi {
            mut send,
            mut recv,
            conn,
        } = transport
        else {
            unreachable!();
        };

        let (transport_kind, _) = inspect_iroh_connection_path(&conn);

        // Send Hello so peer records our node_id before answering RPCs.
        let cfg = state.federation.config_snapshot().await;
        let hello = FederationFrame::Hello {
            node_id: cfg.node_id.clone(),
            display_name: cfg.display_name.clone(),
            os: std::env::consts::OS.to_string(),
            version: env!("CARGO_PKG_VERSION").to_string(),
            callback_url: state.federation.preferred_callback_url(&cfg).await,
            local_peers: Vec::new(),
        };
        write_length_prefixed_json(&mut send, &hello, MAX_FED_FRAME_BYTES).await?;

        let info_val = iroh_oneshot_rpc(&mut send, &mut recv, "info", json!({})).await?;
        let peers_val = iroh_oneshot_rpc(&mut send, &mut recv, "get_peers", json!({})).await?;

        let _ = send.finish();
        conn.close(0u32.into(), b"probe_done");
        Ok((conn_url, transport_kind, info_val, peers_val))
    }

    /// Sends a 6-digit consent pairing request over `b"flock/pair/1"` to an `iroh://` peer.
    pub async fn pair_request_over_iroh(
        &self,
        state: &Arc<HubState>,
        target_url: &str,
        payload: PairRequestPayload,
    ) -> Result<PairRequestAck> {
        let resp = self
            .send_pair_envelope(state, target_url, IrohPairEnvelope::Request { payload })
            .await?;
        match resp {
            IrohPairResponse::Ack { ack } => Ok(ack),
            IrohPairResponse::Error { message } => Err(FlockError::PermissionDenied(message)),
            other => Err(FlockError::Internal(format!(
                "unexpected iroh pair response: {other:?}"
            ))),
        }
    }

    /// Polls pairing approval status over `b"flock/pair/1"` from an `iroh://` peer.
    pub async fn pair_poll_over_iroh(
        &self,
        state: &Arc<HubState>,
        target_url: &str,
        request_id: String,
        poll_secret: String,
    ) -> Result<PairStatusPollResponse> {
        let resp = self
            .send_pair_envelope(
                state,
                target_url,
                IrohPairEnvelope::Poll {
                    request_id,
                    poll_secret,
                },
            )
            .await?;
        match resp {
            IrohPairResponse::Status { status } => Ok(status),
            IrohPairResponse::Error { message } => Err(FlockError::NotFound(message)),
            other => Err(FlockError::Internal(format!(
                "unexpected iroh pair poll response: {other:?}"
            ))),
        }
    }

    async fn send_pair_envelope(
        &self,
        state: &Arc<HubState>,
        target_url: &str,
        envelope: IrohPairEnvelope,
    ) -> Result<IrohPairResponse> {
        let addr = build_iroh_endpoint_addr(target_url)?;
        let endpoint = self.ensure_endpoint(state).await?;
        let conn = tokio::time::timeout(IROH_PAIR_TIMEOUT, endpoint.connect(addr, ALPN_PAIRING))
            .await
            .map_err(|_| FlockError::Internal(format!("iroh pair connect timeout to {target_url}")))?
            .map_err(|e| {
                FlockError::Internal(format!("iroh pair connect to {target_url} failed: {e}"))
            })?;
        let (mut send, mut recv) = tokio::time::timeout(IROH_HANDSHAKE_TIMEOUT, conn.open_bi())
            .await
            .map_err(|_| FlockError::Internal("iroh pair open_bi timeout".to_string()))?
            .map_err(|e| FlockError::Internal(format!("iroh pair open_bi failed: {e}")))?;

        tokio::time::timeout(
            IROH_HANDSHAKE_TIMEOUT,
            write_length_prefixed_json(&mut send, &envelope, MAX_PAIR_FRAME_BYTES),
        )
        .await
        .map_err(|_| FlockError::Internal("iroh pair write timeout".to_string()))??;
        let _ = send.finish();

        let resp: IrohPairResponse = tokio::time::timeout(
            IROH_PAIR_TIMEOUT,
            read_length_prefixed_json(&mut recv, MAX_PAIR_FRAME_BYTES),
        )
        .await
        .map_err(|_| FlockError::Internal("iroh pair read timeout".to_string()))??
        .ok_or_else(|| {
            FlockError::Internal("remote closed iroh pair stream without response".to_string())
        })?;

        conn.close(0u32.into(), b"pair_done");
        Ok(resp)
    }
}

async fn iroh_oneshot_rpc(
    send: &mut iroh::endpoint::SendStream,
    recv: &mut iroh::endpoint::RecvStream,
    method: &str,
    params: Value,
) -> Result<Value> {
    let rpc_id = Uuid::new_v4().to_string();
    write_length_prefixed_json(
        send,
        &FederationFrame::RpcRequest {
            rpc_id: rpc_id.clone(),
            method: method.to_string(),
            params,
        },
        MAX_FED_FRAME_BYTES,
    )
    .await?;

    let deadline = tokio::time::Instant::now() + IROH_HANDSHAKE_TIMEOUT;
    loop {
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        if remaining.is_zero() {
            return Err(FlockError::Internal(format!(
                "iroh probe RPC '{method}' timed out"
            )));
        }
        let frame: FederationFrame = tokio::time::timeout(
            remaining,
            read_length_prefixed_json(recv, MAX_FED_FRAME_BYTES),
        )
        .await
        .map_err(|_| FlockError::Internal(format!("iroh probe RPC '{method}' timed out")))??
        .ok_or_else(|| {
            FlockError::Internal(format!(
                "remote closed iroh stream during probe RPC '{method}'"
            ))
        })?;
        match frame {
            FederationFrame::RpcResponse {
                rpc_id: rid,
                ok,
                result,
                error,
            } if rid == rpc_id => {
                if ok {
                    return Ok(result.unwrap_or(Value::Null));
                }
                return Err(FlockError::Internal(
                    error.unwrap_or_else(|| format!("remote iroh RPC '{method}' failed")),
                ));
            }
            // Ignore peer's initial Hello / Ping frames while waiting for our probe reply.
            FederationFrame::Hello { .. }
            | FederationFrame::Ping { .. }
            | FederationFrame::Pong { .. }
            | FederationFrame::Event { .. } => continue,
            _ => continue,
        }
    }
}

async fn run_iroh_accept_loop(endpoint: Endpoint, state: Arc<HubState>) {
    while let Some(incoming) = endpoint.accept().await {
        let st = Arc::clone(&state);
        tokio::spawn(async move {
            let conn = match incoming.await {
                Ok(c) => c,
                Err(e) => {
                    tracing::debug!("iroh incoming connection handshake failed: {e}");
                    return;
                }
            };
            let alpn = conn.alpn().to_vec();
            if alpn.as_slice() == ALPN_FEDERATION {
                handle_inbound_iroh_federation(conn, st).await;
            } else if alpn.as_slice() == ALPN_PAIRING {
                handle_inbound_iroh_pairing(conn, st).await;
            } else {
                conn.close(3u32.into(), b"unknown_alpn");
            }
        });
    }
}

async fn handle_inbound_iroh_federation(conn: iroh::endpoint::Connection, state: Arc<HubState>) {
    let remote_eid = conn.remote_id().to_string();
    let (mut send, mut recv) = match tokio::time::timeout(IROH_HANDSHAKE_TIMEOUT, conn.accept_bi())
        .await
    {
        Ok(Ok(pair)) => pair,
        _ => {
            conn.close(1u32.into(), b"no_bi_stream");
            return;
        }
    };

    // Mandatory first-frame bearer token authentication.
    let first_frame = match tokio::time::timeout(
        IROH_HANDSHAKE_TIMEOUT,
        read_length_prefixed_json::<FederationFrame>(&mut recv, MAX_FED_FRAME_BYTES),
    )
    .await
    {
        Ok(Ok(Some(f))) => f,
        _ => {
            conn.close(1u32.into(), b"auth_timeout");
            return;
        }
    };

    let provided_token = match first_frame {
        FederationFrame::Auth { token } => token,
        _ => {
            let _ = write_length_prefixed_json(
                &mut send,
                &FederationFrame::AuthResult {
                    ok: false,
                    error: Some("first frame must be Auth".to_string()),
                },
                MAX_FED_FRAME_BYTES,
            )
            .await;
            let _ = send.finish();
            let _ = tokio::time::timeout(Duration::from_millis(500), conn.closed()).await;
            conn.close(1u32.into(), b"auth_required");
            return;
        }
    };

    let caller = match state
        .federation
        .verify_inbound_federation_token(&provided_token)
        .await
    {
        Ok(identity) => identity,
        Err(err) => {
            let _ = write_length_prefixed_json(
                &mut send,
                &FederationFrame::AuthResult {
                    ok: false,
                    error: Some(err.to_string()),
                },
                MAX_FED_FRAME_BYTES,
            )
            .await;
            let _ = send.finish();
            let _ = tokio::time::timeout(Duration::from_millis(500), conn.closed()).await;
            conn.close(1u32.into(), b"unauthorized");
            return;
        }
    };

    if write_length_prefixed_json(
        &mut send,
        &FederationFrame::AuthResult {
            ok: true,
            error: None,
        },
        MAX_FED_FRAME_BYTES,
    )
    .await
    .is_err()
    {
        conn.close(1u32.into(), b"auth_ack_failed");
        return;
    }

    let (conn_raw, rx) =
        FederationLinkConn::new(Some(format!("iroh://{remote_eid}")), Some(caller.token_id.clone()));
    let link = Arc::new(conn_raw);
    if let Some(ref nid) = caller.remote_node_id {
        *link.remote_node_id.write().await = Some(nid.clone());
        let old = state
            .federation
            .inbound_conns
            .write()
            .await
            .insert(nid.clone(), Arc::clone(&link));
        if let Some(prev) = old {
            prev.fail_all_pending();
            prev.close_notify.notify_one();
        }
    }

    drive_federation_link(
        Arc::clone(&state),
        Arc::clone(&link),
        rx,
        None,
        true,
        FederationFrameTransport::IrohBi { send, recv, conn },
    )
    .await;

    cleanup_inbound_conn(&state, &link).await;
}

async fn handle_inbound_iroh_pairing(conn: iroh::endpoint::Connection, state: Arc<HubState>) {
    let remote_eid = conn.remote_id().to_string();
    let (mut send, mut recv) = match tokio::time::timeout(IROH_HANDSHAKE_TIMEOUT, conn.accept_bi())
        .await
    {
        Ok(Ok(pair)) => pair,
        _ => {
            conn.close(1u32.into(), b"no_pair_stream");
            return;
        }
    };

    let req = match tokio::time::timeout(
        IROH_HANDSHAKE_TIMEOUT,
        read_length_prefixed_json::<IrohPairEnvelope>(&mut recv, MAX_PAIR_FRAME_BYTES),
    )
    .await
    {
        Ok(Ok(Some(env))) => env,
        _ => {
            conn.close(1u32.into(), b"bad_pair_req");
            return;
        }
    };

    let resp = match req {
        IrohPairEnvelope::Request { mut payload } => {
            if payload.from_url.trim().is_empty() {
                payload.from_url = format!("iroh://{remote_eid}");
            }
            match state
                .federation
                .handle_incoming_pair_request_with_origin(
                    &state,
                    payload,
                    None,
                    Some(format!("iroh:{remote_eid}")),
                )
                .await
            {
                Ok(ack) => IrohPairResponse::Ack { ack },
                Err(e) => IrohPairResponse::Error {
                    message: e.to_string(),
                },
            }
        }
        IrohPairEnvelope::Poll {
            request_id,
            poll_secret,
        } => match state
            .federation
            .poll_incoming_pair_status(&state, &request_id, &poll_secret)
            .await
        {
            Ok(status) => IrohPairResponse::Status { status },
            Err(e) => IrohPairResponse::Error {
                message: e.to_string(),
            },
        },
    };

    let _ = write_length_prefixed_json(&mut send, &resp, MAX_PAIR_FRAME_BYTES).await;
    let _ = send.finish();
    // Briefly wait for the peer to finish reading & close before dropping the connection handle.
    let _ = tokio::time::timeout(Duration::from_secs(2), conn.closed()).await;
}

pub fn build_iroh_endpoint_addr(raw_url: &str) -> Result<EndpointAddr> {
    let parsed = parse_iroh_url(raw_url)?;
    let eid: EndpointId = parsed.endpoint_id.parse().map_err(|e| {
        FlockError::InvalidRequest(format!("invalid iroh EndpointId '{}': {e}", parsed.endpoint_id))
    })?;
    let mut addr = EndpointAddr::new(eid);
    for relay in parsed.relay_urls {
        let relay_url: RelayUrl = relay.parse().map_err(|e| {
            FlockError::InvalidRequest(format!("invalid iroh relay URL '{relay}': {e}"))
        })?;
        addr = addr.with_relay_url(relay_url);
    }
    for sock in parsed.direct_addrs {
        addr = addr.with_ip_addr(sock);
    }
    Ok(addr)
}

fn decode_hex_32(raw: &str) -> Option<[u8; 32]> {
    let s = raw.trim();
    if s.len() != 64 {
        return None;
    }
    let mut out = [0u8; 32];
    for (idx, chunk) in s.as_bytes().chunks_exact(2).enumerate() {
        let hi = (chunk[0] as char).to_digit(16)?;
        let lo = (chunk[1] as char).to_digit(16)?;
        out[idx] = ((hi << 4) | lo) as u8;
    }
    Some(out)
}

fn encode_hex_32(bytes: &[u8; 32]) -> String {
    let mut out = String::with_capacity(64);
    for b in bytes {
        out.push_str(&format!("{b:02x}"));
    }
    out
}

fn read_existing_endpoint_id(key_path: &Path) -> Option<String> {
    let raw = std::fs::read_to_string(key_path).ok()?;
    let bytes = decode_hex_32(&raw)?;
    Some(SecretKey::from_bytes(&bytes).public().to_string())
}

/// Loads the persistent Ed25519 secret key from `$FLOCK_HOME/iroh.key`, or generates and
/// atomically writes a new `0600` key file if absent.
pub fn load_or_create_secret_key(key_path: &Path) -> Result<SecretKey> {
    if let Ok(raw) = std::fs::read_to_string(key_path)
        && let Some(bytes) = decode_hex_32(&raw)
    {
        return Ok(SecretKey::from_bytes(&bytes));
    }
    let key = SecretKey::generate();
    let hex = format!("{}\n", encode_hex_32(&key.to_bytes()));
    atomic_write_bytes(key_path, hex.as_bytes(), None, true)?;
    Ok(key)
}
