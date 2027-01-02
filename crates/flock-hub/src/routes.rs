use crate::auth::{AuthRole, SessionGraphCapability};
use crate::error::{HubHttpError, SessionGraphFailure};
use crate::goal::CallerIdentity;
use crate::queue::{
    ChannelSendRequest, ChannelSendResponse, HumanIdempotency, validate_and_enqueue_channel,
    validate_and_enqueue_human, validate_and_enqueue_human_channel,
};
use crate::room_policy::{HumanChannelMessageRequest, HumanMessageRequest, resolve_human_channel, resolve_human_targets};
use crate::state::{HubState, SG_LIST_LIMIT, sessiongraph_source_for_harness};
use axum::{
    Json,
    extract::{Extension, Path, Query, State, rejection::JsonRejection},
    http::{HeaderMap, StatusCode},
};
use flock_assets::{
    AdoptMcpRequest, AdoptSkillRequest, AssetMutationResult, CustomAssetSource, ManagedMcpServer,
    ManagedSkill, McpServerView, McpTransport, RollbackMcpRequest, RollbackSkillRequest,
    add_custom_source, adopt_mcp, adopt_skill, create_or_update_skill, delete_managed_mcp,
    delete_skill, import_skill_from_path, list_external_sources, load_mcp_cache, load_mcp_library,
    load_skill_library, read_skill_content, remove_custom_source, rollback_mcp, rollback_skill,
    scan_unmanaged_mcps, scan_unmanaged_skills, set_mcp_peers, set_skill_peers, upsert_managed_mcp,
};
use flock_core::{
    ApplyResult, Attachment, CommandLogsResponse, CreateGoalRequest, CreateRoomRequest,
    DaemonLogsResponse, DeliveryRecord, DeliveryStatus, DoctorReport, FlockError,
    GoalControlRequest, GoalDetail, GoalEventsPage, GoalStatus, GoalTaskReportRequest,
    HarnessActionRequest, HarnessDetection, HealthResponse, MessageSearchHit,
    MessageWorkRecordResponse, PeerEndpoint, PeerProfile, PeerStatusSummary,
    ResolveRoomApprovalRequest, Room, RoomApproval, RoomApprovalStatus, RoomDeletedPayload,
    RoomTokenUsageSummary, RunState, SendMessageRequest, SendMessageResponse, SessionFilter, SessionGraphSetupResponse,
    SessionGraphSourceDiscovery, SessionGraphSyncRequest, SleepStatusPayload, StatusResponse,
    UpdateRoomRequest, WorkRecordStep, WorkStepKind, WsUiEvent,
    read_daemon_log_tail_at,
};
use flock_sessiongraph::{
    IndexRequest, SessionGraphError, SessionGraphQuery, WorkRecordRequest,
    WorkStepKind as SgWorkStepKind,
};
use flock_store::{CommandLogFilter, RoomSummaryDraft};
use rmcp::schemars;
use serde::Deserialize;
use serde_json::{Value, json};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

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
    let sleeping = state.is_sleeping();
    let idle_sleep_minutes = state.idle_sleep_minutes();
    let peers = if sleeping {
        state.build_peer_summaries_passive()?
    } else {
        state.build_peer_summaries().await?
    };
    let peers_online = peers.iter().filter(|p| p.online).count();
    let queued_deliveries = state.store.count_queued_deliveries(None)?;
    let remote_waiting_deliveries = state.store.count_remote_waiting_deliveries(None)?;
    let stalled_sessions = state
        .store
        .list_sessions(None)?
        .into_iter()
        .filter(|s| s.stalled)
        .collect();
    let blocked_deliveries = state.store.list_blocked_deliveries(50)?;
    let local_node_id = state.federation.config_snapshot().await.node_id;
    Ok(Json(StatusResponse {
        local_node_id,
        paused,
        uptime_secs: state.started_at.elapsed().as_secs(),
        peers_online,
        queued_deliveries,
        peers,
        sleeping,
        idle_sleep_minutes,
        remote_waiting_deliveries,
        stalled_sessions,
        blocked_deliveries,
    }))
}

pub async fn list_peers(State(state): State<Arc<HubState>>) -> ApiResult<Vec<PeerStatusSummary>> {
    let peers = state.build_peer_summaries().await?;
    Ok(Json(peers))
}

pub async fn upsert_peer(
    Path(id): Path<String>,
    State(state): State<Arc<HubState>>,
    Json(raw): Json<Value>,
) -> ApiResult<PeerStatusSummary> {
    let explicit_can_be_called = raw
        .get("permissions")
        .and_then(|p| p.get("can_be_called"))
        .is_some();
    let mut profile: PeerProfile = serde_json::from_value(raw)
        .map_err(|e| FlockError::InvalidRequest(format!("invalid peer payload: {e}")))?;
    let existed = state.store.get_peer(&id)?.is_some();
    profile.id = id.clone();
    if let PeerEndpoint::CloudPull { node_id, token_id } = &mut profile.endpoint {
        *node_id = node_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        *token_id = token_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        if !existed && !explicit_can_be_called {
            profile.permissions.can_be_called = false;
        }
    }
    if let PeerEndpoint::Remote {
        url,
        auth_ref,
        remote_hub_id,
        remote_peer_id,
        ..
    } = &mut profile.endpoint
    {
        let trimmed_url = url.trim().trim_end_matches('/');
        let parsed_url = url::Url::parse(trimmed_url).map_err(|_| {
            FlockError::InvalidRequest(
                "remote peer endpoint url must be a valid http(s):// URL".to_string(),
            )
        })?;
        if !matches!(parsed_url.scheme(), "http" | "https") || parsed_url.host_str().is_none() {
            return Err(FlockError::InvalidRequest(
                "remote peer endpoint url must use http:// or https:// with a host".to_string(),
            )
            .into());
        }
        *url = trimmed_url.to_string();

        *remote_hub_id = remote_hub_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        *remote_peer_id = remote_peer_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);

        let submitted_auth = auth_ref.as_deref().map(str::trim);
        match submitted_auth {
            None | Some("") | Some("***") => {
                let preserved = state.store.get_peer(&id)?.and_then(|existing| {
                    if let PeerEndpoint::Remote {
                        auth_ref: prev_auth,
                        ..
                    } = existing.endpoint
                    {
                        prev_auth.filter(|s| !s.trim().is_empty())
                    } else {
                        None
                    }
                });
                *auth_ref = preserved;
            }
            Some(explicit) => {
                *auth_ref = Some(explicit.to_string());
            }
        }
    }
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
    state.federation.clear_standalone_online(&id).await;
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

#[derive(Debug, Deserialize)]
pub struct PeerModelsQuery {
    #[serde(default)]
    pub refresh: Option<bool>,
}

#[derive(Debug, Deserialize)]
pub struct PeerWorkspacesQuery {
    #[serde(default)]
    pub limit: Option<usize>,
}

pub async fn list_peer_models(
    Path(id): Path<String>,
    Query(q): Query<PeerModelsQuery>,
    State(state): State<Arc<HubState>>,
) -> ApiResult<flock_core::PeerModelsResponse> {
    let canonical_id = state.store.resolve_peer(&id)?.map(|p| p.id).unwrap_or(id);
    let resp = state
        .list_models_for_peer(&canonical_id, q.refresh.unwrap_or(false))
        .await;
    Ok(Json(resp))
}

pub async fn list_peer_workspaces(
    Path(id): Path<String>,
    Query(q): Query<PeerWorkspacesQuery>,
    State(state): State<Arc<HubState>>,
) -> ApiResult<Value> {
    let canonical_id = state.store.resolve_peer(&id)?.map(|p| p.id).unwrap_or(id);
    let filter = SessionFilter {
        limit: Some(50),
        ..SessionFilter::default()
    };
    let sessions = state
        .list_sessions_filtered_for_peer(&canonical_id, &filter)
        .await
        .unwrap_or_default();
    let limit = q.limit.unwrap_or(50).clamp(1, 200);
    let workspaces = state
        .list_known_workspaces_for_peer(&canonical_id, &sessions, limit)
        .await;
    Ok(Json(json!({
        "peer_id": canonical_id,
        "workspaces": workspaces,
    })))
}

pub async fn list_peer_sessions(
    Path(id): Path<String>,
    Query(q): Query<PeerSessionsQuery>,
    State(state): State<Arc<HubState>>,
) -> ApiResult<Value> {
    let canonical_id = state.store.resolve_peer(&id)?.map(|p| p.id).unwrap_or(id);
    let filter = SessionFilter {
        workspace_path: q.workspace_path,
        query: q.query,
        run_state: q.run_state,
        limit: Some(q.limit.unwrap_or(25).clamp(1, 200)),
        offset: q.offset,
    };
    let sessions = state
        .list_sessions_filtered_for_peer(&canonical_id, &filter)
        .await?;
    let workspaces = state
        .list_known_workspaces_for_peer(&canonical_id, &sessions, 25)
        .await;
    Ok(Json(json!({
        "peer_id": canonical_id,
        "sessions": sessions,
        "workspaces": workspaces,
    })))
}

pub async fn list_rooms(State(state): State<Arc<HubState>>) -> ApiResult<Vec<Room>> {
    let rooms = state.store.list_rooms()?;
    Ok(Json(rooms))
}

fn canonicalize_room_members(
    state: &Arc<HubState>,
    raw_members: &[String],
) -> flock_core::Result<Vec<String>> {
    let mut members = Vec::with_capacity(raw_members.len());
    for raw in raw_members {
        if raw.trim().is_empty() {
            return Err(FlockError::InvalidRequest(
                "room members cannot be empty".to_string(),
            ));
        }
        if flock_core::normalize_peer_alias(raw).as_deref() == Some("human") {
            return Err(FlockError::InvalidRequest(
                "room members cannot include human".to_string(),
            ));
        }
        let peer = state
            .store
            .resolve_peer(raw)?
            .ok_or_else(|| FlockError::NotFound(format!("unknown room member '{raw}'")))?;
        if peer.id.eq_ignore_ascii_case("human") {
            return Err(FlockError::InvalidRequest(
                "room members cannot include human".to_string(),
            ));
        }
        if !members.iter().any(|member| member == &peer.id) {
            members.push(peer.id);
        }
    }
    if members.is_empty() {
        return Err(FlockError::InvalidRequest(
            "room requires at least one non-human member".to_string(),
        ));
    }
    Ok(members)
}

fn canonicalize_room_peer_models(
    state: &Arc<HubState>,
    raw_models: &std::collections::HashMap<String, String>,
) -> flock_core::Result<std::collections::HashMap<String, String>> {
    let mut normalized = std::collections::HashMap::new();
    for (raw_peer, raw_model) in raw_models {
        let Some(model) = flock_core::validate_model_override(Some(raw_model))? else {
            continue;
        };
        let peer_token = raw_peer.trim();
        if peer_token.is_empty() {
            return Err(FlockError::InvalidRequest(
                "peer_models key cannot be empty".to_string(),
            ));
        }
        let peer = state
            .store
            .resolve_peer(peer_token)?
            .ok_or_else(|| FlockError::NotFound(format!("unknown peer '{raw_peer}'")))?;
        if matches!(peer.endpoint, PeerEndpoint::Local)
            && !peer.harness_kind.supports_cli_model_override()
        {
            return Err(FlockError::InvalidRequest(format!(
                "peer '{}' ({}) does not support per-invocation model override",
                peer.id, peer.harness_kind
            )));
        }
        normalized.insert(peer.id, model);
    }
    Ok(normalized)
}

pub async fn create_room(
    State(state): State<Arc<HubState>>,
    Json(req): Json<CreateRoomRequest>,
) -> ApiResult<Room> {
    let members = canonicalize_room_members(&state, &req.members)?;
    let peer_models = canonicalize_room_peer_models(&state, &req.peer_models)?;
    let requested_worktree_id = req
        .worktree_id
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string);
    if req.create_worktree.is_some() && requested_worktree_id.is_some() {
        return Err(
            FlockError::InvalidRequest("choose create_worktree or worktree_id".into()).into(),
        );
    }
    // Clones may run concurrently. Prevent a collection between publication and binding.
    let _guard = if req.create_worktree.is_some() || requested_worktree_id.is_some() {
        Some(state.worktree_gate.read().await)
    } else {
        None
    };
    let mut original_head = None;
    let workspace = if let Some(request) = req.create_worktree {
        let view = crate::worktrees::create_worktree_for_repo(&state, request).await?;
        original_head = view.head_oid;
        Some(view.record)
    } else if let Some(id) = requested_worktree_id {
        Some(crate::worktrees::linked_record(&state, &id).await?)
    } else {
        None
    };
    let worktree_id = workspace.as_ref().map(|record| record.id.as_str());
    let default_cwd = workspace
        .as_ref()
        .map(|record| record.path.as_str())
        .or(req.default_cwd.as_deref());
    let mut room =
        match state
            .store
            .create_room(req.title.as_deref(), &members, default_cwd, worktree_id)
        {
            Ok(room) => room,
            Err(err) => {
                if let (Some(head), Some(record)) = (original_head, workspace) {
                    crate::worktrees::rollback_creation(&state, &record, &head).await?;
                }
                return Err(err.into());
            }
        };
    if !peer_models.is_empty() {
        room = state
            .store
            .set_room_peer_models(&room.id, &peer_models)?
            .ok_or_else(|| FlockError::NotFound(format!("unknown room '{}'", room.id)))?;
    }
    state.broadcast_ui(WsUiEvent::RoomUpdated(room.clone()));
    Ok(Json(room))
}

pub(crate) fn lookup_room(state: &HubState, id: &str) -> flock_core::Result<Room> {
    state
        .store
        .get_room(id)?
        .ok_or_else(|| FlockError::NotFound(format!("unknown room '{id}'")))
}

pub async fn get_room(
    Path(id): Path<String>,
    State(state): State<Arc<HubState>>,
    headers: HeaderMap,
) -> ApiResult<Room> {
    peer_from_headers(&headers)?;
    Ok(Json(lookup_room(&state, &id)?))
}

// Shared by HTTP and MCP. Author, timestamps and revision are never input fields.
#[derive(Debug, Default, Deserialize, schemars::JsonSchema)]
pub struct RoomSummaryRequest {
    /// Required for set. Use clear to remove the summary.
    content: Option<String>,
    conclusion: Option<String>,
    completed: Option<Vec<String>>,
    open_issues: Option<Vec<String>>,
    next_steps: Option<Vec<String>>,
    /// Same-room evidence, including other channels. Round membership is
    /// checked from stored message ownership even if round_id is omitted.
    source_message_id: Option<String>,
    /// Expected room.summary_rev. Required for a peer editing an existing
    /// round summary, including after a clear.
    base_rev: Option<u64>,
    /// Room authority epoch, initially zero. This is not a round precondition.
    expected_authority_epoch: Option<u64>,
    /// Optional explicit round. Must match the stored source and its epoch.
    round_id: Option<String>,
    expected_round_authority_epoch: Option<u64>,
    /// Retry the latest set or clear of the same kind without incrementing its revision again.
    idempotency_key: Option<String>,
}

