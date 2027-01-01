use crate::state::HubState;
use axum::{
    extract::{ConnectInfo, Request, State},
    http::{
        header::{AUTHORIZATION, HOST, ORIGIN, HeaderName},
        HeaderValue, Method, StatusCode,
    },
    middleware::Next,
    response::{IntoResponse, Response},
    Json,
};
use flock_core::{
    federation_scopes_allow, federation_workspace_scopes_allow, FederationConfig,
    FederationListenMode, CLOUD_INBOX, CLOUD_REPLY, DISPATCH, GOALS, INFO, PEERS, PUSH,
    ROOMS_READ, SESSIONS, SESSIONGRAPH, WORKSPACE_FETCH, WORKSPACE_SEED, WORKSPACE_SUBMIT,
    WORK_RECORD, WS,
};
use serde_json::json;
use std::net::{IpAddr, SocketAddr};
use std::sync::Arc;
use tower_http::cors::{AllowOrigin, Any, CorsLayer};

/// Authenticated caller privilege tier injected by [`bearer_auth_middleware`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AuthRole {
    /// Human / management client holding `admin.token` (Desktop app or local `flock` CLI).
    Admin,
    /// Peer AI harness holding `auth.token` (MCP clients, DSH plugin, Antigravity hooks/bridge).
    Peer,
    /// Remote federated Flock node holding a scoped `flk_fed_*` inbound token.
    Federation,
}

/// Local SessionGraph endpoints use a separate policy from federation scopes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SessionGraphCapability {
    Read,
    Raw,
    Index,
    Admin,
}

impl SessionGraphCapability {
    pub(crate) fn for_query(operation: &str, mode: Option<&str>) -> Self {
        match operation {
            "index" | "rebuild" | "sync" | "cancel" | "discover" => Self::Index,
            "delete" | "reset" | "purge" => Self::Admin,
            "event" | "raw" => Self::Raw,
            _ if mode.is_some_and(|m| m.trim().eq_ignore_ascii_case("raw")) => Self::Raw,
            "search" | "recall" | "session" | "trace" | "timeline" | "workspaces" | "touched"
            | "status" => Self::Read,
            // New operations must be classified before becoming available to peers.
            _ => Self::Admin,
        }
    }

    pub(crate) fn require(self, role: AuthRole) -> flock_core::Result<()> {
        match (role, self) {
            (AuthRole::Admin, _) | (AuthRole::Peer, Self::Read) => Ok(()),
            _ => Err(flock_core::FlockError::PermissionDenied(format!(
                "sessiongraph requires {self:?} permission"
            ))),
        }
    }
}

/// Authenticated remote node metadata attached when `AuthRole::Federation` is used.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FederationCallerIdentity {
    pub token_id: String,
    pub label: String,
    pub remote_node_id: Option<String>,
    pub scopes: Vec<String>,
}

fn is_valid_port(port: &str) -> bool {
    !port.is_empty() && port.bytes().all(|b| b.is_ascii_digit()) && port.parse::<u16>().is_ok()
}

/// Checks whether an HTTP `Origin` header is an allowed local/Tauri origin.
pub fn is_allowed_origin(origin: &str) -> bool {
    let lower = origin.to_ascii_lowercase();
    if matches!(
        lower.as_str(),
        "tauri://localhost" | "https://tauri.localhost" | "http://tauri.localhost"
    ) {
        return true;
    }
    if let Some(rest) = lower.strip_prefix("http://127.0.0.1") {
        return rest.is_empty() || rest.strip_prefix(':').is_some_and(is_valid_port);
    }
    if let Some(rest) = lower.strip_prefix("http://localhost") {
        return rest.is_empty() || rest.strip_prefix(':').is_some_and(is_valid_port);
    }
    false
}

/// Checks whether an HTTP `Host` header (or URI authority) is a local loopback host.
pub fn is_allowed_host(host: &str) -> bool {
    let lower = host.to_ascii_lowercase();
    for base in ["127.0.0.1", "localhost", "[::1]"] {
        if let Some(rest) = lower.strip_prefix(base) {
            return rest.is_empty() || rest.strip_prefix(':').is_some_and(is_valid_port);
        }
    }
    false
}

