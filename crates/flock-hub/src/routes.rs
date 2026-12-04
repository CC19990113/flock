use crate::cli_runner::sessiongraph_source_for_harness;
use crate::error::HubHttpError;
use crate::queue::validate_and_enqueue;
use crate::state::HubState;
use axum::{
    extract::{Path, Query, State},
    Json,
};
use flock_core::{
    now_unix_secs, ApplyResult, DeliveryRecord, DeliveryStatus, DoctorReport, FlockError,
    HarnessActionRequest, HarnessDetection, HealthResponse, MessageSearchHit,
    MessageWorkRecordResponse, PeerProfile, PeerStatusSummary, RegisterAntigravityEnvRequest,
    Room, RoomDeletedPayload, RunState, SendMessageRequest, SendMessageResponse, SessionFilter,
    SessionGraphSetupResponse, SessionGraphSourceDiscovery, SessionGraphSyncRequest, SessionRef,
    StatusResponse, UpdateRoomRequest, WaitInboxResponse, WorkRecordStep, WorkStepKind, WsUiEvent,
};
use flock_sessiongraph::{
    IndexRequest, SessionGraphError, SessionGraphQuery, WorkRecordRequest,
    WorkStepKind as SgWorkStepKind,
};
use serde::Deserialize;
use serde_json::{json, Value};
use std::sync::atomic::Ordering;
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

#[derive(Debug, Deserialize)]
pub struct PeerSessionsQuery {
    #[serde(default)]
    pub workspace_path: Option<String>,
    #[serde(default)]
    pub query: Option<String>,
    #[serde(default)]
    pub run_state: Option<RunState>,
    #[serde(default)]
    pub limit: Option<usize>,
    #[serde(default)]
    pub offset: Option<usize>,
}

pub async fn list_peer_sessions(
    Path(id): Path<String>,
    Query(q): Query<PeerSessionsQuery>,
    State(state): State<Arc<HubState>>,
) -> ApiResult<Value> {
    let filter = SessionFilter {
        workspace_path: q.workspace_path,
        query: q.query,
        run_state: q.run_state,
        limit: Some(q.limit.unwrap_or(25).clamp(1, 200)),
        offset: q.offset,
    };
    let sessions = state.list_sessions_filtered_for_peer(&id, &filter).await?;
    Ok(Json(json!({
        "peer_id": id,
        "sessions": sessions,
    })))
}

pub async fn list_rooms(State(state): State<Arc<HubState>>) -> ApiResult<Vec<Room>> {
    let rooms = state.store.list_rooms()?;
    Ok(Json(rooms))
}

pub async fn update_room(
    Path(id): Path<String>,
    State(state): State<Arc<HubState>>,
    Json(req): Json<UpdateRoomRequest>,
) -> ApiResult<Room> {
    let room = state
        .store
        .update_room(&id, req.title.as_deref(), req.archived)?
        .ok_or_else(|| FlockError::NotFound(format!("unknown room '{id}'")))?;
    state.broadcast_ui(WsUiEvent::RoomUpdated(room.clone()));
    Ok(Json(room))
}