pub(crate) async fn write_room_summary(
    state: &HubState,
    id: &str,
    role: AuthRole,
    peer: Option<&str>,
    req: RoomSummaryRequest,
    clear: bool,
) -> flock_core::Result<Room> {
    let mut req = req;
    req.idempotency_key = req
        .idempotency_key
        .take()
        .filter(|key| !key.trim().is_empty());
    req.source_message_id = req.source_message_id.take().and_then(|source| {
        let trimmed = source.trim();
        (!trimmed.is_empty()).then(|| trimmed.to_owned())
    });
    let author = match role {
        AuthRole::Admin => match peer {
            None => "human".to_owned(),
            Some(raw) if flock_core::normalize_peer_alias(raw).as_deref() == Some("human") => {
                "human".to_owned()
            }
            Some(raw) => registered_message_peer(state, raw)?,
        },
        AuthRole::Peer => {
            let Some(raw) = peer else {
                return Err(FlockError::PermissionDenied(
                    "a local peer identity or admin credentials are required".into(),
                ));
            };
            registered_message_peer(state, raw)?
        }
        AuthRole::Federation => {
            return Err(FlockError::PermissionDenied(
                "federation credentials cannot write room summaries".into(),
            ));
        }
    };
    let draft = if clear {
        if req.source_message_id.is_some() {
            return Err(FlockError::InvalidRequest(
                "source_message_id is only valid when setting a summary".into(),
            ));
        }
        None
    } else {
        let content = req
            .content
            .filter(|s| !s.trim().is_empty())
            .ok_or_else(|| FlockError::InvalidRequest("summary content is required".into()))?;
        Some(RoomSummaryDraft {
            content,
            conclusion: req.conclusion,
            completed: req.completed.unwrap_or_default(),
            open_issues: req.open_issues.unwrap_or_default(),
            next_steps: req.next_steps.unwrap_or_default(),
            source_message_id: req.source_message_id,
        })
    };
    let round = match (req.round_id.as_deref(), req.expected_round_authority_epoch) {
        (None, None) => None,
        (Some(id), Some(epoch)) if !id.trim().is_empty() => Some((id.trim(), epoch)),
        _ => return Err(FlockError::InvalidRequest(
            "supply round_id and expected_round_authority_epoch together".into(),
        )),
    };
    let local_node = state.federation.config_snapshot().await.node_id;
    let (room, changed) = state.store.write_room_summary_guarded(
        id,
        &author,
        draft,
        req.base_rev,
        req.idempotency_key,
        flock_store::SummaryGuards {
            expected_authority_epoch: req.expected_authority_epoch,
            local_node_id: Some(&local_node),
            round,
        },
    )?;
    if changed {
        state.broadcast_ui(WsUiEvent::RoomUpdated(room.clone()));
    }
    Ok(room)
}

pub async fn put_room_summary(
    Path(id): Path<String>,
    State(state): State<Arc<HubState>>,
    Extension(role): Extension<AuthRole>,
    headers: HeaderMap,
    Json(req): Json<RoomSummaryRequest>,
) -> ApiResult<Room> {
    Ok(Json(write_room_summary(
        &state, &id, role, peer_from_headers(&headers)?, req, false,
    ).await?))
}

pub async fn clear_room_summary(
    Path(id): Path<String>,
    State(state): State<Arc<HubState>>,
    Extension(role): Extension<AuthRole>,
    headers: HeaderMap,
    Query(query): Query<RoomSummaryRequest>,
    body: axum::body::Bytes,
) -> ApiResult<Room> {
    let peer = peer_from_headers(&headers)?;
    // A bodyless DELETE can carry its precondition in the query string.
    let req = if body.is_empty() {
        query
    } else {
        if query.base_rev.is_some()
            || query.expected_authority_epoch.is_some()
            || query.round_id.is_some()
            || query.expected_round_authority_epoch.is_some()
            || query.idempotency_key.is_some()
        {
            return Err(FlockError::InvalidRequest(
                "supply summary preconditions in the query or body, not both".into(),
            )
            .into());
        }
        serde_json::from_slice(&body).map_err(FlockError::from)?
    };
    Ok(Json(write_room_summary(
        &state, &id, role, peer, req, true,
    ).await?))
}

pub async fn update_room(
    Path(id): Path<String>,
    State(state): State<Arc<HubState>>,
    Json(req): Json<UpdateRoomRequest>,
) -> ApiResult<Room> {
    let _guard = state.worktree_gate.write().await;
    let existing_room = state
        .store
        .get_room(&id)?
        .ok_or_else(|| FlockError::NotFound(format!("unknown room '{id}'")))?;
    let canonical_members = req
        .members
        .as_deref()
        .map(|members| canonicalize_room_members(&state, members))
        .transpose()?;
    let canonical_peer_models = req
        .peer_models
        .as_ref()
        .map(|models| canonicalize_room_peer_models(&state, models))
        .transpose()?;
    let canonical_opt_in = if let Some(ref peers) = req.cloud_opt_in_peers {
        let mut canonical = Vec::with_capacity(peers.len());
        for raw in peers {
            let trimmed = raw.trim();
            let peer = state
                .store
                .resolve_peer(trimmed)?
                .ok_or_else(|| FlockError::InvalidRequest(format!("unknown cloud peer '{raw}'")))?;
            if !matches!(peer.endpoint, PeerEndpoint::CloudPull { .. }) {
                return Err(FlockError::InvalidRequest(format!(
                    "peer '{}' is not a CloudPull peer",
                    peer.id
                ))
                .into());
            }
            canonical.push(peer.id);
        }
        Some(canonical)
    } else {
        None
    };
    let next_worktree_id = match &req.worktree_id {
        Some(value) => Some(value.trim()).filter(|v| !v.is_empty()),
        None => existing_room.worktree_id.as_deref(),
    };
    let binding_changed = next_worktree_id != existing_room.worktree_id.as_deref();
    let linked = if let Some(id) = next_worktree_id {
        if binding_changed || req.worktree_id.is_some() {
            Some(crate::worktrees::linked_record(&state, id).await?)
        } else {
            state.store.get_worktree(id)?
        }
    } else {
        None
    };
    let next_default_cwd = match (&linked, &req.default_cwd) {
        (Some(record), _) => Some(record.path.as_str()),
        (_, Some(value)) => Some(value.trim()).filter(|v| !v.is_empty()),
        _ if binding_changed => None,
        _ => existing_room.default_cwd.as_deref(),
    };
    state
        .store
        .update_room(&id, req.title.as_deref(), req.archived)?
        .ok_or_else(|| FlockError::NotFound(format!("unknown room '{id}'")))?;
    if let Some(canonical_members) = canonical_members {
        state
            .store
            .set_room_members(&id, &canonical_members)?
            .ok_or_else(|| FlockError::NotFound(format!("unknown room '{id}'")))?;
    }
    state
        .store
        .set_room_workspace(&id, next_default_cwd, next_worktree_id)?
        .ok_or_else(|| FlockError::NotFound(format!("unknown room '{id}'")))?;
    if let Some(canonical) = canonical_opt_in {
        state
            .store
            .set_room_cloud_opt_in_peers(&id, &canonical)?
            .ok_or_else(|| FlockError::NotFound(format!("unknown room '{id}'")))?;
    }
    if let Some(models) = canonical_peer_models {
        state
            .store
            .set_room_peer_models(&id, &models)?
            .ok_or_else(|| FlockError::NotFound(format!("unknown room '{id}'")))?;
    }
    let room = state
        .store
        .get_room(&id)?
        .ok_or_else(|| FlockError::NotFound(format!("unknown room '{id}'")))?;
    state.broadcast_ui(WsUiEvent::RoomUpdated(room.clone()));
    Ok(Json(room))
}

pub async fn delete_room(
    Path(id): Path<String>,
    State(state): State<Arc<HubState>>,
) -> ApiResult<Value> {
    let _guard = state.worktree_gate.write().await;
    let deleted = state.store.delete_room(&id)?;
    if !deleted {
        return Err(FlockError::NotFound(format!("unknown room '{id}'")).into());
    }
    state.broadcast_ui(WsUiEvent::RoomDeleted(RoomDeletedPayload {
        id: id.clone(),
    }));
    Ok(Json(json!({ "deleted": true, "id": id })))
}

#[derive(Debug, Default, Deserialize)]
pub struct RoomMessagesQuery {
    pub message_id: Option<String>,
    pub after_message_id: Option<String>,
    pub before_message_id: Option<String>,
    #[serde(default)]
    pub channel_id: Option<String>,
    #[serde(default)]
    pub limit: Option<usize>,
}

pub async fn get_room_channels(
    Path(id): Path<String>,
    State(state): State<Arc<HubState>>,
) -> ApiResult<Value> {
    if state.store.get_room(&id)?.is_none() {
        return Err(FlockError::NotFound(format!("unknown room '{id}'")).into());
    }
    // Provisioned subsets may exist before the first message. Keep them
    // addressable by ID, but do not advertise empty streams in the room list.
    let mut channels = state.store.list_room_channels(&id)?;
    channels.retain(|c| c.channel.channel_id == flock_core::MAIN_CHANNEL_ID || c.message_count > 0);
    Ok(Json(json!({
        "room_id": id,
        "channels": channels,
    })))
}

pub async fn get_room_messages(
    Path(id): Path<String>,
    Query(query): Query<RoomMessagesQuery>,
    headers: HeaderMap,
    State(state): State<Arc<HubState>>,
) -> ApiResult<Value> {
    let observer = peer_from_headers(&headers)?
        .map(|peer| state.store.resolve_peer(peer))
        .transpose()?
        .flatten();
    Ok(Json(room_history(
        &state,
        &id,
        query,
        observer.as_ref().map(|p| p.id.as_str()),
    )?))
}

/// Keep history, source jumps and MCP pages read-only. The database checks the
/// anchor's room and channel before applying the cursor and limit.
pub(crate) fn room_history(
    state: &HubState,
    id: &str,
    query: RoomMessagesQuery,
    observer: Option<&str>,
) -> flock_core::Result<Value> {
    let room = lookup_room(state, id)?;
    let channel = query.channel_id.as_deref();
    let (rows, has_more) = if let Some(message_id) = query.message_id.as_deref() {
        if query.after_message_id.is_some() || query.before_message_id.is_some() {
            return Err(FlockError::InvalidRequest(
                "message_id cannot be combined with before_message_id or after_message_id".into(),
            ));
        }
        let row = state
            .store
            .get_channel_message(id, message_id.trim())?
            .filter(|r| channel.is_none_or(|c| c == r.channel_id))
            .ok_or_else(|| FlockError::NotFound("unknown message in room/channel".into()))?;
        (vec![row], false)
    } else {
        state.store.list_room_channel_history_page(
            id,
            channel,
            query.after_message_id.as_deref(),
            query.before_message_id.as_deref(),
            query.limit.unwrap_or(100).clamp(1, 500),
        )?
    };
    let messages: Vec<_> = rows.into_iter().map(|r| r.message).collect();
    let messages = crate::inbox::format_room_messages(&state.store, &messages, observer);
    Ok(json!({
        "room": room,
        "messages": messages,
        "has_more": has_more,
    }))
}

pub async fn get_room_usage(
    Path(id): Path<String>,
    State(state): State<Arc<HubState>>,
) -> ApiResult<RoomTokenUsageSummary> {
    let _room = state
        .store
        .get_room(&id)?
        .ok_or_else(|| FlockError::NotFound(format!("unknown room '{id}'")))?;
    let summary = state.store.room_token_usage(&id)?;
    Ok(Json(summary))
}

#[derive(Debug, Deserialize, Default)]
pub struct ChannelQuery {
    #[serde(default)]
    pub channel_id: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct RoomWaitQuery {
    #[serde(default)]
    pub after_message_id: Option<String>,
    #[serde(default)]
    pub exclude_peer: Option<String>,
    #[serde(default)]
    pub session_id: Option<String>,
    #[serde(default)]
    pub timeout_secs: Option<u64>,
}

#[derive(Debug, Deserialize)]
pub struct GoalWaitQuery {
    #[serde(default)]
    pub after_message_id: Option<String>,
    #[serde(default)]
    pub exclude_peer: Option<String>,
    #[serde(default)]
    pub session_id: Option<String>,
    #[serde(default)]
    pub timeout_secs: Option<u64>,
}

struct ActiveWaiterGuard<'a>(&'a AtomicUsize);

impl<'a> ActiveWaiterGuard<'a> {
    fn new(state: &'a HubState) -> Self {
        state.active_waiters.fetch_add(1, Ordering::AcqRel);
        Self(&state.active_waiters)
    }
}

impl Drop for ActiveWaiterGuard<'_> {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::AcqRel);
    }
}

pub async fn wait_room_messages(
    id: Path<String>,
    query: Query<RoomWaitQuery>,
    state: State<Arc<HubState>>,
) -> ApiResult<Value> {
    wait_channel_messages(id, query, Query(ChannelQuery::default()), state, Extension(AuthRole::Admin), HeaderMap::new()).await
}

fn wait_peer(
    state: &HubState,
    role: AuthRole,
    headers: &HeaderMap,
    requested: Option<&str>,
) -> flock_core::Result<Option<String>> {
    if role == AuthRole::Federation {
        return Err(FlockError::PermissionDenied("federation cannot claim local deliveries".into()));
    }
    let header = peer_from_headers(headers)?;
    let requested = requested.map(str::trim).filter(|s| !s.is_empty());
    if role == AuthRole::Peer && requested.is_some() && header.is_none() {
        return Err(FlockError::PermissionDenied("a valid x-flock-peer header is required to claim deliveries".into()));
    }
    let identity = header.map(|peer| registered_message_peer(state, peer)).transpose()?;
    let query = requested.map(|peer| state.store.resolve_peer(peer)
        .map(|p| p.map_or_else(|| peer.to_owned(), |p| p.id))).transpose()?;
    if let (Some(header), Some(query)) = (&identity, &query)
        && header != query
    {
        return Err(FlockError::PermissionDenied("exclude_peer must match x-flock-peer".into()));
    }
    Ok(query.or(identity))
}

pub async fn wait_channel_messages(
    Path(id): Path<String>,
    Query(query): Query<RoomWaitQuery>,
    Query(channel): Query<ChannelQuery>,
    State(state): State<Arc<HubState>>,
    Extension(role): Extension<AuthRole>,
    headers: HeaderMap,
) -> ApiResult<Value> {
    let channel_id = channel
        .channel_id
        .as_deref()
        .unwrap_or(flock_core::MAIN_CHANNEL_ID);
    let _waiter_guard = ActiveWaiterGuard::new(&state);
    let timeout_secs = query
        .timeout_secs
        .unwrap_or(crate::inbox::DEFAULT_PULL_INBOX_WAIT_SECS)
        .clamp(1, crate::inbox::MAX_WAIT_INBOX_SECS);
    let exclude = wait_peer(&state, role, &headers, query.exclude_peer.as_deref())?;
    state.hub_inbox.attach_delivery_state(&state)?;
    let mut res = state
        .hub_inbox
        .wait_room_messages_in_channel(
            &state.store,
            &id,
            channel_id,
            exclude.as_deref(),
            query.session_id.as_deref(),
            query.after_message_id.as_deref(),
            timeout_secs,
        )
        .await?;
    res.acknowledge(&state, channel_id, query.session_id.as_deref()).await;
    let messages = res.formatted(&state.store);
    let mut payload = json!({
        "room_id": res.room_id,
        "channel_id": channel_id,
        "timed_out": res.timed_out,
        "messages": messages,
    });
    if res.timed_out {
        let snapshot = crate::inbox::build_channel_wait_snapshot(
            &state,
            &id,
            channel_id,
            exclude.as_deref(),
        )
        .await;
        if let Some(obj) = payload.as_object_mut() {
            obj.insert("status_snapshot".to_string(), snapshot);
        }
    }
    Ok(Json(payload))
}

