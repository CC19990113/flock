use crate::auth::constant_time_eq;
use crate::state::HubState;
use axum::{
    extract::{Path as AxumPath, State},
    http::{
        header::{CACHE_CONTROL, CONTENT_SECURITY_POLICY, CONTENT_TYPE, REFERRER_POLICY},
        HeaderName, HeaderValue, StatusCode,
    },
    response::{IntoResponse, Response},
    Json,
};
use flock_core::now_unix_ms;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, Mutex};
use uuid::Uuid;

include!(concat!(env!("OUT_DIR"), "/embedded_web_ui.rs"));

const UI_SESSION_CODE_TTL_MS: i64 = 30_000;
const UI_SESSION_MAX_CODES: usize = 32;

const WEB_UI_CSP: &str = "default-src 'self'; script-src 'self'; style-src 'self' 'unsafe-inline'; img-src 'self' data: blob:; font-src 'self' data:; connect-src 'self' http://127.0.0.1:* ws://127.0.0.1:* http://localhost:* ws://localhost:*; object-src 'none'; base-uri 'self'; form-action 'self'; frame-ancestors 'none'";

/// In-memory store for short-lived, single-use browser session exchange codes
/// issued by `flock web` (`POST /api/v1/ui/session`).
pub struct WebUiSessionStore {
    codes: Mutex<HashMap<String, i64>>,
}

impl Default for WebUiSessionStore {
    fn default() -> Self {
        Self::new()
    }
}

impl WebUiSessionStore {
    pub fn new() -> Self {
        Self {
            codes: Mutex::new(HashMap::new()),
        }
    }

    pub fn issue_code(&self) -> (String, i64) {
        let now = now_unix_ms();
        let expires_at = now + UI_SESSION_CODE_TTL_MS;
        let code = format!("{}{}", Uuid::new_v4().simple(), Uuid::new_v4().simple());
        let mut guard = self.codes.lock().unwrap_or_else(|e| e.into_inner());
        guard.retain(|_, exp| *exp > now);
        while guard.len() >= UI_SESSION_MAX_CODES {
            let oldest = guard
                .iter()
                .min_by_key(|(_, exp)| **exp)
                .map(|(k, _)| k.clone());
            if let Some(k) = oldest {
                guard.remove(&k);
            } else {
                break;
            }
        }
        guard.insert(code.clone(), expires_at);
        (code, expires_at)
    }

    pub fn consume_code(&self, candidate: &str) -> bool {
        let trimmed = candidate.trim();
        if trimmed.is_empty() {
            return false;
        }
        let now = now_unix_ms();
        let mut guard = self.codes.lock().unwrap_or_else(|e| e.into_inner());
        guard.retain(|_, exp| *exp > now);
        let matched_key = guard
            .keys()
            .find(|k| constant_time_eq(trimmed, k))
            .cloned();
        if let Some(k) = matched_key {
            guard.remove(&k);
            true
        } else {
            false
        }
    }
}

#[derive(Debug, Serialize)]
pub struct CreateUiSessionResponse {
    pub code: String,
    pub expires_at: i64,
    pub url: String,
}

#[derive(Debug, Deserialize)]
pub struct ExchangeUiSessionRequest {
    pub code: String,
}

#[derive(Debug, Serialize)]
pub struct ExchangeUiSessionResponse {
    pub token: String,
    pub is_admin: bool,
}

pub async fn create_ui_session_route(
    State(state): State<Arc<HubState>>,
) -> Json<CreateUiSessionResponse> {
    let (code, expires_at) = state.web_ui_sessions.issue_code();
    let port = resolve_loopback_port(&state).await;
    let url = format!("http://127.0.0.1:{port}/?code={code}");
    Json(CreateUiSessionResponse {
        code,
        expires_at,
        url,
    })
}

async fn resolve_loopback_port(state: &HubState) -> u16 {
    let live = state.federation.live_bind_addr().await;
    if let Some((_, p)) = live.rsplit_once(':') {
        if let Ok(port) = p.parse::<u16>() {
            if port > 0 {
                return port;
            }
        }
    }
    let fallback = flock_core::flock_addr();
    fallback
        .rsplit_once(':')
        .and_then(|(_, p)| p.parse::<u16>().ok())
        .filter(|p| *p > 0)
        .unwrap_or(47200)
}

pub async fn exchange_ui_session_route(
    State(state): State<Arc<HubState>>,
    Json(req): Json<ExchangeUiSessionRequest>,
) -> Response {
    if !state.web_ui_sessions.consume_code(&req.code) {
        return (
            StatusCode::UNAUTHORIZED,
            Json(serde_json::json!({
                "error": "invalid, expired, or already used web session code"
            })),
        )
            .into_response();
    }
    let is_admin = state.admin_token.is_some();
    let token = state
        .admin_token
        .clone()
        .or_else(|| state.auth_token.clone())
        .unwrap_or_default();
    Json(ExchangeUiSessionResponse { token, is_admin }).into_response()
}

