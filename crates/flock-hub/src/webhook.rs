use crate::error::HubHttpError;
use crate::goal::CallerIdentity;
use crate::routes::ApiResult;
use crate::state::HubState;
use axum::{
    Json,
    body::Bytes,
    extract::{Path, Query, State},
    http::{
        HeaderMap, HeaderName, HeaderValue, StatusCode,
        header::{AUTHORIZATION, CONTENT_TYPE, RETRY_AFTER, USER_AGENT},
    },
    response::{IntoResponse, Response},
};
use flock_core::{
    CreateGoalRequest, CreateInboundWebhookRequest, CreateOutboundWebhookRequest, DeliveryStatus,
    FlockError, GoalStatus, GoalTaskInput, InboundWebhook, InboundWebhookAction,
    InboundWebhookPayload, InboundWebhookSecretResponse, InboundWebhookTriggerResponse,
    InboundWebhookView, MAX_INBOUND_BODY_BYTES, MAX_WEBHOOK_ERROR_BYTES, OutboundWebhook,
    OutboundWebhookView, SendMessageRequest, SessionStrategy, TargetRoute,
    UpdateInboundWebhookRequest, UpdateOutboundWebhookRequest, WEBHOOK_DELIVERY_HEADER,
    WEBHOOK_EVENT_HEADER, WEBHOOK_SIGNATURE_HEADER, WEBHOOK_TEST_EVENT, WEBHOOK_TOKEN_HEADER,
    WEBHOOK_TOKEN_PREFIX, WebhookDeliveryLog, WebhookDeliveryStatus, WebhookEventKind,
    WebhookTestResponse, WsUiEvent, normalize_optional_trimmed, now_unix_ms,
    truncate_utf8_bytes, validate_model_override, validate_optional_model,
    validate_webhook_headers, validate_webhook_name, validate_webhook_url,
};
use flock_store::FlockStore;
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant};
use uuid::Uuid;

const HMAC_BLOCK_SIZE: usize = 64;
const MAX_RETRY_CAP_SECS: u64 = 30;
const MAX_RETRY_DELAY_MS: u64 = MAX_RETRY_CAP_SECS * 1000;
const SIGNATURE_PREFIX: &str = "sha256=";
const INVALID_STORED_CUSTOM_HEADERS: &str = "invalid stored custom header configuration";

/// Runtime coordinator for outbound event dispatch and transition deduplication.
pub struct WebhookRuntime {
    outbound_cache: RwLock<Vec<OutboundWebhook>>,
    has_enabled_outbound: AtomicBool,
    last_goal_statuses: Mutex<HashMap<String, GoalStatus>>,
    last_peer_states: Mutex<HashMap<String, (bool, bool)>>,
    last_failed_deliveries: Mutex<HashSet<String>>,
}

impl WebhookRuntime {
    pub fn from_store(store: &FlockStore) -> Self {
        let initial = Self::load_outbound_webhooks(store).unwrap_or_default();
        let has_enabled = initial.iter().any(|w| w.enabled);
        Self {
            outbound_cache: RwLock::new(initial),
            has_enabled_outbound: AtomicBool::new(has_enabled),
            last_goal_statuses: Mutex::new(HashMap::new()),
            last_peer_states: Mutex::new(HashMap::new()),
            last_failed_deliveries: Mutex::new(HashSet::new()),
        }
    }

    pub fn reload_from_store(&self, store: &FlockStore) {
        if let Some(hooks) = Self::load_outbound_webhooks(store) {
            let has_enabled = hooks.iter().any(|w| w.enabled);
            if let Ok(mut guard) = self.outbound_cache.write() {
                *guard = hooks;
            }
            self.has_enabled_outbound.store(has_enabled, Ordering::Release);
        }
    }

    fn load_outbound_webhooks(store: &FlockStore) -> Option<Vec<OutboundWebhook>> {
        match store.list_outbound_webhooks_tolerant() {
            Ok((hooks, issues)) => {
                for issue in issues {
                    tracing::warn!(
                        webhook_id = %issue.id,
                        field = issue.field,
                        "skipping outbound webhook with invalid stored configuration"
                    );
                }
                Some(hooks)
            }
            Err(_) => {
                tracing::warn!("failed to load outbound webhook cache");
                None
            }
        }
    }

    /// Evaluates a [`WsUiEvent`] and asynchronously dispatches matching outbound webhooks.
    /// When no outbound webhook is enabled, returns after a single atomic load.
    pub fn dispatch_ui_event(
        self: &Arc<Self>,
        store: &FlockStore,
        http_client: &reqwest::Client,
        event: &WsUiEvent,
    ) {
        if !self.has_enabled_outbound.load(Ordering::Acquire) {
            return;
        }
        let Some((kind, data)) = self.map_ui_event(event) else {
            return;
        };
        let targets: Vec<OutboundWebhook> = match self.outbound_cache.read() {
            Ok(guard) => guard
                .iter()
                .filter(|w| w.enabled && w.subscribes_to(kind))
                .cloned()
                .collect(),
            Err(_) => return,
        };
        if targets.is_empty() {
            return;
        }
        let Ok(handle) = tokio::runtime::Handle::try_current() else {
            return;
        };
        for hook in targets {
            let store = store.clone();
            let client = http_client.clone();
            let event_name = kind.as_str().to_string();
            let payload = data.clone();
            handle.spawn(async move {
                let _ = deliver_outbound(
                    &store,
                    &client,
                    &hook,
                    &event_name,
                    payload,
                )
                .await;
            });
        }
    }

