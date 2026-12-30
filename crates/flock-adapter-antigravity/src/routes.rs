//! Adapter-scoped HTTP routes and wire types for Antigravity.
//!
//! Mounted by `flock-hub` in a single line:
//! ```text
//! .nest("/api/v1/adapters/antigravity", flock_adapter_antigravity::routes::router(adapter))
//! ```
//!
//! Routes served:
//! - `POST /register-env`
//! - `GET /wait-inbox`
//! - `POST /hook`
//! - `GET /sidecar/next-command`
//! - `POST /sidecar/result`

use crate::runtime::AntigravityRuntimeAdapter;
use axum::extract::{Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use flock_core::FlockError;
use serde_json::{Value, json};
use std::sync::Arc;
pub use flock_core::antigravity::*;

struct RouteError(FlockError);

impl From<FlockError> for RouteError {
    fn from(err: FlockError) -> Self {
        Self(err)
    }
}

impl IntoResponse for RouteError {
    fn into_response(self) -> Response {
        let status = match &self.0 {
            FlockError::InvalidRequest(_) => StatusCode::BAD_REQUEST,
            FlockError::NotFound(_) => StatusCode::NOT_FOUND,
            FlockError::PermissionDenied(_) => StatusCode::FORBIDDEN,
            _ => StatusCode::INTERNAL_SERVER_ERROR,
        };
        (status, Json(json!({ "error": self.0.to_string() }))).into_response()
    }
}

/// Builds the axum [`Router`] serving Antigravity adapter endpoints:
/// - `POST /register-env`
/// - `GET /wait-inbox`
/// - `POST /hook`
/// - `GET /sidecar/next-command`
/// - `POST /sidecar/result`
pub fn router(adapter: Arc<AntigravityRuntimeAdapter>) -> Router {
    Router::new()
        .route("/register-env", post(handle_register_env))
        .route("/wait-inbox", get(handle_wait_inbox))
        .route("/hook", post(handle_hook))
        .route("/sidecar/next-command", get(handle_sidecar_next_command))
        .route("/sidecar/result", post(handle_sidecar_result))
        .with_state(adapter)
}

async fn handle_sidecar_next_command(
    Query(query): Query<SidecarNextCommandQuery>,
    State(adapter): State<Arc<AntigravityRuntimeAdapter>>,
) -> Json<SidecarNextCommandResponse> {
    let resp = adapter
        .poll_sidecar_command(query.timeout_secs.clamp(1, 300), query.agentapi_available)
        .await;
    Json(resp)
}

async fn handle_sidecar_result(
    State(adapter): State<Arc<AntigravityRuntimeAdapter>>,
    Json(req): Json<SidecarCommandResultRequest>,
) -> Json<Value> {
    let matched = adapter.report_sidecar_result(req).await;
    Json(json!({
        "ok": true,
        "matched": matched,
    }))
}

async fn handle_register_env(
    State(adapter): State<Arc<AntigravityRuntimeAdapter>>,
    Json(req): Json<RegisterAntigravityEnvRequest>,
) -> std::result::Result<Json<Value>, RouteError> {
    let conv_id = req.conversation_id.clone();
    adapter.register_env(req).await?;
    Ok(Json(json!({
        "ok": true,
        "conversation_id": conv_id,
    })))
}

async fn handle_wait_inbox(
    Query(query): Query<WaitInboxQuery>,
    State(adapter): State<Arc<AntigravityRuntimeAdapter>>,
) -> std::result::Result<Json<WaitInboxResponse>, RouteError> {
    let resp = adapter
        .wait_inbox(&query.session, query.timeout_secs.clamp(1, 3600))
        .await?;
    Ok(Json(resp))
}

async fn handle_hook(
    State(adapter): State<Arc<AntigravityRuntimeAdapter>>,
    Json(req): Json<AntigravityHookRequest>,
) -> std::result::Result<Json<AntigravityHookResponse>, RouteError> {
    let event = if !req.event.trim().is_empty() {
        req.event.as_str()
    } else {
        req.payload.hook_event_name.as_deref().unwrap_or("")
    };
    let resp = adapter.handle_hook(event, &req.payload, req.ls_env).await?;
    Ok(Json(resp))
}
