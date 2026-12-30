//! Hub endpoints retain the existing HTTP contract and share the dispatch worker's inbox.
use super::process::Client;
use crate::error::HubHttpError;
use axum::{
    Json, Router,
    extract::{Query, State},
    routing::{get, post},
};
use flock_core::{ChatMessage, FlockError, PeerProfile, Result, SessionRef, antigravity::*};
use flock_plugin::Op;
use serde::{Serialize, de::DeserializeOwned};
use serde_json::Value;
use std::sync::Arc;

#[derive(Default)]
pub struct AntigravityRuntimeAdapter(pub(super) Option<Arc<Client>>);

impl AntigravityRuntimeAdapter {
    async fn call<T: DeserializeOwned>(&self, method: &str, args: impl Serialize) -> Result<T> {
        let client = self.0.as_ref().ok_or_else(|| FlockError::ModuleRequired {
            module: "@flock-hub/adapter-antigravity".into(),
            message: "Antigravity adapter unavailable".into(),
            install_hint: "flock adapters install antigravity".into(),
        })?;
        client
            .call(Op::Extension(method.into(), serde_json::to_value(args)?))
            .await
    }

    pub fn inbox(&self) -> &Self {
        self
    }
    pub async fn wait_inbox(&self, id: &str, timeout: u64) -> Result<WaitInboxResponse> {
        self.call("wait", (id, timeout)).await
    }
    pub async fn has_waiter(&self, id: &str) -> bool {
        self.call("has_waiter", id).await.unwrap_or(false)
    }
    pub async fn pending_count(&self, id: &str) -> usize {
        self.call("pending_count", id).await.unwrap_or_default()
    }
    pub async fn push_messages(&self, id: &str, messages: Vec<ChatMessage>) {
        if let Err(err) = self.call::<()>("push", (id, messages)).await {
            tracing::warn!(%err, "unable to stage Antigravity inbox messages");
        }
    }
    pub async fn remove_messages_by_id(&self, id: Option<&str>, ids: &[String]) {
        let _ = self.call::<()>("remove", (id, ids)).await;
    }
    pub async fn has_busy_sessions(&self, peer: &str) -> bool {
        self.call("busy", peer).await.unwrap_or(false)
    }
    pub async fn reconcile_busy_sessions(&self, peer: &PeerProfile) -> Vec<SessionRef> {
        self.call("reconcile", peer).await.unwrap_or_default()
    }
    pub(crate) async fn gui_live(&self) -> bool {
        self.call("gui_live", ()).await.unwrap_or(false)
    }
    pub(crate) async fn latest(&self) -> Option<String> {
        self.call("latest", ()).await.unwrap_or_default()
    }
}

type Adapter = Arc<AntigravityRuntimeAdapter>;
type Response = std::result::Result<Json<Value>, HubHttpError>;

pub(crate) fn router(adapter: Adapter) -> Router {
    Router::new()
        .route("/register-env", post(register))
        .route("/hook", post(hook))
        .route("/wait-inbox", get(wait))
        .route("/sidecar/next-command", get(poll))
        .route("/sidecar/result", post(result))
        .with_state(adapter)
}

async fn register(
    State(a): State<Adapter>,
    Json(req): Json<RegisterAntigravityEnvRequest>,
) -> Response {
    Ok(Json(a.call("register", req).await?))
}
async fn hook(State(a): State<Adapter>, Json(req): Json<AntigravityHookRequest>) -> Response {
    Ok(Json(a.call("hook", req).await?))
}
async fn wait(State(a): State<Adapter>, Query(q): Query<WaitInboxQuery>) -> Response {
    Ok(Json(
        a.call("wait", (q.session, q.timeout_secs.clamp(1, 3600)))
            .await?,
    ))
}
async fn poll(State(a): State<Adapter>, Query(q): Query<SidecarNextCommandQuery>) -> Response {
    Ok(Json(
        a.call("poll", (q.timeout_secs.clamp(1, 300), q.agentapi_available))
            .await?,
    ))
}
async fn result(
    State(a): State<Adapter>,
    Json(req): Json<SidecarCommandResultRequest>,
) -> Response {
    Ok(Json(a.call("result", req).await?))
}