    fn map_ui_event(&self, event: &WsUiEvent) -> Option<(WebhookEventKind, Value)> {
        match event {
            WsUiEvent::MessageCreated(msg) => Some((
                WebhookEventKind::RoomMessageCreated,
                serde_json::to_value(msg).ok()?,
            )),
            WsUiEvent::GoalUpdated(detail) => {
                let changed = if let Ok(mut guard) = self.last_goal_statuses.lock() {
                    let prev = guard.insert(detail.goal.id.clone(), detail.goal.status);
                    prev != Some(detail.goal.status)
                } else {
                    true
                };
                if !changed {
                    return None;
                }
                Some((
                    WebhookEventKind::GoalStatusChanged,
                    json!({
                        "goal_id": detail.goal.id,
                        "title": detail.goal.title,
                        "room_id": detail.goal.room_id,
                        "status": detail.goal.status,
                        "updated_at": detail.goal.updated_at,
                    }),
                ))
            }
            WsUiEvent::GoalAttention(attn) => Some((
                WebhookEventKind::GoalAttentionRequired,
                serde_json::to_value(attn).ok()?,
            )),
            WsUiEvent::PeerUpdated(summary) => {
                let next = (summary.online, summary.busy);
                let changed = if let Ok(mut guard) = self.last_peer_states.lock() {
                    let prev = guard.insert(summary.profile.id.clone(), next);
                    prev != Some(next)
                } else {
                    true
                };
                if !changed {
                    return None;
                }
                Some((
                    WebhookEventKind::PeerStatusChanged,
                    json!({
                        "peer_id": summary.profile.id,
                        "display_name": summary.profile.display_name,
                        "online": summary.online,
                        "busy": summary.busy,
                        "active_sessions": summary.active_sessions,
                        "queued_deliveries": summary.queued_deliveries,
                    }),
                ))
            }
            WsUiEvent::DeliveryUpdated(delivery) => {
                if delivery.status != DeliveryStatus::Failed {
                    return None;
                }
                let first_failure = if let Ok(mut guard) = self.last_failed_deliveries.lock() {
                    if guard.len() > 2048 {
                        guard.clear();
                    }
                    guard.insert(delivery.id.clone())
                } else {
                    true
                };
                if !first_failure {
                    return None;
                }
                Some((
                    WebhookEventKind::DeliveryFailed,
                    serde_json::to_value(delivery).ok()?,
                ))
            }
            _ => None,
        }
    }
}

// ---------------------------------------------------------------------------
// Pure-Rust crypto helpers (reusing existing `sha2`, zero new dependencies)
// ---------------------------------------------------------------------------

pub fn sha256_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    bytes_to_hex(&digest)
}

pub fn hmac_sha256_hex(secret: &[u8], message: &[u8]) -> String {
    let mut key_block = [0u8; HMAC_BLOCK_SIZE];
    if secret.len() > HMAC_BLOCK_SIZE {
        let hashed = Sha256::digest(secret);
        key_block[..hashed.len()].copy_from_slice(&hashed);
    } else {
        key_block[..secret.len()].copy_from_slice(secret);
    }

    let mut ipad = [0x36u8; HMAC_BLOCK_SIZE];
    let mut opad = [0x5cu8; HMAC_BLOCK_SIZE];
    for i in 0..HMAC_BLOCK_SIZE {
        ipad[i] ^= key_block[i];
        opad[i] ^= key_block[i];
    }

    let mut inner = Sha256::new();
    inner.update(ipad);
    inner.update(message);
    let inner_hash = inner.finalize();

    let mut outer = Sha256::new();
    outer.update(opad);
    outer.update(inner_hash);
    let outer_hash = outer.finalize();
    bytes_to_hex(&outer_hash)
}

pub fn format_signature_header(secret: &str, body: &[u8]) -> String {
    format!(
        "{SIGNATURE_PREFIX}{}",
        hmac_sha256_hex(secret.as_bytes(), body)
    )
}

pub fn verify_signature_header(secret: &str, body: &[u8], header_value: &str) -> bool {
    let provided = header_value.trim();
    let provided_hex = provided
        .strip_prefix(SIGNATURE_PREFIX)
        .unwrap_or(provided)
        .to_ascii_lowercase();
    let expected_hex = hmac_sha256_hex(secret.as_bytes(), body);
    constant_time_eq_bytes(provided_hex.as_bytes(), expected_hex.as_bytes())
}

pub fn constant_time_eq_bytes(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (&x, &y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

fn bytes_to_hex(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0f) as usize] as char);
    }
    out
}

/// Generates a random inbound webhook token, returning `(plaintext, prefix, sha256_hash)`.
pub fn generate_inbound_token() -> (String, String, String) {
    let raw = format!(
        "{WEBHOOK_TOKEN_PREFIX}{}{}",
        Uuid::new_v4().simple(),
        Uuid::new_v4().simple()
    );
    let prefix: String = raw.chars().take(12).collect();
    let hash = sha256_hex(raw.as_bytes());
    (raw, prefix, hash)
}

fn sanitize_error_summary(raw: &str, secret: Option<&str>) -> String {
    let mut cleaned = raw.trim().to_string();
    if let Some(sec) = secret
        && !sec.is_empty()
    {
        cleaned = cleaned.replace(sec, "[redacted]");
    }
    truncate_utf8_bytes(&cleaned, MAX_WEBHOOK_ERROR_BYTES)
}

fn convert_custom_headers(
    headers: &BTreeMap<String, String>,
) -> std::result::Result<Vec<(HeaderName, HeaderValue)>, ()> {
    headers
        .iter()
        .map(|(name, value)| {
            let header_name = HeaderName::from_bytes(name.as_bytes()).map_err(|_| ())?;
            let header_value = HeaderValue::from_str(value).map_err(|_| ())?;
            Ok((header_name, header_value))
        })
        .collect()
}

fn validate_outbound_headers(
    headers: &BTreeMap<String, String>,
) -> std::result::Result<(), FlockError> {
    validate_webhook_headers(headers)?;
    convert_custom_headers(headers).map(|_| ()).map_err(|_| {
        FlockError::InvalidRequest("custom header name or value is invalid".to_string())
    })
}