fn is_safe_relative_asset_path(raw: &str) -> bool {
    if raw.is_empty() || raw.contains('\\') || raw.contains('\0') {
        return false;
    }
    Path::new(raw)
        .components()
        .all(|c| matches!(c, Component::Normal(_)))
}

fn runtime_dist_asset(rel: &str) -> Option<(Vec<u8>, &'static str)> {
    let base = std::env::var_os("FLOCK_WEB_DIST_DIR")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)?;
    if !is_safe_relative_asset_path(rel) {
        return None;
    }
    let full = base.join(rel);
    let bytes = std::fs::read(&full).ok()?;
    let lower = rel.to_ascii_lowercase();
    let mime = if lower.ends_with(".html") {
        "text/html; charset=utf-8"
    } else if lower.ends_with(".js") || lower.ends_with(".mjs") {
        "application/javascript; charset=utf-8"
    } else if lower.ends_with(".css") {
        "text/css; charset=utf-8"
    } else if lower.ends_with(".png") {
        "image/png"
    } else if lower.ends_with(".svg") {
        "image/svg+xml"
    } else if lower.ends_with(".ico") {
        "image/x-icon"
    } else {
        "application/octet-stream"
    };
    Some((bytes, mime))
}

fn attach_security_headers(resp: &mut Response, mime: &str, immutable: bool) {
    let headers = resp.headers_mut();
    headers.insert(CONTENT_TYPE, HeaderValue::from_str(mime).unwrap_or(HeaderValue::from_static("application/octet-stream")));
    headers.insert(CONTENT_SECURITY_POLICY, HeaderValue::from_static(WEB_UI_CSP));
    headers.insert(
        HeaderName::from_static("x-frame-options"),
        HeaderValue::from_static("DENY"),
    );
    headers.insert(
        HeaderName::from_static("x-content-type-options"),
        HeaderValue::from_static("nosniff"),
    );
    headers.insert(REFERRER_POLICY, HeaderValue::from_static("no-referrer"));
    if immutable {
        headers.insert(
            CACHE_CONTROL,
            HeaderValue::from_static("public, max-age=31536000, immutable"),
        );
    } else {
        headers.insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));
    }
}

fn serve_asset(rel: &str, immutable: bool) -> Response {
    if !is_safe_relative_asset_path(rel) {
        return StatusCode::BAD_REQUEST.into_response();
    }
    if let Some((bytes, mime)) = lookup_embedded_asset(rel) {
        let mut resp = (StatusCode::OK, bytes).into_response();
        attach_security_headers(&mut resp, mime, immutable);
        return resp;
    }
    if let Some((bytes, mime)) = runtime_dist_asset(rel) {
        let mut resp = (StatusCode::OK, bytes).into_response();
        attach_security_headers(&mut resp, mime, immutable);
        return resp;
    }
    if rel == "index.html" {
        let body = "<!doctype html><html lang=\"en\"><head><meta charset=\"utf-8\"><title>Flock Web Console</title></head><body style=\"font-family:system-ui,sans-serif;padding:2rem\"><h1>Flock Web Console not embedded</h1><p>This build of <code>flock</code> was compiled without embedded frontend assets. Rebuild with <code>apps/flock-desktop/dist</code> present (or set <code>FLOCK_WEB_DIST_DIR</code>).</p></body></html>";
        let mut resp = (StatusCode::SERVICE_UNAVAILABLE, body).into_response();
        attach_security_headers(&mut resp, "text/html; charset=utf-8", false);
        return resp;
    }
    StatusCode::NOT_FOUND.into_response()
}

pub async fn serve_index_route() -> Response {
    serve_asset("index.html", false)
}

pub async fn serve_favicon_route() -> Response {
    serve_asset("favicon.png", false)
}

pub async fn serve_asset_route(AxumPath(path): AxumPath<String>) -> Response {
    let trimmed = path.trim_start_matches('/');
    let rel = format!("assets/{trimmed}");
    serve_asset(&rel, true)
}

pub fn is_web_ui_embedded() -> bool {
    WEB_UI_EMBEDDED
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn session_store_code_is_single_use() {
        let store = WebUiSessionStore::new();
        let (code, exp) = store.issue_code();
        assert!(exp > now_unix_ms());
        assert!(store.consume_code(&code));
        assert!(!store.consume_code(&code));
        assert!(!store.consume_code("nonexistent"));
        assert!(!store.consume_code("   "));
    }

    #[test]
    fn safe_asset_path_rejects_traversal() {
        assert!(is_safe_relative_asset_path("index.html"));
        assert!(is_safe_relative_asset_path("assets/app-123.js"));
        assert!(!is_safe_relative_asset_path("../secret"));
        assert!(!is_safe_relative_asset_path("assets/../../etc/passwd"));
        assert!(!is_safe_relative_asset_path("/etc/passwd"));
        assert!(!is_safe_relative_asset_path("assets\\evil.js"));
    }
}
