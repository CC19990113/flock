//! Loopback HTTP sidecar runtime for `flock-memory serve`.
//!
//! Security & lifecycle contract:
//! - Binds strictly to `127.0.0.1:<port>` (never `0.0.0.0`).
//! - Rejects empty/whitespace-only bearer tokens.
//! - Authenticates every HTTP request (including `GET /health`) with
//!   `Authorization: Bearer <token>` using constant-time comparison.
//! - Immediately emits one JSON readiness line to stdout and flushes:
//!   `{"type":"ready","port":<bound_port>,"version":"0.4.0-beta.7"}`
//! - Shuts down cleanly when stdin reaches EOF or on SIGTERM / SIGINT.

use crate::vault::{MemoryState, memory_v2_router};
use crate::{MODULE_NAME, MODULE_VERSION};
use axum::{
    Json, Router,
    body::Body,
    extract::{Request, State},
    http::{StatusCode, header::AUTHORIZATION},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::get,
};
use serde_json::json;
use std::io::{self, Write};
use std::net::{Ipv4Addr, SocketAddr};
use std::path::PathBuf;
use std::sync::Arc;
use tokio::net::TcpListener;

/// Configuration for running the loopback HTTP sidecar.
#[derive(Debug, Clone)]
pub struct ServeConfig {
    pub port: u16,
    pub token: String,
    pub flock_home: PathBuf,
    pub memory_dir: PathBuf,
    pub sessiongraph_db: Option<PathBuf>,
}

#[derive(Clone)]
struct AuthState {
    expected_token: Arc<str>,
    managed: bool,
}

tokio::task_local! {
    // Only a bearer-authenticated Hub request can supply a short-lived
    // callback. It must never be shared with another request or a worker.
    pub(crate) static REFINER_CALLBACK: Option<axum::http::HeaderValue>;
}

/// Constant-time byte-slice comparison using BLAKE3 digests plus length check.
pub fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    let ha = blake3::hash(a);
    let hb = blake3::hash(b);
    let mut diff = 0u8;
    for (x, y) in ha.as_bytes().iter().zip(hb.as_bytes().iter()) {
        diff |= x ^ y;
    }
    diff == 0 && a.len() == b.len()
}

fn unauthorized() -> Response {
    (
        StatusCode::UNAUTHORIZED,
        Json(json!({"status": 401, "error": "unauthorized"})),
    )
        .into_response()
}

async fn require_bearer_auth(
    State(auth): State<AuthState>,
    req: Request<Body>,
    next: Next,
) -> Response {
    let Some(header_value) = req.headers().get(AUTHORIZATION) else {
        return unauthorized();
    };
    let Ok(header_str) = header_value.to_str() else {
        return unauthorized();
    };
    let Some(provided) = header_str.strip_prefix("Bearer ") else {
        return unauthorized();
    };
    if provided.is_empty() || !constant_time_eq(provided.as_bytes(), auth.expected_token.as_bytes())
    {
        return unauthorized();
    }
    if auth.managed {
        let callback = req.headers().get("x-flock-refiner-callback").cloned();
        return REFINER_CALLBACK.scope(callback, next.run(req)).await;
    }
    next.run(req).await
}

async fn health() -> impl IntoResponse {
    Json(json!({
        "ok": true,
        "module": MODULE_NAME,
        "version": MODULE_VERSION,
    }))
}

/// Build the authenticated Axum router exposing `/health` and all Memory v2 routes.
pub fn build_app(state: Arc<MemoryState>, token: impl Into<String>) -> Router {
    let auth = AuthState {
        expected_token: Arc::<str>::from(token.into()),
        managed: std::env::var("FLOCK_MEMORY_MANAGED").as_deref() == Ok("1"),
    };
    let v2 = memory_v2_router().with_state(state);
    Router::new()
        .route("/health", get(health))
        .merge(v2)
        .layer(middleware::from_fn_with_state(auth, require_bearer_auth))
}

// Tokio stdin runs a blocking read that runtime shutdown cannot cancel.
// A detached OS thread may stay blocked until process exit after SIGTERM.
fn watch_stdin() -> Result<tokio::sync::oneshot::Receiver<()>, String> {
    let (tx, rx) = tokio::sync::oneshot::channel();
    std::thread::Builder::new()
        .name("flock-memory-stdin".into())
        .spawn(move || {
            let _ = io::copy(&mut io::stdin().lock(), &mut io::sink());
            let _ = tx.send(());
        })
        .map_err(|e| format!("failed to watch stdin: {e}"))?;
    Ok(rx)
}

// Register before announcing readiness, including for an immediate SIGTERM.
#[cfg(unix)]
fn shutdown_signal() -> io::Result<impl Future<Output = ()>> {
    use tokio::signal::unix::{SignalKind, signal};
    let mut terminate = signal(SignalKind::terminate())?;
    let mut interrupt = signal(SignalKind::interrupt())?;
    Ok(async move {
        tokio::select! {
            _ = terminate.recv() => {}
            _ = interrupt.recv() => {}
        }
    })
}

#[cfg(not(unix))]
fn shutdown_signal() -> io::Result<impl Future<Output = ()>> {
    Ok(async {
        let _ = tokio::signal::ctrl_c().await;
    })
}

/// Format the single-line stdout readiness event.
pub fn ready_line(port: u16) -> String {
    json!({
        "type": "ready",
        "port": port,
        "version": MODULE_VERSION,
    })
    .to_string()
}