fn split_host_and_port(raw: &str) -> Option<(String, Option<u16>)> {
    let trimmed = raw.to_ascii_lowercase();
    if trimmed.is_empty()
        || trimmed.chars().any(|c| c.is_whitespace() || c.is_control())
        || !trimmed.is_ascii()
        || trimmed.contains(['/', '@', ','])
    {
        return None;
    }
    if let Some(rest) = trimmed.strip_prefix('[') {
        let close = rest.find(']')?;
        let ip_part = &rest[..close];
        if ip_part.is_empty() {
            return None;
        }
        let after = &rest[close + 1..];
        if after.is_empty() {
            return Some((format!("[{ip_part}]"), None));
        }
        let port_str = after.strip_prefix(':')?;
        if !is_valid_port(port_str) {
            return None;
        }
        let port = port_str.parse::<u16>().ok()?;
        return Some((format!("[{ip_part}]"), Some(port)));
    }
    if let Some((host, port_str)) = trimmed.rsplit_once(':') {
        if host.contains(':') {
            // Bare IPv6 without brackets
            return Some((trimmed, None));
        }
        if host.is_empty() || !is_valid_port(port_str) {
            return None;
        }
        let port = port_str.parse::<u16>().ok()?;
        return Some((host.to_string(), Some(port)));
    }
    Some((trimmed, None))
}

fn is_lan_or_private_ip(host_no_brackets: &str) -> bool {
    let unbracketed = host_no_brackets
        .strip_prefix('[')
        .and_then(|s| s.strip_suffix(']'))
        .unwrap_or(host_no_brackets);
    let Ok(ip) = unbracketed.parse::<IpAddr>() else {
        return false;
    };
    match ip {
        IpAddr::V4(v4) => {
            let oct = v4.octets();
            v4.is_loopback()
                || v4.is_private()
                || v4.is_link_local()
                // Tailscale / CGNAT 100.64.0.0/10
                || (oct[0] == 100 && (oct[1] & 0b1100_0000) == 64)
        }
        IpAddr::V6(v6) => {
            v6.is_loopback()
                || v6.is_unique_local()
                || (v6.segments()[0] & 0xffc0) == 0xfe80
        }
    }
}