pub async fn wait_goal_events(
    Path(id): Path<String>,
    Query(query): Query<GoalWaitQuery>,
    State(state): State<Arc<HubState>>,
    Extension(role): Extension<AuthRole>,
    headers: HeaderMap,
) -> ApiResult<Value> {
    let _waiter_guard = ActiveWaiterGuard::new(&state);

    let detail = state
        .store
        .get_goal_detail(&id)?
        .ok_or_else(|| FlockError::NotFound(format!("unknown goal '{id}'")))?;
    let timeout_secs = query
        .timeout_secs
        .unwrap_or(crate::inbox::DEFAULT_PULL_INBOX_WAIT_SECS)
        .clamp(1, crate::inbox::MAX_WAIT_INBOX_SECS);
    let exclude = wait_peer(&state, role, &headers, query.exclude_peer.as_deref())?;
    state.hub_inbox.attach_delivery_state(&state)?;
    let after_opt = query
        .after_message_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());

    if after_opt.is_none() && detail.goal.status.is_terminal() {
        let recent = state
            .store
            .list_room_messages_in_channel(
                &detail.goal.room_id,
                flock_core::MAIN_CHANNEL_ID,
                5,
            )
            .unwrap_or_default();
        return Ok(Json(json!({
            "goal_id": detail.goal.id,
            "room_id": detail.goal.room_id,
            "timed_out": false,
            "messages": crate::inbox::format_room_messages(
                &state.store,
                &recent,
                exclude.as_deref(),
            ),
            "goal": crate::inbox::compact_goal_snapshot(&detail),
        })));
    }

    let mut res = state
        .hub_inbox
        .wait_room_messages(
            &state.store,
            &detail.goal.room_id,
            exclude.as_deref(),
            query.session_id.as_deref(),
            after_opt,
            timeout_secs,
        )
        .await?;
    res.acknowledge(&state, flock_core::MAIN_CHANNEL_ID, query.session_id.as_deref()).await;

    let latest_detail = state.store.get_goal_detail(&id)?.unwrap_or(detail);
    let messages = res.formatted(&state.store);
    let mut payload = json!({
        "goal_id": latest_detail.goal.id,
        "room_id": latest_detail.goal.room_id,
        "timed_out": res.timed_out,
        "messages": messages,
        "goal": crate::inbox::compact_goal_snapshot(&latest_detail),
    });
    if res.timed_out {
        let snapshot = crate::inbox::build_room_wait_snapshot(
            &state,
            &latest_detail.goal.room_id,
            exclude.as_deref(),
        )
        .await;
        if let Some(obj) = payload.as_object_mut() {
            obj.insert("status_snapshot".to_string(), snapshot);
        }
    }
    Ok(Json(payload))
}

pub async fn post_room_channel_message(
    Path(id): Path<String>,
    state: State<Arc<HubState>>,
    role: Extension<AuthRole>,
    headers: HeaderMap,
    Json(mut req): Json<ChannelSendRequest>,
) -> ApiResult<Value> {
    req.request.room_id = Some(id);
    post_channel_message(state, role, headers, Json(req)).await
}

pub async fn post_room_message(
    Path(id): Path<String>,
    State(state): State<Arc<HubState>>,
    Extension(role): Extension<AuthRole>,
    headers: HeaderMap,
    Json(mut req): Json<SendMessageRequest>,
) -> ApiResult<SendMessageResponse> {
    req.room_id = Some(id);
    post_message(State(state), Extension(role), headers, Json(req)).await
}

fn require_human_admin(role: AuthRole) -> flock_core::Result<()> {
    if role == AuthRole::Admin {
        Ok(())
    } else {
        Err(FlockError::PermissionDenied(
            "human coordination endpoints require admin credentials".into(),
        ))
    }
}

pub async fn preview_human_message(
    Path(id): Path<String>,
    State(state): State<Arc<HubState>>,
    Extension(role): Extension<AuthRole>,
    Json(request): Json<HumanMessageRequest>,
) -> ApiResult<Value> {
    require_human_admin(role)?;
    let plan = resolve_human_targets(&state.store, Some(&id), &request)?;
    Ok(Json(json!({
        "room_id": id,
        "op_id": request.op_id,
        "targets": plan.targets,
        "reply_strategy": plan.reply_strategy,
        "mentioned_peers": plan.mentioned_peers,
        "quoted_peer": plan.quoted_peer,
        "fingerprint": plan.fingerprint,
    })))
}

pub async fn post_human_message(
    Path(id): Path<String>,
    State(state): State<Arc<HubState>>,
    Extension(role): Extension<AuthRole>,
    Json(request): Json<HumanMessageRequest>,
) -> ApiResult<SendMessageResponse> {
    require_human_admin(role)?;
    let response = validate_and_enqueue_human(&state, &id, request).await?;
    Ok(Json(response))
}

fn require_human_sender(role: AuthRole, headers: &HeaderMap) -> flock_core::Result<()> {
    require_human_admin(role)?;
    if peer_from_headers(headers)?.is_some_and(|name| {
        flock_core::normalize_peer_alias(name).as_deref() != Some("human")
    }) {
        return Err(FlockError::PermissionDenied(
            "a non-human sender cannot use the human message endpoint".into(),
        ));
    }
    Ok(())
}

pub async fn preview_human_channel_message(
    Path(id): Path<String>,
    State(state): State<Arc<HubState>>,
    Extension(role): Extension<AuthRole>,
    headers: HeaderMap,
    Json(request): Json<HumanChannelMessageRequest>,
) -> ApiResult<Value> {
    require_human_sender(role, &headers)?;
    let resolved = resolve_human_channel(&state, &id, &request).await?;
    let plan = resolved.plan;
    Ok(Json(json!({
        "room_id": id,
        "op_id": request.message.op_id,
        "targets": plan.targets,
        "reply_strategy": plan.reply_strategy,
        "mentioned_peers": plan.mentioned_peers,
        "quoted_peer": plan.quoted_peer,
        "channel_id": resolved.channel_id,
        "channel_peers": resolved.channel_peers,
        "workspaces": resolved.workspaces,
        "supplement_request_id": request.supplement_request_id,
        "fingerprint": plan.fingerprint,
    })))
}

pub async fn post_human_channel_message(
    Path(id): Path<String>,
    State(state): State<Arc<HubState>>,
    Extension(role): Extension<AuthRole>,
    headers: HeaderMap,
    Json(request): Json<HumanChannelMessageRequest>,
) -> ApiResult<Value> {
    require_human_sender(role, &headers)?;
    let fingerprint = request.operation_fingerprint(&id)?;
    let op_id = &request.message.op_id;
    let supplement = request.supplement_request_id.clone();
    let sent = if let Some((message_id, room_id, prior)) = state.store.get_message_op("human", op_id)? {
        if room_id != id
            || (prior != fingerprint && !request.matches_legacy_operation(&state.store, &id, &prior))
        {
            return Err(FlockError::Conflict(
                "op_id was already used for a different human message".into(),
            ).into());
        }
        let channel_id = state.store.message_channel_id(&id, &message_id)?
            .ok_or_else(|| FlockError::Storage("message op points to a missing message".into()))?;
        let deliveries = state.store.list_deliveries_for_message(&message_id)?;
        ChannelSendResponse {
            response: SendMessageResponse { message_id, room_id, deliveries, hints: Vec::new() },
            channel_id,
        }
    } else {
        let resolved = resolve_human_channel(&state, &id, &request).await?;
        if request.preview_fingerprint.as_deref().is_some_and(|f| f != resolved.plan.fingerprint) {
            return Err(FlockError::Conflict(
                "room members, channel or routing changed; preview and confirm again".into(),
            ).into());
        }
        let send = ChannelSendRequest {
            channel_id: resolved.channel_id,
            channel_peers: request.channel_peers,
            parent_message_id: None,
            round_topic: None,
            purpose: None,
            request: SendMessageRequest {
                from_peer: Some("human".into()),
                from_session: None,
                room_id: Some(id.clone()),
                room_title: None,
                targets: resolved.plan.targets,
                content: request.message.content,
                reply_to: request.message.reply_to,
                attachments: request.message.attachments,
            },
        };
        validate_and_enqueue_human_channel(&state, send, HumanIdempotency {
            op_id: request.message.op_id,
            fingerprint,
            supplement_request_id: supplement.clone(),
            confirmation: Some(resolved.confirmation),
        }).await?
    };
    let mut payload = channel_send_payload(&state, &sent)?;
    let fields = payload.as_object_mut().expect("send response is an object");
    fields.insert("supplement_request_id".into(), json!(supplement));
    let started = sent.response.deliveries.iter().any(|delivery|
        delivery.status == DeliveryStatus::Dispatched
        && !matches!(delivery.wait_reason.as_deref(), Some(flock_store::AWAITING_DISPATCH_START | flock_store::LOCAL_PULL_TAKEN))
    );
    fields.insert("execution_started".into(), json!(started));
    Ok(Json(payload))
}

pub async fn stop_request(
    Path(request_id): Path<String>,
    State(state): State<Arc<HubState>>,
    Extension(role): Extension<AuthRole>,
) -> ApiResult<Value> {
    require_human_admin(role)?;
    let deliveries = {
        let _guard = state.lock_delivery_updates();
        let (deliveries, changed) = state
            .store
            .stop_room_request_with_changes(&request_id)?
            .ok_or_else(|| FlockError::NotFound(format!("unknown request '{request_id}'")))?;
        // A stop is visible even when every target is already running or
        // remote and no delivery can be marked as cancelled yet.
        for delivery in &deliveries {
            state.broadcast_ui(WsUiEvent::DeliveryUpdated(delivery.clone()));
        }
        for delivery in &changed {
            crate::queue::notify_origin_delivery_status(&state, delivery);
        }
        deliveries
    };
    state.queue_notify.notify_one();
    let goal = crate::goal::finish_request_stop(&state, &request_id).await?;
    Ok(Json(json!({
        "request_id": request_id,
        "goal": goal,
        "stopped": true,
        "deliveries": deliveries,
        "targets": deliveries.iter().map(|d| json!({
            "delivery_id": d.id,
            "target_peer": d.target_peer,
            "target_session": d.target_session,
            "status": d.status,
            "stop_status": match d.status {
                DeliveryStatus::Cancelled => "stopped",
                DeliveryStatus::Failed => "already_failed",
                DeliveryStatus::Delivered => "already_received",
                _ => "unconfirmed",
            },
        })).collect::<Vec<_>>(),
    })))
}

#[derive(Deserialize)]
pub struct RoomAiHandoff {
    pub enabled: bool,
}

pub async fn get_room_ai_handoff(
    Path(id): Path<String>,
    State(state): State<Arc<HubState>>,
    Extension(role): Extension<AuthRole>,
) -> ApiResult<Value> {
    require_human_admin(role)?;
    if state.store.get_room(&id)?.is_none() {
        return Err(FlockError::NotFound(format!("unknown room '{id}'")).into());
    }
    let enabled = state.store.is_room_ai_handoff_enabled(&id)?;
    Ok(Json(json!({ "room_id": id, "enabled": enabled })))
}

pub async fn put_room_ai_handoff(
    Path(id): Path<String>,
    State(state): State<Arc<HubState>>,
    Extension(role): Extension<AuthRole>,
    Json(req): Json<RoomAiHandoff>,
) -> ApiResult<Value> {
    require_human_admin(role)?;
    let _guard = state.lock_delivery_updates();
    if state.store.get_room(&id)?.is_none() {
        return Err(FlockError::NotFound(format!("unknown room '{id}'")).into());
    }
    state.store.set_room_ai_handoff_enabled(&id, req.enabled)?;
    Ok(Json(json!({ "room_id": id, "enabled": req.enabled })))
}

pub async fn pause_room(
    Path(id): Path<String>,
    State(state): State<Arc<HubState>>,
    Extension(role): Extension<AuthRole>,
) -> ApiResult<Value> {
    require_human_admin(role)?;
    if state.store.get_room(&id)?.is_none() {
        return Err(FlockError::NotFound(format!("unknown room '{id}'")).into());
    }
    let _guard = state.lock_delivery_updates();
    let deliveries = state.store.set_room_paused(&id, true)?;
    for delivery in &deliveries {
        state.broadcast_ui(WsUiEvent::DeliveryUpdated(delivery.clone()));
        crate::queue::notify_origin_delivery_status(&state, delivery);
    }
    state.queue_notify.notify_one();
    Ok(Json(json!({ "room_id": id, "paused": true })))
}

pub async fn resume_room(
    Path(id): Path<String>,
    State(state): State<Arc<HubState>>,
    Extension(role): Extension<AuthRole>,
) -> ApiResult<Value> {
    require_human_admin(role)?;
    if state.store.get_room(&id)?.is_none() {
        return Err(FlockError::NotFound(format!("unknown room '{id}'")).into());
    }
    let deliveries = {
        let _guard = state.lock_delivery_updates();
        let deliveries = state.store.set_room_paused(&id, false)?;
        for delivery in &deliveries {
            state.broadcast_ui(WsUiEvent::DeliveryUpdated(delivery.clone()));
            crate::queue::notify_origin_delivery_status(&state, delivery);
        }
        deliveries
    };
    state.hub_inbox.notify_resumed(&state, &deliveries).await;
    state.queue_notify.notify_one();
    Ok(Json(json!({ "room_id": id, "paused": false })))
}

pub async fn get_room_message(
    Path((room_id, message_id)): Path<(String, String)>,
    headers: HeaderMap,
    State(state): State<Arc<HubState>>,
) -> ApiResult<Value> {
    let Json(history) = get_room_messages(
        Path(room_id),
        Query(RoomMessagesQuery {
            message_id: Some(message_id),
            ..Default::default()
        }),
        headers,
        State(state),
    )
    .await?;
    let message = history["messages"]
        .get(0)
        .cloned()
        .ok_or_else(|| FlockError::NotFound("unknown message in this room".into()))?;
    Ok(Json(message))
}

pub async fn compute_message_work_record(
    state: &HubState,
    room_id: &str,
    message_id: &str,
) -> flock_core::Result<MessageWorkRecordResponse> {
    let msg = state
        .store
        .get_message(message_id)?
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
        return Ok(MessageWorkRecordResponse {
            available: false,
            source: None,
            session_id: None,
            turn: None,
            steps: Vec::new(),
            note: Some("Message has no attached source session_id".to_string()),
        });
    };

    if msg.from_peer == "human" {
        return Ok(MessageWorkRecordResponse {
            available: false,
            source: None,
            session_id: Some(session_id),
            turn: None,
            steps: Vec::new(),
            note: Some("Human messages have no model work record".to_string()),
        });
    }

    let remote_hub_meta = if let Some(peer) = state.store.resolve_peer(&msg.from_peer)? {
        if let PeerEndpoint::Remote {
            remote_hub_id: Some(ref hid),
            remote_harness_kind,
            ..
        } = peer.endpoint
        {
            Some((
                hid.clone(),
                remote_harness_kind
                    .and_then(sessiongraph_source_for_harness)
                    .map(str::to_string),
            ))
        } else {
            None
        }
    } else {
        None
    };

    if let Some((hub_id, remote_source)) = remote_hub_meta {
        return state
            .federation
            .fetch_remote_work_record(
                state,
                &hub_id,
                remote_source,
                &session_id,
                Some(msg.created_at),
                Some(msg.content),
            )
            .await;
    }

    let source = if let Some(peer) = state.store.resolve_peer(&msg.from_peer)? {
        sessiongraph_source_for_harness(peer.harness_kind).map(str::to_string)
    } else {
        match msg.from_peer.as_str() {
            "dsh" | "antigravity" | "chatgpt" | "claude" | "grok" | "codebuddy" | "zcode"
            | "qoder" | "kimi" | "pi" | "flock_rooms" => Some(msg.from_peer.clone()),
            "codebuddy_cn" | "codebuddy_cn_cli" | "codebuddy_cli" => Some("codebuddy".to_string()),
            _ => None,
        }
    };

    compute_work_record_for_session(
        state,
        source,
        session_id,
        Some(msg.created_at),
        Some(msg.content),
    )
    .await
}

