use crate::error::HubHttpError;
use crate::queue::validate_and_enqueue;
use crate::state::HubState;
use axum::{
    extract::{Path, Query, State},
    Json,
};
use flock_core::{
    now_unix_secs, ApplyResult, DeliveryRecord, DeliveryStatus, DoctorReport, FlockError,
    HarnessActionRequest, HarnessDetection, HealthResponse, PeerProfile, PeerStatusSummary,
    RegisterAntigravityEnvRequest, Room, RunState, SendMessageRequest, SendMessageResponse,
    SessionRef, StatusResponse, WaitInboxResponse, WsUiEvent,
};
use serde::Deserialize;
use serde_json::{json, Value};
use std::sync::Arc;

pub type ApiResult<T> = std::result::Result<Json<T>, HubHttpError>;

pub async fn healthz(State(state): State<Arc<HubState>>) -> ApiResult<HealthResponse> {
    let paused = state.store.is_paused()?;
    Ok(Json(HealthResponse {
        ok: true,
        version: env!("CARGO_PKG_VERSION").to_string(),
        pid: std::process::id(),
        paused,
    }))
}

pub async fn status(State(state): State<Arc<HubState>>) -> ApiResult<StatusResponse> {
    let paused = state.store.is_paused()?;
    let peers = state.build_peer_summaries().await?;
    let peers_online = peers.iter().filter(|p| p.online).count();
    let queued_deliveries = state.store.count_queued_deliveries(None)?;
    Ok(Json(StatusResponse {
        paused,
        uptime_secs: state.started_at.elapsed().as_secs(),
        peers_online,
        queued_deliveries,
        peers,
    }))
}

pub async fn list_peers(State(state): State<Arc<HubState>>) -> ApiResult<Vec<PeerStatusSummary>> {
    let peers = state.build_peer_summaries().await?;
    Ok(Json(peers))
}

pub async fn upsert_peer(
    Path(id): Path<String>,
    State(state): State<Arc<HubState>>,
    Json(mut profile): Json<PeerProfile>,
) -> ApiResult<PeerStatusSummary> {
    profile.id = id.clone();
    state.store.upsert_peer(&profile)?;
    state.broadcast_peer_update(&id).await;
    let summaries = state.build_peer_summaries().await?;
    let summary = summaries
        .into_iter()
        .find(|p| p.profile.id == id)
        .ok_or_else(|| FlockError::NotFound(format!("peer '{id}'")))?;
    Ok(Json(summary))
}

pub async fn delete_peer(
    Path(id): Path<String>,
    State(state): State<Arc<HubState>>,
) -> ApiResult<Value> {
    let deleted = state.store.delete_peer(&id)?;
    if !deleted {
        return Err(FlockError::NotFound(format!("unknown peer '{id}'")).into());
    }
    Ok(Json(json!({ "deleted": true, "id": id })))
}

pub async fn list_peer_sessions(
    Path(id): Path<String>,
    State(state): State<Arc<HubState>>,
) -> ApiResult<Value> {
    let sessions = state.list_sessions_for_peer(&id).await?;
    Ok(Json(json!({
        "peer_id": id,
        "sessions": sessions,
    })))
}

pub async fn list_rooms(State(state): State<Arc<HubState>>) -> ApiResult<Vec<Room>> {
    let rooms = state.store.list_rooms()?;
    Ok(Json(rooms))
}

#[derive(Debug, Deserialize)]
pub struct RoomMessagesQuery {
    #[serde(default)]
    pub limit: Option<usize>,
}

pub async fn get_room_messages(
    Path(id): Path<String>,
    Query(query): Query<RoomMessagesQuery>,
    State(state): State<Arc<HubState>>,
) -> ApiResult<Value> {
    let room = state
        .store
        .get_room(&id)?
        .ok_or_else(|| FlockError::NotFound(format!("unknown room '{id}'")))?;
    let limit = query.limit.unwrap_or(100).clamp(1, 500);
    let messages = state.store.list_room_messages(&id, limit)?;
    Ok(Json(json!({
        "room": room,
        "messages": messages,
    })))
}

pub async fn post_room_message(
    Path(id): Path<String>,
    State(state): State<Arc<HubState>>,
    Json(mut req): Json<SendMessageRequest>,
) -> ApiResult<SendMessageResponse> {
    req.room_id = Some(id);
    let resp = validate_and_enqueue(&state, req).await?;
    Ok(Json(resp))
}

pub async fn post_message(
    State(state): State<Arc<HubState>>,
    Json(req): Json<SendMessageRequest>,
) -> ApiResult<SendMessageResponse> {
    let resp = validate_and_enqueue(&state, req).await?;
    Ok(Json(resp))
}

#[derive(Debug, Deserialize)]
pub struct DeliveriesQuery {
    #[serde(default)]
    pub status: Option<DeliveryStatus>,
    #[serde(default)]
    pub limit: Option<usize>,
}

pub async fn list_deliveries(
    Query(query): Query<DeliveriesQuery>,
    State(state): State<Arc<HubState>>,
) -> ApiResult<Vec<DeliveryRecord>> {
    let limit = query.limit.unwrap_or(200).clamp(1, 1000);
    let deliveries = state.store.list_deliveries(query.status, limit)?;
    Ok(Json(deliveries))
}