fn is_valid_dns_label(label: &str) -> bool {
    !label.is_empty()
        && label.len() <= 63
        && !label.starts_with('-')
        && !label.ends_with('-')
        && label
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

fn is_valid_dns_suffix_host(host_only: &str, suffix: &str) -> bool {
    let host = host_only.strip_suffix('.').unwrap_or(host_only);
    if host.is_empty() || host.len() > 253 {
        return false;
    }
    let Some(prefix) = host.strip_suffix(suffix) else {
        return false;
    };
    if prefix.is_empty() {
        return false;
    }
    prefix.split('.').all(is_valid_dns_label)
}

fn host_matches_pattern(full_host: &str, host_only: &str, pattern_raw: &str) -> bool {
    let pat = pattern_raw.trim().to_ascii_lowercase();
    if pat.is_empty() {
        return false;
    }
    if full_host == pat || host_only == pat {
        return true;
    }
    if let Some(suffix) = pat.strip_prefix("*.") {
        return host_only.len() > suffix.len() + 1
            && host_only.ends_with(&format!(".{suffix}"));
    }
    false
}

/// Checks whether a Host header is permitted when Remote Federation is enabled.
pub fn is_allowed_federation_host(host: &str, cfg: &FederationConfig) -> bool {
    if !cfg.enabled {
        return false;
    }
    let Some((host_only, port)) = split_host_and_port(host) else {
        return false;
    };
    let full_host = match port {
        Some(p) => format!("{host_only}:{p}"),
        None => host_only.clone(),
    };

    if cfg.allow_any_tunnel_host {
        return true;
    }

    if let Some(ref ext) = cfg.external_url
        && let Ok(parsed) = url::Url::parse(ext.trim())
        && let Some(ext_host) = parsed.host_str()
    {
        let ext_lower = ext_host.to_ascii_lowercase();
        let ext_authority = match parsed.port() {
            Some(p) => format!("{ext_lower}:{p}"),
            None => ext_lower.clone(),
        };
        if host_only == ext_lower || full_host == ext_authority {
            return true;
        }
    }

    if cfg
        .allowed_hosts
        .iter()
        .any(|pat| host_matches_pattern(&full_host, &host_only, pat))
    {
        return true;
    }

    if cfg.listen_mode == FederationListenMode::LanAllInterfaces
        && (is_lan_or_private_ip(&host_only)
            || is_valid_dns_suffix_host(&host_only, ".local")
            || is_valid_dns_suffix_host(&host_only, ".ts.net"))
    {
        return true;
    }

    false
}

/// Builds the restricted CORS layer allowing only Tauri and loopback HTTP origins.
pub fn build_cors_layer() -> CorsLayer {
    CorsLayer::new()
        .allow_origin(AllowOrigin::predicate(|origin: &HeaderValue, _| {
            origin.to_str().is_ok_and(is_allowed_origin)
        }))
        .allow_methods([
            Method::GET,
            Method::POST,
            Method::PUT,
            Method::PATCH,
            Method::DELETE,
            Method::OPTIONS,
        ])
        .allow_headers(Any)
}

fn forbidden(msg: &str) -> Response {
    (StatusCode::FORBIDDEN, Json(json!({ "error": msg }))).into_response()
}

fn unauthorized(msg: &str) -> Response {
    (StatusCode::UNAUTHORIZED, Json(json!({ "error": msg }))).into_response()
}

#[derive(Debug, Clone, Copy)]
struct LoopbackHost(bool);

/// Validates `Host` (loopback or enabled federation LAN/tunnel hosts) and `Origin`
/// (if present, must be in the allowed Tauri/loopback origin list).
pub async fn host_origin_middleware(
    State(state): State<Arc<HubState>>,
    mut req: Request,
    next: Next,
) -> Response {
    // Host and Origin are singletons. Only a missing Host may use URI authority.
    let mut hosts = req.headers().get_all(HOST).iter();
    let host_raw = match (hosts.next(), hosts.next()) {
        (Some(val), None) => val.to_str().ok(),
        (None, None) => req.uri().authority().map(|a| a.as_str()),
        _ => {
            return (
                StatusCode::BAD_REQUEST,
                Json(json!({ "error": "multiple Host headers" })),
            )
                .into_response();
        }
    };
    let (host_ok, is_loopback_host) = match host_raw {
        Some(h) if is_allowed_host(h) => (true, true),
        Some(h) => {
            let cfg = state.federation.config_snapshot().await;
            (is_allowed_federation_host(h, &cfg), false)
        }
        None => (false, false),
    };
    if !host_ok {
        return forbidden("forbidden Host header");
    }
    // A local authority is necessary for rebinding protection, but only the
    // transport can establish loopback. Missing connection metadata fails closed.
    let peer = req.extensions().get::<ConnectInfo<SocketAddr>>();
    let local_peer = peer.is_some_and(|peer| peer.0.ip().to_canonical().is_loopback());
    if peer.is_some() && !local_peer && is_loopback_host {
        return forbidden("loopback Host requires a loopback connection");
    }
    if !local_peer || !is_loopback_host {
        let method = req.method();
        let path = req.uri().path();
        let allowed = (method == Method::GET && path == "/healthz")
            || is_federation_protocol_route(path)
            || is_public_lan_pairing_route(method, path)
            || is_public_invite_redeem_route(method, path)
            || is_inbound_webhook_route(method, path);
        if !allowed {
            return forbidden("non-loopback access is restricted to federation endpoints");
        }
    }

    let mut origins = req.headers().get_all(ORIGIN).iter();
    if let Some(origin) = origins.next()
        && (origins.next().is_some() || !origin.to_str().is_ok_and(is_allowed_origin))
    {
        return forbidden("forbidden Origin header");
    }

    req.extensions_mut().insert(LoopbackHost(local_peer && is_loopback_host));
    next.run(req).await
}

fn is_public_lan_pairing_route(method: &Method, path: &str) -> bool {
    (method == Method::POST && path == "/api/v1/federation/pair/request")
        || (method == Method::GET
            && path
                .strip_prefix("/api/v1/federation/pair/status/")
                .is_some_and(|id| !id.is_empty() && !id.contains('/') && !id.contains("..")))
}

fn is_public_invite_redeem_route(method: &Method, path: &str) -> bool {
    method == Method::POST && path == "/api/v1/federation/invites/redeem"
}

fn is_inbound_webhook_route(method: &Method, path: &str) -> bool {
    method == Method::POST
        && path
            .strip_prefix("/webhooks/in/")
            .is_some_and(|id| !id.is_empty() && !id.contains('/') && !id.contains(".."))
}

fn is_loopback_web_ui_route(method: &Method, path: &str) -> bool {
    (method == Method::GET
        && (path == "/"
            || path == "/index.html"
            || path == "/favicon.png"
            || (path.starts_with("/assets/") && !path.contains(".."))))
        || (method == Method::POST && path == "/api/v1/ui/exchange")
}

fn is_federation_protocol_route(path: &str) -> bool {
    path == "/ws/federation"
        || matches!(
            path,
            "/api/v1/federation/info"
                | "/api/v1/federation/skill"
                | "/api/v1/federation/peers"
                | "/api/v1/federation/sessions"
                | "/api/v1/federation/sessiongraph/query"
                | "/api/v1/federation/work-record"
                | "/api/v1/federation/dispatch"
                | "/api/v1/federation/attachment"
                | "/api/v1/federation/push"
                | "/api/v1/federation/reply"
                | "/api/v1/federation/goals/dispatch"
                | "/api/v1/federation/goals/answer"
                | "/api/v1/federation/goals/cancel"
                | "/api/v1/federation/inbox"
                | "/api/v1/federation/inbox/ack"
        )
        || path
            .strip_prefix("/api/v1/federation/rooms/")
            .and_then(|r| r.strip_suffix("/messages"))
            .is_some_and(|id| !id.is_empty() && !id.contains('/') && !id.contains(".."))
        || is_workspace_federation_route(path)
}

fn is_workspace_federation_route(path: &str) -> bool {
    required_workspace_federation_scope(path).is_some()
}

fn required_workspace_federation_scope(path: &str) -> Option<&'static str> {
    let rest = path.strip_prefix("/api/v1/federation/workspaces/")?;
    let mut parts = rest.split('/');
    let id = parts.next()?;
    if id.is_empty() || id.contains("..") {
        return None;
    }
    let tail: Vec<&str> = parts.collect();
    match tail.as_slice() {
        ["seed", "manifest"] | ["seed", "archive"] | ["seed", "commit"] => Some(WORKSPACE_SEED),
        ["seed", "blobs", hash] if !hash.is_empty() && !hash.contains("..") => Some(WORKSPACE_SEED),
        ["candidate", "manifest"] | ["ack"] => Some(WORKSPACE_FETCH),
        ["candidate", "blobs", hash] if !hash.is_empty() && !hash.contains("..") => {
            Some(WORKSPACE_FETCH)
        }
        ["candidate", "submit"] => Some(WORKSPACE_SUBMIT),
        _ => None,
    }
}

