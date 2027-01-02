use crate::adapter::InboundMode;
use crate::fs_util::atomic_write_bytes;
use crate::types::{
    Attachment, ChatMessage, DeliveryRecord, DeliveryStatus, GoalTaskStatus, HarnessKind, Room,
    SessionFilter, SessionStrategy,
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
    if let Ok(output) = crate::subprocess::background_command("hostname").output()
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

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum IrohRelayMode {
    /// Use iroh's default n0 public relay servers (zero-server out-of-the-box).
    #[default]
    Default,
    /// Use a user-configured custom iroh-relay server URL.
    Custom,
    /// Disable relay servers (direct IP / LAN paths only).
    Disabled,
}

impl IrohRelayMode {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Default => "default",
            Self::Custom => "custom",
            Self::Disabled => "disabled",
        }
    }

    pub fn parse_str(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "default" | "public" | "n0" => Some(Self::Default),
            "custom" => Some(Self::Custom),
            "disabled" | "none" | "off" => Some(Self::Disabled),
            _ => None,
        }
    }
}

/// Wildcard/full federation scope granting access to every federation endpoint and RPC method.
pub const FEDERATION_FULL: &str = "federation";
pub const INFO: &str = "federation:info";
pub const PEERS: &str = "federation:peers";
pub const SESSIONS: &str = "federation:sessions";
pub const SESSIONGRAPH: &str = "federation:sessiongraph";
pub const WORK_RECORD: &str = "federation:work_record";
pub const DISPATCH: &str = "federation:dispatch";
pub const PUSH: &str = "federation:push";
pub const GOALS: &str = "federation:goals";
pub const ROOMS_READ: &str = "federation:rooms:read";
pub const WS: &str = "federation:ws";
pub const CLOUD_INBOX: &str = "cloud:inbox";
pub const CLOUD_REPLY: &str = "cloud:reply";
pub const WORKSPACE_SEED: &str = "federation:workspace:seed";
pub const WORKSPACE_FETCH: &str = "federation:workspace:fetch";
pub const WORKSPACE_SUBMIT: &str = "federation:workspace:submit";

/// Minimal scope set granted to a CloudPull peer (Muse) federated with a hub.
pub const CLOUD_PEER_MINIMAL_SCOPES: &[&str] = &[
    INFO,
    PEERS,
    DISPATCH,
    ROOMS_READ,
    CLOUD_INBOX,
    CLOUD_REPLY,
];

/// Every scope accepted when minting or validating a federation token.
pub const KNOWN_FEDERATION_SCOPES: &[&str] = &[
    FEDERATION_FULL,
    INFO,
    PEERS,
    SESSIONS,
    SESSIONGRAPH,
    WORK_RECORD,
    DISPATCH,
    PUSH,
    GOALS,
    ROOMS_READ,
    WS,
    CLOUD_INBOX,
    CLOUD_REPLY,
    WORKSPACE_SEED,
    WORKSPACE_FETCH,
    WORKSPACE_SUBMIT,
    "*",
];

/// Tokens that omit `scopes` default to the minimal CloudPull scope set (least privilege).
pub fn default_federation_scopes() -> Vec<String> {
    CLOUD_PEER_MINIMAL_SCOPES
        .iter()
        .map(|s| (*s).to_string())
        .collect()
}

/// Returns true when `scopes` grants access to the endpoint/method requiring `required`.
/// `"federation"` and `"*"` grant every standard scope; an empty list grants nothing.
pub fn federation_scopes_allow(scopes: &[String], required: &str) -> bool {
    let required = required.trim();
    scopes.iter().any(|raw| {
        let scope = raw.trim();
        scope == FEDERATION_FULL || scope == "*" || scope == required
    })
}

/// Returns true only when `scopes` **explicitly** grants the requested workspace projection scope.
/// Legacy wildcard scopes (`"federation"`, `"*"`) do NOT grant workspace projection permissions.
pub fn federation_workspace_scopes_allow(scopes: &[String], required: &str) -> bool {
    let required = required.trim();
    scopes.iter().any(|raw| raw.trim() == required)
}

/// Validates and normalizes requested token scopes.
/// `None` selects [`default_federation_scopes`] (minimal CloudPull scope set);
/// an explicit empty or unknown list is rejected.
pub fn normalize_federation_scopes(scopes: Option<Vec<String>>) -> Result<Vec<String>> {
    let Some(raw_scopes) = scopes else {
        return Ok(default_federation_scopes());
    };
    let mut normalized = Vec::new();
    for raw in raw_scopes {
        let scope = raw.trim();
        if scope.is_empty() {
            return Err(FlockError::InvalidRequest(
                "federation scope cannot be empty".to_string(),
            ));
        }
        if !KNOWN_FEDERATION_SCOPES.contains(&scope) {
            return Err(FlockError::InvalidRequest(format!(
                "unknown federation scope '{scope}'"
            )));
        }
        if !normalized.iter().any(|existing: &String| existing == scope) {
            normalized.push(scope.to_string());
        }
    }
    if normalized.is_empty() {
        return Err(FlockError::InvalidRequest(
            "federation scopes cannot be empty; omit the field or use [\"federation\"]".to_string(),
        ));
    }
    Ok(normalized)
}