fn prepare_outbound_headers(
    headers: &BTreeMap<String, String>,
) -> std::result::Result<Vec<(HeaderName, HeaderValue)>, ()> {
    validate_webhook_headers(headers).map_err(|_| ())?;
    convert_custom_headers(headers)
}

fn webhook_write_error_kind(err: &FlockError) -> &'static str {
    match err {
        FlockError::Storage(_) => "storage",
        _ => "other",
    }
}

fn persist_delivery_log(store: &FlockStore, log: &WebhookDeliveryLog) {
    if let Err(err) = store.insert_webhook_delivery_log(log) {
        tracing::warn!(
            webhook_id = %log.webhook_id,
            error_kind = webhook_write_error_kind(&err),
            "failed to persist webhook delivery log"
        );
    }
}

fn is_retryable_status(status: u16) -> bool {
    status == 408 || status == 429 || (500..=599).contains(&status)
}

fn retry_after_ms(status: u16, headers: &HeaderMap) -> Option<u64> {
    if !matches!(status, 429 | 503) {
        return None;
    }
    let mut values = headers.get_all(RETRY_AFTER).into_iter();
    let seconds = values.next()?.to_str().ok()?.trim_matches([' ', '\t']);
    if values.next().is_some() || !seconds.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let millis = seconds.parse::<u64>().ok()?.checked_mul(1000)?;
    Some(millis.min(MAX_RETRY_DELAY_MS))
}

// ---------------------------------------------------------------------------
// Outbound HTTP delivery engine
// ---------------------------------------------------------------------------

pub async fn deliver_outbound(
    store: &FlockStore,
    client: &reqwest::Client,
    webhook: &OutboundWebhook,
    event_name: &str,
    data: Value,
) -> WebhookDeliveryLog {
    let delivery_id = Uuid::new_v4().to_string();
    let created_at = now_unix_ms();
    let envelope = json!({
        "id": delivery_id,
        "event": event_name,
        "timestamp": created_at,
        "data": data,
    });
    let body_bytes = serde_json::to_vec(&envelope).unwrap_or_else(|_| b"{}".to_vec());
    let policy = webhook.retry_policy.clone().normalized();
    let timeout = Duration::from_millis(policy.timeout_ms.min(MAX_RETRY_CAP_SECS * 1000));
    let secret = webhook
        .signing_secret
        .as_deref()
        .filter(|s| !s.is_empty());

    let started = Instant::now();
    let custom_headers = match prepare_outbound_headers(&webhook.headers) {
        Ok(headers) => headers,
        Err(()) => {
            let log = WebhookDeliveryLog {
                id: delivery_id,
                webhook_id: webhook.id.clone(),
                event: event_name.to_string(),
                status: WebhookDeliveryStatus::Failed,
                http_status: None,
                duration_ms: started.elapsed().as_millis() as u64,
                attempts: 0,
                error_summary: Some(INVALID_STORED_CUSTOM_HEADERS.to_string()),
                created_at,
            };
            persist_delivery_log(store, &log);
            tracing::warn!(
                webhook_id = %webhook.id,
                "outbound webhook blocked due to invalid stored custom headers"
            );
            return log;
        }
    };
    let mut attempts: u32 = 0;
    let mut last_http_status: Option<u16> = None;
    let mut last_error: Option<String> = None;
    let mut delivered = false;

    for attempt_idx in 0..=policy.max_retries {
        attempts = attempt_idx + 1;
        let mut req = client
            .post(&webhook.url)
            .timeout(timeout)
            .header(CONTENT_TYPE, "application/json")
            .header(USER_AGENT, "flock-webhook/1")
            .header(WEBHOOK_EVENT_HEADER, event_name)
            .header(WEBHOOK_DELIVERY_HEADER, &delivery_id);

        if let Some(sec) = secret {
            req = req.header(
                WEBHOOK_SIGNATURE_HEADER,
                format_signature_header(sec, &body_bytes),
            );
        }
        for (name, value) in &custom_headers {
            req = req.header(name.clone(), value.clone());
        }

        let retry_after = match req.body(body_bytes.clone()).send().await {
            Ok(resp) => {
                let status_code = resp.status().as_u16();
                last_http_status = Some(status_code);
                if resp.status().is_success() {
                    delivered = true;
                    last_error = None;
                    break;
                }
                last_error = Some(format!("HTTP {status_code}"));
                if !is_retryable_status(status_code) {
                    break;
                }
                retry_after_ms(status_code, resp.headers())
            }
            Err(err) => {
                last_http_status = None;
                // Transport errors can include the destination URL in their display text.
                last_error = Some(if err.is_timeout() {
                    format!("request timed out after {}ms", policy.timeout_ms)
                } else if err.is_connect() {
                    "connection failed".to_string()
                } else if err.is_redirect() {
                    "redirect failed".to_string()
                } else if err.is_builder() {
                    "invalid request".to_string()
                } else {
                    "request failed".to_string()
                });
                None
            }
        };

        if attempt_idx < policy.max_retries {
            let delay_ms = retry_after.unwrap_or_else(|| policy.backoff_delay_ms(attempt_idx));
            tokio::time::sleep(Duration::from_millis(delay_ms)).await;
        }
    }

    let log = WebhookDeliveryLog {
        id: delivery_id,
        webhook_id: webhook.id.clone(),
        event: event_name.to_string(),
        status: if delivered {
            WebhookDeliveryStatus::Delivered
        } else {
            WebhookDeliveryStatus::Failed
        },
        http_status: last_http_status,
        duration_ms: started.elapsed().as_millis() as u64,
        attempts,
        error_summary: last_error.map(|e| sanitize_error_summary(&e, secret)),
        created_at,
    };

    persist_delivery_log(store, &log);
    tracing::info!(
        webhook_id = %webhook.id,
        delivery_id = %log.id,
        event = %log.event,
        status = %log.status.as_str(),
        http_status = ?log.http_status,
        attempts = log.attempts,
        duration_ms = log.duration_ms,
        "outbound webhook delivery finished"
    );
    log
}