/// Returns true when `scope` is one of the explicit-only workspace projection scopes.
pub fn is_workspace_explicit_scope(scope: &str) -> bool {
    matches!(scope, WORKSPACE_SEED | WORKSPACE_FETCH | WORKSPACE_SUBMIT)
}

/// Returns the scope required to call a federation protocol route.
pub fn required_federation_scope(path: &str) -> Option<&'static str> {
    if let Some(ws_scope) = required_workspace_federation_scope(path) {
        return Some(ws_scope);
    }
    match path {
        "/ws/federation" => Some(WS),
        "/api/v1/federation/info" | "/api/v1/federation/skill" => Some(INFO),
        "/api/v1/federation/peers" => Some(PEERS),
        "/api/v1/federation/sessions" => Some(SESSIONS),
        "/api/v1/federation/sessiongraph/query" => Some(SESSIONGRAPH),
        "/api/v1/federation/work-record" => Some(WORK_RECORD),
        "/api/v1/federation/dispatch" => Some(DISPATCH),
        "/api/v1/federation/attachment" => Some(ROOMS_READ),
        "/api/v1/federation/push" => Some(PUSH),
        "/api/v1/federation/inbox" | "/api/v1/federation/inbox/ack" => Some(CLOUD_INBOX),
        "/api/v1/federation/reply" => Some(CLOUD_REPLY),
        _ if path.starts_with("/api/v1/federation/goals/") => Some(GOALS),
        _ => path
            .strip_prefix("/api/v1/federation/rooms/")
            .and_then(|r| r.strip_suffix("/messages"))
            .filter(|id| !id.is_empty() && !id.contains('/') && !id.contains(".."))
            .map(|_| ROOMS_READ),
    }
}