pub async fn compute_work_record_for_session(
    state: &HubState,
    source: Option<String>,
    session_id: String,
    target_time_ms: Option<i64>,
    message_content: Option<String>,
) -> flock_core::Result<MessageWorkRecordResponse> {
    let sg = Arc::clone(&state.sessiongraph);
    let req = WorkRecordRequest {
        source,
        session_id,
        target_time_ms,
        message_content,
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

    Ok(MessageWorkRecordResponse {
        available: res.available,
        source: res.source,
        session_id: res.session_id,
        turn: res.turn,
        steps,
        note: res.note,
    })
}

pub async fn get_message_work_record(
    Path((room_id, message_id)): Path<(String, String)>,
    State(state): State<Arc<HubState>>,
) -> ApiResult<MessageWorkRecordResponse> {
    let wr = compute_message_work_record(&state, &room_id, &message_id).await?;
    Ok(Json(wr))
}

pub(crate) fn registered_message_peer(state: &HubState, raw: &str) -> flock_core::Result<String> {
    if flock_core::normalize_peer_alias(raw)
        .is_none_or(|name| name == "human" || crate::queue::is_goal_system_peer(&name))
    {
        return Err(FlockError::PermissionDenied(
            "peer credentials require a non-human sender".into(),
        ));
    }
    state
        .store
        .resolve_peer(raw)?
        .map(|peer| peer.id)
        .filter(|id| !id.eq_ignore_ascii_case("human") && !crate::queue::is_goal_system_peer(id))
        .ok_or_else(|| {
            FlockError::PermissionDenied("message sender must be a registered peer".into())
        })
}

pub async fn post_message(
    state: State<Arc<HubState>>,
    role: Extension<AuthRole>,
    headers: HeaderMap,
    Json(req): Json<SendMessageRequest>,
) -> ApiResult<SendMessageResponse> {
    let Json(sent) = send_with_identity(state, role, headers, Json(req.into())).await?;
    Ok(Json(sent.response))
}

pub(crate) fn channel_send_payload(
    state: &HubState,
    sent: &ChannelSendResponse,
) -> flock_core::Result<Value> {
    let mut payload = json!(sent);
    let response = &sent.response;
    if let Some(Value::Object(meta)) = crate::inbox::room_request_views(
        &state.store,
        &response.room_id,
        std::slice::from_ref(&response.message_id),
    )?
    .remove(&response.message_id)
    {
        payload
            .as_object_mut()
            .expect("send response is an object")
            .extend(meta);
    }
    Ok(payload)
}

pub async fn post_channel_message(
    State(state): State<Arc<HubState>>,
    role: Extension<AuthRole>,
    headers: HeaderMap,
    req: Json<ChannelSendRequest>,
) -> ApiResult<Value> {
    let Json(sent) = send_with_identity(State(state.clone()), role, headers, req).await?;
    Ok(Json(channel_send_payload(&state, &sent)?))
}

async fn send_with_identity(
    State(state): State<Arc<HubState>>,
    Extension(role): Extension<AuthRole>,
    headers: HeaderMap,
    Json(mut send): Json<ChannelSendRequest>,
) -> ApiResult<ChannelSendResponse> {
    let req = &mut send.request;
    let peer = peer_from_headers(&headers)?;
    match role {
        AuthRole::Federation => {
            return Err(FlockError::PermissionDenied(
                "federation credentials must use /api/v1/federation/* endpoints".into(),
            )
            .into());
        }
        AuthRole::Peer => {
            let raw = peer.ok_or_else(|| {
                FlockError::PermissionDenied("a valid x-flock-peer header is required".into())
            })?;
            let caller = registered_message_peer(&state, raw)?;
            if let Some(sender) = req.from_peer.as_deref()
                && sender != caller
                && registered_message_peer(&state, sender)? != caller
            {
                return Err(
                    FlockError::PermissionDenied("from_peer must match x-flock-peer".into()).into(),
                );
            }
            if let Some(session_id) = req.from_session.as_deref()
                && let Some(owner) = state.store.find_unique_peer_by_session(session_id, req.room_id.as_deref())?
                && owner != caller
            {
                return Err(FlockError::PermissionDenied(
                    "from_session owner must match x-flock-peer".into()
                ).into());
            }
            req.from_peer = Some(caller);
        }
        AuthRole::Admin => {
            let canonical_peer = |raw: &str| -> flock_core::Result<String> {
                if flock_core::normalize_peer_alias(raw).as_deref() == Some("human") {
                    return Ok("human".to_string());
                }
                registered_message_peer(&state, raw)
            };
            let header_peer = peer.map(canonical_peer).transpose()?;
            let sender = req.from_peer.as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(canonical_peer)
                .transpose()?;
            if let (Some(header), Some(sender)) = (&header_peer, &sender)
                && sender != header
            {
                return Err(FlockError::PermissionDenied(
                    "from_peer must match x-flock-peer".into(),
                ).into());
            }
            req.from_peer = sender.or(header_peer);
            if let Some(sid) = req.from_session.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                let owner = state.store.find_unique_peer_by_session(sid, req.room_id.as_deref())?
                    .ok_or_else(|| FlockError::PermissionDenied(format!(
                        "unknown from_session '{sid}' cannot be attributed to a peer"
                    )))?;
                let owner = registered_message_peer(&state, &owner)?;
                if req.from_peer.as_deref().is_some_and(|sender| sender != owner) {
                    return Err(FlockError::PermissionDenied(
                        "from_session owner must match the message sender".into(),
                    ).into());
                }
                req.from_peer = Some(owner);
            }
        }
    }
    let resp = validate_and_enqueue_channel(&state, send).await?;
    Ok(Json(resp))
}

#[derive(Debug, Deserialize)]
pub struct MessageSearchQuery {
    pub channel_id: Option<String>,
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
) -> ApiResult<Vec<Value>> {
    let limit = query.limit.unwrap_or(50).clamp(1, 200);
    let hits = state.store.search_messages_in_channel(
        &query.q,
        query.room_id.as_deref(),
        query.channel_id.as_deref(),
        limit,
    )?;
    let (messages, snippets): (Vec<_>, Vec<_>) = hits
        .into_iter()
        .map(|MessageSearchHit { message, snippet }| (message, snippet))
        .unzip();
    let messages = crate::inbox::format_room_messages(&state.store, &messages, None);
    Ok(Json(
        messages
            .into_iter()
            .zip(snippets)
            .map(|(message, snippet)| json!({ "message": message, "snippet": snippet }))
            .collect(),
    ))
}

#[derive(Debug, Deserialize)]
pub struct DeliveriesQuery {
    #[serde(default)]
    pub status: Option<DeliveryStatus>,
    #[serde(default)]
    pub peer: Option<String>,
    #[serde(default)]
    pub room_id: Option<String>,
    #[serde(default)]
    pub pending_only: Option<bool>,
    #[serde(default)]
    pub limit: Option<usize>,
}

pub async fn list_deliveries(
    Query(query): Query<DeliveriesQuery>,
    State(state): State<Arc<HubState>>,
) -> ApiResult<Vec<DeliveryRecord>> {
    let limit = query.limit.unwrap_or(200).clamp(1, 1000);
    let deliveries = state.store.list_deliveries_filtered(
        query.status,
        query.peer.as_deref(),
        query.room_id.as_deref(),
        query.pending_only.unwrap_or(false),
        limit,
    )?;
    Ok(Json(deliveries))
}

pub async fn cancel_delivery(
    Path(id): Path<String>,
    State(state): State<Arc<HubState>>,
) -> ApiResult<DeliveryRecord> {
    let _guard = state.lock_delivery_updates();
    let updated = state
        .store
        .cancel_delivery(&id)?
        .ok_or_else(|| FlockError::NotFound(format!("unknown delivery '{id}'")))?;
    state.broadcast_ui(WsUiEvent::DeliveryUpdated(updated.clone()));
    crate::queue::notify_origin_delivery_status(&state, &updated);
    state.queue_notify.notify_one();
    Ok(Json(updated))
}