/// Resolves token scopes from optional explicit `scopes` and optional `preset` (`"full"` | `"cloud-peer"`).
/// When `preset` is `"cloud-peer"` / `"cloud_peer"`, minimal scopes are enforced and any broader
/// explicit scope is rejected. When both `scopes` and `preset` are omitted, returns minimal scopes.
pub fn resolve_requested_federation_scopes(
    scopes: Option<Vec<String>>,
    preset: Option<&str>,
) -> Result<Vec<String>> {
    match preset.map(str::trim).filter(|s| !s.is_empty()) {
        Some(raw_preset) => match raw_preset.to_ascii_lowercase().as_str() {
            "cloud-peer" | "cloud_peer" => {
                if let Some(explicit) = scopes {
                    let normalized = normalize_federation_scopes(Some(explicit))?;
                    if normalized
                        .iter()
                        .any(|s| !CLOUD_PEER_MINIMAL_SCOPES.contains(&s.as_str()))
                    {
                        return Err(FlockError::InvalidRequest(
                            "cloud-peer preset enforces minimal scopes and cannot include broader scopes"
                                .to_string(),
                        ));
                    }
                    Ok(normalized)
                } else {
                    Ok(default_federation_scopes())
                }
            }
            "full" => {
                if let Some(explicit) = scopes {
                    normalize_federation_scopes(Some(explicit))
                } else {
                    Ok(vec![FEDERATION_FULL.to_string()])
                }
            }
            other => Err(FlockError::InvalidRequest(format!(
                "unknown federation token preset '{other}' (expected: full | cloud-peer)"
            ))),
        },
        None => normalize_federation_scopes(scopes),
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FederationInboundToken {
    pub id: String,
    pub label: String,
    pub token: String,
    pub created_at: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remote_node_id: Option<String>,
    #[serde(default = "default_federation_scopes")]
    pub scopes: Vec<String>,
    /// Omitted allows every workspace. An empty list denies all workspaces.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub allowed_workspaces: Option<Vec<String>>,
    /// Omitted allows every source. An empty list denies all sources.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub allowed_sources: Option<Vec<String>>,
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
            allowed_workspaces: self.allowed_workspaces.clone(),
            allowed_sources: self.allowed_sources.clone(),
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
    /// Omitted allows every workspace. An empty list denies all workspaces.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub allowed_workspaces: Option<Vec<String>>,
    /// Omitted allows every source. An empty list denies all sources.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub allowed_sources: Option<Vec<String>>,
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
    #[serde(default = "default_true_bool")]
    pub iroh_enabled: bool,
    #[serde(default)]
    pub iroh_relay_mode: IrohRelayMode,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub iroh_custom_relay_url: Option<String>,
    /// Local opt-in WSS relay origin. The separate access token is never in the URL.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub relay_url: Option<String>,
    /// When true (default), federation HTTP still accepts `?token=` with a deprecation
    /// warning during the short transition. Set false (or env
    /// `FLOCK_FEDERATION_REJECT_QUERY_TOKEN=1`) to hard-reject query-token auth on
    /// `/api/v1/federation/*` only. Local `/mcp` and `/ws/*` are unaffected.
    #[serde(default = "default_true_bool")]
    pub allow_query_token_grace: bool,
    /// When false (default), inbound federation callers whose token has no bound
    /// `remote_node_id` cannot self-report an identity via `Hello.node_id` or `origin_node_id`.
    /// Set true only for legacy compatibility with unbound hub-to-hub tokens.
    #[serde(default)]
    pub allow_unbound_node_identity: bool,
    /// When false (default), inbound workspace projection sync requests are rejected.
    #[serde(default)]
    pub workspace_projection_enabled: bool,
    #[serde(default = "default_projection_max_file_bytes")]
    pub projection_max_file_bytes: u64,
    #[serde(default = "default_projection_max_bytes")]
    pub projection_max_bytes: u64,
    #[serde(default = "default_projection_max_total_bytes")]
    pub projection_max_total_bytes: u64,
    #[serde(default = "default_projection_max_file_count")]
    pub projection_max_file_count: u64,
    #[serde(default = "default_projection_sandbox_ttl_secs")]
    pub projection_sandbox_ttl_secs: u64,
    /// When true (default), origin automatically backs up and applies conflict-free candidate diffs.
    /// Remote callers NEVER receive apply authority regardless of this setting.
    #[serde(default = "default_true_bool")]
    pub projection_auto_apply: bool,
    #[serde(default)]
    pub inbound_tokens: Vec<FederationInboundToken>,
}

fn default_true_bool() -> bool {
    true
}

fn default_projection_max_file_bytes() -> u64 {
    crate::projection::DEFAULT_PROJECTION_MAX_FILE_BYTES
}

fn default_projection_max_bytes() -> u64 {
    crate::projection::DEFAULT_PROJECTION_MAX_BYTES
}

fn default_projection_max_total_bytes() -> u64 {
    crate::projection::DEFAULT_PROJECTION_MAX_TOTAL_BYTES
}

fn default_projection_max_file_count() -> u64 {
    crate::projection::DEFAULT_PROJECTION_MAX_FILE_COUNT
}

fn default_projection_sandbox_ttl_secs() -> u64 {
    crate::projection::DEFAULT_PROJECTION_SANDBOX_TTL_SECS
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
            iroh_enabled: true,
            iroh_relay_mode: IrohRelayMode::Default,
            iroh_custom_relay_url: None,
            relay_url: None,
            allow_query_token_grace: true,
            allow_unbound_node_identity: false,
            workspace_projection_enabled: false,
            projection_max_file_bytes: default_projection_max_file_bytes(),
            projection_max_bytes: default_projection_max_bytes(),
            projection_max_total_bytes: default_projection_max_total_bytes(),
            projection_max_file_count: default_projection_max_file_count(),
            projection_sandbox_ttl_secs: default_projection_sandbox_ttl_secs(),
            projection_auto_apply: true,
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
    #[serde(default = "default_true_bool")]
    pub iroh_enabled: bool,
    #[serde(default)]
    pub iroh_relay_mode: IrohRelayMode,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub iroh_custom_relay_url: Option<String>,
    /// Local opt-in WSS relay origin. The separate access token is never in the URL.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub relay_url: Option<String>,
    #[serde(default = "default_true_bool")]
    pub allow_query_token_grace: bool,
    #[serde(default)]
    pub allow_unbound_node_identity: bool,
    #[serde(default)]
    pub workspace_projection_enabled: bool,
    #[serde(default = "default_projection_max_file_bytes")]
    pub projection_max_file_bytes: u64,
    #[serde(default = "default_projection_max_bytes")]
    pub projection_max_bytes: u64,
    #[serde(default = "default_projection_max_total_bytes")]
    pub projection_max_total_bytes: u64,
    #[serde(default = "default_projection_max_file_count")]
    pub projection_max_file_count: u64,
    #[serde(default = "default_projection_sandbox_ttl_secs")]
    pub projection_sandbox_ttl_secs: u64,
    #[serde(default = "default_true_bool")]
    pub projection_auto_apply: bool,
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
            iroh_enabled: cfg.iroh_enabled,
            iroh_relay_mode: cfg.iroh_relay_mode,
            iroh_custom_relay_url: cfg.iroh_custom_relay_url.clone(),
            relay_url: cfg.relay_url.clone(),
            allow_query_token_grace: cfg.allow_query_token_grace,
            allow_unbound_node_identity: cfg.allow_unbound_node_identity,
            workspace_projection_enabled: cfg.workspace_projection_enabled,
            projection_max_file_bytes: cfg.projection_max_file_bytes,
            projection_max_bytes: cfg.projection_max_bytes,
            projection_max_total_bytes: cfg.projection_max_total_bytes,
            projection_max_file_count: cfg.projection_max_file_count,
            projection_sandbox_ttl_secs: cfg.projection_sandbox_ttl_secs,
            projection_auto_apply: cfg.projection_auto_apply,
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
    pub transport_kind: Option<String>,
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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub iroh_endpoint_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub iroh_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub iroh_home_relay: Option<String>,
    #[serde(default)]
    pub iroh_online: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub iroh_error: Option<String>,
    #[serde(default)]
    pub iroh_module_installed: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub iroh_module_path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub iroh_module_version: Option<String>,
    #[serde(default)]
    pub iroh_module_downloading: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub iroh_module_download_progress: Option<u8>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub iroh_module_download_error: Option<String>,
    #[serde(default)]
    pub iroh_module_update_available: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub iroh_module_latest_version: Option<String>,
}

/// Response returned by `POST/DELETE /api/v1/federation/iroh/install`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IrohModuleActionResponse {
    pub installed: bool,
    pub downloading: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    pub message: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FederationRoomLink {
    pub local_room_id: String,
    pub remote_hub_id: String,
    pub remote_room_id: String,
    pub remote_peer_id: String,
    pub local_peer_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub origin_token_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verified_node_id: Option<String>,
    pub updated_at: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FederationRoomMessagesResponse {
    pub room: Room,
    pub messages: Vec<ChatMessage>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_cursor: Option<String>,
    pub has_more: bool,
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

/// Parsed components of an `iroh://<EndpointId>[?relay=<url>&addr=<ip:port>]` URI.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedIrohUrl {
    /// Canonical lowercase 64-char hex Ed25519 public key (`EndpointId`).
    pub endpoint_id: String,
    /// Optional relay server URL hints (`http://` or `https://`).
    pub relay_urls: Vec<String>,
    /// Optional direct socket address hints (`ip:port`), useful for LAN/offline tests.
    pub direct_addrs: Vec<std::net::SocketAddr>,
}

/// Returns `true` if `raw` begins with the `iroh://` scheme (case-insensitive).
pub fn is_iroh_url(raw: &str) -> bool {
    let trimmed = raw.trim();
    trimmed.len() > 7 && trimmed[..7].eq_ignore_ascii_case("iroh://")
}

fn percent_encode_query_component(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for b in raw.bytes() {
        let is_unreserved = b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~');
        if is_unreserved {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

fn percent_decode_query_component(raw: &str) -> Result<String> {
    let bytes = raw.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'+' => {
                out.push(b' ');
                i += 1;
            }
            b'%' => {
                if i + 2 >= bytes.len() {
                    return Err(FlockError::InvalidRequest(format!(
                        "invalid percent-encoding in query '{raw}'"
                    )));
                }
                let hi = (bytes[i + 1] as char).to_digit(16);
                let lo = (bytes[i + 2] as char).to_digit(16);
                match (hi, lo) {
                    (Some(h), Some(l)) => {
                        out.push(((h << 4) | l) as u8);
                        i += 3;
                    }
                    _ => {
                        return Err(FlockError::InvalidRequest(format!(
                            "invalid hex escape in query '{raw}'"
                        )));
                    }
                }
            }
            b => {
                out.push(b);
                i += 1;
            }
        }
    }
    String::from_utf8(out)
        .map_err(|e| FlockError::InvalidRequest(format!("invalid UTF-8 in query '{raw}': {e}")))
}

/// Parses and strictly validates an `iroh://<EndpointId>[?relay=...&addr=...]` URI.
pub fn parse_iroh_url(raw: &str) -> Result<ParsedIrohUrl> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.chars().any(char::is_whitespace) {
        return Err(FlockError::InvalidRequest(format!(
            "invalid iroh URL '{raw}': empty or contains whitespace"
        )));
    }
    if !is_iroh_url(trimmed) {
        return Err(FlockError::InvalidRequest(format!(
            "invalid iroh URL '{raw}': must start with iroh://"
        )));
    }
    let rest = &trimmed[7..];
    let (host_part, query_opt) = match rest.split_once('?') {
        Some((h, q)) => (h, Some(q)),
        None => (rest, None),
    };
    let id_raw = host_part.trim_end_matches('/');
    if id_raw.len() != 64 || !id_raw.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(FlockError::InvalidRequest(format!(
            "invalid iroh EndpointId '{id_raw}': expected 64 hex characters"
        )));
    }
    let endpoint_id = id_raw.to_ascii_lowercase();
    let mut relay_urls = Vec::new();
    let mut direct_addrs = Vec::new();

    if let Some(query) = query_opt {
        for pair in query.split('&').filter(|s| !s.is_empty()) {
            let Some((k, v)) = pair.split_once('=') else {
                continue;
            };
            let val = percent_decode_query_component(v)?;
            match k.to_ascii_lowercase().as_str() {
                "relay" => {
                    let norm = val.trim().trim_end_matches('/').to_string();
                    if !is_http_federation_url(&norm) {
                        return Err(FlockError::InvalidRequest(format!(
                            "invalid iroh relay hint URL '{norm}'"
                        )));
                    }
                    if !relay_urls.contains(&norm) {
                        relay_urls.push(norm);
                    }
                }
                "addr" => {
                    let sock: std::net::SocketAddr = val.trim().parse().map_err(|e| {
                        FlockError::InvalidRequest(format!(
                            "invalid iroh direct addr hint '{val}': {e}"
                        ))
                    })?;
                    if !direct_addrs.contains(&sock) {
                        direct_addrs.push(sock);
                    }
                }
                _ => {}
            }
        }
    }

    Ok(ParsedIrohUrl {
        endpoint_id,
        relay_urls,
        direct_addrs,
    })
}

/// Formats a canonical `iroh://<EndpointId>[?relay=...]` URI.
pub fn format_iroh_url(endpoint_id: &str, relay_url: Option<&str>) -> String {
    let id = endpoint_id.trim().to_ascii_lowercase();
    match relay_url.map(str::trim).filter(|s| !s.is_empty()) {
        Some(relay) => format!(
            "iroh://{id}?relay={}",
            percent_encode_query_component(relay.trim_end_matches('/'))
        ),
        None => format!("iroh://{id}"),
    }
}

/// Validates that a remote hub URL uses `http://` or `https://` with a non-empty host.
pub fn is_http_federation_url(raw: &str) -> bool {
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

/// A relay endpoint is a bare WSS origin. Never accept URL credentials or
/// arbitrary paths, including paths which a URL parser would normalize away.
pub fn relay_origin(raw: &str) -> Option<String> {
    let raw = raw.trim();
    let authority = raw.strip_prefix("wss://")?.trim_end_matches('/');
    if authority.is_empty()
        || authority.contains(['/', '\\', '@', '?', '#', '%'])
        || authority.chars().any(|c| c.is_whitespace() || c.is_control())
        || authority.ends_with(':')
    {
        return None;
    }
    let url = url::Url::parse(raw).ok()?;
    (url.host().is_some() && url.port() != Some(0))
        .then(|| url.as_str().trim_end_matches('/').to_string())
}

/// WSS is reserved for the encrypted relay protocol, never a direct bearer WS.
pub fn is_valid_federation_url(raw: &str) -> bool {
    is_http_federation_url(raw) || parse_iroh_url(raw).is_ok() || relay_origin(raw).is_some()
}

/// Normalizes a federation base URL (trim trailing `/`, canonicalize `iroh://` endpoint ID).
pub fn normalize_federation_url(raw: &str) -> String {
    let trimmed = raw.trim();
    if let Some(origin) = relay_origin(trimmed) {
        return origin;
    }
    if let Ok(parsed) = parse_iroh_url(trimmed) {
        let mut params = Vec::new();
        for relay in &parsed.relay_urls {
            params.push(format!("relay={}", percent_encode_query_component(relay)));
        }
        for addr in &parsed.direct_addrs {
            params.push(format!(
                "addr={}",
                percent_encode_query_component(&addr.to_string())
            ));
        }
        if params.is_empty() {
            format!("iroh://{}", parsed.endpoint_id)
        } else {
            format!("iroh://{}?{}", parsed.endpoint_id, params.join("&"))
        }
    } else {
        trimmed.trim_end_matches('/').to_string()
    }
}

/// Returns `true` if `candidate` is strictly newer than `current` under SemVer 2.0.0.
///
/// Accepts an optional leading `v`/`V`, ignores build metadata (`+...`), and returns
/// `false` if either input cannot be parsed as a valid `major.minor.patch[-prerelease]` version.
pub fn is_semver_newer(candidate: &str, current: &str) -> bool {
    match (parse_semver(candidate), parse_semver(current)) {
        (Some(cand), Some(curr)) => cand > curr,
        _ => false,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PreReleaseId<'a> {
    Numeric(u64),
    AlphaNum(&'a str),
}

impl Ord for PreReleaseId<'_> {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        use std::cmp::Ordering;
        match (self, other) {
            (Self::Numeric(a), Self::Numeric(b)) => a.cmp(b),
            (Self::Numeric(_), Self::AlphaNum(_)) => Ordering::Less,
            (Self::AlphaNum(_), Self::Numeric(_)) => Ordering::Greater,
            (Self::AlphaNum(a), Self::AlphaNum(b)) => a.as_bytes().cmp(b.as_bytes()),
        }
    }
}

impl PartialOrd for PreReleaseId<'_> {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct ParsedSemVer<'a> {
    major: u64,
    minor: u64,
    patch: u64,
    prerelease: Vec<PreReleaseId<'a>>,
}

impl Ord for ParsedSemVer<'_> {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        use std::cmp::Ordering;
        let core_cmp = (self.major, self.minor, self.patch).cmp(&(other.major, other.minor, other.patch));
        if core_cmp != Ordering::Equal {
            return core_cmp;
        }
        match (self.prerelease.is_empty(), other.prerelease.is_empty()) {
            (true, true) => Ordering::Equal,
            (true, false) => Ordering::Greater,
            (false, true) => Ordering::Less,
            (false, false) => {
                for (a, b) in self.prerelease.iter().zip(other.prerelease.iter()) {
                    let ord = a.cmp(b);
                    if ord != Ordering::Equal {
                        return ord;
                    }
                }
                self.prerelease.len().cmp(&other.prerelease.len())
            }
        }
    }
}

impl PartialOrd for ParsedSemVer<'_> {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

fn parse_semver_u64(raw: &str) -> Option<u64> {
    if raw.is_empty() || !raw.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    if raw.len() > 1 && raw.starts_with('0') {
        return None;
    }
    raw.parse::<u64>().ok()
}

fn parse_semver(raw: &str) -> Option<ParsedSemVer<'_>> {
    let trimmed = raw.trim();
    let without_v = trimmed
        .strip_prefix('v')
        .or_else(|| trimmed.strip_prefix('V'))
        .unwrap_or(trimmed);
    let without_build = without_v
        .split_once('+')
        .map(|(before, _)| before)
        .unwrap_or(without_v);
    let (core, pre_opt) = match without_build.split_once('-') {
        Some((c, p)) => (c, Some(p)),
        None => (without_build, None),
    };
    let mut parts = core.split('.');
    let major = parse_semver_u64(parts.next()?)?;
    let minor = parse_semver_u64(parts.next()?)?;
    let patch = parse_semver_u64(parts.next()?)?;
    if parts.next().is_some() {
        return None;
    }

    let mut prerelease = Vec::new();
    if let Some(pre) = pre_opt {
        if pre.is_empty() {
            return None;
        }
        for id in pre.split('.') {
            if id.is_empty() || !id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-') {
                return None;
            }
            if id.bytes().all(|b| b.is_ascii_digit()) {
                prerelease.push(PreReleaseId::Numeric(parse_semver_u64(id)?));
            } else {
                prerelease.push(PreReleaseId::AlphaNum(id));
            }
        }
    }

    Some(ParsedSemVer {
        major,
        minor,
        patch,
        prerelease,
    })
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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub iroh_endpoint_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub iroh_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub iroh_home_relay: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cloud_skill_url: Option<String>,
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
    #[serde(default)]
    pub iroh_enabled: Option<bool>,
    #[serde(default)]
    pub iroh_relay_mode: Option<IrohRelayMode>,
    #[serde(default)]
    pub iroh_custom_relay_url: Option<Option<String>>,
    /// Empty string disables the relay. Omission leaves the current setting unchanged.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub relay_url: Option<String>,
    #[serde(default)]
    pub allow_query_token_grace: Option<bool>,
    #[serde(default)]
    pub allow_unbound_node_identity: Option<bool>,
    #[serde(default)]
    pub workspace_projection_enabled: Option<bool>,
    #[serde(default)]
    pub projection_max_file_bytes: Option<u64>,
    #[serde(default)]
    pub projection_max_bytes: Option<u64>,
    #[serde(default)]
    pub projection_max_total_bytes: Option<u64>,
    #[serde(default)]
    pub projection_max_file_count: Option<u64>,
    #[serde(default)]
    pub projection_sandbox_ttl_secs: Option<u64>,
    #[serde(default)]
    pub projection_auto_apply: Option<bool>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CreateFederationTokenRequest {
    pub label: String,
    #[serde(default)]
    pub remote_node_id: Option<String>,
    #[serde(default)]
    pub scopes: Option<Vec<String>>,
    #[serde(default)]
    pub preset: Option<String>,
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
    pub transport_kind: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub latency_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub node_info: Option<FederationNodeInfo>,
    #[serde(default)]
    pub remote_peers: Vec<RemotePeerDescriptor>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// Single claimed delivery item returned by `GET /api/v1/federation/inbox`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CloudInboxItem {
    pub delivery_id: String,
    pub message_id: String,
    pub room_id: String,
    pub room_title: String,
    pub from_peer: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from_session: Option<String>,
    pub target_peer: String,
    pub content: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reply_to: Option<String>,
    #[serde(default)]
    pub hop_count: u32,
    #[serde(default)]
    pub attachments: Vec<Attachment>,
    pub created_at: i64,
    pub attempts: u32,
    pub lease_until: i64,
}

