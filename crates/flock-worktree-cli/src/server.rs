use crate::merge::merge_with_strategy;
use anyhow::{Result, bail};
use axum::extract::{Request, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use flock_worktree::{
    CreateWorktreeRequest, WorktreeError,
    git::{self, CheckoutGuard},
};
use serde::{Deserialize, Serialize};
use std::io::{Read, Write};
use std::path::PathBuf;
use std::sync::Arc;
use tokio::net::TcpListener;
use tokio::sync::watch;

pub const MODULE_VERSION: &str = env!("CARGO_PKG_VERSION");

#[derive(Clone)]
struct AppState {
    token: Arc<String>,
}

#[derive(Debug, Serialize)]
struct ReadyEvent<'a> {
    #[serde(rename = "type")]
    kind: &'a str,
    port: u16,
    version: &'a str,
}

#[derive(Debug, Serialize)]
struct HealthResponse<'a> {
    ok: bool,
    module: &'a str,
    version: &'a str,
}

#[derive(Debug, Serialize)]
struct ErrorResponse {
    error: String,
    kind: &'static str,
}

#[derive(Debug, Deserialize)]
struct InspectPayload {
    #[serde(default)]
    summary: bool,
    path: PathBuf,
    #[serde(flatten)]
    guard: CheckoutGuard,
    #[serde(default)]
    base_ref: Option<String>,
}

#[derive(Debug, Deserialize)]
struct MergePayload {
    #[serde(flatten)]
    guard: CheckoutGuard,
    path: PathBuf,
    #[serde(default)]
    target_branch: Option<String>,
    #[serde(default)]
    use_default_target: bool,
    #[serde(default)]
    strategy: Option<String>,
}

#[derive(Debug, Deserialize)]
struct RemovePayload {
    path: PathBuf,
    #[serde(flatten)]
    guard: CheckoutGuard,
    #[serde(default)]
    force: bool,
    #[serde(default)]
    keep_branch: bool,
}

pub fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    let mut diff = a.len() ^ b.len();
    let max_len = a.len().max(b.len());
    for i in 0..max_len {
        let ab = a.get(i).copied().unwrap_or(0);
        let bb = b.get(i).copied().unwrap_or(0);
        diff |= usize::from(ab ^ bb);
    }
    diff == 0
}

fn extract_bearer(headers: &HeaderMap) -> Option<&str> {
    let raw = headers.get(header::AUTHORIZATION)?.to_str().ok()?;
    let (scheme, token) = raw.split_once(' ')?;
    if !scheme.eq_ignore_ascii_case("bearer") {
        return None;
    }
    let trimmed = token.trim();
    if trimmed.is_empty() {
        return None;
    }
    Some(trimmed)
}

async fn bearer_auth(State(state): State<AppState>, req: Request, next: Next) -> Response {
    let authorized = extract_bearer(req.headers())
        .is_some_and(|presented| constant_time_eq(presented.as_bytes(), state.token.as_bytes()));
    if !authorized {
        return (
            StatusCode::UNAUTHORIZED,
            Json(ErrorResponse {
                error: "unauthorized".to_string(),
                kind: "unauthorized",
            }),
        )
            .into_response();
    }
    next.run(req).await
}

fn worktree_error_response(err: WorktreeError) -> Response {
    let (status, kind) = match &err {
        WorktreeError::InvalidName(_) => (StatusCode::BAD_REQUEST, "invalid_name"),
        WorktreeError::InvalidPath(_) => (StatusCode::BAD_REQUEST, "invalid_path"),
        WorktreeError::InvalidRef(_) => (StatusCode::BAD_REQUEST, "invalid_ref"),
        WorktreeError::Changed(_) => (StatusCode::CONFLICT, "changed"),
        WorktreeError::Dirty(_) => (StatusCode::BAD_REQUEST, "dirty"),
        WorktreeError::Unmerged(_) => (StatusCode::BAD_REQUEST, "unmerged"),
        WorktreeError::Config(_) => (StatusCode::BAD_REQUEST, "config"),
        WorktreeError::Metadata(_) => (StatusCode::BAD_REQUEST, "metadata"),
        WorktreeError::NotLinked(_) => (StatusCode::NOT_FOUND, "not_linked"),
        WorktreeError::Io(e) if e.kind() == std::io::ErrorKind::NotFound => {
            (StatusCode::NOT_FOUND, "not_found")
        }
        WorktreeError::Git { command, .. }
            if matches!(command.as_str(), "merge" | "check-ref-format" | "rev-parse") =>
        {
            (StatusCode::BAD_REQUEST, "git")
        }
        WorktreeError::Git { .. } => (StatusCode::INTERNAL_SERVER_ERROR, "git"),
        WorktreeError::Cleanup { .. } => (StatusCode::INTERNAL_SERVER_ERROR, "cleanup"),
        WorktreeError::Io(_) => (StatusCode::INTERNAL_SERVER_ERROR, "io"),
    };
    (
        status,
        Json(ErrorResponse {
            error: err.to_string(),
            kind,
        }),
    )
        .into_response()
}

fn internal_error_response(err: anyhow::Error) -> Response {
    (
        StatusCode::INTERNAL_SERVER_ERROR,
        Json(ErrorResponse {
            error: err.to_string(),
            kind: "internal",
        }),
    )
        .into_response()
}

async fn health() -> impl IntoResponse {
    Json(HealthResponse {
        ok: true,
        module: "worktree",
        version: MODULE_VERSION,
    })
}

