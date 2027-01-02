//! SessionGraph Memory v2 HTTP reverse proxy.
//!
//! All vault note storage, consolidation, context assembly, and maintenance now
//! run inside the standalone `flock-memory` loopback HTTP sidecar managed by
//! [`crate::modules::ModuleManager`]. Merge [`memory_v2_read_router`] with
//! ordinary Hub routes and [`memory_v2_write_router`] before the admin
//! middleware. When the `memory` module is uninstalled or disabled, every route
//! returns HTTP 503 with [`flock_core::ModuleRequiredPayload`].

use crate::HubState;
use crate::error::HubHttpError;
use axum::{
    Json, Router,
    body::Bytes,
    extract::State,
    http::{
        HeaderMap, HeaderValue, Method, StatusCode, Uri,
        header::{CONTENT_TYPE, ETAG, IF_MATCH},
    },
    response::{IntoResponse, Response},
    routing::{delete, get, post, put},
};
use flock_core::{FlockError, ModuleId};
use flock_sessiongraph::vault;
pub use flock_sessiongraph::vault::{
    INDEX_MAX_BYTES as MEMORY_MAX_BYTES, INDEX_MAX_LINES as MEMORY_MAX_LINES,
};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::{
    path::PathBuf,
    sync::{Arc, OnceLock},
    time::Duration,
};

mod refiner;

pub const DEFAULT_STALENESS_DAYS: u64 = 30;
pub const CONTEXT_TOKEN_LIMIT: usize = 1_000;
const INDEX: &str = "MEMORY.md";
pub(crate) const SYNC_PENDING: &str =
    "Markdown published. SQLite memory sync failed, retry with SessionGraph index.";
pub(crate) const SYNC_HEADER: &str = "x-flock-memory-sync";

fn new_id() -> String {
    uuid::Uuid::new_v4().to_string()
}