pub async fn retry_delivery(
    Path(id): Path<String>,
    State(state): State<Arc<HubState>>,
) -> ApiResult<DeliveryRecord> {
    let _guard = state.lock_delivery_updates();
    let (delivery, retired) = state.store.retry_delivery_with_changes(&id)?;
    let updated = delivery.ok_or_else(|| FlockError::NotFound(format!("unknown delivery '{id}'")))?;
    for row in retired {
        state.broadcast_ui(WsUiEvent::DeliveryUpdated(row));
    }
    state.broadcast_ui(WsUiEvent::DeliveryUpdated(updated.clone()));
    state.queue_notify.notify_one();
    Ok(Json(updated))
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionGraphQueryPayload {
    pub operation: Option<String>,
    pub mode: Option<String>,
    pub query: Option<String>,
    #[serde(alias = "session_id")]
    pub session_id: Option<String>,
    pub seq: Option<i64>,
    #[serde(alias = "around_seq")]
    pub around_seq: Option<i64>,
    #[serde(alias = "start_seq")]
    pub start_seq: Option<i64>,
    #[serde(alias = "end_seq")]
    pub end_seq: Option<i64>,
    #[serde(alias = "window_turns")]
    pub window_turns: Option<usize>,
    #[serde(alias = "fold_tools")]
    pub fold_tools: Option<bool>,
    #[serde(alias = "max_chars")]
    pub max_chars: Option<usize>,
    pub limit: Option<usize>,
    pub offset: Option<usize>,
    #[serde(alias = "window_before")]
    pub window_before: Option<usize>,
    #[serde(alias = "window_after")]
    pub window_after: Option<usize>,
    pub depth: Option<usize>,
    pub workspace: Option<String>,
    pub source: Option<String>,
    pub sources: Option<Vec<String>>,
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
    #[serde(alias = "has_errors")]
    pub has_errors: Option<bool>,
    pub file: Option<String>,
    #[serde(alias = "before_seq")]
    pub before_seq: Option<i64>,
    #[serde(alias = "after_seq")]
    pub after_seq: Option<i64>,
    #[serde(default)]
    pub node: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
pub struct SessionGraphStatusQuery {
    #[serde(default)]
    pub node: Option<String>,
}

impl From<SessionGraphQueryPayload> for SessionGraphQuery {
    fn from(p: SessionGraphQueryPayload) -> Self {
        Self {
            operation: p.operation,
            mode: p.mode,
            query: p.query,
            session_id: p.session_id,
            seq: p.seq,
            around_seq: p.around_seq,
            start_seq: p.start_seq,
            end_seq: p.end_seq,
            before_seq: p.before_seq,
            window_turns: p.window_turns,
            fold_tools: p.fold_tools,
            max_chars: p.max_chars,
            limit: p.limit,
            offset: p.offset,
            window_before: p.window_before,
            window_after: p.window_after,
            depth: p.depth,
            workspace: p.workspace,
            source: p.source,
            file: p.file,
            has_errors: p.has_errors,
            since: p.since,
            until: p.until,
            kinds: p.kinds,
            dedupe_by_session: p.dedupe_by_session,
            max_snippet_chars: p.max_snippet_chars,
            force: p.force,
        }
    }
}

fn sg_request_error(err: FlockError) -> axum::response::ErrorResponse {
    match err {
        FlockError::InvalidRequest(msg) => invalid_sg(&msg).into(),
        other => HubHttpError(other).into(),
    }
}

type SgBody<T> = std::result::Result<Json<T>, JsonRejection>;

fn sg_body<T>(body: SgBody<T>) -> axum::response::Result<T> {
    match body {
        Ok(Json(req)) => Ok(req),
        Err(err) => {
            let status = if err.status() == StatusCode::PAYLOAD_TOO_LARGE {
                StatusCode::PAYLOAD_TOO_LARGE
            } else {
                StatusCode::BAD_REQUEST
            };
            Err((
                status,
                Json(json!({"code":"SESSIONGRAPH_INVALID_REQUEST", "retryable":false,
                    "error":"invalid sessiongraph request body"})),
            )
                .into())
        }
    }
}

fn invalid_sg(message: &str) -> SessionGraphFailure {
    SessionGraphFailure(SessionGraphError::InvalidRequest(message.to_owned()))
}

impl SessionGraphQueryPayload {
    fn validate(&self) -> axum::response::Result<()> {
        if let Some(text) = &self.query {
            if text.len() > 4096 {
                return Err((
                    StatusCode::PAYLOAD_TOO_LARGE,
                    Json(json!({"code":"SESSIONGRAPH_INVALID_REQUEST", "retryable":false,
                        "error":"query exceeds 4096 bytes"})),
                )
                    .into());
            }
            if flock_sessiongraph::tokenize::tokenize(text).len() > 48 {
                return Err(invalid_sg("query exceeds 48 tokens").into());
            }
        }
        if self.limit.is_some_and(|n| !(1..=200).contains(&n)) {
            return Err(invalid_sg("limit must be between 1 and 200").into());
        }
        // The HTTP session operation takes an inclusive startSeq. Never silently
        // drop an exclusive cursor or reinterpret it as an inclusive bound.
        if self.after_seq.is_some() {
            return Err(invalid_sg("afterSeq is unsupported here, use inclusive startSeq").into());
        }
        if self.before_seq.is_some_and(|seq| seq < 0) {
            return Err(invalid_sg("beforeSeq must be non-negative").into());
        }
        if self.max_chars.is_some_and(|n| !(1..=200_000).contains(&n)) {
            return Err(invalid_sg("max_chars must be between 1 and 200000").into());
        }
        if self.kinds.as_ref().is_some_and(|v| v.len() > SG_LIST_LIMIT) {
            return Err(invalid_sg("kinds exceeds 32 items").into());
        }
        if self.source.is_some() && self.sources.is_some() {
            return Err(invalid_sg("specify either source or sources").into());
        }
        Ok(())
    }
}

pub async fn sessiongraph_query(
    State(state): State<Arc<HubState>>,
    Extension(role): Extension<AuthRole>,
    body: SgBody<SessionGraphQueryPayload>,
) -> axum::response::Result<Json<Value>> {
    let mut req = sg_body(body)?;
    let operation = req
        .operation
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("search")
        .to_ascii_lowercase();
    SessionGraphCapability::for_query(&operation, req.mode.as_deref())
        .require(role)
        .map_err(HubHttpError::from)?;
    req.validate()?;
    let node = req.node.take();
    let sources = req
        .sources
        .take()
        .or_else(|| req.source.take().map(|s| vec![s]));
    if operation == "index" {
        let cfg = state.federation.config_snapshot().await;
        if let Some(target) = node.as_deref().map(str::trim).filter(|s| !s.is_empty())
            && !target.eq_ignore_ascii_case("local")
            && !target.eq_ignore_ascii_case(&cfg.node_id)
            && !target.eq_ignore_ascii_case(&cfg.display_name)
        {
            return Err(invalid_sg("index must target the local node").into());
        }
        let start = state
            .request_query_index(IndexRequest {
                sources,
                workspace_filter: req.workspace,
                session_filter: req.session_id,
                force: req.force.unwrap_or(false),
            })
            .map_err(sg_request_error)?;
        // Preserve the synchronous report contract for the winner. Contenders
        // return the actual owner immediately and never wait on another run.
        let started = start.task.is_some();
        let mut result = if let Some(task) = start.task {
            let report = task
                .await
                .map_err(|e| HubHttpError(FlockError::Internal(e.to_string())))?
                .map_err(HubHttpError::from)?;
            json!(report)
        } else {
            json!({})
        };
        result["operation"] = json!("index");
        result["run_id"] = json!(start.run_id);
        result["run_seq"] = json!(start.run_seq);
        result["started"] = json!(started);
        result["nodeId"] = json!("local");
        result["nodeName"] = json!(cfg.display_name);
        result["peerPrefix"] = json!("local");
        return Ok(Json(result));
    }
    if let Some(sources) = sources {
        let mut sources = state
            .normalize_sources(sources)
            .map_err(sg_request_error)?;
        if sources.len() != 1 {
            return Err(invalid_sg("this operation supports one source").into());
        }
        req.source = sources.pop();
    }
    req.operation = Some(operation);
    let res = state
        .federation
        .query_federated_sessiongraph(&state, req.into(), Some(query_node(node.as_deref())))
        .await
        .map_err(SessionGraphFailure)?;
    Ok(Json(res))
}

fn query_node(node: Option<&str>) -> &str {
    node.map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("local")
}

pub async fn sessiongraph_status(
    State(state): State<Arc<HubState>>,
    Extension(role): Extension<AuthRole>,
    Query(params): Query<SessionGraphStatusQuery>,
) -> axum::response::Result<Json<Value>> {
    SessionGraphCapability::Read.require(role).map_err(HubHttpError::from)?;
    let node = Some(query_node(params.node.as_deref()));
    let res = state
        .federation
        .query_federated_sessiongraph(
            &state,
            SessionGraphQuery {
                operation: Some("status".to_string()),
                ..Default::default()
            },
            node,
        )
        .await
        .map_err(SessionGraphFailure)?;
    Ok(Json(res))
}

pub async fn sessiongraph_setup(
    State(state): State<Arc<HubState>>,
    Extension(role): Extension<AuthRole>,
) -> ApiResult<SessionGraphSetupResponse> {
    SessionGraphCapability::Read.require(role)?;
    let cfg = state.load_sessiongraph_user_config();
    let snapshot = state.sessiongraph_snapshot();
    Ok(Json(SessionGraphSetupResponse {
        initialized: cfg.initialized,
        enabled_sources: cfg.enabled_sources,
        updated_at: cfg.updated_at,
        syncing: snapshot.syncing,
        progress: snapshot.progress,
    }))
}

pub async fn sessiongraph_discover(
    State(state): State<Arc<HubState>>,
    Extension(role): Extension<AuthRole>,
) -> ApiResult<Value> {
    SessionGraphCapability::Index.require(role)?;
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

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SyncPayload {
    sources: Vec<String>,
    #[serde(default)]
    force: bool,
    #[serde(alias = "saveSetup")]
    save_setup: Option<bool>,
}

pub async fn sessiongraph_sync(
    State(state): State<Arc<HubState>>,
    Extension(role): Extension<AuthRole>,
    body: SgBody<SyncPayload>,
) -> axum::response::Result<Json<Value>> {
    SessionGraphCapability::Index
        .require(role)
        .map_err(HubHttpError::from)?;
    let req = sg_body(body)?;
    let start = state
        .request_sync(SessionGraphSyncRequest {
            sources: req.sources,
            force: req.force,
            save_setup: req.save_setup.unwrap_or(true),
        })
        .map_err(HubHttpError::from)?;
    Ok(Json(json!({
        "run_id": start.run_id,
        "run_seq": start.run_seq,
        "started": start.task.is_some(),
    })))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CancelPayload {
    #[serde(default, alias = "runId", deserialize_with = "cancel_run_id")]
    run_id: Option<String>,
}

// An omitted ID preserves the legacy cancel-current request. An explicit
// null or blank ID must never silently become an unqualified cancellation.
fn cancel_run_id<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Option<String>, D::Error> {
    let id = String::deserialize(d)?;
    if id.trim().is_empty() {
        return Err(serde::de::Error::custom("empty run_id"));
    }
    Ok(Some(id))
}

pub async fn sessiongraph_cancel(
    State(state): State<Arc<HubState>>,
    Extension(role): Extension<AuthRole>,
    Query(query): Query<CancelPayload>,
    body: axum::body::Bytes,
) -> axum::response::Result<Json<Value>> {
    SessionGraphCapability::Index
        .require(role)
        .map_err(HubHttpError::from)?;
    let mut expected = query.run_id;
    if !body.is_empty() {
        // Serde also accepts positional arrays for structs, including [].
        if !body.trim_ascii_start().starts_with(b"{") {
            return Err(invalid_sg("expected a cancellation object").into());
        }
        let payload: CancelPayload =
            serde_json::from_slice(&body).map_err(|_| invalid_sg("invalid cancellation body"))?;
        if let Some(id) = payload.run_id {
            if expected.as_ref().is_some_and(|query_id| query_id != &id) {
                return Err(invalid_sg("conflicting run_id").into());
            }
            expected = Some(id);
        }
    }
    let (run_id, cancelled) = state.cancel_sessiongraph_sync(expected.as_deref());
    Ok(Json(json!({ "run_id": run_id, "cancelled": cancelled })))
}

pub async fn sessiongraph_sync_status(
    State(state): State<Arc<HubState>>,
    Extension(role): Extension<AuthRole>,
) -> ApiResult<Value> {
    SessionGraphCapability::Read.require(role)?;
    Ok(Json(json!(state.sessiongraph_snapshot())))
}

pub async fn control_pause(State(state): State<Arc<HubState>>) -> ApiResult<Value> {
    let _guard = state.lock_delivery_updates();
    for delivery in state.store.set_global_paused(true)? {
        state.broadcast_ui(WsUiEvent::DeliveryUpdated(delivery));
    }
    state.broadcast_ui(WsUiEvent::PauseChanged(flock_core::PauseChangedPayload {
        paused: true,
    }));
    state.queue_notify.notify_one();
    Ok(Json(json!({ "paused": true })))
}

pub async fn control_resume(State(state): State<Arc<HubState>>) -> ApiResult<Value> {
    let deliveries = {
        let _guard = state.lock_delivery_updates();
        let deliveries = state.store.set_global_paused(false)?;
        for delivery in &deliveries {
            state.broadcast_ui(WsUiEvent::DeliveryUpdated(delivery.clone()));
        }
        state.broadcast_ui(WsUiEvent::PauseChanged(flock_core::PauseChangedPayload {
            paused: false,
        }));
        deliveries
    };
    state.hub_inbox.notify_resumed(&state, &deliveries).await;
    state.queue_notify.notify_one();
    Ok(Json(json!({ "paused": false })))
}

#[derive(Debug, Default, Deserialize)]
pub struct SleepActionRequest {
    #[serde(default)]
    pub force: bool,
}

#[derive(Debug, Deserialize)]
pub struct SleepConfigRequest {
    pub idle_sleep_minutes: u32,
}

pub async fn get_sleep_status(State(state): State<Arc<HubState>>) -> ApiResult<SleepStatusPayload> {
    Ok(Json(state.sleep_status()))
}

pub async fn control_sleep(
    State(state): State<Arc<HubState>>,
    body: Option<Json<SleepActionRequest>>,
) -> ApiResult<SleepStatusPayload> {
    let force = body.map(|Json(b)| b.force).unwrap_or(false);
    let status = state.enter_sleep(force).await?;
    Ok(Json(status))
}

pub async fn control_wake(State(state): State<Arc<HubState>>) -> ApiResult<SleepStatusPayload> {
    let status = state.wake_from_sleep().await;
    Ok(Json(status))
}

pub async fn set_sleep_config(
    State(state): State<Arc<HubState>>,
    Json(body): Json<SleepConfigRequest>,
) -> ApiResult<SleepStatusPayload> {
    if body.idle_sleep_minutes > 1440 {
        return Err(FlockError::InvalidRequest(
            "idle_sleep_minutes must be between 0 and 1440".to_string(),
        )
        .into());
    }
    let status = state.set_idle_sleep_minutes(body.idle_sleep_minutes)?;
    Ok(Json(status))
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

// ============================================================================
// Unified MCP Gateway & Skill Library Routes
// ============================================================================

/// Only an absent header permits identity fallback. A supplied but ambiguous identity
/// must fail closed for both HTTP and MCP, even with admin credentials.
pub(crate) fn peer_from_headers(headers: &HeaderMap) -> flock_core::Result<Option<&str>> {
    let mut values = headers.get_all("x-flock-peer").iter();
    let Some(first) = values.next() else {
        return Ok(None);
    };
    let peer = first
        .to_str()
        .map_err(|_| FlockError::PermissionDenied("invalid x-flock-peer header bytes".into()))?
        .trim();
    // A proxy may combine duplicate fields into a comma-separated list.
    if values.next().is_some()
        || peer.trim_start_matches('@').is_empty()
        || peer.bytes().any(|b| b == b',' || b.is_ascii_whitespace())
    {
        return Err(FlockError::PermissionDenied(
            "x-flock-peer must be one non-empty peer id".into(),
        ));
    }
    Ok(Some(peer))
}

fn mcp_caller_peer(role: AuthRole, headers: &HeaderMap) -> flock_core::Result<Option<&str>> {
    let peer = peer_from_headers(headers)?;
    if role != AuthRole::Admin && peer.is_none() {
        return Err(FlockError::PermissionDenied(
            "a valid x-flock-peer header is required".into(),
        ));
    }
    Ok(peer)
}

pub async fn mcp_overview(State(state): State<Arc<HubState>>) -> ApiResult<Value> {
    let paths = state.asset_paths.clone();
    let runtime = state.mcp_hub.server_runtime_statuses().await;

    let (views, discovered) = tokio::task::spawn_blocking(move || {
        let lib = load_mcp_library(&paths)?;
        let cache = load_mcp_cache(&paths)?;
        let stash_path = paths.assets_stash_path();
        let stash: flock_assets::AssetsStashFile = if stash_path.is_file() {
            serde_json::from_slice(&std::fs::read(&stash_path)?).unwrap_or_default()
        } else {
            Default::default()
        };

        let mut views = Vec::with_capacity(lib.servers.len());
        for (id, srv) in lib.servers {
            let cached = cache.servers.get(&id);
            let rt = runtime.get(&id);
            let stashed_harnesses: Vec<String> = stash
                .mcp
                .iter()
                .filter(|e| e.server_id == id)
                .map(|e| e.harness.clone())
                .collect();
            let runtime_status = rt.map(|r| r.status.clone()).unwrap_or_else(|| {
                if cached.is_some() {
                    "cached".to_string()
                } else {
                    "idle".to_string()
                }
            });
            views.push(McpServerView {
                server: srv.masked(),
                tool_count: cached.map(|c| c.tools.len()).unwrap_or(0),
                tools_updated_at: cached.map(|c| c.updated_at),
                runtime_status,
                last_used_at: rt.and_then(|r| r.last_used_at),
                last_error: rt
                    .and_then(|r| r.last_error.clone())
                    .or_else(|| cached.and_then(|c| c.last_error.clone())),
                stashed_harnesses,
            });
        }
        let discovered = scan_unmanaged_mcps(&paths)?;
        Ok::<_, FlockError>((views, discovered))
    })
    .await
    .map_err(|e| FlockError::Internal(format!("mcp overview task failed: {e}")))??;

    Ok(Json(json!({
        "managed": views,
        "discovered": discovered,
    })))
}

#[derive(Debug, Deserialize)]
pub struct UpsertMcpRequest {
    pub id: String,
    #[serde(default)]
    pub description: Option<String>,
    pub transport: McpTransport,
    #[serde(default)]
    pub enabled_peers: std::collections::BTreeSet<String>,
    #[serde(default)]
    pub keep_alive: bool,
    #[serde(default = "default_idle_secs")]
    pub idle_timeout_secs: u64,
    #[serde(default = "default_call_secs")]
    pub call_timeout_secs: u64,
}

fn default_idle_secs() -> u64 {
    600
}

fn default_call_secs() -> u64 {
    60
}

pub async fn mcp_upsert_server(
    State(state): State<Arc<HubState>>,
    Json(req): Json<UpsertMcpRequest>,
) -> ApiResult<ManagedMcpServer> {
    let paths = state.asset_paths.clone();
    let id_for_disconnect = req.id.clone();
    let saved = tokio::task::spawn_blocking(move || {
        upsert_managed_mcp(
            &paths,
            ManagedMcpServer {
                id: req.id,
                scope: Default::default(),
                description: req.description,
                transport: req.transport,
                enabled_peers: req.enabled_peers,
                keep_alive: req.keep_alive,
                idle_timeout_secs: req.idle_timeout_secs,
                call_timeout_secs: req.call_timeout_secs,
                created_at: 0,
                updated_at: 0,
            },
        )
    })
    .await
    .map_err(|e| FlockError::Internal(format!("upsert mcp task failed: {e}")))??;
    // Disconnect cached pool entry so updated transport/env/keep_alive takes effect cleanly,
    // then refresh tool cache synchronously (bounded timeout, best-effort) so UI stays up-to-date.
    let _ = state.mcp_hub.disconnect_server(&id_for_disconnect).await;
    best_effort_refresh_mcp_tools(&state.mcp_hub, &id_for_disconnect).await;
    Ok(Json(saved.masked()))
}

async fn best_effort_refresh_mcp_tools(hub: &crate::mcp_hub::McpHubRuntime, server_id: &str) {
    // Let the SSE handshake report its own timeout before cancelling the refresh.
    let budget = crate::mcp_hub::SSE_HANDSHAKE_TIMEOUT + Duration::from_secs(5);
    let _ = tokio::time::timeout(budget, hub.refresh_server_tools(server_id)).await;
}

pub async fn mcp_delete_server(
    Path(id): Path<String>,
    State(state): State<Arc<HubState>>,
) -> ApiResult<Value> {
    let _ = state.mcp_hub.disconnect_server(&id).await;
    let paths = state.asset_paths.clone();
    let id_clone = id.clone();
    let deleted = tokio::task::spawn_blocking(move || delete_managed_mcp(&paths, &id_clone))
        .await
        .map_err(|e| FlockError::Internal(format!("delete mcp task failed: {e}")))??;
    if !deleted {
        return Err(FlockError::NotFound(format!("managed MCP server `{id}` not found")).into());
    }
    Ok(Json(json!({ "deleted": true, "id": id })))
}

#[derive(Debug, Deserialize)]
pub struct SetPeersBody {
    pub enabled_peers: std::collections::BTreeSet<String>,
}

pub async fn mcp_set_peers(
    Path(id): Path<String>,
    State(state): State<Arc<HubState>>,
    Json(body): Json<SetPeersBody>,
) -> ApiResult<ManagedMcpServer> {
    let paths = state.asset_paths.clone();
    let server_id = id.clone();
    let saved = tokio::task::spawn_blocking(move || set_mcp_peers(&paths, &id, body.enabled_peers))
        .await
        .map_err(|e| FlockError::Internal(format!("set mcp peers task failed: {e}")))??;
    if !saved.enabled_peers.is_empty() {
        best_effort_refresh_mcp_tools(&state.mcp_hub, &server_id).await;
    }
    Ok(Json(saved.masked()))
}

pub async fn mcp_refresh_server(
    Path(id): Path<String>,
    State(state): State<Arc<HubState>>,
) -> ApiResult<Value> {
    let tools = state.mcp_hub.refresh_server_tools(&id).await?;
    Ok(Json(json!({
        "server": id,
        "tools": tools,
    })))
}

pub async fn mcp_disconnect_server(
    Path(id): Path<String>,
    State(state): State<Arc<HubState>>,
) -> ApiResult<Value> {
    let disconnected = state.mcp_hub.disconnect_server(&id).await?;
    Ok(Json(json!({
        "server": id,
        "disconnected": disconnected,
    })))
}

pub async fn mcp_adopt(
    State(state): State<Arc<HubState>>,
    Json(req): Json<AdoptMcpRequest>,
) -> ApiResult<AssetMutationResult> {
    let paths = state.asset_paths.clone();
    let server_id = req.server_id.clone();
    let is_dry_run = req.dry_run;
    let res = tokio::task::spawn_blocking(move || adopt_mcp(&paths, req))
        .await
        .map_err(|e| FlockError::Internal(format!("adopt mcp task failed: {e}")))??;
    if !is_dry_run {
        best_effort_refresh_mcp_tools(&state.mcp_hub, &server_id).await;
    }
    Ok(Json(res))
}

pub async fn mcp_rollback(
    State(state): State<Arc<HubState>>,
    Json(req): Json<RollbackMcpRequest>,
) -> ApiResult<AssetMutationResult> {
    let paths = state.asset_paths.clone();
    let res = tokio::task::spawn_blocking(move || rollback_mcp(&paths, req))
        .await
        .map_err(|e| FlockError::Internal(format!("rollback mcp task failed: {e}")))??;
    Ok(Json(res))
}

#[derive(Debug, Deserialize)]
pub struct McpToolsListBody {
    #[serde(default)]
    pub server: Option<String>,
    #[serde(default)]
    pub query: Option<String>,
}

pub async fn mcp_tools_list(
    State(state): State<Arc<HubState>>,
    Extension(role): Extension<AuthRole>,
    headers: HeaderMap,
    Json(body): Json<McpToolsListBody>,
) -> ApiResult<Value> {
    let peer = mcp_caller_peer(role, &headers)?;
    let val = state
        .mcp_hub
        .list_tools_for_peer(peer, body.server.as_deref(), body.query.as_deref())
        .await?;
    Ok(Json(val))
}

#[derive(Debug, Deserialize)]
pub struct McpToolsSchemaBody {
    pub server: String,
    pub tool: String,
}

pub async fn mcp_tools_schema(
    State(state): State<Arc<HubState>>,
    Extension(role): Extension<AuthRole>,
    headers: HeaderMap,
    Json(body): Json<McpToolsSchemaBody>,
) -> ApiResult<Value> {
    let peer = mcp_caller_peer(role, &headers)?;
    let val = state
        .mcp_hub
        .get_tool_schema_for_peer(peer, &body.server, &body.tool)
        .await?;
    Ok(Json(val))
}

#[derive(Debug, Deserialize)]
pub struct McpToolsCallBody {
    pub server: String,
    pub tool: String,
    #[serde(default)]
    pub arguments: Value,
}

pub async fn mcp_tools_call(
    State(state): State<Arc<HubState>>,
    Extension(role): Extension<AuthRole>,
    headers: HeaderMap,
    Json(body): Json<McpToolsCallBody>,
) -> ApiResult<Value> {
    let peer = mcp_caller_peer(role, &headers)?;
    let val = state
        .mcp_hub
        .call_tool_for_peer(peer, &body.server, &body.tool, body.arguments)
        .await?;
    Ok(Json(val))
}

pub async fn skills_overview(State(state): State<Arc<HubState>>) -> ApiResult<Value> {
    let paths = state.asset_paths.clone();
    let (managed, discovered) = tokio::task::spawn_blocking(move || {
        let lib = load_skill_library(&paths)?;
        let stash_path = paths.assets_stash_path();
        let stash: flock_assets::AssetsStashFile = if stash_path.is_file() {
            serde_json::from_slice(&std::fs::read(&stash_path)?).unwrap_or_default()
        } else {
            Default::default()
        };
        let mut managed: Vec<ManagedSkill> = lib
            .skills
            .into_values()
            .map(|mut sk| {
                sk.stashed_harnesses = stash
                    .skills
                    .iter()
                    .filter(|e| e.skill_id == sk.id)
                    .map(|e| e.harness.clone())
                    .collect();
                sk
            })
            .collect();
        managed.sort_by(|a, b| a.id.cmp(&b.id));
        let discovered = scan_unmanaged_skills(&paths)?;
        Ok::<_, FlockError>((managed, discovered))
    })
    .await
    .map_err(|e| FlockError::Internal(format!("skills overview task failed: {e}")))??;

    Ok(Json(json!({
        "managed": managed,
        "discovered": discovered,
    })))
}

pub async fn skill_read_content(
    Path(id): Path<String>,
    State(state): State<Arc<HubState>>,
) -> ApiResult<Value> {
    let paths = state.asset_paths.clone();
    let id_clone = id.clone();
    let content = tokio::task::spawn_blocking(move || read_skill_content(&paths, &id_clone))
        .await
        .map_err(|e| FlockError::Internal(format!("read skill content task failed: {e}")))??;
    Ok(Json(json!({
        "id": id,
        "content": content,
    })))
}

#[derive(Debug, Deserialize)]
pub struct UpsertSkillBody {
    pub id: String,
    pub content: String,
    #[serde(default)]
    pub enabled_peers: std::collections::BTreeSet<String>,
}

pub async fn skill_upsert(
    State(state): State<Arc<HubState>>,
    Json(body): Json<UpsertSkillBody>,
) -> ApiResult<ManagedSkill> {
    let paths = state.asset_paths.clone();
    let saved = tokio::task::spawn_blocking(move || {
        create_or_update_skill(&paths, &body.id, &body.content, body.enabled_peers)
    })
    .await
    .map_err(|e| FlockError::Internal(format!("upsert skill task failed: {e}")))??;
    Ok(Json(saved))
}

#[derive(Debug, Deserialize)]
pub struct ImportSkillBody {
    pub source_path: String,
    #[serde(default)]
    pub id: Option<String>,
    #[serde(default)]
    pub enabled_peers: std::collections::BTreeSet<String>,
}

pub async fn skill_import(
    State(state): State<Arc<HubState>>,
    Json(body): Json<ImportSkillBody>,
) -> ApiResult<ManagedSkill> {
    let paths = state.asset_paths.clone();
    let saved = tokio::task::spawn_blocking(move || {
        import_skill_from_path(
            &paths,
            std::path::Path::new(&body.source_path),
            body.id.as_deref(),
            body.enabled_peers,
        )
    })
    .await
    .map_err(|e| FlockError::Internal(format!("import skill task failed: {e}")))??;
    Ok(Json(saved))
}

pub async fn skill_delete(
    Path(id): Path<String>,
    State(state): State<Arc<HubState>>,
) -> ApiResult<Value> {
    let paths = state.asset_paths.clone();
    let id_clone = id.clone();
    let deleted = tokio::task::spawn_blocking(move || delete_skill(&paths, &id_clone))
        .await
        .map_err(|e| FlockError::Internal(format!("delete skill task failed: {e}")))??;
    if !deleted {
        return Err(FlockError::NotFound(format!("managed skill `{id}` not found")).into());
    }
    Ok(Json(json!({ "deleted": true, "id": id })))
}

pub async fn skill_set_peers(
    Path(id): Path<String>,
    State(state): State<Arc<HubState>>,
    Json(body): Json<SetPeersBody>,
) -> ApiResult<ManagedSkill> {
    let paths = state.asset_paths.clone();
    let saved =
        tokio::task::spawn_blocking(move || set_skill_peers(&paths, &id, body.enabled_peers))
            .await
            .map_err(|e| FlockError::Internal(format!("set skill peers task failed: {e}")))??;
    Ok(Json(saved))
}

pub async fn skill_adopt(
    State(state): State<Arc<HubState>>,
    Json(req): Json<AdoptSkillRequest>,
) -> ApiResult<AssetMutationResult> {
    let paths = state.asset_paths.clone();
    let res = tokio::task::spawn_blocking(move || adopt_skill(&paths, req))
        .await
        .map_err(|e| FlockError::Internal(format!("adopt skill task failed: {e}")))??;
    Ok(Json(res))
}

pub async fn skill_rollback(
    State(state): State<Arc<HubState>>,
    Json(req): Json<RollbackSkillRequest>,
) -> ApiResult<AssetMutationResult> {
    let paths = state.asset_paths.clone();
    let res = tokio::task::spawn_blocking(move || rollback_skill(&paths, req))
        .await
        .map_err(|e| FlockError::Internal(format!("rollback skill task failed: {e}")))??;
    Ok(Json(res))
}

pub async fn assets_list_sources(State(state): State<Arc<HubState>>) -> ApiResult<Value> {
    let paths = state.asset_paths.clone();
    let sources = tokio::task::spawn_blocking(move || list_external_sources(&paths))
        .await
        .map_err(|e| FlockError::Internal(format!("list asset sources task failed: {e}")))??;
    Ok(Json(json!({ "sources": sources })))
}

#[derive(Debug, Deserialize)]
pub struct AddAssetSourceBody {
    pub kind: String,
    pub label: String,
    pub path: String,
}

pub async fn assets_add_source(
    State(state): State<Arc<HubState>>,
    Json(body): Json<AddAssetSourceBody>,
) -> ApiResult<CustomAssetSource> {
    let paths = state.asset_paths.clone();
    let saved = tokio::task::spawn_blocking(move || {
        add_custom_source(&paths, &body.kind, &body.label, &body.path)
    })
    .await
    .map_err(|e| FlockError::Internal(format!("add asset source task failed: {e}")))??;
    Ok(Json(saved))
}

pub async fn assets_remove_source(
    Path((kind, id)): Path<(String, String)>,
    State(state): State<Arc<HubState>>,
) -> ApiResult<Value> {
    let paths = state.asset_paths.clone();
    let id_clone = id.clone();
    let kind_clone = kind.clone();
    let deleted =
        tokio::task::spawn_blocking(move || remove_custom_source(&paths, &kind_clone, &id_clone))
            .await
            .map_err(|e| FlockError::Internal(format!("remove asset source task failed: {e}")))??;
    if !deleted {
        return Err(FlockError::NotFound(format!("custom {kind} source `{id}` not found")).into());
    }
    Ok(Json(json!({ "deleted": true, "kind": kind, "id": id })))
}

#[derive(Debug, Deserialize)]
pub struct ListGoalsQuery {
    #[serde(default)]
    pub status: Option<String>,
    #[serde(default)]
    pub limit: Option<usize>,
    #[serde(default)]
    pub offset: Option<usize>,
}

#[derive(Debug, Deserialize)]
pub struct ListGoalEventsQuery {
    #[serde(default)]
    pub limit: Option<usize>,
    #[serde(default)]
    pub offset: Option<usize>,
}

fn extract_caller_identity(
    state: &HubState,
    auth_role: AuthRole,
    headers: &HeaderMap,
    body_peer_hint: Option<&str>,
) -> Result<CallerIdentity, FlockError> {
    let header_raw = headers
        .get("x-flock-peer")
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|s| !s.is_empty());

    match auth_role {
        AuthRole::Admin => {
            if let Some(raw) = header_raw {
                if raw.eq_ignore_ascii_case("human") {
                    return Ok(CallerIdentity::Human);
                }
                let resolved = state
                    .store
                    .resolve_peer(raw)?
                    .map(|p| p.id)
                    .unwrap_or_else(|| raw.to_string());
                Ok(CallerIdentity::Peer(resolved))
            } else {
                Ok(CallerIdentity::Human)
            }
        }
        AuthRole::Peer => {
            if let Some(raw) = header_raw {
                if raw.eq_ignore_ascii_case("human") {
                    return Err(FlockError::PermissionDenied(
                        "peer credentials cannot claim human identity".to_string(),
                    ));
                }
                let resolved = state
                    .store
                    .resolve_peer(raw)?
                    .map(|p| p.id)
                    .unwrap_or_else(|| raw.to_string());
                return Ok(CallerIdentity::Peer(resolved));
            }
            if let Some(hint) = body_peer_hint.map(str::trim).filter(|s| !s.is_empty()) {
                if hint.eq_ignore_ascii_case("human") {
                    return Err(FlockError::PermissionDenied(
                        "peer credentials cannot claim human identity".to_string(),
                    ));
                }
                let resolved = state
                    .store
                    .resolve_peer(hint)?
                    .map(|p| p.id)
                    .unwrap_or_else(|| hint.to_string());
                return Ok(CallerIdentity::Peer(resolved));
            }
            Err(FlockError::PermissionDenied(
                "peer identity required: send x-flock-peer header (peer credentials cannot default to human)"
                    .to_string(),
            ))
        }
        AuthRole::Federation => Err(FlockError::PermissionDenied(
            "federation credentials must use /api/v1/federation/* endpoints".to_string(),
        )),
    }
}

pub async fn list_goals(
    Query(q): Query<ListGoalsQuery>,
    State(state): State<Arc<HubState>>,
) -> ApiResult<Vec<GoalDetail>> {
    let filter = match q.status.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        Some(raw) => Some(GoalStatus::parse_str(raw).ok_or_else(|| {
            FlockError::InvalidRequest(format!("invalid goal status filter '{raw}'"))
        })?),
        None => None,
    };
    let goals = state
        .store
        .list_goal_details_paged(filter, q.limit, q.offset)?;
    Ok(Json(goals))
}

pub async fn get_goal(
    Path(id): Path<String>,
    State(state): State<Arc<HubState>>,
) -> ApiResult<GoalDetail> {
    let detail = state
        .store
        .get_goal_detail(&id)?
        .ok_or_else(|| FlockError::NotFound(format!("unknown goal '{id}'")))?;
    Ok(Json(detail))
}

pub async fn list_goal_events(
    Path(id): Path<String>,
    Query(q): Query<ListGoalEventsQuery>,
    State(state): State<Arc<HubState>>,
) -> ApiResult<GoalEventsPage> {
    let limit = q.limit.unwrap_or(50).clamp(1, 200);
    let offset = q.offset.unwrap_or(0);
    let Some((events, total)) = state.store.list_goal_events(&id, limit, offset)? else {
        return Err(FlockError::NotFound(format!("unknown goal '{id}'")).into());
    };
    let has_more = offset.saturating_add(events.len()) < total;
    Ok(Json(GoalEventsPage {
        goal_id: id,
        events,
        total,
        limit,
        offset,
        has_more,
    }))
}

pub async fn create_room_goal(
    Path(id): Path<String>,
    State(state): State<Arc<HubState>>,
    Extension(auth_role): Extension<AuthRole>,
    headers: HeaderMap,
    Json(req): Json<crate::goal::CreateRoomGoalRequest>,
) -> ApiResult<GoalDetail> {
    let caller = extract_caller_identity(&state, auth_role, &headers, req.goal.from_peer.as_deref())?;
    if !caller.is_human() {
        return Err(FlockError::PermissionDenied("only a human may attach a room goal".into()).into());
    }
    Ok(Json(crate::goal::create_room_goal(&state, &id, req).await?))
}

pub async fn create_goal(
    State(state): State<Arc<HubState>>,
    Extension(auth_role): Extension<AuthRole>,
    headers: HeaderMap,
    Json(req): Json<CreateGoalRequest>,
) -> ApiResult<GoalDetail> {
    let caller = extract_caller_identity(&state, auth_role, &headers, req.from_peer.as_deref())?;
    let detail = crate::goal::validate_and_create_goal(&state, &caller, req).await?;
    Ok(Json(detail))
}

pub async fn control_goal(
    Path(id): Path<String>,
    State(state): State<Arc<HubState>>,
    Extension(auth_role): Extension<AuthRole>,
    headers: HeaderMap,
    Json(req): Json<GoalControlRequest>,
) -> ApiResult<GoalDetail> {
    let caller = extract_caller_identity(&state, auth_role, &headers, req.from_peer.as_deref())?;
    let detail = crate::goal::control_goal_with_receipt(&state, &caller, &id, req, true).await?;
    Ok(Json(detail))
}

pub async fn delete_goal(
    Path(id): Path<String>,
    State(state): State<Arc<HubState>>,
    Extension(auth_role): Extension<AuthRole>,
    headers: HeaderMap,
) -> ApiResult<serde_json::Value> {
    let caller = extract_caller_identity(&state, auth_role, &headers, None)?;
    crate::goal::handle_delete_goal(&state, &caller, &id).await?;
    Ok(Json(serde_json::json!({ "deleted": true, "id": id })))
}

pub async fn report_goal_task(
    Path(task_id): Path<String>,
    State(state): State<Arc<HubState>>,
    Extension(auth_role): Extension<AuthRole>,
    headers: HeaderMap,
    Json(req): Json<GoalTaskReportRequest>,
) -> ApiResult<GoalDetail> {
    let caller = extract_caller_identity(&state, auth_role, &headers, req.from_peer.as_deref())?;
    let detail = crate::goal::handle_task_report(&state, &caller, &task_id, req).await?;
    Ok(Json(detail))
}

pub async fn report_goal_task_with_goal(
    Path((goal_id, task_id)): Path<(String, String)>,
    State(state): State<Arc<HubState>>,
    Extension(auth_role): Extension<AuthRole>,
    headers: HeaderMap,
    Json(req): Json<GoalTaskReportRequest>,
) -> ApiResult<GoalDetail> {
    let task = state
        .store
        .get_goal_task(crate::goal::local_task_id(&task_id))?
        .ok_or_else(|| FlockError::NotFound(format!("unknown goal task '{task_id}'")))?;
    if task.goal_id != goal_id {
        return Err(FlockError::InvalidRequest(format!(
            "task '{task_id}' does not belong to goal '{goal_id}'"
        ))
        .into());
    }
    let caller = extract_caller_identity(&state, auth_role, &headers, req.from_peer.as_deref())?;
    let detail = crate::goal::handle_task_report(&state, &caller, &task_id, req).await?;
    Ok(Json(detail))
}

#[derive(Debug, Deserialize)]
pub struct CommandLogsQuery {
    #[serde(default)]
    pub limit: Option<usize>,
    #[serde(default)]
    pub before_seq: Option<i64>,
    #[serde(default)]
    pub query: Option<String>,
    #[serde(default)]
    pub command: Option<String>,
    #[serde(default)]
    pub source: Option<String>,
    #[serde(default)]
    pub ok: Option<bool>,
}

pub async fn list_command_logs(
    State(state): State<Arc<HubState>>,
    Query(q): Query<CommandLogsQuery>,
) -> ApiResult<CommandLogsResponse> {
    let filter = CommandLogFilter {
        limit: q.limit.unwrap_or(200),
        before_seq: q.before_seq,
        query: q.query,
        command: q.command,
        source: q.source,
        ok: q.ok,
    };
    let store = state.command_log_store.clone();
    let resp = tokio::task::spawn_blocking(move || store.list(&filter))
        .await
        .map_err(|e| FlockError::Internal(format!("command log task panicked: {e}")))??;
    Ok(Json(resp))
}

pub async fn clear_command_logs(State(state): State<Arc<HubState>>) -> ApiResult<Value> {
    let store = state.command_log_store.clone();
    tokio::task::spawn_blocking(move || store.clear())
        .await
        .map_err(|e| FlockError::Internal(format!("command log clear task panicked: {e}")))??;
    state.command_log_last_seq.store(0, Ordering::SeqCst);
    state.broadcast_ui(WsUiEvent::CommandLogsCleared);
    Ok(Json(json!({ "cleared": true })))
}

pub async fn list_timeline(
    State(state): State<Arc<HubState>>,
    Query(query): Query<flock_store::TimelineQuery>,
) -> ApiResult<flock_store::TimelinePage> {
    let store = state.command_log_store.clone();
    let page = tokio::task::spawn_blocking(move || store.timeline(&query))
        .await
        .map_err(|_| FlockError::Internal("timeline unavailable".into()))??;
    Ok(Json(page))
}

pub async fn clear_diagnostics(State(state): State<Arc<HubState>>) -> ApiResult<Value> {
    let store = state.command_log_store.clone();
    tokio::task::spawn_blocking(move || {
        flock_store::flush_diagnostics();
        store.clear_diagnostics()
    })
    .await
    .map_err(|_| FlockError::Internal("timeline clear failed".into()))??;
    Ok(Json(json!({ "cleared": true })))
}

pub async fn report_frontend(Json(report): Json<flock_store::FrontendReport>) -> StatusCode {
    flock_store::record_diagnostic(report.into_diagnostic());
    StatusCode::ACCEPTED
}

#[derive(Debug, Deserialize)]
pub struct DaemonLogsQuery {
    #[serde(default)]
    pub lines: Option<usize>,
    #[serde(default)]
    pub query: Option<String>,
}

pub async fn get_daemon_logs(
    State(state): State<Arc<HubState>>,
    Query(q): Query<DaemonLogsQuery>,
) -> ApiResult<DaemonLogsResponse> {
    let lines = q.lines.unwrap_or(200);
    let query = q.query;
    let path = state.daemon_log_path.clone();
    let resp = tokio::task::spawn_blocking(move || {
        read_daemon_log_tail_at(&path, lines, query.as_deref())
    })
    .await
    .map_err(|e| FlockError::Internal(format!("daemon log task panicked: {e}")))??;
    Ok(Json(resp))
}

#[derive(Debug, Default, Deserialize)]
pub struct ApprovalsQuery {
    #[serde(default)]
    pub status: Option<String>,
    #[serde(default)]
    pub room_id: Option<String>,
}

fn parse_approval_status_filter(raw: Option<&str>) -> std::result::Result<Option<RoomApprovalStatus>, FlockError> {
    let Some(s) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(None);
    };
    RoomApprovalStatus::parse_str(s)
        .map(Some)
        .ok_or_else(|| {
            FlockError::InvalidRequest(format!(
                "invalid approval status '{s}'; expected pending|approved|denied|expired"
            ))
        })
}

pub async fn list_approvals(
    State(state): State<Arc<HubState>>,
    Query(q): Query<ApprovalsQuery>,
) -> ApiResult<Vec<RoomApproval>> {
    let status = parse_approval_status_filter(q.status.as_deref())?;
    let approvals = state
        .store
        .list_approvals(q.room_id.as_deref(), status)?;
    Ok(Json(approvals))
}

pub async fn list_room_approvals(
    State(state): State<Arc<HubState>>,
    Path(room_id): Path<String>,
    Query(q): Query<ApprovalsQuery>,
) -> ApiResult<Vec<RoomApproval>> {
    let status = parse_approval_status_filter(q.status.as_deref())?;
    let approvals = state.store.list_room_approvals(&room_id, status)?;
    Ok(Json(approvals))
}

pub async fn resolve_approval(
    State(state): State<Arc<HubState>>,
    Path(id): Path<String>,
    Json(body): Json<ResolveRoomApprovalRequest>,
) -> ApiResult<RoomApproval> {
    let updated = state.approval_broker.resolve(
        &state.store,
        &state.ui_tx,
        &id,
        body.decision,
        body.note,
        body.scope,
    )?;
    Ok(Json(updated))
}

pub(crate) const MAX_ROOM_ATTACHMENT_BYTES: usize = 20 * 1024 * 1024;

#[derive(Debug, Deserialize)]
pub struct UploadRoomAttachmentRequest {
    pub name: String,
    #[serde(default)]
    pub mime_type: Option<String>,
    pub data_base64: String,
}

#[derive(Debug, serde::Serialize)]
pub struct UploadRoomAttachmentResponse {
    #[serde(flatten)]
    pub attachment: Attachment,
    pub preview_url: String,
    pub size_bytes: usize,
}

pub(crate) fn is_safe_path_segment(segment: &str) -> bool {
    !segment.is_empty()
        && segment != "."
        && segment != ".."
        && !segment.starts_with('.')
        && !segment.contains(['/', '\\', '\0'])
        && !segment.contains("..")
}

pub(crate) fn sanitize_attachment_filename(raw: &str) -> std::result::Result<String, FlockError> {
    let base = raw
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or("")
        .trim();
    if base.is_empty() || base == "." || base == ".." {
        return Err(FlockError::InvalidRequest(
            "attachment filename cannot be empty".to_string(),
        ));
    }
    let cleaned: String = base
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_') {
                c
            } else {
                '_'
            }
        })
        .collect();
    let trimmed = cleaned.trim_matches('.').trim_matches('_');
    let safe = if trimmed.is_empty() || trimmed.contains("..") {
        "attachment".to_string()
    } else if trimmed.len() > 120 {
        // Preserve short extension when truncating long names.
        if let Some((stem, ext)) = trimmed.rsplit_once('.')
            && !ext.is_empty()
            && ext.len() <= 16
        {
            let keep = 120usize.saturating_sub(ext.len() + 1);
            format!("{}.{}", &stem[..stem.len().min(keep)], ext)
        } else {
            trimmed[..120].to_string()
        }
    } else {
        trimmed.to_string()
    };
    if !is_safe_path_segment(&safe) {
        return Err(FlockError::InvalidRequest(
            "invalid attachment filename".to_string(),
        ));
    }
    Ok(safe)
}