/// Start the sidecar server, emit the readiness line to stdout, and serve until
/// stdin closes (EOF) or SIGTERM/SIGINT arrives.
pub async fn serve(cfg: ServeConfig) -> Result<(), String> {
    if cfg.token.trim().is_empty() {
        return Err("refusing to start sidecar with empty bearer token".to_owned());
    }

    let addr = SocketAddr::from((Ipv4Addr::LOCALHOST, cfg.port));
    let listener = TcpListener::bind(addr)
        .await
        .map_err(|err| format!("failed to bind {addr}: {err}"))?;
    let bound_port = listener
        .local_addr()
        .map_err(|err| format!("failed to read bound address: {err}"))?
        .port();

    let state = Arc::new(MemoryState {
        backfill: Default::default(),
        model_manager: crate::embed::ModelManager::new(&cfg.flock_home),
        home: cfg.flock_home,
        memory_dir: cfg.memory_dir,
        sessiongraph_db: cfg.sessiongraph_db,
    });
    let store = crate::vault::VaultStore::from_state(&state);
    let app = build_app(state.clone(), cfg.token);

    let signal = shutdown_signal().map_err(|err| format!("failed to watch signals: {err}"))?;
    let eof = watch_stdin()?;
    let line = ready_line(bound_port);
    let mut stdout = io::stdout().lock();
    writeln!(stdout, "{line}").map_err(|err| format!("failed to write ready line: {err}"))?;
    stdout
        .flush()
        .map_err(|err| format!("failed to flush ready line: {err}"))?;
    drop(stdout);

    let capture = tokio::spawn(auto_capture_worker(store.clone()));
    let worker = tokio::spawn(crate::semantic::worker(state));
    let result = axum::serve(listener, app)
        .with_graceful_shutdown(async {
            tokio::select! {
                _ = eof => {}
                _ = signal => {}
            }
        })
        .await
        .map_err(|err| format!("sidecar server error: {err}"));
    capture.abort();
    worker.abort();
    result
}

async fn auto_capture_worker(store: crate::vault::VaultStore) {
    loop {
        let vault = store.clone();
        match tokio::task::spawn_blocking(move || vault.run_auto_capture_once()).await {
            Ok(Ok(_)) => {}
            Ok(Err(err)) => tracing::warn!(error = %err, "memory draft capture failed"),
            Err(err) => tracing::warn!(error = %err, "memory draft worker failed"),
        }
        // Delay after completion so slow disks cannot queue overlapping scans.
        tokio::time::sleep(std::time::Duration::from_secs(60)).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{body::to_bytes, http::Request};
    use serde_json::Value;
    use std::convert::Infallible;
    use tempfile::tempdir;

    async fn oneshot<S>(mut app: S, req: Request<Body>) -> Response
    where
        S: axum::ServiceExt<Request<Body>, Response = Response, Error = Infallible>,
    {
        std::future::poll_fn(|cx| app.poll_ready(cx)).await.unwrap();
        app.call(req).await.unwrap()
    }

    #[test]
    fn constant_time_compare_checks_content_and_length() {
        assert!(constant_time_eq(b"test-token", b"test-token"));
        assert!(!constant_time_eq(b"test-token", b"test-tokeN"));
        assert!(!constant_time_eq(b"test-token", b"test-token-2"));
        assert!(!constant_time_eq(b"", b"x"));
    }

    #[tokio::test]
    async fn auth_middleware_protects_health_and_all_vault_routes() {
        let dir = tempdir().unwrap();
        let state = Arc::new(MemoryState {
            home: dir.path().to_path_buf(),
            memory_dir: dir.path().join("memory"),
            sessiongraph_db: Some(dir.path().join("sessiongraph.db")),
            backfill: Default::default(),
            model_manager: crate::embed::ModelManager::new(dir.path()),
        });
        let app = build_app(state, "loopback-test-bearer");

        // Missing Authorization header -> 401
        let res = oneshot(
            app.clone(),
            Request::builder()
                .method("GET")
                .uri("/health")
                .body(Body::empty())
                .unwrap(),
        )
        .await;
        assert_eq!(res.status(), StatusCode::UNAUTHORIZED);

        // Wrong token -> 401 on vault route
        let res = oneshot(
            app.clone(),
            Request::builder()
                .method("GET")
                .uri("/api/v1/sessiongraph/vault")
                .header(AUTHORIZATION, "Bearer wrong-bearer")
                .body(Body::empty())
                .unwrap(),
        )
        .await;
        assert_eq!(res.status(), StatusCode::UNAUTHORIZED);

        // Non-Bearer scheme -> 401
        let res = oneshot(
            app.clone(),
            Request::builder()
                .method("GET")
                .uri("/health")
                .header(AUTHORIZATION, "Basic loopback-test-bearer")
                .body(Body::empty())
                .unwrap(),
        )
        .await;
        assert_eq!(res.status(), StatusCode::UNAUTHORIZED);

        // Correct token -> 200 on /health
        let res = oneshot(
            app,
            Request::builder()
                .method("GET")
                .uri("/health")
                .header(AUTHORIZATION, "Bearer loopback-test-bearer")
                .body(Body::empty())
                .unwrap(),
        )
        .await;
        assert_eq!(res.status(), StatusCode::OK);
        let body: Value =
            serde_json::from_slice(&to_bytes(res.into_body(), 4096).await.unwrap()).unwrap();
        assert_eq!(
            body,
            json!({"ok": true, "module": "memory", "version": MODULE_VERSION})
        );
    }

    #[tokio::test]
    async fn serve_rejects_empty_token() {
        let dir = tempdir().unwrap();
        let err = serve(ServeConfig {
            port: 0,
            token: "   ".to_owned(),
            flock_home: dir.path().to_path_buf(),
            memory_dir: dir.path().join("memory"),
            sessiongraph_db: Some(dir.path().join("sessiongraph.db")),
        })
        .await
        .unwrap_err();
        assert!(err.contains("empty bearer token"));
    }
}