/// Response returned by `GET /api/v1/federation/inbox`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CloudInboxResponse {
    pub peer_id: String,
    pub items: Vec<CloudInboxItem>,
    pub server_time_ms: i64,
}

/// Request body for `POST /api/v1/federation/inbox/ack`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CloudInboxAckRequest {
    pub target_peer: String,
    #[serde(default)]
    pub delivery_ids: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub delivery_id: Option<String>,
}

/// Response returned by `POST /api/v1/federation/inbox/ack`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CloudInboxAckResponse {
    pub peer_id: String,
    pub acked_ids: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub already_delivered_ids: Vec<String>,
}

/// Restricted reply request for `POST /api/v1/federation/reply`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CloudReplyRequest {
    pub room_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_peer: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from_peer: Option<String>,
    pub content: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reply_to: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub attachments: Option<Vec<Attachment>>,
    /// Present only to explicitly reject `SessionStrategy::New` attempts if sent by callers.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_strategy: Option<SessionStrategy>,
}

/// Response returned by `POST /api/v1/federation/reply`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CloudReplyResponse {
    pub message_id: String,
    pub room_id: String,
    pub from_peer: String,
    pub target_peer: String,
    pub deliveries: Vec<DeliveryRecord>,
}

/// Envelope for lightweight pairing requests sent over `b"flock/pair/1"` Iroh ALPN.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum IrohPairEnvelope {
    Request {
        payload: PairRequestPayload,
    },
    Poll {
        request_id: String,
        poll_secret: String,
    },
    RedeemInvite {
        payload: InviteRedeemWireRequest,
    },
}