fn strip_data_url_prefix(raw: &str) -> (Option<String>, &str) {
    let trimmed = raw.trim();
    if let Some(rest) = trimmed.strip_prefix("data:")
        && let Some((meta, data)) = rest.split_once(',')
        && meta.ends_with(";base64")
    {
        let mime = meta
            .strip_suffix(";base64")
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        return (mime, data);
    }
    (None, trimmed)
}

fn content_type_for_attachment(filename: &str) -> &'static str {
    let ext = filename
        .rsplit('.')
        .next()
        .map(|s| s.to_ascii_lowercase())
        .unwrap_or_default();
    match ext.as_str() {
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "bmp" => "image/bmp",
        "avif" => "image/avif",
        "pdf" => "application/pdf",
        "txt" | "log" | "md" | "markdown" | "csv" => "text/plain; charset=utf-8",
        "json" => "application/json; charset=utf-8",
        // Serve SVG / HTML as inert octet-stream (combined with X-Content-Type-Options: nosniff).
        _ => "application/octet-stream",
    }
}

pub async fn upload_room_attachment(
    State(state): State<Arc<HubState>>,
    Path(room_id): Path<String>,
    Json(body): Json<UploadRoomAttachmentRequest>,
) -> ApiResult<UploadRoomAttachmentResponse> {
    if !is_safe_path_segment(&room_id) {
        return Err(FlockError::InvalidRequest("invalid room_id".to_string()).into());
    }
    if state.store.get_room(&room_id)?.is_none() {
        return Err(FlockError::NotFound(format!("room '{room_id}' not found")).into());
    }
    let safe_name = sanitize_attachment_filename(&body.name)?;
    let (data_url_mime, b64_payload) = strip_data_url_prefix(&body.data_base64);
    let max_b64_len = (MAX_ROOM_ATTACHMENT_BYTES / 3 + 2) * 4 + 4096;
    if b64_payload.len() > max_b64_len {
        return Err(FlockError::InvalidRequest(format!(
            "attachment exceeds maximum size of {MAX_ROOM_ATTACHMENT_BYTES} bytes"
        ))
        .into());
    }
    let bytes = crate::workspace_sync::b64_decode(b64_payload)?;
    if bytes.len() > MAX_ROOM_ATTACHMENT_BYTES {
        return Err(FlockError::InvalidRequest(format!(
            "attachment exceeds maximum size of {MAX_ROOM_ATTACHMENT_BYTES} bytes"
        ))
        .into());
    }
    let stored_filename = format!("{}-{}", uuid::Uuid::new_v4(), safe_name);
    let room_dir = state
        .asset_paths
        .flock_home()
        .join("attachments")
        .join(&room_id);
    std::fs::create_dir_all(&room_dir).map_err(FlockError::Io)?;
    let file_path = room_dir.join(&stored_filename);
    std::fs::write(&file_path, &bytes).map_err(FlockError::Io)?;

    let mime_type = body
        .mime_type
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .or(data_url_mime)
        .or_else(|| {
            let inferred = content_type_for_attachment(&safe_name);
            (inferred != "application/octet-stream").then(|| inferred.to_string())
        });
    let uri = file_path.to_string_lossy().to_string();
    let preview_url = format!("/api/v1/attachments/{room_id}/{stored_filename}");
    Ok(Json(UploadRoomAttachmentResponse {
        attachment: Attachment {
            name: body.name.trim().to_string(),
            mime_type,
            uri: Some(uri),
            text: None,
        },
        preview_url,
        size_bytes: bytes.len(),
    }))
}

