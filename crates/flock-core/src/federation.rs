use crate::adapter::InboundMode;
use crate::fs_util::atomic_write_bytes;
use crate::types::{
    ChatMessage, GoalTaskStatus, HarnessKind, SessionFilter, SessionStrategy,
};
use crate::wire::StreamDeltaPayload;
use crate::{FlockError, Result};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::path::Path;
use uuid::Uuid;

/// Default UDP discovery port for LAN auto-discovery beacons.
pub const DEFAULT_DISCOVERY_PORT: u16 = 47201;

/// Returns the configured LAN UDP discovery port (`FLOCK_DISCOVERY_PORT` or `47201`).
pub fn flock_discovery_port() -> u16 {
    std::env::var("FLOCK_DISCOVERY_PORT")
        .ok()
        .and_then(|raw| raw.trim().parse::<u16>().ok())
        .filter(|&p| p > 0)
        .unwrap_or(DEFAULT_DISCOVERY_PORT)
}

/// Generates a high-entropy federation share token prefixed with `flk_fed_`.
pub fn generate_federation_token() -> String {
    let a = Uuid::new_v4().simple().to_string();
    let b = Uuid::new_v4().simple().to_string();
    format!("flk_fed_{a}{b}")
}

/// Generates a 6-digit numeric verification code for LAN consent pairing.
pub fn generate_verification_code() -> String {
    let raw = Uuid::new_v4().as_u128();
    let code = (raw % 900_000) + 100_000;
    format!("{code:06}")
}

/// Produces a redacted preview of a federation token (never exposing the secret body).
pub fn redact_token_preview(token: &str) -> String {
    let trimmed = token.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    let chars: Vec<char> = trimmed.chars().collect();
    if chars.len() <= 12 {
        return "***".to_string();
    }
    let prefix: String = chars.iter().take(10).collect();
    let suffix: String = chars.iter().skip(chars.len() - 4).collect();
    format!("{prefix}...{suffix}")
}