/// Response envelope returned on `b"flock/pair/1"` Iroh ALPN streams.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum IrohPairResponse {
    Ack { ack: PairRequestAck },
    Status { status: PairStatusPollResponse },
    InviteRedeemed { response: InviteRedeemWireResponse },
    Error { message: String },
}

/// Prefix for one-time, base64url-encoded Flock cross-machine invite codes.
pub const FEDERATION_INVITE_PREFIX: &str = "flock-invite://v1/";

const BASE64URL_ALPHABET: &[u8; 64] =
    b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";

fn base64url_encode(input: &[u8]) -> String {
    let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
    let mut i = 0;
    while i < input.len() {
        let b0 = input[i] as u32;
        let b1 = if i + 1 < input.len() {
            input[i + 1] as u32
        } else {
            0
        };
        let b2 = if i + 2 < input.len() {
            input[i + 2] as u32
        } else {
            0
        };
        let n = (b0 << 16) | (b1 << 8) | b2;
        out.push(BASE64URL_ALPHABET[((n >> 18) & 0x3f) as usize] as char);
        out.push(BASE64URL_ALPHABET[((n >> 12) & 0x3f) as usize] as char);
        if i + 1 < input.len() {
            out.push(BASE64URL_ALPHABET[((n >> 6) & 0x3f) as usize] as char);
        }
        if i + 2 < input.len() {
            out.push(BASE64URL_ALPHABET[(n & 0x3f) as usize] as char);
        }
        i += 3;
    }
    out
}

fn base64url_val(b: u8) -> Option<u32> {
    match b {
        b'A'..=b'Z' => Some((b - b'A') as u32),
        b'a'..=b'z' => Some((b - b'a' + 26) as u32),
        b'0'..=b'9' => Some((b - b'0' + 52) as u32),
        b'-' => Some(62),
        b'_' => Some(63),
        _ => None,
    }
}