#[derive(Deserialize)]
struct CreatePayload {
    #[serde(flatten)]
    request: CreateWorktreeRequest,
    managed_id: Option<String>,
}

async fn handle_create(Json(payload): Json<CreatePayload>) -> Response {
    #[derive(Serialize)]
    struct Created {
        #[serde(flatten)]
        info: flock_worktree::WorktreeInfo,
        head_oid: String,
    }
    match tokio::task::spawn_blocking(move || {
        git::create_managed(&payload.request, payload.managed_id)
    })
    .await
    {
        Ok(Ok((info, head_oid))) => Json(Created { info, head_oid }).into_response(),
        Ok(Err(err)) => worktree_error_response(err),
        Err(err) => internal_error_response(err.into()),
    }
}

async fn handle_inspect(Json(payload): Json<InspectPayload>) -> Response {
    match tokio::task::spawn_blocking(move || {
        if payload.guard.expected_repo_root.is_some()
            || payload.guard.expected_branch.is_some()
            || payload.guard.expected_head_oid.is_some()
            || payload.guard.expected_managed_id.is_some()
        {
            git::inspect_registered_mode(
                &payload.path,
                payload.base_ref.as_deref(),
                &payload.guard,
                payload.summary,
            )
        } else {
            flock_worktree::inspect_worktree(&payload.path, payload.base_ref.as_deref())
        }
    })
    .await
    {
        Ok(Ok(info)) => (StatusCode::OK, Json(info)).into_response(),
        Ok(Err(err)) => worktree_error_response(err),
        Err(err) => internal_error_response(err.into()),
    }
}

async fn handle_merge(Json(payload): Json<MergePayload>) -> Response {
    let strategy = payload.strategy.unwrap_or_else(|| "merge".to_string());
    match tokio::task::spawn_blocking(move || {
        merge_with_strategy(
            &payload.path,
            if payload.use_default_target {
                None
            } else {
                Some(payload.target_branch.as_deref().unwrap_or_default())
            },
            &strategy,
            &payload.guard,
        )
    })
    .await
    {
        Ok(Ok(res)) => (StatusCode::OK, Json(res)).into_response(),
        Ok(Err(err)) => worktree_error_response(err),
        Err(err) => internal_error_response(err.into()),
    }
}

async fn handle_remove(Json(payload): Json<RemovePayload>) -> Response {
    match tokio::task::spawn_blocking(move || {
        git::remove_checked(
            &payload.path,
            &payload.guard,
            payload.force,
            payload.keep_branch,
        )
    })
    .await
    {
        Ok(Ok(res)) => (StatusCode::OK, Json(res)).into_response(),
        Ok(Err(err)) => worktree_error_response(err),
        Err(err) => internal_error_response(err.into()),
    }
}

pub fn build_router(token: String) -> Router {
    let state = AppState {
        token: Arc::new(token),
    };
    Router::new()
        .route("/health", get(health))
        .route("/worktrees/create", post(handle_create))
        .route("/worktrees/inspect", post(handle_inspect))
        .route("/worktrees/merge", post(handle_merge))
        .route("/worktrees/remove", post(handle_remove))
        .layer(middleware::from_fn_with_state(state, bearer_auth))
}

fn spawn_stdin_eof_watcher(tx: watch::Sender<bool>) {
    let _ = std::thread::Builder::new()
        .name("flock-worktree-stdin-watch".to_string())
        .spawn(move || {
            let mut stdin = std::io::stdin().lock();
            let mut buf = [0u8; 256];
            loop {
                match stdin.read(&mut buf) {
                    Ok(0) | Err(_) => {
                        let _ = tx.send(true);
                        break;
                    }
                    Ok(_) => continue,
                }
            }
        });
}

async fn wait_for_shutdown(mut stdin_eof: watch::Receiver<bool>) {
    let eof_fut = async {
        while !*stdin_eof.borrow() {
            if stdin_eof.changed().await.is_err() {
                break;
            }
        }
    };

    #[cfg(unix)]
    {
        use tokio::signal::unix::{SignalKind, signal};
        let mut sigterm = signal(SignalKind::terminate()).ok();
        let term_fut = async {
            if let Some(ref mut s) = sigterm {
                s.recv().await;
            } else {
                std::future::pending::<()>().await;
            }
        };
        tokio::select! {
            _ = eof_fut => {},
            _ = tokio::signal::ctrl_c() => {},
            _ = term_fut => {},
        }
    }

    #[cfg(not(unix))]
    {
        tokio::select! {
            _ = eof_fut => {},
            _ = tokio::signal::ctrl_c() => {},
        }
    }
}

pub async fn serve(port: u16, token: String) -> Result<()> {
    let token = token.trim().to_string();
    if token.is_empty() {
        bail!("--token or FLOCK_MODULE_TOKEN must be non-empty");
    }

    let listener = TcpListener::bind(("127.0.0.1", port)).await?;
    let bound_port = listener.local_addr()?.port();
    let app = build_router(token);

    let (tx, rx) = watch::channel(false);
    spawn_stdin_eof_watcher(tx);

    let ready = serde_json::to_string(&ReadyEvent {
        kind: "ready",
        port: bound_port,
        version: MODULE_VERSION,
    })?;
    {
        let mut stdout = std::io::stdout().lock();
        writeln!(stdout, "{ready}")?;
        stdout.flush()?;
    }

    axum::serve(listener, app)
        .with_graceful_shutdown(wait_for_shutdown(rx))
        .await?;
    Ok(())
}