/// Enforces Bearer token authentication (`Authorization: Bearer <token>` or `?token=<token>`)
/// on all routes except `GET /healthz` and enabled LAN pairing handshakes, and injects [`AuthRole`]:
/// - Matching `state.admin_token` -> [`AuthRole::Admin`]
/// - Matching `state.auth_token`  -> [`AuthRole::Peer`] (blocked from `/api/v1/federation/*` and `/ws/federation`)
/// - Matching `federation.inbound_tokens` (when `federation.enabled`) -> [`AuthRole::Federation`]
///   (restricted strictly to federation protocol endpoints).
///
/// On `/api/v1/federation/*` and `/ws/federation`, auth that arrives solely via `?token=` is
/// gated by [`FederationConfig::allow_query_token_grace`] (and env
/// `FLOCK_FEDERATION_REJECT_QUERY_TOKEN=1`).
/// Local `/mcp`, `/ws/ui`, and `/ws/adapter/*` keep accepting query tokens without deprecation.
pub async fn bearer_auth_middleware(
    State(state): State<Arc<HubState>>,
    mut req: Request,
    next: Next,
) -> Response {
    let path = req.uri().path().to_string();
    let method = req.method().clone();

    if method == Method::GET && path == "/healthz" {
        return next.run(req).await;
    }

    if is_public_lan_pairing_route(&method, &path) {
        let cfg = state.federation.config_snapshot().await;
        if cfg.enabled && cfg.allow_lan_pairing {
            return next.run(req).await;
        }
        return forbidden("LAN pairing is disabled on this node");
    }

    if is_public_invite_redeem_route(&method, &path) {
        let cfg = state.federation.config_snapshot().await;
        if cfg.enabled {
            return next.run(req).await;
        }
        return forbidden("federation is disabled on this node");
    }

    if is_inbound_webhook_route(&method, &path) {
        return next.run(req).await;
    }

    if is_loopback_web_ui_route(&method, &path) {
        let is_loopback = req.extensions().get::<LoopbackHost>().is_some_and(|h| h.0);
        if is_loopback {
            return next.run(req).await;
        }
        return forbidden("Web UI is restricted to loopback addresses");
    }

    let from_bearer = extract_bearer_token(&req);
    let from_query = extract_query_token(&req);
    let provided = from_bearer.clone().or_else(|| from_query.clone());
    let query_only = from_bearer.is_none() && from_query.is_some();
    let mut deprecate_query_token = false;

    if query_only && (path.starts_with("/api/v1/federation/") || path == "/ws/federation") {
        let fed_cfg = state.federation.config_snapshot().await;
        let env_reject = std::env::var("FLOCK_FEDERATION_REJECT_QUERY_TOKEN")
            .ok()
            .as_deref()
            == Some("1");
        let grace_active = fed_cfg.allow_query_token_grace && !env_reject;
        if !grace_active {
            return unauthorized(
                "query ?token= is disabled on federation HTTP/WS endpoints; use Authorization: Bearer",
            );
        }
        deprecate_query_token = true;
    }

    if let Some(ref tok) = provided {
        if let Some(ref admin_expected) = state.admin_token
            && constant_time_eq(tok, admin_expected)
        {
            req.extensions_mut().insert(AuthRole::Admin);
            return proceed_after_auth(req, next, deprecate_query_token, &path).await;
        }

        if let Some(ref peer_expected) = state.auth_token
            && constant_time_eq(tok, peer_expected)
        {
            if is_federation_protocol_route(&path) || path.starts_with("/api/v1/federation/") {
                return forbidden("local peer token cannot access federation endpoints");
            }
            req.extensions_mut().insert(AuthRole::Peer);
            return proceed_after_auth(req, next, deprecate_query_token, &path).await;
        }

        let fed_cfg = state.federation.config_snapshot().await;
        if fed_cfg.enabled
            && let Some(matched) = fed_cfg
                .inbound_tokens
                .iter()
                .find(|entry| constant_time_eq(tok, &entry.token))
        {
            if !is_federation_protocol_route(&path) {
                return forbidden("federation token is restricted to federation endpoints");
            }
            let Some(required_scope) = required_federation_scope(&path) else {
                return forbidden("federation token is restricted to federation endpoints");
            };
            let allowed = if is_workspace_explicit_scope(required_scope) {
                federation_workspace_scopes_allow(&matched.scopes, required_scope)
            } else {
                federation_scopes_allow(&matched.scopes, required_scope)
            };
            if !allowed {
                return forbidden(&format!(
                    "federation token lacks required scope '{required_scope}'"
                ));
            }
            req.extensions_mut().insert(AuthRole::Federation);
            req.extensions_mut().insert(FederationCallerIdentity {
                token_id: matched.id.clone(),
                label: matched.label.clone(),
                remote_node_id: matched.remote_node_id.clone(),
                scopes: matched.scopes.clone(),
            });
            return proceed_after_auth(req, next, deprecate_query_token, &path).await;
        }
    }

    let is_loopback_host = req
        .extensions()
        .get::<LoopbackHost>()
        .is_some_and(|h| h.0);

    let insecure_local = std::env::var("FLOCK_ALLOW_INSECURE_LOCAL")
        .ok()
        .as_deref()
        == Some("1");

    if is_loopback_host
        && (insecure_local || (state.auth_token.is_none() && state.admin_token.is_none()))
    {
        // If a caller explicitly presented an unrecognized Bearer token in a test hub, reject it
        // unless no token was presented at all.
        if provided.is_some() {
            return unauthorized("missing or invalid bearer token");
        }
        let has_peer_identity = req
            .headers()
            .get("x-flock-peer")
            .and_then(|v| v.to_str().ok())
            .map(str::trim)
            .is_some_and(|s| !s.is_empty() && !s.eq_ignore_ascii_case("human"));
        let role = if has_peer_identity {
            AuthRole::Peer
        } else {
            AuthRole::Admin
        };
        req.extensions_mut().insert(role);
        return proceed_after_auth(req, next, deprecate_query_token, &path).await;
    }

    unauthorized("missing or invalid bearer token")
}

