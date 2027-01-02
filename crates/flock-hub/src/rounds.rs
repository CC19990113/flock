//! Room-scoped claims and authority checks. No write takes caller identity from JSON.
use crate::auth::AuthRole;
use crate::error::HubHttpError;
use crate::routes::{ApiResult, peer_from_headers, registered_message_peer};
use crate::state::HubState;
use axum::{
    Extension, Json, Router,
    extract::{Path, State},
    http::{HeaderMap, StatusCode},
    response::{ErrorResponse, Result as ResponseResult},
    routing::{get, post},
};
use flock_core::{FlockError, RoomRound, RoomRoundDenial, normalize_peer_alias};
use flock_store::{ClaimRoundResult, RoomRoundWriteError};
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::sync::Arc;

const LOCAL_NODE: &str = "local";

pub(crate) fn router() -> Router<Arc<HubState>> {
    Router::new()
        .route("/api/v1/rooms/{id}/rounds/claim", post(claim))
        .route("/api/v1/rooms/{id}/rounds", get(list))
        .route("/api/v1/rooms/{id}/rounds/{round_id}", get(get_round))
        .route("/api/v1/rooms/{id}/rounds/{round_id}/close", post(close))
        .route(
            "/api/v1/rooms/{id}/rounds/{round_id}/summary-authorization",
            post(summary_authorization),
        )
}

fn caller(state: &HubState, role: AuthRole, headers: &HeaderMap) -> Result<String, HubHttpError> {
    if role == AuthRole::Federation {
        return Err(FlockError::PermissionDenied("local credentials required".into()).into());
    }
    if role == AuthRole::Admin && !headers.contains_key("x-flock-peer") {
        return Ok("human".into());
    }
    let raw = peer_from_headers(headers)?.ok_or_else(|| {
        FlockError::PermissionDenied("a valid x-flock-peer header is required".into())
    })?;
    if role == AuthRole::Admin && raw.eq_ignore_ascii_case("human") {
        return Ok("human".into());
    }
    Ok(registered_message_peer(state, raw)?)
}

