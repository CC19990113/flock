use crate::state::HubState;
use axum::{
    extract::{Request, State},
    http::{
        header::{AUTHORIZATION, HOST, ORIGIN},
        HeaderValue, Method, StatusCode,
    },
    middleware::Next,
    response::{IntoResponse, Response},
    Json,
};
use serde_json::json;
use std::sync::Arc;
use tower_http::cors::{AllowOrigin, Any, CorsLayer};

fn is_valid_port(port: &str) -> bool {
    !port.is_empty() && port.bytes().all(|b| b.is_ascii_digit()) && port.parse::<u16>().is_ok()
}

/// Checks whether an HTTP `Origin` header is an allowed local/Tauri origin.
pub fn is_allowed_origin(origin: &str) -> bool {
    let lower = origin.trim().to_ascii_lowercase();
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
    let lower = host.trim().to_ascii_lowercase();
    for base in ["127.0.0.1", "localhost", "[::1]"] {
        if let Some(rest) = lower.strip_prefix(base) {
            return rest.is_empty() || rest.strip_prefix(':').is_some_and(is_valid_port);
        }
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

/// Validates `Host` (must be `127.0.0.1`, `localhost`, or `[::1]`, optional port)
/// and `Origin` (if present, must be in the allowed Tauri/loopback origin list).
pub async fn host_origin_middleware(req: Request, next: Next) -> Response {
    let host_ok = match req.headers().get(HOST) {
        Some(val) => val.to_str().ok().is_some_and(is_allowed_host),
        None => req
            .uri()
            .authority()
            .map(|a| a.as_str())
            .is_some_and(is_allowed_host),
    };
    if !host_ok {
        return forbidden("forbidden Host header");
    }

    if let Some(origin_hdr) = req.headers().get(ORIGIN) {
        let origin_ok = origin_hdr.to_str().ok().is_some_and(is_allowed_origin);
        if !origin_ok {
            return forbidden("forbidden Origin header");
        }
    }

    next.run(req).await
}

/// Enforces Bearer token authentication (`Authorization: Bearer <token>` or `?token=<token>`)
/// on all routes except `GET /healthz` when `state.auth_token` is `Some` and
/// `FLOCK_ALLOW_INSECURE_LOCAL` is not `"1"`.
pub async fn bearer_auth_middleware(
    State(state): State<Arc<HubState>>,
    req: Request,
    next: Next,
) -> Response {
    if req.method() == Method::GET && req.uri().path() == "/healthz" {
        return next.run(req).await;
    }

    if std::env::var("FLOCK_ALLOW_INSECURE_LOCAL")
        .ok()
        .as_deref()
        == Some("1")
    {
        return next.run(req).await;
    }

    let Some(ref expected) = state.auth_token else {
        return next.run(req).await;
    };

    if extract_bearer_token(&req).is_some_and(|tok| constant_time_eq(&tok, expected))
        || extract_query_token(&req).is_some_and(|tok| constant_time_eq(&tok, expected))
    {
        return next.run(req).await;
    }

    unauthorized("missing or invalid bearer token")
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
        if let Some((k, v)) = pair.split_once('=') {
            if k == "token" {
                let decoded = percent_decode_simple(v);
                let trimmed = decoded.trim();
                if !trimmed.is_empty() {
                    return Some(trimmed.to_string());
                }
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
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let Ok(hex_str) = std::str::from_utf8(&bytes[i + 1..i + 3]) {
                if let Ok(val) = u8::from_str_radix(hex_str, 16) {
                    out.push(val);
                    i += 3;
                    continue;
                }
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn constant_time_eq(a: &str, b: &str) -> bool {
    let ab = a.as_bytes();
    let bb = b.as_bytes();
    let mut diff = ab.len() ^ bb.len();
    for (&x, &y) in ab.iter().zip(bb.iter()) {
        diff |= (x ^ y) as usize;
    }
    diff == 0
}