async fn proceed_after_auth(
    req: Request,
    next: Next,
    deprecate_query_token: bool,
    path: &str,
) -> Response {
    if !deprecate_query_token {
        return next.run(req).await;
    }
    tracing::warn!(
        path = %path,
        "deprecated ?token= query parameter on federation HTTP endpoint; switch to Authorization: Bearer"
    );
    let mut resp = next.run(req).await;
    resp.headers_mut().insert(
        HeaderName::from_static("x-flock-deprecation"),
        HeaderValue::from_static("query-token-on-federation-http"),
    );
    resp.headers_mut().insert(
        HeaderName::from_static("warning"),
        HeaderValue::from_static("299 - \"?token= on federation HTTP is deprecated\""),
    );
    resp
}

/// Route-level guard requiring [`AuthRole::Admin`] (human/management credentials).
pub async fn require_admin_middleware(req: Request, next: Next) -> Response {
    match req.extensions().get::<AuthRole>() {
        Some(AuthRole::Admin) => next.run(req).await,
        _ => forbidden("admin privileges required (use admin.token)"),
    }
}

fn extract_bearer_token(req: &Request) -> Option<String> {
    let raw = req.headers().get(AUTHORIZATION)?.to_str().ok()?.trim();
    if raw.len() < 7 {
        return None;
    }
    let (scheme, rest) = raw.split_at(7);
    if !scheme.eq_ignore_ascii_case("bearer ") {
        return None;
    }
    let token = rest.trim();
    if token.is_empty() {
        None
    } else {
        Some(token.to_string())
    }
}

fn extract_query_token(req: &Request) -> Option<String> {
    let query = req.uri().query()?;
    for pair in query.split('&') {
        if let Some((k, v)) = pair.split_once('=')
            && k == "token"
        {
            let decoded = percent_decode_simple(v);
            let trimmed = decoded.trim();
            if !trimmed.is_empty() {
                return Some(trimmed.to_string());
            }
        }
    }
    None
}