/// Resolves the default human-friendly machine display name.
pub fn default_node_display_name() -> String {
    for key in ["COMPUTERNAME", "HOSTNAME"] {
        if let Ok(val) = std::env::var(key) {
            let trimmed = val.trim();
            if !trimmed.is_empty() {
                return trimmed.to_string();
            }
        }
    }
    if let Ok(output) = std::process::Command::new("hostname").output()
        && output.status.success()
    {
        let raw = String::from_utf8_lossy(&output.stdout).trim().to_string();
        if !raw.is_empty() {
            return raw.strip_suffix(".local").unwrap_or(&raw).to_string();
        }
    }
    format!("flock-{}", std::env::consts::OS)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FederationListenMode {
    /// Bind `127.0.0.1:<port>` only (works with local frp/Cloudflare Tunnel/SSH `-L`).
    #[default]
    LoopbackOnly,
    /// Bind `0.0.0.0:<port>` so LAN machines can connect directly.
    LanAllInterfaces,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FederationInboundToken {
    pub id: String,
    pub label: String,
    pub token: String,
    pub created_at: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remote_node_id: Option<String>,
    #[serde(default)]
    pub scopes: Vec<String>,
}

impl FederationInboundToken {
    pub fn to_summary(&self) -> FederationInboundTokenSummary {
        FederationInboundTokenSummary {
            id: self.id.clone(),
            label: self.label.clone(),
            token_preview: redact_token_preview(&self.token),
            created_at: self.created_at,
            remote_node_id: self.remote_node_id.clone(),
            scopes: self.scopes.clone(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FederationInboundTokenSummary {
    pub id: String,
    pub label: String,
    pub token_preview: String,
    pub created_at: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remote_node_id: Option<String>,
    #[serde(default)]
    pub scopes: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FederationConfig {
    pub node_id: String,
    pub display_name: String,
    #[serde(default)]
    pub enabled: bool,
    #[serde(default)]
    pub listen_mode: FederationListenMode,
    #[serde(default = "default_true_bool")]
    pub discoverable: bool,
    #[serde(default = "default_true_bool")]
    pub allow_lan_pairing: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub external_url: Option<String>,
    #[serde(default)]
    pub allowed_hosts: Vec<String>,
    #[serde(default)]
    pub allow_any_tunnel_host: bool,
    #[serde(default)]
    pub allow_remote_verify_cmd: bool,
    #[serde(default)]
    pub inbound_tokens: Vec<FederationInboundToken>,
}

fn default_true_bool() -> bool {
    true
}

impl Default for FederationConfig {
    fn default() -> Self {
        Self {
            node_id: format!("node-{}", Uuid::new_v4().simple()),
            display_name: default_node_display_name(),
            enabled: false,
            listen_mode: FederationListenMode::LoopbackOnly,
            discoverable: true,
            allow_lan_pairing: true,
            external_url: None,
            allowed_hosts: Vec::new(),
            allow_any_tunnel_host: false,
            allow_remote_verify_cmd: false,
            inbound_tokens: Vec::new(),
        }
    }
}

/// Redacted public view of [`FederationConfig`] safe for UI and API responses.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FederationConfigView {
    pub node_id: String,
    pub display_name: String,
    pub enabled: bool,
    pub listen_mode: FederationListenMode,
    pub discoverable: bool,
    pub allow_lan_pairing: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub external_url: Option<String>,
    #[serde(default)]
    pub allowed_hosts: Vec<String>,
    pub allow_any_tunnel_host: bool,
    pub allow_remote_verify_cmd: bool,
    pub inbound_tokens: Vec<FederationInboundTokenSummary>,
}

impl From<&FederationConfig> for FederationConfigView {
    fn from(cfg: &FederationConfig) -> Self {
        Self {
            node_id: cfg.node_id.clone(),
            display_name: cfg.display_name.clone(),
            enabled: cfg.enabled,
            listen_mode: cfg.listen_mode,
            discoverable: cfg.discoverable,
            allow_lan_pairing: cfg.allow_lan_pairing,
            external_url: cfg.external_url.clone(),
            allowed_hosts: cfg.allowed_hosts.clone(),
            allow_any_tunnel_host: cfg.allow_any_tunnel_host,
            allow_remote_verify_cmd: cfg.allow_remote_verify_cmd,
            inbound_tokens: cfg.inbound_tokens.iter().map(|t| t.to_summary()).collect(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RemoteHubMode {
    Paired,
    #[default]
    Manual,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RemoteHubRecord {
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remote_node_id: Option<String>,
    pub display_name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub os: Option<String>,
    pub url: String,
    #[serde(default)]
    pub fallback_urls: Vec<String>,
    pub auth_token: String,
    pub peer_prefix: String,
    #[serde(default)]
    pub mode: RemoteHubMode,
    #[serde(default = "default_true_bool")]
    pub enabled: bool,
    #[serde(default = "default_true_bool")]
    pub auto_sync_peers: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exposed_remote_peers: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_seen_at: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_error: Option<String>,
    pub created_at: i64,
    pub updated_at: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RemotePeerDescriptor {
    pub id: String,
    pub display_name: String,
    #[serde(default)]
    pub aliases: Vec<String>,
    pub harness_kind: HarnessKind,
    #[serde(default)]
    pub capabilities: Vec<String>,
    #[serde(default)]
    pub description: String,
    pub online: bool,
    #[serde(default)]
    pub inbound_mode: InboundMode,
    #[serde(default = "default_true_bool")]
    pub can_be_called: bool,
    #[serde(default)]
    pub active_sessions: usize,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RemoteHubSummary {
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remote_node_id: Option<String>,
    pub display_name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub os: Option<String>,
    pub url: String,
    #[serde(default)]
    pub fallback_urls: Vec<String>,
    pub has_token: bool,
    pub token_preview: String,
    pub peer_prefix: String,
    pub mode: RemoteHubMode,
    pub enabled: bool,
    pub auto_sync_peers: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exposed_remote_peers: Option<Vec<String>>,
    pub online: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub connected_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub latency_ms: Option<u64>,
    #[serde(default)]
    pub remote_peers: Vec<RemotePeerDescriptor>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_seen_at: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_error: Option<String>,
    pub created_at: i64,
    pub updated_at: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiscoveredLanNode {
    pub node_id: String,
    pub display_name: String,
    pub os: String,
    pub version: String,
    pub ip: String,
    pub port: u16,
    pub url: String,
    pub peer_count: usize,
    pub allow_pairing: bool,
    pub last_seen_at: i64,
    #[serde(default)]
    pub already_paired: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PairRequestStatus {
    #[default]
    Pending,
    Approved,
    Rejected,
    Expired,
}

impl PairRequestStatus {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Approved => "approved",
            Self::Rejected => "rejected",
            Self::Expired => "expired",
        }
    }

    pub fn parse_str(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "pending" => Some(Self::Pending),
            "approved" => Some(Self::Approved),
            "rejected" => Some(Self::Rejected),
            "expired" => Some(Self::Expired),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FederationPairRequest {
    pub request_id: String,
    pub from_node_id: String,
    pub from_name: String,
    pub from_os: String,
    pub from_url: String,
    pub from_ip: String,
    pub verification_code: String,
    pub status: PairRequestStatus,
    pub created_at: i64,
    pub expires_at: i64,
}

/// Internal DB record for pairing requests, including server-only secrets.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoredPairRequest {
    pub request: FederationPairRequest,
    pub callback_token: String,
    pub poll_secret: String,
    pub issued_token: Option<String>,
    pub token_consumed: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FederationStatusResponse {
    pub config: FederationConfigView,
    pub bind_addr: String,
    pub lan_urls: Vec<String>,
    pub discovery_port: u16,
    pub hubs: Vec<RemoteHubSummary>,
    pub discovered_lan_nodes: Vec<DiscoveredLanNode>,
    pub pending_pair_requests: Vec<FederationPairRequest>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bind_error: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FederationRoomLink {
    pub local_room_id: String,
    pub remote_hub_id: String,
    pub remote_room_id: String,
    pub remote_peer_id: String,
    pub local_peer_id: String,
    pub updated_at: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FederationGoalLink {
    pub local_task_id: String,
    pub local_goal_id: String,
    pub remote_hub_id: String,
    pub remote_room_id: String,
    pub remote_peer_id: String,
    pub local_peer_id: String,
    pub created_at: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FederationInboundTask {
    pub task_id: String,
    pub origin_node_id: String,
    pub origin_goal_id: String,
    pub origin_room_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub origin_callback_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub origin_callback_token: Option<String>,
    pub remote_peer_id: String,
    pub local_room_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worker_session_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace_path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verify_cmd: Option<String>,
    #[serde(default)]
    pub awaiting_input: bool,
    pub created_at: i64,
}

/// Sanitizes a user-supplied or node-derived peer prefix into a safe lowercase slug.
pub fn normalize_peer_prefix(raw: &str) -> String {
    let mut out = String::new();
    let mut prev_dash = false;
    for ch in raw.trim().to_ascii_lowercase().chars() {
        if ch.is_ascii_alphanumeric() || ch == '_' {
            out.push(ch);
            prev_dash = false;
        } else if (ch == '-' || ch.is_whitespace() || ch == '.') && !prev_dash && !out.is_empty() {
            out.push('-');
            prev_dash = true;
        }
        if out.len() >= 24 {
            break;
        }
    }
    let trimmed = out.trim_matches('-').to_string();
    if trimmed.is_empty() {
        "remote".to_string()
    } else {
        trimmed
    }
}

/// Validates that a remote hub URL uses `http://` or `https://` with a non-empty host.
pub fn is_valid_federation_url(raw: &str) -> bool {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.chars().any(char::is_whitespace) {
        return false;
    }
    let rest = if let Some(r) = trimmed.strip_prefix("http://") {
        r
    } else if let Some(r) = trimmed.strip_prefix("https://") {
        r
    } else {
        return false;
    };
    let host_part = rest.split('/').next().unwrap_or("");
    !host_part.is_empty() && !host_part.starts_with(':')
}

/// Normalizes a federation base URL (trim trailing `/`).
pub fn normalize_federation_url(raw: &str) -> String {
    raw.trim().trim_end_matches('/').to_string()
}

/// Loads [`FederationConfig`] from disk, generating and persisting defaults if absent.
pub fn load_federation_config(path: &Path) -> FederationConfig {
    if let Ok(bytes) = std::fs::read(path)
        && let Ok(mut cfg) = serde_json::from_slice::<FederationConfig>(&bytes)
    {
        if cfg.node_id.trim().is_empty() {
            cfg.node_id = format!("node-{}", Uuid::new_v4().simple());
        }
        if cfg.display_name.trim().is_empty() {
            cfg.display_name = default_node_display_name();
        }
        return cfg;
    }
    let cfg = FederationConfig::default();
    let _ = save_federation_config(path, &cfg);
    cfg
}

/// Persists [`FederationConfig`] atomically with `0600` permissions on Unix.
pub fn save_federation_config(path: &Path, cfg: &FederationConfig) -> Result<()> {
    let mut bytes = serde_json::to_vec_pretty(cfg)
        .map_err(|e| FlockError::Internal(format!("serialize federation config failed: {e}")))?;
    bytes.push(b'\n');
    atomic_write_bytes(path, &bytes, None, true)
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FederationNodeInfo {
    pub node_id: String,
    pub display_name: String,
    pub os: String,
    pub version: String,
    pub listen_mode: FederationListenMode,
    pub allow_lan_pairing: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub external_url: Option<String>,
    #[serde(default)]
    pub lan_urls: Vec<String>,
    pub peer_count: usize,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct UpdateFederationConfigRequest {
    #[serde(default)]
    pub display_name: Option<String>,
    #[serde(default)]
    pub enabled: Option<bool>,
    #[serde(default)]
    pub listen_mode: Option<FederationListenMode>,
    #[serde(default)]
    pub discoverable: Option<bool>,
    #[serde(default)]
    pub allow_lan_pairing: Option<bool>,
    #[serde(default)]
    pub external_url: Option<Option<String>>,
    #[serde(default)]
    pub allowed_hosts: Option<Vec<String>>,
    #[serde(default)]
    pub allow_any_tunnel_host: Option<bool>,
    #[serde(default)]
    pub allow_remote_verify_cmd: Option<bool>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CreateFederationTokenRequest {
    pub label: String,
    #[serde(default)]
    pub remote_node_id: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CreateFederationTokenResponse {
    pub summary: FederationInboundTokenSummary,
    pub token: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CreateRemoteHubRequest {
    pub display_name: String,
    pub url: String,
    #[serde(default)]
    pub fallback_urls: Vec<String>,
    pub auth_token: String,
    #[serde(default)]
    pub peer_prefix: Option<String>,
    #[serde(default = "default_true_bool")]
    pub enabled: bool,
    #[serde(default = "default_true_bool")]
    pub auto_sync_peers: bool,
    #[serde(default)]
    pub exposed_remote_peers: Option<Vec<String>>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct UpdateRemoteHubRequest {
    #[serde(default)]
    pub display_name: Option<String>,
    #[serde(default)]
    pub url: Option<String>,
    #[serde(default)]
    pub fallback_urls: Option<Vec<String>>,
    #[serde(default)]
    pub auth_token: Option<String>,
    #[serde(default)]
    pub peer_prefix: Option<String>,
    #[serde(default)]
    pub enabled: Option<bool>,
    #[serde(default)]
    pub auto_sync_peers: Option<bool>,
    #[serde(default)]
    pub exposed_remote_peers: Option<Option<Vec<String>>>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PairInitiateRequest {
    pub target_url: String,
    #[serde(default)]
    pub peer_prefix: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PairRequestPayload {
    pub from_node_id: String,
    pub from_name: String,
    pub from_os: String,
    pub from_url: String,
    #[serde(default)]
    pub callback_token: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PairRequestAck {
    pub request_id: String,
    pub verification_code: String,
    pub poll_secret: String,
    pub expires_at: i64,
    pub target_node_id: String,
    pub target_name: String,
    pub target_os: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PairStatusPollResponse {
    pub request_id: String,
    pub status: PairRequestStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub token: Option<String>,
    pub target_node_id: String,
    pub target_name: String,
    pub target_os: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FederationTestResult {
    pub ok: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub connected_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub latency_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub node_info: Option<FederationNodeInfo>,
    #[serde(default)]
    pub remote_peers: Vec<RemotePeerDescriptor>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum FederationFrame {
    Hello {
        node_id: String,
        display_name: String,
        os: String,
        version: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        callback_url: Option<String>,
        #[serde(default)]
        local_peers: Vec<RemotePeerDescriptor>,
    },
    Ping {
        ts: i64,
    },
    Pong {
        ts: i64,
    },
    RpcRequest {
        rpc_id: String,
        method: String,
        #[serde(default)]
        params: Value,
    },
    RpcResponse {
        rpc_id: String,
        ok: bool,
        #[serde(default)]
        result: Option<Value>,
        #[serde(default)]
        error: Option<String>,
    },
    Event {
        event: FederationPushEvent,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum FederationPushEvent {
    PeerReply {
        origin_room_id: String,
        remote_room_id: String,
        remote_peer_id: String,
        content: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        from_session: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reply_to: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        message: Option<ChatMessage>,
    },
    StreamDelta {
        origin_room_id: String,
        remote_peer_id: String,
        delta: StreamDeltaPayload,
    },
    GoalTaskReport {
        task_id: String,
        status: GoalTaskStatus,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        summary: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        question: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        verify_output: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        session_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        from_peer: Option<String>,
    },
    GoalTaskLeaseRenew {
        task_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        extend_secs: Option<u64>,
    },
    GoalTaskTurnFinished {
        task_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        session_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        output_text: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        error_text: Option<String>,
    },
    PeersSnapshot {
        node_id: String,
        #[serde(default)]
        peers: Vec<RemotePeerDescriptor>,
    },
}

/// RPC payload for `dispatch_message` between two federated hubs.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FederationDispatchRequest {
    pub origin_node_id: String,
    pub origin_room_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_room_id: Option<String>,
    pub origin_peer_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub origin_session: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub origin_room_title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub origin_callback_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub origin_callback_token: Option<String>,
    pub target_peer_id: String,
    #[serde(default)]
    pub session_strategy: SessionStrategy,
    pub content: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reply_to: Option<String>,
}

/// RPC payload for `list_sessions` between two federated hubs.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FederationListSessionsRequest {
    pub peer_id: String,
    #[serde(default)]
    pub filter: SessionFilter,
}

/// RPC payload for `goal_dispatch` between two federated hubs.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FederationGoalDispatchRequest {
    pub origin_node_id: String,
    pub origin_goal_id: String,
    pub origin_room_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub origin_callback_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub origin_callback_token: Option<String>,
    pub task_id: String,
    pub task_key: String,
    pub task_title: String,
    pub target_peer_id: String,
    pub workspace_path: String,
    pub prompt_text: String,
    pub lease_timeout_secs: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verify_cmd: Option<String>,
}

/// RPC payload for `goal_answer` between two federated hubs.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FederationGoalAnswerRequest {
    pub task_id: String,
    pub target_peer_id: String,
    pub answer_text: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worker_session_id: Option<String>,
}

/// RPC payload for `goal_cancel` between two federated hubs.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FederationGoalCancelRequest {
    pub task_id: String,
    pub target_peer_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worker_session_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn federation_token_generation_and_redaction() {
        let tok = generate_federation_token();
        assert!(tok.starts_with("flk_fed_"));
        assert!(tok.len() > 40);
        let preview = redact_token_preview(&tok);
        assert!(preview.starts_with("flk_fed_"));
        assert!(preview.contains("..."));
        assert!(!preview.contains(&tok[12..tok.len() - 6]));
        assert_eq!(redact_token_preview("short"), "***");
    }

    #[test]
    fn federation_frame_roundtrip() {
        let frame = FederationFrame::Event {
            event: FederationPushEvent::PeerReply {
                origin_room_id: "room-1".to_string(),
                remote_room_id: "room-2".to_string(),
                remote_peer_id: "claude".to_string(),
                content: "hello from windows".to_string(),
                from_session: Some("sess-9".to_string()),
                reply_to: None,
                message: None,
            },
        };
        let raw = serde_json::to_string(&frame).unwrap();
        let parsed: FederationFrame = serde_json::from_str(&raw).unwrap();
        match parsed {
            FederationFrame::Event {
                event:
                    FederationPushEvent::PeerReply {
                        origin_room_id,
                        content,
                        ..
                    },
            } => {
                assert_eq!(origin_room_id, "room-1");
                assert_eq!(content, "hello from windows");
            }
            other => panic!("unexpected frame: {other:?}"),
        }
    }
}