fn default_days() -> u64 {
    DEFAULT_STALENESS_DAYS
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct VaultNote {
    pub id: String,
    pub scope: String,
    #[serde(rename = "type", alias = "kind")]
    pub kind: String,
    #[serde(default)]
    pub title: String,
    #[serde(default, alias = "body")]
    pub content: String,
    pub workspace: Option<String>,
    pub agent: Option<String>,
    #[serde(default)]
    pub tags: Vec<String>,
    #[serde(default, alias = "isDraft", alias = "is_draft")]
    pub draft: bool,
    /// Unix milliseconds.
    #[serde(alias = "updatedAt")]
    pub updated_at: i64,
    #[serde(default = "default_days", alias = "stalenessDays")]
    pub staleness_days: u64,
    #[serde(default)]
    pub stale: bool,
    #[serde(default)]
    pub etag: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct VaultUpsertRequest {
    #[serde(default = "new_id")]
    pub id: String,
    pub scope: String,
    #[serde(rename = "type", alias = "kind")]
    pub kind: String,
    #[serde(default)]
    pub title: String,
    #[serde(alias = "body")]
    pub content: String,
    pub workspace: Option<String>,
    pub agent: Option<String>,
    #[serde(default)]
    pub tags: Vec<String>,
    #[serde(default, alias = "isDraft", alias = "is_draft")]
    pub draft: bool,
    #[serde(alias = "stalenessDays")]
    pub staleness_days: Option<u64>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct VaultListQuery {
    pub id: Option<String>,
    pub offset: Option<usize>,
    pub scope: Option<String>,
    #[serde(rename = "type", alias = "kind")]
    pub kind: Option<String>,
    pub workspace: Option<String>,
    pub agent: Option<String>,
    pub query: Option<String>,
    #[serde(default, alias = "staleOnly")]
    pub stale_only: bool,
    #[serde(alias = "stalenessDays")]
    pub staleness_days: Option<u64>,
    pub limit: Option<usize>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MemoryVaultSnapshot {
    pub notes: Vec<VaultNote>,
    pub total: usize,
    pub etag: String,
    #[serde(rename = "indexLines", alias = "index_lines")]
    pub index_lines: usize,
    #[serde(rename = "indexBytes", alias = "index_bytes")]
    pub index_bytes: usize,
    #[serde(alias = "stalenessDays")]
    pub staleness_days: u64,
    pub stale: bool,
    #[serde(alias = "memoryMd")]
    pub memory_md: String,
    pub warnings: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MemoryVaultSaveResponse {
    pub note: VaultNote,
    pub etag: String,
    #[serde(rename = "indexLines")]
    pub index_lines: usize,
    #[serde(rename = "indexBytes")]
    pub index_bytes: usize,
    pub memory_md: String,
    pub warnings: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(deny_unknown_fields)]
pub struct ConsolidateRequest {
    pub scope: Option<String>,
    #[serde(alias = "type")]
    pub kind: Option<String>,
    pub workspace: Option<String>,
    pub agent: Option<String>,
    pub query: Option<String>,
    pub id: Option<String>,
    #[serde(default, alias = "staleOnly")]
    pub stale_only: bool,
    #[serde(alias = "stalenessDays")]
    pub staleness_days: Option<u64>,
    #[serde(default, alias = "dryRun")]
    pub dry_run: bool,
    #[serde(
        default,
        alias = "pruneStale",
        alias = "prune_stale_drafts",
        alias = "pruneStaleDrafts"
    )]
    pub prune_stale: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct ConsolidateReport {
    /// Plan validator on preview, new snapshot validator after publication.
    pub etag: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub snapshot_etag: Option<String>,
    pub memory_md: String,
    pub would_remove: Vec<PathBuf>,
    #[serde(alias = "dryRun")]
    pub dry_run: bool,
    pub scanned: usize,
    pub duplicates: usize,
    pub merged: usize,
    pub removed: usize,
    #[serde(alias = "staleRemoved")]
    pub stale_removed: usize,
    #[serde(alias = "indexLines")]
    pub index_lines: usize,
    #[serde(alias = "indexBytes")]
    pub index_bytes: usize,
    pub warnings: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct ContextQuery {
    pub workspace: Option<String>,
    pub agent: Option<String>,
    pub query: Option<String>,
    pub limit: Option<usize>,
    #[serde(alias = "maxTokens")]
    pub max_tokens: Option<usize>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ContextResponse {
    pub context: String,
    #[serde(alias = "noteIds")]
    pub note_ids: Vec<String>,
    pub tokens: usize,
    pub truncated: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MaintenanceRequest {
    pub action: String,
    pub days: Option<u64>,
    #[serde(alias = "maxMb", alias = "maxMB")]
    pub max_mb: Option<u64>,
    #[serde(default, alias = "dryRun")]
    pub dry_run: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MaintenanceReport {
    pub ok: bool,
    pub status: String,
    pub details: String,
    pub warnings: Vec<String>,
    #[serde(flatten)]
    pub request: MaintenanceRequest,
}

#[derive(Debug, thiserror::Error)]
#[error("{message}")]
pub struct MemoryError {
    pub status: StatusCode,
    pub message: String,
}

impl MemoryError {
    pub(crate) fn new(status: StatusCode, message: impl Into<String>) -> Self {
        Self {
            status,
            message: message.into(),
        }
    }

    pub(crate) fn bad(message: impl Into<String>) -> Self {
        Self::new(StatusCode::BAD_REQUEST, message)
    }

    pub(crate) fn from_sidecar_response(status: StatusCode, body: &[u8]) -> Self {
        if let Ok(value) = serde_json::from_slice::<serde_json::Value>(body)
            && let Some(msg) = value.get("error").and_then(serde_json::Value::as_str)
        {
            return Self::new(status, msg.to_owned());
        }
        let text = String::from_utf8_lossy(body).trim().to_owned();
        let msg = if text.is_empty() {
            format!("memory sidecar returned HTTP {}", status.as_u16())
        } else {
            text
        };
        Self::new(status, msg)
    }
}

impl IntoResponse for MemoryError {
    fn into_response(self) -> Response {
        (
            self.status,
            Json(json!({"status": self.status.as_u16(), "error": self.message})),
        )
            .into_response()
    }
}

pub(crate) fn component(s: &str, field: &str) -> std::result::Result<(), MemoryError> {
    if s.len() > vault::MAX_COMPONENT_BYTES {
        return Err(MemoryError::bad(format!(
            "{field} exceeds {} UTF-8 bytes",
            vault::MAX_COMPONENT_BYTES
        )));
    }
    if s.is_empty() {
        return Err(MemoryError::bad(format!("invalid {field} path component")));
    }
    let stem = s
        .split('.')
        .next()
        .unwrap_or_default()
        .trim_end()
        .to_ascii_uppercase();
    let device = matches!(
        stem.as_str(),
        "CON" | "AUX" | "PRN" | "NUL" | "CLOCK$" | "CONIN$" | "CONOUT$"
    ) || ["COM", "LPT"].iter().any(|prefix| {
        stem.strip_prefix(prefix).is_some_and(|n| {
            matches!(
                n,
                "0" | "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9" | "¹" | "²" | "³"
            )
        })
    });
    if s.trim() != s
        || s.starts_with('.')
        || s.contains("..")
        || s.ends_with('.')
        || s.chars().any(|c| {
            c.is_control() || matches!(c, '\u{2028}' | '\u{2029}') || "/\\:<>\"|?*".contains(c)
        })
        || device
        || s.eq_ignore_ascii_case("memory")
        || s.eq_ignore_ascii_case(INDEX)
        || (field == "id" && s.eq_ignore_ascii_case("consolidate"))
    {
        return Err(MemoryError::bad(format!("invalid {field} path component")));
    }
    Ok(())
}

pub(crate) struct SidecarProxyResponse {
    pub status: StatusCode,
    pub headers: HeaderMap,
    pub body: Vec<u8>,
}

pub(crate) fn if_match_header(value: &str) -> flock_core::Result<HeaderValue> {
    HeaderValue::from_str(value)
        .ok()
        .filter(|header| header.to_str().is_ok() && !value.trim().is_empty())
        .ok_or_else(|| FlockError::InvalidRequest("invalid If-Match header".into()))
}

fn collect_if_match(headers: &HeaderMap) -> flock_core::Result<Option<HeaderValue>> {
    let mut tags = Vec::new();
    for header in headers.get_all(IF_MATCH) {
        tags.push(
            header
                .to_str()
                .map_err(|_| FlockError::InvalidRequest("invalid If-Match header".into()))?,
        );
    }
    (!tags.is_empty())
        .then(|| if_match_header(&tags.join(",")))
        .transpose()
}

/// Health checks and proxied requests share this private transport. The Hub's
/// public HTTP client can use a proxy or follow redirects to other hosts.
pub(crate) fn loopback_client() -> flock_core::Result<&'static reqwest::Client> {
    static CLIENT: OnceLock<Result<reqwest::Client, reqwest::Error>> = OnceLock::new();
    CLIENT
        .get_or_init(|| {
            reqwest::Client::builder()
                .no_proxy()
                .redirect(reqwest::redirect::Policy::none())
                .connect_timeout(Duration::from_secs(3))
                // Allow a 120s refiner deadline plus model startup and local I/O.
                .timeout(Duration::from_secs(150))
                .build()
        })
        .as_ref()
        .map_err(|e| FlockError::Internal(format!("creating Memory client: {e}")))
}

/// Proxies a Memory v2 HTTP request to the running `flock-memory` loopback sidecar.
/// Preserves `If-Match` on outbound requests and `ETag`, `Content-Type`,
/// `x-flock-memory-sync`, and HTTP status codes on responses.
pub(crate) async fn call_memory_sidecar(
    state: &Arc<HubState>,
    method: Method,
    path_and_query: &str,
    if_match: Option<HeaderValue>,
    content_type: Option<&str>,
    body: Option<Vec<u8>>,
) -> flock_core::Result<SidecarProxyResponse> {
    let ep = state.modules.require_endpoint(ModuleId::Memory).await?;
    let url = format!("{}{path_and_query}", ep.base_url);
    // Only forward the explicit public allowlist below. A Refiner callback
    // is minted here, never copied from an inbound HTTP request.
    let callback = refiner::Callback::open(state, &method, path_and_query, body.as_deref()).await;
    let mut req = loopback_client()?
        .request(method, &url)
        .bearer_auth(&ep.token);
    if let Some(callback) = &callback {
        req = req.header("x-flock-refiner-callback", callback.header.clone());
    }
    if let Some(val) = if_match {
        req = req.header(IF_MATCH, val);
    }
    if let Some(ct) = content_type
        && let Ok(val) = HeaderValue::from_str(ct)
    {
        req = req.header(CONTENT_TYPE, val);
    }
    if let Some(bytes) = body {
        req = req.body(bytes);
    }
    let path = path_and_query.split('?').next().unwrap_or_default();
    let resp = req.send().await.map_err(|err| {
        FlockError::Internal(format!(
            "memory sidecar request to {path} failed: {}",
            err.without_url()
        ))
    })?;
    let status = resp.status();
    let mut out_headers = HeaderMap::new();
    for name in [ETAG, CONTENT_TYPE] {
        if let Some(val) = resp.headers().get(&name) {
            out_headers.insert(name, val.clone());
        }
    }
    if let Some(val) = resp.headers().get(SYNC_HEADER) {
        out_headers.insert(SYNC_HEADER, val.clone());
    }
    let body = resp
        .bytes()
        .await
        .map_err(|err| {
            FlockError::Internal(format!(
                "failed reading memory sidecar response for {path}: {}",
                err.without_url()
            ))
        })?
        .to_vec();
    Ok(SidecarProxyResponse {
        status,
        headers: out_headers,
        body,
    })
}

async fn proxy_route(
    state: Arc<HubState>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    body: Option<Bytes>,
) -> Response {
    let if_match = match collect_if_match(&headers) {
        Ok(cond) => cond,
        Err(err) => {
            return (
                StatusCode::BAD_REQUEST,
                Json(json!({"status":400, "error":err.to_string(), "code":"invalid_request"})),
            )
                .into_response();
        }
    };
    let content_type = headers
        .get(CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .map(str::to_owned);
    let path_and_query = uri
        .path_and_query()
        .map(|pq| pq.as_str())
        .unwrap_or_else(|| uri.path());
    match call_memory_sidecar(
        &state,
        method,
        path_and_query,
        if_match,
        content_type.as_deref(),
        body.map(|b| b.to_vec()),
    )
    .await
    {
        Ok(proxied) => {
            let mut resp = (proxied.status, proxied.body).into_response();
            for (k, v) in proxied.headers {
                if let Some(name) = k {
                    resp.headers_mut().insert(name, v);
                }
            }
            resp
        }
        Err(err) => HubHttpError(err).into_response(),
    }
}

pub async fn vault_get(
    State(state): State<Arc<HubState>>,
    uri: Uri,
    headers: HeaderMap,
) -> Response {
    proxy_route(state, Method::GET, uri, headers, None).await
}

pub async fn vault_upsert(
    State(state): State<Arc<HubState>>,
    uri: Uri,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    proxy_route(state, Method::POST, uri, headers, Some(body)).await
}

pub async fn vault_delete(
    State(state): State<Arc<HubState>>,
    uri: Uri,
    headers: HeaderMap,
) -> Response {
    proxy_route(state, Method::DELETE, uri, headers, None).await
}

pub async fn vault_consolidate(
    State(state): State<Arc<HubState>>,
    uri: Uri,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    proxy_route(state, Method::POST, uri, headers, Some(body)).await
}

pub async fn context_get(
    State(state): State<Arc<HubState>>,
    uri: Uri,
    headers: HeaderMap,
) -> Response {
    proxy_route(state, Method::GET, uri, headers, None).await
}

async fn review(
    State(state): State<Arc<HubState>>,
    uri: Uri,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    proxy_route(state, Method::POST, uri, headers, Some(body)).await
}

async fn update_proxy(
    State(state): State<Arc<HubState>>,
    uri: Uri,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    proxy_route(state, Method::PUT, uri, headers, Some(body)).await
}

pub async fn maintenance(
    State(state): State<Arc<HubState>>,
    uri: Uri,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    proxy_route(state, Method::POST, uri, headers, Some(body)).await
}

/// Read routes use the Hub's normal authentication layer.
pub fn memory_v2_read_router() -> Router<Arc<HubState>> {
    Router::new()
        .route("/api/v1/sessiongraph/vault", get(vault_get))
        .route("/api/v1/sessiongraph/vault-search", get(vault_get))
        .route("/api/v1/sessiongraph/context", get(context_get))
        .route("/api/v1/memory/embedding/status", get(vault_get))
        .route("/api/v1/memory/embedding/catalog", get(vault_get))
        .route("/api/v1/memory/refiner/config", get(vault_get))
        .route("/api/v1/memory/refiner/peers", get(vault_get))
}

/// Merge before applying require_admin_middleware, including for dry runs.
pub fn memory_v2_write_router() -> Router<Arc<HubState>> {
    Router::new()
        .route("/api/v1/sessiongraph/learning", post(review))
        .route("/api/v1/sessiongraph/conflicts", post(review))
        .route("/api/v1/sessiongraph/vault", post(vault_upsert))
        .route("/api/v1/sessiongraph/vault/{id}", delete(vault_delete))
        .route(
            "/api/v1/sessiongraph/vault/consolidate",
            post(vault_consolidate),
        )
        .route("/api/v1/sessiongraph/maintenance", post(maintenance))
        .route("/api/v1/memory/embedding/config", put(update_proxy))
        .route("/api/v1/memory/embedding/download", post(review))
        .route("/api/v1/memory/embedding/backfill", post(review))
        .route(
            "/api/v1/memory/embedding/models/{id}",
            delete(vault_delete),
        )
        .route("/api/v1/memory/refiner/config", put(update_proxy))
        .route("/api/v1/memory/refiner/test", post(review))
        .route("/api/v1/memory/refiner/summarize", post(review))
}

pub fn memory_v2_router() -> Router<Arc<HubState>> {
    memory_v2_read_router().merge(memory_v2_write_router())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::auth::{AuthRole, require_admin_middleware};
    use axum::{
        Extension,
        body::{Body, to_bytes},
        http::Request,
        middleware,
    };
    use flock_store::FlockStore;
    use serde_json::Value;
    use std::convert::Infallible;
    use std::path::Path;

    fn sandbox_state(home: &Path) -> Arc<HubState> {
        let store = FlockStore::open_in_memory().unwrap();
        let asset_paths = flock_assets::AssetPaths::for_sandbox(
            home.to_path_buf(),
            home.to_path_buf(),
            home.join(".dsh"),
            home.join(".gemini"),
            home.join("repo"),
        );
        let agy_adapter = crate::state::isolated_antigravity(&asset_paths);
        HubState::with_all_options_and_adapter(
            store,
            None,
            crate::new_sessiongraph_engine(flock_sessiongraph::SessionGraphConfig::isolated(
                home.join("sg.db"),
            )),
            home.join("sg.json"),
            Arc::new(crate::LiveHarnessManager),
            asset_paths,
            agy_adapter,
        )
    }

    async fn oneshot<S>(mut app: S, req: Request<Body>) -> Response
    where
        S: axum::ServiceExt<Request<Body>, Response = Response, Error = Infallible>,
    {
        std::future::poll_fn(|cx| app.poll_ready(cx)).await.unwrap();
        app.call(req).await.unwrap()
    }

    #[tokio::test]
    async fn memory_routes_return_503_module_required_when_disabled() {
        let dir = tempfile::tempdir().unwrap();
        let state = sandbox_state(dir.path());
        let app = memory_v2_router().with_state(state);

        for (method, uri, body) in [
            ("GET", "/api/v1/sessiongraph/vault", Body::empty()),
            ("GET", "/api/v1/sessiongraph/context", Body::empty()),
            ("POST", "/api/v1/sessiongraph/learning", Body::from("{}")),
            ("POST", "/api/v1/sessiongraph/conflicts", Body::from("{}")),
            (
                "POST",
                "/api/v1/sessiongraph/vault",
                Body::from(r#"{"scope":"global","type":"user","content":"hi"}"#),
            ),
            ("DELETE", "/api/v1/sessiongraph/vault/n1", Body::empty()),
            (
                "POST",
                "/api/v1/sessiongraph/vault/consolidate",
                Body::from("{}"),
            ),
            (
                "POST",
                "/api/v1/sessiongraph/maintenance",
                Body::from(r#"{"action":"quick_check"}"#),
            ),
        ] {
            let res = oneshot(
                app.clone(),
                Request::builder()
                    .method(method)
                    .uri(uri)
                    .header(CONTENT_TYPE, "application/json")
                    .body(body)
                    .unwrap(),
            )
            .await;
            assert_eq!(
                res.status(),
                StatusCode::SERVICE_UNAVAILABLE,
                "{method} {uri}"
            );
            let bytes = to_bytes(res.into_body(), 4096).await.unwrap();
            let payload: Value = serde_json::from_slice(&bytes).unwrap();
            assert_eq!(payload["error"], "module_required");
            assert_eq!(payload["module"], "memory");
        }
    }

    #[tokio::test]
    async fn memory_write_routes_keep_admin_middleware_ordering() {
        let dir = tempfile::tempdir().unwrap();
        let state = sandbox_state(dir.path());
        let admin_routes = memory_v2_write_router()
            .route_layer(middleware::from_fn(require_admin_middleware))
            .with_state(Arc::clone(&state));
        let app = Router::new()
            .merge(memory_v2_read_router().with_state(state))
            .merge(admin_routes);

        let res = oneshot(
            app.clone(),
            Request::builder()
                .method("POST")
                .uri("/api/v1/sessiongraph/vault")
                .extension(AuthRole::Peer)
                .header(CONTENT_TYPE, "application/json")
                .body(Body::from("{}"))
                .unwrap(),
        )
        .await;
        assert_eq!(res.status(), StatusCode::FORBIDDEN);

        for endpoint in ["learning", "conflicts"] {
            let preview = Request::builder()
                .method("POST")
                .uri(format!("/api/v1/sessiongraph/{endpoint}"))
                .extension(AuthRole::Peer)
                .body(Body::from("{}"))
                .unwrap();
            assert_eq!(
                oneshot(app.clone(), preview).await.status(),
                StatusCode::FORBIDDEN
            );
        }

        for (method, path) in [
            ("PUT", "embedding/config"),
            ("POST", "embedding/download"),
            ("POST", "embedding/backfill"),
            ("DELETE", "embedding/models/id"),
            ("PUT", "refiner/config"),
            ("POST", "refiner/test"),
            ("POST", "refiner/summarize"),
        ] {
            let request = Request::builder()
                .method(method)
                .uri(format!("/api/v1/memory/{path}"))
                .extension(AuthRole::Peer)
                .header(CONTENT_TYPE, "application/json")
                .body(Body::from("{}"))
                .unwrap();
            assert_eq!(
                oneshot(app.clone(), request).await.status(),
                StatusCode::FORBIDDEN,
                "{method} {path}"
            );
        }

        // Read route reaches the proxy layer and returns 503 (module_required), not 403.
        let res = oneshot(
            app.clone(),
            Request::builder()
                .method("GET")
                .uri("/api/v1/sessiongraph/vault")
                .extension(AuthRole::Peer)
                .body(Body::empty())
                .unwrap(),
        )
        .await;
        assert_eq!(res.status(), StatusCode::SERVICE_UNAVAILABLE);
        let _ = Extension(AuthRole::Peer);
    }

    #[tokio::test]
    async fn refiner_callbacks_are_bound_to_one_request_and_expire_on_drop() {
        use super::refiner::Callback;
        let dir = tempfile::tempdir().unwrap();
        let hub = sandbox_state(dir.path());
        let first = Callback::open(&hub, &Method::GET, "/api/v1/memory/refiner/peers", None)
            .await
            .unwrap();
        let second = Callback::open(
            &hub,
            &Method::POST,
            "/api/v1/memory/refiner/summarize",
            None,
        )
        .await
        .unwrap();
        let (port, token) = first.header.to_str().unwrap().split_once(' ').unwrap();
        let (_, other) = second.header.to_str().unwrap().split_once(' ').unwrap();
        let client = loopback_client().unwrap();
        let url = format!("http://127.0.0.1:{port}/api/v1");
        let peers = || client.get(format!("{url}/peers"));
        assert_eq!(
            peers().bearer_auth(other).send().await.unwrap().status(),
            StatusCode::UNAUTHORIZED
        );
        assert_eq!(
            peers().bearer_auth(token).send().await.unwrap().status(),
            StatusCode::OK
        );
        let response = client
            .post(format!("{url}/review"))
            .bearer_auth(token)
            .json(&json!({"peer_id":"reviewer","prompt":"prompt"}))
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::FORBIDDEN);
        let old_token = token.to_string();
        drop(first);
        if let Ok(response) = peers().bearer_auth(old_token).send().await {
            assert_eq!(response.status(), StatusCode::GONE);
        }
        assert!(hub.store.list_rooms().unwrap().is_empty());
    }

    #[tokio::test]
    async fn dropping_refiner_callback_cancels_pending_review_and_blocks_replays() {
        let dir = tempfile::tempdir().unwrap();
        let hub = sandbox_state(dir.path());
        let reviewer = serde_json::from_value(json!({
            "id":"reviewer","display_name":"Reviewer","harness_kind":"dsh"
        }))
        .unwrap();
        hub.store.upsert_peer(&reviewer).unwrap();
        let (handle, _requests) = crate::ws::rpc_tests::channel("reviewer");
        hub.ws_bus.register("reviewer".into(), handle).await;
        let root = dir.path().join("memory");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(
            root.join("refiner.json"),
            json!({"mode":"flock_agent","features":{"summarize":true},
                   "flock_agent":{"peer_id":"reviewer","timeout_secs":60}})
            .to_string(),
        )
        .unwrap();
        let grant = refiner::Callback::open(
            &hub,
            &Method::POST,
            "/api/v1/memory/refiner/summarize",
            None,
        )
        .await
        .unwrap();
        let (port, token) = grant.header.to_str().unwrap().split_once(' ').unwrap();
        let send = || {
            loopback_client()
                .unwrap()
                .post(format!("http://127.0.0.1:{port}/api/v1/review"))
                .bearer_auth(token)
                .json(&json!({"peer_id":"reviewer","prompt":"summarize this note"}))
                .send()
        };
        let pending = tokio::spawn(send());
        let room = tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                if let Some(room) = hub.store.list_rooms().unwrap().pop()
                    && hub.hub_inbox.has_room_waiter(&room.id)
                {
                    break room;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap();
        assert_eq!(send().await.unwrap().status(), StatusCode::CONFLICT);
        drop(grant);
        let response = tokio::time::timeout(Duration::from_secs(2), pending)
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        assert_eq!(response.status(), StatusCode::GONE);
        assert!(!hub.hub_inbox.has_room_waiter(&room.id));
        assert_eq!(hub.store.list_rooms().unwrap().len(), 1);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn memory_routes_proxy_etag_if_match_sync_header_and_status_codes() {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("flock");
        let bin_dir = home.join("bin");
        std::fs::create_dir_all(&bin_dir).unwrap();
        let mock_bin = bin_dir.join(ModuleId::Memory.binary_filename());
        let py = r##"#!/usr/bin/env python3
import http.server, json, sys, threading

if "--version" in sys.argv:
    print("flock-memory 0.4.0-beta.7")
    sys.exit(0)

token = sys.argv[sys.argv.index("--token") + 1]

class H(http.server.BaseHTTPRequestHandler):
    def _auth(self):
        return self.headers.get("Authorization") == f"Bearer {token}"
    def _reply(self, status, body, headers=None):
        data = json.dumps(body).encode()
        self.send_response(status)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(data)))
        if headers:
            for k, v in headers.items():
                self.send_header(k, v)
        self.end_headers()
        self.wfile.write(data)
    def do_GET(self):
        if not self._auth():
            return self._reply(401, {"status": 401, "error": "unauthorized"})
        if self.path == "/health":
            return self._reply(200, {"ok": True, "module": "memory", "version": "0.4.0-beta.7"})
        if self.path.startswith("/api/v1/sessiongraph/vault"):
            return self._reply(200, {
                "notes": [],
                "total": 0,
                "etag": "tag-v1",
                "indexLines": 1,
                "indexBytes": 10,
                "stalenessDays": 30,
                "stale": False,
                "memoryMd": "# Memory\n",
                "warnings": [],
            }, {"ETag": '"tag-v1"'})
        if self.path.startswith("/api/v1/sessiongraph/context"):
            return self._reply(200, {"context": "hello", "note_ids": [], "tokens": 5, "truncated": False})
        if self.path in [
            "/api/v1/memory/embedding/status",
            "/api/v1/memory/embedding/catalog",
            "/api/v1/memory/refiner/config",
            "/api/v1/memory/refiner/peers",
        ]:
            return self._reply(200, {"proxied": self.path}, {"ETag": '"tag-memory-get"'})
        self._reply(404, {"status": 404, "error": "not found"})
    def do_POST(self):
        if not self._auth():
            return self._reply(401, {"status": 401, "error": "unauthorized"})
        length = int(self.headers.get("Content-Length", "0"))
        body = json.loads(self.rfile.read(length) or b"{}")
        ifmatch = self.headers.get("If-Match")
        if self.path == "/api/v1/sessiongraph/vault":
            if ifmatch == '"stale"':
                return self._reply(412, {"status": 412, "error": "ETag mismatch"})
            return self._reply(200, {"ok": True, "etag": "tag-v2"}, {"ETag": '"tag-v2"'})
        if self.path == "/api/v1/sessiongraph/vault/consolidate":
            return self._reply(200, {"etag": "tag-v3", "dry_run": body.get("dry_run", False)}, {"ETag": '"tag-v3"'})
        if self.path == "/api/v1/sessiongraph/maintenance":
            return self._reply(200, {"ok": True, "status": "ok", "details": "ok", "warnings": [], "action": body["action"]})
        if self.path in [
            "/api/v1/memory/embedding/download",
            "/api/v1/memory/embedding/backfill",
            "/api/v1/memory/refiner/test",
            "/api/v1/memory/refiner/summarize",
        ]:
            return self._reply(200, {"proxied": self.path})
        self._reply(404, {"status": 404, "error": "not found"})
    def do_PUT(self):
        if not self._auth():
            return self._reply(401, {"status": 401, "error": "unauthorized"})
        length = int(self.headers.get("Content-Length", "0"))
        self.rfile.read(length)
        if self.path in [
            "/api/v1/memory/embedding/config",
            "/api/v1/memory/refiner/config",
        ]:
            return self._reply(200, {"proxied": self.path}, {"ETag": '"tag-memory-put"'})
        self._reply(404, {"status": 404, "error": "not found"})
    def do_DELETE(self):
        if not self._auth():
            return self._reply(401, {"status": 401, "error": "unauthorized"})
        if self.path.startswith("/api/v1/sessiongraph/vault/"):
            return self._reply(
                200,
                {"deleted": True, "id": "note-1", "etag": "tag-v4"},
                {"ETag": '"tag-v4"', "x-flock-memory-sync": "pending"},
            )
        if self.path == "/api/v1/memory/embedding/models/fixture":
            return self._reply(200, {"proxied": self.path})
        self._reply(404, {"status": 404, "error": "not found"})
    def log_message(self, *a): pass

srv = http.server.HTTPServer(("127.0.0.1", 0), H)
port = srv.server_address[1]
threading.Thread(target=srv.serve_forever, daemon=True).start()
print(json.dumps({"type": "ready", "port": port, "version": "0.4.0-beta.7"}), flush=True)
sys.stdin.read()
srv.shutdown()
"##;
        std::fs::write(&mock_bin, py).unwrap();
        std::fs::set_permissions(&mock_bin, std::fs::Permissions::from_mode(0o755)).unwrap();

        let state = sandbox_state(&home);
        state
            .modules
            .enable_module(&state, ModuleId::Memory)
            .await
            .unwrap();
        let app = memory_v2_router().with_state(Arc::clone(&state));

        // GET vault preserves ETag
        let res = oneshot(
            app.clone(),
            Request::builder()
                .method("GET")
                .uri("/api/v1/sessiongraph/vault?scope=global")
                .body(Body::empty())
                .unwrap(),
        )
        .await;
        assert_eq!(res.status(), StatusCode::OK);
        assert_eq!(res.headers().get(ETAG).unwrap(), "\"tag-v1\"");

        // POST vault with stale If-Match preserves 412
        let res = oneshot(
            app.clone(),
            Request::builder()
                .method("POST")
                .uri("/api/v1/sessiongraph/vault")
                .header(CONTENT_TYPE, "application/json")
                .header(IF_MATCH, "\"stale\"")
                .body(Body::from(
                    r#"{"scope":"global","type":"user","content":"x"}"#,
                ))
                .unwrap(),
        )
        .await;
        assert_eq!(res.status(), StatusCode::PRECONDITION_FAILED);

        // POST vault with valid If-Match preserves 200 and ETag
        let res = oneshot(
            app.clone(),
            Request::builder()
                .method("POST")
                .uri("/api/v1/sessiongraph/vault")
                .header(CONTENT_TYPE, "application/json")
                .header(IF_MATCH, "\"tag-v1\"")
                .body(Body::from(
                    r#"{"scope":"global","type":"user","content":"x"}"#,
                ))
                .unwrap(),
        )
        .await;
        assert_eq!(res.status(), StatusCode::OK);
        assert_eq!(res.headers().get(ETAG).unwrap(), "\"tag-v2\"");

        // DELETE vault preserves ETag and x-flock-memory-sync: pending
        let res = oneshot(
            app.clone(),
            Request::builder()
                .method("DELETE")
                .uri("/api/v1/sessiongraph/vault/note-1?scope=global")
                .body(Body::empty())
                .unwrap(),
        )
        .await;
        assert_eq!(res.status(), StatusCode::OK);
        assert_eq!(res.headers().get(ETAG).unwrap(), "\"tag-v4\"");
        assert_eq!(res.headers().get(SYNC_HEADER).unwrap(), "pending");

        // POST consolidate preserves ETag
        let res = oneshot(
            app.clone(),
            Request::builder()
                .method("POST")
                .uri("/api/v1/sessiongraph/vault/consolidate")
                .header(CONTENT_TYPE, "application/json")
                .body(Body::from(r#"{"dry_run":true}"#))
                .unwrap(),
        )
        .await;
        assert_eq!(res.status(), StatusCode::OK);
        assert_eq!(res.headers().get(ETAG).unwrap(), "\"tag-v3\"");

        // GET context
        let res = oneshot(
            app.clone(),
            Request::builder()
                .method("GET")
                .uri("/api/v1/sessiongraph/context")
                .body(Body::empty())
                .unwrap(),
        )
        .await;
        assert_eq!(res.status(), StatusCode::OK);

        // POST maintenance
        let res = oneshot(
            app.clone(),
            Request::builder()
                .method("POST")
                .uri("/api/v1/sessiongraph/maintenance")
                .header(CONTENT_TYPE, "application/json")
                .body(Body::from(r#"{"action":"quick_check"}"#))
                .unwrap(),
        )
        .await;
        assert_eq!(res.status(), StatusCode::OK);

        // Memory embedding/refiner proxy routes preserve the sidecar body.
        for (method, uri, body) in [
            ("GET", "/api/v1/memory/embedding/status", Body::empty()),
            ("GET", "/api/v1/memory/embedding/catalog", Body::empty()),
            ("PUT", "/api/v1/memory/embedding/config", Body::from("{}")),
            ("POST", "/api/v1/memory/embedding/download", Body::from("{}")),
            ("DELETE", "/api/v1/memory/embedding/models/fixture", Body::empty()),
            ("POST", "/api/v1/memory/embedding/backfill", Body::from("{}")),
            ("GET", "/api/v1/memory/refiner/config", Body::empty()),
            ("GET", "/api/v1/memory/refiner/peers", Body::empty()),
            ("PUT", "/api/v1/memory/refiner/config", Body::from("{}")),
            ("POST", "/api/v1/memory/refiner/test", Body::from("{}")),
            ("POST", "/api/v1/memory/refiner/summarize", Body::from("{}")),
        ] {
            let res = oneshot(
                app.clone(),
                Request::builder()
                    .method(method)
                    .uri(uri)
                    .header(CONTENT_TYPE, "application/json")
                    .body(body)
                    .unwrap(),
            )
            .await;
            assert_eq!(res.status(), StatusCode::OK, "{method} {uri}");
            let bytes = to_bytes(res.into_body(), 4096).await.unwrap();
            let payload: Value = serde_json::from_slice(&bytes).unwrap();
            assert_eq!(payload["proxied"], uri);
        }

        state.modules.shutdown_all(&state).await;
    }
}