// ---------------------------------------------------------------------------
// Inbound trigger route (`POST /webhooks/in/{id}`)
// ---------------------------------------------------------------------------

fn extract_inbound_token(headers: &HeaderMap) -> Option<String> {
    if let Some(auth) = headers.get(AUTHORIZATION).and_then(|v| v.to_str().ok()) {
        let trimmed = auth.trim();
        if let Some(rest) = trimmed
            .strip_prefix("Bearer ")
            .or_else(|| trimmed.strip_prefix("bearer "))
        {
            let tok = rest.trim();
            if !tok.is_empty() {
                return Some(tok.to_string());
            }
        }
    }
    headers
        .get(WEBHOOK_TOKEN_HEADER)
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

/// Builds a [`TargetRoute`] from resolved inbound webhook parameters.
fn build_inbound_target_route(
    peer_id: String,
    session_strategy: SessionStrategy,
    effective_model: Option<&str>,
) -> TargetRoute {
    TargetRoute {
        peer_id,
        session_strategy,
        model: effective_model.map(str::to_string),
    }
}

/// Builds a [`GoalTaskInput`] from resolved inbound webhook parameters.
fn build_inbound_goal_task(
    key: String,
    title: String,
    instruction: String,
    assignee_peer: String,
    workspace_path: Option<String>,
    effective_model: Option<&str>,
) -> GoalTaskInput {
    GoalTaskInput {
        loop_config: None,
        key,
        title,
        instruction,
        assignee_peer,
        blocked_by: Vec::new(),
        workspace_path,
        projection: None,
        lock_key: None,
        verify_cmd: None,
        model: effective_model.map(str::to_string),
    }
}

fn resolve_inbound_session_strategy(
    payload_strategy: Option<SessionStrategy>,
    default_strategy: Option<SessionStrategy>,
    cwd: Option<&str>,
) -> SessionStrategy {
    match payload_strategy.or(default_strategy) {
        Some(SessionStrategy::New { title, cwd: None }) => SessionStrategy::New {
            title,
            cwd: cwd.map(str::to_string),
        },
        Some(other) => other,
        None => {
            if let Some(ws) = cwd {
                SessionStrategy::New {
                    title: None,
                    cwd: Some(ws.to_string()),
                }
            } else {
                SessionStrategy::Auto
            }
        }
    }
}

pub enum WebhookHttpError {
    Unauthorized(String),
    Forbidden(String),
    Hub(HubHttpError),
}

impl From<FlockError> for WebhookHttpError {
    fn from(err: FlockError) -> Self {
        Self::Hub(HubHttpError(err))
    }
}

impl From<HubHttpError> for WebhookHttpError {
    fn from(err: HubHttpError) -> Self {
        Self::Hub(err)
    }
}

impl IntoResponse for WebhookHttpError {
    fn into_response(self) -> Response {
        match self {
            Self::Unauthorized(msg) => (StatusCode::UNAUTHORIZED, Json(json!({ "error": msg }))).into_response(),
            Self::Forbidden(msg) => (StatusCode::FORBIDDEN, Json(json!({ "error": msg }))).into_response(),
            Self::Hub(err) => err.into_response(),
        }
    }
}

pub async fn trigger_inbound_webhook(
    Path(id): Path<String>,
    State(state): State<Arc<HubState>>,
    headers: HeaderMap,
    body: Bytes,
) -> std::result::Result<Json<InboundWebhookTriggerResponse>, WebhookHttpError> {
    if body.len() > MAX_INBOUND_BODY_BYTES {
        return Err(FlockError::InvalidRequest("webhook payload too large".to_string()).into());
    }

    let webhook = state
        .store
        .get_inbound_webhook(&id)?
        .ok_or_else(|| FlockError::NotFound(format!("inbound webhook '{id}'")))?;

    if !webhook.enabled {
        return Err(WebhookHttpError::Forbidden(
            "inbound webhook is disabled".to_string(),
        ));
    }

    let Some(token) = extract_inbound_token(&headers) else {
        return Err(WebhookHttpError::Unauthorized("missing webhook token".to_string()));
    };
    let provided_hash = sha256_hex(token.as_bytes());
    if !constant_time_eq_bytes(provided_hash.as_bytes(), webhook.token_hash.as_bytes()) {
        return Err(WebhookHttpError::Unauthorized("invalid webhook token".to_string()));
    }

    if let Some(ref secret) = webhook.signing_secret
        && !secret.is_empty()
    {
        let Some(sig) = headers
            .get(WEBHOOK_SIGNATURE_HEADER)
            .and_then(|v| v.to_str().ok())
        else {
            return Err(WebhookHttpError::Unauthorized(
                "missing X-Flock-Signature-256 header".to_string(),
            ));
        };
        if !verify_signature_header(secret, &body, sig) {
            return Err(WebhookHttpError::Unauthorized(
                "invalid X-Flock-Signature-256 signature".to_string(),
            ));
        }
    }

    let payload: InboundWebhookPayload = serde_json::from_slice(&body)
        .map_err(|e| FlockError::InvalidRequest(format!("invalid JSON payload: {e}")))?;

    dispatch_inbound(state, webhook, payload).await
}

async fn dispatch_inbound(
    state: Arc<HubState>,
    webhook: InboundWebhook,
    payload: InboundWebhookPayload,
) -> std::result::Result<Json<InboundWebhookTriggerResponse>, WebhookHttpError> {
    let payload_model = validate_optional_model(payload.model.as_deref())?;
    let default_model = validate_optional_model(webhook.default_model.as_deref())?;
    let effective_model = if webhook.allow_model_override {
        payload_model.or(default_model)
    } else {
        default_model
    };

    let resolved_cwd = normalize_optional_trimmed(
        payload
            .cwd
            .as_deref()
            .or(payload.workspace_path.as_deref())
            .or(webhook.default_cwd.as_deref()),
    );
    let resolved_peer = normalize_optional_trimmed(
        payload
            .peer_id
            .as_deref()
            .or(webhook.default_peer_id.as_deref()),
    );
    let resolved_room = normalize_optional_trimmed(
        payload
            .room_id
            .as_deref()
            .or(webhook.default_room_id.as_deref()),
    );
    let canonical_sender = format!("webhook:{}", webhook.id);
    if let Some(claimed) = normalize_optional_trimmed(payload.from_peer.as_deref())
        && claimed != canonical_sender
    {
        return Err(WebhookHttpError::Forbidden(
            "inbound webhook payload cannot spoof from_peer".to_string(),
        ));
    }

    let response = match webhook.action {
        InboundWebhookAction::SendMessage => {
            let target_peer = resolved_peer.ok_or_else(|| {
                FlockError::InvalidRequest(
                    "peer_id is required (set default_peer_id or pass peer_id in payload)"
                        .to_string(),
                )
            })?;
            let content = normalize_optional_trimmed(
                payload
                    .content
                    .as_deref()
                    .or(payload.message.as_deref())
                    .or(payload.text.as_deref()),
            )
            .ok_or_else(|| {
                FlockError::InvalidRequest(
                    "content (or message/text) cannot be empty".to_string(),
                )
            })?;
            let strategy = resolve_inbound_session_strategy(
                payload.session_strategy,
                webhook.default_session_strategy.clone(),
                resolved_cwd.as_deref(),
            );
            let target = build_inbound_target_route(
                target_peer,
                strategy,
                effective_model.as_deref(),
            );
            let sent = crate::queue::validate_and_enqueue(
                &state,
                SendMessageRequest {
                    from_peer: Some(canonical_sender),
                    from_session: None,
                    room_id: resolved_room,
                    room_title: payload.title,
                    targets: vec![target],
                    content,
                    reply_to: payload.reply_to,
                    attachments: None,
                },
            )
            .await?;
            InboundWebhookTriggerResponse {
                ok: true,
                webhook_id: webhook.id.clone(),
                action: webhook.action,
                message_id: Some(sent.message_id),
                room_id: Some(sent.room_id),
                goal_id: None,
                effective_model,
                delivery_count: sent.deliveries.len(),
            }
        }
        InboundWebhookAction::CreateGoal => {
            let pinned = normalize_optional_trimmed(webhook.default_cwd.as_deref());
            let pinned_workspace = pinned.is_some();
            let workspace_path = pinned.or(resolved_cwd).ok_or_else(|| {
                FlockError::InvalidRequest(
                    "cwd/workspace_path is required for create_goal action".to_string(),
                )
            })?;
            let body_text = normalize_optional_trimmed(
                payload
                    .description
                    .as_deref()
                    .or(payload.content.as_deref())
                    .or(payload.message.as_deref())
                    .or(payload.text.as_deref()),
            );
            let title = normalize_optional_trimmed(payload.title.as_deref())
                .or_else(|| body_text.as_deref().map(|s| truncate_utf8_bytes(s, 80)))
                .ok_or_else(|| {
                    FlockError::InvalidRequest("title or description is required".to_string())
                })?;
            let description = body_text.unwrap_or_else(|| title.clone());
            let tasks = match payload.tasks {
                Some(mut list) if !list.is_empty() => {
                    for task in &mut list {
                        // The goal and every task must use the same approved directory.
                        task.workspace_path = Some(workspace_path.clone());
                        let task_model = validate_model_override(task.model.as_deref())?;
                        if let Some(m) = task_model {
                            if !webhook.allow_model_override {
                                return Err(WebhookHttpError::Forbidden(
                                    "model override is disabled for this inbound webhook"
                                        .to_string(),
                                ));
                            }
                            task.model = Some(m);
                        } else {
                            task.model = effective_model.clone();
                        }
                    }
                    list
                }
                _ => {
                    let assignee = resolved_peer.ok_or_else(|| {
                        FlockError::InvalidRequest(
                            "peer_id (or tasks) is required for create_goal action".to_string(),
                        )
                    })?;
                    vec![build_inbound_goal_task(
                        "t1".to_string(),
                        title.clone(),
                        description.clone(),
                        assignee,
                        Some(workspace_path.clone()),
                        effective_model.as_deref(),
                    )]
                }
            };
            let caller = CallerIdentity::Webhook {
                sender: canonical_sender,
                pinned_workspace,
            };
            let detail = crate::goal::validate_and_create_goal(
                &state,
                &caller,
                CreateGoalRequest {
                    title,
                    description,
                    acceptance: payload.acceptance,
                    workspace_path,
                    from_peer: None,
                    from_session: None,
                    callback_mode: None,
                    lease_timeout_secs: None,
                    parent_goal_id: None,
                    parent_task_id: None,
                    tasks,
                },
            )
            .await?;
            InboundWebhookTriggerResponse {
                ok: true,
                webhook_id: webhook.id.clone(),
                action: webhook.action,
                message_id: None,
                room_id: Some(detail.goal.room_id),
                goal_id: Some(detail.goal.id),
                effective_model,
                delivery_count: detail.tasks.len(),
            }
        }
    };

    if let Err(err) = state
        .store
        .touch_inbound_webhook_triggered(&webhook.id, now_unix_ms())
    {
        tracing::warn!(
            webhook_id = %webhook.id,
            error_kind = webhook_write_error_kind(&err),
            "failed to update inbound webhook trigger time"
        );
    }
    Ok(Json(response))
}

// ---------------------------------------------------------------------------
// Admin CRUD API routes (`/api/webhooks/...`)
// ---------------------------------------------------------------------------

#[derive(Debug, Deserialize)]
pub struct DeliveriesQuery {
    #[serde(default)]
    pub limit: Option<usize>,
    #[serde(default)]
    pub webhook_id: Option<String>,
}

pub async fn list_outbound_webhooks(
    State(state): State<Arc<HubState>>,
) -> ApiResult<Vec<OutboundWebhookView>> {
    let hooks = state.store.list_outbound_webhooks()?;
    Ok(Json(hooks.iter().map(OutboundWebhook::to_view).collect()))
}

pub async fn get_outbound_webhook(
    Path(id): Path<String>,
    State(state): State<Arc<HubState>>,
) -> ApiResult<OutboundWebhookView> {
    let hook = state
        .store
        .get_outbound_webhook(&id)?
        .ok_or_else(|| FlockError::NotFound(format!("outbound webhook '{id}'")))?;
    Ok(Json(hook.to_view()))
}

pub async fn create_outbound_webhook(
    State(state): State<Arc<HubState>>,
    Json(req): Json<CreateOutboundWebhookRequest>,
) -> std::result::Result<(StatusCode, Json<OutboundWebhookView>), HubHttpError> {
    let name = validate_webhook_name(&req.name)?;
    let url = validate_webhook_url(&req.url)?;
    validate_outbound_headers(&req.headers)?;
    let now = now_unix_ms();
    let hook = OutboundWebhook {
        id: format!("wh_out_{}", Uuid::new_v4().simple()),
        name,
        url,
        enabled: req.enabled,
        events: req.events,
        signing_secret: normalize_optional_trimmed(req.signing_secret.as_deref()),
        headers: req.headers,
        retry_policy: req.retry_policy.unwrap_or_default().normalized(),
        created_at: now,
        updated_at: now,
    };
    state.store.upsert_outbound_webhook(&hook)?;
    state.webhooks.reload_from_store(&state.store);
    Ok((StatusCode::CREATED, Json(hook.to_view())))
}

pub async fn update_outbound_webhook(
    Path(id): Path<String>,
    State(state): State<Arc<HubState>>,
    Json(req): Json<UpdateOutboundWebhookRequest>,
) -> ApiResult<OutboundWebhookView> {
    let mut hook = state
        .store
        .get_outbound_webhook(&id)?
        .ok_or_else(|| FlockError::NotFound(format!("outbound webhook '{id}'")))?;
    if let Some(raw_name) = req.name {
        hook.name = validate_webhook_name(&raw_name)?;
    }
    if let Some(raw_url) = req.url {
        hook.url = validate_webhook_url(&raw_url)?;
    }
    if let Some(enabled) = req.enabled {
        hook.enabled = enabled;
    }
    if let Some(events) = req.events {
        hook.events = events;
    }
    if let Some(secret) = req.signing_secret {
        hook.signing_secret = normalize_optional_trimmed(Some(&secret));
    }
    if let Some(headers) = req.headers {
        validate_outbound_headers(&headers)?;
        hook.headers = headers;
    }
    if let Some(policy) = req.retry_policy {
        hook.retry_policy = policy.normalized();
    }
    validate_outbound_headers(&hook.headers)?;
    hook.updated_at = now_unix_ms();
    state.store.upsert_outbound_webhook(&hook)?;
    state.webhooks.reload_from_store(&state.store);
    Ok(Json(hook.to_view()))
}

pub async fn delete_outbound_webhook(
    Path(id): Path<String>,
    State(state): State<Arc<HubState>>,
) -> ApiResult<Value> {
    let deleted = state.store.delete_outbound_webhook(&id)?;
    if !deleted {
        return Err(FlockError::NotFound(format!("outbound webhook '{id}'")).into());
    }
    state.webhooks.reload_from_store(&state.store);
    Ok(Json(json!({ "deleted": true, "id": id })))
}

pub async fn test_outbound_webhook(
    Path(id): Path<String>,
    State(state): State<Arc<HubState>>,
) -> ApiResult<WebhookTestResponse> {
    let hook = state
        .store
        .get_outbound_webhook(&id)?
        .ok_or_else(|| FlockError::NotFound(format!("outbound webhook '{id}'")))?;
    let payload = json!({
        "webhook_id": hook.id,
        "name": hook.name,
        "message": "Flock webhook test delivery",
    });
    let delivery = deliver_outbound(
        &state.store,
        &state.http_client,
        &hook,
        WEBHOOK_TEST_EVENT,
        payload,
    )
    .await;
    Ok(Json(WebhookTestResponse { delivery }))
}

pub async fn list_outbound_deliveries(
    Path(id): Path<String>,
    Query(q): Query<DeliveriesQuery>,
    State(state): State<Arc<HubState>>,
) -> ApiResult<Vec<WebhookDeliveryLog>> {
    let _ = state
        .store
        .get_outbound_webhook(&id)?
        .ok_or_else(|| FlockError::NotFound(format!("outbound webhook '{id}'")))?;
    let logs = state
        .store
        .list_webhook_delivery_logs(Some(&id), q.limit.unwrap_or(50))?;
    Ok(Json(logs))
}

pub async fn list_all_deliveries(
    Query(q): Query<DeliveriesQuery>,
    State(state): State<Arc<HubState>>,
) -> ApiResult<Vec<WebhookDeliveryLog>> {
    let logs = state
        .store
        .list_webhook_delivery_logs(q.webhook_id.as_deref(), q.limit.unwrap_or(100))?;
    Ok(Json(logs))
}

pub async fn list_inbound_webhooks(
    State(state): State<Arc<HubState>>,
) -> ApiResult<Vec<InboundWebhookView>> {
    let hooks = state.store.list_inbound_webhooks()?;
    Ok(Json(hooks.iter().map(InboundWebhook::to_view).collect()))
}

pub async fn get_inbound_webhook(
    Path(id): Path<String>,
    State(state): State<Arc<HubState>>,
) -> ApiResult<InboundWebhookView> {
    let hook = state
        .store
        .get_inbound_webhook(&id)?
        .ok_or_else(|| FlockError::NotFound(format!("inbound webhook '{id}'")))?;
    Ok(Json(hook.to_view()))
}

pub async fn create_inbound_webhook(
    State(state): State<Arc<HubState>>,
    Json(req): Json<CreateInboundWebhookRequest>,
) -> std::result::Result<(StatusCode, Json<InboundWebhookSecretResponse>), HubHttpError> {
    let name = validate_webhook_name(&req.name)?;
    let default_model = validate_optional_model(req.default_model.as_deref())?;
    let (token, token_prefix, token_hash) = generate_inbound_token();
    let now = now_unix_ms();
    let hook = InboundWebhook {
        id: format!("wh_in_{}", Uuid::new_v4().simple()),
        name,
        enabled: req.enabled,
        token_hash,
        token_prefix,
        signing_secret: normalize_optional_trimmed(req.signing_secret.as_deref()),
        action: req.action,
        default_peer_id: normalize_optional_trimmed(req.default_peer_id.as_deref()),
        default_room_id: normalize_optional_trimmed(req.default_room_id.as_deref()),
        default_cwd: normalize_optional_trimmed(req.default_cwd.as_deref()),
        default_session_strategy: req.default_session_strategy,
        default_model,
        allow_model_override: req.allow_model_override,
        created_at: now,
        updated_at: now,
        last_triggered_at: None,
    };
    state.store.upsert_inbound_webhook(&hook)?;
    Ok((
        StatusCode::CREATED,
        Json(InboundWebhookSecretResponse {
            webhook: hook.to_view(),
            token,
        }),
    ))
}

pub async fn update_inbound_webhook(
    Path(id): Path<String>,
    State(state): State<Arc<HubState>>,
    Json(req): Json<UpdateInboundWebhookRequest>,
) -> ApiResult<InboundWebhookView> {
    let mut hook = state
        .store
        .get_inbound_webhook(&id)?
        .ok_or_else(|| FlockError::NotFound(format!("inbound webhook '{id}'")))?;
    if let Some(raw_name) = req.name {
        hook.name = validate_webhook_name(&raw_name)?;
    }
    if let Some(enabled) = req.enabled {
        hook.enabled = enabled;
    }
    if let Some(secret) = req.signing_secret {
        hook.signing_secret = normalize_optional_trimmed(Some(&secret));
    }
    if let Some(action) = req.action {
        hook.action = action;
    }
    if let Some(peer_id) = req.default_peer_id {
        hook.default_peer_id = normalize_optional_trimmed(Some(&peer_id));
    }
    if let Some(room_id) = req.default_room_id {
        hook.default_room_id = normalize_optional_trimmed(Some(&room_id));
    }
    if let Some(cwd) = req.default_cwd {
        hook.default_cwd = normalize_optional_trimmed(Some(&cwd));
    }
    if let Some(strategy) = req.default_session_strategy {
        hook.default_session_strategy = Some(strategy);
    }
    if let Some(model) = req.default_model {
        hook.default_model = validate_optional_model(Some(&model))?;
    }
    if let Some(allow_override) = req.allow_model_override {
        hook.allow_model_override = allow_override;
    }
    hook.updated_at = now_unix_ms();
    state.store.upsert_inbound_webhook(&hook)?;
    Ok(Json(hook.to_view()))
}

pub async fn delete_inbound_webhook(
    Path(id): Path<String>,
    State(state): State<Arc<HubState>>,
) -> ApiResult<Value> {
    let deleted = state.store.delete_inbound_webhook(&id)?;
    if !deleted {
        return Err(FlockError::NotFound(format!("inbound webhook '{id}'")).into());
    }
    Ok(Json(json!({ "deleted": true, "id": id })))
}

pub async fn rotate_inbound_webhook_token(
    Path(id): Path<String>,
    State(state): State<Arc<HubState>>,
) -> ApiResult<InboundWebhookSecretResponse> {
    let mut hook = state
        .store
        .get_inbound_webhook(&id)?
        .ok_or_else(|| FlockError::NotFound(format!("inbound webhook '{id}'")))?;
    let (token, token_prefix, token_hash) = generate_inbound_token();
    hook.token_hash = token_hash;
    hook.token_prefix = token_prefix;
    hook.updated_at = now_unix_ms();
    state.store.upsert_inbound_webhook(&hook)?;
    Ok(Json(InboundWebhookSecretResponse {
        webhook: hook.to_view(),
        token,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn t11_room_usage_and_purpose_changes_do_not_repeat_the_creation_webhook() {
        let dir = tempfile::tempdir().unwrap();
        let hooks = WebhookRuntime::from_store(&FlockStore::open(dir.path()).unwrap());
        let row = flock_core::ChannelMessage {
            message: flock_core::ChatMessage {
                id: "original".into(),
                room_id: "project".into(),
                from_peer: "dsh".into(),
                from_session: Some("native".into()),
                content: "done".into(),
                reply_to: Some("parent".into()),
                hop_count: 1,
                attachments: vec![],
                created_at: 1,
                token_usage: None,
            },
            channel_id: "review".into(),
        };
        assert!(matches!(
            hooks.map_ui_event(&WsUiEvent::MessageCreated(row.clone())),
            Some((WebhookEventKind::RoomMessageCreated, _))
        ));
        assert!(
            hooks
                .map_ui_event(&WsUiEvent::MessageUpdated(row))
                .is_none()
        );
    }

    #[test]
    fn retry_after_accepts_seconds_and_caps_at_thirty_seconds() {
        let mut headers = HeaderMap::new();
        for (value, expected_ms) in [
            ("0", 0),
            ("1", 1000),
            (" \t002\t ", 2000),
            ("30", 30_000),
            ("31", 30_000),
        ] {
            headers.insert(RETRY_AFTER, HeaderValue::from_static(value));
            for status in [429, 503] {
                assert_eq!(retry_after_ms(status, &headers), Some(expected_ms));
            }
        }
    }

    #[test]
    fn retry_after_ignores_other_statuses_and_missing_or_repeated_headers() {
        let mut headers = HeaderMap::new();
        assert_eq!(retry_after_ms(429, &headers), None);
        headers.insert(RETRY_AFTER, HeaderValue::from_static("1"));
        for status in [408, 500, 502, 504] {
            assert_eq!(retry_after_ms(status, &headers), None);
        }
        headers.append(RETRY_AFTER, HeaderValue::from_static("2"));
        for status in [429, 503] {
            assert_eq!(retry_after_ms(status, &headers), None);
        }
    }

    #[test]
    fn retry_after_rejects_invalid_seconds_and_overflow() {
        let mut headers = HeaderMap::new();
        for value in [
            "",
            "  ",
            "-1",
            "+1",
            "1.5",
            "1 2",
            "1, 2",
            "later",
            "Wed, 21 Oct 2015 07:28:00 GMT",
            "18446744073709551616", // seconds overflow
            "18446744073709552",    // milliseconds overflow
        ] {
            headers.insert(RETRY_AFTER, HeaderValue::from_static(value));
            for status in [429, 503] {
                assert_eq!(retry_after_ms(status, &headers), None, "input {value:?}");
            }
        }
        headers.insert(RETRY_AFTER, HeaderValue::from_bytes(&[0xff]).unwrap());
        assert_eq!(retry_after_ms(503, &headers), None);
    }

    #[tokio::test]
    async fn inbound_goal_uses_configured_workspace_and_waits_for_approval() {
        let dir = tempfile::tempdir().unwrap();
        let state = HubState::new(FlockStore::open(dir.path()).unwrap());
        let workspace = dir.path().join("project");
        std::fs::create_dir(&workspace).unwrap();
        let pinned = flock_core::strip_windows_verbatim_prefix(
            &workspace.canonicalize().unwrap().to_string_lossy(),
        );
        let hook = InboundWebhook {
            id: "build".into(),
            name: "Build".into(),
            enabled: true,
            token_hash: String::new(),
            token_prefix: String::new(),
            signing_secret: None,
            action: InboundWebhookAction::CreateGoal,
            default_peer_id: Some("chatgpt".into()),
            default_room_id: None,
            default_cwd: Some(pinned.clone()),
            default_session_strategy: None,
            default_model: None,
            allow_model_override: false,
            created_at: 0,
            updated_at: 0,
            last_triggered_at: None,
        };
        for (field, value) in [
            ("verify_cmd", json!("true")),
            ("loop", json!({"enabled": true})),
        ] {
            let mut payload = json!({
                "title": "Review",
                "cwd": dir.path(),
                "tasks": [{
                    "key": "check", "title": "Check", "instruction": "Review changes",
                    "assignee_peer": "chatgpt", "workspace_path": dir.path()
                }]
            });
            payload["tasks"][0][field] = value;
            let payload = serde_json::from_value(payload).unwrap();
            let Json(response) = dispatch_inbound(state.clone(), hook.clone(), payload)
                .await.ok().expect("accepted goal");
            let detail = state.store.get_goal_detail(&response.goal_id.unwrap()).unwrap().unwrap();
            assert_eq!(detail.goal.status, GoalStatus::PendingApproval);
            assert_eq!(detail.goal.origin_peer, "webhook:build");
            assert_eq!(detail.goal.workspace_path, pinned);
            assert_eq!(detail.tasks[0].workspace_path.as_deref(), Some(pinned.as_str()));
        }

        for (default_cwd, expected) in [
            (Some(pinned), GoalStatus::Active),
            (None, GoalStatus::PendingApproval),
        ] {
            let payload = InboundWebhookPayload {
                title: Some("Review".into()),
                workspace_path: Some(dir.path().to_string_lossy().into_owned()),
                ..Default::default()
            };
            let webhook = InboundWebhook { default_cwd, ..hook.clone() };
            let Json(result) = dispatch_inbound(state.clone(), webhook, payload)
                .await.ok().expect("accepted simple goal");
            let goal = state.store.get_goal_detail(&result.goal_id.unwrap()).unwrap().unwrap();
            assert_eq!(goal.goal.status, expected);
        }
    }

    #[test]
    fn hmac_sha256_matches_rfc4231_vector() {
        // RFC 4231 Test Case 2 (Jefe key)
        let mac = hmac_sha256_hex(b"Jefe", b"what do ya want for nothing?");
        assert_eq!(
            mac,
            "5bdcc146bf60754e6a042426089575c75a003f089d2739839dec58b964ec3843"
        );
        let hdr = format_signature_header("Jefe", b"what do ya want for nothing?");
        assert!(verify_signature_header(
            "Jefe",
            b"what do ya want for nothing?",
            &hdr
        ));
        assert!(!verify_signature_header(
            "Jefe",
            b"tampered body",
            &hdr
        ));
    }

    #[test]
    fn generated_inbound_token_is_unique_and_hashed() {
        let (tok1, pref1, hash1) = generate_inbound_token();
        let (tok2, _pref2, hash2) = generate_inbound_token();
        assert!(tok1.starts_with(WEBHOOK_TOKEN_PREFIX));
        assert_eq!(pref1.len(), 12);
        assert_ne!(tok1, tok2);
        assert_ne!(hash1, hash2);
        assert_eq!(hash1, sha256_hex(tok1.as_bytes()));
    }
}