pub async fn cancel_delivery(
    Path(id): Path<String>,
    State(state): State<Arc<HubState>>,
) -> ApiResult<DeliveryRecord> {
    let updated = state
        .store
        .cancel_delivery(&id)?
        .ok_or_else(|| FlockError::NotFound(format!("unknown delivery '{id}'")))?;
    state.broadcast_ui(WsUiEvent::DeliveryUpdated(updated.clone()));
    state.queue_notify.notify_one();
    Ok(Json(updated))
}

pub async fn control_pause(State(state): State<Arc<HubState>>) -> ApiResult<Value> {
    state.store.set_paused(true)?;
    state.broadcast_ui(WsUiEvent::PauseChanged(flock_core::PauseChangedPayload {
        paused: true,
    }));
    state.queue_notify.notify_one();
    Ok(Json(json!({ "paused": true })))
}

pub async fn control_resume(State(state): State<Arc<HubState>>) -> ApiResult<Value> {
    state.store.set_paused(false)?;
    state.broadcast_ui(WsUiEvent::PauseChanged(flock_core::PauseChangedPayload {
        paused: false,
    }));
    state.queue_notify.notify_one();
    Ok(Json(json!({ "paused": false })))
}

pub async fn harnesses_detect(
    State(state): State<Arc<HubState>>,
) -> ApiResult<Vec<HarnessDetection>> {
    let list = state.harness_manager.detect()?;
    Ok(Json(list))
}

pub async fn harnesses_apply(
    State(state): State<Arc<HubState>>,
    Json(req): Json<HarnessActionRequest>,
) -> ApiResult<ApplyResult> {
    let res = state.harness_manager.apply(req.target, req.dry_run)?;
    Ok(Json(res))
}

pub async fn harnesses_rollback(
    State(state): State<Arc<HubState>>,
    Json(req): Json<HarnessActionRequest>,
) -> ApiResult<ApplyResult> {
    let res = state.harness_manager.rollback(req.target, req.dry_run)?;
    Ok(Json(res))
}

pub async fn harnesses_doctor(State(state): State<Arc<HubState>>) -> ApiResult<DoctorReport> {
    let report = state.harness_manager.doctor()?;
    Ok(Json(report))
}

pub async fn register_antigravity_env(
    State(state): State<Arc<HubState>>,
    Json(req): Json<RegisterAntigravityEnvRequest>,
) -> ApiResult<Value> {
    if req.conversation_id.trim().is_empty()
        || req.ls_address.trim().is_empty()
        || req.csrf_token.trim().is_empty()
    {
        return Err(FlockError::InvalidRequest(
            "conversation_id, ls_address, and csrf_token are required".to_string(),
        )
        .into());
    }
    let conv_id = req.conversation_id.clone();
    state.agy_registry.register(req).await;

    let session = SessionRef {
        peer_id: "antigravity".to_string(),
        session_id: conv_id.clone(),
        title: None,
        workspace_path: None,
        run_state: RunState::Idle,
        updated_at: now_unix_secs(),
        summary: None,
    };
    state.store.upsert_session(&session)?;
    if let Ok(Some(stored)) = state.store.get_session("antigravity", &conv_id) {
        state.broadcast_ui(WsUiEvent::SessionUpdated(stored));
    }
    state.broadcast_peer_update("antigravity").await;
    state.queue_notify.notify_one();

    Ok(Json(json!({
        "ok": true,
        "conversation_id": conv_id,
    })))
}

#[derive(Debug, Deserialize)]
pub struct WaitInboxQuery {
    pub session: String,
    #[serde(default = "default_wait_timeout")]
    pub timeout_secs: u64,
}

fn default_wait_timeout() -> u64 {
    300
}

pub async fn wait_antigravity_inbox(
    Query(query): Query<WaitInboxQuery>,
    State(state): State<Arc<HubState>>,
) -> ApiResult<WaitInboxResponse> {
    if query.session.trim().is_empty() {
        return Err(FlockError::InvalidRequest("session query parameter is required".to_string()).into());
    }

    // Ensure session exists and is marked Idle while waiting for inbox messages
    let existing = state.store.get_session("antigravity", &query.session)?;
    let should_mark_idle = match &existing {
        None => true,
        Some(s) => s.run_state == RunState::Offline || s.run_state == RunState::Busy,
    };
    if should_mark_idle {
        let sess = SessionRef {
            peer_id: "antigravity".to_string(),
            session_id: query.session.clone(),
            title: existing.as_ref().and_then(|s| s.title.clone()),
            workspace_path: existing.as_ref().and_then(|s| s.workspace_path.clone()),
            run_state: RunState::Idle,
            updated_at: now_unix_secs(),
            summary: existing.and_then(|s| s.summary),
        };
        state.store.upsert_session(&sess)?;
        state.broadcast_ui(WsUiEvent::SessionUpdated(sess));
        state.broadcast_peer_update("antigravity").await;
        state.queue_notify.notify_one();
    }

    let resp = state
        .agy_inbox
        .wait_for_messages(&query.session, query.timeout_secs.clamp(1, 3600))
        .await;
    Ok(Json(resp))
}