fn base64url_decode(input: &str) -> Result<Vec<u8>> {
    let trimmed = input.trim_end_matches('=');
    let bytes = trimmed.as_bytes();
    if bytes.len() % 4 == 1 {
        return Err(FlockError::InvalidRequest(
            "invalid base64url invite code length".to_string(),
        ));
    }
    let mut out = Vec::with_capacity((bytes.len() * 3) / 4);
    let mut i = 0;
    while i < bytes.len() {
        let v0 = base64url_val(bytes[i]).ok_or_else(|| {
            FlockError::InvalidRequest("invalid character in invite code".to_string())
        })?;
        let v1 = base64url_val(bytes[i + 1]).ok_or_else(|| {
            FlockError::InvalidRequest("invalid character in invite code".to_string())
        })?;
        let rem = bytes.len() - i;
        if rem == 2 {
            out.push(((v0 << 2) | (v1 >> 4)) as u8);
            break;
        }
        let v2 = base64url_val(bytes[i + 2]).ok_or_else(|| {
            FlockError::InvalidRequest("invalid character in invite code".to_string())
        })?;
        if rem == 3 {
            let n = (v0 << 18) | (v1 << 12) | (v2 << 6);
            out.push(((n >> 16) & 0xff) as u8);
            out.push(((n >> 8) & 0xff) as u8);
            break;
        }
        let v3 = base64url_val(bytes[i + 3]).ok_or_else(|| {
            FlockError::InvalidRequest("invalid character in invite code".to_string())
        })?;
        let n = (v0 << 18) | (v1 << 12) | (v2 << 6) | v3;
        out.push(((n >> 16) & 0xff) as u8);
        out.push(((n >> 8) & 0xff) as u8);
        out.push((n & 0xff) as u8);
        i += 4;
    }
    Ok(out)
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FederationInvitePayload {
    pub v: u8,
    pub invite_id: String,
    pub secret: String,
    pub node_id: String,
    pub name: String,
    pub os: String,
    pub url: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub fallback_urls: Vec<String>,
    pub expires_at: i64,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CreateFederationInviteRequest {
    #[serde(default)]
    pub label: Option<String>,
    #[serde(default)]
    pub ttl_secs: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FederationInviteSummary {
    pub invite_id: String,
    pub label: String,
    pub url: String,
    #[serde(default)]
    pub fallback_urls: Vec<String>,
    pub created_at: i64,
    pub expires_at: i64,
    pub consumed: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CreateFederationInviteResponse {
    pub summary: FederationInviteSummary,
    pub invite_code: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RedeemFederationInviteClientRequest {
    pub invite_code: String,
    #[serde(default)]
    pub peer_prefix: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InviteRedeemWireRequest {
    pub invite_id: String,
    pub secret: String,
    pub from_node_id: String,
    pub from_name: String,
    pub from_os: String,
    pub from_url: String,
    #[serde(default)]
    pub from_fallback_urls: Vec<String>,
    pub callback_token: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InviteRedeemWireResponse {
    pub target_node_id: String,
    pub target_name: String,
    pub target_os: String,
    pub issued_token: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RedeemFederationInviteResult {
    pub hub: RemoteHubSummary,
    pub synced_peers: usize,
    pub bidirectional: bool,
}

/// Encodes a [`FederationInvitePayload`] into a shareable `flock-invite://v1/...` string.
pub fn encode_federation_invite(payload: &FederationInvitePayload) -> Result<String> {
    if payload.v != 1 {
        return Err(FlockError::InvalidRequest(format!(
            "unsupported invite version {}",
            payload.v
        )));
    }
    if payload.invite_id.trim().is_empty()
        || payload.secret.trim().is_empty()
        || payload.node_id.trim().is_empty()
        || payload.name.trim().is_empty()
    {
        return Err(FlockError::InvalidRequest(
            "invite payload is missing required fields".to_string(),
        ));
    }
    let normalized_url = normalize_federation_url(&payload.url);
    if !is_valid_federation_url(&normalized_url) {
        return Err(FlockError::InvalidRequest(format!(
            "invalid invite url '{}'",
            payload.url
        )));
    }
    let mut normalized = payload.clone();
    normalized.url = normalized_url;
    normalized.fallback_urls = payload
        .fallback_urls
        .iter()
        .map(|u| normalize_federation_url(u))
        .filter(|u| is_valid_federation_url(u) && u != &normalized.url)
        .collect();
    let json_bytes = serde_json::to_vec(&normalized)
        .map_err(|e| FlockError::Internal(format!("failed to encode invite payload: {e}")))?;
    Ok(format!(
        "{FEDERATION_INVITE_PREFIX}{}",
        base64url_encode(&json_bytes)
    ))
}

/// Decodes and validates a `flock-invite://v1/...` invite code.
pub fn decode_federation_invite(raw: &str) -> Result<FederationInvitePayload> {
    let cleaned = raw.trim().trim_matches('`').trim();
    let Some(b64) = cleaned.strip_prefix(FEDERATION_INVITE_PREFIX) else {
        return Err(FlockError::InvalidRequest(
            "invite code must start with flock-invite://v1/".to_string(),
        ));
    };
    let bytes = base64url_decode(b64.trim())?;
    let mut payload: FederationInvitePayload = serde_json::from_slice(&bytes)
        .map_err(|e| FlockError::InvalidRequest(format!("invalid invite code payload: {e}")))?;
    if payload.v != 1 {
        return Err(FlockError::InvalidRequest(format!(
            "unsupported invite code version {}",
            payload.v
        )));
    }
    payload.invite_id = payload.invite_id.trim().to_string();
    payload.secret = payload.secret.trim().to_string();
    payload.node_id = payload.node_id.trim().to_string();
    payload.name = payload.name.trim().to_string();
    payload.os = payload.os.trim().to_string();
    if payload.invite_id.is_empty()
        || payload.secret.is_empty()
        || payload.node_id.is_empty()
        || payload.name.is_empty()
    {
        return Err(FlockError::InvalidRequest(
            "invite code is missing required fields".to_string(),
        ));
    }
    payload.url = normalize_federation_url(&payload.url);
    if !is_valid_federation_url(&payload.url) {
        return Err(FlockError::InvalidRequest(format!(
            "invalid invite target URL '{}'",
            payload.url
        )));
    }
    let mut dedup = Vec::new();
    for u in payload.fallback_urls.drain(..) {
        let nu = normalize_federation_url(&u);
        if is_valid_federation_url(&nu) && nu != payload.url && !dedup.contains(&nu) {
            dedup.push(nu);
        }
    }
    payload.fallback_urls = dedup;
    Ok(payload)
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum FederationFrame {
    /// First-frame bearer token authentication used on non-HTTP transports (e.g. Iroh QUIC).
    Auth {
        token: String,
    },
    /// Server reply to [`FederationFrame::Auth`].
    AuthResult {
        ok: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        error: Option<String>,
    },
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

// These event variants have no channel-aware receiver yet. Reject semantic
// extensions at both the envelope and nested payload instead of erasing them
// via ChatMessage/StreamDeltaPayload's otherwise permissive local deserializer.
fn decode_legacy_room_payload<'de, D, T>(deserializer: D) -> std::result::Result<T, D::Error>
where
    D: serde::Deserializer<'de>,
    T: serde::de::DeserializeOwned,
{
    use serde::de::Error;
    let payload = Value::deserialize(deserializer)?;
    if let Some(fields) = payload.as_object()
        && fields.keys().any(|name| {
            name == "channel" || name.starts_with("channel_") || name == "round_id"
                || name == "round_boundary" || name == "boundary" || name.starts_with("boundary_")
        })
    {
        return Err(D::Error::custom("federation push lacks channel or boundary capability"));
    }
    serde_json::from_value(payload).map_err(D::Error::custom)
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum FederationPushEvent {
    /// A distinct event keeps old receivers from treating an unknown purpose
    /// on PeerReply as an ordinary answer. There is no downgrade to PeerReply.
    PeerProgress {
        origin_room_id: String,
        remote_room_id: String,
        remote_peer_id: String,
        content: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        from_session: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reply_to: Option<String>,
        #[serde(default, deserialize_with = "decode_legacy_room_payload", skip_serializing_if = "Option::is_none")]
        message: Option<ChatMessage>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        attachments: Vec<FederationAttachment>,
    },
    PeerReply {
        origin_room_id: String,
        remote_room_id: String,
        remote_peer_id: String,
        content: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        from_session: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reply_to: Option<String>,
        #[serde(default, deserialize_with = "decode_legacy_room_payload", skip_serializing_if = "Option::is_none")]
        message: Option<ChatMessage>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        attachments: Vec<FederationAttachment>,
    },
    StreamDelta {
        origin_room_id: String,
        remote_peer_id: String,
        /// Optional dispatch correlation before the remote message ID is acknowledged.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        origin_delivery_id: Option<String>,
        #[serde(deserialize_with = "decode_legacy_room_payload")]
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
    DeliveryStatusChanged {
        origin_room_id: String,
        origin_delivery_id: String,
        remote_delivery_id: String,
        remote_peer_id: String,
        status: DeliveryStatus,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        target_session: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        wait_reason: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        last_error: Option<String>,
    },
}

/// A file is addressed by a temporary transfer ID, never a path on the sending hub.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FederationAttachment {
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mime_type: Option<String>,
    pub sha256: String,
    pub size: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub transfer_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
}

/// Text-only context. Never transfer session affinity, attachment paths, routes or usage.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FederationHistoryMessage {
    pub id: String,
    pub from_peer: String,
    pub content: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reply_to: Option<String>,
    pub created_at: i64,
}

pub const FEDERATION_HISTORY_LIMIT: usize = 32;
pub const FEDERATION_HISTORY_BYTES: usize = 64 * 1024;
pub const FEDERATION_HISTORY_ID_PREFIX: &str = "msg-history-";

// Stop decoding at the limit even when the transport did not supply a length hint.
fn decode_history<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> std::result::Result<Option<Vec<FederationHistoryMessage>>, D::Error> {
    struct History;
    impl<'de> serde::de::Visitor<'de> for History {
        type Value = Option<Vec<FederationHistoryMessage>>;

        fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.write_str("a bounded initial_history array or null")
        }

        fn visit_unit<E: serde::de::Error>(self) -> std::result::Result<Self::Value, E> {
            Ok(None)
        }

        fn visit_seq<A: serde::de::SeqAccess<'de>>(
            self,
            mut seq: A,
        ) -> std::result::Result<Self::Value, A::Error> {
            use serde::de::Error;
            let mut rows = Vec::new();
            let mut bytes = 2; // brackets
            while let Some(row) = seq.next_element::<FederationHistoryMessage>()? {
                bytes += usize::from(!rows.is_empty())
                    + serde_json::to_vec(&row).map_err(A::Error::custom)?.len();
                if rows.len() >= FEDERATION_HISTORY_LIMIT || bytes > FEDERATION_HISTORY_BYTES {
                    return Err(A::Error::custom("initial_history exceeds federation limits"));
                }
                rows.push(row);
            }
            Ok(Some(rows))
        }
    }
    deserializer.deserialize_any(History)
}

/// RPC payload for `dispatch_message` between two federated hubs.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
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
    pub origin_workspace: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace_git_remote: Option<String>,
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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub origin_message_id: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub attachments: Vec<FederationAttachment>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub origin_delivery_id: Option<String>,
    #[serde(default, deserialize_with = "decode_history", skip_serializing_if = "Option::is_none")]
    pub initial_history: Option<Vec<FederationHistoryMessage>>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub capabilities: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub channel_id: Option<String>,
    #[serde(default, alias = "boundary_id", alias = "round_boundary", skip_serializing_if = "Option::is_none")]
    pub boundary: Option<Value>,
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
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verify_cmd: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub projection: Option<crate::projection::ProjectionRef>,
}

/// RPC payload for `goal_answer` between two federated hubs.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FederationGoalAnswerRequest {
    pub task_id: String,
    pub target_peer_id: String,
    pub answer_text: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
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
    fn federation_inbound_acl_roundtrip_and_legacy_defaults() {
        let legacy = serde_json::json!({
            "id": "reader", "label": "reader", "token": String::new(), "created_at": 1
        });
        let mut entry: FederationInboundToken = serde_json::from_value(legacy).unwrap();
        assert_eq!(entry.allowed_workspaces, None);
        assert_eq!(entry.allowed_sources, None);
        let summary = serde_json::to_value(entry.to_summary()).unwrap();
        assert!(summary.get("allowed_workspaces").is_none());
        assert!(summary.get("allowed_sources").is_none());
        let old: FederationInboundTokenSummary = serde_json::from_value(summary).unwrap();
        assert_eq!(old.allowed_sources, None);
        entry.allowed_workspaces = Some(vec!["/repo".into()]);
        entry.allowed_sources = Some(vec![]);
        let saved = serde_json::to_value(&entry).unwrap();
        assert_eq!(saved["allowed_sources"], serde_json::json!([]));
        assert_eq!(
            serde_json::from_value::<FederationInboundToken>(saved).unwrap(),
            entry
        );
        let summary = entry.to_summary();
        assert_eq!(summary.allowed_sources, Some(vec![]));
        assert_eq!(summary.allowed_workspaces, entry.allowed_workspaces);
    }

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
    fn federation_progress_cannot_downgrade_to_an_ordinary_reply() {
        let mut wire = serde_json::json!({
            "kind":"peer_progress","origin_room_id":"here","remote_room_id":"there",
            "remote_peer_id":"worker","reply_to":"parent","content":"working"
        });
        let parsed: FederationPushEvent = serde_json::from_value(wire.clone()).unwrap();
        assert!(matches!(parsed, FederationPushEvent::PeerProgress { .. }));
        assert_eq!(serde_json::to_value(parsed).unwrap(), wire);
        wire["channel_id"] = serde_json::json!("subset");
        assert!(serde_json::from_value::<FederationPushEvent>(wire.clone()).is_err());
        wire.as_object_mut().unwrap().remove("channel_id");
        wire["kind"] = serde_json::json!("peer_reply");
        wire["purpose"] = serde_json::json!("progress");
        assert!(serde_json::from_value::<FederationPushEvent>(wire).is_err());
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
                attachments: vec![],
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

    #[test]
    fn relay_origins_are_wss_only_and_never_http_candidates() {
        assert_eq!(relay_origin("wss://Relay.Example:443/").as_deref(), Some("wss://relay.example"));
        assert_eq!(relay_origin("wss://[::1]:8443").as_deref(), Some("wss://[::1]:8443"));
        assert!(is_valid_federation_url("wss://relay.example"));
        assert!(!is_http_federation_url("wss://relay.example"));
        assert!(FederationConfig::default().relay_url.is_none());
        for invalid in [
            "ws://host", "https://host", "wss://:443", "wss://user:pw@host",
            "wss://host?token=bad", "wss://host#bad", "wss://host/path/..",
            "wss://host:0", "wss://host:65536", "wss://bad host", "wss://host\\path",
        ] {
            assert!(relay_origin(invalid).is_none(), "{invalid}");
        }
    }

    #[test]
    fn iroh_url_parse_format_and_validation() {
        let id = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
        let upper_url = format!("iroh://{}/", id.to_ascii_uppercase());
        assert!(is_iroh_url(&upper_url));
        assert!(is_valid_federation_url(&upper_url));
        assert!(!is_http_federation_url(&upper_url));
        assert_eq!(normalize_federation_url(&upper_url), format!("iroh://{id}"));

        let formatted = format_iroh_url(id, Some("https://relay.example.com/"));
        assert!(formatted.starts_with(&format!("iroh://{id}?relay=")));
        let parsed = parse_iroh_url(&formatted).unwrap();
        assert_eq!(parsed.endpoint_id, id);
        assert_eq!(parsed.relay_urls, vec!["https://relay.example.com"]);
        assert!(parsed.direct_addrs.is_empty());

        let with_addr = format!("iroh://{id}?addr=127.0.0.1:47299");
        let parsed_addr = parse_iroh_url(&with_addr).unwrap();
        assert_eq!(
            parsed_addr.direct_addrs,
            vec!["127.0.0.1:47299".parse::<std::net::SocketAddr>().unwrap()]
        );

        // Invalid EndpointId length / non-hex / bad relay scheme
        assert!(parse_iroh_url("iroh://short").is_err());
        assert!(parse_iroh_url(&format!("iroh://{}?relay=ftp://bad", id)).is_err());
        assert!(!is_valid_federation_url("iroh://zzzz"));
    }

    #[test]
    fn legacy_federation_config_deserializes_with_iroh_defaults() {
        let legacy_json = r#"{
            "node_id": "node-abc",
            "display_name": "Mac",
            "enabled": true,
            "listen_mode": "lan_all_interfaces"
        }"#;
        let cfg: FederationConfig = serde_json::from_str(legacy_json).unwrap();
        assert!(cfg.iroh_enabled);
        assert_eq!(cfg.iroh_relay_mode, IrohRelayMode::Default);
        assert!(cfg.iroh_custom_relay_url.is_none());
        assert!(cfg.allow_query_token_grace);
        assert!(!cfg.allow_unbound_node_identity);
    }

    #[test]
    fn is_semver_newer_precedence_and_validation() {
        // Basic progression and v/V prefixes
        assert!(is_semver_newer("0.3.0", "0.2.15"));
        assert!(is_semver_newer("v0.3.0", "0.2.15"));
        assert!(is_semver_newer("V0.3.0", "v0.2.15"));
        assert!(is_semver_newer("1.0.0", "0.99.99"));
        assert!(is_semver_newer("0.3.1", "0.3.0"));
        assert!(is_semver_newer("0.4.0", "0.3.9"));

        // Build metadata ignored
        assert!(!is_semver_newer("0.3.0+build.1", "0.3.0+build.2"));
        assert!(!is_semver_newer("0.3.0+20130313144700", "0.3.0"));
        assert!(is_semver_newer("0.3.1+exp.sha.5114f85", "0.3.0+build.9"));
        assert!(is_semver_newer("0.3.0+build.1", "0.3.0-beta.3+build.99"));

        // Stable vs prerelease
        assert!(is_semver_newer("0.3.0", "0.3.0-beta.3"));
        assert!(!is_semver_newer("0.3.0-beta.3", "0.3.0"));
        assert!(is_semver_newer("0.3.0-beta.3", "0.3.0-beta.2"));
        assert!(is_semver_newer("0.3.0-beta.2", "0.2.15"));

        // Numeric prerelease ordering (beta.10 > beta.2)
        assert!(is_semver_newer("0.3.0-beta.10", "0.3.0-beta.2"));
        assert!(!is_semver_newer("0.3.0-beta.2", "0.3.0-beta.10"));

        // Numeric < alphanumeric, alphanumeric ASCII lexicographical, shorter prefix < longer
        assert!(is_semver_newer("1.0.0-alpha", "1.0.0-1"));
        assert!(!is_semver_newer("1.0.0-1", "1.0.0-alpha"));
        assert!(is_semver_newer("1.0.0-beta", "1.0.0-alpha"));
        assert!(is_semver_newer("1.0.0-rc.1", "1.0.0-beta.99"));
        assert!(is_semver_newer("1.0.0-alpha.1", "1.0.0-alpha"));
        assert!(is_semver_newer("1.0.0-alpha.beta", "1.0.0-alpha.1"));
        assert!(is_semver_newer("1.0.0-Beta", "1.0.0-Alpha"));
        assert!(is_semver_newer("1.0.0-alpha", "1.0.0-Alpha"));

        // Equal versions and downgrades
        assert!(!is_semver_newer("0.3.0", "0.3.0"));
        assert!(!is_semver_newer("v0.3.0", "0.3.0"));
        assert!(!is_semver_newer("0.3.0-beta.2", "0.3.0-beta.2"));
        assert!(!is_semver_newer("0.2.15", "0.3.0"));
        assert!(!is_semver_newer("0.3.0-beta.2", "0.3.0-beta.3"));

        // Malformed inputs
        assert!(!is_semver_newer("", "0.3.0"));
        assert!(!is_semver_newer("0.3.0", ""));
        assert!(!is_semver_newer("0.3", "0.2.0"));
        assert!(!is_semver_newer("0.3.0.1", "0.3.0"));
        assert!(!is_semver_newer("vv0.3.0", "0.2.0"));
        assert!(!is_semver_newer("01.2.3", "0.2.0"));
        assert!(!is_semver_newer("1.0.0-", "0.9.0"));
        assert!(!is_semver_newer("1.0.0-alpha..1", "0.9.0"));
        assert!(!is_semver_newer("1.0.0-01", "0.9.0"));
        assert!(!is_semver_newer("1.0.0-bad_id", "0.9.0"));
        assert!(!is_semver_newer("not-a-version", "0.9.0"));
        assert!(!is_semver_newer("0.4.0", "not-a-version"));
    }

    #[test]
    fn federation_token_scopes_legacy_default_and_explicit_empty() {
        let legacy_json = r#"{
            "id": "ftok-1",
            "label": "legacy",
            "token": "flk_fed_legacy",
            "created_at": 1700000000
        }"#;
        let legacy: FederationInboundToken = serde_json::from_str(legacy_json).unwrap();
        let expected_minimal: Vec<String> = CLOUD_PEER_MINIMAL_SCOPES
            .iter()
            .map(|s| (*s).to_string())
            .collect();
        assert_eq!(legacy.scopes, expected_minimal);
        assert!(federation_scopes_allow(&legacy.scopes, INFO));
        assert!(federation_scopes_allow(&legacy.scopes, CLOUD_INBOX));
        assert!(!federation_scopes_allow(&legacy.scopes, PUSH));
        assert!(!federation_scopes_allow(&legacy.scopes, WS));

        let empty_json = r#"{
            "id": "ftok-2",
            "label": "empty",
            "token": "flk_fed_empty",
            "created_at": 1700000000,
            "scopes": []
        }"#;
        let empty: FederationInboundToken = serde_json::from_str(empty_json).unwrap();
        assert!(empty.scopes.is_empty());
        assert!(!federation_scopes_allow(&empty.scopes, INFO));
        assert!(!federation_scopes_allow(&empty.scopes, FEDERATION_FULL));
    }

    #[test]
    fn normalize_federation_scopes_validates_and_defaults() {
        let minimal: Vec<String> = CLOUD_PEER_MINIMAL_SCOPES
            .iter()
            .map(|s| (*s).to_string())
            .collect();
        assert_eq!(normalize_federation_scopes(None).unwrap(), minimal);
        assert_eq!(
            resolve_requested_federation_scopes(None, Some("cloud-peer")).unwrap(),
            minimal
        );
        assert_eq!(
            resolve_requested_federation_scopes(None, Some("full")).unwrap(),
            vec!["federation".to_string()]
        );
        assert!(matches!(
            resolve_requested_federation_scopes(
                Some(vec!["federation".to_string()]),
                Some("cloud-peer")
            )
            .unwrap_err(),
            FlockError::InvalidRequest(_)
        ));
        assert!(matches!(
            resolve_requested_federation_scopes(None, Some("unknown")).unwrap_err(),
            FlockError::InvalidRequest(_)
        ));
        assert_eq!(
            normalize_federation_scopes(Some(vec![
                " federation:info ".to_string(),
                "federation:info".to_string(),
                "cloud:inbox".to_string(),
            ]))
            .unwrap(),
            vec!["federation:info".to_string(), "cloud:inbox".to_string()]
        );
        for bad in [
            Some(vec![]),
            Some(vec!["".to_string()]),
            Some(vec!["not-a-scope".to_string()]),
        ] {
            let err = normalize_federation_scopes(bad).unwrap_err();
            assert!(matches!(err, FlockError::InvalidRequest(_)));
        }
        let normalized = normalize_federation_scopes(Some(minimal.clone())).unwrap();
        assert_eq!(normalized, minimal);
        assert!(federation_scopes_allow(&normalized, INFO));
        assert!(federation_scopes_allow(&normalized, ROOMS_READ));
        assert!(!federation_scopes_allow(&normalized, GOALS));
        assert!(!federation_scopes_allow(&normalized, WS));
    }

    #[test]
    fn federation_room_link_serde_backwards_compat() {
        let legacy_json = r#"{
            "local_room_id": "room-local",
            "remote_hub_id": "hub-1",
            "remote_room_id": "room-remote",
            "remote_peer_id": "claude",
            "local_peer_id": "codex",
            "updated_at": 1700000000
        }"#;
        let link: FederationRoomLink = serde_json::from_str(legacy_json).unwrap();
        assert!(link.origin_token_id.is_none());
        assert!(link.verified_node_id.is_none());
        let reencoded = serde_json::to_value(&link).unwrap();
        assert!(reencoded.get("origin_token_id").is_none());
        assert!(reencoded.get("verified_node_id").is_none());

        let with_ownership = FederationRoomLink {
            origin_token_id: Some("tok-1".to_string()),
            verified_node_id: Some("node-remote".to_string()),
            ..link
        };
        let encoded = serde_json::to_string(&with_ownership).unwrap();
        let decoded: FederationRoomLink = serde_json::from_str(&encoded).unwrap();
        assert_eq!(decoded, with_ownership);
    }

    #[test]
    fn federation_status_response_iroh_update_serde_backwards_compat() {
        let legacy_json = r#"{
            "config": {
                "node_id": "node-1",
                "display_name": "Mac",
                "enabled": true,
                "listen_mode": "loopback_only",
                "discoverable": true,
                "allow_lan_pairing": true,
                "allowed_hosts": [],
                "allow_any_tunnel_host": false,
                "allow_remote_verify_cmd": false,
                "inbound_tokens": []
            },
            "bind_addr": "127.0.0.1:47200",
            "lan_urls": [],
            "discovery_port": 47201,
            "hubs": [],
            "discovered_lan_nodes": [],
            "pending_pair_requests": []
        }"#;
        let status: FederationStatusResponse = serde_json::from_str(legacy_json).unwrap();
        assert!(!status.iroh_module_update_available);
        assert!(status.iroh_module_latest_version.is_none());
        let reencoded = serde_json::to_value(&status).unwrap();
        assert_eq!(reencoded["iroh_module_update_available"], false);
        assert!(reencoded.get("iroh_module_latest_version").is_none());

        let with_update = FederationStatusResponse {
            iroh_module_update_available: true,
            iroh_module_latest_version: Some("0.3.0".to_string()),
            ..status
        };
        let decoded: FederationStatusResponse =
            serde_json::from_str(&serde_json::to_string(&with_update).unwrap()).unwrap();
        assert!(decoded.iroh_module_update_available);
        assert_eq!(decoded.iroh_module_latest_version.as_deref(), Some("0.3.0"));
    }

    #[test]
    fn federation_room_messages_response_serde_roundtrip() {
        let legacy_json = r#"{
            "room": {
                "id": "room-1",
                "title": "Sync",
                "created_at": 10,
                "updated_at": 20
            },
            "messages": [
                {
                    "id": "msg-1",
                    "room_id": "room-1",
                    "from_peer": "claude",
                    "content": "hi",
                    "created_at": 15
                }
            ],
            "has_more": false
        }"#;
        let resp: FederationRoomMessagesResponse = serde_json::from_str(legacy_json).unwrap();
        assert_eq!(resp.room.id, "room-1");
        assert_eq!(resp.messages.len(), 1);
        assert!(resp.next_cursor.is_none());
        assert!(!resp.has_more);
        let reencoded = serde_json::to_value(&resp).unwrap();
        assert!(reencoded.get("next_cursor").is_none());

        let paged = FederationRoomMessagesResponse {
            next_cursor: Some("cursor-2".to_string()),
            has_more: true,
            ..resp
        };
        let decoded: FederationRoomMessagesResponse =
            serde_json::from_str(&serde_json::to_string(&paged).unwrap()).unwrap();
        assert_eq!(decoded, paged);
    }

    #[test]
    fn federation_invite_codec_roundtrip_and_validation() {
        let iroh_url = "iroh://0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
        let payload = FederationInvitePayload {
            v: 1,
            invite_id: "inv-abc123".to_string(),
            secret: "flk_inv_secret123".to_string(),
            node_id: "node-mac-1".to_string(),
            name: "Mac Mini".to_string(),
            os: "macos".to_string(),
            url: iroh_url.to_string(),
            fallback_urls: vec![
                "https://mac.example.ts.net/".to_string(),
                iroh_url.to_string(),
                "not-a-url".to_string(),
            ],
            expires_at: 1_900_000_000_000,
        };
        let encoded = encode_federation_invite(&payload).unwrap();
        assert!(encoded.starts_with(FEDERATION_INVITE_PREFIX));

        let decoded = decode_federation_invite(&format!("  `{encoded}`\n")).unwrap();
        assert_eq!(decoded.v, 1);
        assert_eq!(decoded.invite_id, "inv-abc123");
        assert_eq!(decoded.secret, "flk_inv_secret123");
        assert_eq!(decoded.node_id, "node-mac-1");
        assert_eq!(decoded.name, "Mac Mini");
        assert_eq!(decoded.url, iroh_url);
        assert_eq!(
            decoded.fallback_urls,
            vec!["https://mac.example.ts.net".to_string()]
        );

        assert!(decode_federation_invite("http://example.com").is_err());
        assert!(decode_federation_invite("flock-invite://v1/!!!").is_err());

        let bad_ver = FederationInvitePayload {
            v: 2,
            ..payload.clone()
        };
        assert!(encode_federation_invite(&bad_ver).is_err());
        let bad_ver_raw = format!(
            "{FEDERATION_INVITE_PREFIX}{}",
            base64url_encode(&serde_json::to_vec(&bad_ver).unwrap())
        );
        assert!(decode_federation_invite(&bad_ver_raw).is_err());

        let missing_secret = FederationInvitePayload {
            secret: "   ".to_string(),
            ..payload.clone()
        };
        assert!(encode_federation_invite(&missing_secret).is_err());

        let invalid_url = FederationInvitePayload {
            url: "ftp://bad.example.com".to_string(),
            ..payload
        };
        assert!(encode_federation_invite(&invalid_url).is_err());
    }

    #[test]
    fn iroh_pair_envelope_invite_variants_serde_roundtrip() {
        let req_env = IrohPairEnvelope::RedeemInvite {
            payload: InviteRedeemWireRequest {
                invite_id: "inv-1".to_string(),
                secret: "flk_inv_sec".to_string(),
                from_node_id: "node-b".to_string(),
                from_name: "Win PC".to_string(),
                from_os: "windows".to_string(),
                from_url: "iroh://abcdef".to_string(),
                from_fallback_urls: vec!["http://192.168.1.5:47200".to_string()],
                callback_token: "flk_fed_cb".to_string(),
            },
        };
        let req_decoded: IrohPairEnvelope =
            serde_json::from_str(&serde_json::to_string(&req_env).unwrap()).unwrap();
        assert_eq!(req_decoded, req_env);

        let resp_env = IrohPairResponse::InviteRedeemed {
            response: InviteRedeemWireResponse {
                target_node_id: "node-a".to_string(),
                target_name: "Mac Mini".to_string(),
                target_os: "macos".to_string(),
                issued_token: "flk_fed_issued".to_string(),
            },
        };
        let resp_decoded: IrohPairResponse =
            serde_json::from_str(&serde_json::to_string(&resp_env).unwrap()).unwrap();
        assert_eq!(resp_decoded, resp_env);
    }
}