pub async fn get_room_attachment(
    State(state): State<Arc<HubState>>,
    Path((room_id, filename)): Path<(String, String)>,
) -> std::result::Result<axum::response::Response, HubHttpError> {
    use axum::http::header;
    use axum::response::IntoResponse;

    if !is_safe_path_segment(&room_id) || !is_safe_path_segment(&filename) {
        return Err(FlockError::InvalidRequest("invalid attachment path".to_string()).into());
    }
    let base_dir = state
        .asset_paths
        .flock_home()
        .join("attachments")
        .join(&room_id);
    let canonical_base = std::fs::canonicalize(&base_dir)
        .map_err(|_| FlockError::NotFound("attachment not found".to_string()))?;
    let target_path = base_dir.join(&filename);
    let canonical_target = std::fs::canonicalize(&target_path)
        .map_err(|_| FlockError::NotFound("attachment not found".to_string()))?;
    if !canonical_target.starts_with(&canonical_base) || !canonical_target.is_file() {
        return Err(FlockError::InvalidRequest("invalid attachment path".to_string()).into());
    }
    let bytes = std::fs::read(&canonical_target).map_err(FlockError::Io)?;
    let content_type = content_type_for_attachment(&filename);
    let mut headers = HeaderMap::new();
    headers.insert(
        header::CONTENT_TYPE,
        axum::http::HeaderValue::from_static(content_type),
    );
    headers.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        axum::http::HeaderValue::from_static("nosniff"),
    );
    Ok((StatusCode::OK, headers, bytes).into_response())
}

#[cfg(test)]
mod tests {
    use super::*;

    use crate::state::sessiongraph_tests::{fixture, serve, terminal};

