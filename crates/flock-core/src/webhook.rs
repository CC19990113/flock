use crate::error::{FlockError, Result};
use crate::types::{GoalTaskInput, SessionStrategy};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::str::FromStr;

pub const WEBHOOK_SIGNATURE_HEADER: &str = "x-flock-signature-256";
pub const WEBHOOK_EVENT_HEADER: &str = "x-flock-event";
pub const WEBHOOK_DELIVERY_HEADER: &str = "x-flock-delivery";
pub const WEBHOOK_TOKEN_HEADER: &str = "x-flock-webhook-token";
pub const WEBHOOK_TEST_EVENT: &str = "webhook.test";
pub const WEBHOOK_TOKEN_PREFIX: &str = "fwh_";
pub const MAX_WEBHOOK_NAME_CHARS: usize = 128;
pub const MAX_WEBHOOK_HEADERS: usize = 32;
pub const MAX_WEBHOOK_ERROR_BYTES: usize = 512;
pub const MAX_INBOUND_BODY_BYTES: usize = 1024 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub enum WebhookEventKind {
    #[serde(rename = "room.message.created")]
    RoomMessageCreated,
    #[serde(rename = "goal.status.changed")]
    GoalStatusChanged,
    #[serde(rename = "goal.attention_required")]
    GoalAttentionRequired,
    #[serde(rename = "peer.status.changed")]
    PeerStatusChanged,
    #[serde(rename = "delivery.failed")]
    DeliveryFailed,
}

impl WebhookEventKind {
    pub const ALL: &'static [WebhookEventKind] = &[
        Self::RoomMessageCreated,
        Self::GoalStatusChanged,
        Self::GoalAttentionRequired,
        Self::PeerStatusChanged,
        Self::DeliveryFailed,
    ];

    pub const fn as_str(&self) -> &'static str {
        match self {
            Self::RoomMessageCreated => "room.message.created",
            Self::GoalStatusChanged => "goal.status.changed",
            Self::GoalAttentionRequired => "goal.attention_required",
            Self::PeerStatusChanged => "peer.status.changed",
            Self::DeliveryFailed => "delivery.failed",
        }
    }
}

impl fmt::Display for WebhookEventKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for WebhookEventKind {
    type Err = FlockError;

