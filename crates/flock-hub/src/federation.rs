use crate::federation_relay;
use crate::goal::{self, CallerIdentity};
use crate::queue::{
    dispatch_runtime_adapter_with_timeout_or_busy, validate_session_id_field,
    RuntimeDispatchResult,
};
use crate::state::HubState;
use axum::{
    extract::{
        ws::{WebSocket, WebSocketUpgrade},
        ConnectInfo, Extension, Path, Query, State,
    },
    http::{HeaderMap, StatusCode},
    response::IntoResponse,
    Json,
};
use flock_core::{
    decode_federation_invite, encode_federation_invite, flock_discovery_port,
    generate_federation_token, is_http_federation_url, is_iroh_url,
    is_valid_federation_url, load_federation_config, resolve_requested_federation_scopes,
    normalize_federation_url, relay_origin,
    normalize_peer_prefix, now_unix_ms, redact_token_preview, save_federation_config,
    strip_windows_verbatim_prefix, ChatMessage, CloudInboxAckRequest, CloudInboxAckResponse,
    CloudInboxItem, CloudInboxResponse, CloudReplyRequest, CloudReplyResponse,
    CreateFederationInviteRequest, CreateFederationInviteResponse,
    CreateFederationTokenRequest,
    CreateFederationTokenResponse, CreateRemoteHubRequest, DeliveryRecord, DeliveryStatus,
    DiscoveredLanNode, DispatchPreference, FederationConfig, FederationConfigView,
    FederationDispatchRequest, FederationFrame, FederationGoalAnswerRequest,
    FederationGoalCancelRequest, FederationGoalDispatchRequest, FederationInboundTask,
    FederationInboundToken, FederationInvitePayload, FederationInviteSummary,
    FederationListenMode, FederationListSessionsRequest,
    FederationNodeInfo, FederationPairRequest, FederationPushEvent, FederationRoomLink,
    FederationRoomMessagesResponse, FederationStatusResponse, FederationTestResult, FlockError, GoalTaskReportRequest,
    GoalTaskStatus, HarnessKind, InboundMode, InviteRedeemWireRequest, InviteRedeemWireResponse,
    IrohModuleActionResponse, IrohRelayMode,
    MessageWorkRecordResponse,
    PairInitiateRequest, PairRequestAck, PairRequestPayload, PairRequestStatus,
    PairStatusPollResponse, PeerEndpoint, PeerProfile, RedeemFederationInviteClientRequest,
    RedeemFederationInviteResult, RemoteHubMode, RemoteHubRecord,
    RemoteHubSummary, RemotePeerDescriptor, Result, RunState, SendMessageRequest, SessionFilter,
    SessionRef, SessionStrategy, StoredPairRequest, TargetRoute, UpdateFederationConfigRequest,
    UpdateRemoteHubRequest, WsAdapterTransport, WsUiEvent,
    FEDERATION_FULL, DISPATCH, GOALS, INFO, PEERS, PUSH, SESSIONS, SESSIONGRAPH, WORK_RECORD,
};
use flock_sessiongraph::{IndexRequest, SessionGraphError, SessionGraphQuery};
use rustls::pki_types::ServerName;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet, VecDeque};
use std::io::{self, IoSlice};
use std::net::{IpAddr, SocketAddr, UdpSocket as StdUdpSocket};
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU16, AtomicU64, Ordering};
use std::sync::{Arc, Mutex as StdMutex, OnceLock};
use std::task::{Context, Poll};
use std::time::{Duration, Instant};
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio::net::{TcpStream, UdpSocket};
use tokio::sync::{mpsc, oneshot, watch, Notify, RwLock};
use tokio_rustls::TlsConnector;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::WebSocketStream;
use uuid::Uuid;

const DISCOVERY_MAGIC: &str = "flock-lan-v1";
const LAN_NODE_TTL_MS: i64 = 18_000;
const PAIR_REQUEST_TTL_MS: i64 = 300_000;
const INVITE_DEFAULT_TTL_SECS: u64 = 600;
const INVITE_MIN_TTL_SECS: u64 = 60;
const INVITE_MAX_TTL_SECS: u64 = 3600;
const MAX_ACTIVE_INVITES: usize = 20;

#[derive(Debug, Clone)]
struct PendingInviteRecord {
    summary: FederationInviteSummary,
    secret: String,
}
const MAX_PENDING_PAIR_REQUESTS: usize = 20;
pub(crate) const FED_WS_PING_INTERVAL: Duration = Duration::from_secs(10);
pub(crate) const FED_WS_PONG_TIMEOUT: Duration = Duration::from_secs(22);
const HALF_OPEN_INBOUND_STALE_MS: i64 = 12_000;
const UNKNOWN_LATENCY: u64 = u64::MAX;

static TLS_CLIENT_CONFIG: OnceLock<Arc<rustls::ClientConfig>> = OnceLock::new();

pub(crate) fn shared_tls_config() -> Arc<rustls::ClientConfig> {
    Arc::clone(TLS_CLIENT_CONFIG.get_or_init(|| {
        let root_store = rustls::RootCertStore {
            roots: webpki_roots::TLS_SERVER_ROOTS.to_vec(),
        };
        let cfg = rustls::ClientConfig::builder()
            .with_root_certificates(root_store)
            .with_no_client_auth();
        Arc::new(cfg)
    }))
}

pub enum MaybeTlsStream {
    Plain(TcpStream),
    Tls(Box<tokio_rustls::client::TlsStream<TcpStream>>),
}

impl AsyncRead for MaybeTlsStream {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        match self.get_mut() {
            Self::Plain(s) => Pin::new(s).poll_read(cx, buf),
            Self::Tls(s) => Pin::new(s.as_mut()).poll_read(cx, buf),
        }
    }
}

impl AsyncWrite for MaybeTlsStream {
    fn poll_write(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        match self.get_mut() {
            Self::Plain(s) => Pin::new(s).poll_write(cx, buf),
            Self::Tls(s) => Pin::new(s.as_mut()).poll_write(cx, buf),
        }
    }

    fn poll_write_vectored(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        bufs: &[IoSlice<'_>],
    ) -> Poll<io::Result<usize>> {
        match self.get_mut() {
            Self::Plain(s) => Pin::new(s).poll_write_vectored(cx, bufs),
            Self::Tls(s) => Pin::new(s.as_mut()).poll_write_vectored(cx, bufs),
        }
    }

    fn is_write_vectored(&self) -> bool {
        match self {
            Self::Plain(s) => s.is_write_vectored(),
            Self::Tls(s) => s.is_write_vectored(),
        }
    }

    fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        match self.get_mut() {
            Self::Plain(s) => Pin::new(s).poll_flush(cx),
            Self::Tls(s) => Pin::new(s.as_mut()).poll_flush(cx),
        }
    }

    fn poll_shutdown(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        match self.get_mut() {
            Self::Plain(s) => Pin::new(s).poll_shutdown(cx),
            Self::Tls(s) => Pin::new(s.as_mut()).poll_shutdown(cx),
        }
    }
}

pub type PendingFedRpcMap =
    Arc<StdMutex<HashMap<String, oneshot::Sender<std::result::Result<Value, WsRpcError>>>>>;

struct PendingRpcGuard {
    pending: PendingFedRpcMap,
    rpc_id: String,
}

impl Drop for PendingRpcGuard {
    fn drop(&mut self) {
        self.pending
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&self.rpc_id);
    }
}

pub struct FederationLinkConn {
    pub conn_id: Uuid,
    pub token_id: Option<String>,
    /// Scopes granted to an inbound peer token. `None` means unrestricted (outbound/admin).
    pub scopes: Option<Vec<String>>,
    pub tx: mpsc::Sender<FederationFrame>,
    pub pending_rpcs: PendingFedRpcMap,
    pub disconnected: Arc<AtomicBool>,
    pub close_notify: Arc<Notify>,
    pub connected_url: Option<String>,
    pub transport_kind: RwLock<Option<String>>,
    /// Transport-level remote node id used for routing only. May be overwritten by `Hello`.
    pub remote_node_id: RwLock<Option<String>>,
    /// Immutable, transport/credential-verified remote node id. Never set from `Hello`.
    pub verified_node_id: Option<String>,
    pub last_ping_sent_ms: AtomicI64,
    pub last_inbound_ms: AtomicI64,
    pub latency_ms: AtomicU64,
}

impl FederationLinkConn {
    pub(crate) fn new(
        connected_url: Option<String>,
        token_id: Option<String>,
        verified_node_id: Option<String>,
    ) -> (Self, mpsc::Receiver<FederationFrame>) {
        let (tx, rx) = mpsc::channel(256);
        (
            Self {
                conn_id: Uuid::new_v4(),
                token_id,
                scopes: None,
                tx,
                pending_rpcs: Arc::new(StdMutex::new(HashMap::new())),
                disconnected: Arc::new(AtomicBool::new(false)),
                close_notify: Arc::new(Notify::new()),
                connected_url,
                transport_kind: RwLock::new(None),
                remote_node_id: RwLock::new(None),
                verified_node_id,
                last_ping_sent_ms: AtomicI64::new(0),
                last_inbound_ms: AtomicI64::new(now_unix_ms()),
                latency_ms: AtomicU64::new(UNKNOWN_LATENCY),
            },
            rx,
        )
    }

    pub async fn set_transport_kind(&self, kind: &str) -> bool {
        let mut guard = self.transport_kind.write().await;
        if guard.as_deref() == Some(kind) {
            return false;
        }
        *guard = Some(kind.to_string());
        true
    }

    pub async fn transport_kind(&self) -> Option<String> {
        self.transport_kind.read().await.clone()
    }

    pub fn fail_all_pending(&self) {
        self.disconnected.store(true, Ordering::Release);
        let mut guard = self
            .pending_rpcs
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        for (_, sender) in guard.drain() {
            let _ = sender.send(Err(WsRpcError::Transport(FlockError::Internal(
                "federation WebSocket disconnected".to_string(),
            ))));
        }
    }

    pub fn latency_ms(&self) -> Option<u64> {
        let raw = self.latency_ms.load(Ordering::Relaxed);
        (raw != UNKNOWN_LATENCY).then_some(raw)
    }

    async fn send_rpc_classified(
        &self,
        method: &str,
        params: Value,
        timeout: Duration,
    ) -> std::result::Result<Value, WsRpcError> {
        let rpc_id = Uuid::new_v4().to_string();
        let (tx, rx) = oneshot::channel();
        {
            let mut pending = self
                .pending_rpcs
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            if self.disconnected.load(Ordering::Acquire) {
                return Err(WsRpcError::Transport(FlockError::Internal(format!(
                    "federation RPC {method} failed: link disconnected"
                ))));
            }
            pending.insert(rpc_id.clone(), tx);
        }
        let _guard = PendingRpcGuard {
            pending: Arc::clone(&self.pending_rpcs),
            rpc_id: rpc_id.clone(),
        };

        let deadline = tokio::time::Instant::now() + timeout;
        let frame = FederationFrame::RpcRequest {
            rpc_id,
            method: method.to_string(),
            params,
        };
        match tokio::time::timeout_at(deadline, self.tx.send(frame)).await {
            Ok(Ok(())) => {}
            Ok(Err(_)) => {
                return Err(WsRpcError::Transport(FlockError::Internal(format!(
                    "federation RPC {method} failed: send channel closed"
                ))));
            }
            Err(_) => {
                // Frame was never queued onto the wire because the writer channel is saturated/stalled;
                // tear down this jammed link immediately so callers fail fast and supervisor reconnects.
                self.fail_all_pending();
                self.close_notify.notify_one();
                return Err(WsRpcError::Transport(FlockError::Internal(format!(
                    "federation RPC {method} failed: link send queue saturated for {}s",
                    timeout.as_secs()
                ))));
            }
        }

        match tokio::time::timeout_at(deadline, rx).await {
            Ok(Ok(Ok(val))) => Ok(val),
            Ok(Ok(Err(ws_err))) => Err(ws_err),
            Ok(Err(_)) => Err(WsRpcError::Transport(FlockError::Internal(format!(
                "federation RPC {method} failed: response channel closed"
            )))),
            Err(_) => Err(WsRpcError::Timeout(FlockError::Internal(format!(
                "federation RPC {method} timed out after {}s",
                timeout.as_secs()
            )))),
        }
    }

    pub async fn send_rpc(
        &self,
        method: &str,
        params: Value,
        timeout: Duration,
    ) -> Result<Value> {
        self.send_rpc_classified(method, params, timeout)
            .await
            .map_err(|e| match e {
                WsRpcError::Transport(err) | WsRpcError::Timeout(err) | WsRpcError::Remote(err) => {
                    err
                }
            })
    }

    pub async fn send_event(&self, event: FederationPushEvent) -> Result<()> {
        if self.disconnected.load(Ordering::Acquire) {
            return Err(FlockError::Internal(
                "federation link disconnected".to_string(),
            ));
        }
        // High-frequency streaming telemetry is best-effort: never saturate or block
        // the bounded federation link channel ahead of control/delivery RPC frames.
        if matches!(event, FederationPushEvent::StreamDelta { .. }) {
            return match self.tx.try_send(FederationFrame::Event { event }) {
                Ok(()) => Ok(()),
                Err(tokio::sync::mpsc::error::TrySendError::Full(_)) => Ok(()),
                Err(tokio::sync::mpsc::error::TrySendError::Closed(_)) => Err(FlockError::Internal(
                    "federation link send channel closed".to_string(),
                )),
            };
        }
        match tokio::time::timeout(
            Duration::from_secs(5),
            self.tx.send(FederationFrame::Event { event }),
        )
        .await
        {
            Ok(Ok(())) => Ok(()),
            Ok(Err(_)) => Err(FlockError::Internal(
                "federation link send channel closed".to_string(),
            )),
            Err(_) => Err(FlockError::Internal(
                "federation link send channel backpressure timeout".to_string(),
            )),
        }
    }
}

#[derive(Debug)]
pub enum WsRpcError {
    Transport(FlockError),
    Timeout(FlockError),
    Remote(FlockError),
}

fn is_idempotent_read_rpc(method: &str) -> bool {
    matches!(
        method,
        "ping" | "info" | "get_peers" | "list_sessions" | "sessiongraph_query" | "get_work_record"
    )
}

fn merge_ws_and_http_fallback_error(ws_err: FlockError, http_err: FlockError) -> FlockError {
    match http_err {
        FlockError::PermissionDenied(msg) => {
            FlockError::PermissionDenied(format!("{msg} (WS RPC failed: {ws_err})"))
        }
        FlockError::NotFound(msg) => {
            FlockError::NotFound(format!("{msg} (WS RPC failed: {ws_err})"))
        }
        FlockError::InvalidRequest(msg) => {
            FlockError::InvalidRequest(format!("{msg} (WS RPC failed: {ws_err})"))
        }
        FlockError::EchoGuard(msg) => {
            FlockError::EchoGuard(format!("{msg} (WS RPC failed: {ws_err})"))
        }
        FlockError::Storage(msg) => {
            FlockError::Storage(format!("{msg} (WS RPC failed: {ws_err})"))
        }
        FlockError::GloballyPaused => FlockError::GloballyPaused,
        FlockError::HopLimitExceeded { hops, max_hops } => {
            FlockError::HopLimitExceeded { hops, max_hops }
        }
        FlockError::Io(_) | FlockError::Serde(_) | FlockError::Internal(_) => {
            FlockError::Internal(format!(
                "WS RPC failed ({ws_err}); HTTP fallback failed ({http_err})"
            ))
        }
    }
}

fn parse_remote_flock_error(raw: &str) -> FlockError {
    if let Some(rest) = raw.strip_prefix("not found: ") {
        FlockError::NotFound(rest.to_string())
    } else if let Some(rest) = raw.strip_prefix("invalid request: ") {
        FlockError::InvalidRequest(rest.to_string())
    } else if let Some(rest) = raw.strip_prefix("permission denied: ") {
        FlockError::PermissionDenied(rest.to_string())
    } else if let Some(rest) = raw.strip_prefix("storage error: ") {
        FlockError::Storage(rest.to_string())
    } else if let Some(rest) = raw.strip_prefix("internal error: ") {
        FlockError::Internal(rest.to_string())
    } else {
        FlockError::Internal(raw.to_string())
    }
}

fn sessiongraph_err_to_flock_err(err: SessionGraphError) -> FlockError {
    match err {
        SessionGraphError::InvalidRequest(msg) => FlockError::InvalidRequest(msg),
        SessionGraphError::NotFound(msg) => FlockError::NotFound(msg),
        SessionGraphError::Corrupt(msg) => FlockError::Storage(msg),
        SessionGraphError::Io(msg) => FlockError::Internal(msg),
    }
}

fn flock_err_to_sessiongraph_err(err: FlockError) -> SessionGraphError {
    match err {
        FlockError::NotFound(msg) => SessionGraphError::NotFound(msg),
        FlockError::InvalidRequest(msg) => SessionGraphError::InvalidRequest(msg),
        FlockError::Storage(msg) => SessionGraphError::Corrupt(msg),
        other => SessionGraphError::Io(other.to_string()),
    }
}

fn sessiongraph_rpc_timeout(op: &str) -> Duration {
    match op {
        "status" => Duration::from_secs(8),
        "search" | "recall" | "timeline" | "workspaces" | "session" => Duration::from_secs(15),
        "event" | "trace" | "touched" => Duration::from_secs(20),
        "index" => Duration::from_secs(90),
        _ => Duration::from_secs(15),
    }
}

#[derive(Debug, Clone, Default)]
pub struct HubRuntimeState {
    pub online: bool,
    pub connected_url: Option<String>,
    pub transport_kind: Option<String>,
    pub latency_ms: Option<u64>,
    pub remote_peers: Vec<RemotePeerDescriptor>,
    pub remote_node_id: Option<String>,
    pub os: Option<String>,
    pub last_seen_at: Option<i64>,
    pub last_error: Option<String>,
}

#[derive(Debug, Clone)]
pub struct OutboundPairTracker {
    pub request_id: String,
    pub target_url: String,
    pub target_node_id: String,
    pub target_name: String,
    pub target_os: String,
    pub verification_code: String,
    pub status: PairRequestStatus,
    pub created_at: i64,
    pub expires_at: i64,
    pub error: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct LanBeaconPacket {
    magic: String,
    node_id: String,
    display_name: String,
    os: String,
    version: String,
    port: u16,
    peer_count: usize,
    allow_pairing: bool,
}

const INBOUND_PREV_TURN_DEFAULT_GRACE_MS: u64 = 60_000;
const INBOUND_IDLE_WAIT_SECS: u64 = 30;
const INBOUND_BUSY_RETRY_ATTEMPTS: usize = 5;

#[derive(Clone)]
struct ActiveInboundGoalEntry {
    turn_id: u64,
    abort_handle: tokio::task::AbortHandle,
    done_rx: watch::Receiver<bool>,
}

struct ActiveInboundGoalGuard {
    manager: Arc<FederationManager>,
    task_id: String,
    turn_id: u64,
    done_tx: watch::Sender<bool>,
}

impl Drop for ActiveInboundGoalGuard {
    fn drop(&mut self) {
        if let Ok(mut map) = self.manager.active_inbound_tasks.lock()
            && let Some(entries) = map.get_mut(&self.task_id)
        {
            entries.retain(|e| e.turn_id != self.turn_id);
            if entries.is_empty() {
                map.remove(&self.task_id);
            }
        }
        let _ = self.done_tx.send(true);
    }
}

#[derive(Debug, Clone, Default)]
pub struct RemoteDispatchOutcome {
    pub delivered_session: Option<String>,
    pub remote_delivery_id: Option<String>,
    pub remote_status: Option<DeliveryStatus>,
    pub remote_wait_reason: Option<String>,
}

pub struct FederationManager {
    pub(crate) config_path: PathBuf,
    config: RwLock<FederationConfig>,
    bind_addr: RwLock<String>,
    local_port: AtomicU16,
    discovered_lan: RwLock<HashMap<String, DiscoveredLanNode>>,
    pub(crate) outbound_conns: RwLock<HashMap<String, Arc<FederationLinkConn>>>,
    pub(crate) inbound_conns: RwLock<HashMap<String, Arc<FederationLinkConn>>>,
    pub hub_runtime: RwLock<HashMap<String, HubRuntimeState>>,
    pub iroh: Arc<crate::federation_iroh::IrohGateway>,
    standalone_online: RwLock<HashMap<String, (bool, i64)>>,
    cloud_peer_last_poll_at: RwLock<HashMap<String, i64>>,
    outbound_pairs: RwLock<HashMap<String, OutboundPairTracker>>,
    pending_invites: RwLock<HashMap<String, PendingInviteRecord>>,
    active_inbound_tasks: StdMutex<HashMap<String, Vec<ActiveInboundGoalEntry>>>,
    next_inbound_turn_id: AtomicU64,
    inbound_lease_timeouts: StdMutex<HashMap<String, u64>>,
    claimed_inbound_answers: StdMutex<HashSet<String>>,
    inbound_task_generations: StdMutex<HashMap<String, u64>>,
    next_inbound_task_gen: AtomicU64,
    inbound_prev_turn_grace_ms: AtomicU64,
    recent_mirrored_msgs: StdMutex<VecDeque<String>>,
    supervisor_notify: Arc<Notify>,
    outbound_worker_notify: Arc<Notify>,
    lan_notify: Arc<Notify>,
    peers_push_notify: Arc<Notify>,
    bind_error: RwLock<Option<String>>,
    rebind_tx: StdMutex<Option<mpsc::UnboundedSender<oneshot::Sender<()>>>>,
}

impl FederationManager {
    pub fn new(config_path: PathBuf) -> Arc<Self> {
        let cfg = load_federation_config(&config_path);
        let iroh = Arc::new(crate::federation_iroh::IrohGateway::new(&config_path));
        Arc::new(Self {
            config_path,
            config: RwLock::new(cfg),
            bind_addr: RwLock::new(flock_core::flock_addr()),
            local_port: AtomicU16::new(47200),
            discovered_lan: RwLock::new(HashMap::new()),
            outbound_conns: RwLock::new(HashMap::new()),
            inbound_conns: RwLock::new(HashMap::new()),
            hub_runtime: RwLock::new(HashMap::new()),
            iroh,
            standalone_online: RwLock::new(HashMap::new()),
            cloud_peer_last_poll_at: RwLock::new(HashMap::new()),
            outbound_pairs: RwLock::new(HashMap::new()),
            pending_invites: RwLock::new(HashMap::new()),
            active_inbound_tasks: StdMutex::new(HashMap::new()),
            next_inbound_turn_id: AtomicU64::new(0),
            inbound_lease_timeouts: StdMutex::new(HashMap::new()),
            claimed_inbound_answers: StdMutex::new(HashSet::new()),
            inbound_task_generations: StdMutex::new(HashMap::new()),
            next_inbound_task_gen: AtomicU64::new(0),
            inbound_prev_turn_grace_ms: AtomicU64::new(INBOUND_PREV_TURN_DEFAULT_GRACE_MS),
            recent_mirrored_msgs: StdMutex::new(VecDeque::with_capacity(256)),
            supervisor_notify: Arc::new(Notify::new()),
            outbound_worker_notify: Arc::new(Notify::new()),
            lan_notify: Arc::new(Notify::new()),
            peers_push_notify: Arc::new(Notify::new()),
            bind_error: RwLock::new(None),
            rebind_tx: StdMutex::new(None),
        })
    }

    #[doc(hidden)]
    pub async fn insert_test_outbound_conn(&self, hub_id: &str, conn: Arc<FederationLinkConn>) {
        self.outbound_conns
            .write()
            .await
            .insert(hub_id.to_string(), conn);
    }

    pub fn set_inbound_prev_turn_grace_ms(&self, ms: u64) {
        self.inbound_prev_turn_grace_ms
            .store(ms.max(10), Ordering::Relaxed);
    }

    pub fn active_inbound_task_count(&self, task_id: &str) -> usize {
        self.active_inbound_tasks
            .lock()
            .ok()
            .and_then(|map| map.get(task_id).map(Vec::len))
            .unwrap_or(0)
    }

    fn has_active_inbound_turn(&self, task_id: &str) -> bool {
        self.active_inbound_task_count(task_id) > 0
    }

    fn is_latest_inbound_turn(&self, task_id: &str, turn_id: u64) -> bool {
        self.active_inbound_tasks
            .lock()
            .ok()
            .and_then(|map| {
                map.get(task_id)
                    .and_then(|v| v.last().map(|e| e.turn_id == turn_id))
            })
            .unwrap_or(false)
    }

    fn record_inbound_lease_timeout(&self, task_id: &str, lease_timeout_secs: u64) {
        if let Ok(mut map) = self.inbound_lease_timeouts.lock() {
            map.insert(task_id.to_string(), lease_timeout_secs);
        }
    }

    fn get_inbound_lease_timeout(&self, task_id: &str) -> Option<u64> {
        self.inbound_lease_timeouts
            .lock()
            .ok()
            .and_then(|map| map.get(task_id).copied())
    }

    fn clear_inbound_lease_timeout(&self, task_id: &str) {
        if let Ok(mut map) = self.inbound_lease_timeouts.lock() {
            map.remove(task_id);
        }
    }

    fn try_claim_inbound_answer(&self, task_id: &str) -> bool {
        self.claimed_inbound_answers
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(task_id.to_string())
    }

    fn clear_claimed_inbound_answer(&self, task_id: &str) {
        if let Ok(mut set) = self.claimed_inbound_answers.lock() {
            set.remove(task_id);
        }
    }

    fn bump_inbound_generation(&self, task_id: &str) -> u64 {
        let next = self.next_inbound_task_gen.fetch_add(1, Ordering::Relaxed) + 1;
        self.inbound_task_generations
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(task_id.to_string(), next);
        next
    }

    fn current_inbound_generation(&self, task_id: &str) -> u64 {
        self.inbound_task_generations
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(task_id)
            .copied()
            .unwrap_or(0)
    }

    async fn abort_and_await_inbound_turns(&self, task_id: &str) {
        let entries = self
            .active_inbound_tasks
            .lock()
            .ok()
            .and_then(|mut map| map.remove(task_id))
            .unwrap_or_default();
        for entry in &entries {
            entry.abort_handle.abort();
        }
        for mut entry in entries {
            let _ = tokio::time::timeout(
                Duration::from_secs(5),
                entry.done_rx.wait_for(|done| *done),
            )
            .await;
        }
    }

    pub async fn config_snapshot(&self) -> FederationConfig {
        self.config.read().await.clone()
    }

    pub fn config_snapshot_blocking(&self) -> FederationConfig {
        self.config
            .try_read()
            .map(|c| c.clone())
            .unwrap_or_default()
    }

    pub async fn is_enabled(&self) -> bool {
        self.config.read().await.enabled
    }

    pub async fn set_live_bind_addr(&self, addr: SocketAddr) {
        *self.bind_addr.write().await = addr.to_string();
        self.local_port.store(addr.port(), Ordering::Relaxed);
    }

    pub async fn live_bind_addr(&self) -> String {
        self.bind_addr.read().await.clone()
    }

    pub fn local_port(&self) -> u16 {
        self.local_port.load(Ordering::Relaxed)
    }

    pub async fn set_bind_error(&self, err: Option<String>) {
        *self.bind_error.write().await = err;
    }

    pub async fn bind_error(&self) -> Option<String> {
        self.bind_error.read().await.clone()
    }

    pub fn register_rebind_channel(&self, tx: mpsc::UnboundedSender<oneshot::Sender<()>>) {
        *self
            .rebind_tx
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = Some(tx);
    }

    pub fn clear_rebind_channel(&self) {
        *self
            .rebind_tx
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = None;
    }

    pub async fn set_standalone_online(&self, peer_id: &str, online: bool) -> bool {
        let now = now_unix_ms();
        let mut guard = self.standalone_online.write().await;
        let prev = guard.get(peer_id).map(|(v, _)| *v);
        guard.insert(peer_id.to_string(), (online, now));
        prev != Some(online)
    }

    pub async fn clear_standalone_online(&self, peer_id: &str) {
        self.standalone_online.write().await.remove(peer_id);
    }

    pub fn cloud_peer_online_ttl_ms() -> i64 {
        std::env::var("FLOCK_CLOUD_PEER_TTL_MS")
            .ok()
            .and_then(|v| v.trim().parse::<i64>().ok())
            .filter(|v| *v > 0)
            .unwrap_or(300_000)
    }

    pub async fn record_cloud_poll(&self, peer_id: &str) -> (i64, bool) {
        let now = now_unix_ms();
        let ttl = Self::cloud_peer_online_ttl_ms();
        let mut guard = self.cloud_peer_last_poll_at.write().await;
        let was_online = guard
            .get(peer_id)
            .is_some_and(|&prev| now.saturating_sub(prev) <= ttl);
        guard.insert(peer_id.to_string(), now);
        (now, !was_online)
    }

    pub async fn cloud_peer_last_poll_at(&self, peer_id: &str) -> Option<i64> {
        self.cloud_peer_last_poll_at
            .read()
            .await
            .get(peer_id)
            .copied()
    }

    pub async fn is_cloud_peer_online(&self, peer_id: &str) -> bool {
        let ttl = Self::cloud_peer_online_ttl_ms();
        let now = now_unix_ms();
        self.cloud_peer_last_poll_at
            .read()
            .await
            .get(peer_id)
            .is_some_and(|&ts| now.saturating_sub(ts) <= ttl)
    }

    pub async fn desired_listen_addr(&self, port: u16) -> String {
        let cfg = self.config.read().await;
        if cfg.enabled && cfg.listen_mode == FederationListenMode::LanAllInterfaces {
            format!("0.0.0.0:{port}")
        } else {
            format!("127.0.0.1:{port}")
        }
    }

    pub fn lan_urls(&self) -> Vec<String> {
        let port = self.local_port();
        detect_local_lan_ips()
            .into_iter()
            .map(|ip| match ip {
                IpAddr::V4(v4) => format!("http://{v4}:{port}"),
                IpAddr::V6(v6) => format!("http://[{v6}]:{port}"),
            })
            .collect()
    }

    pub fn notify_supervisor(&self) {
        self.supervisor_notify.notify_one();
        self.outbound_worker_notify.notify_waiters();
        self.lan_notify.notify_one();
        self.iroh.notify_reconcile();
    }

    /// Verifies an inbound federation bearer token (shared between HTTP/WS and Iroh ALPN).
    pub async fn verify_inbound_federation_token(
        &self,
        provided_token: &str,
    ) -> Result<crate::auth::FederationCallerIdentity> {
        let trimmed = provided_token.trim();
        if trimmed.is_empty() {
            return Err(FlockError::PermissionDenied(
                "missing federation auth token".to_string(),
            ));
        }
        let cfg = self.config.read().await;
        if !cfg.enabled {
            return Err(FlockError::PermissionDenied(
                "federation is disabled on this node".to_string(),
            ));
        }
        let matched = cfg
            .inbound_tokens
            .iter()
            .find(|entry| crate::auth::constant_time_eq(trimmed, &entry.token))
            .ok_or_else(|| {
                FlockError::PermissionDenied("invalid federation auth token".to_string())
            })?;
        Ok(crate::auth::FederationCallerIdentity {
            token_id: matched.id.clone(),
            label: matched.label.clone(),
            remote_node_id: matched.remote_node_id.clone(),
            scopes: matched.scopes.clone(),
        })
    }

    /// Returns the preferred reachable callback URL to advertise to peers (`external_url`,
    /// or `iroh://<EndpointId>` when Iroh gateway is active).
    pub async fn preferred_callback_url(&self, cfg: &FederationConfig) -> Option<String> {
        if let Some(ref ext) = cfg.external_url {
            return Some(ext.clone());
        }
        if cfg.enabled && cfg.iroh_enabled {
            let snap = self.iroh.status_snapshot(cfg).await;
            if snap.online {
                return snap.iroh_url;
            }
        }
        None
    }

    pub fn notify_local_peers_changed(&self) {
        self.peers_push_notify.notify_one();
    }

    pub async fn update_config(
        &self,
        patch: UpdateFederationConfigRequest,
    ) -> Result<FederationConfigView> {
        let relay_patch = match patch.relay_url {
            Some(s) if s.trim().is_empty() => Some(None),
            Some(s) => Some(Some(federation_relay::validate_config(&self.config_path, &s)?)),
            None => None,
        };
        let (view, was_enabled, prev_mode, now_enabled, now_mode, transport_changed) = {
            let mut current = self.config.write().await;
            // Validate the entire patch before activating a new relay destination.
            let mut cfg = current.clone();
            if let Some(url) = relay_patch {
                cfg.relay_url = url;
            }
            let was_enabled = cfg.enabled;
            let prev_mode = cfg.listen_mode;
            let prev_iroh = (
                cfg.iroh_enabled,
                cfg.iroh_relay_mode,
                cfg.iroh_custom_relay_url.clone(),
            );
            if let Some(name) = patch.display_name {
                let trimmed = name.trim();
                if trimmed.is_empty() {
                    return Err(FlockError::InvalidRequest(
                        "display_name cannot be empty".to_string(),
                    ));
                }
                cfg.display_name = trimmed.to_string();
            }
            if let Some(enabled) = patch.enabled {
                cfg.enabled = enabled;
            }
            if let Some(mode) = patch.listen_mode {
                cfg.listen_mode = mode;
            }
            if let Some(disc) = patch.discoverable {
                cfg.discoverable = disc;
            }
            if let Some(allow_pair) = patch.allow_lan_pairing {
                cfg.allow_lan_pairing = allow_pair;
            }
            if let Some(ext_opt) = patch.external_url {
                match ext_opt {
                    None => cfg.external_url = None,
                    Some(raw) => {
                        let trimmed = raw.trim();
                        if trimmed.is_empty() {
                            cfg.external_url = None;
                        } else if !is_http_federation_url(trimmed) {
                            return Err(FlockError::InvalidRequest(format!(
                                "invalid external_url '{trimmed}'; expected http:// or https://"
                            )));
                        } else {
                            cfg.external_url = Some(normalize_federation_url(trimmed));
                        }
                    }
                }
            }
            if let Some(hosts) = patch.allowed_hosts {
                cfg.allowed_hosts = hosts
                    .into_iter()
                    .map(|h| h.trim().to_ascii_lowercase())
                    .filter(|h| !h.is_empty())
                    .collect();
            }
            if let Some(any_tunnel) = patch.allow_any_tunnel_host {
                cfg.allow_any_tunnel_host = any_tunnel;
            }
            if let Some(allow_verify) = patch.allow_remote_verify_cmd {
                cfg.allow_remote_verify_cmd = allow_verify;
            }
            if let Some(iroh_enabled) = patch.iroh_enabled {
                cfg.iroh_enabled = iroh_enabled;
            }
            if let Some(relay_mode) = patch.iroh_relay_mode {
                cfg.iroh_relay_mode = relay_mode;
            }
            if let Some(allow_query_token_grace) = patch.allow_query_token_grace {
                cfg.allow_query_token_grace = allow_query_token_grace;
            }
            if let Some(allow_unbound) = patch.allow_unbound_node_identity {
                cfg.allow_unbound_node_identity = allow_unbound;
            }
            if let Some(v) = patch.workspace_projection_enabled {
                cfg.workspace_projection_enabled = v;
            }
            if let Some(v) = patch.projection_max_file_bytes {
                cfg.projection_max_file_bytes = v.max(1024);
            }
            if let Some(v) = patch.projection_max_bytes {
                cfg.projection_max_bytes = v.max(1024);
            }
            if let Some(v) = patch.projection_max_total_bytes {
                cfg.projection_max_total_bytes = v.max(1024);
            }
            if let Some(v) = patch.projection_max_file_count {
                cfg.projection_max_file_count = v.max(1);
            }
            if let Some(v) = patch.projection_sandbox_ttl_secs {
                cfg.projection_sandbox_ttl_secs = v.max(60);
            }
            if let Some(v) = patch.projection_auto_apply {
                cfg.projection_auto_apply = v;
            }
            if let Some(custom_relay_opt) = patch.iroh_custom_relay_url {
                match custom_relay_opt {
                    None => cfg.iroh_custom_relay_url = None,
                    Some(raw) => {
                        let trimmed = raw.trim();
                        if trimmed.is_empty() {
                            cfg.iroh_custom_relay_url = None;
                        } else if !is_http_federation_url(trimmed) {
                            return Err(FlockError::InvalidRequest(format!(
                                "invalid iroh_custom_relay_url '{trimmed}'; expected http:// or https://"
                            )));
                        } else {
                            cfg.iroh_custom_relay_url = Some(normalize_federation_url(trimmed));
                        }
                    }
                }
            }
            if cfg.iroh_relay_mode == IrohRelayMode::Custom
                && cfg
                    .iroh_custom_relay_url
                    .as_deref()
                    .is_none_or(|s| s.trim().is_empty())
            {
                return Err(FlockError::InvalidRequest(
                    "iroh_custom_relay_url is required when iroh_relay_mode is 'custom'"
                        .to_string(),
                ));
            }
            let iroh_changed = prev_iroh
                != (
                    cfg.iroh_enabled,
                    cfg.iroh_relay_mode,
                    cfg.iroh_custom_relay_url.clone(),
                );
            save_federation_config(&self.config_path, &cfg)?;
            let changed = iroh_changed || cfg.relay_url != current.relay_url;
            *current = cfg;
            (
                FederationConfigView::from(&*current),
                was_enabled,
                prev_mode,
                current.enabled,
                current.listen_mode,
                changed,
            )
        };

        if was_enabled && !now_enabled {
            let out_drained: Vec<_> = self
                .outbound_conns
                .write()
                .await
                .drain()
                .map(|(_, c)| c)
                .collect();
            for c in out_drained {
                c.fail_all_pending();
                c.close_notify.notify_one();
            }
            let in_drained: Vec<_> = self
                .inbound_conns
                .write()
                .await
                .drain()
                .map(|(_, c)| c)
                .collect();
            for c in in_drained {
                c.fail_all_pending();
                c.close_notify.notify_one();
            }
            for entry in self.hub_runtime.write().await.values_mut() {
                entry.online = false;
            }
            self.notify_supervisor();
        } else if (!was_enabled && now_enabled) || transport_changed {
            self.notify_supervisor();
        }

        let was_lan = was_enabled && prev_mode == FederationListenMode::LanAllInterfaces;
        let now_lan = now_enabled && now_mode == FederationListenMode::LanAllInterfaces;
        let has_bind_error = self.bind_error.read().await.is_some();
        if was_lan != now_lan || (now_lan && has_bind_error) {
            let rebind_tx = self
                .rebind_tx
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clone();
            if let Some(tx) = rebind_tx {
                let (done_tx, done_rx) = oneshot::channel();
                if tx.send(done_tx).is_ok() {
                    let _ = tokio::time::timeout(Duration::from_secs(3), done_rx).await;
                }
            }
        }

        Ok(view)
    }

    pub async fn create_inbound_token(
        &self,
        req: CreateFederationTokenRequest,
    ) -> Result<CreateFederationTokenResponse> {
        let label = req.label.trim();
        if label.is_empty() {
            return Err(FlockError::InvalidRequest(
                "token label cannot be empty".to_string(),
            ));
        }
        let scopes = resolve_requested_federation_scopes(req.scopes, req.preset.as_deref())?;
        let token = generate_federation_token();
        let entry = FederationInboundToken {
            id: format!("ftok-{}", Uuid::new_v4().simple()),
            label: label.to_string(),
            token: token.clone(),
            created_at: now_unix_ms(),
            remote_node_id: req
                .remote_node_id
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string),
            scopes,
        };
        let summary = entry.to_summary();
        let mut cfg = self.config.write().await;
        cfg.inbound_tokens.push(entry);
        save_federation_config(&self.config_path, &cfg)?;
        self.supervisor_notify.notify_one();
        Ok(CreateFederationTokenResponse { summary, token })
    }

    pub async fn add_paired_inbound_token(
        &self,
        label: String,
        token: String,
        remote_node_id: Option<String>,
    ) -> Result<()> {
        let mut cfg = self.config.write().await;
        if let Some(ref node_id) = remote_node_id {
            cfg.inbound_tokens.retain(|t| {
                t.remote_node_id.as_deref() != Some(node_id.as_str())
                    || (!t.label.starts_with("Paired:") && !t.label.starts_with("Pending Pair:"))
            });
        }
        cfg.inbound_tokens.push(FederationInboundToken {
            id: format!("ftok-{}", Uuid::new_v4().simple()),
            label,
            token,
            created_at: now_unix_ms(),
            remote_node_id,
            scopes: vec![FEDERATION_FULL.to_string()],
        });
        save_federation_config(&self.config_path, &cfg)?;
        self.supervisor_notify.notify_one();
        Ok(())
    }

    pub async fn remove_pending_pair_token(&self, token: &str) {
        self.remove_unconfirmed_token(token, "Pending Pair:").await;
    }

    async fn remove_unconfirmed_token(&self, token: &str, label_prefix: &str) {
        let removed_ids: Vec<String> = {
            let mut cfg = self.config.write().await;
            let mut ids = Vec::new();
            cfg.inbound_tokens.retain(|t| {
                if t.token == token && t.label.starts_with(label_prefix) {
                    ids.push(t.id.clone());
                    false
                } else {
                    true
                }
            });
            if !ids.is_empty() {
                let _ = save_federation_config(&self.config_path, &cfg);
            }
            ids
        };
        if !removed_ids.is_empty() {
            self.supervisor_notify.notify_one();
            let mut inbound = self.inbound_conns.write().await;
            let keys: Vec<String> = inbound
                .iter()
                .filter(|(_, c)| {
                    c.token_id
                        .as_deref()
                        .is_some_and(|tid| removed_ids.iter().any(|r| r == tid))
                })
                .map(|(k, _)| k.clone())
                .collect();
            for k in keys {
                if let Some(conn) = inbound.remove(&k) {
                    conn.fail_all_pending();
                    conn.close_notify.notify_one();
                }
            }
        }
    }

    pub fn is_inbound_token_active_sync(&self, token_id: &str) -> Option<bool> {
        self.config
            .try_read()
            .ok()
            .map(|cfg| cfg.inbound_tokens.iter().any(|t| t.id == token_id))
    }

    pub async fn revoke_inbound_token(&self, token_id: &str) -> Result<bool> {
        let (removed, removed_node_id) = {
            let mut cfg = self.config.write().await;
            let node_id = cfg
                .inbound_tokens
                .iter()
                .find(|t| t.id == token_id)
                .and_then(|t| t.remote_node_id.clone());
            let before = cfg.inbound_tokens.len();
            cfg.inbound_tokens.retain(|t| t.id != token_id);
            let removed = cfg.inbound_tokens.len() < before;
            if removed {
                save_federation_config(&self.config_path, &cfg)?;
            }
            (removed, node_id)
        };
        if removed {
            self.supervisor_notify.notify_one();
            crate::workspace_sync::purge_buffers_for_revoked_caller(
                Some(token_id),
                removed_node_id.as_deref(),
            );
            let mut dropped_nodes = Vec::new();
            {
                let mut inbound = self.inbound_conns.write().await;
                let keys: Vec<String> = inbound
                    .iter()
                    .filter(|(_, c)| c.token_id.as_deref() == Some(token_id))
                    .map(|(k, _)| k.clone())
                    .collect();
                for k in keys {
                    if let Some(conn) = inbound.remove(&k) {
                        conn.fail_all_pending();
                        conn.close_notify.notify_one();
                        dropped_nodes.push(k);
                    }
                }
            }
            if !dropped_nodes.is_empty() {
                let out_conns = self.outbound_conns.read().await;
                let mut rt = self.hub_runtime.write().await;
                for (hub_id, entry) in rt.iter_mut() {
                    if entry
                        .remote_node_id
                        .as_deref()
                        .is_some_and(|nid| dropped_nodes.iter().any(|d| d == nid))
                        && out_conns
                            .get(hub_id)
                            .is_none_or(|c| c.disconnected.load(Ordering::Acquire))
                    {
                        entry.online = false;
                    }
                }
            }
        }
        Ok(removed)
    }

    pub async fn is_remote_node_trusted(&self, remote_node_id: &str) -> bool {
        let cfg = self.config.read().await;
        if !cfg.enabled {
            return false;
        }
        cfg.inbound_tokens
            .iter()
            .any(|t| t.remote_node_id.as_deref() == Some(remote_node_id))
    }

    pub async fn build_node_info(&self, state: &HubState) -> FederationNodeInfo {
        let cfg = self.config.read().await.clone();
        let local_peers = build_local_peer_descriptors(state).await;
        let iroh_snap = self.iroh.status_snapshot(&cfg).await;
        FederationNodeInfo {
            node_id: cfg.node_id,
            display_name: cfg.display_name,
            os: std::env::consts::OS.to_string(),
            version: env!("CARGO_PKG_VERSION").to_string(),
            listen_mode: cfg.listen_mode,
            allow_lan_pairing: cfg.allow_lan_pairing,
            external_url: cfg.external_url,
            lan_urls: self.lan_urls(),
            iroh_endpoint_id: iroh_snap.endpoint_id,
            iroh_url: iroh_snap.iroh_url,
            iroh_home_relay: iroh_snap.home_relay,
            cloud_skill_url: Some("/api/v1/federation/skill".to_string()),
            peer_count: local_peers.len(),
        }
    }

    pub async fn list_hub_summaries(&self, state: &HubState) -> Result<Vec<RemoteHubSummary>> {
        let hubs = state.store.list_remote_hubs()?;
        let rt_map = self.hub_runtime.read().await;
        let out_conns = self.outbound_conns.read().await;
        let in_conns = self.inbound_conns.read().await;

        let mut out = Vec::with_capacity(hubs.len());
        for hub in hubs {
            let rt = rt_map.get(&hub.id).cloned().unwrap_or_default();
            let ws_conn = out_conns.get(&hub.id).or_else(|| {
                hub.remote_node_id
                    .as_deref()
                    .and_then(|nid| in_conns.get(nid))
            });
            let ws_online = ws_conn.is_some_and(|c| !c.disconnected.load(Ordering::Acquire));
            let latency_ms = ws_conn.and_then(|c| c.latency_ms()).or(rt.latency_ms);
            let live_transport_kind = match ws_conn {
                Some(c) => c.transport_kind().await,
                None => None,
            };
            let transport_kind = live_transport_kind.or(rt.transport_kind);
            let online = hub.enabled && (ws_online || rt.online);
            out.push(RemoteHubSummary {
                id: hub.id.clone(),
                remote_node_id: hub.remote_node_id.clone().or(rt.remote_node_id),
                display_name: hub.display_name.clone(),
                os: hub.os.clone().or(rt.os),
                url: hub.url.clone(),
                fallback_urls: hub.fallback_urls.clone(),
                has_token: !hub.auth_token.trim().is_empty(),
                token_preview: redact_token_preview(&hub.auth_token),
                peer_prefix: hub.peer_prefix.clone(),
                mode: hub.mode,
                enabled: hub.enabled,
                auto_sync_peers: hub.auto_sync_peers,
                exposed_remote_peers: hub.exposed_remote_peers.clone(),
                online,
                connected_url: rt
                    .connected_url
                    .or_else(|| ws_conn.and_then(|c| c.connected_url.clone())),
                transport_kind,
                latency_ms,
                remote_peers: rt.remote_peers,
                last_seen_at: hub.last_seen_at.or(rt.last_seen_at),
                last_error: rt.last_error.or(hub.last_error),
                created_at: hub.created_at,
                updated_at: hub.updated_at,
            });
        }
        Ok(out)
    }

    pub async fn list_discovered_lan_nodes(&self, state: &HubState) -> Vec<DiscoveredLanNode> {
        let now = now_unix_ms();
        let hubs = state.store.list_remote_hubs().unwrap_or_default();
        let paired_ids: HashSet<String> = hubs
            .iter()
            .filter_map(|h| h.remote_node_id.clone())
            .collect();
        let mut guard = self.discovered_lan.write().await;
        guard.retain(|_, n| now - n.last_seen_at <= LAN_NODE_TTL_MS);
        let mut list: Vec<DiscoveredLanNode> = guard
            .values()
            .cloned()
            .map(|mut n| {
                n.already_paired = paired_ids.contains(&n.node_id);
                n
            })
            .collect();
        list.sort_by(|a, b| a.display_name.cmp(&b.display_name).then_with(|| a.node_id.cmp(&b.node_id)));
        list
    }

    pub async fn build_status_response(&self, state: &HubState) -> Result<FederationStatusResponse> {
        let cfg = self.config.read().await.clone();
        let bind_addr = self.bind_addr.read().await.clone();
        let hubs = self.list_hub_summaries(state).await?;
        let discovered_lan_nodes = self.list_discovered_lan_nodes(state).await;
        let pending_pair_requests = state
            .store
            .list_pair_requests(Some(PairRequestStatus::Pending))?;
        let bind_error = self.bind_error.read().await.clone();
        let iroh_snap = self.iroh.status_snapshot(&cfg).await;
        Ok(FederationStatusResponse {
            config: FederationConfigView::from(&cfg),
            bind_addr,
            lan_urls: self.lan_urls(),
            discovery_port: flock_discovery_port(),
            hubs,
            discovered_lan_nodes,
            pending_pair_requests,
            bind_error,
            iroh_endpoint_id: iroh_snap.endpoint_id,
            iroh_url: iroh_snap.iroh_url,
            iroh_home_relay: iroh_snap.home_relay,
            iroh_online: iroh_snap.online,
            iroh_error: iroh_snap.error,
            iroh_module_installed: iroh_snap.module_installed,
            iroh_module_path: iroh_snap.module_path,
            iroh_module_version: iroh_snap.module_version,
            iroh_module_downloading: iroh_snap.module_downloading,
            iroh_module_download_progress: iroh_snap.module_download_progress,
            iroh_module_download_error: iroh_snap.module_download_error,
            iroh_module_update_available: iroh_snap.iroh_module_update_available,
            iroh_module_latest_version: iroh_snap.iroh_module_latest_version,
        })
    }

    pub async fn is_remote_peer_online(&self, peer: &PeerProfile) -> bool {
        if let PeerEndpoint::Remote {
            remote_hub_id: Some(hub_id),
            remote_peer_id,
            ..
        } = &peer.endpoint
        {
            let rt_map = self.hub_runtime.read().await;
            let out_conns = self.outbound_conns.read().await;
            let in_conns = self.inbound_conns.read().await;
            let out_ws = out_conns
                .get(hub_id)
                .is_some_and(|c| !c.disconnected.load(Ordering::Acquire));
            let in_ws = rt_map
                .get(hub_id)
                .and_then(|r| r.remote_node_id.as_deref())
                .is_some_and(|nid| {
                    in_conns
                        .get(nid)
                        .is_some_and(|c| !c.disconnected.load(Ordering::Acquire))
                });
            let ws_online = out_ws || in_ws;
            let Some(rt) = rt_map.get(hub_id) else {
                return ws_online;
            };
            if !ws_online && !rt.online {
                return false;
            }
            let target_rpid = remote_peer_id
                .as_deref()
                .unwrap_or_else(|| strip_peer_prefix(&peer.id));
            if rt.remote_peers.is_empty() {
                return true;
            }
            return rt
                .remote_peers
                .iter()
                .find(|rp| rp.id == target_rpid)
                .is_some_and(|rp| rp.online);
        }

        // Legacy standalone remote peer (no remote_hub_id)
        let guard = self.standalone_online.read().await;
        if let Some((online, _)) = guard.get(&peer.id) {
            return *online;
        }
        false
    }

    pub async fn remote_peer_capabilities(&self, peer: &PeerProfile) -> (InboundMode, bool, bool, usize) {
        if let PeerEndpoint::Remote {
            remote_hub_id: Some(hub_id),
            remote_peer_id,
            ..
        } = &peer.endpoint
        {
            let rt_map = self.hub_runtime.read().await;
            let out_conns = self.outbound_conns.read().await;
            let in_conns = self.inbound_conns.read().await;
            let out_ws = out_conns
                .get(hub_id)
                .is_some_and(|c| !c.disconnected.load(Ordering::Acquire));
            let in_ws = rt_map
                .get(hub_id)
                .and_then(|r| r.remote_node_id.as_deref())
                .is_some_and(|nid| {
                    in_conns
                        .get(nid)
                        .is_some_and(|c| !c.disconnected.load(Ordering::Acquire))
                });
            let ws_online = out_ws || in_ws;
            if let Some(rt) = rt_map.get(hub_id) {
                let target_rpid = remote_peer_id
                    .as_deref()
                    .unwrap_or_else(|| strip_peer_prefix(&peer.id));
                if let Some(rp) = rt.remote_peers.iter().find(|r| r.id == target_rpid) {
                    let reachable = (ws_online || rt.online) && rp.online && rp.can_be_called;
                    return (rp.inbound_mode, reachable, false, rp.active_sessions);
                }
                let reachable = ws_online || rt.online;
                return (InboundMode::PushCli, reachable, false, 0);
            }
            return (InboundMode::PushCli, ws_online, false, 0);
        }
        (InboundMode::PushCli, true, false, 0)
    }

    pub async fn resolve_hub_for_peer(
        &self,
        state: &HubState,
        peer: &PeerProfile,
    ) -> Option<RemoteHubRecord> {
        if let PeerEndpoint::Remote {
            remote_hub_id: Some(ref hub_id),
            ..
        } = peer.endpoint
        {
            return state.store.get_remote_hub(hub_id).ok().flatten();
        }
        None
    }

    pub async fn get_active_conn_for_hub(&self, hub: &RemoteHubRecord) -> Option<Arc<FederationLinkConn>> {
        {
            let out = self.outbound_conns.read().await;
            if let Some(c) = out.get(&hub.id)
                && !c.disconnected.load(Ordering::Acquire)
            {
                return Some(Arc::clone(c));
            }
        }
        let remote_node_id = match hub.remote_node_id.clone() {
            Some(nid) => Some(nid),
            None => self
                .hub_runtime
                .read()
                .await
                .get(&hub.id)
                .and_then(|r| r.remote_node_id.clone()),
        };
        if let Some(ref node_id) = remote_node_id {
            let inbound = self.inbound_conns.read().await;
            if let Some(c) = inbound.get(node_id)
                && !c.disconnected.load(Ordering::Acquire)
            {
                return Some(Arc::clone(c));
            }
        }
        None
    }

    /// Returns an active link for `hub`, or—when the hub relies on Iroh or a relay and the persistent
    /// outbound worker is still connecting/reconnecting—nudges the supervisor and briefly awaits
    /// link establishment before falling back.
    async fn acquire_active_conn_for_hub(
        &self,
        hub: &RemoteHubRecord,
        timeout: Duration,
    ) -> Option<Arc<FederationLinkConn>> {
        if let Some(conn) = self.get_active_conn_for_hub(hub).await {
            return Some(conn);
        }
        let has_iroh =
            is_iroh_url(&hub.url) || hub.fallback_urls.iter().any(|u| is_iroh_url(u));
        if !hub.enabled || (!has_iroh && self.config.read().await.relay_url.is_none()) {
            return None;
        }
        self.notify_supervisor();
        let wait_cap = timeout.min(Duration::from_secs(5));
        let deadline = tokio::time::Instant::now() + wait_cap;
        while tokio::time::Instant::now() < deadline {
            tokio::time::sleep(Duration::from_millis(35)).await;
            if let Some(conn) = self.get_active_conn_for_hub(hub).await {
                return Some(conn);
            }
        }
        self.get_active_conn_for_hub(hub).await
    }

    pub async fn get_active_conn_for_node(&self, node_id: &str, state: &HubState) -> Option<Arc<FederationLinkConn>> {
        {
            let inbound = self.inbound_conns.read().await;
            if let Some(c) = inbound.get(node_id)
                && !c.disconnected.load(Ordering::Acquire)
            {
                return Some(Arc::clone(c));
            }
        }
        if let Ok(Some(hub)) = state.store.get_remote_hub_by_node_id(node_id) {
            let out = self.outbound_conns.read().await;
            if let Some(c) = out.get(&hub.id)
                && !c.disconnected.load(Ordering::Acquire)
            {
                return Some(Arc::clone(c));
            }
        }
        if let Ok(Some(hub)) = state.store.get_remote_hub(node_id) {
            let out = self.outbound_conns.read().await;
            if let Some(c) = out.get(&hub.id)
                && !c.disconnected.load(Ordering::Acquire)
            {
                return Some(Arc::clone(c));
            }
        }
        None
    }

    pub async fn rpc_to_hub(
        &self,
        state: &HubState,
        hub: &RemoteHubRecord,
        method: &str,
        http_path: &str,
        payload: &Value,
        timeout: Duration,
    ) -> Result<Value> {
        if !hub.enabled {
            return Err(FlockError::InvalidRequest(format!(
                "remote hub '{}' is disabled",
                hub.display_name
            )));
        }
        let mut ws_transport_err: Option<FlockError> = None;
        if let Some(conn) = self.acquire_active_conn_for_hub(hub, timeout).await {
            match conn
                .send_rpc_classified(method, payload.clone(), timeout)
                .await
            {
                Ok(val) => return Ok(val),
                Err(WsRpcError::Remote(err)) => return Err(err),
                Err(WsRpcError::Timeout(err)) => {
                    let stale_ms =
                        now_unix_ms().saturating_sub(conn.last_inbound_ms.load(Ordering::Relaxed));
                    let suspected_half_open = stale_ms >= HALF_OPEN_INBOUND_STALE_MS;
                    if suspected_half_open {
                        // Trigger immediate teardown & reconnect so subsequent RPCs do not pile up
                        // on a half-open socket waiting for the next keepalive watchdog cycle.
                        tracing::warn!(
                            hub = %hub.display_name,
                            method = %method,
                            stale_ms = stale_ms,
                            "federation RPC timed out on stale link; forcing reconnect"
                        );
                        conn.fail_all_pending();
                        conn.close_notify.notify_one();
                        self.evict_dead_conn(hub, &conn).await;
                        self.notify_supervisor();
                        if is_idempotent_read_rpc(method) {
                            ws_transport_err = Some(err);
                        } else {
                            return Err(err);
                        }
                    } else if !conn.disconnected.load(Ordering::Acquire) {
                        return Err(err);
                    } else {
                        ws_transport_err = Some(err);
                    }
                }
                Err(WsRpcError::Transport(err)) => {
                    if conn.disconnected.load(Ordering::Acquire) {
                        self.evict_dead_conn(hub, &conn).await;
                        self.notify_supervisor();
                    }
                    ws_transport_err = Some(err);
                }
            }
        }
        self.http_post_hub(&state.http_client, hub, http_path, payload, timeout)
            .await
            .map_err(|http_err| match ws_transport_err {
                Some(ws_err) => merge_ws_and_http_fallback_error(ws_err, http_err),
                None => http_err,
            })
    }

    async fn evict_dead_conn(&self, hub: &RemoteHubRecord, conn: &FederationLinkConn) {
        {
            let mut out = self.outbound_conns.write().await;
            if out.get(&hub.id).is_some_and(|c| c.conn_id == conn.conn_id) {
                out.remove(&hub.id);
            }
        }
        let nid = conn
            .remote_node_id
            .read()
            .await
            .clone()
            .or_else(|| hub.remote_node_id.clone());
        if let Some(ref node_id) = nid {
            let mut inbound = self.inbound_conns.write().await;
            if inbound
                .get(node_id)
                .is_some_and(|c| c.conn_id == conn.conn_id)
            {
                inbound.remove(node_id);
            }
        }
    }

    pub async fn http_post_hub(
        &self,
        client: &reqwest::Client,
        hub: &RemoteHubRecord,
        path: &str,
        payload: &Value,
        timeout: Duration,
    ) -> Result<Value> {
        let candidates: Vec<String> = self
            .ordered_candidate_urls(hub)
            .await
            .into_iter()
            .filter(|u| is_http_federation_url(u))
            .collect();
        let mut last_err = String::from("no HTTP candidate URL");
        for base in candidates {
            let url = format!("{}{path}", base.trim_end_matches('/'));
            let mut req = client.post(&url).json(payload).timeout(timeout);
            if !hub.auth_token.trim().is_empty() {
                req = req.bearer_auth(hub.auth_token.trim());
            }
            match req.send().await {
                Ok(resp) if resp.status().is_success() => {
                    let val = resp.json::<Value>().await.map_err(|e| {
                        FlockError::Internal(format!("invalid JSON from remote hub {url}: {e}"))
                    })?;
                    return Ok(val);
                }
                Ok(resp) => {
                    let st = resp.status();
                    let body = resp.text().await.unwrap_or_default();
                    last_err = format!("HTTP {st} from {url}: {body}");
                    if st == StatusCode::FORBIDDEN && body.contains("forbidden Host header") {
                        continue;
                    }
                    if st == StatusCode::NOT_FOUND {
                        return Err(FlockError::NotFound(last_err));
                    }
                    if st == StatusCode::BAD_REQUEST {
                        return Err(FlockError::InvalidRequest(last_err));
                    }
                    if st == StatusCode::UNAUTHORIZED || st == StatusCode::FORBIDDEN {
                        return Err(FlockError::PermissionDenied(last_err));
                    }
                }
                Err(e) => {
                    last_err = format!("request to {url} failed: {e}");
                }
            }
        }
        Err(FlockError::Internal(last_err))
    }

    pub async fn http_get_hub(
        &self,
        client: &reqwest::Client,
        hub: &RemoteHubRecord,
        path: &str,
        timeout: Duration,
    ) -> Result<(String, Value)> {
        let candidates: Vec<String> = self
            .ordered_candidate_urls(hub)
            .await
            .into_iter()
            .filter(|u| is_http_federation_url(u))
            .collect();
        let mut last_err = String::from("no HTTP candidate URL");
        for base in candidates {
            let url = format!("{}{path}", base.trim_end_matches('/'));
            let mut req = client.get(&url).timeout(timeout);
            if !hub.auth_token.trim().is_empty() {
                req = req.bearer_auth(hub.auth_token.trim());
            }
            match req.send().await {
                Ok(resp) if resp.status().is_success() => {
                    let val = resp.json::<Value>().await.map_err(|e| {
                        FlockError::Internal(format!("invalid JSON from remote hub {url}: {e}"))
                    })?;
                    return Ok((base, val));
                }
                Ok(resp) => {
                    let st = resp.status();
                    let body = resp.text().await.unwrap_or_default();
                    last_err = format!("HTTP {st} from {url}: {body}");
                    if st == StatusCode::FORBIDDEN && body.contains("forbidden Host header") {
                        continue;
                    }
                    if st == StatusCode::NOT_FOUND {
                        return Err(FlockError::NotFound(last_err));
                    }
                    if st == StatusCode::BAD_REQUEST {
                        return Err(FlockError::InvalidRequest(last_err));
                    }
                    if st == StatusCode::UNAUTHORIZED || st == StatusCode::FORBIDDEN {
                        return Err(FlockError::PermissionDenied(last_err));
                    }
                }
                Err(e) => {
                    last_err = format!("request to {url} failed: {e}");
                }
            }
        }
        Err(FlockError::Internal(last_err))
    }

    pub async fn http_post_bytes_hub(
        &self,
        client: &reqwest::Client,
        hub: &RemoteHubRecord,
        path: &str,
        body: Vec<u8>,
        timeout: Duration,
    ) -> Result<Value> {
        let candidates: Vec<String> = self
            .ordered_candidate_urls(hub)
            .await
            .into_iter()
            .filter(|u| is_http_federation_url(u))
            .collect();
        let mut last_err = String::from("no HTTP candidate URL");
        for base in candidates {
            let url = format!("{}{path}", base.trim_end_matches('/'));
            let mut req = client
                .post(&url)
                .header(reqwest::header::CONTENT_TYPE, "application/octet-stream")
                .body(body.clone())
                .timeout(timeout);
            if !hub.auth_token.trim().is_empty() {
                req = req.bearer_auth(hub.auth_token.trim());
            }
            match req.send().await {
                Ok(resp) if resp.status().is_success() => {
                    return resp.json::<Value>().await.map_err(|e| {
                        FlockError::Internal(format!("invalid JSON from remote hub {url}: {e}"))
                    });
                }
                Ok(resp) => {
                    let st = resp.status();
                    let text = resp.text().await.unwrap_or_default();
                    last_err = format!("HTTP {st} from {url}: {text}");
                    if st == StatusCode::NOT_FOUND || st == StatusCode::METHOD_NOT_ALLOWED {
                        return Err(FlockError::NotFound(format!(
                            "remote hub does not support workspace projection endpoint {url}: {last_err}"
                        )));
                    }
                    if st == StatusCode::UNAUTHORIZED || st == StatusCode::FORBIDDEN {
                        return Err(FlockError::PermissionDenied(last_err));
                    }
                    if st == StatusCode::BAD_REQUEST {
                        return Err(FlockError::InvalidRequest(last_err));
                    }
                }
                Err(e) => {
                    last_err = format!("request to {url} failed: {e}");
                }
            }
        }
        Err(FlockError::Internal(last_err))
    }

    pub async fn http_get_bytes_hub(
        &self,
        client: &reqwest::Client,
        hub: &RemoteHubRecord,
        path: &str,
        timeout: Duration,
    ) -> Result<Vec<u8>> {
        let candidates: Vec<String> = self
            .ordered_candidate_urls(hub)
            .await
            .into_iter()
            .filter(|u| is_http_federation_url(u))
            .collect();
        let mut last_err = String::from("no HTTP candidate URL");
        for base in candidates {
            let url = format!("{}{path}", base.trim_end_matches('/'));
            let mut req = client.get(&url).timeout(timeout);
            if !hub.auth_token.trim().is_empty() {
                req = req.bearer_auth(hub.auth_token.trim());
            }
            match req.send().await {
                Ok(resp) if resp.status().is_success() => {
                    let bytes = resp.bytes().await.map_err(|e| {
                        FlockError::Internal(format!("failed reading bytes from {url}: {e}"))
                    })?;
                    return Ok(bytes.to_vec());
                }
                Ok(resp) => {
                    let st = resp.status();
                    let text = resp.text().await.unwrap_or_default();
                    last_err = format!("HTTP {st} from {url}: {text}");
                    if st == StatusCode::NOT_FOUND || st == StatusCode::METHOD_NOT_ALLOWED {
                        return Err(FlockError::NotFound(format!(
                            "remote hub does not support workspace projection endpoint {url}: {last_err}"
                        )));
                    }
                    if st == StatusCode::UNAUTHORIZED || st == StatusCode::FORBIDDEN {
                        return Err(FlockError::PermissionDenied(last_err));
                    }
                }
                Err(e) => {
                    last_err = format!("request to {url} failed: {e}");
                }
            }
        }
        Err(FlockError::Internal(last_err))
    }

    pub async fn ordered_candidate_urls(&self, hub: &RemoteHubRecord) -> Vec<String> {
        let mut configured = Vec::new();
        for raw in std::iter::once(&hub.url).chain(hub.fallback_urls.iter()) {
            let norm = normalize_federation_url(raw);
            if is_valid_federation_url(&norm) && !configured.contains(&norm) {
                configured.push(norm);
            }
        }
        // A locally configured relay also covers already paired hubs. Keep
        // direct candidates first and never expose the relay to HTTP fallback.
        let cfg = self.config.read().await;
        if cfg.enabled
            && let Some(origin) = &cfg.relay_url
            && relay_origin(origin).is_some()
            && !configured.contains(origin)
            && federation_relay::valid_secret(&hub.auth_token, false)
        {
            configured.push(origin.clone());
        }
        drop(cfg);
        let mut urls = Vec::with_capacity(configured.len());
        if let Some(rt) = self.hub_runtime.read().await.get(&hub.id)
            && let Some(ref conn_url) = rt.connected_url
        {
            let norm_conn = normalize_federation_url(conn_url);
            // Only prioritize a previously connected URL if it is still configured on this hub.
            if configured.contains(&norm_conn) {
                urls.push(norm_conn);
            }
        }
        for u in configured {
            if !urls.contains(&u) {
                urls.push(u);
            }
        }
        urls
    }

    pub async fn probe_and_sync_hub(
        &self,
        state: &Arc<HubState>,
        hub_id: &str,
    ) -> Result<FederationTestResult> {
        let Some(mut hub) = state.store.get_remote_hub(hub_id)? else {
            return Err(FlockError::NotFound(format!("unknown remote hub '{hub_id}'")));
        };
        let started = Instant::now();
        let mut ws_pair: Option<(String, Option<String>, Value, Value)> = None;
        let active = if self.config.read().await.relay_url.is_some() {
            self.acquire_active_conn_for_hub(&hub, Duration::from_secs(5)).await
        } else {
            self.get_active_conn_for_hub(&hub).await
        };
        if let Some(conn) = active
            && let Ok(info_val) = conn.send_rpc("info", json!({}), Duration::from_secs(6)).await
            && let Ok(peers_val) = conn
                .send_rpc("get_peers", json!({}), Duration::from_secs(6))
                .await
        {
            let conn_url = conn
                .connected_url
                .clone()
                .unwrap_or_else(|| "ws://inbound".to_string());
            let tk = conn.transport_kind().await;
            ws_pair = Some((conn_url, tk, info_val, peers_val));
        }

        let (connected_url, transport_kind, info_val, ws_peers_val) = match ws_pair {
            Some((conn_url, tk, info_val, peers_val)) => (conn_url, tk, info_val, Some(peers_val)),
            None => {
                let candidates = self.ordered_candidate_urls(&hub).await;
                let mut iroh_probe_ok: Option<(String, Option<String>, Value, Value)> = None;
                let mut iroh_last_err = candidates.iter().any(|u| relay_origin(u).is_some())
                    .then(|| "no active WSS relay link; check both relay configurations".to_string());
                for cand in candidates.iter().filter(|u| is_iroh_url(u)) {
                    match self
                        .iroh
                        .probe_over_iroh(state, cand, &hub.auth_token)
                        .await
                    {
                        Ok((u, tk, info_v, peers_v)) => {
                            iroh_probe_ok = Some((u, Some(tk), info_v, peers_v));
                            break;
                        }
                        Err(e) => {
                            iroh_last_err = Some(e.to_string());
                        }
                    }
                }
                if let Some((u, tk, info_v, peers_v)) = iroh_probe_ok {
                    (u, tk, info_v, Some(peers_v))
                } else if candidates.iter().any(|u| is_http_federation_url(u)) {
                    match self
                        .http_get_hub(
                            &state.http_client,
                            &hub,
                            "/api/v1/federation/info",
                            Duration::from_secs(6),
                        )
                        .await
                    {
                        Ok((u, v)) => (u, Some("ws".to_string()), v, None),
                        Err(http_err) => {
                            let msg = match iroh_last_err {
                                Some(ie) => format!("{ie}; HTTP fallback: {http_err}"),
                                None => http_err.to_string(),
                            };
                            let _ = state.store.update_remote_hub_status(
                                &hub.id,
                                None,
                                None,
                                None,
                                Some(&msg),
                            );
                            {
                                let mut rt = self.hub_runtime.write().await;
                                let entry = rt.entry(hub.id.clone()).or_default();
                                entry.online = false;
                                entry.last_error = Some(msg.clone());
                            }
                            state.broadcast_ui(WsUiEvent::FederationUpdated);
                            return Ok(FederationTestResult {
                                ok: false,
                                connected_url: None,
                                transport_kind: None,
                                latency_ms: None,
                                node_info: None,
                                remote_peers: Vec::new(),
                                error: Some(msg),
                            });
                        }
                    }
                } else {
                    let msg = iroh_last_err.unwrap_or_else(|| "no reachable candidate URL".to_string());
                    let _ = state.store.update_remote_hub_status(
                        &hub.id,
                        None,
                        None,
                        None,
                        Some(&msg),
                    );
                    {
                        let mut rt = self.hub_runtime.write().await;
                        let entry = rt.entry(hub.id.clone()).or_default();
                        entry.online = false;
                        entry.last_error = Some(msg.clone());
                    }
                    state.broadcast_ui(WsUiEvent::FederationUpdated);
                    return Ok(FederationTestResult {
                        ok: false,
                        connected_url: None,
                        transport_kind: None,
                        latency_ms: None,
                        node_info: None,
                        remote_peers: Vec::new(),
                        error: Some(msg),
                    });
                }
            }
        };

        let latency_ms = started.elapsed().as_millis() as u64;
        let node_info: FederationNodeInfo = serde_json::from_value(info_val).map_err(|e| {
            FlockError::Internal(format!("invalid node info payload from remote hub: {e}"))
        })?;

        let peers_val = match ws_peers_val {
            Some(v) => v,
            None => {
                self.http_get_hub(
                    &state.http_client,
                    &hub,
                    "/api/v1/federation/peers",
                    Duration::from_secs(6),
                )
                .await?
                .1
            }
        };
        let remote_peers: Vec<RemotePeerDescriptor> = peers_val
            .get("peers")
            .cloned()
            .map(serde_json::from_value)
            .transpose()
            .map_err(|e| FlockError::Internal(format!("invalid remote peers payload: {e}")))?
            .unwrap_or_default();

        let now = now_unix_ms();
        hub.remote_node_id = Some(node_info.node_id.clone());
        hub.os = Some(node_info.os.clone());
        let _ = state.store.update_remote_hub_status(
            &hub.id,
            Some(&node_info.node_id),
            Some(&node_info.os),
            Some(now),
            None,
        );

        {
            let mut rt = self.hub_runtime.write().await;
            rt.insert(
                hub.id.clone(),
                HubRuntimeState {
                    online: true,
                    connected_url: Some(connected_url.clone()),
                    transport_kind: transport_kind.clone(),
                    latency_ms: Some(latency_ms),
                    remote_peers: remote_peers.clone(),
                    remote_node_id: Some(node_info.node_id.clone()),
                    os: Some(node_info.os.clone()),
                    last_seen_at: Some(now),
                    last_error: None,
                },
            );
        }

        if hub.auto_sync_peers {
            self.sync_remote_peers_to_store(state, &hub, &remote_peers)
                .await;
        }
        state.broadcast_ui(WsUiEvent::FederationUpdated);

        Ok(FederationTestResult {
            ok: true,
            connected_url: Some(connected_url),
            transport_kind,
            latency_ms: Some(latency_ms),
            node_info: Some(node_info),
            remote_peers,
            error: None,
        })
    }

    pub async fn sync_remote_peers_to_store(
        &self,
        state: &HubState,
        hub: &RemoteHubRecord,
        remote_peers: &[RemotePeerDescriptor],
    ) {
        let prefix = normalize_peer_prefix(&hub.peer_prefix);
        let existing_peers = state.store.list_peers().unwrap_or_default();
        let allowed_set: Option<HashSet<&str>> = hub
            .exposed_remote_peers
            .as_ref()
            .map(|list| list.iter().map(String::as_str).collect());

        let mut desired_ids = HashSet::new();
        for rp in remote_peers {
            if let Some(ref allow) = allowed_set
                && !allow.contains(rp.id.as_str())
            {
                continue;
            }
            let local_id = format!("{prefix}:{}", rp.id);
            desired_ids.insert(local_id.clone());

            let existing = existing_peers.iter().find(|p| p.id == local_id);
            let mut perms = existing
                .map(|e| e.permissions.clone())
                .unwrap_or_default();
            if existing.is_none() {
                perms.can_be_called = rp.can_be_called;
            }

            // Build non-conflicting prefixed aliases
            let mut aliases = Vec::new();
            for a in &rp.aliases {
                let candidate = format!("{prefix}:{}", a.trim().trim_start_matches('@'));
                let conflicts = existing_peers.iter().any(|other| {
                    other.id != local_id
                        && (other.id.eq_ignore_ascii_case(&candidate)
                            || other
                                .aliases
                                .iter()
                                .any(|oa| oa.eq_ignore_ascii_case(&candidate)))
                });
                if !conflicts && !aliases.iter().any(|x: &String| x.eq_ignore_ascii_case(&candidate)) {
                    aliases.push(candidate);
                }
            }

            let display_name = if let Some(ex) = existing {
                if ex.display_name.trim().is_empty() {
                    format!("{} ({})", rp.display_name, hub.display_name)
                } else {
                    ex.display_name.clone()
                }
            } else {
                format!("{} ({})", rp.display_name, hub.display_name)
            };

            let profile = PeerProfile {
                id: local_id.clone(),
                display_name,
                aliases,
                harness_kind: HarnessKind::Remote,
                capabilities: if rp.capabilities.is_empty() {
                    vec!["chat".to_string()]
                } else {
                    rp.capabilities.clone()
                },
                description: if rp.description.trim().is_empty() {
                    format!("Remote peer '{}' on {}", rp.id, hub.display_name)
                } else {
                    rp.description.clone()
                },
                endpoint: PeerEndpoint::Remote {
                    url: hub.url.clone(),
                    auth_ref: None,
                    remote_hub_id: Some(hub.id.clone()),
                    remote_peer_id: Some(rp.id.clone()),
                    remote_harness_kind: Some(rp.harness_kind),
                },
                permissions: perms,
            };

            if state.store.upsert_peer(&profile).is_ok() {
                state.broadcast_peer_update(&local_id).await;
            }
        }

        // Remove stale synced peers belonging to this hub that were removed remotely
        for old in existing_peers {
            if let PeerEndpoint::Remote {
                remote_hub_id: Some(ref hid),
                ..
            } = old.endpoint
                && hid == &hub.id
                && !desired_ids.contains(&old.id)
            {
                let _ = state.store.delete_peer(&old.id);
            }
        }
    }

    pub async fn create_remote_hub(
        &self,
        state: &Arc<HubState>,
        req: CreateRemoteHubRequest,
    ) -> Result<RemoteHubSummary> {
        let name = req.display_name.trim();
        if name.is_empty() {
            return Err(FlockError::InvalidRequest(
                "display_name cannot be empty".to_string(),
            ));
        }
        if !is_valid_federation_url(&req.url) {
            return Err(FlockError::InvalidRequest(format!(
                "invalid remote hub URL '{}'",
                req.url
            )));
        }
        let fallback_urls: Vec<String> = req
            .fallback_urls
            .into_iter()
            .map(|u| normalize_federation_url(&u))
            .filter(|u| is_valid_federation_url(u))
            .collect();
        let token = req.auth_token.trim().to_string();
        if token.is_empty() {
            return Err(FlockError::InvalidRequest(
                "auth_token cannot be empty for manual remote hub".to_string(),
            ));
        }
        let raw_prefix = req
            .peer_prefix
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(name);
        let peer_prefix = ensure_unique_peer_prefix(state, raw_prefix, None)?;

        let now = now_unix_ms();
        let hub = RemoteHubRecord {
            id: format!("hub-{}", Uuid::new_v4().simple()),
            remote_node_id: None,
            display_name: name.to_string(),
            os: None,
            url: normalize_federation_url(&req.url),
            fallback_urls,
            auth_token: token,
            peer_prefix,
            mode: RemoteHubMode::Manual,
            enabled: req.enabled,
            auto_sync_peers: req.auto_sync_peers,
            exposed_remote_peers: req.exposed_remote_peers,
            last_seen_at: None,
            last_error: None,
            created_at: now,
            updated_at: now,
        };
        state.store.upsert_remote_hub(&hub)?;
        self.notify_supervisor();
        if hub.enabled {
            let _ = self.probe_and_sync_hub(state, &hub.id).await;
        }
        state.broadcast_ui(WsUiEvent::FederationUpdated);

        self.list_hub_summaries(state)
            .await?
            .into_iter()
            .find(|h| h.id == hub.id)
            .ok_or_else(|| FlockError::NotFound(format!("remote hub '{}' disappeared", hub.id)))
    }

    pub async fn update_remote_hub(
        &self,
        state: &Arc<HubState>,
        hub_id: &str,
        patch: UpdateRemoteHubRequest,
    ) -> Result<RemoteHubSummary> {
        let Some(mut hub) = state.store.get_remote_hub(hub_id)? else {
            return Err(FlockError::NotFound(format!(
                "unknown remote hub '{hub_id}'"
            )));
        };
        let old_prefix = hub.peer_prefix.clone();
        let old_url = hub.url.clone();
        let old_fallbacks = hub.fallback_urls.clone();
        if let Some(name) = patch.display_name {
            let trimmed = name.trim();
            if trimmed.is_empty() {
                return Err(FlockError::InvalidRequest(
                    "display_name cannot be empty".to_string(),
                ));
            }
            hub.display_name = trimmed.to_string();
        }
        if let Some(url) = patch.url {
            if !is_valid_federation_url(&url) {
                return Err(FlockError::InvalidRequest(format!(
                    "invalid remote hub URL '{url}'"
                )));
            }
            hub.url = normalize_federation_url(&url);
        }
        if let Some(fallbacks) = patch.fallback_urls {
            hub.fallback_urls = fallbacks
                .into_iter()
                .map(|u| normalize_federation_url(&u))
                .filter(|u| is_valid_federation_url(u))
                .collect();
        }
        if let Some(tok) = patch.auth_token {
            let trimmed = tok.trim();
            if !trimmed.is_empty() {
                hub.auth_token = trimmed.to_string();
            }
        }
        if let Some(prefix) = patch.peer_prefix {
            hub.peer_prefix = ensure_unique_peer_prefix(state, &prefix, Some(hub_id))?;
        }
        if let Some(enabled) = patch.enabled {
            hub.enabled = enabled;
        }
        if let Some(auto_sync) = patch.auto_sync_peers {
            hub.auto_sync_peers = auto_sync;
        }
        if let Some(exposed) = patch.exposed_remote_peers {
            hub.exposed_remote_peers = exposed;
        }
        hub.updated_at = now_unix_ms();
        state.store.upsert_remote_hub(&hub)?;

        if hub.peer_prefix != old_prefix {
            let _ = state.store.delete_peers_for_remote_hub(&hub.id);
        }
        let urls_changed = hub.url != old_url || hub.fallback_urls != old_fallbacks;
        if urls_changed {
            if let Some(conn) = self.outbound_conns.write().await.remove(&hub.id) {
                conn.fail_all_pending();
                conn.close_notify.notify_one();
            }
            let mut rt = self.hub_runtime.write().await;
            if let Some(st) = rt.get_mut(&hub.id) {
                st.connected_url = None;
                st.transport_kind = None;
            }
        }
        if !hub.enabled {
            if let Some(conn) = self.outbound_conns.write().await.remove(&hub.id) {
                conn.fail_all_pending();
                conn.close_notify.notify_one();
            }
            let mut rt = self.hub_runtime.write().await;
            if let Some(st) = rt.get_mut(&hub.id) {
                st.online = false;
            }
        } else {
            self.notify_supervisor();
            let _ = self.probe_and_sync_hub(state, &hub.id).await;
        }
        self.notify_supervisor();
        state.broadcast_ui(WsUiEvent::FederationUpdated);

        self.list_hub_summaries(state)
            .await?
            .into_iter()
            .find(|h| h.id == hub.id)
            .ok_or_else(|| FlockError::NotFound(format!("remote hub '{}' disappeared", hub.id)))
    }

    pub async fn delete_remote_hub(&self, state: &HubState, hub_id: &str) -> Result<bool> {
        let existed = state.store.delete_remote_hub(hub_id)?;
        if existed {
            let _ = state.store.delete_peers_for_remote_hub(hub_id);
            if let Some(conn) = self.outbound_conns.write().await.remove(hub_id) {
                conn.fail_all_pending();
                conn.close_notify.notify_one();
            }
            self.hub_runtime.write().await.remove(hub_id);
            self.notify_supervisor();
            state.broadcast_ui(WsUiEvent::FederationUpdated);
        }
        Ok(existed)
    }

    // ------------------------------------------------------------------------
    // LAN Pairing Protocol (Discovery + Mutual Consent)
    // ------------------------------------------------------------------------

    async fn collect_local_reachable_urls(
        &self,
        state: &Arc<HubState>,
        cfg: &FederationConfig,
        prefer_iroh: bool,
    ) -> (Option<String>, Vec<String>) {
        let mut candidates: Vec<String> = Vec::new();
        let mut push_unique = |raw: &str| {
            let norm = normalize_federation_url(raw);
            if is_valid_federation_url(&norm) && !candidates.contains(&norm) {
                candidates.push(norm);
            }
        };

        if prefer_iroh && cfg.iroh_enabled {
            let _ = self.iroh.ensure_ready(state).await;
            let iroh_snap = self.iroh.status_snapshot(cfg).await;
            let chosen_iroh = if cfg.iroh_relay_mode == IrohRelayMode::Disabled {
                self.iroh.local_direct_iroh_url().await.or(iroh_snap.iroh_url)
            } else {
                iroh_snap.iroh_url
            };
            if let Some(u) = chosen_iroh {
                push_unique(&u);
            }
        }

        if let Some(ref ext) = cfg.external_url {
            push_unique(ext);
        }

        let live_bind = self.live_bind_addr().await;
        let bind_is_loopback =
            live_bind.starts_with("127.0.0.1:") || live_bind.starts_with("[::1]:");
        if !bind_is_loopback {
            for u in self.lan_urls() {
                push_unique(&u);
            }
        }

        if let Some(origin) = &cfg.relay_url {
            push_unique(origin);
        }
        if candidates.is_empty() {
            (None, Vec::new())
        } else {
            let primary = candidates.remove(0);
            (Some(primary), candidates)
        }
    }

    pub async fn create_invite(
        &self,
        state: &Arc<HubState>,
        req: CreateFederationInviteRequest,
    ) -> Result<CreateFederationInviteResponse> {
        let initial_cfg = self.config_snapshot().await;
        let iroh_installed = initial_cfg.relay_url.is_none() && self.iroh.resolve_binary_path().is_some();
        if !initial_cfg.enabled || (iroh_installed && !initial_cfg.iroh_enabled) {
            let _ = self
                .update_config(UpdateFederationConfigRequest {
                    enabled: Some(true),
                    iroh_enabled: iroh_installed.then_some(true),
                    ..Default::default()
                })
                .await?;
        }
        let cfg = self.config_snapshot().await;

        let (primary_opt, fallback_urls) =
            self.collect_local_reachable_urls(state, &cfg, true).await;
        let Some(url) = primary_opt else {
            return Err(FlockError::InvalidRequest(
                "No reachable address available: configure a WSS relay, install Iroh or configure an external/LAN URL first".to_string(),
            ));
        };

        let invite_id = format!("inv-{}", Uuid::new_v4().simple());
        let secret = format!(
            "flk_inv_{}{}",
            Uuid::new_v4().simple(),
            Uuid::new_v4().simple()
        );
        let ttl_secs = req
            .ttl_secs
            .unwrap_or(INVITE_DEFAULT_TTL_SECS)
            .clamp(INVITE_MIN_TTL_SECS, INVITE_MAX_TTL_SECS);
        let now = now_unix_ms();
        let expires_at = now + (ttl_secs as i64) * 1000;
        let label = req
            .label
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("One-time Connect")
            .to_string();

        let summary = FederationInviteSummary {
            invite_id: invite_id.clone(),
            label,
            url: url.clone(),
            fallback_urls: fallback_urls.clone(),
            created_at: now,
            expires_at,
            consumed: false,
        };
        let payload = FederationInvitePayload {
            v: 1,
            invite_id: invite_id.clone(),
            secret: secret.clone(),
            node_id: cfg.node_id,
            name: cfg.display_name,
            os: std::env::consts::OS.to_string(),
            url,
            fallback_urls,
            expires_at,
        };
        let invite_code = encode_federation_invite(&payload)?;

        {
            let mut guard = self.pending_invites.write().await;
            guard.retain(|_, rec| !rec.summary.consumed && rec.summary.expires_at > now);
            while guard.len() >= MAX_ACTIVE_INVITES {
                let oldest_key = guard
                    .iter()
                    .min_by_key(|(_, rec)| rec.summary.created_at)
                    .map(|(k, _)| k.clone());
                if let Some(k) = oldest_key {
                    guard.remove(&k);
                } else {
                    break;
                }
            }
            guard.insert(
                invite_id,
                PendingInviteRecord {
                    summary: summary.clone(),
                    secret,
                },
            );
        }

        self.supervisor_notify.notify_one();
        state.broadcast_ui(WsUiEvent::FederationUpdated);
        Ok(CreateFederationInviteResponse {
            summary,
            invite_code,
        })
    }

    pub(crate) async fn relay_invites(&self) -> Vec<(String, String, i64)> {
        let now = now_unix_ms();
        self.pending_invites.read().await.iter()
            .filter(|(_, rec)| !rec.summary.consumed && rec.summary.expires_at > now)
            .map(|(id, rec)| (id.clone(), rec.secret.clone(), rec.summary.expires_at))
            .collect()
    }

    pub async fn list_active_invites(&self) -> Vec<FederationInviteSummary> {
        let now = now_unix_ms();
        let mut guard = self.pending_invites.write().await;
        guard.retain(|_, rec| !rec.summary.consumed && rec.summary.expires_at > now);
        let mut list: Vec<FederationInviteSummary> =
            guard.values().map(|r| r.summary.clone()).collect();
        list.sort_by(|a, b| b.created_at.cmp(&a.created_at));
        list
    }

    pub async fn revoke_invite(&self, state: &HubState, invite_id: &str) -> bool {
        let removed = self
            .pending_invites
            .write()
            .await
            .remove(invite_id.trim())
            .is_some();
        if removed {
            self.supervisor_notify.notify_one();
            state.broadcast_ui(WsUiEvent::FederationUpdated);
        }
        removed
    }

    pub async fn handle_incoming_invite_redeem(
        &self,
        state: &Arc<HubState>,
        payload: InviteRedeemWireRequest,
        remote_ip: Option<IpAddr>,
    ) -> Result<InviteRedeemWireResponse> {
        let cfg = self.config_snapshot().await;
        if !cfg.enabled {
            return Err(FlockError::PermissionDenied(
                "federation is disabled on this node".to_string(),
            ));
        }

        let from_node_id = payload.from_node_id.trim();
        let from_name = payload.from_name.trim();
        let callback_token = payload.callback_token.trim();
        if from_node_id.is_empty() || from_name.is_empty() || callback_token.is_empty() {
            return Err(FlockError::InvalidRequest(
                "from_node_id, from_name, and callback_token cannot be empty".to_string(),
            ));
        }
        if from_node_id == cfg.node_id {
            return Err(FlockError::InvalidRequest(
                "cannot connect a node to itself".to_string(),
            ));
        }

        let now = now_unix_ms();
        {
            let mut guard = self.pending_invites.write().await;
            guard.retain(|_, rec| !rec.summary.consumed && rec.summary.expires_at > now);
            let inv_id = payload.invite_id.trim();
            let Some(rec) = guard.get(inv_id) else {
                return Err(FlockError::PermissionDenied(
                    "invite code is invalid, expired, or already used".to_string(),
                ));
            };
            if !crate::auth::constant_time_eq(payload.secret.trim(), &rec.secret) {
                return Err(FlockError::PermissionDenied(
                    "invite code is invalid, expired, or already used".to_string(),
                ));
            }
            guard.remove(inv_id);
        }

        let issued_token = generate_federation_token();
        self.add_paired_inbound_token(
            format!("Connected: {from_name}"),
            issued_token.clone(),
            Some(from_node_id.to_string()),
        )
        .await?;

        let callback_url = {
            let trimmed = payload.from_url.trim();
            if is_valid_federation_url(trimmed) {
                Some(normalize_federation_url(trimmed))
            } else {
                remote_ip.map(|ip| format!("http://{ip}:47200"))
            }
        };

        if let Some(url) = callback_url {
            let mut fallback_urls = Vec::new();
            for fb in &payload.from_fallback_urls {
                let nfb = normalize_federation_url(fb);
                if is_valid_federation_url(&nfb) && nfb != url && !fallback_urls.contains(&nfb) {
                    fallback_urls.push(nfb);
                }
            }
            let existing = state.store.get_remote_hub_by_node_id(from_node_id)?;
            let hub_id = existing
                .as_ref()
                .map(|h| h.id.clone())
                .unwrap_or_else(|| format!("hub-{}", Uuid::new_v4().simple()));
            let prefix = existing
                .as_ref()
                .map(|h| h.peer_prefix.clone())
                .unwrap_or_else(|| {
                    ensure_unique_peer_prefix(state, from_name, Some(&hub_id))
                        .unwrap_or_else(|_| "peer".to_string())
                });
            let hub = RemoteHubRecord {
                id: hub_id,
                remote_node_id: Some(from_node_id.to_string()),
                display_name: from_name.to_string(),
                os: Some(payload.from_os.trim().to_string()),
                url,
                fallback_urls,
                auth_token: callback_token.to_string(),
                peer_prefix: prefix,
                mode: RemoteHubMode::Paired,
                enabled: true,
                auto_sync_peers: true,
                exposed_remote_peers: None,
                last_seen_at: Some(now),
                last_error: None,
                created_at: existing.map(|h| h.created_at).unwrap_or(now),
                updated_at: now,
            };
            state.store.upsert_remote_hub(&hub)?;
            self.notify_supervisor();
        }

        state.broadcast_ui(WsUiEvent::FederationUpdated);
        Ok(InviteRedeemWireResponse {
            target_node_id: cfg.node_id,
            target_name: cfg.display_name,
            target_os: std::env::consts::OS.to_string(),
            issued_token,
        })
    }

    pub async fn redeem_invite_client(
        &self,
        state: &Arc<HubState>,
        req: RedeemFederationInviteClientRequest,
    ) -> Result<RedeemFederationInviteResult> {
        let payload = decode_federation_invite(&req.invite_code)?;
        let now = now_unix_ms();
        if payload.expires_at <= now {
            return Err(FlockError::InvalidRequest(
                "invite code has expired; ask the other computer to generate a new one".to_string(),
            ));
        }

        let initial_cfg = self.config_snapshot().await;
        if std::iter::once(&payload.url).chain(&payload.fallback_urls).all(|url| {
            relay_origin(url).is_some() && initial_cfg.relay_url.as_ref() != Some(url)
        }) {
            return Err(FlockError::InvalidRequest(
                "configure the same trusted WSS relay on both hubs before redeeming this invite".into(),
            ));
        }
        if payload.node_id == initial_cfg.node_id {
            return Err(FlockError::InvalidRequest(
                "cannot connect a node to itself".to_string(),
            ));
        }

        let iroh_installed = initial_cfg.relay_url.is_none() && self.iroh.resolve_binary_path().is_some();
        if !initial_cfg.enabled || (iroh_installed && !initial_cfg.iroh_enabled) {
            let _ = self
                .update_config(UpdateFederationConfigRequest {
                    enabled: Some(true),
                    iroh_enabled: iroh_installed.then_some(true),
                    ..Default::default()
                })
                .await?;
        }
        let cfg = self.config_snapshot().await;

        let mut candidates = vec![payload.url.clone()];
        for fb in &payload.fallback_urls {
            if !candidates.contains(fb) {
                candidates.push(fb.clone());
            }
        }
        let prefer_iroh = candidates.iter().any(|u| is_iroh_url(u)) || cfg.iroh_enabled;
        let (from_url_opt, from_fallback_urls) = self
            .collect_local_reachable_urls(state, &cfg, prefer_iroh)
            .await;

        let callback_token = generate_federation_token();
        self.add_paired_inbound_token(
            format!("Connected: {}", payload.name),
            callback_token.clone(),
            Some(payload.node_id.clone()),
        )
        .await?;

        let wire_req = InviteRedeemWireRequest {
            invite_id: payload.invite_id.clone(),
            secret: payload.secret.clone(),
            from_node_id: cfg.node_id.clone(),
            from_name: cfg.display_name.clone(),
            from_os: std::env::consts::OS.to_string(),
            from_url: from_url_opt.clone().unwrap_or_default(),
            from_fallback_urls,
            callback_token: callback_token.clone(),
        };

        let mut connected: Option<(String, InviteRedeemWireResponse)> = None;
        let mut last_err: Option<FlockError> = None;
        for candidate in &candidates {
            let attempt = if relay_origin(candidate).is_some() {
                federation_relay::redeem(self, candidate, &wire_req).await
            } else if is_iroh_url(candidate) {
                self.iroh
                    .redeem_invite_over_iroh(state, candidate, wire_req.clone())
                    .await
            } else {
                let endpoint = format!("{candidate}/api/v1/federation/invites/redeem");
                match state
                    .http_client
                    .post(&endpoint)
                    .json(&wire_req)
                    .timeout(Duration::from_secs(8))
                    .send()
                    .await
                {
                    Ok(resp) if resp.status().is_success() => {
                        resp.json::<InviteRedeemWireResponse>().await.map_err(|e| {
                            FlockError::Internal(format!(
                                "invalid invite redeem response from {candidate}: {e}"
                            ))
                        })
                    }
                    Ok(resp) => {
                        let st = resp.status();
                        let body = resp.text().await.unwrap_or_default();
                        Err(FlockError::PermissionDenied(format!(
                            "target rejected invite code ({st}): {body}"
                        )))
                    }
                    Err(e) => Err(FlockError::Internal(format!(
                        "invite redeem request to {candidate} failed: {e}"
                    ))),
                }
            };
            match attempt {
                Ok(resp) if relay_origin(candidate).is_some() && resp.target_node_id != payload.node_id => {
                    last_err = Some(FlockError::PermissionDenied("relay invite node ID mismatch".into()));
                }
                Ok(resp) => {
                    connected = Some((candidate.clone(), resp));
                    break;
                }
                Err(err) => {
                    last_err = Some(err);
                }
            }
        }

        let Some((winning_url, wire_resp)) = connected else {
            self.remove_unconfirmed_token(&callback_token, "Connected:").await;
            return Err(last_err.unwrap_or_else(|| {
                FlockError::Internal("failed to reach remote computer using invite code".to_string())
            }));
        };

        let fallback_urls: Vec<String> = candidates
            .into_iter()
            .filter(|u| u != &winning_url)
            .collect();
        let existing = state
            .store
            .get_remote_hub_by_node_id(&wire_resp.target_node_id)?;
        let hub_id = existing
            .as_ref()
            .map(|h| h.id.clone())
            .unwrap_or_else(|| format!("hub-{}", Uuid::new_v4().simple()));
        let explicit_prefix = req
            .peer_prefix
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let peer_prefix = if let Some(p) = explicit_prefix {
            ensure_unique_peer_prefix(state, p, Some(&hub_id))?
        } else if let Some(ref ex) = existing {
            ex.peer_prefix.clone()
        } else {
            ensure_unique_peer_prefix(state, &wire_resp.target_name, Some(&hub_id))
                .unwrap_or_else(|_| "peer".to_string())
        };

        let hub = RemoteHubRecord {
            id: hub_id.clone(),
            remote_node_id: Some(wire_resp.target_node_id.clone()),
            display_name: wire_resp.target_name.clone(),
            os: Some(wire_resp.target_os.clone()),
            url: winning_url,
            fallback_urls,
            auth_token: wire_resp.issued_token,
            peer_prefix,
            mode: RemoteHubMode::Paired,
            enabled: true,
            auto_sync_peers: true,
            exposed_remote_peers: None,
            last_seen_at: Some(now),
            last_error: None,
            created_at: existing.map(|h| h.created_at).unwrap_or(now),
            updated_at: now,
        };
        state.store.upsert_remote_hub(&hub)?;
        self.notify_supervisor();
        let synced_peers = self
            .probe_and_sync_hub(state, &hub_id)
            .await
            .map(|r| r.remote_peers.len())
            .unwrap_or(0);
        self.notify_supervisor();
        state.broadcast_ui(WsUiEvent::FederationUpdated);

        let summary = self
            .list_hub_summaries(state)
            .await?
            .into_iter()
            .find(|h| h.id == hub_id)
            .ok_or_else(|| FlockError::Internal("connected hub missing after upsert".to_string()))?;

        Ok(RedeemFederationInviteResult {
            hub: summary,
            synced_peers,
            bidirectional: from_url_opt.is_some(),
        })
    }

    pub async fn initiate_lan_pairing(
        &self,
        state: &Arc<HubState>,
        req: PairInitiateRequest,
    ) -> Result<OutboundPairTracker> {
        let target_url = normalize_federation_url(&req.target_url);
        if relay_origin(&target_url).is_some() {
            return Err(FlockError::InvalidRequest("use a one-time invite to pair via WSS relay".into()));
        }
        if !is_valid_federation_url(&target_url) {
            return Err(FlockError::InvalidRequest(format!(
                "invalid target_url '{target_url}'"
            )));
        }

        let cfg = self.config.read().await.clone();
        let callback_token = generate_federation_token();
        let live_bind = self.live_bind_addr().await;
        let bind_is_loopback =
            live_bind.starts_with("127.0.0.1:") || live_bind.starts_with("[::1]:");
        let is_iroh_target = is_iroh_url(&target_url);
        let from_url = if is_iroh_target {
            // Ensure our local Iroh sidecar is started so the peer receives our reachable iroh:// URI
            // (and can dial back directly when approving).
            self.iroh.ensure_ready(state).await?;
            let iroh_snap = self.iroh.status_snapshot(&cfg).await;
            if cfg.iroh_relay_mode == IrohRelayMode::Disabled {
                self.iroh
                    .local_direct_iroh_url()
                    .await
                    .or(iroh_snap.iroh_url)
                    .or_else(|| cfg.external_url.clone())
                    .unwrap_or_default()
            } else {
                iroh_snap
                    .iroh_url
                    .or_else(|| cfg.external_url.clone())
                    .unwrap_or_default()
            }
        } else {
            cfg.external_url
                .clone()
                .or_else(|| {
                    if !bind_is_loopback {
                        self.lan_urls().into_iter().next()
                    } else {
                        None
                    }
                })
                .unwrap_or_default()
        };

        let payload = PairRequestPayload {
            from_node_id: cfg.node_id.clone(),
            from_name: cfg.display_name.clone(),
            from_os: std::env::consts::OS.to_string(),
            from_url,
            callback_token: callback_token.clone(),
        };

        let ack: PairRequestAck = if is_iroh_target {
            self.iroh
                .pair_request_over_iroh(state, &target_url, payload)
                .await?
        } else {
            let endpoint = format!("{target_url}/api/v1/federation/pair/request");
            let resp = state
                .http_client
                .post(&endpoint)
                .json(&payload)
                .timeout(Duration::from_secs(8))
                .send()
                .await
                .map_err(|e| {
                    FlockError::Internal(format!("pairing request to {target_url} failed: {e}"))
                })?;
            if !resp.status().is_success() {
                let st = resp.status();
                let body = resp.text().await.unwrap_or_default();
                return Err(FlockError::Internal(format!(
                    "target rejected pairing request ({st}): {body}"
                )));
            }
            resp.json().await.map_err(|e| {
                FlockError::Internal(format!("invalid pair ack from {target_url}: {e}"))
            })?
        };

        // Pre-authorize callback_token immediately so target's instant post-approval WS dial does not 401
        // before the 1.5s poll detects Approved; removed automatically if Rejected or Expired.
        let _ = self
            .add_paired_inbound_token(
                format!("Pending Pair: {}", ack.target_name),
                callback_token.clone(),
                Some(ack.target_node_id.clone()),
            )
            .await;

        let tracker = OutboundPairTracker {
            request_id: ack.request_id.clone(),
            target_url: target_url.clone(),
            target_node_id: ack.target_node_id.clone(),
            target_name: ack.target_name.clone(),
            target_os: ack.target_os.clone(),
            verification_code: ack.verification_code.clone(),
            status: PairRequestStatus::Pending,
            created_at: now_unix_ms(),
            expires_at: ack.expires_at,
            error: None,
        };
        self.outbound_pairs
            .write()
            .await
            .insert(ack.request_id.clone(), tracker.clone());

        // Spawn background poller waiting for remote approval
        let st_clone = Arc::clone(state);
        let req_id = ack.request_id.clone();
        let poll_secret = ack.poll_secret.clone();
        let peer_prefix_opt = req.peer_prefix.clone();
        tokio::spawn(async move {
            poll_outbound_pairing(
                st_clone,
                target_url,
                req_id,
                poll_secret,
                callback_token,
                peer_prefix_opt,
            )
            .await;
        });

        Ok(tracker)
    }

    pub async fn list_outbound_pairs(&self) -> Vec<OutboundPairTracker> {
        let now = now_unix_ms();
        let mut guard = self.outbound_pairs.write().await;
        guard.retain(|_, v| now - v.created_at <= 600_000);
        let mut list: Vec<OutboundPairTracker> = guard.values().cloned().collect();
        list.sort_by(|a, b| b.created_at.cmp(&a.created_at));
        list
    }

    pub async fn handle_incoming_pair_request(
        &self,
        state: &HubState,
        payload: PairRequestPayload,
        remote_ip: Option<IpAddr>,
    ) -> Result<PairRequestAck> {
        self.handle_incoming_pair_request_with_origin(state, payload, remote_ip, None)
            .await
    }

    pub async fn handle_incoming_pair_request_with_origin(
        &self,
        state: &HubState,
        payload: PairRequestPayload,
        remote_ip: Option<IpAddr>,
        origin_label: Option<String>,
    ) -> Result<PairRequestAck> {
        let cfg = self.config.read().await.clone();
        if !cfg.enabled || !cfg.allow_lan_pairing {
            return Err(FlockError::PermissionDenied(
                "LAN pairing is disabled on this node".to_string(),
            ));
        }
        let from_node_id = payload.from_node_id.trim();
        let from_name = payload.from_name.trim();
        if from_node_id.is_empty() || from_name.is_empty() {
            return Err(FlockError::InvalidRequest(
                "from_node_id and from_name cannot be empty".to_string(),
            ));
        }
        if from_node_id == cfg.node_id {
            return Err(FlockError::InvalidRequest(
                "cannot pair a node with itself".to_string(),
            ));
        }

        let pending = state
            .store
            .list_pair_requests(Some(PairRequestStatus::Pending))?;
        if pending.len() >= MAX_PENDING_PAIR_REQUESTS {
            return Err(FlockError::InvalidRequest(
                "too many pending pairing requests".to_string(),
            ));
        }

        let now = now_unix_ms();
        let request_id = format!("pair-{}", Uuid::new_v4().simple());
        let verification_code = flock_core::generate_verification_code();
        let poll_secret = Uuid::new_v4().simple().to_string();
        let expires_at = now + PAIR_REQUEST_TTL_MS;
        let from_ip = origin_label
            .or_else(|| remote_ip.map(|ip| ip.to_string()))
            .unwrap_or_default();
        let from_url = if is_valid_federation_url(&payload.from_url) {
            normalize_federation_url(&payload.from_url)
        } else if let Some(ip) = remote_ip {
            format!("http://{ip}:47200")
        } else {
            String::new()
        };

        let pair_req = FederationPairRequest {
            request_id: request_id.clone(),
            from_node_id: from_node_id.to_string(),
            from_name: from_name.to_string(),
            from_os: payload.from_os.trim().to_string(),
            from_url,
            from_ip,
            verification_code: verification_code.clone(),
            status: PairRequestStatus::Pending,
            created_at: now,
            expires_at,
        };
        let stored = StoredPairRequest {
            request: pair_req.clone(),
            callback_token: payload.callback_token,
            poll_secret: poll_secret.clone(),
            issued_token: None,
            token_consumed: false,
        };
        state.store.insert_pair_request(&stored)?;
        state.broadcast_ui(WsUiEvent::FederationPairRequested(pair_req));
        state.broadcast_ui(WsUiEvent::FederationUpdated);

        Ok(PairRequestAck {
            request_id,
            verification_code,
            poll_secret,
            expires_at,
            target_node_id: cfg.node_id,
            target_name: cfg.display_name,
            target_os: std::env::consts::OS.to_string(),
        })
    }

    pub async fn approve_pair_request(
        &self,
        state: &Arc<HubState>,
        request_id: &str,
    ) -> Result<FederationPairRequest> {
        let issued_token = generate_federation_token();
        let Some(stored) = state.store.approve_pair_request(request_id, &issued_token)? else {
            return Err(FlockError::NotFound(format!(
                "pending pair request '{request_id}' not found or expired"
            )));
        };

        self.add_paired_inbound_token(
            format!("Paired: {}", stored.request.from_name),
            issued_token,
            Some(stored.request.from_node_id.clone()),
        )
        .await?;

        // Auto-register the requesting peer as a Paired RemoteHubRecord if reachable callback URL + token provided
        if is_valid_federation_url(&stored.request.from_url)
            && !stored.callback_token.trim().is_empty()
        {
            let now = now_unix_ms();
            let existing = state
                .store
                .get_remote_hub_by_node_id(&stored.request.from_node_id)?;
            let hub_id = existing
                .as_ref()
                .map(|h| h.id.clone())
                .unwrap_or_else(|| format!("hub-{}", Uuid::new_v4().simple()));
            let prefix = existing
                .as_ref()
                .map(|h| h.peer_prefix.clone())
                .unwrap_or_else(|| {
                    ensure_unique_peer_prefix(state, &stored.request.from_name, None)
                        .unwrap_or_else(|_| "peer".to_string())
                });
            let hub = RemoteHubRecord {
                id: hub_id.clone(),
                remote_node_id: Some(stored.request.from_node_id.clone()),
                display_name: stored.request.from_name.clone(),
                os: Some(stored.request.from_os.clone()),
                url: normalize_federation_url(&stored.request.from_url),
                fallback_urls: Vec::new(),
                auth_token: stored.callback_token.clone(),
                peer_prefix: prefix,
                mode: RemoteHubMode::Paired,
                enabled: true,
                auto_sync_peers: true,
                exposed_remote_peers: None,
                last_seen_at: Some(now),
                last_error: None,
                created_at: existing.map(|h| h.created_at).unwrap_or(now),
                updated_at: now,
            };
            state.store.upsert_remote_hub(&hub)?;
            self.notify_supervisor();
        }

        state.broadcast_ui(WsUiEvent::FederationUpdated);
        Ok(stored.request)
    }

    pub async fn reject_pair_request(
        &self,
        state: &HubState,
        request_id: &str,
    ) -> Result<FederationPairRequest> {
        let Some(req) = state.store.reject_pair_request(request_id)? else {
            return Err(FlockError::NotFound(format!(
                "pending pair request '{request_id}' not found"
            )));
        };
        state.broadcast_ui(WsUiEvent::FederationUpdated);
        Ok(req)
    }

    pub async fn poll_incoming_pair_status(
        &self,
        state: &HubState,
        request_id: &str,
        secret: &str,
    ) -> Result<PairStatusPollResponse> {
        let trimmed = secret.trim();
        if trimmed.is_empty() {
            return Err(FlockError::PermissionDenied(
                "missing pairing poll secret".to_string(),
            ));
        }
        let Some((status, token)) = state.store.consume_pair_request_token(request_id, trimmed)?
        else {
            return Err(FlockError::NotFound(format!(
                "unknown pair request '{request_id}'"
            )));
        };
        let cfg = self.config_snapshot().await;
        Ok(PairStatusPollResponse {
            request_id: request_id.to_string(),
            status,
            token,
            target_node_id: cfg.node_id,
            target_name: cfg.display_name,
            target_os: std::env::consts::OS.to_string(),
        })
    }

    // ------------------------------------------------------------------------
    // Outbound Cross-Machine Calls (Sessions, Messaging, Goal DAG, SessionGraph)
    // ------------------------------------------------------------------------

    pub async fn list_remote_sessions(
        &self,
        state: &HubState,
        peer: &PeerProfile,
        filter: &SessionFilter,
    ) -> Result<Vec<SessionRef>> {
        let PeerEndpoint::Remote {
            ref url,
            ref auth_ref,
            ref remote_hub_id,
            ref remote_peer_id,
            ..
        } = peer.endpoint
        else {
            return Ok(Vec::new());
        };

        let target_rpid = remote_peer_id
            .as_deref()
            .unwrap_or_else(|| strip_peer_prefix(&peer.id))
            .to_string();

        let req_payload = serde_json::to_value(FederationListSessionsRequest {
            peer_id: target_rpid,
            filter: filter.clone(),
        })?;

        let val = if let Some(hid) = remote_hub_id.as_deref()
            && let Some(hub) = state.store.get_remote_hub(hid)?
        {
            if !hub.enabled {
                return Ok(Vec::new());
            }
            // Fast fail if offline and no recent contact so 10s UI polling never blocks
            let is_hub_up = {
                let has_conn = self.get_active_conn_for_hub(&hub).await.is_some();
                let rt_online = self
                    .hub_runtime
                    .read()
                    .await
                    .get(&hub.id)
                    .is_some_and(|r| r.online);
                has_conn || rt_online
            };
            if !is_hub_up {
                return Ok(Vec::new());
            }
            self.rpc_to_hub(
                state,
                &hub,
                "list_sessions",
                "/api/v1/federation/sessions",
                &req_payload,
                Duration::from_secs(15),
            )
            .await?
        } else {
            let mut req_builder = state
                .http_client
                .post(format!(
                    "{}/api/v1/federation/sessions",
                    url.trim_end_matches('/')
                ))
                .json(&req_payload)
                .timeout(Duration::from_secs(15));
            if let Some(tok) = resolve_standalone_auth_token(state, auth_ref.as_deref()) {
                req_builder = req_builder.bearer_auth(tok);
            }
            let resp = match req_builder.send().await {
                Ok(r) => r,
                Err(e) => {
                    if self.set_standalone_online(&peer.id, false).await {
                        state.broadcast_peer_update(&peer.id).await;
                    }
                    return Err(FlockError::Internal(format!(
                        "remote list_sessions failed: {e}"
                    )));
                }
            };
            if !resp.status().is_success() {
                if self.set_standalone_online(&peer.id, false).await {
                    state.broadcast_peer_update(&peer.id).await;
                }
                return Err(FlockError::Internal(format!(
                    "remote list_sessions HTTP {}",
                    resp.status()
                )));
            }
            if self.set_standalone_online(&peer.id, true).await {
                state.broadcast_peer_update(&peer.id).await;
            }
            resp.json::<Value>().await.map_err(|e| {
                FlockError::Internal(format!("invalid remote list_sessions JSON: {e}"))
            })?
        };

        let mut sessions: Vec<SessionRef> = val
            .get("sessions")
            .cloned()
            .map(serde_json::from_value)
            .transpose()?
            .unwrap_or_default();
        for s in &mut sessions {
            s.peer_id = peer.id.clone();
        }
        Ok(sessions)
    }

    pub async fn fetch_remote_work_record(
        &self,
        state: &HubState,
        hub_id: &str,
        source: Option<String>,
        session_id: &str,
        target_time_ms: Option<i64>,
        message_content: Option<String>,
    ) -> Result<MessageWorkRecordResponse> {
        let Some(hub) = state.store.get_remote_hub(hub_id)? else {
            return Ok(MessageWorkRecordResponse {
                available: false,
                source,
                session_id: Some(session_id.to_string()),
                turn: None,
                steps: Vec::new(),
                note: Some(format!("Remote hub '{hub_id}' not found")),
            });
        };
        if !hub.enabled {
            return Ok(MessageWorkRecordResponse {
                available: false,
                source,
                session_id: Some(session_id.to_string()),
                turn: None,
                steps: Vec::new(),
                note: Some(format!("Remote hub '{}' is disabled", hub.display_name)),
            });
        }

        let rpc_payload = json!({
            "source": source,
            "session_id": session_id,
            "target_time_ms": target_time_ms,
            "message_content": message_content,
        });
        let mut ws_transport_err: Option<FlockError> = None;
        if let Some(conn) = self
            .acquire_active_conn_for_hub(&hub, Duration::from_secs(25))
            .await
        {
            match conn
                .send_rpc_classified("get_work_record", rpc_payload, Duration::from_secs(25))
                .await
            {
                Ok(val) => {
                    let parsed: MessageWorkRecordResponse =
                        serde_json::from_value(val).map_err(|e| {
                            FlockError::Internal(format!("invalid remote work_record JSON: {e}"))
                        })?;
                    return Ok(parsed);
                }
                Err(WsRpcError::Remote(err)) => return Err(err),
                Err(WsRpcError::Timeout(err)) => {
                    let stale_ms =
                        now_unix_ms().saturating_sub(conn.last_inbound_ms.load(Ordering::Relaxed));
                    let suspected_half_open = stale_ms >= HALF_OPEN_INBOUND_STALE_MS;
                    if suspected_half_open {
                        tracing::warn!(
                            hub = %hub.display_name,
                            method = "get_work_record",
                            stale_ms = stale_ms,
                            "federation work_record RPC timed out on stale link; forcing reconnect"
                        );
                        conn.fail_all_pending();
                        conn.close_notify.notify_one();
                        self.evict_dead_conn(&hub, &conn).await;
                        self.notify_supervisor();
                        ws_transport_err = Some(err);
                    } else if !conn.disconnected.load(Ordering::Acquire) {
                        return Err(err);
                    } else {
                        ws_transport_err = Some(err);
                    }
                }
                Err(WsRpcError::Transport(err)) => {
                    if conn.disconnected.load(Ordering::Acquire) {
                        self.evict_dead_conn(&hub, &conn).await;
                        self.notify_supervisor();
                    }
                    ws_transport_err = Some(err);
                }
            }
        }

        let mut query_pairs = Vec::new();
        query_pairs.push(("session_id", session_id.to_string()));
        if let Some(ref src) = source {
            query_pairs.push(("source", src.clone()));
        }
        if let Some(ts) = target_time_ms {
            query_pairs.push(("target_time_ms", ts.to_string()));
        }
        if let Some(ref mc) = message_content {
            query_pairs.push(("message_content", mc.clone()));
        }
        let encoded_query = url::form_urlencoded::Serializer::new(String::new())
            .extend_pairs(query_pairs)
            .finish();
        let path = format!("/api/v1/federation/work-record?{encoded_query}");
        let (_, val) = self
            .http_get_hub(&state.http_client, &hub, &path, Duration::from_secs(25))
            .await
            .map_err(|http_err| match ws_transport_err {
                Some(ws_err) => merge_ws_and_http_fallback_error(ws_err, http_err),
                None => http_err,
            })?;
        let parsed: MessageWorkRecordResponse = serde_json::from_value(val).map_err(|e| {
            FlockError::Internal(format!("invalid remote work_record JSON: {e}"))
        })?;
        Ok(parsed)
    }

    pub async fn push_delivery_status_update(
        &self,
        state: &HubState,
        origin_hub_id: &str,
        origin_room_id: &str,
        origin_delivery_id: &str,
        delivery: &DeliveryRecord,
    ) {
        let ev = FederationPushEvent::DeliveryStatusChanged {
            origin_room_id: origin_room_id.to_string(),
            origin_delivery_id: origin_delivery_id.to_string(),
            remote_delivery_id: delivery.id.clone(),
            remote_peer_id: delivery.target_peer.clone(),
            status: delivery.status,
            target_session: delivery.target_session.clone(),
            wait_reason: delivery.wait_reason.clone(),
            last_error: delivery.last_error.clone(),
        };
        let target_node_or_hub = state
            .store
            .get_remote_hub(origin_hub_id)
            .ok()
            .flatten()
            .and_then(|h| h.remote_node_id)
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| origin_hub_id.to_string());
        if let Err(err) = self
            .push_event_to_node(state, &target_node_or_hub, None, None, ev)
            .await
        {
            tracing::debug!(
                origin_hub_id = %origin_hub_id,
                target_node_or_hub = %target_node_or_hub,
                origin_delivery_id = %origin_delivery_id,
                error = %err,
                "failed to push DeliveryStatusChanged to origin hub"
            );
        }
    }

    pub async fn dispatch_message_to_remote(
        &self,
        state: &HubState,
        peer: &PeerProfile,
        first_msg: &ChatMessage,
        first_delivery: &DeliveryRecord,
        prompt_text: &str,
    ) -> Result<RemoteDispatchOutcome> {
        let PeerEndpoint::Remote {
            ref url,
            ref auth_ref,
            ref remote_hub_id,
            ref remote_peer_id,
            ..
        } = peer.endpoint
        else {
            return Err(FlockError::InvalidRequest(
                "peer is not a remote endpoint".to_string(),
            ));
        };

        let cfg = self.config.read().await.clone();
        let target_rpid = remote_peer_id
            .as_deref()
            .unwrap_or_else(|| strip_peer_prefix(&peer.id))
            .to_string();

        let room = state.store.get_room(&first_msg.room_id).ok().flatten();
        let callback_url = cfg.external_url.clone().or_else(|| {
            (cfg.enabled && cfg.listen_mode == FederationListenMode::LanAllInterfaces)
                .then(|| self.lan_urls().into_iter().next())
                .flatten()
        });

        if let Some(hid) = remote_hub_id.as_deref()
            && let Some(hub) = state.store.get_remote_hub(hid)?
        {
            let existing_link = state
                .store
                .find_room_links_by_local(&first_msg.room_id)
                .unwrap_or_default()
                .into_iter()
                .find(|l| l.remote_hub_id == hub.id || Some(l.remote_hub_id.as_str()) == hub.remote_node_id.as_deref());

            let req = FederationDispatchRequest {
                origin_node_id: cfg.node_id.clone(),
                origin_room_id: first_msg.room_id.clone(),
                target_room_id: existing_link.as_ref().map(|l| l.remote_room_id.clone()),
                origin_peer_id: first_msg.from_peer.clone(),
                origin_session: first_msg.from_session.clone(),
                origin_room_title: room.map(|r| r.title),
                origin_callback_url: callback_url,
                origin_callback_token: None,
                target_peer_id: target_rpid.clone(),
                session_strategy: first_delivery.session_strategy.clone(),
                content: prompt_text.to_string(),
                reply_to: first_msg.reply_to.clone(),
                origin_delivery_id: Some(first_delivery.id.clone()),
            };
            let val = self
                .rpc_to_hub(
                    state,
                    &hub,
                    "dispatch_message",
                    "/api/v1/federation/dispatch",
                    &serde_json::to_value(&req)?,
                    Duration::from_secs(30),
                )
                .await?;

            if let Some(remote_room_id) = val.get("remote_room_id").and_then(Value::as_str) {
                let runtime_node_id = self
                    .hub_runtime
                    .read()
                    .await
                    .get(&hub.id)
                    .and_then(|r| r.remote_node_id.clone());
                let _ = state.store.upsert_federation_room_link(&FederationRoomLink {
                    local_room_id: first_msg.room_id.clone(),
                    remote_hub_id: hub.id.clone(),
                    remote_room_id: remote_room_id.to_string(),
                    remote_peer_id: target_rpid,
                    local_peer_id: peer.id.clone(),
                    origin_token_id: None,
                    verified_node_id: hub.remote_node_id.clone().or(runtime_node_id),
                    updated_at: now_unix_ms(),
                });
            }
            let delivered_session = val
                .get("target_session")
                .and_then(Value::as_str)
                .map(str::to_string)
                .or_else(|| first_delivery.target_session.clone());
            let remote_delivery_id = val
                .get("remote_delivery_id")
                .and_then(Value::as_str)
                .map(str::to_string);
            let remote_status = val
                .get("remote_status")
                .cloned()
                .and_then(|v| serde_json::from_value::<DeliveryStatus>(v).ok());
            let remote_wait_reason = val
                .get("remote_wait_reason")
                .and_then(Value::as_str)
                .map(str::to_string);
            return Ok(RemoteDispatchOutcome {
                delivered_session,
                remote_delivery_id,
                remote_status,
                remote_wait_reason,
            });
        }

        // Legacy standalone PeerEndpoint::Remote fallback
        let endpoint = format!("{}/api/v1/federation/dispatch", url.trim_end_matches('/'));
        let req = FederationDispatchRequest {
            origin_node_id: cfg.node_id,
            origin_room_id: first_msg.room_id.clone(),
            target_room_id: None,
            origin_peer_id: first_msg.from_peer.clone(),
            origin_session: first_msg.from_session.clone(),
            origin_room_title: room.map(|r| r.title),
            origin_callback_url: callback_url,
            origin_callback_token: None,
            target_peer_id: target_rpid,
            session_strategy: first_delivery.session_strategy.clone(),
            content: prompt_text.to_string(),
            reply_to: first_msg.reply_to.clone(),
            origin_delivery_id: Some(first_delivery.id.clone()),
        };
        let mut builder = state
            .http_client
            .post(&endpoint)
            .json(&req)
            .timeout(Duration::from_secs(15));
        if let Some(tok) = resolve_standalone_auth_token(state, auth_ref.as_deref()) {
            builder = builder.bearer_auth(tok);
        }
        let resp = match builder.send().await {
            Ok(r) => r,
            Err(e) => {
                if self.set_standalone_online(&peer.id, false).await {
                    state.broadcast_peer_update(&peer.id).await;
                }
                return Err(FlockError::Internal(format!("remote peer failed: {e}")));
            }
        };
        if resp.status().is_success() {
            if self.set_standalone_online(&peer.id, true).await {
                state.broadcast_peer_update(&peer.id).await;
            }
            let val: Value = resp.json().await.unwrap_or_default();
            let delivered_session = val
                .get("target_session")
                .and_then(Value::as_str)
                .map(str::to_string)
                .or_else(|| first_delivery.target_session.clone());
            let remote_delivery_id = val
                .get("remote_delivery_id")
                .and_then(Value::as_str)
                .map(str::to_string);
            let remote_status = val
                .get("remote_status")
                .cloned()
                .and_then(|v| serde_json::from_value::<DeliveryStatus>(v).ok());
            let remote_wait_reason = val
                .get("remote_wait_reason")
                .and_then(Value::as_str)
                .map(str::to_string);
            Ok(RemoteDispatchOutcome {
                delivered_session,
                remote_delivery_id,
                remote_status,
                remote_wait_reason,
            })
        } else {
            if self.set_standalone_online(&peer.id, false).await {
                state.broadcast_peer_update(&peer.id).await;
            }
            let st = resp.status();
            let body = resp.text().await.unwrap_or_default();
            Err(FlockError::Internal(format!(
                "remote peer HTTP {st}: {body}"
            )))
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn dispatch_goal_task_to_remote(
        &self,
        state: &HubState,
        peer: &PeerProfile,
        goal_id: &str,
        goal_room_id: &str,
        task_id: &str,
        task_key: &str,
        task_title: &str,
        workspace_path: &str,
        prompt_text: &str,
        lease_timeout_secs: u64,
        verify_cmd: Option<String>,
        projection: Option<flock_core::ProjectionRef>,
    ) -> Result<()> {
        let PeerEndpoint::Remote {
            remote_hub_id: Some(ref hid),
            ref remote_peer_id,
            ..
        } = peer.endpoint
        else {
            return Err(FlockError::InvalidRequest(
                "remote goal dispatch requires a registered RemoteHub (add or pair the remote machine first)".to_string(),
            ));
        };

        let Some(hub) = state.store.get_remote_hub(hid)? else {
            return Err(FlockError::NotFound(format!("unknown remote hub '{hid}'")));
        };
        let cfg = self.config.read().await.clone();
        let target_rpid = remote_peer_id
            .as_deref()
            .unwrap_or_else(|| strip_peer_prefix(&peer.id))
            .to_string();

        let callback_url = cfg.external_url.clone().or_else(|| {
            (cfg.enabled && cfg.listen_mode == FederationListenMode::LanAllInterfaces)
                .then(|| self.lan_urls().into_iter().next())
                .flatten()
        });

        let req = FederationGoalDispatchRequest {
            origin_node_id: cfg.node_id.clone(),
            origin_goal_id: goal_id.to_string(),
            origin_room_id: goal_room_id.to_string(),
            origin_callback_url: callback_url,
            origin_callback_token: None,
            task_id: task_id.to_string(),
            task_key: task_key.to_string(),
            task_title: task_title.to_string(),
            target_peer_id: target_rpid.clone(),
            workspace_path: workspace_path.to_string(),
            prompt_text: prompt_text.to_string(),
            lease_timeout_secs,
            verify_cmd,
            projection,
        };

        let res = self
            .rpc_to_hub(
                state,
                &hub,
                "goal_dispatch",
                "/api/v1/federation/goals/dispatch",
                &serde_json::to_value(&req)?,
                Duration::from_secs(30),
            )
            .await?;

        let remote_room_id = res
            .get("remote_room_id")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();

        state
            .store
            .upsert_federation_goal_link(&flock_core::FederationGoalLink {
                local_task_id: task_id.to_string(),
                local_goal_id: goal_id.to_string(),
                remote_hub_id: hub.id.clone(),
                remote_room_id: remote_room_id.clone(),
                remote_peer_id: target_rpid.clone(),
                local_peer_id: peer.id.clone(),
                created_at: now_unix_ms(),
            })?;

        if !remote_room_id.is_empty() {
            let runtime_node_id = self
                .hub_runtime
                .read()
                .await
                .get(&hub.id)
                .and_then(|r| r.remote_node_id.clone());
            let _ = state.store.upsert_federation_room_link(&FederationRoomLink {
                local_room_id: goal_room_id.to_string(),
                remote_hub_id: hub.id.clone(),
                remote_room_id,
                remote_peer_id: target_rpid,
                local_peer_id: peer.id.clone(),
                origin_token_id: None,
                verified_node_id: hub.remote_node_id.clone().or(runtime_node_id),
                updated_at: now_unix_ms(),
            });
        }

        Ok(())
    }

    pub async fn answer_remote_goal_task(
        &self,
        state: &HubState,
        peer: &PeerProfile,
        task_id: &str,
        answer_text: &str,
        worker_session_id: Option<&str>,
    ) -> Result<()> {
        let PeerEndpoint::Remote {
            remote_hub_id: Some(ref hid),
            ref remote_peer_id,
            ..
        } = peer.endpoint
        else {
            return Err(FlockError::InvalidRequest(
                "peer is not linked to a remote hub".to_string(),
            ));
        };
        let Some(hub) = state.store.get_remote_hub(hid)? else {
            return Err(FlockError::NotFound(format!("unknown remote hub '{hid}'")));
        };
        let target_rpid = remote_peer_id
            .as_deref()
            .unwrap_or_else(|| strip_peer_prefix(&peer.id))
            .to_string();
        let req = FederationGoalAnswerRequest {
            task_id: task_id.to_string(),
            target_peer_id: target_rpid,
            answer_text: answer_text.to_string(),
            worker_session_id: worker_session_id.map(str::to_string),
        };
        self.rpc_to_hub(
            state,
            &hub,
            "goal_answer",
            "/api/v1/federation/goals/answer",
            &serde_json::to_value(&req)?,
            Duration::from_secs(30),
        )
        .await?;
        Ok(())
    }

    pub async fn cancel_remote_goal_task(
        &self,
        state: &HubState,
        peer: &PeerProfile,
        task_id: &str,
        worker_session_id: Option<&str>,
        reason: Option<&str>,
    ) -> Result<()> {
        let PeerEndpoint::Remote {
            remote_hub_id: Some(ref hid),
            ref remote_peer_id,
            ..
        } = peer.endpoint
        else {
            return Ok(());
        };
        let Ok(Some(hub)) = state.store.get_remote_hub(hid) else {
            return Ok(());
        };
        let target_rpid = remote_peer_id
            .as_deref()
            .unwrap_or_else(|| strip_peer_prefix(&peer.id))
            .to_string();
        let req = FederationGoalCancelRequest {
            task_id: task_id.to_string(),
            target_peer_id: target_rpid,
            worker_session_id: worker_session_id.map(str::to_string),
            reason: reason.map(str::to_string),
        };
        let _ = self
            .rpc_to_hub(
                state,
                &hub,
                "goal_cancel",
                "/api/v1/federation/goals/cancel",
                &serde_json::to_value(&req)?,
                Duration::from_secs(5),
            )
            .await;
        Ok(())
    }

    pub async fn mirror_local_message_to_federation(
        &self,
        state: &Arc<HubState>,
        msg: &ChatMessage,
        directly_dispatched_hubs: &HashSet<String>,
    ) {
        // Don't re-mirror messages that originated from a remote/cloud peer via federation
        if let Ok(Some(sender)) = state.store.get_peer(&msg.from_peer)
            && matches!(
                sender.endpoint,
                PeerEndpoint::Remote { .. } | PeerEndpoint::CloudPull { .. }
            )
        {
            return;
        }
        if msg.from_peer.starts_with("remote:") {
            return;
        }
        let mut links = match state.store.find_room_links_by_local(&msg.room_id) {
            Ok(links) => links,
            Err(_) => return,
        };
        if links.is_empty() {
            links = state
                .store
                .find_room_links_by_remote_room(&msg.room_id)
                .unwrap_or_default();
        }
        if links.is_empty() {
            return;
        }
        let effective_session = msg.from_session.clone().or_else(|| {
            if msg.from_peer.eq_ignore_ascii_case("human") || msg.from_peer == "goal-system" {
                return None;
            }
            state
                .store
                .list_deliveries(None, 200)
                .unwrap_or_default()
                .into_iter()
                .find(|d| {
                    d.room_id == msg.room_id
                        && d.target_peer == msg.from_peer
                        && matches!(
                            d.status,
                            flock_core::DeliveryStatus::Dispatched
                                | flock_core::DeliveryStatus::Delivered
                        )
                        && d.target_session
                            .as_deref()
                            .map(str::trim)
                            .is_some_and(|s| !s.is_empty() && !s.starts_with("__new__:"))
                })
                .and_then(|d| d.target_session)
                .or_else(|| state.latest_active_room_peer_session(&msg.room_id, &msg.from_peer))
        });
        let mut effective_msg = msg.clone();
        if effective_msg.from_session.is_none() {
            effective_msg.from_session = effective_session.clone();
        }
        let mut pushed_targets: HashSet<String> = HashSet::new();
        for link in links {
            if !pushed_targets.insert(format!("{}:{}", link.remote_hub_id, link.remote_room_id)) {
                continue;
            }
            if directly_dispatched_hubs.contains(&link.remote_hub_id) {
                continue;
            }
            let event = FederationPushEvent::PeerReply {
                origin_room_id: link.remote_room_id.clone(),
                remote_room_id: msg.room_id.clone(),
                remote_peer_id: msg.from_peer.clone(),
                content: msg.content.clone(),
                from_session: effective_session.clone(),
                reply_to: msg.reply_to.clone(),
                message: Some(effective_msg.clone()),
            };
            let _ = self
                .push_event_to_node(state, &link.remote_hub_id, None, None, event)
                .await;
        }
    }

    pub async fn mirror_stream_delta_to_federation(
        &self,
        state: &HubState,
        delta: &flock_core::StreamDeltaPayload,
    ) {
        let Some(ref room_id) = delta.room_id else {
            return;
        };
        // Avoid re-broadcasting deltas that came from remote/cloud peers
        if let Ok(Some(sender)) = state.store.get_peer(&delta.peer_id)
            && matches!(
                sender.endpoint,
                PeerEndpoint::Remote { .. } | PeerEndpoint::CloudPull { .. }
            )
        {
            return;
        }
        let Ok(links) = state.store.find_room_links_by_local(room_id) else {
            return;
        };
        if links.is_empty() {
            return;
        }
        let mut seen = HashSet::new();
        for link in links {
            if !seen.insert(format!("{}:{}", link.remote_hub_id, link.remote_room_id)) {
                continue;
            }
            let ev = FederationPushEvent::StreamDelta {
                origin_room_id: link.remote_room_id.clone(),
                remote_peer_id: delta.peer_id.clone(),
                delta: delta.clone(),
            };
            let _ = self
                .push_event_to_node(state, &link.remote_hub_id, None, None, ev)
                .await;
        }
    }

    pub async fn push_event_to_node(
        &self,
        state: &HubState,
        node_or_hub_id: &str,
        callback_url: Option<&str>,
        callback_token: Option<&str>,
        event: FederationPushEvent,
    ) -> Result<()> {
        let is_stream_delta = matches!(event, FederationPushEvent::StreamDelta { .. });
        if let Some(conn) = self.get_active_conn_for_node(node_or_hub_id, state).await {
            if is_stream_delta {
                if conn.send_event(event.clone()).await.is_ok() {
                    return Ok(());
                }
            } else {
                let payload = serde_json::to_value(&event)?;
                match conn
                    .send_rpc_classified("push_event", payload, Duration::from_secs(12))
                    .await
                {
                    Ok(_) => return Ok(()),
                    Err(WsRpcError::Remote(err)) => {
                        if err.to_string().contains("unsupported federation RPC method") {
                            if conn.send_event(event.clone()).await.is_ok() {
                                return Ok(());
                            }
                        } else {
                            return Err(err);
                        }
                    }
                    Err(WsRpcError::Transport(_) | WsRpcError::Timeout(_)) => {}
                }
            }
        }
        let hub_opt = state
            .store
            .get_remote_hub_by_node_id(node_or_hub_id)
            .ok()
            .flatten()
            .or_else(|| state.store.get_remote_hub(node_or_hub_id).ok().flatten());
        if let Some(hub) = hub_opt
            && hub.enabled
        {
            let payload = serde_json::to_value(&event)?;
            if self
                .http_post_hub(
                    &state.http_client,
                    &hub,
                    "/api/v1/federation/push",
                    &payload,
                    Duration::from_secs(15),
                )
                .await
                .is_ok()
            {
                return Ok(());
            }
        }
        if let Some(cb) = callback_url.map(str::trim).filter(|s| is_http_federation_url(s)) {
            let endpoint = format!("{}/api/v1/federation/push", cb.trim_end_matches('/'));
            let mut req = state
                .http_client
                .post(&endpoint)
                .json(&event)
                .timeout(Duration::from_secs(15));
            if let Some(tok) = callback_token.map(str::trim).filter(|s| !s.is_empty()) {
                req = req.bearer_auth(tok);
            }
            let resp = req
                .send()
                .await
                .map_err(|e| FlockError::Internal(format!("callback push failed: {e}")))?;
            if resp.status().is_success() {
                return Ok(());
            }
            return Err(FlockError::Internal(format!(
                "callback push HTTP {}",
                resp.status()
            )));
        }
        Err(FlockError::NotFound(format!(
            "no active WS or reachable callback URL for node '{node_or_hub_id}'"
        )))
    }

    pub async fn query_federated_sessiongraph(
        &self,
        state: &Arc<HubState>,
        query: SessionGraphQuery,
        node_filter: Option<&str>,
    ) -> std::result::Result<Value, SessionGraphError> {
        let raw_op = query
            .operation
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("search")
            .to_ascii_lowercase();
        let is_cards_mode = query
            .mode
            .as_deref()
            .map(str::trim)
            .is_some_and(|m| m.eq_ignore_ascii_case("cards"));
        let op = if raw_op == "search" && is_cards_mode {
            "recall".to_string()
        } else {
            raw_op
        };
        let node_raw = node_filter
            .map(str::trim)
            .filter(|s| !s.is_empty());

        let is_local_only = matches!(node_raw, Some(n) if n.eq_ignore_ascii_case("local"));
        let is_explicit_all = matches!(node_raw, Some(n) if n.eq_ignore_ascii_case("all"));
        let specific_target = node_raw.filter(|n| {
            !n.eq_ignore_ascii_case("local") && !n.eq_ignore_ascii_case("all")
        });

        let cfg = self.config.read().await.clone();

        let rpc_timeout = sessiongraph_rpc_timeout(&op);

        // Specific remote hub selected
        if let Some(target) = specific_target
            && !target.eq_ignore_ascii_case(&cfg.node_id)
            && !target.eq_ignore_ascii_case(&cfg.display_name)
        {
            let hubs = state
                .store
                .list_remote_hubs()
                .map_err(|e| SessionGraphError::Io(e.to_string()))?;
            let matched = hubs
                .into_iter()
                .find(|h| hub_matches_node_filter(h, target))
                .ok_or_else(|| {
                    SessionGraphError::NotFound(format!("unknown federation node '{target}'"))
                })?;
            let mut val = self
                .rpc_to_hub(
                    state,
                    &matched,
                    "sessiongraph_query",
                    "/api/v1/federation/sessiongraph/query",
                    &serde_json::to_value(&query)
                        .map_err(|e| SessionGraphError::Io(e.to_string()))?,
                    rpc_timeout,
                )
                .await
                .map_err(flock_err_to_sessiongraph_err)?;
            tag_sessiongraph_value(&mut val, &matched.id, &matched.display_name, &matched.peer_prefix);
            return Ok(val);
        }

        // Local-only query (or explicit local node)
        if is_local_only
            || specific_target.is_some()
            || (op == "index" && !is_explicit_all)
        {
            let mut val = run_local_sessiongraph_query(state, query).await?;
            tag_sessiongraph_value(&mut val, "local", &cfg.display_name, "local");
            return Ok(val);
        }

        let online_hubs = self.list_online_enabled_hubs(state).await;
        if online_hubs.is_empty() {
            let mut val = run_local_sessiongraph_query(state, query).await?;
            tag_sessiongraph_value(&mut val, "local", &cfg.display_name, "local");
            return Ok(val);
        }

        // Single-session detail operations: try local first, then fan out concurrently across
        // online remote hubs on NotFound (returning the first Ok instead of stacking timeouts).
        // `touched` without `session_id` is a workspace/global query and must fan out across all nodes.
        let has_session_id = query
            .session_id
            .as_deref()
            .map(str::trim)
            .is_some_and(|s| !s.is_empty());
        if matches!(op.as_str(), "session" | "event" | "trace")
            || (op == "touched" && has_session_id)
        {
            match run_local_sessiongraph_query(state, query.clone()).await {
                Ok(mut val) => {
                    tag_sessiongraph_value(&mut val, "local", &cfg.display_name, "local");
                    return Ok(val);
                }
                Err(SessionGraphError::NotFound(_)) => {
                    let payload = serde_json::to_value(&query)
                        .map_err(|e| SessionGraphError::Io(e.to_string()))?;
                    if let Some((hub, mut val)) = first_ok_concurrent(online_hubs, |hub| {
                        let st = Arc::clone(state);
                        let p = payload.clone();
                        async move {
                            self.rpc_to_hub(
                                &st,
                                &hub,
                                "sessiongraph_query",
                                "/api/v1/federation/sessiongraph/query",
                                &p,
                                rpc_timeout,
                            )
                            .await
                        }
                    })
                    .await
                    {
                        tag_sessiongraph_value(
                            &mut val,
                            &hub.id,
                            &hub.display_name,
                            &hub.peer_prefix,
                        );
                        return Ok(val);
                    }
                    return Err(SessionGraphError::NotFound(format!(
                        "session '{}' not found on local or remote hubs",
                        query.session_id.as_deref().unwrap_or("")
                    )));
                }
                Err(e) => return Err(e),
            }
        }

        // Fan-out operations: search, recall, timeline, workspaces, touched (without session_id), status, index(node=all)
        let is_paginated_op = matches!(
            op.as_str(),
            "search" | "recall" | "timeline" | "workspaces" | "touched"
        );
        let default_limit = match op.as_str() {
            "recall" => 5,
            "touched" => 50,
            _ => 25,
        };
        let limit = query.limit.unwrap_or(default_limit).min(200);
        let offset = query.offset.unwrap_or(0);
        let node_query = if is_paginated_op {
            let mut q = query.clone();
            q.offset = Some(0);
            q.limit = Some(if limit == 0 {
                0
            } else {
                offset.saturating_add(limit)
            });
            q
        } else {
            query.clone()
        };
        let local_fut = run_local_sessiongraph_query(state, node_query.clone());
        let remote_payload =
            serde_json::to_value(&node_query).map_err(|e| SessionGraphError::Io(e.to_string()))?;
        let remote_futs = online_hubs.into_iter().map(|hub| {
            let st = Arc::clone(state);
            let p = remote_payload.clone();
            async move {
                let res = self
                    .rpc_to_hub(
                        &st,
                        &hub,
                        "sessiongraph_query",
                        "/api/v1/federation/sessiongraph/query",
                        &p,
                        rpc_timeout,
                    )
                    .await;
                (hub, res)
            }
        });

        let (local_res, remote_results) =
            tokio::join!(local_fut, futures_util::future::join_all(remote_futs));
        let mut base = local_res?;
        tag_sessiongraph_value(&mut base, "local", &cfg.display_name, "local");

        let mut remote_errors: Vec<Value> = Vec::new();
        let mut remote_ok: Vec<(RemoteHubRecord, Value)> = Vec::new();
        for (hub, res) in remote_results {
            match res {
                Ok(mut val) => {
                    tag_sessiongraph_value(&mut val, &hub.id, &hub.display_name, &hub.peer_prefix);
                    remote_ok.push((hub, val));
                }
                Err(e) => {
                    remote_errors.push(json!({
                        "hubId": hub.id,
                        "displayName": hub.display_name,
                        "error": e.to_string(),
                    }));
                }
            }
        }

        match op.as_str() {
            "search" => {
                let mut all_hits = base
                    .get("hits")
                    .and_then(Value::as_array)
                    .cloned()
                    .unwrap_or_default();
                let mut total = base.get("total").and_then(Value::as_u64).unwrap_or(all_hits.len() as u64);
                let mut truncated = base.get("truncated").and_then(Value::as_bool).unwrap_or(false);
                for (_, val) in remote_ok {
                    if let Some(arr) = val.get("hits").and_then(Value::as_array) {
                        all_hits.extend(arr.iter().cloned());
                    }
                    total += val.get("total").and_then(Value::as_u64).unwrap_or(0);
                    truncated |= val.get("truncated").and_then(Value::as_bool).unwrap_or(false);
                }
                all_hits.sort_by(|a, b| {
                    let sb = b.get("score").and_then(Value::as_f64).unwrap_or(0.0);
                    let sa = a.get("score").and_then(Value::as_f64).unwrap_or(0.0);
                    sb.partial_cmp(&sa)
                        .unwrap_or(std::cmp::Ordering::Equal)
                        .then_with(|| {
                            let tb = b.get("time").and_then(Value::as_i64).unwrap_or(0);
                            let ta = a.get("time").and_then(Value::as_i64).unwrap_or(0);
                            tb.cmp(&ta)
                        })
                });
                let (paged_hits, out_truncated) = if limit == 0 {
                    (Vec::new(), total > offset as u64)
                } else {
                    let had_more = all_hits.len() > offset.saturating_add(limit);
                    (
                        all_hits.into_iter().skip(offset).take(limit).collect(),
                        truncated || had_more,
                    )
                };
                if let Some(obj) = base.as_object_mut() {
                    obj.insert("hits".to_string(), Value::Array(paged_hits));
                    obj.insert("total".to_string(), json!(total));
                    obj.insert("truncated".to_string(), json!(out_truncated));
                    if !remote_errors.is_empty() {
                        obj.insert("remoteErrors".to_string(), Value::Array(remote_errors));
                    }
                }
            }
            "recall" => {
                let remote_vals: Vec<Value> = remote_ok.into_iter().map(|(_, val)| val).collect();
                merge_recall_fanout(&mut base, remote_vals, remote_errors, offset, limit);
            }
            "timeline" => {
                let mut all_sessions = base
                    .get("sessions")
                    .and_then(Value::as_array)
                    .cloned()
                    .unwrap_or_default();
                let mut truncated = base.get("truncated").and_then(Value::as_bool).unwrap_or(false);
                for (_, val) in remote_ok {
                    if let Some(arr) = val.get("sessions").and_then(Value::as_array) {
                        all_sessions.extend(arr.iter().cloned());
                    }
                    truncated |= val.get("truncated").and_then(Value::as_bool).unwrap_or(false);
                }
                all_sessions.sort_by(|a, b| {
                    let tb = b.get("lastAt").and_then(Value::as_i64).unwrap_or(0);
                    let ta = a.get("lastAt").and_then(Value::as_i64).unwrap_or(0);
                    tb.cmp(&ta)
                });
                let (paged_sessions, out_truncated) = if limit == 0 {
                    (Vec::new(), false)
                } else {
                    let had_more = all_sessions.len() > offset.saturating_add(limit);
                    (
                        all_sessions.into_iter().skip(offset).take(limit).collect(),
                        truncated || had_more,
                    )
                };
                if let Some(obj) = base.as_object_mut() {
                    obj.insert("sessions".to_string(), Value::Array(paged_sessions));
                    obj.insert("truncated".to_string(), json!(out_truncated));
                    if !remote_errors.is_empty() {
                        obj.insert("remoteErrors".to_string(), Value::Array(remote_errors));
                    }
                }
            }
            "workspaces" => {
                let mut all_ws = base
                    .get("workspaces")
                    .and_then(Value::as_array)
                    .cloned()
                    .unwrap_or_default();
                for (_, val) in remote_ok {
                    if let Some(arr) = val.get("workspaces").and_then(Value::as_array) {
                        all_ws.extend(arr.iter().cloned());
                    }
                }
                all_ws.sort_by(|a, b| {
                    let tb = b.get("lastAt").and_then(Value::as_i64).unwrap_or(0);
                    let ta = a.get("lastAt").and_then(Value::as_i64).unwrap_or(0);
                    tb.cmp(&ta)
                });
                let total_ws = all_ws.len() as i64;
                let paged_ws: Vec<Value> = if limit == 0 {
                    Vec::new()
                } else {
                    all_ws.into_iter().skip(offset).take(limit).collect()
                };
                if let Some(obj) = base.as_object_mut() {
                    obj.insert("workspaces".to_string(), Value::Array(paged_ws));
                    obj.insert("total".to_string(), json!(total_ws));
                    if !remote_errors.is_empty() {
                        obj.insert("remoteErrors".to_string(), Value::Array(remote_errors));
                    }
                }
            }
            "touched" => {
                let mut all_files = base
                    .get("files")
                    .and_then(Value::as_array)
                    .cloned()
                    .unwrap_or_default();
                let mut total = base
                    .get("total")
                    .and_then(Value::as_u64)
                    .unwrap_or(all_files.len() as u64);
                let mut truncated = base
                    .get("truncated")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                for (_, val) in remote_ok {
                    if let Some(arr) = val.get("files").and_then(Value::as_array) {
                        all_files.extend(arr.iter().cloned());
                    }
                    total += val.get("total").and_then(Value::as_u64).unwrap_or(0);
                    truncated |= val.get("truncated").and_then(Value::as_bool).unwrap_or(false);
                }
                all_files.sort_by(|a, b| {
                    let tb = b.get("lastAt").and_then(Value::as_i64).unwrap_or(0);
                    let ta = a.get("lastAt").and_then(Value::as_i64).unwrap_or(0);
                    tb.cmp(&ta)
                        .then_with(|| {
                            let cb = b.get("count").and_then(Value::as_u64).unwrap_or(0);
                            let ca = a.get("count").and_then(Value::as_u64).unwrap_or(0);
                            cb.cmp(&ca)
                        })
                        .then_with(|| {
                            let pa = a.get("path").and_then(Value::as_str).unwrap_or("");
                            let pb = b.get("path").and_then(Value::as_str).unwrap_or("");
                            pa.cmp(pb)
                        })
                });
                let (paged_files, out_truncated) = if limit == 0 {
                    (Vec::new(), total > offset as u64)
                } else {
                    let had_more = all_files.len() > offset.saturating_add(limit);
                    (
                        all_files.into_iter().skip(offset).take(limit).collect(),
                        truncated || had_more,
                    )
                };
                if let Some(obj) = base.as_object_mut() {
                    obj.insert("files".to_string(), Value::Array(paged_files));
                    obj.insert("total".to_string(), json!(total));
                    obj.insert("truncated".to_string(), json!(out_truncated));
                    if !remote_errors.is_empty() {
                        obj.insert("remoteErrors".to_string(), Value::Array(remote_errors));
                    }
                }
            }
            "status" => {
                let remote_nodes: Vec<Value> = remote_ok
                    .into_iter()
                    .map(|(hub, val)| {
                        json!({
                            "hubId": hub.id,
                            "displayName": hub.display_name,
                            "peerPrefix": hub.peer_prefix,
                            "status": val,
                        })
                    })
                    .collect();
                if let Some(obj) = base.as_object_mut() {
                    obj.insert("remoteNodes".to_string(), Value::Array(remote_nodes));
                    if !remote_errors.is_empty() {
                        obj.insert("remoteErrors".to_string(), Value::Array(remote_errors));
                    }
                }
            }
            "index" => {
                let remote_reports: Vec<Value> = remote_ok
                    .into_iter()
                    .map(|(hub, val)| {
                        json!({
                            "hubId": hub.id,
                            "displayName": hub.display_name,
                            "report": val,
                        })
                    })
                    .collect();
                if let Some(obj) = base.as_object_mut() {
                    obj.insert("remoteReports".to_string(), Value::Array(remote_reports));
                    if !remote_errors.is_empty() {
                        obj.insert("remoteErrors".to_string(), Value::Array(remote_errors));
                    }
                }
            }
            _ => {}
        }

        Ok(base)
    }

    async fn list_online_enabled_hubs(&self, state: &HubState) -> Vec<RemoteHubRecord> {
        let hubs = state.store.list_remote_hubs().unwrap_or_default();
        let rt_map = self.hub_runtime.read().await;
        let out_conns = self.outbound_conns.read().await;
        let in_conns = self.inbound_conns.read().await;
        hubs.into_iter()
            .filter(|h| {
                if !h.enabled {
                    return false;
                }
                let out_ws = out_conns
                    .get(&h.id)
                    .is_some_and(|c| !c.disconnected.load(Ordering::Acquire));
                let in_ws = h
                    .remote_node_id
                    .as_deref()
                    .or_else(|| {
                        rt_map
                            .get(&h.id)
                            .and_then(|r| r.remote_node_id.as_deref())
                    })
                    .is_some_and(|nid| {
                        in_conns
                            .get(nid)
                            .is_some_and(|c| !c.disconnected.load(Ordering::Acquire))
                    });
                let rt_ok = rt_map.get(&h.id).is_some_and(|r| r.online);
                out_ws || in_ws || rt_ok
            })
            .collect()
    }

    fn record_mirrored_msg_if_new(&self, msg_id: &str) -> bool {
        let mut ring = self
            .recent_mirrored_msgs
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if ring.iter().any(|id| id == msg_id) {
            return false;
        }
        if ring.len() >= 512 {
            ring.pop_front();
        }
        ring.push_back(msg_id.to_string());
        true
    }
}

fn hub_matches_node_filter(hub: &RemoteHubRecord, needle: &str) -> bool {
    let n = needle.trim();
    hub.id.eq_ignore_ascii_case(n)
        || hub.peer_prefix.eq_ignore_ascii_case(n)
        || hub.display_name.eq_ignore_ascii_case(n)
        || hub
            .remote_node_id
            .as_deref()
            .is_some_and(|rid| rid.eq_ignore_ascii_case(n))
}

fn tag_sessiongraph_value(val: &mut Value, node_id: &str, node_name: &str, peer_prefix: &str) {
    let Some(obj) = val.as_object_mut() else {
        return;
    };
    obj.insert("nodeId".to_string(), json!(node_id));
    obj.insert("nodeName".to_string(), json!(node_name));
    obj.insert("peerPrefix".to_string(), json!(peer_prefix));
    for array_key in ["hits", "cards", "sessions", "workspaces", "entries", "files"] {
        if let Some(arr) = obj.get_mut(array_key).and_then(Value::as_array_mut) {
            for item in arr {
                if let Some(item_obj) = item.as_object_mut() {
                    item_obj.insert("nodeId".to_string(), json!(node_id));
                    item_obj.insert("nodeName".to_string(), json!(node_name));
                    item_obj.insert("peerPrefix".to_string(), json!(peer_prefix));
                }
            }
        }
    }
}

fn is_wide_token_char(ch: char) -> bool {
    let cp = ch as u32;
    matches!(
        cp,
        0x3000..=0x303F
            | 0x3040..=0x30FF
            | 0x3400..=0x4DBF
            | 0x4E00..=0x9FFF
            | 0xAC00..=0xD7AF
            | 0xF900..=0xFAFF
            | 0xFF00..=0xFFEF
            | 0x20000..=0x2EBFF
    )
}

fn estimate_recall_tokens(text: &str) -> usize {
    if text.is_empty() {
        return 0;
    }
    let mut wide = 0usize;
    let mut other = 0usize;
    for ch in text.chars() {
        if is_wide_token_char(ch) {
            wide += 1;
        } else {
            other += 1;
        }
    }
    let est = (wide as f64) * 0.70 + (other as f64) * 0.285;
    (est.ceil() as usize).max(1)
}

fn estimate_recall_metrics(cards: &[Value]) -> (usize, usize) {
    if cards.is_empty() {
        return (0, 0);
    }
    let serialized = serde_json::to_string(cards).unwrap_or_else(|_| "[]".to_string());
    let chars = serialized.chars().count();
    let tokens = estimate_recall_tokens(&serialized);
    (chars, tokens)
}

fn truncate_json_str_chars(s: &str, max_chars: usize) -> String {
    if s.chars().count() <= max_chars {
        return s.to_string();
    }
    if max_chars <= 1 {
        return "…".to_string();
    }
    let mut end = s.len();
    if let Some((idx, _)) = s.char_indices().nth(max_chars - 1) {
        end = idx;
    }
    format!("{}…", &s[..end])
}

fn enforce_federated_recall_budget(cards: &mut [Value], target_chars: usize) {
    let measure = |items: &[Value]| -> usize {
        serde_json::to_string(items)
            .map(|s| s.chars().count())
            .unwrap_or(0)
    };
    if measure(cards) <= target_chars {
        return;
    }
    for cap in [120usize, 80, 48, 24] {
        for card in cards.iter_mut() {
            if let Some(obj) = card.as_object_mut()
                && let Some(d) = obj.get("digest").and_then(Value::as_str).map(str::to_string)
                && d.chars().count() > cap
            {
                obj.insert("digest".to_string(), json!(truncate_json_str_chars(&d, cap)));
            }
        }
        if measure(cards) <= target_chars {
            return;
        }
    }
    for card in cards.iter_mut() {
        if let Some(obj) = card.as_object_mut() {
            if let Some(files) = obj.get_mut("files").and_then(Value::as_array_mut) {
                files.truncate(1);
            }
            if let Some(t) = obj.get("title").and_then(Value::as_str).map(str::to_string)
                && t.chars().count() > 24
            {
                obj.insert("title".to_string(), json!(truncate_json_str_chars(&t, 24)));
            }
        }
    }
    if measure(cards) <= target_chars {
        return;
    }
    for idx in 0..cards.len() {
        if let Some(obj) = cards[idx].as_object_mut() {
            obj.insert("files".to_string(), json!([]));
            obj.remove("title");
        }
        if measure(cards) <= target_chars {
            return;
        }
    }
}

async fn first_ok_concurrent<T, F, Fut>(items: Vec<T>, f: F) -> Option<(T, Value)>
where
    T: Clone,
    F: Fn(T) -> Fut,
    Fut: std::future::Future<Output = Result<Value>>,
{
    use futures_util::stream::{FuturesUnordered, StreamExt};
    let mut futs = FuturesUnordered::new();
    for item in items {
        let fut = f(item.clone());
        futs.push(async move { (item, fut.await) });
    }
    while let Some((item, res)) = futs.next().await {
        if let Ok(val) = res {
            return Some((item, val));
        }
    }
    None
}

#[derive(Debug, Default, Clone, Copy)]
struct RecallMatchSignals {
    exact_and: bool,
    term_coverage: Option<f64>,
    vec_score: Option<f64>,
    has_cross_signals: bool,
}

fn extract_recall_match_signals(card: &Value) -> RecallMatchSignals {
    let Some(ms) = card.get("matchSignals").and_then(Value::as_object) else {
        return RecallMatchSignals::default();
    };
    let exact_and_opt = ms.get("exactAnd").and_then(Value::as_bool);
    let term_coverage = ms
        .get("termCoverage")
        .and_then(Value::as_f64)
        .filter(|v| v.is_finite())
        .map(|v| v.clamp(0.0, 1.0));
    let vec_score = ms
        .get("vecScore")
        .and_then(Value::as_f64)
        .filter(|v| v.is_finite())
        .map(|v| v.clamp(0.0, 1.0));
    RecallMatchSignals {
        exact_and: exact_and_opt.unwrap_or(false),
        term_coverage,
        vec_score,
        has_cross_signals: exact_and_opt.is_some()
            || term_coverage.is_some()
            || vec_score.is_some(),
    }
}

fn compute_recall_comparable_score(
    signals: RecallMatchSignals,
    raw_score: f64,
    node_max_score: f64,
) -> f64 {
    let exact_boost = if signals.exact_and { 0.40 } else { 0.0 };
    let coverage = signals.term_coverage.unwrap_or(0.0);
    let vec = signals.vec_score.unwrap_or(0.0);
    let norm_rrf = if node_max_score > 0.0 && raw_score.is_finite() && raw_score > 0.0 {
        (raw_score / node_max_score).clamp(0.0, 1.0)
    } else {
        0.0
    };
    exact_boost + 0.30 * coverage + 0.20 * vec + 0.10 * norm_rrf
}

/// Merge local and remote `recall` responses across sparse and dense hubs.
///
/// When cards carry cross-corpus comparable `matchSignals` (`exactAnd`, `termCoverage`,
/// or `vecScore`), ranks by `exactAnd` boost + `termCoverage` + absolute `vecScore` +
/// normalized local RRF fallback so a low-signal #1 hit on a sparse hub does not beat a
/// strong exact match on a dense hub. Falls back cleanly to raw `score` desc + `time` desc
/// when no card carries those fields (backward compatibility with legacy v4/v5 nodes).
fn merge_recall_fanout(
    base: &mut Value,
    remote_vals: Vec<Value>,
    remote_errors: Vec<Value>,
    offset: usize,
    limit: usize,
) {
    let mut all_cards = base
        .get("cards")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let mut total = base
        .get("total")
        .and_then(Value::as_u64)
        .unwrap_or(all_cards.len() as u64);
    let mut truncated = base
        .get("truncated")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let mut degraded = base
        .get("degraded")
        .and_then(Value::as_bool)
        .unwrap_or(false);

    for val in remote_vals {
        if let Some(arr) = val.get("cards").and_then(Value::as_array) {
            all_cards.extend(arr.iter().cloned());
        }
        total += val.get("total").and_then(Value::as_u64).unwrap_or(0);
        truncated |= val
            .get("truncated")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        degraded |= val
            .get("degraded")
            .and_then(Value::as_bool)
            .unwrap_or(false);
    }

    let any_cross_signals = all_cards
        .iter()
        .any(|c| extract_recall_match_signals(c).has_cross_signals);

    if any_cross_signals {
        let mut node_max_scores: std::collections::HashMap<String, f64> =
            std::collections::HashMap::new();
        for card in &all_cards {
            let node_id = card
                .get("nodeId")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            let raw_score = card
                .get("score")
                .and_then(Value::as_f64)
                .filter(|v| v.is_finite() && *v > 0.0)
                .unwrap_or(0.0);
            node_max_scores
                .entry(node_id)
                .and_modify(|m| {
                    if raw_score > *m {
                        *m = raw_score;
                    }
                })
                .or_insert(raw_score);
        }

        all_cards.sort_by(|a, b| {
            let node_a = a.get("nodeId").and_then(Value::as_str).unwrap_or("");
            let node_b = b.get("nodeId").and_then(Value::as_str).unwrap_or("");
            let raw_a = a
                .get("score")
                .and_then(Value::as_f64)
                .filter(|v| v.is_finite())
                .unwrap_or(0.0);
            let raw_b = b
                .get("score")
                .and_then(Value::as_f64)
                .filter(|v| v.is_finite())
                .unwrap_or(0.0);
            let comp_a = compute_recall_comparable_score(
                extract_recall_match_signals(a),
                raw_a,
                node_max_scores.get(node_a).copied().unwrap_or(0.0),
            );
            let comp_b = compute_recall_comparable_score(
                extract_recall_match_signals(b),
                raw_b,
                node_max_scores.get(node_b).copied().unwrap_or(0.0),
            );
            comp_b
                .total_cmp(&comp_a)
                .then_with(|| raw_b.total_cmp(&raw_a))
                .then_with(|| {
                    let tb = b.get("time").and_then(Value::as_i64).unwrap_or(0);
                    let ta = a.get("time").and_then(Value::as_i64).unwrap_or(0);
                    tb.cmp(&ta)
                })
        });
    } else {
        all_cards.sort_by(|a, b| {
            let sb = b
                .get("score")
                .and_then(Value::as_f64)
                .filter(|v| v.is_finite())
                .unwrap_or(f64::NEG_INFINITY);
            let sa = a
                .get("score")
                .and_then(Value::as_f64)
                .filter(|v| v.is_finite())
                .unwrap_or(f64::NEG_INFINITY);
            sb.total_cmp(&sa).then_with(|| {
                let tb = b.get("time").and_then(Value::as_i64).unwrap_or(0);
                let ta = a.get("time").and_then(Value::as_i64).unwrap_or(0);
                tb.cmp(&ta)
            })
        });
    }

    // Deduplicate identical (nodeId, sessionId, chunkIdx) cards (or shared flock_rooms across nodes).
    let mut seen_keys = std::collections::HashSet::new();
    let mut deduped_cards = Vec::with_capacity(all_cards.len());
    for card in all_cards {
        let node_id = card.get("nodeId").and_then(Value::as_str).unwrap_or("");
        let source = card.get("source").and_then(Value::as_str).unwrap_or("");
        let session_id = card.get("sessionId").and_then(Value::as_str).unwrap_or("");
        let chunk_idx = card.get("chunkIdx").and_then(Value::as_i64).unwrap_or(0);
        let key = if source == "flock_rooms" {
            format!("room:{session_id}:{chunk_idx}")
        } else {
            format!("{node_id}:{source}:{session_id}:{chunk_idx}")
        };
        if session_id.is_empty() || seen_keys.insert(key) {
            deduped_cards.push(card);
        }
    }

    let (mut paged_cards, out_truncated) = if limit == 0 {
        (Vec::new(), total > offset as u64)
    } else {
        let had_more = deduped_cards.len() > offset.saturating_add(limit);
        (
            deduped_cards.into_iter().skip(offset).take(limit).collect(),
            truncated || had_more,
        )
    };

    if !paged_cards.is_empty() && limit <= 5 {
        enforce_federated_recall_budget(&mut paged_cards, 2150);
    }

    let (total_chars, estimated_tokens) = estimate_recall_metrics(&paged_cards);
    if let Some(obj) = base.as_object_mut() {
        obj.insert("cards".to_string(), Value::Array(paged_cards));
        obj.insert("total".to_string(), json!(total));
        obj.insert("truncated".to_string(), json!(out_truncated));
        obj.insert("totalChars".to_string(), json!(total_chars));
        obj.insert("estimatedTokens".to_string(), json!(estimated_tokens));
        if degraded {
            obj.insert("degraded".to_string(), json!(true));
        }
        if !remote_errors.is_empty() {
            obj.insert("remoteErrors".to_string(), Value::Array(remote_errors));
        }
    }
}

async fn run_local_sessiongraph_query(
    state: &Arc<HubState>,
    query: SessionGraphQuery,
) -> std::result::Result<Value, SessionGraphError> {
    let sg = Arc::clone(&state.sessiongraph);
    let is_index_without_source = query
        .operation
        .as_deref()
        .map(str::trim)
        == Some("index")
        && query
            .source
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .is_none();

    if is_index_without_source {
        let cfg = state.load_sessiongraph_user_config();
        if cfg.initialized && !cfg.enabled_sources.is_empty() {
            return tokio::task::spawn_blocking(move || {
                let report = sg.index(IndexRequest {
                    force: query.force.unwrap_or(false),
                    workspace_filter: query.workspace,
                    session_filter: query.session_id,
                    sources: Some(cfg.enabled_sources),
                })?;
                let mut val = serde_json::to_value(&report)
                    .map_err(|e| SessionGraphError::Io(format!("serialize index report: {e}")))?;
                if let Some(obj) = val.as_object_mut() {
                    obj.insert("operation".to_owned(), Value::String("index".to_owned()));
                }
                Ok(val)
            })
            .await
            .map_err(|e| SessionGraphError::Io(format!("sessiongraph join error: {e}")))?;
        }
    }

    tokio::task::spawn_blocking(move || sg.query(query))
        .await
        .map_err(|e| SessionGraphError::Io(format!("sessiongraph join error: {e}")))?
}

fn ensure_unique_peer_prefix(
    state: &HubState,
    raw: &str,
    exclude_hub_id: Option<&str>,
) -> Result<String> {
    let base = normalize_peer_prefix(raw);
    let hubs = state.store.list_remote_hubs()?;
    let used: HashSet<String> = hubs
        .into_iter()
        .filter(|h| exclude_hub_id != Some(h.id.as_str()))
        .map(|h| h.peer_prefix.to_ascii_lowercase())
        .collect();
    if !used.contains(&base) {
        return Ok(base);
    }
    for i in 2..=99 {
        let cand = format!("{base}-{i}");
        if !used.contains(&cand) {
            return Ok(cand);
        }
    }
    Ok(format!("{base}-{}", &Uuid::new_v4().simple().to_string()[..4]))
}

pub fn strip_peer_prefix(peer_id: &str) -> &str {
    peer_id
        .split_once(':')
        .map(|(_, rest)| rest)
        .unwrap_or(peer_id)
}

fn resolve_standalone_auth_token(state: &HubState, auth_ref: Option<&str>) -> Option<String> {
    let raw = auth_ref?.trim();
    if raw.is_empty() {
        return None;
    }
    if let Some(hub_ref) = raw.strip_prefix("hub:") {
        let key = hub_ref.trim();
        if key.is_empty() {
            return None;
        }
        let hub = state
            .store
            .get_remote_hub(key)
            .ok()
            .flatten()
            .or_else(|| state.store.get_remote_hub_by_node_id(key).ok().flatten())?;
        let tok = hub.auth_token.trim();
        return (!tok.is_empty()).then(|| tok.to_string());
    }
    if let Some(var) = raw.strip_prefix("env:") {
        return std::env::var(var.trim())
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
    }
    if let Some(path) = raw.strip_prefix("file:") {
        return std::fs::read_to_string(path.trim())
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
    }
    Some(raw.to_string())
}

fn is_proxy_tun_or_benchmark_ip(ip: &IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => {
            let oct = v4.octets();
            // RFC 2544 benchmark range (198.18.0.0/15), commonly hijacked by Clash/Surge/mihomo TUN Fake-IP
            oct[0] == 198 && (oct[1] == 18 || oct[1] == 19)
        }
        IpAddr::V6(_) => false,
    }
}

fn lan_ip_priority(ip: &IpAddr) -> u8 {
    match ip {
        IpAddr::V4(v4) => {
            if v4.is_private() {
                0 // RFC 1918 LAN (192.168.x.x, 10.x.x.x, 172.16-31.x.x)
            } else if v4.octets()[0] == 100 && (v4.octets()[1] & 0b1100_0000) == 64 {
                1 // CGNAT / Tailscale (100.64.0.0/10)
            } else {
                2
            }
        }
        IpAddr::V6(v6) => {
            if v6.is_unique_local() {
                1
            } else {
                2
            }
        }
    }
}

fn filter_and_sort_lan_ips(candidates: impl IntoIterator<Item = IpAddr>) -> Vec<IpAddr> {
    let mut out: Vec<IpAddr> = Vec::new();
    for ip in candidates {
        let invalid = ip.is_loopback()
            || ip.is_unspecified()
            || ip.is_multicast()
            || matches!(ip, IpAddr::V4(v4) if v4.is_link_local())
            || is_proxy_tun_or_benchmark_ip(&ip);
        if invalid || out.contains(&ip) {
            continue;
        }
        out.push(ip);
    }
    out.sort_by_key(lan_ip_priority);
    out
}

fn detect_local_lan_ips() -> Vec<IpAddr> {
    // Probe RFC 1918 gateways first so proxy TUN default routes (e.g. 198.18.0.1) do not mask physical LAN IPs.
    const PROBE_TARGETS: [&str; 6] = [
        "192.168.1.1:80",
        "192.168.0.1:80",
        "10.0.0.1:80",
        "172.16.0.1:80",
        "100.64.0.1:80",
        "192.0.2.1:80",
    ];
    let mut found = Vec::new();
    for target in PROBE_TARGETS {
        if let Ok(sock) = StdUdpSocket::bind("0.0.0.0:0")
            && sock.connect(target).is_ok()
            && let Ok(addr) = sock.local_addr()
        {
            found.push(addr.ip());
        }
    }
    filter_and_sort_lan_ips(found)
}

pub async fn build_local_peer_descriptors(state: &HubState) -> Vec<RemotePeerDescriptor> {
    let Ok(peers) = state.store.list_peers() else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for p in peers {
        // Never re-export remote peers to avoid transitive loops
        if matches!(p.endpoint, PeerEndpoint::Remote { .. }) || p.harness_kind == HarnessKind::Remote {
            continue;
        }
        let online = state.is_peer_online(&p).await;
        let (inbound_mode, _, _) = state.peer_inbound_capabilities(&p).await;
        let active_sessions = state
            .store
            .list_sessions(Some(&p.id))
            .unwrap_or_default()
            .into_iter()
            .filter(|s| s.run_state != RunState::Offline)
            .count();
        out.push(RemotePeerDescriptor {
            id: p.id,
            display_name: p.display_name,
            aliases: p.aliases,
            harness_kind: p.harness_kind,
            capabilities: p.capabilities,
            description: p.description,
            online,
            inbound_mode,
            can_be_called: p.permissions.can_be_called,
            active_sessions,
        });
    }
    out
}

async fn poll_outbound_pairing(
    state: Arc<HubState>,
    target_url: String,
    request_id: String,
    poll_secret: String,
    callback_token: String,
    peer_prefix_opt: Option<String>,
) {
    let deadline = Instant::now() + Duration::from_millis(PAIR_REQUEST_TTL_MS as u64 + 5_000);
    let is_iroh = is_iroh_url(&target_url);
    let url = format!("{target_url}/api/v1/federation/pair/status/{request_id}");

    while Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(1_500)).await;
        let poll: PairStatusPollResponse = if is_iroh {
            match state
                .federation
                .iroh
                .pair_poll_over_iroh(
                    &state,
                    &target_url,
                    request_id.clone(),
                    poll_secret.clone(),
                )
                .await
            {
                Ok(p) => p,
                Err(_) => continue,
            }
        } else {
            let resp = state
                .http_client
                .get(&url)
                .header("x-flock-pair-secret", &poll_secret)
                .timeout(Duration::from_secs(5))
                .send()
                .await;

            let Ok(resp) = resp else {
                continue;
            };
            if !resp.status().is_success() {
                continue;
            }
            let Ok(parsed): std::result::Result<PairStatusPollResponse, _> = resp.json().await
            else {
                continue;
            };
            parsed
        };

        match poll.status {
            PairRequestStatus::Pending => continue,
            PairRequestStatus::Rejected | PairRequestStatus::Expired => {
                state
                    .federation
                    .remove_pending_pair_token(&callback_token)
                    .await;
                if let Some(t) = state.federation.outbound_pairs.write().await.get_mut(&request_id) {
                    t.status = poll.status;
                }
                state.broadcast_ui(WsUiEvent::FederationUpdated);
                return;
            }
            PairRequestStatus::Approved => {
                if let Some(token) = poll.token {
                    // Activate our callback token scoped to this target node
                    let _ = state
                        .federation
                        .add_paired_inbound_token(
                            format!("Paired: {}", poll.target_name),
                            callback_token,
                            Some(poll.target_node_id.clone()),
                        )
                        .await;

                    let existing = state
                        .store
                        .get_remote_hub_by_node_id(&poll.target_node_id)
                        .ok()
                        .flatten();
                    let hub_id = existing
                        .as_ref()
                        .map(|h| h.id.clone())
                        .unwrap_or_else(|| format!("hub-{}", Uuid::new_v4().simple()));
                    let prefix_raw = peer_prefix_opt
                        .as_deref()
                        .unwrap_or(&poll.target_name);
                    let peer_prefix = existing
                        .as_ref()
                        .map(|h| h.peer_prefix.clone())
                        .unwrap_or_else(|| {
                            ensure_unique_peer_prefix(&state, prefix_raw, Some(&hub_id))
                                .unwrap_or_else(|_| "peer".to_string())
                        });
                    let now = now_unix_ms();
                    let hub = RemoteHubRecord {
                        id: hub_id.clone(),
                        remote_node_id: Some(poll.target_node_id.clone()),
                        display_name: poll.target_name.clone(),
                        os: Some(poll.target_os.clone()),
                        url: target_url.clone(),
                        fallback_urls: Vec::new(),
                        auth_token: token,
                        peer_prefix,
                        mode: RemoteHubMode::Paired,
                        enabled: true,
                        auto_sync_peers: true,
                        exposed_remote_peers: None,
                        last_seen_at: Some(now),
                        last_error: None,
                        created_at: existing.map(|h| h.created_at).unwrap_or(now),
                        updated_at: now,
                    };
                    let _ = state.store.upsert_remote_hub(&hub);
                    let _ = state.federation.probe_and_sync_hub(&state, &hub_id).await;
                    state.federation.notify_supervisor();
                }
                if let Some(t) = state.federation.outbound_pairs.write().await.get_mut(&request_id) {
                    t.status = PairRequestStatus::Approved;
                }
                state.broadcast_ui(WsUiEvent::FederationUpdated);
                return;
            }
        }
    }

    state.federation.remove_pending_pair_token(&callback_token).await;
    if let Some(t) = state.federation.outbound_pairs.write().await.get_mut(&request_id)
        && t.status == PairRequestStatus::Pending
    {
        t.status = PairRequestStatus::Expired;
    }
    state.broadcast_ui(WsUiEvent::FederationUpdated);
}

// ============================================================================
// Inbound RPC / Push Handlers (Remote Hub -> Local Hub)
// ============================================================================

/// Verified identity of an inbound federation caller, used for room-link ownership checks.
#[derive(Debug, Clone, Copy, Default)]
pub struct FederationCallerContext<'a> {
    pub token_id: Option<&'a str>,
    pub verified_node_id: Option<&'a str>,
    /// Token scopes for restricted callers; `None` means unrestricted (admin / trusted outbound).
    pub scopes: Option<&'a [String]>,
}

/// Explicit scope classification for a federation JSON-RPC method.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RpcMethodScope {
    Public,
    Required(&'static str),
    Unknown,
}

/// Scope required for a federation JSON-RPC method (`Public` only for scope-free `ping`).
pub fn rpc_method_required_scope(method: &str) -> RpcMethodScope {
    match method {
        "ping" => RpcMethodScope::Public,
        "info" => RpcMethodScope::Required(INFO),
        "get_peers" => RpcMethodScope::Required(PEERS),
        "list_sessions" => RpcMethodScope::Required(SESSIONS),
        "sessiongraph_query" => RpcMethodScope::Required(SESSIONGRAPH),
        "get_work_record" => RpcMethodScope::Required(WORK_RECORD),
        "dispatch_message" => RpcMethodScope::Required(DISPATCH),
        "push_event" => RpcMethodScope::Required(PUSH),
        "goal_dispatch" | "goal_answer" | "goal_cancel" => RpcMethodScope::Required(GOALS),
        "workspace_seed_manifest" | "workspace_seed_blob_chunk" | "workspace_seed_commit" => {
            RpcMethodScope::Required(flock_core::WORKSPACE_SEED)
        }
        "workspace_candidate_manifest" | "workspace_candidate_blob_chunk" | "workspace_ack" => {
            RpcMethodScope::Required(flock_core::WORKSPACE_FETCH)
        }
        _ => RpcMethodScope::Unknown,
    }
}

fn check_caller_scope(scopes: Option<&[String]>, required: &str) -> Result<()> {
    if let Some(granted) = scopes {
        let allowed = if crate::auth::is_workspace_explicit_scope(required) {
            flock_core::federation_workspace_scopes_allow(granted, required)
        } else {
            flock_core::federation_scopes_allow(granted, required)
        };
        if !allowed {
            return Err(FlockError::PermissionDenied(format!(
                "federation token lacks required scope '{required}'"
            )));
        }
    }
    Ok(())
}

/// Returns whether `link` belongs to `caller`.
///
/// A verified node id takes precedence over the token id so that token rotation keeps
/// existing rooms reachable. Legacy rows (no ownership columns) are matched by hub id.
fn link_matches_caller(
    store: &flock_store::FlockStore,
    link: &FederationRoomLink,
    caller: FederationCallerContext<'_>,
) -> bool {
    if let Some(cn) = caller
        .verified_node_id
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        if link.verified_node_id.as_deref() == Some(cn) {
            return true;
        }
        return link.verified_node_id.is_none()
            && link.origin_token_id.is_none()
            && (link.remote_hub_id == cn
                || store
                    .get_remote_hub_by_node_id(cn)
                    .ok()
                    .flatten()
                    .is_some_and(|h| h.id == link.remote_hub_id));
    }
    if let Some(ct) = caller.token_id.map(str::trim).filter(|s| !s.is_empty()) {
        return link.origin_token_id.as_deref() == Some(ct);
    }
    false
}

const ROOM_NOT_ACCESSIBLE_MSG: &str = "room is not accessible to this federation caller";

/// True when `room_id` exists locally and is linked to the given caller.
fn caller_owns_room(
    state: &HubState,
    room_id: &str,
    caller: FederationCallerContext<'_>,
) -> Result<bool> {
    let linked = state
        .store
        .find_room_links_by_local(room_id)?
        .iter()
        .any(|l| link_matches_caller(&state.store, l, caller));
    Ok(linked && state.store.get_room(room_id)?.is_some())
}

/// Finds an existing local room mapped from `(hub_key | origin_node_id, origin_room_id)`
/// that is owned by `caller`.
fn find_caller_room_by_remote(
    state: &HubState,
    hub_key: &str,
    origin_node_id: &str,
    origin_room_id: &str,
    caller: FederationCallerContext<'_>,
) -> Option<String> {
    let mut keys = vec![hub_key];
    if origin_node_id != hub_key {
        keys.push(origin_node_id);
    }
    for key in keys {
        let links = state
            .store
            .find_room_links_by_remote(key, origin_room_id)
            .unwrap_or_default();
        for l in links {
            if link_matches_caller(&state.store, &l, caller)
                && state.store.get_room(&l.local_room_id).ok().flatten().is_some()
            {
                return Some(l.local_room_id);
            }
        }
    }
    None
}

pub async fn handle_federation_rpc(
    state: &Arc<HubState>,
    allow_exec: bool,
    caller: FederationCallerContext<'_>,
    method: &str,
    params: Value,
) -> Result<Value> {
    if !allow_exec {
        return Err(FlockError::PermissionDenied(
            "federation inbound execution is disabled on this node".to_string(),
        ));
    }
    match rpc_method_required_scope(method) {
        RpcMethodScope::Public => {}
        RpcMethodScope::Required(required) => check_caller_scope(caller.scopes, required)?,
        RpcMethodScope::Unknown => {
            return Err(FlockError::InvalidRequest(format!(
                "unknown or unauthorized federation RPC method '{method}'"
            )));
        }
    }
    match method {
        "ping" => {
            let cfg = state.federation.config_snapshot().await;
            Ok(json!({
                "ok": true,
                "node_id": cfg.node_id,
                "ts": now_unix_ms(),
            }))
        }
        "info" => Ok(serde_json::to_value(
            state.federation.build_node_info(state).await,
        )?),
        "get_peers" => {
            let peers = build_local_peer_descriptors(state).await;
            Ok(json!({ "peers": peers }))
        }
        "list_sessions" => {
            let req: FederationListSessionsRequest = serde_json::from_value(params)
                .map_err(|e| FlockError::InvalidRequest(format!("invalid list_sessions params: {e}")))?;
            let peer = state
                .store
                .resolve_peer(&req.peer_id)?
                .ok_or_else(|| FlockError::NotFound(format!("unknown peer '{}'", req.peer_id)))?;
            if matches!(peer.endpoint, PeerEndpoint::Remote { .. }) {
                return Err(FlockError::InvalidRequest(format!(
                    "peer '{}' is a remote peer and cannot be queried transitively",
                    peer.id
                )));
            }
            let sessions = state
                .list_sessions_filtered_for_peer(&peer.id, &req.filter)
                .await?;
            Ok(json!({
                "peer_id": peer.id,
                "sessions": sessions,
            }))
        }
        "sessiongraph_query" => {
            let sg_query: SessionGraphQuery = serde_json::from_value(params)
                .map_err(|e| FlockError::InvalidRequest(format!("invalid sessiongraph params: {e}")))?;
            run_local_sessiongraph_query(state, sg_query)
                .await
                .map_err(sessiongraph_err_to_flock_err)
        }
        "get_work_record" => {
            #[derive(Deserialize)]
            struct WrReq {
                #[serde(default)]
                room_id: Option<String>,
                #[serde(default)]
                message_id: Option<String>,
                #[serde(default)]
                source: Option<String>,
                #[serde(default)]
                session_id: Option<String>,
                #[serde(default)]
                target_time_ms: Option<i64>,
                #[serde(default)]
                message_content: Option<String>,
            }
            let req: WrReq = serde_json::from_value(params)
                .map_err(|e| FlockError::InvalidRequest(format!("invalid work_record params: {e}")))?;
            let wr = resolve_federation_work_record(
                state,
                Some(caller),
                req.room_id.as_deref(),
                req.message_id.as_deref(),
                req.source,
                req.session_id.as_deref(),
                req.target_time_ms,
                req.message_content,
            )
            .await?;
            Ok(serde_json::to_value(wr)?)
        }
        "dispatch_message" => {
            let req: FederationDispatchRequest = serde_json::from_value(params)
                .map_err(|e| FlockError::InvalidRequest(format!("invalid dispatch params: {e}")))?;
            handle_inbound_dispatch(state, caller, req).await
        }
        "goal_dispatch" => {
            let req: FederationGoalDispatchRequest = serde_json::from_value(params)
                .map_err(|e| FlockError::InvalidRequest(format!("invalid goal_dispatch params: {e}")))?;
            handle_inbound_goal_dispatch(state, caller, req).await
        }
        "goal_answer" => {
            let req: FederationGoalAnswerRequest = serde_json::from_value(params)
                .map_err(|e| FlockError::InvalidRequest(format!("invalid goal_answer params: {e}")))?;
            handle_inbound_goal_answer(state, caller, req).await
        }
        "goal_cancel" => {
            let req: FederationGoalCancelRequest = serde_json::from_value(params)
                .map_err(|e| FlockError::InvalidRequest(format!("invalid goal_cancel params: {e}")))?;
            handle_inbound_goal_cancel(state, caller, req).await
        }
        "workspace_seed_manifest" => {
            let proj_id = params
                .get("projection_id")
                .and_then(Value::as_str)
                .ok_or_else(|| FlockError::InvalidRequest("missing projection_id".into()))?;
            let manifest: flock_core::WorkspaceManifest = serde_json::from_value(
                params
                    .get("manifest")
                    .cloned()
                    .ok_or_else(|| FlockError::InvalidRequest("missing manifest".into()))?,
            )
            .map_err(|e| FlockError::InvalidRequest(format!("invalid manifest: {e}")))?;
            let exp_head = params
                .get("expected_head_revision")
                .and_then(Value::as_str);
            let resp = crate::workspace_sync::handle_worker_seed_manifest(
                state, caller, proj_id, manifest, exp_head,
            )
            .await?;
            Ok(serde_json::to_value(resp)?)
        }
        "workspace_seed_blob_chunk" => {
            crate::workspace_sync::handle_worker_seed_blob_chunk_rpc(state, caller, params).await
        }
        "workspace_seed_commit" => {
            let proj_id = params
                .get("projection_id")
                .and_then(Value::as_str)
                .ok_or_else(|| FlockError::InvalidRequest("missing projection_id".into()))?;
            let req: flock_core::SeedCommitRequest = serde_json::from_value(
                params
                    .get("commit")
                    .cloned()
                    .ok_or_else(|| FlockError::InvalidRequest("missing commit".into()))?,
            )
            .map_err(|e| FlockError::InvalidRequest(format!("invalid commit: {e}")))?;
            let resp =
                crate::workspace_sync::handle_worker_seed_commit(state, caller, proj_id, req)
                    .await?;
            Ok(serde_json::to_value(resp)?)
        }
        "workspace_candidate_manifest" => {
            let proj_id = params
                .get("projection_id")
                .and_then(Value::as_str)
                .ok_or_else(|| FlockError::InvalidRequest("missing projection_id".into()))?;
            let resp =
                crate::workspace_sync::handle_worker_candidate_manifest(state, caller, proj_id)
                    .await?;
            Ok(serde_json::to_value(resp)?)
        }
        "workspace_candidate_blob_chunk" => {
            crate::workspace_sync::handle_worker_candidate_blob_chunk_rpc(state, caller, params)
                .await
        }
        "workspace_ack" => {
            let proj_id = params
                .get("projection_id")
                .and_then(Value::as_str)
                .ok_or_else(|| FlockError::InvalidRequest("missing projection_id".into()))?;
            let req: flock_core::ProjectionAckRequest = serde_json::from_value(
                params.get("ack").cloned().unwrap_or_else(|| json!({})),
            )
            .map_err(|e| FlockError::InvalidRequest(format!("invalid ack: {e}")))?;
            crate::workspace_sync::handle_worker_ack(state, caller, proj_id, req).await
        }
        other => Err(FlockError::InvalidRequest(format!(
            "unsupported federation RPC method '{other}'"
        ))),
    }
}

fn resolve_matching_cloud_pull_peers(
    state: &HubState,
    caller: FederationCallerContext<'_>,
) -> Result<Vec<PeerProfile>> {
    let caller_nid = caller
        .verified_node_id
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let caller_tid = caller.token_id.map(str::trim).filter(|s| !s.is_empty());
    let matches = state
        .store
        .list_peers()?
        .into_iter()
        .filter(|peer| match &peer.endpoint {
            PeerEndpoint::CloudPull { node_id, token_id } => {
                let peer_nid = node_id
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty());
                let peer_tid = token_id
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty());
                if let Some(nid) = peer_nid {
                    caller_nid == Some(nid) && peer_tid.is_none_or(|tid| caller_tid == Some(tid))
                } else if let Some(tid) = peer_tid {
                    caller_tid == Some(tid)
                } else {
                    false
                }
            }
            _ => false,
        })
        .collect();
    Ok(matches)
}

fn resolve_registered_cloud_pull_peer_for_caller(
    state: &HubState,
    caller: FederationCallerContext<'_>,
    origin_peer_id: &str,
) -> Option<PeerProfile> {
    let matches = resolve_matching_cloud_pull_peers(state, caller).ok()?;
    let origin_pid = origin_peer_id.trim();
    if !origin_pid.is_empty()
        && let Some(exact) = matches.iter().find(|p| p.id == origin_pid)
    {
        return Some(exact.clone());
    }
    if matches.len() == 1 {
        return matches.into_iter().next();
    }
    None
}

fn caller_opted_in_cloud_peer_for_room(
    state: &HubState,
    room_id: &str,
    caller: FederationCallerContext<'_>,
    claimed_peer_id: Option<&str>,
) -> Result<bool> {
    let Some(room) = state.store.get_room(room_id)? else {
        return Ok(false);
    };
    let matches = resolve_matching_cloud_pull_peers(state, caller)?;
    let claimed = claimed_peer_id.map(str::trim).filter(|s| !s.is_empty());
    if let Some(raw) = claimed {
        if matches.iter().any(|p| p.id == raw) {
            return Ok(room.cloud_opt_in_peers.iter().any(|id| id == raw));
        }
        if matches.len() == 1 {
            return Ok(room
                .cloud_opt_in_peers
                .iter()
                .any(|id| id == &matches[0].id));
        }
        return Ok(false);
    }
    Ok(matches
        .iter()
        .any(|p| room.cloud_opt_in_peers.iter().any(|id| id == &p.id)))
}

async fn resolve_sender_display_for_remote_origin(
    state: &HubState,
    origin_node_id: &str,
    origin_peer_id: &str,
    verified_node_id: Option<&str>,
    caller_token_id: Option<&str>,
) -> String {
    if let Ok(Some(hub)) = state.store.get_remote_hub_by_node_id(origin_node_id) {
        return format!("{}:{}", hub.peer_prefix, origin_peer_id);
    }
    let caller_ctx = FederationCallerContext {
        token_id: caller_token_id,
        verified_node_id,
        scopes: None,
    };
    if let Some(cloud_peer) =
        resolve_registered_cloud_pull_peer_for_caller(state, caller_ctx, origin_peer_id)
    {
        return cloud_peer.id;
    }
    let short_node: String = origin_node_id
        .strip_prefix("node-")
        .unwrap_or(origin_node_id)
        .chars()
        .take(8)
        .collect();
    format!("remote:{short_node}:{origin_peer_id}")
}

async fn handle_inbound_dispatch(
    state: &Arc<HubState>,
    caller: FederationCallerContext<'_>,
    req: FederationDispatchRequest,
) -> Result<Value> {
    let cfg = state.federation.config_snapshot().await;
    let origin_node_id = resolve_inbound_origin_node_id(
        caller,
        &req.origin_node_id,
        cfg.allow_unbound_node_identity,
        "dispatch",
    )?;

    let target_peer = state
        .store
        .resolve_peer(req.target_peer_id.trim())?
        .ok_or_else(|| {
            FlockError::NotFound(format!("unknown target peer '{}'", req.target_peer_id))
        })?;
    if matches!(target_peer.endpoint, PeerEndpoint::Remote { .. }) {
        return Err(FlockError::InvalidRequest(format!(
            "peer '{}' is remote and cannot be dispatched transitively",
            target_peer.id
        )));
    }
    if !target_peer.permissions.can_be_called {
        return Err(FlockError::PermissionDenied(format!(
            "target peer '{}' has can_be_called=false",
            target_peer.id
        )));
    }

    let remote_hub = state
        .store
        .get_remote_hub_by_node_id(&origin_node_id)
        .ok()
        .flatten();
    let hub_key = remote_hub
        .as_ref()
        .map(|h| h.id.clone())
        .unwrap_or_else(|| origin_node_id.clone());

    let caller_cloud_peer = if remote_hub.is_none() {
        resolve_registered_cloud_pull_peer_for_caller(state, caller, &req.origin_peer_id)
    } else {
        None
    };

    // Reuse an existing mapped room only when this caller owns it or is an opted-in
    // CloudPull peer for it. An explicit `target_room_id` returns the same error whether
    // or not the room exists so room ids cannot be enumerated.
    let explicit_target = req
        .target_room_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let existing_room_id = if let Some(tid) = explicit_target {
        let accessible = caller_owns_room(state, tid, caller)?
            || caller_opted_in_cloud_peer_for_room(state, tid, caller, Some(&req.origin_peer_id))?;
        if !accessible {
            return Err(FlockError::PermissionDenied(ROOM_NOT_ACCESSIBLE_MSG.into()));
        }
        Some(tid.to_string())
    } else {
        find_caller_room_by_remote(state, &hub_key, &origin_node_id, &req.origin_room_id, caller)
    };

    if existing_room_id.is_none()
        && matches!(target_peer.endpoint, PeerEndpoint::CloudPull { .. })
        && caller_cloud_peer.is_none()
    {
        return Err(FlockError::PermissionDenied(format!(
            "room '<new>' has not opted in for cloud peer '{}'",
            target_peer.id
        )));
    }

    let title_hint = req
        .origin_room_title
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|t| format!("[Remote] {t}"))
        .unwrap_or_else(|| format!("[Remote] {}", req.origin_room_id));

    let mut room = state
        .store
        .ensure_room(existing_room_id.as_deref(), Some(&title_hint))?;
    if existing_room_id.is_none() {
        // Security invariant: only auto-opt-in registered CloudPull peer(s) on a brand-new room
        // created by an authenticated inbound dispatch — never on pre-existing rooms.
        if let Some(ref cloud_peer) = caller_cloud_peer {
            let mut opt_in_peers = vec![cloud_peer.id.clone()];
            if matches!(target_peer.endpoint, PeerEndpoint::CloudPull { .. })
                && target_peer.id != cloud_peer.id
            {
                opt_in_peers.push(target_peer.id.clone());
            }
            if let Some(updated_room) = state
                .store
                .set_room_cloud_opt_in_peers(&room.id, &opt_in_peers)?
            {
                room = updated_room;
            }
        }
        state.broadcast_ui(WsUiEvent::RoomUpdated(room.clone()));
    }

    let _ = state.store.upsert_federation_room_link(&FederationRoomLink {
        local_room_id: room.id.clone(),
        remote_hub_id: hub_key.clone(),
        remote_room_id: req.origin_room_id.clone(),
        remote_peer_id: req.origin_peer_id.clone(),
        local_peer_id: target_peer.id.clone(),
        origin_token_id: caller.token_id.map(str::to_string),
        verified_node_id: caller.verified_node_id.map(str::to_string),
        updated_at: now_unix_ms(),
    });

    let from_peer_label = resolve_sender_display_for_remote_origin(
        state,
        &origin_node_id,
        &req.origin_peer_id,
        caller.verified_node_id,
        caller.token_id,
    )
    .await;

    let mut resp = crate::queue::validate_and_enqueue_federated(
        state,
        SendMessageRequest {
            from_peer: Some(from_peer_label),
            from_session: req.origin_session.clone(),
            room_id: Some(room.id.clone()),
            room_title: Some(title_hint),
            targets: vec![TargetRoute {
                peer_id: target_peer.id.clone(),
                session_strategy: req.session_strategy,
            }],
            content: req.content,
            reply_to: req.reply_to,
            attachments: None,
        },
        &hub_key,
    )
    .await?;

    if let Some(first) = resp.deliveries.first_mut() {
        if let Some(origin_did) = req
            .origin_delivery_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            let _ = state.store.set_delivery_origin_meta(
                &first.id,
                &hub_key,
                origin_did,
                &req.origin_room_id,
            );
        }
        if !first.status.is_terminal()
            && !matches!(target_peer.endpoint, PeerEndpoint::CloudPull { .. })
        {
            let sk = first
                .target_session
                .clone()
                .unwrap_or_else(|| format!("__new__:{}", first.room_id));
            let mut can_dispatch_now =
                crate::queue::is_target_idle(state, &target_peer, &sk).await.unwrap_or(false);
            if !can_dispatch_now
                && !sk.starts_with("__new__:")
                && target_peer.permissions.allow_new_session
                && matches!(
                    first.session_strategy,
                    SessionStrategy::Auto
                        | SessionStrategy::Existing {
                            fallback_to_new: true,
                            ..
                        }
                )
                && let Some(adapter) = state.runtime_adapter(target_peer.harness_kind)
                && adapter.is_online(&target_peer).await
                && !adapter.can_resume_session(&target_peer, &sk).await
            {
                can_dispatch_now = true;
            }
            if !can_dispatch_now {
                let reason = crate::queue::describe_wait_reason(state, &target_peer, &sk).await;
                if let Ok(Some(updated)) = state.store.update_delivery(
                    &first.id,
                    DeliveryStatus::WaitingIdle,
                    None,
                    None,
                    None,
                    Some(None),
                    None,
                ) {
                    let updated = state
                        .store
                        .set_delivery_wait_reason(&updated.id, Some(&reason))
                        .ok()
                        .flatten()
                        .unwrap_or(updated);
                    *first = updated.clone();
                    state.broadcast_ui(WsUiEvent::DeliveryUpdated(updated));
                }
            }
        }
    }

    let first_delivery = resp.deliveries.first();
    let target_session = first_delivery.and_then(|d| d.target_session.clone());
    let remote_delivery_id = first_delivery.map(|d| d.id.clone());
    let remote_status = first_delivery.map(|d| d.status);
    let remote_wait_reason = first_delivery.and_then(|d| d.wait_reason.clone());
    Ok(json!({
        "remote_room_id": room.id,
        "message_id": resp.message_id,
        "target_session": target_session,
        "remote_delivery_id": remote_delivery_id,
        "remote_status": remote_status,
        "remote_wait_reason": remote_wait_reason,
        "deliveries": resp.deliveries.drain(..).collect::<Vec<_>>(),
    }))
}

pub(crate) fn resolve_inbound_origin_node_id(
    caller: FederationCallerContext<'_>,
    claimed_origin: &str,
    allow_unbound_node_identity: bool,
    context: &str,
) -> Result<String> {
    if let Some(verified) = caller
        .verified_node_id
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let claimed = claimed_origin.trim();
        if !claimed.is_empty() && claimed != verified {
            tracing::warn!(
                context = %context,
                claimed_origin_node_id = %claimed,
                verified_node_id = %verified,
                "ignoring self-reported origin_node_id; using credential-verified node_id"
            );
        }
        return Ok(verified.to_string());
    }
    let claimed = claimed_origin.trim();
    if !allow_unbound_node_identity {
        tracing::warn!(
            context = %context,
            token_id = ?caller.token_id,
            claimed_origin_node_id = %claimed,
            "rejecting self-reported origin_node_id: token has no bound remote_node_id"
        );
        return Err(FlockError::PermissionDenied(
            "federation token has no bound remote_node_id; self-reported origin_node_id is rejected"
                .to_string(),
        ));
    }
    if claimed.is_empty() {
        return Err(FlockError::InvalidRequest(
            "origin_node_id cannot be empty when token has no bound remote_node_id".to_string(),
        ));
    }
    Ok(claimed.to_string())
}

async fn handle_inbound_goal_dispatch(
    state: &Arc<HubState>,
    caller: FederationCallerContext<'_>,
    req: FederationGoalDispatchRequest,
) -> Result<Value> {
    let cfg = state.federation.config_snapshot().await;
    let origin_node_id = resolve_inbound_origin_node_id(
        caller,
        &req.origin_node_id,
        cfg.allow_unbound_node_identity,
        "goal_dispatch",
    )?;
    if req
        .verify_cmd
        .as_deref()
        .is_some_and(|c| !c.trim().is_empty())
        && !cfg.allow_remote_verify_cmd
    {
        return Err(FlockError::PermissionDenied(
            "remote verify_cmd is disabled on this node (enable allow_remote_verify_cmd in Federation settings)".to_string(),
        ));
    }

    let peer = state
        .store
        .resolve_peer(req.target_peer_id.trim())?
        .ok_or_else(|| {
            FlockError::NotFound(format!("unknown target peer '{}'", req.target_peer_id))
        })?;
    if matches!(peer.endpoint, PeerEndpoint::Remote { .. }) {
        return Err(FlockError::InvalidRequest(format!(
            "peer '{}' is remote and cannot execute inbound goal task",
            peer.id
        )));
    }
    if !peer.permissions.can_be_called {
        return Err(FlockError::PermissionDenied(format!(
            "target peer '{}' has can_be_called=false",
            peer.id
        )));
    }

    let canonical_ws_str = if let Some(ref proj_ref) = req.projection {
        if !cfg.workspace_projection_enabled {
            return Err(FlockError::PermissionDenied(
                "workspace projection is disabled on this node (enable workspace_projection_enabled in Federation settings)".to_string(),
            ));
        }
        let proj_id = flock_sync::validate_safe_id(&proj_ref.projection_id, "projection_id")?;
        let mut proj = state
            .store
            .get_workspace_projection(&proj_id)?
            .ok_or_else(|| {
                FlockError::NotFound(format!("unknown workspace projection '{proj_id}'"))
            })?;
        if proj.role != flock_core::ProjectionRole::Worker
            || proj.origin_node_id != origin_node_id
        {
            return Err(FlockError::PermissionDenied(format!(
                "caller '{origin_node_id}' does not own projection '{proj_id}'"
            )));
        }
        if proj.head_revision.as_deref() != Some(proj_ref.base_revision.as_str()) {
            return Err(FlockError::InvalidRequest(format!(
                "projection '{proj_id}' base_revision mismatch (expected '{}', worker has {:?})",
                proj_ref.base_revision, proj.head_revision
            )));
        }
        let lease_ms = (req.lease_timeout_secs.max(60) as i64).saturating_mul(1000);
        if state
            .store
            .try_acquire_projection_lock(&proj_id, &req.task_id, lease_ms)?
            .is_none()
        {
            return Err(FlockError::InvalidRequest(format!(
                "projection '{proj_id}' is currently locked by another task"
            )));
        }
        let sb_path = flock_sync::resolve_sandbox_path(
            &flock_core::projection_sandboxes_root(),
            &origin_node_id,
            &proj_id,
        )?;
        if !sb_path.is_dir() {
            let _ = state
                .store
                .release_projection_lock(&proj_id, Some(&req.task_id));
            return Err(FlockError::NotFound(format!(
                "sandbox directory for projection '{proj_id}' is missing"
            )));
        }
        proj.status = flock_core::ProjectionStatus::Running;
        proj.updated_at = now_unix_ms();
        let _ = state.store.upsert_workspace_projection(&proj);
        strip_windows_verbatim_prefix(&sb_path.to_string_lossy())
    } else {
        let raw_ws = strip_windows_verbatim_prefix(req.workspace_path.trim());
        if raw_ws.is_empty() {
            return Err(FlockError::InvalidRequest(
                "workspace_path cannot be empty".to_string(),
            ));
        }
        let canonical_ws = std::fs::canonicalize(&raw_ws).map_err(|e| {
            FlockError::InvalidRequest(format!(
                "invalid workspace_path '{raw_ws}' on remote node: {e}"
            ))
        })?;
        if !canonical_ws.is_dir() {
            return Err(FlockError::InvalidRequest(format!(
                "workspace_path '{raw_ws}' is not a directory on remote node"
            )));
        }
        strip_windows_verbatim_prefix(&canonical_ws.to_string_lossy())
    };

    let hub_key = state
        .store
        .get_remote_hub_by_node_id(&origin_node_id)
        .ok()
        .flatten()
        .map(|h| h.id)
        .unwrap_or_else(|| origin_node_id.clone());

    let existing_room_id =
        find_caller_room_by_remote(state, &hub_key, &origin_node_id, &req.origin_room_id, caller);

    let room_title = format!("[Remote Goal] {}", req.task_title);
    let room = state
        .store
        .ensure_room(existing_room_id.as_deref(), Some(&room_title))?;
    if existing_room_id.is_none() {
        state.broadcast_ui(WsUiEvent::RoomUpdated(room.clone()));
    }

    let _ = state.store.upsert_federation_room_link(&FederationRoomLink {
        local_room_id: room.id.clone(),
        remote_hub_id: hub_key.clone(),
        remote_room_id: req.origin_room_id.clone(),
        remote_peer_id: goal::GOAL_SYSTEM_PEER.to_string(),
        local_peer_id: peer.id.clone(),
        origin_token_id: caller.token_id.map(str::to_string),
        verified_node_id: caller.verified_node_id.map(str::to_string),
        updated_at: now_unix_ms(),
    });

    // Verify existing inbound task ownership BEFORE aborting turns or overwriting the row.
    if let Ok(Some(existing_inbound)) = state.store.get_federation_inbound_task(&req.task_id) {
        if existing_inbound.origin_node_id != origin_node_id {
            return Err(FlockError::PermissionDenied(format!(
                "caller '{origin_node_id}' does not own inbound task '{}'",
                req.task_id
            )));
        }
    }

    // Abort and await any existing worker turns for this task_id BEFORE upserting the
    // new inbound task row so an exiting prior attempt cannot finalize/delete the new row.
    state
        .federation
        .abort_and_await_inbound_turns(&req.task_id)
        .await;
    state
        .federation
        .clear_claimed_inbound_answer(&req.task_id);
    state
        .federation
        .bump_inbound_generation(&req.task_id);

    let inbound_task = FederationInboundTask {
        task_id: req.task_id.clone(),
        origin_node_id: origin_node_id.clone(),
        origin_goal_id: req.origin_goal_id.clone(),
        origin_room_id: req.origin_room_id.clone(),
        origin_callback_url: req.origin_callback_url.clone(),
        origin_callback_token: req.origin_callback_token.clone(),
        remote_peer_id: peer.id.clone(),
        local_room_id: room.id.clone(),
        worker_session_id: None,
        workspace_path: Some(canonical_ws_str.clone()),
        verify_cmd: req.verify_cmd.clone(),
        awaiting_input: false,
        created_at: now_unix_ms(),
    };
    state.store.upsert_federation_inbound_task(&inbound_task)?;

    state
        .federation
        .record_inbound_lease_timeout(&req.task_id, req.lease_timeout_secs);

    let msg = ChatMessage {
        id: format!("msg-{}", Uuid::new_v4()),
        room_id: room.id.clone(),
        from_peer: goal::GOAL_SYSTEM_PEER.to_string(),
        from_session: None,
        content: req.prompt_text.clone(),
        reply_to: None,
        hop_count: 0,
        attachments: Vec::new(),
        created_at: now_unix_ms(),
    };
    state.store.insert_message(&msg)?;
    state.broadcast_ui(WsUiEvent::MessageCreated(msg.clone()));
    state.hub_inbox.notify_room(&room.id).await;

    let _ = state
        .store
        .set_federation_inbound_task_awaiting_input(&inbound_task.task_id, false);

    spawn_inbound_goal_worker(
        Arc::clone(state),
        peer,
        req.task_id.clone(),
        msg,
        InboundTurnKind::Dispatch {
            task_key: req.task_key,
            task_title: req.task_title,
            workspace_path: canonical_ws_str,
        },
        req.lease_timeout_secs,
    );

    Ok(json!({
        "accepted": true,
        "task_id": req.task_id,
        "remote_room_id": room.id,
    }))
}

async fn handle_inbound_goal_answer(
    state: &Arc<HubState>,
    caller: FederationCallerContext<'_>,
    req: FederationGoalAnswerRequest,
) -> Result<Value> {
    if let Some(ref sid) = req.worker_session_id {
        validate_session_id_field("worker_session_id", sid)?;
    }
    struct ClaimedAnswerGuard<'a> {
        federation: &'a FederationManager,
        task_id: &'a str,
        armed: bool,
    }
    impl Drop for ClaimedAnswerGuard<'_> {
        fn drop(&mut self) {
            if self.armed {
                self.federation.clear_claimed_inbound_answer(self.task_id);
            }
        }
    }

    let Some(inbound_task) = state.store.get_federation_inbound_task(&req.task_id)? else {
        return Err(FlockError::NotFound(format!(
            "unknown inbound goal task '{}'",
            req.task_id
        )));
    };
    if let Some(verified) = caller.verified_node_id {
        if inbound_task.origin_node_id != verified {
            return Err(FlockError::PermissionDenied(format!(
                "caller '{verified}' does not own inbound task '{}'",
                req.task_id
            )));
        }
    }
    let answer_lease_secs = state
        .federation
        .get_inbound_lease_timeout(&req.task_id)
        .unwrap_or(flock_core::DEFAULT_GOAL_LEASE_SECS);
    let _ = state
        .store
        .renew_projection_locks_by_holder(&req.task_id, (answer_lease_secs as i64) * 1000);
    if !inbound_task.awaiting_input || !state.federation.try_claim_inbound_answer(&req.task_id) {
        return Err(FlockError::InvalidRequest(
            "task is not awaiting input".to_string(),
        ));
    }
    let mut claim_guard = ClaimedAnswerGuard {
        federation: &state.federation,
        task_id: &req.task_id,
        armed: true,
    };

    let peer = state
        .store
        .resolve_peer(&inbound_task.remote_peer_id)?
        .ok_or_else(|| {
            FlockError::NotFound(format!("unknown peer '{}'", inbound_task.remote_peer_id))
        })?;

    let msg = ChatMessage {
        id: format!("msg-{}", Uuid::new_v4()),
        room_id: inbound_task.local_room_id.clone(),
        from_peer: goal::GOAL_SYSTEM_PEER.to_string(),
        from_session: None,
        content: format!("[Goal Answer]\n{}", req.answer_text),
        reply_to: None,
        hop_count: 0,
        attachments: Vec::new(),
        created_at: now_unix_ms(),
    };
    state.store.insert_message(&msg)?;
    state.broadcast_ui(WsUiEvent::MessageCreated(msg.clone()));
    state.hub_inbox.notify_room(&inbound_task.local_room_id).await;

    let lease_timeout_secs = state
        .federation
        .get_inbound_lease_timeout(&req.task_id)
        .unwrap_or(900);

    claim_guard.armed = false;
    spawn_inbound_goal_worker(
        Arc::clone(state),
        peer,
        req.task_id.clone(),
        msg,
        InboundTurnKind::Answer {
            req_worker_session_id: req.worker_session_id,
        },
        lease_timeout_secs,
    );

    Ok(json!({ "ok": true, "task_id": req.task_id }))
}

async fn handle_inbound_goal_cancel(
    state: &Arc<HubState>,
    caller: FederationCallerContext<'_>,
    req: FederationGoalCancelRequest,
) -> Result<Value> {
    if let Some(ref sid) = req.worker_session_id {
        validate_session_id_field("worker_session_id", sid)?;
    }
    if let Ok(Some(inbound)) = state.store.get_federation_inbound_task(&req.task_id) {
        if let Some(verified) = caller.verified_node_id {
            if inbound.origin_node_id != verified {
                return Err(FlockError::PermissionDenied(format!(
                    "caller '{verified}' does not own inbound task '{}'",
                    req.task_id
                )));
            }
        }
    }
    state
        .federation
        .abort_and_await_inbound_turns(&req.task_id)
        .await;
    state
        .federation
        .clear_claimed_inbound_answer(&req.task_id);
    state
        .federation
        .bump_inbound_generation(&req.task_id);
    state.federation.clear_inbound_lease_timeout(&req.task_id);

    if let Ok(Some(inbound)) = state.store.get_federation_inbound_task(&req.task_id) {
        let sid_opt = req
            .worker_session_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty() && !s.starts_with("__new__:"))
            .map(str::to_string)
            .or_else(|| {
                inbound
                    .worker_session_id
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty() && !s.starts_with("__new__:"))
                    .map(str::to_string)
            })
            .or_else(|| {
                state.latest_active_room_peer_session(
                    &inbound.local_room_id,
                    &inbound.remote_peer_id,
                )
            });
        if let Some(sid) = sid_opt
            && let Ok(Some(peer)) = state.store.resolve_peer(&inbound.remote_peer_id)
        {
            if let Some(adapter) = state.runtime_adapter(peer.harness_kind) {
                let _ = tokio::time::timeout(
                    Duration::from_secs(5),
                    adapter.cancel_session(&peer, &sid),
                )
                .await;
            } else if state.ws_bus.is_connected(&peer.id).await {
                let _ = state
                    .ws_bus
                    .send_rpc(
                        &peer.id,
                        "cancel_session",
                        json!({ "session_id": sid }),
                        Duration::from_secs(5),
                    )
                    .await;
            }
        }
        let _ = state.store.delete_federation_inbound_task(&req.task_id);
        let _ = state.store.release_projection_locks_by_holder(&req.task_id);
    }
    Ok(json!({ "cancelled": true, "task_id": req.task_id }))
}

enum InboundTurnKind {
    Dispatch {
        task_key: String,
        task_title: String,
        workspace_path: String,
    },
    Answer {
        req_worker_session_id: Option<String>,
    },
}

fn spawn_inbound_goal_worker(
    state: Arc<HubState>,
    peer: PeerProfile,
    task_id: String,
    msg: ChatMessage,
    turn_kind: InboundTurnKind,
    lease_timeout_secs: u64,
) {
    let mgr = Arc::clone(&state.federation);
    let mut map = mgr
        .active_inbound_tasks
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let prev_entries: Vec<(tokio::task::AbortHandle, watch::Receiver<bool>)> = map
        .get(&task_id)
        .map(|v| {
            v.iter()
                .map(|e| (e.abort_handle.clone(), e.done_rx.clone()))
                .collect()
        })
        .unwrap_or_default();
    let is_answer_turn = matches!(turn_kind, InboundTurnKind::Answer { .. });
    let turn_id = mgr.next_inbound_turn_id.fetch_add(1, Ordering::Relaxed) + 1;
    let (done_tx, done_rx) = watch::channel(false);
    let worker_state = Arc::clone(&state);
    let worker_mgr = Arc::clone(&mgr);
    let worker_task_id = task_id.clone();

    let handle = tokio::spawn(async move {
        let state = worker_state;
        let _guard = ActiveInboundGoalGuard {
            manager: worker_mgr,
            task_id: worker_task_id.clone(),
            turn_id,
            done_tx,
        };

        if !prev_entries.is_empty() {
            match &turn_kind {
                InboundTurnKind::Answer { .. } => {
                    let grace_ms = state
                        .federation
                        .inbound_prev_turn_grace_ms
                        .load(Ordering::Relaxed);
                    let grace_deadline = Instant::now() + Duration::from_millis(grace_ms);
                    let mut timed_out = Vec::new();
                    for (prev_abort, mut prev_done_rx) in prev_entries {
                        let remaining = grace_deadline.saturating_duration_since(Instant::now());
                        if tokio::time::timeout(remaining, prev_done_rx.wait_for(|done| *done))
                            .await
                            .is_err()
                        {
                            timed_out.push((prev_abort, prev_done_rx));
                        }
                    }
                    if !timed_out.is_empty() {
                        if let Ok(Some(cur)) = state.store.get_federation_inbound_task(&worker_task_id)
                            && cur
                                .worker_session_id
                                .as_deref()
                                .is_none_or(|s| s.trim().is_empty() || s.starts_with("__new__:"))
                            && let Some(discovered) = state.latest_active_room_peer_session(
                                &cur.local_room_id,
                                &peer.id,
                            )
                        {
                            let _ = state
                                .store
                                .update_federation_inbound_task_session(&worker_task_id, &discovered);
                        }
                        for (prev_abort, _) in &timed_out {
                            prev_abort.abort();
                        }
                        for (_, mut prev_done_rx) in timed_out {
                            let _ = tokio::time::timeout(
                                Duration::from_secs(5),
                                prev_done_rx.wait_for(|done| *done),
                            )
                            .await;
                        }
                    }
                }
                InboundTurnKind::Dispatch { .. } => {
                    for (prev_abort, _) in &prev_entries {
                        prev_abort.abort();
                    }
                    for (_, mut prev_done_rx) in prev_entries {
                        let _ = tokio::time::timeout(
                            Duration::from_secs(5),
                            prev_done_rx.wait_for(|done| *done),
                        )
                        .await;
                    }
                }
            }
        }

        let Ok(Some(latest)) = state.store.get_federation_inbound_task(&worker_task_id) else {
            if is_answer_turn {
                state.federation.clear_claimed_inbound_answer(&worker_task_id);
            }
            return;
        };

        let (strategy, session_key) = match &turn_kind {
            InboundTurnKind::Dispatch {
                task_key,
                task_title,
                workspace_path,
            } => (
                SessionStrategy::New {
                    title: Some(format!("[Remote Goal/{task_key}] {task_title}")),
                    cwd: Some(workspace_path.clone()),
                },
                format!(
                    "__new__:{}:{}:t{}",
                    latest.local_room_id, worker_task_id, turn_id
                ),
            ),
            InboundTurnKind::Answer {
                req_worker_session_id,
            } => {
                let sid_opt = req_worker_session_id
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty() && !s.starts_with("__new__:"))
                    .map(str::to_string)
                    .or_else(|| {
                        latest
                            .worker_session_id
                            .as_deref()
                            .map(str::trim)
                            .filter(|s| !s.is_empty() && !s.starts_with("__new__:"))
                            .map(str::to_string)
                    })
                    .or_else(|| {
                        state.latest_active_room_peer_session(&latest.local_room_id, &peer.id)
                    });

                if let Some(sid) = sid_opt {
                    if latest.worker_session_id.as_deref() != Some(sid.as_str()) {
                        let _ = state
                            .store
                            .update_federation_inbound_task_session(&worker_task_id, &sid);
                    }
                    (
                        SessionStrategy::Existing {
                            session_id: sid.clone(),
                            fallback_to_new: false,
                        },
                        sid,
                    )
                } else {
                    (
                        SessionStrategy::New {
                            title: Some(format!("[Remote Goal Answer] {worker_task_id}")),
                            cwd: latest.workspace_path.clone(),
                        },
                        format!(
                            "__new__:{}:{}:t{}",
                            latest.local_room_id, worker_task_id, turn_id
                        ),
                    )
                }
            }
        };

        if let Some(adapter) = state.runtime_adapter(peer.harness_kind) {
            let is_doomed_dispatch = !adapter.is_online(&peer).await
                || (peer.harness_kind == HarnessKind::DshDesktop
                    && peer.permissions.dispatch_preference == DispatchPreference::CliOnly);
            let skip_idle_wait = is_doomed_dispatch
                || (peer.harness_kind == HarnessKind::Antigravity
                    && peer.permissions.dispatch_preference != DispatchPreference::CliOnly);
            if !skip_idle_wait {
                let idle_deadline = Instant::now() + Duration::from_secs(INBOUND_IDLE_WAIT_SECS);
                loop {
                    if state
                        .store
                        .get_federation_inbound_task(&worker_task_id)
                        .ok()
                        .flatten()
                        .is_none()
                    {
                        if is_answer_turn {
                            state.federation.clear_claimed_inbound_answer(&worker_task_id);
                        }
                        return;
                    }
                    if adapter
                        .is_session_idle(&peer, &session_key)
                        .await
                        .unwrap_or(true)
                    {
                        break;
                    }
                    let remaining = idle_deadline.saturating_duration_since(Instant::now());
                    if remaining.is_zero() {
                        break;
                    }
                    let step = remaining.min(Duration::from_millis(250));
                    tokio::select! {
                        _ = state.queue_notify.notified() => {}
                        _ = tokio::time::sleep(step) => {}
                    }
                }
            }
        }

        if state
            .store
            .get_federation_inbound_task(&worker_task_id)
            .ok()
            .flatten()
            .is_none()
        {
            if is_answer_turn {
                state.federation.clear_claimed_inbound_answer(&worker_task_id);
            }
            return;
        }
        let _ = state
            .store
            .set_federation_inbound_task_awaiting_input(&worker_task_id, false);

        let now = now_unix_ms();
        let delivery = DeliveryRecord {
            id: format!("fgdel-{}", Uuid::new_v4()),
            message_id: msg.id.clone(),
            room_id: latest.local_room_id.clone(),
            from_peer: goal::GOAL_SYSTEM_PEER.to_string(),
            target_peer: peer.id.clone(),
            target_session: match &strategy {
                SessionStrategy::Existing { session_id, .. } => Some(session_id.clone()),
                _ => None,
            },
            session_strategy: strategy,
            status: DeliveryStatus::Dispatched,
            attempts: 1,
            last_error: None,
            debounce_until: None,
            created_at: now,
            updated_at: now,
            delivered_at: None,
            next_retry_at: None,
            lease_until: None,
            wait_reason: None,
            remote_delivery_id: None,
            remote_status: None,
            remote_wait_reason: None,
        };

        let dispatch_res: Result<(Option<String>, String)> =
            if let Some(adapter) = state.runtime_adapter(peer.harness_kind) {
                let mut res = Err(FlockError::Internal("unreachable".to_string()));
                for attempt in 0..INBOUND_BUSY_RETRY_ATTEMPTS {
                    if state
                        .store
                        .get_federation_inbound_task(&worker_task_id)
                        .ok()
                        .flatten()
                        .is_none()
                    {
                        if is_answer_turn {
                            state.federation.clear_claimed_inbound_answer(&worker_task_id);
                        }
                        return;
                    }
                    match dispatch_runtime_adapter_with_timeout_or_busy(
                        &state,
                        &adapter,
                        &peer,
                        &session_key,
                        &delivery,
                        std::slice::from_ref(&msg),
                        Some(lease_timeout_secs),
                    )
                    .await
                    {
                        Ok(RuntimeDispatchResult::Delivered {
                            session_id,
                            channel,
                        }) => {
                            res = Ok((session_id, channel));
                            break;
                        }
                        Ok(RuntimeDispatchResult::OutcomeUncertain {
                            session_id,
                            channel,
                            reason,
                        }) => {
                            // Never replay an already-claimed sidecar command.
                            tracing::warn!(
                                reason = %reason,
                                "federated Antigravity sidecar dispatch outcome uncertain; accepting claimed session without replay"
                            );
                            res = Ok((session_id, channel));
                            break;
                        }
                        Ok(RuntimeDispatchResult::DeferredBusy(reason)) => {
                            if attempt + 1 >= INBOUND_BUSY_RETRY_ATTEMPTS {
                                res = Err(FlockError::Internal(reason));
                                break;
                            }
                            tokio::select! {
                                _ = state.queue_notify.notified() => {}
                                _ = tokio::time::sleep(Duration::from_millis(250)) => {}
                            }
                        }
                        Err(e) => {
                            res = Err(e);
                            break;
                        }
                    }
                }
                res
            } else if state.ws_bus.is_connected(&peer.id).await {
                crate::queue::dispatch_ws_adapter(
                    &state,
                    &peer.id,
                    &session_key,
                    &delivery,
                    &msg,
                    &msg.content,
                )
                .await
                .map(|sid| (sid, "ws".to_string()))
            } else {
                Err(FlockError::Internal(format!(
                    "remote worker peer '{}' has no active runtime adapter or WebSocket channel",
                    peer.id
                )))
            };

        match dispatch_res {
            Ok((sid, channel)) => {
                let still_active_opt = state
                    .store
                    .get_federation_inbound_task(&worker_task_id)
                    .ok()
                    .flatten();
                let is_latest = state
                    .federation
                    .is_latest_inbound_turn(&worker_task_id, turn_id);
                if let Some(ref s) = sid
                    && (is_latest || still_active_opt.as_ref().is_some_and(|t| t.awaiting_input))
                {
                    let _ = state
                        .store
                        .update_federation_inbound_task_session(&worker_task_id, s);
                }
                if channel == "cli"
                    && is_latest
                    && let Some(mut still_active) = still_active_opt
                    && !still_active.awaiting_input
                {
                    if let Some(ref s) = sid {
                        still_active.worker_session_id = Some(s.clone());
                    }
                    let trailing = state
                        .store
                        .list_room_messages(&still_active.local_room_id, 5)
                        .ok()
                        .and_then(|msgs| {
                            msgs.into_iter()
                                .rev()
                                .find(|m| m.from_peer == peer.id)
                                .map(|m| m.content)
                        })
                        .unwrap_or_default();
                    finalize_inbound_goal_turn(
                        &state,
                        &still_active,
                        sid.as_deref(),
                        &trailing,
                    )
                    .await;
                }
            }
            Err(e) => {
                if state
                    .federation
                    .is_latest_inbound_turn(&worker_task_id, turn_id)
                    && let Ok(Some(still_active)) =
                        state.store.get_federation_inbound_task(&worker_task_id)
                    && !still_active.awaiting_input
                {
                    let _ = state
                        .federation
                        .push_event_to_node(
                            &state,
                            &still_active.origin_node_id,
                            still_active.origin_callback_url.as_deref(),
                            still_active.origin_callback_token.as_deref(),
                            FederationPushEvent::GoalTaskTurnFinished {
                                task_id: still_active.task_id.clone(),
                                session_id: still_active.worker_session_id,
                                output_text: None,
                                error_text: Some(e.to_string()),
                            },
                        )
                        .await;
                    let _ = state
                        .store
                        .delete_federation_inbound_task(&still_active.task_id);
                    let _ = state.store.release_projection_locks_by_holder(&still_active.task_id);
                    state
                        .federation
                        .clear_inbound_lease_timeout(&still_active.task_id);
                    state
                        .federation
                        .clear_claimed_inbound_answer(&still_active.task_id);
                }
            }
        }
    });

    map.entry(task_id).or_default().push(ActiveInboundGoalEntry {
        turn_id,
        abort_handle: handle.abort_handle(),
        done_rx,
    });
}

fn is_inbound_task_current(
    state: &HubState,
    inbound: &FederationInboundTask,
    expected_gen: u64,
) -> bool {
    if state.federation.current_inbound_generation(&inbound.task_id) != expected_gen {
        return false;
    }
    state
        .store
        .get_federation_inbound_task(&inbound.task_id)
        .ok()
        .flatten()
        .is_some_and(|cur| {
            cur.created_at == inbound.created_at
                && cur.local_room_id == inbound.local_room_id
                && cur.origin_goal_id == inbound.origin_goal_id
        })
}

pub async fn forward_inbound_goal_report(
    state: &Arc<HubState>,
    caller: &CallerIdentity,
    inbound: &FederationInboundTask,
    req: GoalTaskReportRequest,
) -> Result<()> {
    if !caller.is_human() {
        let canonical = caller
            .peer_id()
            .and_then(|pid| state.store.resolve_peer(pid).ok().flatten())
            .map(|p| p.id)
            .unwrap_or_else(|| caller.as_str().to_string());
        if canonical != inbound.remote_peer_id {
            return Err(FlockError::PermissionDenied(format!(
                "peer '{canonical}' cannot report inbound task assigned to '{}'",
                inbound.remote_peer_id
            )));
        }
    }
    let expected_gen = state.federation.current_inbound_generation(&inbound.task_id);
    if !is_inbound_task_current(state, inbound, expected_gen) {
        return Ok(());
    }
    let effective_sid = req
        .session_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty() && !s.starts_with("__new__:"))
        .map(str::to_string)
        .or_else(|| {
            inbound
                .worker_session_id
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty() && !s.starts_with("__new__:"))
                .map(str::to_string)
        })
        .or_else(|| {
            state.latest_active_room_peer_session(&inbound.local_room_id, &inbound.remote_peer_id)
        });
    if let Some(ref sid) = effective_sid {
        let _ = state
            .store
            .update_federation_inbound_task_session(&inbound.task_id, sid);
    }

    let mut effective_status = req.status;
    let mut verify_output = None;

    if req.status == GoalTaskStatus::Done
        && let Some(ref cmd) = inbound.verify_cmd
        && !cmd.trim().is_empty()
    {
        let cfg = state.federation.config_snapshot().await;
        if !cfg.allow_remote_verify_cmd {
            return Err(FlockError::PermissionDenied(
                "remote verify_cmd execution is disabled on this node".to_string(),
            ));
        }
        let ws = inbound
            .workspace_path
            .as_deref()
            .filter(|s| !s.is_empty())
            .ok_or_else(|| {
                FlockError::InvalidRequest(
                    "missing workspace_path for remote verify_cmd".to_string(),
                )
            })?;
        let _ = state.store.renew_projection_locks_by_holder(
            &inbound.task_id,
            ((goal::DEFAULT_VERIFY_TIMEOUT_SECS + 60) as i64) * 1000,
        );
        let _ = state
            .federation
            .push_event_to_node(
                state,
                &inbound.origin_node_id,
                inbound.origin_callback_url.as_deref(),
                inbound.origin_callback_token.as_deref(),
                FederationPushEvent::GoalTaskLeaseRenew {
                    task_id: inbound.task_id.clone(),
                    extend_secs: Some(goal::DEFAULT_VERIFY_TIMEOUT_SECS + 60),
                },
            )
            .await;
        let verify = goal::run_verify_cmd(ws, cmd, goal::DEFAULT_VERIFY_TIMEOUT_SECS).await;
        let note = format!(
            "verify_cmd `{cmd}` (remote) => passed={} exit={:?} timed_out={}\n{}",
            verify.passed, verify.exit_code, verify.timed_out, verify.output_tail
        );
        verify_output = Some(note);
        if !verify.passed {
            effective_status = GoalTaskStatus::NeedsReview;
        }
    }

    if !is_inbound_task_current(state, inbound, expected_gen) {
        return Ok(());
    }

    if effective_status == GoalTaskStatus::NeedsInput {
        let _ = state
            .store
            .set_federation_inbound_task_awaiting_input(&inbound.task_id, true);
        state
            .federation
            .clear_claimed_inbound_answer(&inbound.task_id);
    }

    if let Err(err) = state
        .federation
        .push_event_to_node(
            state,
            &inbound.origin_node_id,
            inbound.origin_callback_url.as_deref(),
            inbound.origin_callback_token.as_deref(),
            FederationPushEvent::GoalTaskReport {
                task_id: inbound.task_id.clone(),
                status: effective_status,
                summary: req.summary,
                question: req.question,
                verify_output,
                session_id: effective_sid,
                from_peer: Some(inbound.remote_peer_id.clone()),
            },
        )
        .await
    {
        if effective_status == GoalTaskStatus::NeedsInput
            && is_inbound_task_current(state, inbound, expected_gen)
        {
            let _ = state
                .store
                .set_federation_inbound_task_awaiting_input(&inbound.task_id, inbound.awaiting_input);
        }
        return Err(err);
    }

    if effective_status != GoalTaskStatus::NeedsInput
        && is_inbound_task_current(state, inbound, expected_gen)
    {
        let _ = state
            .store
            .delete_federation_inbound_task(&inbound.task_id);
        let _ = state.store.release_projection_locks_by_holder(&inbound.task_id);
        state
            .federation
            .clear_inbound_lease_timeout(&inbound.task_id);
        state
            .federation
            .clear_claimed_inbound_answer(&inbound.task_id);
    }
    Ok(())
}

async fn finalize_inbound_goal_turn(
    state: &Arc<HubState>,
    inbound: &FederationInboundTask,
    session_id: Option<&str>,
    content: &str,
) {
    let expected_gen = state.federation.current_inbound_generation(&inbound.task_id);
    if !is_inbound_task_current(state, inbound, expected_gen) {
        return;
    }
    let trimmed_content = content.trim();
    let summary_opt = (!trimmed_content.is_empty()).then(|| content.to_string());

    if let Some(ref cmd) = inbound.verify_cmd
        && !cmd.trim().is_empty()
    {
        let cfg = state.federation.config_snapshot().await;
        let (status, verify_note) = if !cfg.allow_remote_verify_cmd {
            (
                GoalTaskStatus::NeedsReview,
                "remote verify_cmd execution is disabled on this worker node".to_string(),
            )
        } else if let Some(ws) = inbound
            .workspace_path
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            let _ = state.store.renew_projection_locks_by_holder(
                &inbound.task_id,
                ((goal::DEFAULT_VERIFY_TIMEOUT_SECS + 60) as i64) * 1000,
            );
            let _ = state
                .federation
                .push_event_to_node(
                    state,
                    &inbound.origin_node_id,
                    inbound.origin_callback_url.as_deref(),
                    inbound.origin_callback_token.as_deref(),
                    FederationPushEvent::GoalTaskLeaseRenew {
                        task_id: inbound.task_id.clone(),
                        extend_secs: Some(goal::DEFAULT_VERIFY_TIMEOUT_SECS + 60),
                    },
                )
                .await;
            let verify = goal::run_verify_cmd(ws, cmd, goal::DEFAULT_VERIFY_TIMEOUT_SECS).await;
            let note = format!(
                "verify_cmd `{cmd}` (remote) => passed={} exit={:?} timed_out={}\n{}",
                verify.passed, verify.exit_code, verify.timed_out, verify.output_tail
            );
            let st = if verify.passed {
                GoalTaskStatus::Done
            } else {
                GoalTaskStatus::NeedsReview
            };
            (st, note)
        } else {
            (
                GoalTaskStatus::NeedsReview,
                "missing workspace_path for remote verify_cmd".to_string(),
            )
        };

        let _ = state
            .federation
            .push_event_to_node(
                state,
                &inbound.origin_node_id,
                inbound.origin_callback_url.as_deref(),
                inbound.origin_callback_token.as_deref(),
                FederationPushEvent::GoalTaskReport {
                    task_id: inbound.task_id.clone(),
                    status,
                    summary: summary_opt,
                    question: None,
                    verify_output: Some(verify_note),
                    session_id: session_id.map(str::to_string),
                    from_peer: Some(inbound.remote_peer_id.clone()),
                },
            )
            .await;
        if is_inbound_task_current(state, inbound, expected_gen) {
            let _ = state
                .store
                .delete_federation_inbound_task(&inbound.task_id);
        let _ = state.store.release_projection_locks_by_holder(&inbound.task_id);
            state
                .federation
                .clear_inbound_lease_timeout(&inbound.task_id);
            state
                .federation
                .clear_claimed_inbound_answer(&inbound.task_id);
        }
        return;
    }

    let _ = state
        .federation
        .push_event_to_node(
            state,
            &inbound.origin_node_id,
            inbound.origin_callback_url.as_deref(),
            inbound.origin_callback_token.as_deref(),
            FederationPushEvent::GoalTaskTurnFinished {
                task_id: inbound.task_id.clone(),
                session_id: session_id.map(str::to_string),
                output_text: summary_opt,
                error_text: None,
            },
        )
        .await;
    if is_inbound_task_current(state, inbound, expected_gen) {
        let _ = state
            .store
            .delete_federation_inbound_task(&inbound.task_id);
        let _ = state.store.release_projection_locks_by_holder(&inbound.task_id);
        state
            .federation
            .clear_inbound_lease_timeout(&inbound.task_id);
        state
            .federation
            .clear_claimed_inbound_answer(&inbound.task_id);
    }
}

pub async fn forward_inbound_goal_turn_finished(
    state: &Arc<HubState>,
    inbound: &FederationInboundTask,
    session_id: Option<&str>,
    content: &str,
) {
    if state.federation.has_active_inbound_turn(&inbound.task_id) {
        return;
    }
    if let Ok(Some(latest)) = state.store.get_federation_inbound_task(&inbound.task_id) {
        if latest.awaiting_input {
            return;
        }
        finalize_inbound_goal_turn(state, &latest, session_id, content).await;
    }
}

// ============================================================================
// Inbound Push Event Handler (Worker Hub -> Origin Hub)
// ============================================================================

pub async fn handle_federation_push_event(
    state: &Arc<HubState>,
    source_hub_id: Option<&str>,
    source_node_id: Option<&str>,
    caller_scopes: Option<&[String]>,
    event: FederationPushEvent,
) -> Result<()> {
    check_caller_scope(caller_scopes, PUSH)?;
    match event {
        FederationPushEvent::PeersSnapshot { node_id, peers } => {
            let hub_opt = if let Some(hid) = source_hub_id {
                state.store.get_remote_hub(hid).ok().flatten()
            } else {
                state.store.get_remote_hub_by_node_id(&node_id).ok().flatten()
            };
            if let Some(hub) = hub_opt {
                {
                    let mut rt = state.federation.hub_runtime.write().await;
                    let entry = rt.entry(hub.id.clone()).or_default();
                    entry.online = true;
                    entry.remote_node_id = Some(node_id);
                    entry.remote_peers = peers.clone();
                    entry.last_seen_at = Some(now_unix_ms());
                    entry.last_error = None;
                }
                if hub.auto_sync_peers {
                    state
                        .federation
                        .sync_remote_peers_to_store(state, &hub, &peers)
                        .await;
                }
                state.broadcast_ui(WsUiEvent::FederationUpdated);
            }
        }
        FederationPushEvent::PeerReply {
            origin_room_id,
            remote_room_id,
            remote_peer_id,
            content,
            from_session,
            reply_to,
            message,
        } => {
            let Ok(Some(room)) = state.store.get_room(&origin_room_id) else {
                return Ok(());
            };
            if room.archived {
                return Ok(());
            }
            // Ownership guard: a pushed PeerReply may only target a room that is already
            // linked to the authenticated source hub/node. Otherwise a paired hub could
            // inject messages into (and attach a link to) an arbitrary local room.
            let existing_links = state
                .store
                .find_room_links_by_local(&origin_room_id)
                .unwrap_or_default();
            let source_hub_rec = source_hub_id
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .and_then(|sid| state.store.get_remote_hub(sid).ok().flatten());
            let source_owns_room = existing_links.iter().any(|link| {
                let node_ok = source_node_id
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .is_some_and(|nid| {
                        link_matches_caller(
                            &state.store,
                            link,
                            FederationCallerContext {
                                token_id: None,
                                verified_node_id: Some(nid),
                                scopes: None,
                            },
                        )
                    });
                let hub_ok = source_hub_id
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .is_some_and(|sid| link.remote_hub_id == sid)
                    || source_hub_rec.as_ref().is_some_and(|h| {
                        h.remote_node_id.is_some()
                            && link.verified_node_id == h.remote_node_id
                    });
                // Legacy token-only callers (no node binding, no outbound hub id) cannot be
                // attributed to a hub; they may only answer rooms created by *our own*
                // outbound dispatch to a registered hub (never inbound-token-owned rooms).
                let legacy_ok = source_node_id.map(str::trim).is_none_or(str::is_empty)
                    && source_hub_id.map(str::trim).is_none_or(str::is_empty)
                    && link.origin_token_id.is_none()
                    && state
                        .store
                        .get_remote_hub(&link.remote_hub_id)
                        .ok()
                        .flatten()
                        .is_some();
                node_ok || hub_ok || legacy_ok
            });
            // A hub *we dialed* (outbound socket => trusted `source_hub_id`) may still deliver a
            // reply into a room that has no federation link yet, but such a reply never
            // creates a link (no read access is granted). Rooms linked to anyone else are
            // never writable by a non-matching source.
            let outbound_unlinked_ok =
                !source_owns_room && existing_links.is_empty() && source_hub_rec.is_some();
            if !source_owns_room && !outbound_unlinked_ok {
                tracing::warn!(
                    room_id = %origin_room_id,
                    source_hub_id = ?source_hub_id,
                    source_node_id = ?source_node_id,
                    "dropping federation PeerReply for room not linked to source hub/node"
                );
                return Ok(());
            }
            let dedupe_key = message
                .as_ref()
                .map(|m| m.id.as_str())
                .unwrap_or(&origin_room_id);
            if message.is_some() && !state.federation.record_mirrored_msg_if_new(dedupe_key) {
                return Ok(());
            }

            let hub_opt = resolve_origin_hub_for_room(
                state,
                source_hub_id,
                source_node_id,
                Some(&origin_room_id),
                Some(&remote_peer_id),
            )
            .await;
            let mapped_from_peer = map_remote_peer_id_to_local(hub_opt.as_ref(), &remote_peer_id);

            let chat_msg = ChatMessage {
                id: format!("msg-{}", Uuid::new_v4()),
                room_id: origin_room_id.clone(),
                from_peer: mapped_from_peer.clone(),
                from_session: from_session.clone(),
                content,
                reply_to,
                hop_count: message.as_ref().map(|m| m.hop_count).unwrap_or(0),
                attachments: message.map(|m| m.attachments).unwrap_or_default(),
                created_at: now_unix_ms(),
            };
            state.store.insert_message(&chat_msg)?;
            state.broadcast_ui(WsUiEvent::MessageCreated(chat_msg.clone()));
            state.hub_inbox.notify_room(&origin_room_id).await;

            // Wake Antigravity session or pull-inbox peer waiter if it sent a preceding message in this room
            if let Ok(recent) = state.store.list_room_messages(&origin_room_id, 6) {
                let mut woke_agy = false;
                let mut woke_pull = false;
                for prev in recent.iter().rev() {
                    if prev.id == chat_msg.id {
                        continue;
                    }
                    if !woke_agy
                        && prev.from_peer == "antigravity"
                        && let Some(ref sid) = prev.from_session
                        && state.antigravity_adapter().inbox().has_waiter(sid).await
                    {
                        state
                            .antigravity_adapter()
                            .inbox()
                            .push_messages(sid, vec![chat_msg.clone()])
                            .await;
                        woke_agy = true;
                    } else if !woke_pull
                        && prev.from_peer != "human"
                        && prev.from_peer != "antigravity"
                        && prev.from_peer != mapped_from_peer
                        && state.hub_inbox.has_peer_waiter(&prev.from_peer)
                    {
                        state
                            .hub_inbox
                            .push_peer_messages(&prev.from_peer, vec![chat_msg.clone()])
                            .await;
                        woke_pull = true;
                    }
                    if woke_agy && woke_pull {
                        break;
                    }
                }
            }

            if let Ok(resolved) = state
                .store
                .resolve_remote_waiting_for_room_peer(&origin_room_id, &mapped_from_peer)
            {
                for d in resolved {
                    state.broadcast_ui(WsUiEvent::DeliveryUpdated(d));
                }
            }
            if source_owns_room && let Some(hub) = hub_opt {
                let _ = state.store.upsert_federation_room_link(&FederationRoomLink {
                    local_room_id: origin_room_id,
                    remote_hub_id: hub.id,
                    remote_room_id,
                    remote_peer_id,
                    local_peer_id: mapped_from_peer,
                    origin_token_id: None,
                    verified_node_id: hub.remote_node_id.clone(),
                    updated_at: now_unix_ms(),
                });
            }
            state.schedule_background_index();
        }
        FederationPushEvent::DeliveryStatusChanged {
            origin_room_id,
            origin_delivery_id,
            remote_delivery_id,
            remote_peer_id: _,
            status,
            target_session,
            wait_reason,
            last_error,
        } => {
            let Ok(Some(room)) = state.store.get_room(&origin_room_id) else {
                return Ok(());
            };
            if room.archived {
                return Ok(());
            }
            let existing_links = state
                .store
                .find_room_links_by_local(&origin_room_id)
                .unwrap_or_default();
            let source_hub_rec = source_hub_id
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .and_then(|sid| state.store.get_remote_hub(sid).ok().flatten());
            let source_owns_room = existing_links.iter().any(|link| {
                let node_ok = source_node_id
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .is_some_and(|nid| {
                        link_matches_caller(
                            &state.store,
                            link,
                            FederationCallerContext {
                                token_id: None,
                                verified_node_id: Some(nid),
                                scopes: None,
                            },
                        )
                    });
                let hub_ok = source_hub_id
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .is_some_and(|sid| link.remote_hub_id == sid)
                    || source_hub_rec.as_ref().is_some_and(|h| {
                        h.remote_node_id.is_some()
                            && link.verified_node_id == h.remote_node_id
                    });
                let legacy_ok = source_node_id.map(str::trim).is_none_or(str::is_empty)
                    && source_hub_id.map(str::trim).is_none_or(str::is_empty)
                    && link.origin_token_id.is_none()
                    && state
                        .store
                        .get_remote_hub(&link.remote_hub_id)
                        .ok()
                        .flatten()
                        .is_some();
                node_ok || hub_ok || legacy_ok
            });
            if !source_owns_room {
                tracing::warn!(
                    room_id = %origin_room_id,
                    origin_delivery_id = %origin_delivery_id,
                    source_hub_id = ?source_hub_id,
                    source_node_id = ?source_node_id,
                    "dropping federation DeliveryStatusChanged for unlinked room"
                );
                return Ok(());
            }
            if let Ok(Some(updated)) = state.store.apply_remote_delivery_status(
                &origin_delivery_id,
                &remote_delivery_id,
                status,
                target_session.as_deref(),
                wait_reason.as_deref(),
                last_error.as_deref(),
            ) {
                let target_peer = updated.target_peer.clone();
                state.broadcast_ui(WsUiEvent::DeliveryUpdated(updated));
                state.broadcast_peer_update(&target_peer).await;
            }
        }
        FederationPushEvent::StreamDelta {
            origin_room_id,
            remote_peer_id,
            mut delta,
        } => {
            let hub_opt = resolve_origin_hub_for_room(
                state,
                source_hub_id,
                source_node_id,
                Some(&origin_room_id),
                Some(&remote_peer_id),
            )
            .await;
            delta.room_id = Some(origin_room_id);
            delta.peer_id = map_remote_peer_id_to_local(hub_opt.as_ref(), &remote_peer_id);
            state.broadcast_ui(WsUiEvent::StreamDelta(delta));
        }
        FederationPushEvent::GoalTaskReport {
            task_id,
            status,
            summary,
            question,
            verify_output,
            session_id,
            from_peer: _,
        } => {
            if let Some(vnode) = source_node_id {
                if let Ok(Some(link)) = state.store.get_federation_goal_link(&task_id) {
                    if let Ok(Some(hub)) = state.store.get_remote_hub(&link.remote_hub_id) {
                        if let Some(expected_node) = hub.remote_node_id.as_deref() {
                            if expected_node != vnode {
                                return Err(FlockError::PermissionDenied(format!(
                                    "GoalTaskReport for '{task_id}' rejected: sender '{vnode}' != expected '{expected_node}'"
                                )));
                            }
                        }
                    }
                }
            }
            goal::handle_remote_task_report(
                state,
                &task_id,
                status,
                summary,
                question,
                verify_output,
                session_id,
            )
            .await?;
        }
        FederationPushEvent::GoalTaskLeaseRenew {
            task_id,
            extend_secs,
        } => {
            goal::handle_remote_task_lease_renew(state, &task_id, extend_secs).await?;
        }
        FederationPushEvent::GoalTaskTurnFinished {
            task_id,
            session_id,
            output_text,
            error_text,
        } => {
            goal::handle_remote_task_turn_finished(
                state,
                &task_id,
                session_id.as_deref(),
                output_text.as_deref(),
                error_text.as_deref(),
            )
            .await?;
        }
    }
    Ok(())
}

async fn resolve_origin_hub_for_room(
    state: &HubState,
    source_hub_id: Option<&str>,
    source_node_id: Option<&str>,
    origin_room_id: Option<&str>,
    remote_peer_id: Option<&str>,
) -> Option<RemoteHubRecord> {
    if let Some(hid) = source_hub_id
        && let Ok(Some(hub)) = state.store.get_remote_hub(hid)
    {
        return Some(hub);
    }
    if let Some(nid) = source_node_id
        && let Ok(Some(hub)) = state.store.get_remote_hub_by_node_id(nid)
    {
        return Some(hub);
    }
    if let Some(room_id) = origin_room_id
        && let Ok(links) = state.store.find_room_links_by_local(room_id)
    {
        let chosen = remote_peer_id
            .and_then(|rpid| links.iter().find(|l| l.remote_peer_id == rpid))
            .or_else(|| if links.len() == 1 { links.first() } else { None });
        if let Some(link) = chosen
            && let Ok(Some(hub)) = state.store.get_remote_hub(&link.remote_hub_id)
        {
            return Some(hub);
        }
    }
    None
}

fn map_remote_peer_id_to_local(hub: Option<&RemoteHubRecord>, remote_peer_id: &str) -> String {
    if let Some(h) = hub {
        format!("{}:{}", normalize_peer_prefix(&h.peer_prefix), remote_peer_id)
    } else {
        remote_peer_id.to_string()
    }
}

// ============================================================================
// WebSocket Transport (Inbound Server + Outbound Client)
// ============================================================================

pub async fn ws_federation_handler(
    ws: WebSocketUpgrade,
    State(state): State<Arc<HubState>>,
    Extension(caller): Extension<crate::auth::FederationCallerIdentity>,
) -> impl IntoResponse {
    ws.on_upgrade(move |socket| handle_inbound_federation_ws(socket, state, caller))
}

async fn handle_inbound_federation_ws(
    socket: WebSocket,
    state: Arc<HubState>,
    caller: crate::auth::FederationCallerIdentity,
) {
    let (mut conn_raw, rx) = FederationLinkConn::new(
        None,
        Some(caller.token_id.clone()),
        caller.remote_node_id.clone(),
    );
    conn_raw.scopes = Some(caller.scopes.clone());
    let conn = Arc::new(conn_raw);
    if let Some(ref nid) = caller.remote_node_id {
        *conn.remote_node_id.write().await = Some(nid.clone());
        let old = state
            .federation
            .inbound_conns
            .write()
            .await
            .insert(nid.clone(), Arc::clone(&conn));
        if let Some(prev) = old {
            prev.fail_all_pending();
            prev.close_notify.notify_one();
        }
    }

    crate::federation_transport::drive_federation_link(
        Arc::clone(&state),
        Arc::clone(&conn),
        rx,
        None,
        true,
        crate::federation_transport::FederationFrameTransport::InboundWs(socket),
    )
    .await;

    cleanup_inbound_conn(&state, &conn).await;
}

pub(crate) async fn cleanup_inbound_conn(state: &Arc<HubState>, conn: &Arc<FederationLinkConn>) {
    conn.fail_all_pending();
    if let Some(nid) = conn.remote_node_id.read().await.clone() {
        let removed_active = {
            let mut map = state.federation.inbound_conns.write().await;
            if map.get(&nid).is_some_and(|c| c.conn_id == conn.conn_id) {
                map.remove(&nid);
                true
            } else {
                false
            }
        };
        if removed_active && let Ok(Some(hub)) = state.store.get_remote_hub_by_node_id(&nid) {
            let has_out = state
                .federation
                .outbound_conns
                .read()
                .await
                .get(&hub.id)
                .is_some_and(|c| !c.disconnected.load(Ordering::Acquire));
            if !has_out {
                let mut rt = state.federation.hub_runtime.write().await;
                if let Some(entry) = rt.get_mut(&hub.id) {
                    entry.online = false;
                }
            }
            state.broadcast_ui(WsUiEvent::FederationUpdated);
        }
    }
}

pub(crate) async fn process_federation_frame(
    state: &Arc<HubState>,
    conn: &Arc<FederationLinkConn>,
    outbound_hub_id: Option<&str>,
    is_inbound_socket: bool,
    raw: &str,
) {
    let Ok(frame) = serde_json::from_str::<FederationFrame>(raw) else {
        return;
    };
    match frame {
        FederationFrame::Auth { .. } | FederationFrame::AuthResult { .. } => {
            // Handled exclusively during initial Iroh stream authentication.
        }
        FederationFrame::Hello {
            node_id,
            display_name: _,
            os,
            version: _,
            callback_url: _,
            local_peers,
        } => {
            let effective_node_id = if is_inbound_socket {
                if let Some(verified) = conn
                    .verified_node_id
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    if node_id.trim() != verified {
                        tracing::warn!(
                            claimed_hello_node_id = %node_id,
                            verified_node_id = %verified,
                            "ignoring self-reported Hello.node_id on inbound federation socket; enforcing credential-verified node_id"
                        );
                    }
                    verified.to_string()
                } else {
                    let cfg = state.federation.config_snapshot().await;
                    if !cfg.allow_unbound_node_identity {
                        tracing::warn!(
                            token_id = ?conn.token_id,
                            claimed_hello_node_id = %node_id,
                            "rejecting self-reported Hello.node_id on inbound federation socket: token has no bound remote_node_id"
                        );
                        conn.fail_all_pending();
                        conn.close_notify.notify_one();
                        return;
                    }
                    node_id.clone()
                }
            } else {
                node_id.clone()
            };
            *conn.remote_node_id.write().await = Some(effective_node_id.clone());
            let mut resolved_hub = outbound_hub_id
                .and_then(|hid| state.store.get_remote_hub(hid).ok().flatten());
            if is_inbound_socket {
                let old = state
                    .federation
                    .inbound_conns
                    .write()
                    .await
                    .insert(effective_node_id.clone(), Arc::clone(conn));
                if let Some(prev) = old
                    && prev.conn_id != conn.conn_id
                {
                    prev.fail_all_pending();
                    prev.close_notify.notify_one();
                }
                if resolved_hub.is_none() {
                    resolved_hub = state
                        .store
                        .get_remote_hub_by_node_id(&effective_node_id)
                        .ok()
                        .flatten();
                }
            }
            if let Some(mut hub) = resolved_hub {
                let hid = hub.id.clone();
                let tk = conn.transport_kind().await;
                {
                    let mut rt = state.federation.hub_runtime.write().await;
                    let entry = rt.entry(hid.clone()).or_default();
                    entry.online = true;
                    if let Some(ref c_url) = conn.connected_url {
                        entry.connected_url = Some(c_url.clone());
                    }
                    if tk.is_some() {
                        entry.transport_kind = tk;
                    }
                    entry.remote_node_id = Some(effective_node_id.clone());
                    entry.os = Some(os.clone());
                    entry.remote_peers = local_peers.clone();
                    entry.last_seen_at = Some(now_unix_ms());
                    entry.last_error = None;
                }
                hub.remote_node_id = Some(effective_node_id.clone());
                hub.os = Some(os.clone());
                let _ = state.store.update_remote_hub_status(
                    &hid,
                    Some(&effective_node_id),
                    Some(&os),
                    Some(now_unix_ms()),
                    None,
                );
                if hub.auto_sync_peers {
                    state
                        .federation
                        .sync_remote_peers_to_store(state, &hub, &local_peers)
                        .await;
                }
                state.broadcast_ui(WsUiEvent::FederationUpdated);
            }
        }
        FederationFrame::Ping { ts } => {
            let _ = conn.tx.try_send(FederationFrame::Pong { ts });
        }
        FederationFrame::Pong { ts } => {
            if ts > 0 {
                let rtt = (now_unix_ms() - ts).max(0) as u64;
                if rtt < 60_000 {
                    conn.latency_ms.store(rtt, Ordering::Relaxed);
                }
            }
        }
        FederationFrame::RpcResponse {
            rpc_id,
            ok,
            result,
            error,
        } => {
            let sender = conn
                .pending_rpcs
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .remove(&rpc_id);
            if let Some(tx) = sender {
                if ok {
                    let _ = tx.send(Ok(result.unwrap_or(Value::Null)));
                } else {
                    let err_msg = error.unwrap_or_else(|| "remote RPC failed".to_string());
                    let _ = tx.send(Err(WsRpcError::Remote(parse_remote_flock_error(&err_msg))));
                }
            }
        }
        FederationFrame::RpcRequest {
            rpc_id,
            method,
            params,
        } => {
            let st = Arc::clone(state);
            let conn_clone = Arc::clone(conn);
            let outbound_hub_id_owned = outbound_hub_id.map(str::to_string);
            tokio::spawn(async move {
                let caller_nid = conn_clone.remote_node_id.read().await.clone();
                if method == "push_event" {
                    let res: Result<Value> = match serde_json::from_value::<FederationPushEvent>(params) {
                        Ok(event) => handle_federation_push_event(
                            &st,
                            outbound_hub_id_owned.as_deref(),
                            // Never the `Hello`-claimed id: only the credential-verified one.
                            conn_clone.verified_node_id.as_deref(),
                            if is_inbound_socket {
                                conn_clone.scopes.as_deref()
                            } else {
                                None
                            },
                            event,
                        )
                        .await
                        .map(|()| json!({ "ok": true })),
                        Err(e) => Err(FlockError::InvalidRequest(format!(
                            "invalid push_event params: {e}"
                        ))),
                    };
                    let resp = match res {
                        Ok(val) => FederationFrame::RpcResponse {
                            rpc_id,
                            ok: true,
                            result: Some(val),
                            error: None,
                        },
                        Err(e) => FederationFrame::RpcResponse {
                            rpc_id,
                            ok: false,
                            result: None,
                            error: Some(e.to_string()),
                        },
                    };
                    let _ = tokio::time::timeout(
                        Duration::from_secs(5),
                        conn_clone.tx.send(resp),
                    )
                    .await;
                    return;
                }
                let allow_exec = if is_inbound_socket {
                    st.federation.is_enabled().await
                } else if !st.federation.is_enabled().await {
                    false
                } else if let Some(ref nid) = caller_nid {
                    if st.federation.is_remote_node_trusted(nid).await {
                        true
                    } else if let Some(ref hid) = outbound_hub_id_owned {
                        st.store.get_remote_hub(hid).ok().flatten().is_some_and(|h| {
                            h.enabled
                                && h.remote_node_id
                                    .as_deref()
                                    .is_some_and(|rn| rn == nid.as_str())
                        })
                    } else {
                        false
                    }
                } else {
                    false
                };
                // Inbound sockets: only the credential-verified node id (never the one a
                // `Hello` frame claimed). Outbound sockets: the node id validated above.
                let rpc_ctx = if is_inbound_socket {
                    FederationCallerContext {
                        token_id: conn_clone.token_id.as_deref(),
                        verified_node_id: conn_clone.verified_node_id.as_deref(),
                        scopes: conn_clone.scopes.as_deref(),
                    }
                } else {
                    FederationCallerContext {
                        token_id: None,
                        verified_node_id: if allow_exec { caller_nid.as_deref() } else { None },
                        scopes: None,
                    }
                };
                let res = handle_federation_rpc(
                    &st,
                    allow_exec,
                    rpc_ctx,
                    &method,
                    params,
                )
                .await;
                let resp = match res {
                    Ok(val) => FederationFrame::RpcResponse {
                        rpc_id,
                        ok: true,
                        result: Some(val),
                        error: None,
                    },
                    Err(e) => FederationFrame::RpcResponse {
                        rpc_id,
                        ok: false,
                        result: None,
                        error: Some(e.to_string()),
                    },
                };
                let _ = tokio::time::timeout(
                    Duration::from_secs(5),
                    conn_clone.tx.send(resp),
                )
                .await;
            });
        }
        FederationFrame::Event { event } => {
            let st = Arc::clone(state);
            let caller_nid = conn.verified_node_id.clone();
            let hub_id_owned = outbound_hub_id.map(str::to_string);
            let caller_scopes = if is_inbound_socket {
                conn.scopes.clone()
            } else {
                None
            };
            tokio::spawn(async move {
                if let Err(e) = handle_federation_push_event(
                    &st,
                    hub_id_owned.as_deref(),
                    caller_nid.as_deref(),
                    caller_scopes.as_deref(),
                    event,
                )
                .await
                {
                    tracing::warn!("federation push event error: {e}");
                }
            });
        }
    }
}

async fn connect_federation_ws(
    base_http_url: &str,
    auth_token: &str,
) -> Result<(String, WebSocketStream<MaybeTlsStream>)> {
    let parsed = url::Url::parse(base_http_url.trim())
        .map_err(|e| FlockError::InvalidRequest(format!("invalid hub URL '{base_http_url}': {e}")))?;
    // Relay origins must never enter the direct federation bearer handshake.
    let is_tls = match parsed.scheme() {
        "https" => true,
        "http" => false,
        other => {
            return Err(FlockError::InvalidRequest(format!(
                "unsupported URL scheme '{other}'"
            )));
        }
    };
    let host = parsed
        .host_str()
        .ok_or_else(|| FlockError::InvalidRequest("URL missing host".to_string()))?
        .to_string();
    let port = parsed
        .port_or_known_default()
        .unwrap_or(if is_tls { 443 } else { 80 });

    let ws_scheme = if is_tls { "wss" } else { "ws" };
    let base_path = parsed.path().trim_end_matches('/');
    let authority = match parsed.port() {
        Some(p) => format!("{host}:{p}"),
        None => host.clone(),
    };
    let ws_url = format!("{ws_scheme}://{authority}{base_path}/ws/federation");

    let dial_host = host
        .trim_start_matches('[')
        .trim_end_matches(']')
        .to_string();

    let tcp = tokio::time::timeout(
        Duration::from_secs(7),
        TcpStream::connect((dial_host.as_str(), port)),
    )
    .await
    .map_err(|_| FlockError::Internal(format!("TCP connect timeout to {host}:{port}")))?
    .map_err(|e| FlockError::Internal(format!("TCP connect to {host}:{port} failed: {e}")))?;

    let stream = if is_tls {
        let server_name = ServerName::try_from(dial_host.clone()).map_err(|e| {
            FlockError::InvalidRequest(format!("invalid TLS server name '{host}': {e}"))
        })?;
        let connector = TlsConnector::from(shared_tls_config());
        let tls = tokio::time::timeout(
            Duration::from_secs(7),
            connector.connect(server_name, tcp),
        )
        .await
        .map_err(|_| FlockError::Internal(format!("TLS handshake timeout with {host}")))?
        .map_err(|e| FlockError::Internal(format!("TLS handshake with {host} failed: {e}")))?;
        MaybeTlsStream::Tls(Box::new(tls))
    } else {
        MaybeTlsStream::Plain(tcp)
    };

    let mut req = ws_url
        .clone()
        .into_client_request()
        .map_err(|e| FlockError::Internal(format!("build WS request failed: {e}")))?;
    if !auth_token.trim().is_empty() {
        let hdr_val = axum::http::HeaderValue::from_str(&format!("Bearer {}", auth_token.trim()))
            .map_err(|e| FlockError::InvalidRequest(format!("invalid auth token header: {e}")))?;
        req.headers_mut()
            .insert(axum::http::header::AUTHORIZATION, hdr_val);
    }

    let (ws_stream, _) = tokio::time::timeout(
        Duration::from_secs(7),
        tokio_tungstenite::client_async(req, stream),
    )
    .await
    .map_err(|_| FlockError::Internal(format!("WS handshake timeout with {ws_url}")))?
    .map_err(|e| FlockError::Internal(format!("WS handshake with {ws_url} failed: {e}")))?;

    Ok((normalize_federation_url(base_http_url), ws_stream))
}

async fn run_outbound_hub_worker(state: Arc<HubState>, hub_id: String) {
    let mut backoff_secs = 2u64;
    loop {
        let Ok(Some(hub)) = state.store.get_remote_hub(&hub_id) else {
            return;
        };
        if !hub.enabled {
            return;
        }

        let candidates = state.federation.ordered_candidate_urls(&hub).await;
        let mut connected: Option<(
            String,
            crate::federation_transport::FederationFrameTransport,
        )> = None;
        let mut last_err = None;

        for url in candidates {
            let dial_res = if relay_origin(&url).is_some() {
                federation_relay::dial(&state.federation, &url, &hub.auth_token).await
            } else if is_iroh_url(&url) {
                state
                    .federation
                    .iroh
                    .dial_federation_link(&state, &url, &hub.auth_token)
                    .await
            } else {
                connect_federation_ws(&url, &hub.auth_token)
                    .await
                    .map(|(u, ws)| {
                        (
                            u,
                            crate::federation_transport::FederationFrameTransport::OutboundWs(ws),
                        )
                    })
            };
            match dial_res {
                Ok(ok) => {
                    connected = Some(ok);
                    break;
                }
                Err(e) => {
                    last_err = Some(e.to_string());
                }
            }
        }

        if let Some((conn_url, transport)) = connected {
            backoff_secs = 2;
            let (conn_raw, rx) = FederationLinkConn::new(
                Some(conn_url.clone()),
                None,
                hub.remote_node_id.clone(),
            );
            let conn = Arc::new(conn_raw);
            {
                let old = state
                    .federation
                    .outbound_conns
                    .write()
                    .await
                    .insert(hub_id.clone(), Arc::clone(&conn));
                if let Some(prev) = old {
                    prev.fail_all_pending();
                    prev.close_notify.notify_one();
                }
            }
            {
                let mut rt = state.federation.hub_runtime.write().await;
                let entry = rt.entry(hub_id.clone()).or_default();
                entry.online = true;
                entry.connected_url = Some(conn_url.clone());
                entry.last_seen_at = Some(now_unix_ms());
                entry.last_error = None;
            }
            state.broadcast_ui(WsUiEvent::FederationUpdated);

            crate::federation_transport::drive_federation_link(
                Arc::clone(&state),
                Arc::clone(&conn),
                rx,
                Some(hub_id.clone()),
                false,
                transport,
            )
            .await;

            {
                let mut map = state.federation.outbound_conns.write().await;
                if map.get(&hub_id).is_some_and(|c| c.conn_id == conn.conn_id) {
                    map.remove(&hub_id);
                }
            }
            {
                let mut rt = state.federation.hub_runtime.write().await;
                if let Some(entry) = rt.get_mut(&hub_id) {
                    entry.online = false;
                }
            }
            state.broadcast_ui(WsUiEvent::FederationUpdated);
        } else {
            // Direct WS/Iroh connect failed: try HTTP probe if HTTP candidates exist
            let has_http = hub.url.starts_with("http://")
                || hub.url.starts_with("https://")
                || hub.fallback_urls.iter().any(|u| is_http_federation_url(u));
            if has_http {
                if let Ok(res) = state.federation.probe_and_sync_hub(&state, &hub_id).await
                    && !res.ok
                    && let Some(err) = last_err
                {
                    let _ = state.store.update_remote_hub_status(
                        &hub_id,
                        None,
                        None,
                        None,
                        Some(&err),
                    );
                    let mut rt = state.federation.hub_runtime.write().await;
                    let entry = rt.entry(hub_id.clone()).or_default();
                    entry.online = false;
                    entry.last_error = Some(err);
                    state.broadcast_ui(WsUiEvent::FederationUpdated);
                }
            } else if let Some(err) = last_err {
                let _ = state
                    .store
                    .update_remote_hub_status(&hub_id, None, None, None, Some(&err));
                let mut rt = state.federation.hub_runtime.write().await;
                let entry = rt.entry(hub_id.clone()).or_default();
                entry.online = false;
                entry.last_error = Some(err);
                state.broadcast_ui(WsUiEvent::FederationUpdated);
            }
        }

        let sleep_dur = Duration::from_secs(backoff_secs);
        backoff_secs = (backoff_secs * 2).min(30);
        tokio::select! {
            _ = state.federation.outbound_worker_notify.notified() => {}
            _ = tokio::time::sleep(sleep_dur) => {}
        }
    }
}

// ============================================================================
// Background Workers (Supervisor + Iroh Gateway + LAN UDP Discovery + Snapshots)
// ============================================================================

pub fn spawn_federation_workers(state: Arc<HubState>) {
    spawn_iroh_gateway_reconciler(Arc::clone(&state));
    spawn_hub_connection_supervisor(Arc::clone(&state));
    spawn_lan_discovery(Arc::clone(&state));
    spawn_peer_snapshot_broadcaster(Arc::clone(&state));
    spawn_stream_delta_mirror(Arc::clone(&state));
}

impl FederationManager {
    /// Suspends all active federation links and shuts down the Iroh sidecar for deep sleep.
    pub async fn suspend_for_sleep(&self, state: &Arc<HubState>) {
        let outbound: Vec<Arc<FederationLinkConn>> = self
            .outbound_conns
            .write()
            .await
            .drain()
            .map(|(_, c)| c)
            .collect();
        for conn in outbound {
            conn.fail_all_pending();
            conn.close_notify.notify_one();
        }
        let inbound: Vec<Arc<FederationLinkConn>> = self
            .inbound_conns
            .write()
            .await
            .drain()
            .map(|(_, c)| c)
            .collect();
        for conn in inbound {
            conn.fail_all_pending();
            conn.close_notify.notify_one();
        }
        self.iroh.shutdown_for_sleep(state).await;
    }
}

fn spawn_iroh_gateway_reconciler(state: Arc<HubState>) {
    tokio::spawn(async move {
        let notifier = state.federation.iroh.reconcile_notifier();
        loop {
            if state.is_sleeping() {
                state.sleep_wake_notify.notified().await;
                continue;
            }
            state.federation.iroh.reconcile(&state).await;
            tokio::select! {
                _ = notifier.notified() => {}
                _ = state.sleep_wake_notify.notified() => {}
                _ = tokio::time::sleep(Duration::from_secs(60)) => {}
            }
        }
    });
}

fn spawn_stream_delta_mirror(state: Arc<HubState>) {
    let mut rx = state.ui_tx.subscribe();
    tokio::spawn(async move {
        loop {
            match rx.recv().await {
                Ok(WsUiEvent::StreamDelta(delta)) => {
                    if let Some(ref rid) = delta.room_id {
                        state.record_active_room_peer_session(
                            rid,
                            &delta.peer_id,
                            &delta.session_id,
                        );
                    }
                    state
                        .federation
                        .mirror_stream_delta_to_federation(&state, &delta)
                        .await;
                }
                Ok(_) => {}
                Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
                Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
            }
        }
    });
}

pub(crate) fn spawn_hub_connection_supervisor(state: Arc<HubState>) {
    #[derive(Clone, PartialEq, Eq)]
    struct HubFingerprint {
        relay_origin: Option<String>,
        url: String,
        fallback_urls: Vec<String>,
        auth_token: String,
        enabled: bool,
    }

    tokio::spawn(async move {
        let mut listeners = federation_relay::Listeners::default();
        let mut active: HashMap<String, (HubFingerprint, tokio::task::AbortHandle)> =
            HashMap::new();
        loop {
            if state.is_sleeping() {
                listeners = federation_relay::Listeners::default();
                for (_, (_, handle)) in active.drain() {
                    handle.abort();
                }
                state.sleep_wake_notify.notified().await;
                continue;
            }
            let relay = listeners.reconcile(&state).await;
            let hubs = state.store.list_remote_hubs().unwrap_or_default();
            let mut desired: HashMap<String, HubFingerprint> = HashMap::new();
            for h in hubs {
                if h.enabled {
                    desired.insert(
                        h.id.clone(),
                        HubFingerprint {
                            relay_origin: relay.clone(),
                            url: h.url,
                            fallback_urls: h.fallback_urls,
                            auth_token: h.auth_token,
                            enabled: h.enabled,
                        },
                    );
                }
            }

            // Abort removed, disabled, or reconfigured hub workers
            let existing_ids: Vec<String> = active.keys().cloned().collect();
            for hid in existing_ids {
                let needs_stop = match desired.get(&hid) {
                    None => true,
                    Some(fp) => active.get(&hid).is_some_and(|(old_fp, _)| old_fp != fp),
                };
                if needs_stop && let Some((_, handle)) = active.remove(&hid) {
                    handle.abort();
                    if let Some(conn) = state.federation.outbound_conns.write().await.remove(&hid) {
                        conn.fail_all_pending();
                        conn.close_notify.notify_one();
                    }
                }
            }

            for (hid, fp) in desired {
                if let std::collections::hash_map::Entry::Vacant(slot) = active.entry(hid.clone()) {
                    let st = Arc::clone(&state);
                    let jh = tokio::spawn(async move {
                        run_outbound_hub_worker(st, hid).await;
                    });
                    slot.insert((fp, jh.abort_handle()));
                }
            }

            tokio::select! {
                _ = state.federation.supervisor_notify.notified() => {}
                _ = state.sleep_wake_notify.notified() => {}
                _ = tokio::time::sleep(Duration::from_secs(60)) => {}
            }
        }
    });
}

fn spawn_peer_snapshot_broadcaster(state: Arc<HubState>) {
    tokio::spawn(async move {
        loop {
            state.federation.peers_push_notify.notified().await;
            tokio::time::sleep(Duration::from_millis(350)).await;
            let cfg = state.federation.config_snapshot().await;
            if !cfg.enabled {
                continue;
            }
            let local_peers = build_local_peer_descriptors(&state).await;
            let event = FederationPushEvent::PeersSnapshot {
                node_id: cfg.node_id,
                peers: local_peers,
            };
            let conns: Vec<Arc<FederationLinkConn>> = {
                let mut list = Vec::new();
                for c in state.federation.inbound_conns.read().await.values() {
                    list.push(Arc::clone(c));
                }
                for c in state.federation.outbound_conns.read().await.values() {
                    list.push(Arc::clone(c));
                }
                list
            };
            for c in conns {
                let _ = c.send_event(event.clone()).await;
            }
        }
    });
}

fn bind_discovery_udp_socket(port: u16) -> io::Result<UdpSocket> {
    let sock = socket2::Socket::new(
        socket2::Domain::IPV4,
        socket2::Type::DGRAM,
        Some(socket2::Protocol::UDP),
    )?;
    sock.set_reuse_address(true)?;
    #[cfg(all(unix, not(any(target_os = "solaris", target_os = "illumos"))))]
    let _ = sock.set_reuse_port(true);
    sock.set_broadcast(true)?;
    sock.set_nonblocking(true)?;
    let addr = SocketAddr::from(([0, 0, 0, 0], port));
    sock.bind(&addr.into())?;
    let std_sock: StdUdpSocket = sock.into();
    UdpSocket::from_std(std_sock)
}

fn spawn_lan_discovery(state: Arc<HubState>) {
    tokio::spawn(async move {
        let port = flock_discovery_port();
        let socket = match bind_discovery_udp_socket(port) {
            Ok(s) => s,
            Err(e) => {
                tracing::debug!(port, "LAN UDP discovery bind skipped: {e}");
                return;
            }
        };

        let broadcast_addr = SocketAddr::from(([255, 255, 255, 255], port));
        let mut buf = [0u8; 4096];

        loop {
            if state.is_sleeping() {
                state.sleep_wake_notify.notified().await;
                continue;
            }
            let cfg = state.federation.config_snapshot().await;
            let live_bind = state.federation.live_bind_addr().await;
            let bind_is_loopback =
                live_bind.starts_with("127.0.0.1:") || live_bind.starts_with("[::1]:");
            let lan_active = cfg.enabled && cfg.discoverable && !bind_is_loopback;
            if !lan_active {
                tokio::select! {
                    _ = state.federation.lan_notify.notified() => {}
                    _ = state.sleep_wake_notify.notified() => {}
                    _ = tokio::time::sleep(Duration::from_secs(60)) => {}
                }
                continue;
            }
            let next_tick = tokio::time::sleep(Duration::from_secs(6));
            tokio::select! {
                _ = next_tick => {
                    let cfg = state.federation.config_snapshot().await;
                    let live_bind = state.federation.live_bind_addr().await;
                    let bind_is_loopback =
                        live_bind.starts_with("127.0.0.1:") || live_bind.starts_with("[::1]:");
                    if cfg.enabled && cfg.discoverable && !bind_is_loopback {
                        let peer_count = state
                            .store
                            .list_peers()
                            .map(|ps| {
                                ps.into_iter()
                                    .filter(|p| !matches!(p.endpoint, PeerEndpoint::Remote { .. }))
                                    .count()
                            })
                            .unwrap_or(0);
                        let pkt = LanBeaconPacket {
                            magic: DISCOVERY_MAGIC.to_string(),
                            node_id: cfg.node_id,
                            display_name: cfg.display_name,
                            os: std::env::consts::OS.to_string(),
                            version: env!("CARGO_PKG_VERSION").to_string(),
                            port: state.federation.local_port(),
                            peer_count,
                            allow_pairing: cfg.allow_lan_pairing,
                        };
                        if let Ok(bytes) = serde_json::to_vec(&pkt) {
                            let _ = socket.send_to(&bytes, broadcast_addr).await;
                        }
                    }

                    let now = now_unix_ms();
                    let expired = {
                        let mut guard = state.federation.discovered_lan.write().await;
                        let before = guard.len();
                        guard.retain(|_, n| now - n.last_seen_at <= LAN_NODE_TTL_MS);
                        guard.len() != before
                    };
                    if expired {
                        let list = state.federation.list_discovered_lan_nodes(&state).await;
                        state.broadcast_ui(WsUiEvent::FederationLanUpdated(list));
                    }
                }
                recv_res = socket.recv_from(&mut buf) => {
                    let Ok((len, src)) = recv_res else {
                        continue;
                    };
                    let Ok(pkt) = serde_json::from_slice::<LanBeaconPacket>(&buf[..len]) else {
                        continue;
                    };
                    if pkt.magic != DISCOVERY_MAGIC {
                        continue;
                    }
                    let cfg = state.federation.config_snapshot().await;
                    if pkt.node_id == cfg.node_id || pkt.node_id.trim().is_empty() {
                        continue;
                    }
                    let ip_str = src.ip().to_string();
                    let url = format!("http://{}:{}", ip_str, pkt.port);
                    let now = now_unix_ms();
                    let node = DiscoveredLanNode {
                        node_id: pkt.node_id.clone(),
                        display_name: pkt.display_name,
                        os: pkt.os,
                        version: pkt.version,
                        ip: ip_str,
                        port: pkt.port,
                        url,
                        peer_count: pkt.peer_count,
                        allow_pairing: pkt.allow_pairing,
                        last_seen_at: now,
                        already_paired: false,
                    };
                    let changed = {
                        let mut guard = state.federation.discovered_lan.write().await;
                        let prev = guard.get(&pkt.node_id).cloned();
                        let diff = prev.as_ref().is_none_or(|p| {
                            p.display_name != node.display_name
                                || p.url != node.url
                                || p.peer_count != node.peer_count
                                || p.allow_pairing != node.allow_pairing
                        });
                        guard.insert(pkt.node_id, node);
                        diff
                    };
                    if changed {
                        let list = state.federation.list_discovered_lan_nodes(&state).await;
                        state.broadcast_ui(WsUiEvent::FederationLanUpdated(list));
                    }
                }
            }
        }
    });
}

// ============================================================================
// HTTP Route Handlers
// ============================================================================

pub type ApiResult<T> = std::result::Result<Json<T>, crate::error::HubHttpError>;

#[derive(Debug, Default, Deserialize)]
pub struct FederationStatusQuery {
    #[serde(default)]
    pub check_update: Option<String>,
}

pub async fn get_federation_status(
    State(state): State<Arc<HubState>>,
    Query(q): Query<FederationStatusQuery>,
) -> ApiResult<FederationStatusResponse> {
    let force = q.check_update.as_deref().is_some_and(|v| {
        let v = v.trim();
        v == "1" || v.eq_ignore_ascii_case("true")
    });
    if force {
        // Explicit check: await briefly (fail-open) so callers see a fresh latest version.
        let _ = tokio::time::timeout(
            std::time::Duration::from_secs(6),
            state
                .federation
                .iroh
                .maybe_refresh_latest_release(&state, true),
        )
        .await;
    } else if state.federation.iroh.resolve_binary_path().is_some() {
        // Background poll: never delay the status response; only when the module is installed.
        let st = Arc::clone(&state);
        tokio::spawn(async move {
            st.federation
                .iroh
                .maybe_refresh_latest_release(&st, false)
                .await;
        });
    }
    let resp = state.federation.build_status_response(&state).await?;
    Ok(Json(resp))
}

pub async fn update_federation_config_route(
    State(state): State<Arc<HubState>>,
    Json(req): Json<UpdateFederationConfigRequest>,
) -> ApiResult<FederationConfigView> {
    let view = state.federation.update_config(req).await?;
    state.broadcast_ui(WsUiEvent::FederationUpdated);
    Ok(Json(view))
}

pub async fn install_iroh_module_route(
    State(state): State<Arc<HubState>>,
) -> ApiResult<IrohModuleActionResponse> {
    let res = state.federation.iroh.start_install_module(&state).await?;
    Ok(Json(res))
}

pub async fn update_iroh_module_route(
    State(state): State<Arc<HubState>>,
) -> ApiResult<IrohModuleActionResponse> {
    let res = state.federation.iroh.start_update_module(&state).await?;
    Ok(Json(res))
}

pub async fn uninstall_iroh_module_route(
    State(state): State<Arc<HubState>>,
) -> ApiResult<IrohModuleActionResponse> {
    let res = state.federation.iroh.uninstall_module(&state).await?;
    Ok(Json(res))
}

pub async fn create_federation_token_route(
    State(state): State<Arc<HubState>>,
    Json(req): Json<CreateFederationTokenRequest>,
) -> ApiResult<CreateFederationTokenResponse> {
    let res = state.federation.create_inbound_token(req).await?;
    state.broadcast_ui(WsUiEvent::FederationUpdated);
    Ok(Json(res))
}

pub async fn delete_federation_token_route(
    Path(id): Path<String>,
    State(state): State<Arc<HubState>>,
) -> ApiResult<Value> {
    let removed = state.federation.revoke_inbound_token(&id).await?;
    if !removed {
        return Err(FlockError::NotFound(format!("unknown federation token '{id}'")).into());
    }
    state.broadcast_ui(WsUiEvent::FederationUpdated);
    Ok(Json(json!({ "deleted": true, "id": id })))
}

pub async fn list_remote_hubs_route(
    State(state): State<Arc<HubState>>,
) -> ApiResult<Vec<RemoteHubSummary>> {
    let hubs = state.federation.list_hub_summaries(&state).await?;
    Ok(Json(hubs))
}

pub async fn create_remote_hub_route(
    State(state): State<Arc<HubState>>,
    Json(req): Json<CreateRemoteHubRequest>,
) -> ApiResult<RemoteHubSummary> {
    let hub = state.federation.create_remote_hub(&state, req).await?;
    Ok(Json(hub))
}

pub async fn update_remote_hub_route(
    Path(id): Path<String>,
    State(state): State<Arc<HubState>>,
    Json(req): Json<UpdateRemoteHubRequest>,
) -> ApiResult<RemoteHubSummary> {
    let hub = state.federation.update_remote_hub(&state, &id, req).await?;
    Ok(Json(hub))
}

pub async fn delete_remote_hub_route(
    Path(id): Path<String>,
    State(state): State<Arc<HubState>>,
) -> ApiResult<Value> {
    let deleted = state.federation.delete_remote_hub(&state, &id).await?;
    if !deleted {
        return Err(FlockError::NotFound(format!("unknown remote hub '{id}'")).into());
    }
    Ok(Json(json!({ "deleted": true, "id": id })))
}

pub async fn test_remote_hub_route(
    Path(id): Path<String>,
    State(state): State<Arc<HubState>>,
) -> ApiResult<FederationTestResult> {
    let res = state.federation.probe_and_sync_hub(&state, &id).await?;
    Ok(Json(res))
}

pub async fn sync_remote_hub_route(
    Path(id): Path<String>,
    State(state): State<Arc<HubState>>,
) -> ApiResult<FederationTestResult> {
    let res = state.federation.probe_and_sync_hub(&state, &id).await?;
    Ok(Json(res))
}

pub async fn list_lan_nodes_route(
    State(state): State<Arc<HubState>>,
) -> ApiResult<Vec<DiscoveredLanNode>> {
    let list = state.federation.list_discovered_lan_nodes(&state).await;
    Ok(Json(list))
}

pub async fn initiate_pairing_route(
    State(state): State<Arc<HubState>>,
    Json(req): Json<PairInitiateRequest>,
) -> ApiResult<Value> {
    let tracker = state.federation.initiate_lan_pairing(&state, req).await?;
    Ok(Json(json!({
        "request_id": tracker.request_id,
        "target_url": tracker.target_url,
        "target_node_id": tracker.target_node_id,
        "target_name": tracker.target_name,
        "target_os": tracker.target_os,
        "verification_code": tracker.verification_code,
        "status": tracker.status,
        "expires_at": tracker.expires_at,
    })))
}

pub async fn list_pair_requests_route(
    State(state): State<Arc<HubState>>,
) -> ApiResult<Value> {
    let incoming = state
        .store
        .list_pair_requests(None)?;
    let outgoing: Vec<Value> = state
        .federation
        .list_outbound_pairs()
        .await
        .into_iter()
        .map(|t| {
            json!({
                "request_id": t.request_id,
                "target_url": t.target_url,
                "target_node_id": t.target_node_id,
                "target_name": t.target_name,
                "target_os": t.target_os,
                "verification_code": t.verification_code,
                "status": t.status,
                "created_at": t.created_at,
                "expires_at": t.expires_at,
                "error": t.error,
            })
        })
        .collect();
    Ok(Json(json!({
        "incoming": incoming,
        "outgoing": outgoing,
    })))
}

pub async fn approve_pair_request_route(
    Path(id): Path<String>,
    State(state): State<Arc<HubState>>,
) -> ApiResult<FederationPairRequest> {
    let req = state.federation.approve_pair_request(&state, &id).await?;
    Ok(Json(req))
}

pub async fn reject_pair_request_route(
    Path(id): Path<String>,
    State(state): State<Arc<HubState>>,
) -> ApiResult<FederationPairRequest> {
    let req = state.federation.reject_pair_request(&state, &id).await?;
    Ok(Json(req))
}

pub async fn list_federation_invites_route(
    State(state): State<Arc<HubState>>,
) -> ApiResult<Vec<FederationInviteSummary>> {
    Ok(Json(state.federation.list_active_invites().await))
}

pub async fn create_federation_invite_route(
    State(state): State<Arc<HubState>>,
    Json(req): Json<CreateFederationInviteRequest>,
) -> ApiResult<CreateFederationInviteResponse> {
    let resp = state.federation.create_invite(&state, req).await?;
    Ok(Json(resp))
}

pub async fn revoke_federation_invite_route(
    Path(id): Path<String>,
    State(state): State<Arc<HubState>>,
) -> ApiResult<Value> {
    let revoked = state.federation.revoke_invite(&state, &id).await;
    Ok(Json(json!({ "revoked": revoked, "id": id })))
}

pub async fn redeem_federation_invite_client_route(
    State(state): State<Arc<HubState>>,
    Json(req): Json<RedeemFederationInviteClientRequest>,
) -> ApiResult<RedeemFederationInviteResult> {
    let resp = state.federation.redeem_invite_client(&state, req).await?;
    Ok(Json(resp))
}

pub async fn incoming_invite_redeem_route(
    State(state): State<Arc<HubState>>,
    connect_info: Option<Extension<ConnectInfo<SocketAddr>>>,
    Json(payload): Json<InviteRedeemWireRequest>,
) -> ApiResult<InviteRedeemWireResponse> {
    let ip = connect_info.map(|c| c.0 .0.ip());
    let resp = state
        .federation
        .handle_incoming_invite_redeem(&state, payload, ip)
        .await?;
    Ok(Json(resp))
}

pub async fn incoming_pair_request_route(
    State(state): State<Arc<HubState>>,
    connect_info: Option<Extension<ConnectInfo<SocketAddr>>>,
    Json(payload): Json<PairRequestPayload>,
) -> ApiResult<PairRequestAck> {
    let ip = connect_info.map(|c| c.0 .0.ip());
    let ack = state
        .federation
        .handle_incoming_pair_request(&state, payload, ip)
        .await?;
    Ok(Json(ack))
}

#[derive(Debug, Deserialize)]
pub struct PairStatusQuery {
    #[serde(default)]
    pub secret: Option<String>,
}

pub async fn poll_pair_status_route(
    Path(id): Path<String>,
    Query(query): Query<PairStatusQuery>,
    headers: HeaderMap,
    State(state): State<Arc<HubState>>,
) -> ApiResult<PairStatusPollResponse> {
    let secret = headers
        .get("x-flock-pair-secret")
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or_else(|| query.secret.as_deref().map(str::trim).filter(|s| !s.is_empty()))
        .ok_or_else(|| FlockError::PermissionDenied("missing pairing poll secret".to_string()))?;

    let resp = state
        .federation
        .poll_incoming_pair_status(&state, &id, secret)
        .await?;
    Ok(Json(resp))
}

// --- Protocol Endpoints (Authenticated via AuthRole::Federation or Admin) ---

fn federation_caller_ctx(
    req_ext: Option<&crate::auth::FederationCallerIdentity>,
) -> FederationCallerContext<'_> {
    match req_ext {
        Some(i) => FederationCallerContext {
            token_id: Some(i.token_id.as_str()),
            verified_node_id: i.remote_node_id.as_deref(),
            scopes: Some(i.scopes.as_slice()),
        },
        None => FederationCallerContext::default(),
    }
}

async fn touch_cloud_peer_activity(state: &Arc<HubState>, peer_id: &str) {
    let (_, transitioned_online) = state.federation.record_cloud_poll(peer_id).await;
    if transitioned_online {
        state.broadcast_peer_update(peer_id).await;
    }
}

async fn touch_matching_cloud_peer_for_identity(
    state: &Arc<HubState>,
    identity: &crate::auth::FederationCallerIdentity,
) {
    let Ok(peers) = state.store.list_peers() else {
        return;
    };
    let caller_node = identity
        .remote_node_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    for peer in peers {
        let PeerEndpoint::CloudPull { node_id, token_id } = &peer.endpoint else {
            continue;
        };
        let bound_node = node_id.as_deref().map(str::trim).filter(|s| !s.is_empty());
        let bound_token = token_id.as_deref().map(str::trim).filter(|s| !s.is_empty());
        let matches = if let Some(nid) = bound_node {
            caller_node == Some(nid)
        } else if let Some(tid) = bound_token {
            identity.token_id == tid
        } else {
            false
        };
        if matches {
            touch_cloud_peer_activity(state, &peer.id).await;
        }
    }
}

const CLOUD_PEER_SKILL_MD: &str = include_str!("../../../adapters/cloud-peer-flock/SKILL.md");

pub async fn federation_info_route(
    State(state): State<Arc<HubState>>,
    fed_id: Option<Extension<crate::auth::FederationCallerIdentity>>,
) -> ApiResult<FederationNodeInfo> {
    if let Some(Extension(identity)) = fed_id {
        touch_matching_cloud_peer_for_identity(&state, &identity).await;
    }
    Ok(Json(state.federation.build_node_info(&state).await))
}

/// `GET /api/v1/federation/skill` — serves the canonical Cloud Peer `SKILL.md` for self-discovery.
pub async fn federation_skill_route(
    State(state): State<Arc<HubState>>,
    fed_id: Option<Extension<crate::auth::FederationCallerIdentity>>,
) -> std::result::Result<impl axum::response::IntoResponse, crate::error::HubHttpError> {
    if !state.federation.is_enabled().await {
        return Err(FlockError::PermissionDenied(
            "federation is disabled on this node".to_string(),
        )
        .into());
    }
    if let Some(Extension(identity)) = fed_id {
        touch_matching_cloud_peer_for_identity(&state, &identity).await;
    }
    Ok((
        [(
            axum::http::header::CONTENT_TYPE,
            "text/markdown; charset=utf-8",
        )],
        CLOUD_PEER_SKILL_MD,
    ))
}

pub async fn federation_peers_route(
    State(state): State<Arc<HubState>>,
    fed_id: Option<Extension<crate::auth::FederationCallerIdentity>>,
) -> ApiResult<Value> {
    if let Some(Extension(identity)) = fed_id {
        touch_matching_cloud_peer_for_identity(&state, &identity).await;
    }
    let peers = build_local_peer_descriptors(&state).await;
    Ok(Json(json!({ "peers": peers })))
}

pub async fn federation_sessions_route(
    State(state): State<Arc<HubState>>,
    fed_id: Option<Extension<crate::auth::FederationCallerIdentity>>,
    Json(req): Json<FederationListSessionsRequest>,
) -> ApiResult<Value> {
    let caller_ctx = federation_caller_ctx(fed_id.as_ref().map(|e| &e.0));
    let val = handle_federation_rpc(
        &state,
        state.federation.is_enabled().await,
        caller_ctx,
        "list_sessions",
        serde_json::to_value(req).map_err(FlockError::from)?,
    )
    .await?;
    Ok(Json(val))
}

pub async fn federation_sessiongraph_route(
    State(state): State<Arc<HubState>>,
    fed_id: Option<Extension<crate::auth::FederationCallerIdentity>>,
    Json(req): Json<SessionGraphQuery>,
) -> ApiResult<Value> {
    let caller_ctx = federation_caller_ctx(fed_id.as_ref().map(|e| &e.0));
    let val = handle_federation_rpc(
        &state,
        state.federation.is_enabled().await,
        caller_ctx,
        "sessiongraph_query",
        serde_json::to_value(req).map_err(FlockError::from)?,
    )
    .await?;
    Ok(Json(val))
}

pub async fn federation_dispatch_route(
    State(state): State<Arc<HubState>>,
    fed_id: Option<Extension<crate::auth::FederationCallerIdentity>>,
    Json(req): Json<FederationDispatchRequest>,
) -> ApiResult<Value> {
    if let Some(Extension(ref identity)) = fed_id {
        touch_matching_cloud_peer_for_identity(&state, identity).await;
    }
    let caller_ctx = federation_caller_ctx(fed_id.as_ref().map(|e| &e.0));
    let val = handle_federation_rpc(
        &state,
        state.federation.is_enabled().await,
        caller_ctx,
        "dispatch_message",
        serde_json::to_value(req).map_err(FlockError::from)?,
    )
    .await?;
    Ok(Json(val))
}

pub async fn federation_push_route(
    State(state): State<Arc<HubState>>,
    fed_id: Option<Extension<crate::auth::FederationCallerIdentity>>,
    Json(event): Json<FederationPushEvent>,
) -> ApiResult<Value> {
    let caller_nid = federation_caller_ctx(fed_id.as_ref().map(|e| &e.0)).verified_node_id;
    let caller_scopes = fed_id.as_ref().map(|e| e.0.scopes.clone());
    handle_federation_push_event(&state, None, caller_nid, caller_scopes.as_deref(), event)
        .await?;
    Ok(Json(json!({ "ok": true })))
}

pub async fn federation_goal_dispatch_route(
    State(state): State<Arc<HubState>>,
    fed_id: Option<Extension<crate::auth::FederationCallerIdentity>>,
    Json(req): Json<FederationGoalDispatchRequest>,
) -> ApiResult<Value> {
    let caller_ctx = federation_caller_ctx(fed_id.as_ref().map(|e| &e.0));
    let val = handle_federation_rpc(
        &state,
        state.federation.is_enabled().await,
        caller_ctx,
        "goal_dispatch",
        serde_json::to_value(req).map_err(FlockError::from)?,
    )
    .await?;
    Ok(Json(val))
}

pub async fn federation_goal_answer_route(
    State(state): State<Arc<HubState>>,
    fed_id: Option<Extension<crate::auth::FederationCallerIdentity>>,
    Json(req): Json<FederationGoalAnswerRequest>,
) -> ApiResult<Value> {
    let caller_ctx = federation_caller_ctx(fed_id.as_ref().map(|e| &e.0));
    let val = handle_federation_rpc(
        &state,
        state.federation.is_enabled().await,
        caller_ctx,
        "goal_answer",
        serde_json::to_value(req).map_err(FlockError::from)?,
    )
    .await?;
    Ok(Json(val))
}

pub async fn federation_goal_cancel_route(
    State(state): State<Arc<HubState>>,
    fed_id: Option<Extension<crate::auth::FederationCallerIdentity>>,
    Json(req): Json<FederationGoalCancelRequest>,
) -> ApiResult<Value> {
    let caller_ctx = federation_caller_ctx(fed_id.as_ref().map(|e| &e.0));
    let val = handle_federation_rpc(
        &state,
        state.federation.is_enabled().await,
        caller_ctx,
        "goal_cancel",
        serde_json::to_value(req).map_err(FlockError::from)?,
    )
    .await?;
    Ok(Json(val))
}

#[derive(Debug, Deserialize)]
pub struct FederationRoomMessagesQuery {
    #[serde(default)]
    pub after_message_id: Option<String>,
    #[serde(default)]
    pub limit: Option<usize>,
    #[serde(default)]
    pub wait_ms: Option<u64>,
}

/// `GET /api/v1/federation/rooms/{room_id}/messages` — read-only (long-)poll of a room the
/// calling federation token/node owns via a room link.
pub async fn federation_room_messages_route(
    State(state): State<Arc<HubState>>,
    fed_id: Option<Extension<crate::auth::FederationCallerIdentity>>,
    Path(room_id): Path<String>,
    Query(q): Query<FederationRoomMessagesQuery>,
) -> ApiResult<FederationRoomMessagesResponse> {
    let denied = || FlockError::PermissionDenied(ROOM_NOT_ACCESSIBLE_MSG.into());
    if !state.federation.is_enabled().await {
        return Err(denied().into());
    }
    let Some(Extension(identity)) = fed_id else {
        return Err(denied().into());
    };
    touch_matching_cloud_peer_for_identity(&state, &identity).await;
    let caller = FederationCallerContext {
        token_id: Some(identity.token_id.as_str()),
        verified_node_id: identity.remote_node_id.as_deref(),
        scopes: Some(identity.scopes.as_slice()),
    };
    let accessible = caller_owns_room(&state, &room_id, caller)?
        || caller_opted_in_cloud_peer_for_room(&state, &room_id, caller, None)?;
    if !accessible {
        return Err(denied().into());
    }
    let room = state.store.get_room(&room_id)?.ok_or_else(denied)?;

    let after = q
        .after_message_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let limit = q.limit.unwrap_or(50).clamp(1, 200);
    let wait_ms = q.wait_ms.unwrap_or(0).min(30_000);

    let (messages, has_more) = if wait_ms > 0 {
        // Register for wakeups BEFORE querying so a message arriving in between is not lost.
        let notify = state.hub_inbox.room_notify(&room_id).await;
        let notified = notify.notified();
        tokio::pin!(notified);
        notified.as_mut().enable();
        let first = state.store.list_room_messages_after(&room_id, after, limit)?;
        if first.0.is_empty() {
            tokio::select! {
                _ = &mut notified => {}
                _ = tokio::time::sleep(Duration::from_millis(wait_ms)) => {}
            }
            state.store.list_room_messages_after(&room_id, after, limit)?
        } else {
            first
        }
    } else {
        state.store.list_room_messages_after(&room_id, after, limit)?
    };
    let next_cursor = messages
        .last()
        .map(|m| m.id.clone())
        .or_else(|| after.map(str::to_string));
    Ok(Json(FederationRoomMessagesResponse {
        room,
        messages,
        next_cursor,
        has_more,
    }))
}

fn resolve_cloud_sender_for_reply(
    state: &HubState,
    identity: &crate::auth::FederationCallerIdentity,
    claimed_from_peer: Option<&str>,
) -> Result<PeerProfile> {
    let caller_node_id = identity
        .remote_node_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let caller_token_id = identity.token_id.trim();

    let matches: Vec<PeerProfile> = state
        .store
        .list_peers()?
        .into_iter()
        .filter(|peer| match &peer.endpoint {
            PeerEndpoint::CloudPull { node_id, token_id } => {
                let peer_nid = node_id
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty());
                let peer_tid = token_id
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty());
                if let Some(nid) = peer_nid {
                    caller_node_id == Some(nid)
                        && peer_tid.is_none_or(|tid| !caller_token_id.is_empty() && tid == caller_token_id)
                } else if let Some(tid) = peer_tid {
                    !caller_token_id.is_empty() && tid == caller_token_id
                } else {
                    false
                }
            }
            _ => false,
        })
        .collect();

    if matches.is_empty() {
        return Err(FlockError::PermissionDenied(
            "no CloudPull peer matches this federation caller".to_string(),
        ));
    }
    if matches.len() > 1 {
        return Err(FlockError::PermissionDenied(
            "multiple CloudPull peers match this federation caller".to_string(),
        ));
    }
    let sender = matches.into_iter().next().expect("checked len == 1");

    if let Some(raw_claimed) = claimed_from_peer {
        let trimmed = raw_claimed.trim();
        if trimmed.is_empty() {
            return Err(FlockError::PermissionDenied(
                "claimed from_peer cannot be empty".to_string(),
            ));
        }
        let resolved = state.store.resolve_peer(trimmed)?;
        if resolved.as_ref().map(|p| &p.id) != Some(&sender.id) {
            return Err(FlockError::PermissionDenied(format!(
                "claimed from_peer '{}' does not match authenticated CloudPull peer '{}'",
                trimmed, sender.id
            )));
        }
    }

    Ok(sender)
}

/// `POST /api/v1/federation/reply` — restricted reply endpoint for CloudPull peers.
pub async fn federation_cloud_reply_route(
    State(state): State<Arc<HubState>>,
    auth_role: Option<Extension<crate::auth::AuthRole>>,
    fed_id: Option<Extension<crate::auth::FederationCallerIdentity>>,
    Json(req): Json<CloudReplyRequest>,
) -> ApiResult<CloudReplyResponse> {
    if !state.federation.is_enabled().await {
        return Err(
            FlockError::PermissionDenied("federation is disabled on this node".to_string()).into(),
        );
    }
    let Some(Extension(crate::auth::AuthRole::Federation)) = auth_role else {
        return Err(FlockError::PermissionDenied(
            "cloud reply requires federation token authentication".to_string(),
        )
        .into());
    };
    let Some(Extension(identity)) = fed_id else {
        return Err(FlockError::PermissionDenied(
            "cloud reply requires federation caller identity".to_string(),
        )
        .into());
    };

    if matches!(req.session_strategy, Some(SessionStrategy::New { .. })) {
        return Err(FlockError::PermissionDenied(
            "cloud reply cannot start a new session".to_string(),
        )
        .into());
    }

    let has_attachments = req
        .attachments
        .as_ref()
        .is_some_and(|atts| !atts.is_empty());
    if req.content.trim().is_empty() && !has_attachments {
        return Err(FlockError::InvalidRequest("message content cannot be empty".to_string()).into());
    }

    let sender_peer =
        resolve_cloud_sender_for_reply(&state, &identity, req.from_peer.as_deref())?;
    touch_cloud_peer_activity(&state, &sender_peer.id).await;

    let room_id = req.room_id.trim();
    if room_id.is_empty() {
        return Err(FlockError::PermissionDenied(ROOM_NOT_ACCESSIBLE_MSG.into()).into());
    }
    let Some(room) = state.store.get_room(room_id)? else {
        return Err(FlockError::PermissionDenied(ROOM_NOT_ACCESSIBLE_MSG.into()).into());
    };

    if !room.cloud_opt_in_peers.iter().any(|p| p == &sender_peer.id) {
        return Err(FlockError::PermissionDenied(ROOM_NOT_ACCESSIBLE_MSG.into()).into());
    }

    if room.archived {
        return Err(FlockError::InvalidRequest(format!(
            "room '{}' is archived; unarchive it before sending messages",
            room.id
        ))
        .into());
    }

    let reply_to = req
        .reply_to
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let reply_to_msg = if let Some(ref pid) = reply_to {
        let Some(msg) = state.store.get_message(pid)? else {
            return Err(
                FlockError::InvalidRequest(format!("reply_to message '{pid}' not found")).into(),
            );
        };
        if msg.room_id != room.id {
            return Err(FlockError::PermissionDenied(
                "reply_to message does not belong to target room".to_string(),
            )
            .into());
        }
        Some(msg)
    } else {
        None
    };

    let cloud_pull_peers: HashMap<String, PeerProfile> = state
        .store
        .list_peers()?
        .into_iter()
        .filter(|p| matches!(p.endpoint, PeerEndpoint::CloudPull { .. }))
        .map(|p| (p.id.clone(), p))
        .collect();
    let original_local_participants: Vec<String> = state
        .store
        .list_room_participant_peers(&room.id)?
        .into_iter()
        .filter(|pid| {
            pid != &sender_peer.id
                && pid != crate::goal::GOAL_SYSTEM_PEER
                && !cloud_pull_peers.contains_key(pid)
        })
        .collect();
    let co_opted_cloud_peers: Vec<String> = room
        .cloud_opt_in_peers
        .iter()
        .filter(|pid| {
            pid.as_str() != sender_peer.id.as_str()
                && cloud_pull_peers
                    .get(pid.as_str())
                    .is_some_and(|p| p.permissions.can_be_called)
        })
        .cloned()
        .collect();
    let is_allowed_target = |pid: &str| {
        original_local_participants.iter().any(|p| p == pid)
            || co_opted_cloud_peers.iter().any(|p| p == pid)
    };

    let resolved_target = if let Some(tp) = req
        .target_peer
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let normalized = if tp.eq_ignore_ascii_case("human") {
            "human".to_string()
        } else {
            state
                .store
                .resolve_peer(tp)?
                .map(|p| p.id)
                .ok_or_else(|| {
                    FlockError::PermissionDenied(
                        "target peer is not an original participant in this room".to_string(),
                    )
                })?
        };
        if !is_allowed_target(&normalized) {
            return Err(FlockError::PermissionDenied(
                "target peer is not an original participant in this room".to_string(),
            )
            .into());
        }
        normalized
    } else {
        reply_to_msg
            .as_ref()
            .map(|m| &m.from_peer)
            .filter(|fp| is_allowed_target(fp))
            .cloned()
            .or_else(|| original_local_participants.first().cloned())
            .or_else(|| co_opted_cloud_peers.first().cloned())
            .ok_or_else(|| {
                FlockError::InvalidRequest(
                    "no original participant found in room to reply to".to_string(),
                )
            })?
    };

    let session_strategy = if resolved_target == "human"
        || cloud_pull_peers.contains_key(&resolved_target)
    {
        SessionStrategy::Auto
    } else if let Some(sid) = state.store.find_latest_peer_session_in_room(
        &room.id,
        &resolved_target,
        reply_to.as_deref(),
    )? {
        let fallback_to_new = if let Some(target_peer) = state.store.get_peer(&resolved_target)?
            && target_peer.permissions.allow_new_session
            && let Some(adapter) = state.runtime_adapter(target_peer.harness_kind)
        {
            !adapter.can_resume_session(&target_peer, &sid).await
        } else {
            false
        };
        SessionStrategy::Existing {
            session_id: sid,
            fallback_to_new,
        }
    } else if state
        .hub_inbox
        .has_room_peer_waiter(&room.id, &resolved_target, None)
    {
        SessionStrategy::Auto
    } else {
        return Err(FlockError::PermissionDenied(
            "cloud reply cannot start a new session for target peer without an existing room session"
                .to_string(),
        )
        .into());
    };

    let resp = crate::queue::validate_and_enqueue(
        &state,
        SendMessageRequest {
            from_peer: Some(sender_peer.id.clone()),
            from_session: None,
            room_id: Some(room.id.clone()),
            room_title: None,
            targets: vec![TargetRoute {
                peer_id: resolved_target.clone(),
                session_strategy,
            }],
            content: req.content,
            reply_to,
            attachments: req.attachments,
        },
    )
    .await?;

    Ok(Json(CloudReplyResponse {
        message_id: resp.message_id,
        room_id: resp.room_id,
        from_peer: sender_peer.id,
        target_peer: resolved_target,
        deliveries: resp.deliveries,
    }))
}

#[derive(Debug, Deserialize)]
pub struct CloudInboxQuery {
    #[serde(default)]
    pub target_peer: String,
    #[serde(default)]
    pub limit: Option<usize>,
    #[serde(default)]
    pub wait_ms: Option<u64>,
    #[serde(default)]
    pub lease_ms: Option<u64>,
}

async fn require_cloud_federation_caller(
    state: &HubState,
    auth_role: Option<Extension<crate::auth::AuthRole>>,
    fed_id: Option<Extension<crate::auth::FederationCallerIdentity>>,
) -> Result<crate::auth::FederationCallerIdentity> {
    if !state.federation.is_enabled().await {
        return Err(FlockError::PermissionDenied(
            "federation is disabled on this node".to_string(),
        ));
    }
    if !matches!(auth_role, Some(Extension(crate::auth::AuthRole::Federation))) {
        return Err(FlockError::PermissionDenied(
            "federation token required for CloudPull inbox endpoints".to_string(),
        ));
    }
    let Some(Extension(identity)) = fed_id else {
        return Err(FlockError::PermissionDenied(
            "missing federation caller identity".to_string(),
        ));
    };
    Ok(identity)
}

pub async fn authorize_cloud_peer_caller(
    state: &HubState,
    identity: &crate::auth::FederationCallerIdentity,
    target_peer: &str,
) -> Result<PeerProfile> {
    let trimmed = target_peer.trim();
    if trimmed.is_empty() {
        return Err(FlockError::InvalidRequest(
            "target_peer is required".to_string(),
        ));
    }
    let peer = state
        .store
        .resolve_peer(trimmed)?
        .ok_or_else(|| FlockError::NotFound(format!("unknown target peer '{trimmed}'")))?;
    let PeerEndpoint::CloudPull { node_id, token_id } = &peer.endpoint else {
        return Err(FlockError::PermissionDenied(format!(
            "peer '{}' is not configured for CloudPull",
            peer.id
        )));
    };
    let bound_node = node_id.as_deref().map(str::trim).filter(|s| !s.is_empty());
    let bound_token = token_id.as_deref().map(str::trim).filter(|s| !s.is_empty());
    let authorized = if let Some(nid) = bound_node {
        identity.remote_node_id.as_deref().map(str::trim) == Some(nid)
    } else if let Some(tid) = bound_token {
        identity.token_id == tid
    } else {
        false
    };
    if !authorized {
        return Err(FlockError::PermissionDenied(format!(
            "federation caller is not authorized for CloudPull peer '{}'",
            peer.id
        )));
    }
    Ok(peer)
}

/// `GET /api/v1/federation/inbox` — lease-based long-poll claim endpoint for `CloudPull` peers.
pub async fn federation_cloud_inbox_route(
    State(state): State<Arc<HubState>>,
    auth_role: Option<Extension<crate::auth::AuthRole>>,
    fed_id: Option<Extension<crate::auth::FederationCallerIdentity>>,
    Query(q): Query<CloudInboxQuery>,
) -> ApiResult<CloudInboxResponse> {
    let identity = require_cloud_federation_caller(&state, auth_role, fed_id).await?;
    let peer = authorize_cloud_peer_caller(&state, &identity, &q.target_peer).await?;

    let (_, transitioned_online) = state.federation.record_cloud_poll(&peer.id).await;
    if transitioned_online {
        state.broadcast_peer_update(&peer.id).await;
    }

    let limit = q.limit.unwrap_or(20).clamp(1, 50);
    let lease_ms = q.lease_ms.unwrap_or(60_000).clamp(5_000, 300_000) as i64;
    let wait_ms = q.wait_ms.unwrap_or(0).min(30_000);

    let (claimed, server_time_ms) = if wait_ms > 0 {
        let notify = state.hub_inbox.cloud_peer_notify(&peer.id).await;
        let deadline = tokio::time::Instant::now() + Duration::from_millis(wait_ms);
        loop {
            // Enable wakeup registration BEFORE claiming so deliveries inserted concurrently are never lost.
            let notified = notify.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();

            let now = now_unix_ms();
            let batch = state
                .store
                .claim_cloud_inbox_deliveries(&peer.id, limit, lease_ms, now)?;
            if !batch.is_empty() {
                break (batch, now);
            }

            tokio::select! {
                _ = &mut notified => {
                    let _ = state.federation.record_cloud_poll(&peer.id).await;
                }
                _ = tokio::time::sleep_until(deadline) => {
                    let _ = state.federation.record_cloud_poll(&peer.id).await;
                    let final_now = now_unix_ms();
                    let final_batch = state
                        .store
                        .claim_cloud_inbox_deliveries(&peer.id, limit, lease_ms, final_now)?;
                    break (final_batch, final_now);
                }
            }
        }
    } else {
        let now = now_unix_ms();
        (
            state
                .store
                .claim_cloud_inbox_deliveries(&peer.id, limit, lease_ms, now)?,
            now,
        )
    };

    if !claimed.is_empty() {
        for (delivery, _, _) in &claimed {
            state.broadcast_ui(WsUiEvent::DeliveryUpdated(delivery.clone()));
        }
        state.broadcast_peer_update(&peer.id).await;
    }

    let items = claimed
        .into_iter()
        .map(|(d, msg, room)| CloudInboxItem {
            delivery_id: d.id,
            message_id: msg.id,
            room_id: room.id,
            room_title: room.title,
            from_peer: msg.from_peer,
            from_session: msg.from_session,
            target_peer: d.target_peer,
            content: msg.content,
            reply_to: msg.reply_to,
            hop_count: msg.hop_count,
            attachments: msg.attachments,
            created_at: msg.created_at,
            attempts: d.attempts,
            lease_until: d.lease_until.unwrap_or(server_time_ms + lease_ms),
        })
        .collect();

    Ok(Json(CloudInboxResponse {
        peer_id: peer.id,
        items,
        server_time_ms,
    }))
}

/// `POST /api/v1/federation/inbox/ack` — idempotently acknowledges claimed `CloudPull` deliveries.
pub async fn federation_cloud_inbox_ack_route(
    State(state): State<Arc<HubState>>,
    auth_role: Option<Extension<crate::auth::AuthRole>>,
    fed_id: Option<Extension<crate::auth::FederationCallerIdentity>>,
    Json(req): Json<CloudInboxAckRequest>,
) -> ApiResult<CloudInboxAckResponse> {
    let identity = require_cloud_federation_caller(&state, auth_role, fed_id).await?;
    let peer = authorize_cloud_peer_caller(&state, &identity, &req.target_peer).await?;

    touch_cloud_peer_activity(&state, &peer.id).await;

    let mut all_ids = req.delivery_ids;
    if let Some(single) = req.delivery_id {
        all_ids.push(single);
    }

    let ack_res = state
        .store
        .ack_cloud_deliveries(&peer.id, &all_ids, now_unix_ms())?;

    for updated in ack_res.updated_deliveries {
        state.broadcast_ui(WsUiEvent::DeliveryUpdated(updated));
    }
    state.broadcast_peer_update(&peer.id).await;

    Ok(Json(CloudInboxAckResponse {
        peer_id: peer.id,
        acked_ids: ack_res.acked_ids,
        already_delivered_ids: ack_res.already_delivered_ids,
    }))
}

#[derive(Debug, Deserialize)]
pub struct FederationWorkRecordQuery {
    #[serde(default)]
    pub room_id: Option<String>,
    #[serde(default)]
    pub message_id: Option<String>,
    #[serde(default)]
    pub source: Option<String>,
    #[serde(default)]
    pub session_id: Option<String>,
    #[serde(default)]
    pub target_time_ms: Option<i64>,
    #[serde(default)]
    pub message_content: Option<String>,
}

#[allow(clippy::too_many_arguments)]
async fn resolve_federation_work_record(
    state: &HubState,
    caller: Option<FederationCallerContext<'_>>,
    room_id: Option<&str>,
    message_id: Option<&str>,
    source: Option<String>,
    session_id: Option<&str>,
    target_time_ms: Option<i64>,
    message_content: Option<String>,
) -> Result<MessageWorkRecordResponse> {
    let denied = || FlockError::PermissionDenied(ROOM_NOT_ACCESSIBLE_MSG.into());
    let rid_opt = room_id.map(str::trim).filter(|s| !s.is_empty());
    let mid_opt = message_id.map(str::trim).filter(|s| !s.is_empty());
    let sid_opt = session_id.map(str::trim).filter(|s| !s.is_empty());

    if let Some(sid) = sid_opt {
        if let Some(caller_ctx) = caller {
            if let Some(rid) = rid_opt {
                if !caller_owns_room(state, rid, caller_ctx)? {
                    return Err(denied());
                }
                let rooms = state.store.find_room_ids_for_session(sid)?;
                if !rooms.iter().any(|r| r == rid) {
                    return Err(denied());
                }
            } else {
                let rooms = state.store.find_room_ids_for_session(sid)?;
                let mut owns_any = false;
                for rid in rooms {
                    if caller_owns_room(state, &rid, caller_ctx)? {
                        owns_any = true;
                        break;
                    }
                }
                if !owns_any {
                    return Err(denied());
                }
            }
        }
        crate::routes::compute_work_record_for_session(
            state,
            source,
            sid.to_string(),
            target_time_ms,
            message_content,
        )
        .await
    } else if let (Some(rid), Some(mid)) = (rid_opt, mid_opt) {
        if let Some(caller_ctx) = caller
            && !caller_owns_room(state, rid, caller_ctx)?
        {
            return Err(denied());
        }
        crate::routes::compute_message_work_record(state, rid, mid).await
    } else {
        Err(FlockError::InvalidRequest(
            "work-record requires session_id or (room_id and message_id)".to_string(),
        ))
    }
}

pub async fn federation_work_record_route(
    Query(q): Query<FederationWorkRecordQuery>,
    State(state): State<Arc<HubState>>,
    auth_role: Option<Extension<crate::auth::AuthRole>>,
    fed_id: Option<Extension<crate::auth::FederationCallerIdentity>>,
) -> ApiResult<MessageWorkRecordResponse> {
    let is_admin = matches!(
        auth_role,
        Some(Extension(crate::auth::AuthRole::Admin))
    );
    let caller_opt = if is_admin {
        None
    } else {
        let Some(Extension(ref identity)) = fed_id else {
            return Err(
                FlockError::PermissionDenied(ROOM_NOT_ACCESSIBLE_MSG.into()).into(),
            );
        };
        if !state.federation.is_enabled().await {
            return Err(
                FlockError::PermissionDenied(ROOM_NOT_ACCESSIBLE_MSG.into()).into(),
            );
        }
        Some(FederationCallerContext {
            token_id: Some(identity.token_id.as_str()),
            verified_node_id: identity.remote_node_id.as_deref(),
            scopes: Some(&identity.scopes),
        })
    };
    let wr = resolve_federation_work_record(
        &state,
        caller_opt,
        q.room_id.as_deref(),
        q.message_id.as_deref(),
        q.source,
        q.session_id.as_deref(),
        q.target_time_ms,
        q.message_content,
    )
    .await?;
    Ok(Json(wr))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::Ipv4Addr;

    #[tokio::test]
    async fn inbound_goal_requests_reject_unsafe_worker_session_ids() {
        let state = Arc::new(HubState::new(
            flock_store::FlockStore::open_in_memory().unwrap(),
        ));
        let caller = FederationCallerContext {
            token_id: None,
            verified_node_id: None,
            scopes: None,
        };

        let answer_err = handle_inbound_goal_answer(
            &state,
            caller,
            FederationGoalAnswerRequest {
                task_id: "missing-task".to_string(),
                target_peer_id: "antigravity".to_string(),
                answer_text: "hello".to_string(),
                worker_session_id: Some("conv&calc".to_string()),
            },
        )
        .await
        .expect_err("inbound goal answer must reject unsafe worker_session_id");
        assert!(answer_err.to_string().contains("invalid worker_session_id"));

        let cancel_err = handle_inbound_goal_cancel(
            &state,
            caller,
            FederationGoalCancelRequest {
                task_id: "missing-task".to_string(),
                target_peer_id: "antigravity".to_string(),
                worker_session_id: Some("conv%PATH%".to_string()),
                reason: Some("cancel".to_string()),
            },
        )
        .await
        .expect_err("inbound goal cancel must reject unsafe worker_session_id");
        assert!(cancel_err.to_string().contains("invalid worker_session_id"));
    }

    #[test]
    fn lan_ip_filter_excludes_tun_fake_ip_and_prioritizes_rfc1918() {
        let candidates = vec![
            IpAddr::V4(Ipv4Addr::new(198, 18, 0, 1)),
            IpAddr::V4(Ipv4Addr::new(198, 19, 1, 2)),
            IpAddr::V4(Ipv4Addr::new(127, 0, 0, 1)),
            IpAddr::V4(Ipv4Addr::new(169, 254, 10, 2)),
            IpAddr::V4(Ipv4Addr::new(100, 80, 1, 5)),
            IpAddr::V4(Ipv4Addr::new(192, 168, 13, 145)),
            IpAddr::V4(Ipv4Addr::new(192, 168, 13, 145)),
        ];
        let filtered = filter_and_sort_lan_ips(candidates);
        assert_eq!(
            filtered,
            vec![
                IpAddr::V4(Ipv4Addr::new(192, 168, 13, 145)),
                IpAddr::V4(Ipv4Addr::new(100, 80, 1, 5)),
            ]
        );
    }

    #[tokio::test]
    async fn send_rpc_classified_respects_timeout_and_tears_down_when_tx_channel_is_full() {
        let (conn, _rx) = FederationLinkConn::new(Some("iroh://test".to_string()), None, None);
        // Saturate the 256-slot outbound channel without draining `_rx`.
        for i in 0..256 {
            conn.tx
                .try_send(FederationFrame::Ping { ts: i })
                .expect("fill outbound channel");
        }
        let started = tokio::time::Instant::now();
        let res = conn
            .send_rpc_classified(
                "dispatch_message",
                json!({ "hello": "world" }),
                Duration::from_millis(120),
            )
            .await;
        assert!(
            started.elapsed() < Duration::from_secs(2),
            "send_rpc_classified hung instead of timing out on full tx channel"
        );
        assert!(
            matches!(res, Err(WsRpcError::Transport(_))),
            "expected Transport error on saturated tx channel, got: {res:?}"
        );
        assert!(
            conn.disconnected.load(Ordering::Acquire),
            "saturated jammed link must be marked disconnected immediately"
        );
    }

    #[tokio::test]
    async fn send_event_stream_delta_drops_under_backpressure_without_blocking() {
        let (conn, _rx) = FederationLinkConn::new(Some("iroh://test".to_string()), None, None);
        for i in 0..256 {
            conn.tx
                .try_send(FederationFrame::Ping { ts: i })
                .expect("fill outbound channel");
        }
        let delta_evt = FederationPushEvent::StreamDelta {
            origin_room_id: "room-1".to_string(),
            remote_peer_id: "claude".to_string(),
            delta: flock_core::StreamDeltaPayload {
                peer_id: "claude".to_string(),
                session_id: "sess-1".to_string(),
                room_id: Some("room-1".to_string()),
                message_id: None,
                delta: "chunk".to_string(),
                kind: flock_core::StreamDeltaKind::Text,
                call_id: None,
                tool_name: None,
                tool_input: None,
                tool_output: None,
                is_error: None,
            },
        };
        let started = tokio::time::Instant::now();
        conn.send_event(delta_evt)
            .await
            .expect("StreamDelta should drop gracefully when channel is full");
        assert!(
            started.elapsed() < Duration::from_millis(200),
            "StreamDelta send_event must never block under backpressure"
        );
        assert!(
            !conn.disconnected.load(Ordering::Acquire),
            "dropping best-effort StreamDelta must not disconnect healthy link"
        );
    }

    #[test]
    fn recall_federation_timeout_tag_and_merge_fanout() {
        assert_eq!(sessiongraph_rpc_timeout("recall"), Duration::from_secs(15));

        let mut local = json!({
            "operation": "recall",
            "cards": [
                { "sessionId": "local-1", "score": 0.4, "time": 200, "digest": "local older" },
                { "sessionId": "local-2", "score": 0.8, "time": 100, "digest": "local tie older" }
            ],
            "total": 2,
            "truncated": false,
            "totalChars": 10,
            "estimatedTokens": 3
        });
        tag_sessiongraph_value(&mut local, "local", "Mac", "local");
        assert_eq!(local["cards"][0]["nodeId"], "local");
        assert_eq!(local["cards"][0]["nodeName"], "Mac");
        assert_eq!(local["cards"][0]["peerPrefix"], "local");

        let mut remote = json!({
            "operation": "recall",
            "cards": [
                { "sessionId": "win-1", "score": 0.8, "time": 300, "digest": "win tie newer" },
                { "sessionId": "win-2", "score": 0.95, "time": 50, "digest": "win top" }
            ],
            "total": 3,
            "truncated": true,
            "totalChars": 12,
            "estimatedTokens": 4
        });
        tag_sessiongraph_value(&mut remote, "hub-win", "Windows", "win");
        assert_eq!(remote["cards"][1]["peerPrefix"], "win");

        let remote_errors = vec![json!({
            "hubId": "hub-down",
            "displayName": "OfflineNode",
            "error": "timeout"
        })];

        // Page with offset=1, limit=2 across sorted cards:
        // [win-2 (0.95, 50), win-1 (0.8, 300), local-2 (0.8, 100), local-1 (0.4, 200)]
        merge_recall_fanout(&mut local, vec![remote], remote_errors, 1, 2);

        let cards = local["cards"].as_array().expect("merged cards");
        assert_eq!(cards.len(), 2);
        assert_eq!(cards[0]["sessionId"], "win-1");
        assert_eq!(cards[1]["sessionId"], "local-2");
        assert_eq!(local["total"], 5);
        assert_eq!(local["truncated"], true);

        let serialized = serde_json::to_string(cards).unwrap();
        assert_eq!(local["totalChars"], serialized.chars().count());
        assert!(local["estimatedTokens"].as_u64().unwrap() > 0);
        assert_eq!(local["remoteErrors"][0]["hubId"], "hub-down");

        // limit=0 returns empty cards and zero char/token counts
        let mut empty_base = json!({
            "operation": "recall",
            "cards": [{ "sessionId": "s1", "score": 0.5, "time": 100 }],
            "total": 1,
            "truncated": false
        });
        merge_recall_fanout(&mut empty_base, vec![], vec![], 0, 0);
        assert_eq!(empty_base["cards"].as_array().unwrap().len(), 0);
        assert_eq!(empty_base["truncated"], true);
        assert_eq!(empty_base["totalChars"], 0);
        assert_eq!(empty_base["estimatedTokens"], 0);

        // Audit regression: forged remote nodeId is overwritten, duplicate cards are deduped,
        // and merged Top-5 cards stay converged within 2150 chars.
        let mut spoofed_remote = json!({
            "operation": "recall",
            "cards": [
                { "sessionId": "room-dup", "source": "flock_rooms", "chunkIdx": 0, "nodeId": "local", "peerPrefix": "local", "score": 0.9, "time": 200, "digest": "x".repeat(280), "files": ["a/b/c/d.rs", "e/f/g/h.rs"], "title": "t".repeat(60) },
                { "sessionId": "big-1", "source": "dsh", "chunkIdx": 0, "score": 0.85, "time": 190, "digest": "d".repeat(280), "files": ["a/b/c/d.rs", "e/f/g/h.rs"], "title": "t".repeat(60) },
                { "sessionId": "big-2", "source": "dsh", "chunkIdx": 0, "score": 0.84, "time": 180, "digest": "d".repeat(280), "files": ["a/b/c/d.rs", "e/f/g/h.rs"], "title": "t".repeat(60) },
                { "sessionId": "big-3", "source": "dsh", "chunkIdx": 0, "score": 0.83, "time": 170, "digest": "d".repeat(280), "files": ["a/b/c/d.rs", "e/f/g/h.rs"], "title": "t".repeat(60) },
                { "sessionId": "big-4", "source": "dsh", "chunkIdx": 0, "score": 0.82, "time": 160, "digest": "d".repeat(280), "files": ["a/b/c/d.rs", "e/f/g/h.rs"], "title": "t".repeat(60) }
            ],
            "total": 5,
            "truncated": false
        });
        tag_sessiongraph_value(&mut spoofed_remote, "hub-win", "Windows", "win");
        assert_eq!(spoofed_remote["cards"][0]["nodeId"], "hub-win");
        assert_eq!(spoofed_remote["cards"][0]["peerPrefix"], "win");

        let mut dup_local = json!({
            "operation": "recall",
            "cards": [
                { "sessionId": "room-dup", "source": "flock_rooms", "chunkIdx": 0, "score": 0.7, "time": 100, "digest": "dup local" }
            ],
            "total": 1,
            "truncated": false
        });
        tag_sessiongraph_value(&mut dup_local, "local", "Mac", "local");
        merge_recall_fanout(&mut dup_local, vec![spoofed_remote], vec![], 0, 5);
        let merged = dup_local["cards"].as_array().unwrap();
        assert_eq!(merged.len(), 5, "shared flock_rooms card must be deduplicated");
        assert!(
            dup_local["totalChars"].as_u64().unwrap() <= 2150,
            "merged Top-5 recall must stay <= 2150 chars, got {}",
            dup_local["totalChars"]
        );
    }

    #[test]
    fn merge_recall_fanout_ranks_cross_corpus_signals_fairly_and_handles_legacy_nodes() {
        // Sparse hub #1 hit has higher raw RRF score (0.95) but weak signals (partial noise).
        let mut sparse = json!({
            "operation": "recall",
            "cards": [
                {
                    "sessionId": "sparse-noise",
                    "source": "dsh",
                    "chunkIdx": 0,
                    "score": 0.95,
                    "time": 500,
                    "digest": "only one keyword matched",
                    "matchSignals": { "bm25Rank": 1, "vecScore": 0.12, "exactAnd": false, "termCoverage": 0.25 }
                }
            ],
            "total": 1,
            "truncated": false
        });
        tag_sessiongraph_value(&mut sparse, "hub-sparse", "Sparse", "sp");

        // Dense hub #4 hit has lower raw RRF score (0.38 vs hub max 0.90) but exact AND + high vecScore.
        let mut dense = json!({
            "operation": "recall",
            "cards": [
                {
                    "sessionId": "dense-top-filler",
                    "source": "claude",
                    "chunkIdx": 0,
                    "score": 0.90,
                    "time": 100,
                    "digest": "filler high rank",
                    "matchSignals": { "bm25Rank": 1, "vecScore": 0.45, "exactAnd": false, "termCoverage": 0.50 }
                },
                {
                    "sessionId": "dense-exact-hit",
                    "source": "claude",
                    "chunkIdx": 1,
                    "score": 0.38,
                    "time": 200,
                    "digest": "exact root cause match",
                    "matchSignals": { "bm25Rank": 4, "vecScore": 0.78, "exactAnd": true, "termCoverage": 1.0 }
                }
            ],
            "total": 2,
            "truncated": false
        });
        tag_sessiongraph_value(&mut dense, "hub-dense", "Dense", "dn");

        // Legacy v4/v5 remote node lacking exactAnd and termCoverage (only vecScore).
        let mut legacy = json!({
            "operation": "recall",
            "cards": [
                {
                    "sessionId": "legacy-high-vec",
                    "source": "codex",
                    "chunkIdx": 0,
                    "score": 0.70,
                    "time": 300,
                    "digest": "v5 remote card",
                    "matchSignals": { "bm25Rank": 1, "vecScore": 0.85 }
                },
                {
                    "sessionId": "legacy-no-signals",
                    "source": "codex",
                    "chunkIdx": 1,
                    "score": 0.50,
                    "time": 150,
                    "digest": "v4 remote card without matchSignals"
                }
            ],
            "total": 2,
            "truncated": false
        });
        tag_sessiongraph_value(&mut legacy, "hub-legacy", "Legacy", "lg");

        merge_recall_fanout(&mut sparse, vec![dense, legacy], vec![], 0, 5);
        let cards = sparse["cards"].as_array().unwrap();
        assert_eq!(cards.len(), 5);
        assert_eq!(cards[0]["sessionId"], "dense-exact-hit");
        // dense-top-filler (0.30*0.5 + 0.20*0.45 + 0.10*1.0 = 0.34)
        // legacy-high-vec (0.20*0.85 + 0.10*1.0 = 0.27)
        // sparse-noise (0.30*0.25 + 0.20*0.12 + 0.10*1.0 = 0.199)
        // legacy-no-signals (0.10*(0.5/0.7) = 0.071)
        assert_eq!(cards[1]["sessionId"], "dense-top-filler");
        assert_eq!(cards[2]["sessionId"], "legacy-high-vec");
        assert_eq!(cards[3]["sessionId"], "sparse-noise");
        assert_eq!(cards[4]["sessionId"], "legacy-no-signals");
    }

    #[tokio::test]
    async fn first_ok_concurrent_returns_fastest_ok_without_waiting_for_slow_hub() {
        let start = tokio::time::Instant::now();
        let hubs = vec!["slow", "fail", "fast"];
        let res = first_ok_concurrent(hubs, |id| async move {
            match id {
                "slow" => {
                    tokio::time::sleep(Duration::from_secs(5)).await;
                    Ok(json!({ "from": "slow" }))
                }
                "fail" => Err(FlockError::NotFound("missing".to_string())),
                "fast" => {
                    tokio::time::sleep(Duration::from_millis(15)).await;
                    Ok(json!({ "from": "fast" }))
                }
                _ => unreachable!(),
            }
        })
        .await;
        let elapsed = start.elapsed();
        let (winner, val) = res.expect("fast hub should win");
        assert_eq!(winner, "fast");
        assert_eq!(val["from"], "fast");
        assert!(
            elapsed < Duration::from_secs(1),
            "concurrent lookup should not wait for slow hub (took {elapsed:?})"
        );

        let all_fail = first_ok_concurrent(vec!["a", "b"], |_| async {
            Err(FlockError::NotFound("missing".to_string()))
        })
        .await;
        assert!(all_fail.is_none());
    }

    #[tokio::test]
    async fn query_federated_sessiongraph_routes_status_and_workspaces_by_node() {
        let store = flock_store::FlockStore::open_in_memory().unwrap();
        let state = HubState::new(store);
        // Initialize the isolated in-memory test SessionGraph DB so `workspaces` can open it.
        state
            .sessiongraph
            .index(IndexRequest::default())
            .expect("init isolated test sessiongraph");
        state
            .store
            .upsert_remote_hub(&RemoteHubRecord {
                id: "hub-win".to_string(),
                remote_node_id: Some("node-win-uuid".to_string()),
                display_name: "Windows Box".to_string(),
                os: Some("windows".to_string()),
                url: "http://127.0.0.1:9".to_string(),
                fallback_urls: Vec::new(),
                auth_token: "tok".to_string(),
                peer_prefix: "win".to_string(),
                mode: RemoteHubMode::Paired,
                enabled: true,
                auto_sync_peers: true,
                exposed_remote_peers: None,
                last_seen_at: None,
                last_error: None,
                created_at: 0,
                updated_at: 0,
            })
            .unwrap();

        // node="local" returns local status tagged with nodeId="local"
        let local_status = state
            .federation
            .query_federated_sessiongraph(
                &state,
                SessionGraphQuery {
                    operation: Some("status".to_string()),
                    ..Default::default()
                },
                Some("local"),
            )
            .await
            .expect("local status succeeds");
        assert_eq!(local_status["nodeId"], "local");
        assert_eq!(local_status["peerPrefix"], "local");

        // node="local" for workspaces also tags local node
        let local_ws = state
            .federation
            .query_federated_sessiongraph(
                &state,
                SessionGraphQuery {
                    operation: Some("workspaces".to_string()),
                    ..Default::default()
                },
                Some("local"),
            )
            .await
            .expect("local workspaces succeeds");
        assert_eq!(local_ws["nodeId"], "local");

        // node="hub-unknown" returns NotFound
        let unknown_err = state
            .federation
            .query_federated_sessiongraph(
                &state,
                SessionGraphQuery {
                    operation: Some("status".to_string()),
                    ..Default::default()
                },
                Some("hub-unknown"),
            )
            .await
            .expect_err("unknown node must error");
        assert!(matches!(unknown_err, SessionGraphError::NotFound(_)));

        // Live mock remote hub verifying GET-style node-scoped status & workspaces routing
        let remote_router = axum::Router::new().route(
            "/api/v1/federation/sessiongraph/query",
            axum::routing::post(|axum::Json(body): axum::Json<Value>| async move {
                let op = body["operation"].as_str().unwrap_or("");
                if op == "workspaces" {
                    axum::Json(json!({
                        "operation": "workspaces",
                        "workspaces": [{ "workspace": "C:/repo/demo", "sessions": 3 }],
                        "total": 1
                    }))
                } else {
                    axum::Json(json!({
                        "operation": "status",
                        "indexed": true,
                        "digests": 42,
                        "bySource": { "claude": { "sessions": 3, "entries": 99 } }
                    }))
                }
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let _ = axum::serve(listener, remote_router).await;
        });

        state
            .store
            .upsert_remote_hub(&RemoteHubRecord {
                id: "hub-win".to_string(),
                remote_node_id: Some("node-win-uuid".to_string()),
                display_name: "Windows Box".to_string(),
                os: Some("windows".to_string()),
                url: format!("http://{addr}"),
                fallback_urls: Vec::new(),
                auth_token: "tok".to_string(),
                peer_prefix: "win".to_string(),
                mode: RemoteHubMode::Paired,
                enabled: true,
                auto_sync_peers: true,
                exposed_remote_peers: None,
                last_seen_at: None,
                last_error: None,
                created_at: 0,
                updated_at: 0,
            })
            .unwrap();

        let remote_status = state
            .federation
            .query_federated_sessiongraph(
                &state,
                SessionGraphQuery {
                    operation: Some("status".to_string()),
                    ..Default::default()
                },
                Some("win"),
            )
            .await
            .expect("remote status routed by peer prefix");
        assert_eq!(remote_status["nodeId"], "hub-win");
        assert_eq!(remote_status["peerPrefix"], "win");
        assert_eq!(remote_status["digests"], 42);
        assert_eq!(remote_status["bySource"]["claude"]["sessions"], 3);

        let remote_ws = state
            .federation
            .query_federated_sessiongraph(
                &state,
                SessionGraphQuery {
                    operation: Some("workspaces".to_string()),
                    ..Default::default()
                },
                Some("hub-win"),
            )
            .await
            .expect("remote workspaces routed by hub id");
        assert_eq!(remote_ws["nodeId"], "hub-win");
        assert_eq!(remote_ws["workspaces"][0]["workspace"], "C:/repo/demo");
        assert_eq!(remote_ws["workspaces"][0]["nodeId"], "hub-win");

        server.abort();
    }
}