    #[tokio::test]
    async fn sessiongraph_status_defaults_local_and_query_and_sync_enforce_bounds() {
        let (_dir, state) = fixture(|| {});
        let addr = serve(crate::build_router(state.clone())).await;
        let url = format!("http://{addr}/api/v1/sessiongraph");
        let client = reqwest::Client::new();
        for (input, suffix) in [
            (None, ""),
            (Some(""), "?node="),
            (Some(" local "), "?node=local"),
        ] {
            assert_eq!(query_node(input), "local");
            let response = client
                .get(format!("{url}/status{suffix}"))
                .send()
                .await
                .unwrap();
            assert_eq!(response.status(), StatusCode::OK);
            assert_eq!(response.json::<Value>().await.unwrap()["nodeId"], "local");
        }
        assert_eq!(query_node(Some(" all ")), "all");
        for body in [
            json!({"query":"a".repeat(4096), "limit":200, "max_chars":200_000}),
            json!({"query":"x ".repeat(48), "kinds":vec!["user";32], "maxChars":1}),
            json!({"query":"中".repeat(49)}),
        ] {
            let req: SessionGraphQueryPayload = serde_json::from_value(body).unwrap();
            req.validate().unwrap();
        }
        use StatusCode as Code;
        for (route, body, status) in [
            (
                "query",
                json!({"query":"a".repeat(4097)}),
                Code::PAYLOAD_TOO_LARGE,
            ),
            (
                "query",
                json!({"query":"é".repeat(2049)}),
                Code::PAYLOAD_TOO_LARGE,
            ),
            ("query", json!({"query":"x ".repeat(49)}), Code::BAD_REQUEST),
            ("query", json!({"query":"中".repeat(50)}), Code::BAD_REQUEST),
            ("query", json!({"limit":201}), Code::BAD_REQUEST),
            ("query", json!({"limit":-1}), Code::BAD_REQUEST),
            ("query", json!({"max_chars":0}), Code::BAD_REQUEST),
            ("query", json!({"maxChars":200001}), Code::BAD_REQUEST),
            ("query", json!({"kinds":vec!["user";33]}), Code::BAD_REQUEST),
            (
                "query",
                json!({"operation":"index","sources":vec!["test";33]}),
                Code::BAD_REQUEST,
            ),
            (
                "query",
                json!({"operation":"index","source":"unknown"}),
                Code::BAD_REQUEST,
            ),
            ("query", json!({"sources":["unknown"]}), Code::BAD_REQUEST),
            (
                "sync",
                json!({"sources":vec!["test";33]}),
                Code::BAD_REQUEST,
            ),
            (
                "sync",
                json!({"sources":["test","unknown"]}),
                Code::BAD_REQUEST,
            ),
            ("sync", json!({"sources":[" "]}), Code::BAD_REQUEST),
            ("sync", json!({"sources":[]}), Code::BAD_REQUEST),
            ("sync", json!({"sources":"test"}), Code::BAD_REQUEST),
        ] {
            let response = client
                .post(format!("{url}/{route}"))
                .json(&body)
                .send()
                .await
                .unwrap();
            assert_eq!(response.status(), status);
            assert!(response.json::<Value>().await.unwrap()["error"].is_string());
        }
        assert!(!state.sessiongraph_config_path.exists());
        assert_eq!(state.sessiongraph_snapshot().run_seq, 0);
        assert_eq!(
            state.normalize_sources(vec!["test".into(); 32]).unwrap(),
            ["test"]
        );
    }

    #[tokio::test]
    async fn sessiongraph_http_single_flight_and_cooperative_cancel_preserve_setup() {
        let (entered, ready) = tokio::sync::oneshot::channel();
        let (release, wait) = std::sync::mpsc::channel();
        let gate = std::sync::Mutex::new(Some((entered, wait)));
        let (_dir, state) = fixture(move || {
            if let Some((entered, wait)) = gate.lock().unwrap().take() {
                entered.send(()).unwrap();
                wait.recv_timeout(Duration::from_secs(10)).unwrap();
            }
        });
        let addr = serve(crate::build_router(state.clone())).await;
        let url = format!("http://{addr}/api/v1/sessiongraph");
        let client = reqwest::Client::new();
        let mut rx = state.ui_tx.subscribe();
        let start: Value = client
            .post(format!("{url}/sync"))
            .json(&json!({"sources":[" test ", "test"]}))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(start["started"], true);
        tokio::time::timeout(Duration::from_secs(5), ready)
            .await
            .unwrap()
            .unwrap();
        let snapshot = state.sessiongraph_snapshot();
        assert!(snapshot.syncing);
        let progress = snapshot.progress.unwrap();
        assert_eq!(progress.phase, "discovering");
        assert_eq!(progress.per_source.len(), 1);
        assert_eq!(start["run_id"], progress.run_id);
        let index = json!({"operation":"index", "source":"test"});
        let sync = json!({"sources":["dsh"]});
        let (a, b) = tokio::join!(
            client.post(format!("{url}/query")).json(&index).send(),
            client.post(format!("{url}/sync")).json(&sync).send(),
        );
        for response in [a, b] {
            let result: Value = response.unwrap().json().await.unwrap();
            assert_eq!(result["started"], false);
            assert_eq!(result["run_id"], start["run_id"]);
            assert_eq!(result["run_seq"], start["run_seq"]);
        }
        let invalid = client
            .post(format!("{url}/sync"))
            .json(&json!({"sources":["unknown"]}))
            .send()
            .await
            .unwrap();
        assert_eq!(invalid.status(), StatusCode::BAD_REQUEST);
        let cancel: Value = client
            .post(format!("{url}/sync/cancel"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(cancel["cancelled"], true);
        assert_eq!(cancel["run_id"], start["run_id"]);
        assert!(state.sessiongraph_snapshot().syncing);
        release.send(()).unwrap();
        let end = terminal(&mut rx).await;
        assert_eq!(end.phase, "error");
        assert!(end.error.unwrap().contains("cancelled"));
        assert!(!state.sessiongraph_snapshot().syncing);
        assert!(!state.sessiongraph_config_path.exists());
        assert!(!state.sessiongraph.index_path().exists());
        let report: Value = client
            .post(format!("{url}/query"))
            .json(&index)
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(report["started"], true);
        assert_eq!(report["sessions"], 0);
        assert_eq!(report["operation"], "index");
        assert_ne!(report["run_id"], start["run_id"]);
        assert!(!state.sessiongraph_config_path.exists());
    }

    #[test]
    fn sessiongraph_query_payload_supports_camel_and_snake_case_v5_fields() {
        let camel: SessionGraphQueryPayload = serde_json::from_value(json!({
            "operation": "session",
            "mode": "cards",
            "query": "hybrid recall",
            "sessionId": "sess-camel",
            "aroundSeq": 20,
            "startSeq": 10,
            "endSeq": 30,
            "windowTurns": 5,
            "foldTools": false,
            "maxChars": 4096,
            "node": "all"
        }))
        .expect("deserialize camelCase SessionGraphQueryPayload");
        assert_eq!(camel.node.as_deref(), Some("all"));
        let q_camel: SessionGraphQuery = camel.into();
        assert_eq!(q_camel.mode.as_deref(), Some("cards"));
        assert_eq!(q_camel.session_id.as_deref(), Some("sess-camel"));
        assert_eq!(q_camel.around_seq, Some(20));
        assert_eq!(q_camel.start_seq, Some(10));
        assert_eq!(q_camel.end_seq, Some(30));
        assert_eq!(q_camel.window_turns, Some(5));
        assert_eq!(q_camel.fold_tools, Some(false));
        assert_eq!(q_camel.max_chars, Some(4096));

        let snake: SessionGraphQueryPayload = serde_json::from_value(json!({
            "operation": "recall",
            "mode": "cards",
            "query": "hybrid recall",
            "session_id": "sess-snake",
            "around_seq": 42,
            "start_seq": 12,
            "end_seq": 88,
            "window_turns": 3,
            "fold_tools": true,
            "max_chars": 8000
        }))
        .expect("deserialize snake_case SessionGraphQueryPayload");
        let q_snake: SessionGraphQuery = snake.into();
        assert_eq!(q_snake.operation.as_deref(), Some("recall"));
        assert_eq!(q_snake.mode.as_deref(), Some("cards"));
        assert_eq!(q_snake.session_id.as_deref(), Some("sess-snake"));
        assert_eq!(q_snake.around_seq, Some(42));
        assert_eq!(q_snake.start_seq, Some(12));
        assert_eq!(q_snake.end_seq, Some(88));
        assert_eq!(q_snake.window_turns, Some(3));
        assert_eq!(q_snake.fold_tools, Some(true));
        assert_eq!(q_snake.max_chars, Some(8000));

        let v6_camel: SessionGraphQueryPayload = serde_json::from_value(json!({
            "operation": "recall",
            "query": "compile error",
            "hasErrors": true,
            "file": "src/main.rs",
            "beforeSeq": 77
        }))
        .expect("deserialize camelCase v6 SessionGraphQueryPayload");
        assert_eq!(v6_camel.has_errors, Some(true));
        assert_eq!(v6_camel.file.as_deref(), Some("src/main.rs"));
        assert_eq!(v6_camel.before_seq, Some(77));

        let v6_snake: SessionGraphQueryPayload = serde_json::from_value(json!({
            "operation": "session",
            "session_id": "sess-1",
            "has_errors": false,
            "file": "routes.rs",
            "before_seq": 19
        }))
        .expect("deserialize snake_case v6 SessionGraphQueryPayload");
        assert_eq!(v6_snake.has_errors, Some(false));
        assert_eq!(v6_snake.file.as_deref(), Some("routes.rs"));
        assert_eq!(v6_snake.before_seq, Some(19));

        let status_q: SessionGraphStatusQuery =
            serde_json::from_value(json!({ "node": "hub-win" })).unwrap();
        assert_eq!(status_q.node.as_deref(), Some("hub-win"));
        let status_empty: SessionGraphStatusQuery = serde_json::from_value(json!({})).unwrap();
        assert!(status_empty.node.is_none());
    }

    #[tokio::test]
    async fn room_approvals_http_list_and_resolve_roundtrip() {
        let (_dir, state) = fixture(|| {});
        let room = state
            .store
            .create_room(Some("appr-room"), &["chatgpt".into()], None, None)
            .unwrap();
        let addr = serve(crate::build_router(state.clone())).await;
        let client = reqwest::Client::new();
        let pending = RoomApproval {
            id: "appr-http-1".into(),
            room_id: room.id.clone(),
            peer_id: "chatgpt".into(),
            session_id: Some("s1".into()),
            source: flock_core::RoomApprovalSource::Mcp,
            kind: flock_core::RoomApprovalKind::Custom,
            title: "Confirm action".into(),
            detail: "Proceed?".into(),
            payload_json: None,
            status: RoomApprovalStatus::Pending,
            decision_note: None,
            scope: None,
            created_at: flock_core::now_unix_ms(),
            resolved_at: None,
        };
        let (_, waiter) = state
            .approval_broker
            .create_and_register(&state.store, &state.ui_tx, pending)
            .unwrap();

        let listed: Vec<RoomApproval> = client
            .get(format!("http://{addr}/api/v1/approvals?status=pending&room_id={}", room.id))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].id, "appr-http-1");

        let by_room: Vec<RoomApproval> = client
            .get(format!("http://{addr}/api/v1/rooms/{}/approvals", room.id))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(by_room.len(), 1);

        let resolved: RoomApproval = client
            .post(format!("http://{addr}/api/v1/approvals/appr-http-1/resolve"))
            .json(&json!({ "decision": "approve", "note": "ship it", "scope": "session" }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(resolved.status, RoomApprovalStatus::Approved);
        assert_eq!(resolved.decision_note.as_deref(), Some("ship it"));
        assert_eq!(resolved.scope, Some(flock_core::RoomApprovalScope::Session));

        let decision = waiter.await.unwrap();
        assert_eq!(decision.decision, flock_core::RoomApprovalDecision::Approve);
        assert_eq!(decision.scope, flock_core::RoomApprovalScope::Session);

        // Resolving again returns 400.
        let dup_status = client
            .post(format!("http://{addr}/api/v1/approvals/appr-http-1/resolve"))
            .json(&json!({ "decision": "deny" }))
            .send()
            .await
            .unwrap()
            .status();
        assert_eq!(dup_status, StatusCode::BAD_REQUEST);
    }

    #[tokio::test]
    async fn room_attachment_upload_preview_and_path_traversal_blocked() {
        let (_dir, state) = fixture(|| {});
        let room = state
            .store
            .create_room(Some("att-room"), &["chatgpt".into()], None, None)
            .unwrap();
        let addr = serve(crate::build_router(state.clone())).await;
        let client = reqwest::Client::new();

        // 1x1 PNG-like bytes encoded as base64 data URL.
        let payload_b64 = "data:image/png;base64,iVBORw0KGgo=";
        let resp = client
            .post(format!("http://{addr}/api/v1/rooms/{}/attachments", room.id))
            .json(&json!({
                "name": "../../evil/shot.png",
                "mime_type": "image/png",
                "data_base64": payload_b64
            }))
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let body: Value = resp.json().await.unwrap();
        let preview_url = body["preview_url"].as_str().unwrap().to_string();
        assert!(preview_url.starts_with(&format!("/api/v1/attachments/{}/", room.id)));
        assert!(!preview_url.contains(".."));
        assert!(body["uri"].as_str().unwrap().ends_with("shot.png"));

        let fetched = client
            .get(format!("http://{addr}{preview_url}"))
            .send()
            .await
            .unwrap();
        assert_eq!(fetched.status(), StatusCode::OK);
        assert_eq!(
            fetched.headers().get("content-type").and_then(|v| v.to_str().ok()),
            Some("image/png")
        );
        assert_eq!(
            fetched
                .headers()
                .get("x-content-type-options")
                .and_then(|v| v.to_str().ok()),
            Some("nosniff")
        );

        // Path traversal must be rejected with 400.
        for bad in [
            format!("/api/v1/attachments/{}/..%2Fsecret.txt", room.id),
            "/api/v1/attachments/..%2Fother/file.png".to_string(),
            format!("/api/v1/attachments/{}/.hidden.png", room.id),
        ] {
            let status = client
                .get(format!("http://{addr}{bad}"))
                .send()
                .await
                .unwrap()
                .status();
            assert_eq!(status, StatusCode::BAD_REQUEST, "expected 400 for {bad}");
        }
    }
}

// ---------------------------------------------------------------------------
// Optional module management routes (/api/v1/modules*)
// ---------------------------------------------------------------------------

fn parse_module_action_body(bytes: &[u8]) -> flock_core::Result<flock_core::ModuleActionRequest> {
    if bytes.iter().all(|b| b.is_ascii_whitespace()) {
        return Ok(flock_core::ModuleActionRequest::default());
    }
    serde_json::from_slice::<flock_core::ModuleActionRequest>(bytes)
        .map_err(|e| FlockError::InvalidRequest(format!("invalid module action JSON: {e}")))
}

pub async fn list_modules_route(
    State(state): State<Arc<HubState>>,
) -> ApiResult<Vec<flock_core::ModuleStatusSnapshot>> {
    Ok(Json(state.modules.list_statuses(&state).await))
}

pub async fn get_module_route(
    Path(id): Path<String>,
    State(state): State<Arc<HubState>>,
) -> ApiResult<flock_core::ModuleStatusSnapshot> {
    let module_id: flock_core::ModuleId = id.parse()?;
    Ok(Json(state.modules.status(&state, module_id).await))
}

pub async fn install_module_route(
    Path(id): Path<String>,
    State(state): State<Arc<HubState>>,
    body: axum::body::Bytes,
) -> ApiResult<flock_core::ModuleActionResponse> {
    let module_id: flock_core::ModuleId = id.parse()?;
    let req = parse_module_action_body(&body)?;
    Ok(Json(state.modules.install_module(&state, module_id, req).await?))
}

pub async fn uninstall_module_route(
    Path(id): Path<String>,
    State(state): State<Arc<HubState>>,
) -> ApiResult<flock_core::ModuleActionResponse> {
    let module_id: flock_core::ModuleId = id.parse()?;
    Ok(Json(state.modules.uninstall_module(&state, module_id).await?))
}

pub async fn update_module_route(
    Path(id): Path<String>,
    State(state): State<Arc<HubState>>,
    body: axum::body::Bytes,
) -> ApiResult<flock_core::ModuleActionResponse> {
    let module_id: flock_core::ModuleId = id.parse()?;
    let req = parse_module_action_body(&body)?;
    Ok(Json(state.modules.update_module(&state, module_id, req).await?))
}

pub async fn enable_module_route(
    Path(id): Path<String>,
    State(state): State<Arc<HubState>>,
) -> ApiResult<flock_core::ModuleStatusSnapshot> {
    let module_id: flock_core::ModuleId = id.parse()?;
    Ok(Json(state.modules.enable_module(&state, module_id).await?))
}

pub async fn disable_module_route(
    Path(id): Path<String>,
    State(state): State<Arc<HubState>>,
) -> ApiResult<flock_core::ModuleStatusSnapshot> {
    let module_id: flock_core::ModuleId = id.parse()?;
    Ok(Json(state.modules.disable_module(&state, module_id).await?))
}