    fn from_str(s: &str) -> Result<Self> {
        match s.trim() {
            "room.message.created" => Ok(Self::RoomMessageCreated),
            "goal.status.changed" => Ok(Self::GoalStatusChanged),
            "goal.attention_required" => Ok(Self::GoalAttentionRequired),
            "peer.status.changed" => Ok(Self::PeerStatusChanged),
            "delivery.failed" => Ok(Self::DeliveryFailed),
            other => Err(FlockError::InvalidRequest(format!(
                "unknown webhook event '{other}'"
            ))),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WebhookRetryPolicy {
    #[serde(default = "default_max_retries")]
    pub max_retries: u32,
    #[serde(default = "default_initial_backoff_ms")]
    pub initial_backoff_ms: u64,
    #[serde(default = "default_timeout_ms")]
    pub timeout_ms: u64,
}

fn default_max_retries() -> u32 {
    3
}

fn default_initial_backoff_ms() -> u64 {
    500
}

fn default_timeout_ms() -> u64 {
    5_000
}

fn default_true() -> bool {
    true
}

impl Default for WebhookRetryPolicy {
    fn default() -> Self {
        Self {
            max_retries: default_max_retries(),
            initial_backoff_ms: default_initial_backoff_ms(),
            timeout_ms: default_timeout_ms(),
        }
    }
}

impl WebhookRetryPolicy {
    pub fn normalized(mut self) -> Self {
        self.max_retries = self.max_retries.min(5);
        self.initial_backoff_ms = self.initial_backoff_ms.clamp(50, 30_000);
        self.timeout_ms = self.timeout_ms.clamp(500, 30_000);
        self
    }

    /// Computes exponential backoff delay (in ms) before retry `retry_index` (0-based).
    pub fn backoff_delay_ms(&self, retry_index: u32) -> u64 {
        let shift = retry_index.min(8);
        self.initial_backoff_ms
            .saturating_mul(1u64 << shift)
            .min(30_000)
    }
}

/// Persisted outbound webhook record. Never serialize directly to HTTP API responses;
/// convert via [`OutboundWebhook::to_view`] so `signing_secret` is never leaked.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OutboundWebhook {
    pub id: String,
    pub name: String,
    pub url: String,
    pub enabled: bool,
    pub events: Vec<WebhookEventKind>,
    pub signing_secret: Option<String>,
    pub headers: BTreeMap<String, String>,
    pub retry_policy: WebhookRetryPolicy,
    pub created_at: i64,
    pub updated_at: i64,
}

impl OutboundWebhook {
    pub fn subscribes_to(&self, event: WebhookEventKind) -> bool {
        self.events.is_empty() || self.events.contains(&event)
    }

    pub fn to_view(&self) -> OutboundWebhookView {
        OutboundWebhookView {
            id: self.id.clone(),
            name: self.name.clone(),
            url: self.url.clone(),
            enabled: self.enabled,
            events: self.events.clone(),
            has_signing_secret: self
                .signing_secret
                .as_deref()
                .is_some_and(|s| !s.is_empty()),
            headers: self.headers.clone(),
            retry_policy: self.retry_policy.clone(),
            created_at: self.created_at,
            updated_at: self.updated_at,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OutboundWebhookView {
    pub id: String,
    pub name: String,
    pub url: String,
    pub enabled: bool,
    pub events: Vec<WebhookEventKind>,
    pub has_signing_secret: bool,
    #[serde(default)]
    pub headers: BTreeMap<String, String>,
    #[serde(default)]
    pub retry_policy: WebhookRetryPolicy,
    pub created_at: i64,
    pub updated_at: i64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WebhookDeliveryStatus {
    Pending,
    Delivered,
    Failed,
}

impl WebhookDeliveryStatus {
    pub const fn as_str(&self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Delivered => "delivered",
            Self::Failed => "failed",
        }
    }
}

impl FromStr for WebhookDeliveryStatus {
    type Err = FlockError;

    fn from_str(s: &str) -> Result<Self> {
        match s.trim() {
            "pending" => Ok(Self::Pending),
            "delivered" => Ok(Self::Delivered),
            "failed" => Ok(Self::Failed),
            other => Err(FlockError::Storage(format!(
                "unknown webhook delivery status '{other}'"
            ))),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WebhookDeliveryLog {
    pub id: String,
    pub webhook_id: String,
    pub event: String,
    pub status: WebhookDeliveryStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub http_status: Option<u16>,
    pub duration_ms: u64,
    pub attempts: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error_summary: Option<String>,
    pub created_at: i64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InboundWebhookAction {
    #[default]
    SendMessage,
    CreateGoal,
}

impl InboundWebhookAction {
    pub const fn as_str(&self) -> &'static str {
        match self {
            Self::SendMessage => "send_message",
            Self::CreateGoal => "create_goal",
        }
    }
}

impl FromStr for InboundWebhookAction {
    type Err = FlockError;

    fn from_str(s: &str) -> Result<Self> {
        match s.trim() {
            "send_message" => Ok(Self::SendMessage),
            "create_goal" => Ok(Self::CreateGoal),
            other => Err(FlockError::InvalidRequest(format!(
                "unknown inbound webhook action '{other}'"
            ))),
        }
    }
}

/// Persisted inbound webhook record. Never serialize directly to HTTP API responses;
/// convert via [`InboundWebhook::to_view`] so `token_hash` and `signing_secret` are never leaked.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InboundWebhook {
    pub id: String,
    pub name: String,
    pub enabled: bool,
    pub token_hash: String,
    pub token_prefix: String,
    pub signing_secret: Option<String>,
    pub action: InboundWebhookAction,
    pub default_peer_id: Option<String>,
    pub default_room_id: Option<String>,
    pub default_cwd: Option<String>,
    pub default_session_strategy: Option<SessionStrategy>,
    pub default_model: Option<String>,
    pub allow_model_override: bool,
    pub created_at: i64,
    pub updated_at: i64,
    pub last_triggered_at: Option<i64>,
}

impl InboundWebhook {
    pub fn to_view(&self) -> InboundWebhookView {
        InboundWebhookView {
            id: self.id.clone(),
            name: self.name.clone(),
            enabled: self.enabled,
            token_prefix: self.token_prefix.clone(),
            has_signing_secret: self
                .signing_secret
                .as_deref()
                .is_some_and(|s| !s.is_empty()),
            action: self.action,
            default_peer_id: self.default_peer_id.clone(),
            default_room_id: self.default_room_id.clone(),
            default_cwd: self.default_cwd.clone(),
            default_session_strategy: self.default_session_strategy.clone(),
            default_model: self.default_model.clone(),
            allow_model_override: self.allow_model_override,
            endpoint_path: format!("/webhooks/in/{}", self.id),
            created_at: self.created_at,
            updated_at: self.updated_at,
            last_triggered_at: self.last_triggered_at,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InboundWebhookView {
    pub id: String,
    pub name: String,
    pub enabled: bool,
    pub token_prefix: String,
    pub has_signing_secret: bool,
    pub action: InboundWebhookAction,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_peer_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_room_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_cwd: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_session_strategy: Option<SessionStrategy>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_model: Option<String>,
    #[serde(default)]
    pub allow_model_override: bool,
    pub endpoint_path: String,
    pub created_at: i64,
    pub updated_at: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_triggered_at: Option<i64>,
}

/// Returned strictly once when creating an inbound webhook or rotating its bearer token.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InboundWebhookSecretResponse {
    pub webhook: InboundWebhookView,
    pub token: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CreateOutboundWebhookRequest {
    pub name: String,
    pub url: String,
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default)]
    pub events: Vec<WebhookEventKind>,
    #[serde(default)]
    pub signing_secret: Option<String>,
    #[serde(default)]
    pub headers: BTreeMap<String, String>,
    #[serde(default)]
    pub retry_policy: Option<WebhookRetryPolicy>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct UpdateOutboundWebhookRequest {
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub url: Option<String>,
    #[serde(default)]
    pub enabled: Option<bool>,
    #[serde(default)]
    pub events: Option<Vec<WebhookEventKind>>,
    /// Omit to keep existing secret; pass `""` to clear; pass non-empty to replace.
    #[serde(default)]
    pub signing_secret: Option<String>,
    #[serde(default)]
    pub headers: Option<BTreeMap<String, String>>,
    #[serde(default)]
    pub retry_policy: Option<WebhookRetryPolicy>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CreateInboundWebhookRequest {
    pub name: String,
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default)]
    pub signing_secret: Option<String>,
    #[serde(default)]
    pub action: InboundWebhookAction,
    #[serde(default)]
    pub default_peer_id: Option<String>,
    #[serde(default)]
    pub default_room_id: Option<String>,
    #[serde(default)]
    pub default_cwd: Option<String>,
    #[serde(default)]
    pub default_session_strategy: Option<SessionStrategy>,
    #[serde(default)]
    pub default_model: Option<String>,
    #[serde(default)]
    pub allow_model_override: bool,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct UpdateInboundWebhookRequest {
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub enabled: Option<bool>,
    /// Omit to keep existing secret; pass `""` to clear; pass non-empty to replace.
    #[serde(default)]
    pub signing_secret: Option<String>,
    #[serde(default)]
    pub action: Option<InboundWebhookAction>,
    #[serde(default)]
    pub default_peer_id: Option<String>,
    #[serde(default)]
    pub default_room_id: Option<String>,
    #[serde(default)]
    pub default_cwd: Option<String>,
    #[serde(default)]
    pub default_session_strategy: Option<SessionStrategy>,
    #[serde(default)]
    pub default_model: Option<String>,
    #[serde(default)]
    pub allow_model_override: Option<bool>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct InboundWebhookPayload {
    #[serde(default)]
    pub content: Option<String>,
    #[serde(default)]
    pub message: Option<String>,
    #[serde(default)]
    pub text: Option<String>,
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub acceptance: Option<String>,
    #[serde(default)]
    pub peer_id: Option<String>,
    #[serde(default)]
    pub room_id: Option<String>,
    #[serde(default)]
    pub cwd: Option<String>,
    #[serde(default)]
    pub workspace_path: Option<String>,
    #[serde(default)]
    pub session_strategy: Option<SessionStrategy>,
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub reply_to: Option<String>,
    #[serde(default)]
    pub from_peer: Option<String>,
    #[serde(default)]
    pub tasks: Option<Vec<GoalTaskInput>>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InboundWebhookTriggerResponse {
    pub ok: bool,
    pub webhook_id: String,
    pub action: InboundWebhookAction,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub room_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub goal_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effective_model: Option<String>,
    #[serde(default)]
    pub delivery_count: usize,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WebhookTestResponse {
    pub delivery: WebhookDeliveryLog,
}

pub fn validate_webhook_name(raw: &str) -> Result<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(FlockError::InvalidRequest(
            "webhook name cannot be empty".to_string(),
        ));
    }
    if trimmed.chars().count() > MAX_WEBHOOK_NAME_CHARS {
        return Err(FlockError::InvalidRequest(format!(
            "webhook name exceeds {MAX_WEBHOOK_NAME_CHARS} characters"
        )));
    }
    Ok(trimmed.to_string())
}

pub fn validate_webhook_url(raw: &str) -> Result<String> {
    if raw.chars().any(|c| c.is_control()) {
        return Err(FlockError::InvalidRequest(
            "webhook url cannot contain control characters".to_string(),
        ));
    }
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(FlockError::InvalidRequest(
            "webhook url cannot be empty".to_string(),
        ));
    }
    let parsed = url::Url::parse(trimmed).map_err(|e| {
        FlockError::InvalidRequest(format!("webhook url must be a valid http(s) URL: {e}"))
    })?;
    if !matches!(parsed.scheme(), "http" | "https") || parsed.host_str().is_none() {
        return Err(FlockError::InvalidRequest(
            "webhook url must use http:// or https:// with a host".to_string(),
        ));
    }
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return Err(FlockError::InvalidRequest(
            "webhook url must not embed userinfo credentials".to_string(),
        ));
    }
    Ok(trimmed.to_string())
}

pub fn validate_webhook_headers(headers: &BTreeMap<String, String>) -> Result<()> {
    if headers.len() > MAX_WEBHOOK_HEADERS {
        return Err(FlockError::InvalidRequest(format!(
            "too many custom headers (max {MAX_WEBHOOK_HEADERS})"
        )));
    }
    let mut normalized_names = BTreeSet::new();
    for (name, value) in headers {
        if name.is_empty() {
            return Err(FlockError::InvalidRequest(
                "custom header name cannot be empty".to_string(),
            ));
        }
        if name.trim() != name {
            return Err(FlockError::InvalidRequest(
                "custom header name cannot have surrounding whitespace".to_string(),
            ));
        }
        if !name
            .bytes()
            .all(|b| {
                b.is_ascii_alphanumeric()
                    || matches!(b, b'!' | b'#' | b'$' | b'%' | b'&' | b'\'' | b'*')
                    || matches!(b, b'+' | b'-' | b'.' | b'^' | b'_' | b'`' | b'|' | b'~')
            })
        {
            return Err(FlockError::InvalidRequest(format!(
                "invalid custom header name '{name}'"
            )));
        }
        if value.chars().any(|c| c == '\r' || c == '\n' || c == '\0') {
            return Err(FlockError::InvalidRequest(format!(
                "custom header '{name}' value contains forbidden control characters"
            )));
        }
        let lower = name.to_ascii_lowercase();
        if !normalized_names.insert(lower.clone()) {
            return Err(FlockError::InvalidRequest(format!(
                "duplicate custom header name '{name}'"
            )));
        }
        if matches!(
            lower.as_str(),
            "host"
                | "content-length"
                | "content-type"
                | "user-agent"
                | WEBHOOK_SIGNATURE_HEADER
                | WEBHOOK_EVENT_HEADER
                | WEBHOOK_DELIVERY_HEADER
        ) {
            return Err(FlockError::InvalidRequest(format!(
                "custom header '{name}' cannot override reserved header"
            )));
        }
    }
    Ok(())
}

pub fn normalize_optional_trimmed(value: Option<&str>) -> Option<String> {
    value
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

/// Validates optional `model` override aligned with the `model-override` contract:
/// whitespace-only becomes `None`; rejects leading `-` or control characters.
pub fn validate_optional_model(raw: Option<&str>) -> Result<Option<String>> {
    let Some(trimmed) = normalize_optional_trimmed(raw) else {
        return Ok(None);
    };
    if trimmed.starts_with('-') {
        return Err(FlockError::InvalidRequest(
            "model override cannot start with '-'".to_string(),
        ));
    }
    if trimmed.chars().any(|c| c.is_control()) {
        return Err(FlockError::InvalidRequest(
            "model override cannot contain control characters".to_string(),
        ));
    }
    Ok(Some(trimmed))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn event_kind_roundtrip_and_retry_backoff() {
        for kind in WebhookEventKind::ALL {
            let s = kind.as_str();
            assert_eq!(WebhookEventKind::from_str(s).unwrap(), *kind);
        }
        assert!(WebhookEventKind::from_str("unknown.event").is_err());

        let policy = WebhookRetryPolicy {
            max_retries: 99,
            initial_backoff_ms: 100,
            timeout_ms: 10,
        }
        .normalized();
        assert_eq!(policy.max_retries, 5);
        assert_eq!(policy.timeout_ms, 500);
        assert_eq!(policy.backoff_delay_ms(0), 100);
        assert_eq!(policy.backoff_delay_ms(1), 200);
        assert_eq!(policy.backoff_delay_ms(2), 400);
    }

    #[test]
    fn url_and_header_validation_reject_unsafe_inputs() {
        assert!(validate_webhook_url("https://example.com/hook").is_ok());
        assert!(validate_webhook_url("http://127.0.0.1:9999/hook").is_ok());
        assert!(validate_webhook_url("ftp://example.com/hook").is_err());
        assert!(validate_webhook_url("https://user:pass@example.com/hook").is_err());
        assert!(validate_webhook_url("https://example.com/hook\r\n").is_err());

        let mut ok_headers = BTreeMap::new();
        ok_headers.insert("X-Custom-Source".to_string(), "flock".to_string());
        assert!(validate_webhook_headers(&ok_headers).is_ok());

        let mut reserved = BTreeMap::new();
        reserved.insert("X-Flock-Signature-256".to_string(), "tamper".to_string());
        assert!(validate_webhook_headers(&reserved).is_err());

        let mut crlf = BTreeMap::new();
        crlf.insert("X-Custom".to_string(), "a\r\nb".to_string());
        assert!(validate_webhook_headers(&crlf).is_err());
    }

    #[test]
    fn views_never_expose_secret_or_hash_fields() {
        let out = OutboundWebhook {
            id: "out-1".to_string(),
            name: "CI".to_string(),
            url: "https://example.com/hook".to_string(),
            enabled: true,
            events: vec![WebhookEventKind::RoomMessageCreated],
            signing_secret: Some("unit-test-hmac-value".to_string()),
            headers: BTreeMap::new(),
            retry_policy: WebhookRetryPolicy::default(),
            created_at: 1,
            updated_at: 2,
        };
        let out_json = serde_json::to_string(&out.to_view()).unwrap();
        assert!(!out_json.contains("unit-test-hmac-value"));
        assert!(out_json.contains("\"has_signing_secret\":true"));

        let inb = InboundWebhook {
            id: "in-1".to_string(),
            name: "Trigger".to_string(),
            enabled: true,
            token_hash: "digest-hex-placeholder".to_string(),
            token_prefix: "fwh_abcd".to_string(),
            signing_secret: Some("unit-test-in-hmac".to_string()),
            action: InboundWebhookAction::SendMessage,
            default_peer_id: Some("codex".to_string()),
            default_room_id: None,
            default_cwd: Some("/tmp/ws".to_string()),
            default_session_strategy: None,
            default_model: Some("model-a".to_string()),
            allow_model_override: true,
            created_at: 1,
            updated_at: 2,
            last_triggered_at: None,
        };
        let inb_json = serde_json::to_string(&inb.to_view()).unwrap();
        assert!(!inb_json.contains("digest-hex-placeholder"));
        assert!(!inb_json.contains("unit-test-in-hmac"));
        assert!(inb_json.contains("\"endpoint_path\":\"/webhooks/in/in-1\""));
        assert!(inb_json.contains("\"allow_model_override\":true"));
    }
}