fn write_error(err: RoomRoundWriteError) -> ErrorResponse {
    match err {
        RoomRoundWriteError::Store(err) => HubHttpError(err).into(),
        RoomRoundWriteError::Denied(reason @ RoomRoundDenial::ProposalOnly) => {
            HubHttpError(FlockError::PermissionDenied(reason.to_string())).into()
        }
        RoomRoundWriteError::Denied(reason) => (
            StatusCode::CONFLICT,
            Json(json!({"error": reason.to_string()})),
        )
            .into(),
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ClaimRequest {
    root_id: String,
    topic: String,
    participants: Vec<(String, String)>,
    coordinator_peer: Option<String>,
}

impl ClaimRequest {
    /// The unqualified coordinator and `local` participants use this Hub's
    /// registry. Remote peer IDs are opaque, even if they match a local alias.
    fn resolve_local_aliases(
        &mut self,
        state: &HubState,
        local_node: &str,
    ) -> flock_core::Result<()> {
        // One registry snapshot per claim, not a database scan per participant.
        let peers = state.store.list_peers()?;
        let mut ids = HashMap::new();
        for peer in &peers {
            for alias in peer.aliases.iter().filter_map(|a| normalize_peer_alias(a)) {
                ids.entry(alias).or_insert(&peer.id);
            }
            // Canonical IDs take precedence over aliases, as in resolve_peer.
            ids.insert(peer.id.to_ascii_lowercase(), &peer.id);
        }
        let resolve = |raw: &mut String| {
            if let Some(id) = normalize_peer_alias(raw).and_then(|name| ids.get(&name)) {
                raw.clone_from(id);
            }
        };
        if let Some(coordinator) = &mut self.coordinator_peer {
            resolve(coordinator);
        }
        for (node, peer) in &mut self.participants {
            if node.trim() == LOCAL_NODE || node.trim() == local_node {
                // Never serialize a host-relative placeholder across hubs.
                *node = local_node.to_owned();
                resolve(peer);
            }
        }
        Ok(())
    }
}

async fn claim(
    State(state): State<Arc<HubState>>,
    Path(room_id): Path<String>,
    Extension(role): Extension<AuthRole>,
    headers: HeaderMap,
    Json(mut req): Json<ClaimRequest>,
) -> ApiResult<ClaimRoundResult> {
    let caller = caller(&state, role, &headers)?;
    let local_node = state.federation.config_snapshot().await.node_id;
    req.resolve_local_aliases(&state, &local_node)?;
    let room = state
        .store
        .get_room(&room_id)?
        .ok_or_else(|| FlockError::NotFound(format!("unknown room '{room_id}'")))?;
    // Legacy unconfigured rooms allowed explicit claims before membership
    // was set. In an established room a claim cannot enlarge that boundary.
    if !room.members.is_empty()
        && req.participants.iter().any(|(node, peer)| {
            node == &local_node
                && peer != "human"
                && !room
                    .members
                    .iter()
                    .any(|member| member.eq_ignore_ascii_case(peer))
        })
    {
        return Err(FlockError::PermissionDenied("round requires room membership".into()).into());
    }
    let coordinator = req.coordinator_peer.as_deref().unwrap_or(&caller).trim();
    if coordinator.is_empty() {
        return Err(FlockError::InvalidRequest("coordinator_peer cannot be empty".into()).into());
    }
    if coordinator != "human"
        && !req
            .participants
            .iter()
            .any(|(node, peer)| node == &local_node && peer.trim() == coordinator)
    {
        return Err(
            FlockError::PermissionDenied("coordinator must participate locally".into()).into(),
        );
    }
    if caller != "human"
        && (coordinator != caller
            || !req
                .participants
                .iter()
                .any(|(node, peer)| node == &local_node && peer.trim() == caller))
    {
        return Err(FlockError::PermissionDenied(
            "a peer can only claim a round as a participating coordinator".into(),
        )
        .into());
    }
    Ok(Json(state.store.claim_room_round(
        &room_id,
        &req.root_id,
        &req.topic,
        &req.participants,
        coordinator,
    )?))
}

async fn list(
    State(state): State<Arc<HubState>>,
    Path(room_id): Path<String>,
) -> ApiResult<Vec<RoomRound>> {
    Ok(Json(state.store.list_room_rounds(&room_id)?))
}

async fn get_round(
    State(state): State<Arc<HubState>>,
    Path((room_id, round_id)): Path<(String, String)>,
) -> ApiResult<RoomRound> {
    let round = state
        .store
        .get_room_round(&room_id, &round_id)?
        .ok_or_else(|| FlockError::NotFound(format!("unknown room round '{round_id}'")))?;
    Ok(Json(round))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CloseRequest {
    expected_authority_epoch: Option<u64>,
}

async fn close(
    State(state): State<Arc<HubState>>,
    Path((room_id, round_id)): Path<(String, String)>,
    Extension(role): Extension<AuthRole>,
    headers: HeaderMap,
    Json(req): Json<CloseRequest>,
) -> ResponseResult<Json<RoomRound>> {
    let caller = caller(&state, role, &headers)?;
    let round = state
        .store
        .close_round(&room_id, &round_id, &caller, req.expected_authority_epoch)
        .map_err(write_error)?;
    Ok(Json(round))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SummaryRequest {
    expected_authority_epoch: u64,
}

async fn summary_authorization(
    State(state): State<Arc<HubState>>,
    Path((room_id, round_id)): Path<(String, String)>,
    Extension(role): Extension<AuthRole>,
    headers: HeaderMap,
    Json(req): Json<SummaryRequest>,
) -> ResponseResult<Json<Value>> {
    let caller = caller(&state, role, &headers)?;
    let round = state
        .store
        .check_summary_publish_permission(
            &room_id,
            &round_id,
            &caller,
            req.expected_authority_epoch,
        )
        .map_err(write_error)?;
    Ok(Json(
        json!({"allowed": true, "authority_epoch": round.authority_epoch}),
    ))
}