fn percent_decode_simple(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let Ok(hex_str) = std::str::from_utf8(&bytes[i + 1..i + 3])
            && let Ok(val) = u8::from_str_radix(hex_str, 16)
        {
            out.push(val);
            i += 3;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

pub(crate) fn constant_time_eq(a: &str, b: &str) -> bool {
    let ab = a.as_bytes();
    let bb = b.as_bytes();
    let mut diff = ab.len() ^ bb.len();
    for (&x, &y) in ab.iter().zip(bb.iter()) {
        diff |= (x ^ y) as usize;
    }
    diff == 0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sessiongraph_capabilities_separate_local_roles_and_raw_operations() {
        use SessionGraphCapability::*;
        for capability in [Read, Raw, Index, Admin] {
            assert!(capability.require(AuthRole::Admin).is_ok());
            assert_eq!(
                capability.require(AuthRole::Peer).is_ok(),
                capability == Read
            );
            assert!(capability.require(AuthRole::Federation).is_err());
        }
        for (op, expected) in [
            ("recall", Read),
            ("event", Raw),
            ("raw", Raw),
            ("index", Index),
            ("rebuild", Index),
            ("delete", Admin),
            ("reset", Admin),
        ] {
            assert_eq!(SessionGraphCapability::for_query(op, None), expected);
        }
        assert_eq!(
            SessionGraphCapability::for_query("session", Some(" RAW ")),
            Raw
        );
    }

    #[tokio::test]
    async fn sessiongraph_loopback_host_cannot_override_transport_identity() {
        use crate::state::sessiongraph_tests::{fixture, serve};
        let (_dir, state) = fixture(|| {});
        let remote: SocketAddr = "192.0.2.1:1234".parse().unwrap();
        let router = crate::build_router(state).layer(axum::Extension(ConnectInfo(remote)));
        let addr = serve(router).await;
        let client = reqwest::Client::new();
        for path in ["/", "/healthz", "/api/v1/sessiongraph/status"] {
            let response = client
                .get(format!("http://{addr}{path}"))
                .header(HOST, "127.0.0.1")
                .send()
                .await
                .unwrap();
            assert_eq!(response.status(), StatusCode::FORBIDDEN);
        }
    }

    #[tokio::test]
    async fn sessiongraph_peer_can_read_but_cannot_index_discover_cancel_or_read_raw() {
        use crate::state::sessiongraph_tests::{fixture, serve};
        let (_dir, state) = fixture(|| {});
        let addr = serve(crate::build_router(state.clone())).await;
        let url = format!("http://{addr}/api/v1/sessiongraph");
        let client = reqwest::Client::new();
        let mut denied = vec![
            client.get(format!("{url}/discover")),
            client
                .post(format!("{url}/sync"))
                .json(&json!({"sources":["test"]})),
            client.post(format!("{url}/sync/cancel")),
        ];
        for op in [" Index ", "rebuild", "delete", "event", "raw"] {
            denied.push(
                client
                    .post(format!("{url}/query"))
                    .json(&json!({"operation":op})),
            );
        }
        for request in denied {
            let response = request.header("x-flock-peer", "dsh").send().await.unwrap();
            assert_eq!(response.status(), StatusCode::FORBIDDEN);
        }
        let response = client
            .get(format!("{url}/status"))
            .header("x-flock-peer", "dsh")
            .send()
            .await
            .unwrap();
        assert!(response.status().is_success());
        assert_eq!(state.sessiongraph_snapshot().run_seq, 0);
    }

    fn lan_cfg() -> FederationConfig {
        FederationConfig {
            enabled: true,
            listen_mode: FederationListenMode::LanAllInterfaces,
            ..Default::default()
        }
    }

    #[test]
    fn tailscale_magicdns_and_mdns_allowed_when_enabled_on_lan() {
        let cfg = lan_cfg();
        assert!(is_allowed_federation_host(
            "desktop-qkg023t.tail1edcfb.ts.net:47200",
            &cfg
        ));
        assert!(is_allowed_federation_host("node.tailnet.ts.net", &cfg));
        assert!(is_allowed_federation_host("NODE.TAILNET.TS.NET.", &cfg));
        assert!(is_allowed_federation_host("macbook.local:47200", &cfg));
        assert!(is_allowed_federation_host("100.100.10.2:47200", &cfg));
        assert!(is_allowed_federation_host("[fd7a:115c:a1e0::1]:47200", &cfg));
    }

    #[test]
    fn tailscale_and_mdns_rejected_when_disabled_or_loopback_or_malformed() {
        let mut disabled = lan_cfg();
        disabled.enabled = false;
        assert!(!is_allowed_federation_host(
            "desktop-qkg023t.tail1edcfb.ts.net:47200",
            &disabled
        ));

        let loopback = FederationConfig {
            enabled: true,
            listen_mode: FederationListenMode::LoopbackOnly,
            ..Default::default()
        };
        assert!(!is_allowed_federation_host(
            "desktop-qkg023t.tail1edcfb.ts.net:47200",
            &loopback
        ));
        assert!(!is_allowed_federation_host("macbook.local:47200", &loopback));

        let cfg = lan_cfg();
        for bad in [
            "ts.net",
            ".ts.net",
            ".ts.net:47200",
            "evil..ts.net",
            "evil..ts.net:47200",
            "evil.ts.net.attacker.com",
            "-bad.ts.net",
            "bad-.ts.net",
            "bad_host.ts.net",
            "evil.local.attacker.com",
            ".local",
            "evil..local",
            "attacker.com",
        ] {
            assert!(
                !is_allowed_federation_host(bad, &cfg),
                "host '{bad}' should be rejected"
            );
        }

        // Loopback allowlist must remain strictly loopback
        assert!(!is_allowed_host("desktop-qkg023t.tail1edcfb.ts.net:47200"));
        assert!(!is_allowed_origin("http://desktop-qkg023t.tail1edcfb.ts.net:47200"));
    }

    #[test]
    fn federation_room_polling_route_whitelisted() {
        assert!(is_federation_protocol_route(
            "/api/v1/federation/rooms/room-123/messages"
        ));
        assert!(is_federation_protocol_route(
            "/api/v1/federation/rooms/a_b-C.9/messages"
        ));
    }

    #[test]
    fn federation_routes_map_to_scopes() {
        assert_eq!(required_federation_scope("/ws/federation"), Some(WS));
        assert_eq!(required_federation_scope("/api/v1/federation/info"), Some(INFO));
        assert!(is_federation_protocol_route("/api/v1/federation/skill"));
        assert_eq!(
            required_federation_scope("/api/v1/federation/skill"),
            Some(INFO)
        );
        assert_eq!(required_federation_scope("/api/v1/federation/peers"), Some(PEERS));
        assert_eq!(
            required_federation_scope("/api/v1/federation/sessions"),
            Some(SESSIONS)
        );
        assert_eq!(
            required_federation_scope("/api/v1/federation/sessiongraph/query"),
            Some(SESSIONGRAPH)
        );
        assert_eq!(
            required_federation_scope("/api/v1/federation/work-record"),
            Some(WORK_RECORD)
        );
        assert_eq!(
            required_federation_scope("/api/v1/federation/dispatch"),
            Some(DISPATCH)
        );
        assert_eq!(
            required_federation_scope("/api/v1/federation/push"),
            Some(PUSH)
        );
        assert!(is_federation_protocol_route("/api/v1/federation/reply"));
        assert_eq!(
            required_federation_scope("/api/v1/federation/reply"),
            Some(CLOUD_REPLY)
        );
        assert_eq!(
            required_federation_scope("/api/v1/federation/goals/dispatch"),
            Some(GOALS)
        );
        assert_eq!(
            required_federation_scope("/api/v1/federation/goals/cancel"),
            Some(GOALS)
        );
        assert_eq!(
            required_federation_scope("/api/v1/federation/inbox"),
            Some(CLOUD_INBOX)
        );
        assert_eq!(
            required_federation_scope("/api/v1/federation/inbox/ack"),
            Some(CLOUD_INBOX)
        );
        assert!(is_federation_protocol_route("/api/v1/federation/inbox"));
        assert!(is_federation_protocol_route("/api/v1/federation/inbox/ack"));
        assert_eq!(
            required_federation_scope("/api/v1/federation/rooms/room-1/messages"),
            Some(ROOMS_READ)
        );
        assert_eq!(
            required_federation_scope("/api/v1/federation/rooms/a/b/messages"),
            None
        );
        assert_eq!(required_federation_scope("/api/v1/rooms/room-1/messages"), None);
    }

    #[test]
    fn federation_room_polling_route_rejects_malformed_paths() {
        for bad in [
            "/api/v1/federation/rooms//messages",
            "/api/v1/federation/rooms/messages",
            "/api/v1/federation/rooms/a/b/messages",
            "/api/v1/federation/rooms/../messages",
            "/api/v1/federation/rooms/a..b/messages",
            "/api/v1/federation/rooms/room-1/messages/",
            "/api/v1/federation/rooms/room-1/other",
            "/api/v1/federation/rooms/room-1",
            "/api/v1/federation/rooms/",
            "/api/v1/rooms/room-1/messages",
        ] {
            assert!(
                !is_federation_protocol_route(bad),
                "path '{bad}' should be rejected"
            );
        }
    }
}