pub async fn delete_room(
    Path(id): Path<String>,
    State(state): State<Arc<HubState>>,
) -> ApiResult<Value> {
    let deleted = state.store.delete_room(&id)?;
    if !deleted {
        return Err(FlockError::NotFound(format!("unknown room '{id}'")).into());
    }
    state.broadcast_ui(WsUiEvent::RoomDeleted(RoomDeletedPayload { id: id.clone() }));
    Ok(Json(json!({ "deleted": true, "id": id })))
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

pub async fn get_message_work_record(
    Path((room_id, message_id)): Path<(String, String)>,
    State(state): State<Arc<HubState>>,
) -> ApiResult<MessageWorkRecordResponse> {
    let msg = state
        .store
        .get_message(&message_id)?
        .filter(|m| m.room_id == room_id)
        .ok_or_else(|| {
            FlockError::NotFound(format!(
                "unknown message '{message_id}' in room '{room_id}'"
            ))
        })?;

    let Some(session_id) = msg
        .from_session
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
    else {
        return Ok(Json(MessageWorkRecordResponse {
            available: false,
            source: None,
            session_id: None,
            turn: None,
            steps: Vec::new(),
            note: Some("Message has no attached source session_id".to_string()),
        }));
    };

    if msg.from_peer == "human" {
        return Ok(Json(MessageWorkRecordResponse {
            available: false,
            source: None,
            session_id: Some(session_id),
            turn: None,
            steps: Vec::new(),
            note: Some("Human messages have no model work record".to_string()),
        }));
    }

    let source = if let Some(peer) = state.store.get_peer(&msg.from_peer)? {
        sessiongraph_source_for_harness(peer.harness_kind).map(str::to_string)
    } else {
        match msg.from_peer.as_str() {
            "dsh" | "antigravity" | "claude" | "codex" => Some(msg.from_peer.clone()),
            _ => None,
        }
    };

    let sg = Arc::clone(&state.sessiongraph);
    let req = WorkRecordRequest {
        source,
        session_id,
        target_time_ms: Some(msg.created_at),
        message_content: Some(msg.content),
        max_steps: Some(100),
    };

    let res = tokio::task::spawn_blocking(move || sg.read_work_record(&req))
        .await
        .map_err(|e| FlockError::Internal(format!("work record task join error: {e}")))?;

    let steps = res
        .steps
        .into_iter()
        .map(|s| WorkRecordStep {
            seq: s.seq,
            time: s.time,
            kind: match s.kind {
                SgWorkStepKind::Thinking => WorkStepKind::Thinking,
                SgWorkStepKind::ToolCall => WorkStepKind::ToolCall,
                SgWorkStepKind::ToolResult => WorkStepKind::ToolResult,
                SgWorkStepKind::Text => WorkStepKind::Text,
            },
            text: s.text,
            call_id: s.call_id,
            tool_name: s.tool_name,
            tool_input: s.tool_input,
            tool_output: s.tool_output,
            is_error: s.is_error,
        })
        .collect();

    Ok(Json(MessageWorkRecordResponse {
        available: res.available,
        source: res.source,
        session_id: res.session_id,
        turn: res.turn,
        steps,
        note: res.note,
    }))
}

pub async fn post_message(
    State(state): State<Arc<HubState>>,
    Json(req): Json<SendMessageRequest>,
) -> ApiResult<SendMessageResponse> {
    let resp = validate_and_enqueue(&state, req).await?;
    Ok(Json(resp))
}

#[derive(Debug, Deserialize)]
pub struct MessageSearchQuery {
    #[serde(default)]
    pub q: String,
    #[serde(default)]
    pub room_id: Option<String>,
    #[serde(default)]
    pub limit: Option<usize>,
}

pub async fn search_messages(
    Query(query): Query<MessageSearchQuery>,
    State(state): State<Arc<HubState>>,
) -> ApiResult<Vec<MessageSearchHit>> {
    let limit = query.limit.unwrap_or(50).clamp(1, 200);
    let hits = state
        .store
        .search_messages(&query.q, query.room_id.as_deref(), limit)?;
    Ok(Json(hits))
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

pub async fn retry_delivery(
    Path(id): Path<String>,
    State(state): State<Arc<HubState>>,
) -> ApiResult<DeliveryRecord> {
    let updated = state
        .store
        .retry_delivery(&id)?
        .ok_or_else(|| FlockError::NotFound(format!("unknown delivery '{id}'")))?;
    state.broadcast_ui(WsUiEvent::DeliveryUpdated(updated.clone()));
    state.queue_notify.notify_one();
    Ok(Json(updated))
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionGraphQueryPayload {
    pub operation: Option<String>,
    pub query: Option<String>,
    #[serde(alias = "session_id")]
    pub session_id: Option<String>,
    pub seq: Option<i64>,
    pub limit: Option<usize>,
    pub offset: Option<usize>,
    #[serde(alias = "window_before")]
    pub window_before: Option<usize>,
    #[serde(alias = "window_after")]
    pub window_after: Option<usize>,
    pub depth: Option<usize>,
    pub workspace: Option<String>,
    pub source: Option<String>,
    #[serde(alias = "after")]
    pub since: Option<i64>,
    #[serde(alias = "before")]
    pub until: Option<i64>,
    pub kinds: Option<Vec<String>>,
    #[serde(alias = "dedupe_by_session")]
    pub dedupe_by_session: Option<bool>,
    #[serde(alias = "max_snippet_chars")]
    pub max_snippet_chars: Option<usize>,
    pub force: Option<bool>,
}

impl From<SessionGraphQueryPayload> for SessionGraphQuery {
    fn from(p: SessionGraphQueryPayload) -> Self {
        Self {
            operation: p.operation,
            query: p.query,
            session_id: p.session_id,
            seq: p.seq,
            limit: p.limit,
            offset: p.offset,
            window_before: p.window_before,
            window_after: p.window_after,
            depth: p.depth,
            workspace: p.workspace,
            source: p.source,
            since: p.since,
            until: p.until,
            kinds: p.kinds,
            dedupe_by_session: p.dedupe_by_session,
            max_snippet_chars: p.max_snippet_chars,
            force: p.force,
        }
    }
}

fn map_sg_error(err: SessionGraphError) -> HubHttpError {
    match err {
        SessionGraphError::InvalidRequest(msg) => FlockError::InvalidRequest(msg).into(),
        SessionGraphError::NotFound(msg) => FlockError::NotFound(msg).into(),
        SessionGraphError::Corrupt(msg) => FlockError::Storage(msg).into(),
        SessionGraphError::Io(msg) => FlockError::Internal(msg).into(),
    }
}

pub async fn sessiongraph_query(
    State(state): State<Arc<HubState>>,
    Json(req): Json<SessionGraphQueryPayload>,
) -> ApiResult<Value> {
    let sg = Arc::clone(&state.sessiongraph);
    let query: SessionGraphQuery = req.into();
    let is_index_without_source = query
        .operation
        .as_deref()
        .map(str::trim)
        == Some("index")
        && query
            .source
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .is_none();

    if is_index_without_source {
        let cfg = state.load_sessiongraph_user_config();
        if cfg.initialized && !cfg.enabled_sources.is_empty() {
            let res = tokio::task::spawn_blocking(move || -> std::result::Result<Value, SessionGraphError> {
                let report = sg.index(IndexRequest {
                    force: query.force.unwrap_or(false),
                    workspace_filter: query.workspace,
                    session_filter: query.session_id,
                    sources: Some(cfg.enabled_sources),
                })?;
                let mut val = serde_json::to_value(&report)
                    .map_err(|e| SessionGraphError::Io(format!("serialize index report: {e}")))?;
                if let Some(obj) = val.as_object_mut() {
                    obj.insert("operation".to_owned(), Value::String("index".to_owned()));
                }
                Ok(val)
            })
            .await
            .map_err(|e| FlockError::Internal(format!("sessiongraph task join error: {e}")))?
            .map_err(map_sg_error)?;
            return Ok(Json(res));
        }
    }

    let res = tokio::task::spawn_blocking(move || sg.query(query))
        .await
        .map_err(|e| FlockError::Internal(format!("sessiongraph task join error: {e}")))?
        .map_err(map_sg_error)?;
    Ok(Json(res))
}

pub async fn sessiongraph_status(State(state): State<Arc<HubState>>) -> ApiResult<Value> {
    let sg = Arc::clone(&state.sessiongraph);
    let res = tokio::task::spawn_blocking(move || {
        sg.query(SessionGraphQuery {
            operation: Some("status".to_string()),
            ..Default::default()
        })
    })
    .await
    .map_err(|e| FlockError::Internal(format!("sessiongraph task join error: {e}")))?
    .map_err(map_sg_error)?;
    Ok(Json(res))
}

pub async fn sessiongraph_setup(
    State(state): State<Arc<HubState>>,
) -> ApiResult<SessionGraphSetupResponse> {
    let cfg = state.load_sessiongraph_user_config();
    let syncing = state.sg_syncing.load(Ordering::SeqCst);
    let progress = state.sg_sync_state.read().await.clone();
    Ok(Json(SessionGraphSetupResponse {
        initialized: cfg.initialized,
        enabled_sources: cfg.enabled_sources,
        updated_at: cfg.updated_at,
        syncing,
        progress,
    }))
}

pub async fn sessiongraph_discover(State(state): State<Arc<HubState>>) -> ApiResult<Value> {
    let sg = Arc::clone(&state.sessiongraph);
    let discovered = tokio::task::spawn_blocking(move || sg.discover())
        .await
        .map_err(|e| FlockError::Internal(format!("sessiongraph discover task failed: {e}")))?;
    let sources: Vec<SessionGraphSourceDiscovery> = discovered
        .into_iter()
        .map(|d| SessionGraphSourceDiscovery {
            source: d.source,
            display_name: d.display_name,
            root_path: d.root_path,
            available: d.available,
            session_count: d.session_count,
            total_bytes: d.total_bytes,
            workspaces_sample: d.workspaces_sample,
        })
        .collect();
    Ok(Json(json!({ "sources": sources })))
}

pub async fn sessiongraph_sync(
    State(state): State<Arc<HubState>>,
    Json(req): Json<SessionGraphSyncRequest>,
) -> ApiResult<Value> {
    let run_id = state.start_sessiongraph_sync(req)?;
    Ok(Json(json!({
        "run_id": run_id,
        "started": true,
    })))
}

pub async fn sessiongraph_sync_status(State(state): State<Arc<HubState>>) -> ApiResult<Value> {
    let syncing = state.sg_syncing.load(Ordering::SeqCst);
    let progress = state.sg_sync_state.read().await.clone();
    Ok(Json(json!({
        "syncing": syncing,
        "progress": progress,
    })))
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
