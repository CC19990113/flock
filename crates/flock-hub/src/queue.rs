use crate::handoff::{
    BodyPhase, BudgetUsage, HandoffKey, RoomContext, evaluate_budget, extract_mentions,
    local_limits, resolve_candidates,
};
use crate::state::HubState;
use crate::room_policy::{HumanMessageRequest, resolve_human_targets};
use crate::workspace_routing::resolve_inbound_workspace;
use flock_core::{
    AdapterDispatchRequest, AdapterRoutingContext, ChatMessage, DEFAULT_MAX_AUTONOMOUS_HOPS,
    DeliveryRecord, DeliveryStatus, DispatchPreference, FlockError, HarnessRuntimeAdapter,
    PeerEndpoint, PeerProfile, Result, RunState, SendMessageRequest, SendMessageResponse,
    SessionRef, SessionStrategy, TargetRoute, TokenUsage, WsAdapterTransport, WsUiEvent,
    now_unix_ms, now_unix_secs,
};
use flock_store::{
    AWAITING_DISPATCH_START, LOCAL_HANDOFF_PREFIX, LOCAL_PULL_PENDING, ROOM_PAUSED_REASON,
};
use serde_json::{Value, json};
use std::collections::{BTreeMap, HashSet};
use std::sync::Arc;
use std::time::Duration;
use tokio::time::{Instant, sleep_until};
use uuid::Uuid;

const ECHO_GUARD_WINDOW_MS: i64 = 60_000;
const PAUSED_REASON: &str = "global_paused: Flock global kill switch is active";

/// Quiet gap (90s) after which a new top-level (`reply_to: None`) peer message in a room
/// starts a fresh round (`hop_count = 1`) instead of inheriting hops from finished earlier rounds.
const HOP_NEW_ROUND_IDLE_MS: i64 = 90_000;

/// Room-wide silence window (5 minutes) after which even an explicit `reply_to` resets
/// the autonomous hop counter so long-lived rooms are never permanently bricked.
const HOP_ROOM_COOLDOWN_MS: i64 = 300_000;

fn new_delivery(
    message: &ChatMessage,
    target: TargetRoute,
    session: Option<String>,
    now: i64,
    prefix: &str,
) -> DeliveryRecord {
    DeliveryRecord {
        id: format!("{prefix}{}", Uuid::new_v4()),
        message_id: message.id.clone(),
        room_id: message.room_id.clone(),
        from_peer: message.from_peer.clone(),
        target_peer: target.peer_id,
        target_session: session,
        session_strategy: target.session_strategy,
        status: DeliveryStatus::Queued,
        attempts: 0,
        last_error: None,
        debounce_until: None,
        next_retry_at: None,
        created_at: now,
        updated_at: now,
        delivered_at: None,
        lease_until: None,
        wait_reason: None,
        remote_delivery_id: None,
        remote_status: None,
        remote_wait_reason: None,
        model: target.model,
    }
}

pub async fn validate_and_enqueue(
    state: &Arc<HubState>,
    req: SendMessageRequest,
) -> Result<SendMessageResponse> {
    validate_and_enqueue_inner(state, req, None, None).await
}

#[derive(Debug, Clone)]
pub struct HumanIdempotency {
    pub op_id: String,
    pub fingerprint: String,
}

pub async fn validate_and_enqueue_human(
    state: &Arc<HubState>,
    room_id: &str,
    request: HumanMessageRequest,
) -> Result<SendMessageResponse> {
    let plan = resolve_human_targets(&state.store, Some(room_id), &request)?;
    let req = SendMessageRequest {
        from_peer: Some("human".into()),
        from_session: None,
        room_id: Some(room_id.to_string()),
        room_title: None,
        targets: plan.targets,
        content: request.content,
        reply_to: request.reply_to,
        attachments: request.attachments,
    };
    validate_and_enqueue_inner(
        state,
        req,
        None,
        Some(HumanIdempotency {
            op_id: request.op_id,
            fingerprint: plan.fingerprint,
        }),
    )
    .await
}

fn infer_room_default_cwd(
    store: &flock_store::FlockStore,
    from_peer: &str,
    from_session: Option<&str>,
    deliveries: &[DeliveryRecord],
) -> Option<String> {
    let clean = |s: Option<&str>| -> Option<String> {
        s.map(str::trim)
            .filter(|v| !v.is_empty())
            .map(str::to_string)
    };
    for delivery in deliveries {
        if let SessionStrategy::New {
            cwd: Some(ref p), ..
        } = delivery.session_strategy
            && !is_scratch_or_sentinel_workspace(p)
            && let Some(c) = clean(Some(p.as_str()))
        {
            return Some(c);
        }
    }
    for delivery in deliveries {
        let target_sid = delivery.target_session.as_deref().or_else(|| match &delivery.session_strategy {
            SessionStrategy::Existing { session_id, .. } => Some(session_id.as_str()),
            _ => None,
        });
        if let Some(sid) = clean(target_sid)
            && let Ok(Some(sess)) = store.get_session(&delivery.target_peer, &sid)
            && let Some(ws) = clean(sess.workspace_path.as_deref())
            && !is_scratch_or_sentinel_workspace(&ws)
        {
            return Some(ws);
        }
    }
    if let Some(sid) = clean(from_session)
        && let Ok(Some(sess)) = store.get_session(from_peer, &sid)
        && let Some(ws) = clean(sess.workspace_path.as_deref())
    {
        return Some(ws);
    }
    None
}

#[derive(Clone, Copy)]
pub(crate) struct FederatedDispatchOrigin<'a> {
    pub hub: &'a str,
    pub origin_room_id: &'a str,
    pub message_link: Option<(&'a str, &'a str)>,
    pub delivery_id: Option<&'a str>,
    pub is_human: bool,
}

pub(crate) async fn validate_and_enqueue_federated(
    state: &Arc<HubState>,
    req: SendMessageRequest,
    origin: FederatedDispatchOrigin<'_>,
) -> Result<SendMessageResponse> {
    validate_and_enqueue_inner(state, req, Some(origin), None).await
}

async fn validate_and_enqueue_inner(
    state: &Arc<HubState>,
    req: SendMessageRequest,
    origin: Option<FederatedDispatchOrigin<'_>>,
    idempotency: Option<HumanIdempotency>,
) -> Result<SendMessageResponse> {
    let has_attachments = req
        .attachments
        .as_ref()
        .is_some_and(|atts| !atts.is_empty());
    if req.content.trim().is_empty() && !has_attachments {
        return Err(FlockError::InvalidRequest(
            "message content cannot be empty".to_string(),
        ));
    }

    let explicit_from_peer = req
        .from_peer
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let inferred_from_session_peer = if explicit_from_peer.is_none() {
        req.from_session.as_deref().and_then(|sid| {
            let room_hint = req
                .room_id
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty());
            state
                .store
                .find_unique_peer_by_session(sid, room_hint)
                .ok()
                .flatten()
        })
    } else {
        None
    };
    if let Some(ref inferred) = inferred_from_session_peer {
        tracing::info!(
            inferred_peer = %inferred,
            from_session = ?req.from_session,
            room_id = ?req.room_id,
            "inferred missing from_peer from from_session"
        );
    }
    let raw_from_peer = explicit_from_peer
        .or(inferred_from_session_peer.as_deref())
        .unwrap_or("human");
    let is_human = flock_core::normalize_peer_alias(raw_from_peer).as_deref() == Some("human");
    let is_system_goal =
        raw_from_peer == crate::goal::GOAL_SYSTEM_PEER || raw_from_peer == "goal-system";

    let (from_peer, caller_profile) = if !is_human {
        let p = state.store.resolve_peer(raw_from_peer)?;
        if let Some(ref caller) = p {
            if !caller.permissions.can_initiate {
                return Err(FlockError::PermissionDenied(format!(
                    "peer '{}' is not allowed to initiate calls (can_initiate=false)",
                    caller.id
                )));
            }
            (caller.id.clone(), p)
        } else {
            (raw_from_peer.to_string(), None)
        }
    } else {
        ("human".to_string(), None)
    };

    if let Some(op) = idempotency.as_ref()
        && let Some((message_id, room_id, fingerprint)) =
            state.store.get_message_op(&from_peer, &op.op_id)?
    {
        if fingerprint != op.fingerprint {
            return Err(FlockError::InvalidRequest(
                "op_id was already used for a different human message".into(),
            ));
        }
        if state.store.get_message(&message_id)?.is_none() {
            return Err(FlockError::Storage(
                "message op points to a missing message".into(),
            ));
        }
        let deliveries = state.store.list_deliveries_for_message(&message_id)?;
        return Ok(SendMessageResponse {
            message_id,
            room_id,
            deliveries,
            hints: Vec::new(),
        });
    }

    let requested_room_id = req
        .room_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());

    let resolved_room_id = if let Some(rid) = requested_room_id {
        if state.store.get_room(rid).ok().flatten().is_some() {
            Some(rid.to_string())
        } else if origin.is_none() {
            // If a local peer (or caller) passed a remote origin room_id instead of the local
            // mapped room ID, remap it to the existing non-archived local room for that link.
            let links = state
                .store
                .find_room_links_by_remote_room(rid)
                .unwrap_or_default();
            let mut candidates: Vec<(bool, String)> = Vec::new();
            for link in links {
                if let Ok(Some(mapped_room)) = state.store.get_room(&link.local_room_id)
                    && !mapped_room.archived
                {
                    candidates.push((link.local_peer_id == from_peer, mapped_room.id));
                }
            }
            candidates
                .iter()
                .find(|(peer_matches, _)| *peer_matches)
                .or_else(|| candidates.first())
                .map(|(_, local_id)| local_id.clone())
                .or_else(|| Some(rid.to_string()))
        } else {
            Some(rid.to_string())
        }
    } else {
        None
    };

    let existing_room_before = resolved_room_id
        .as_deref()
        .and_then(|id| state.store.get_room(id).ok().flatten());
    let existed = existing_room_before.is_some();

    let existing_message = if let (Some((hub, remote_id)), Some(room_id)) = (
        origin.and_then(|origin| origin.message_link),
        resolved_room_id.as_deref(),
    ) && let Some(id) = state
        .store
        .federation_local_message_id(hub, remote_id, room_id)?
    {
        state.store.get_message(&id)?
    } else {
        None
    };

    let mut targets = req.targets;
    if targets.is_empty() {
        if let Some(ref room) = existing_room_before {
            for member in &room.members {
                if matches!(
                    flock_core::normalize_peer_alias(member).as_deref(),
                    None | Some("human")
                ) {
                    continue;
                }
                let canonical_id = state
                    .store
                    .resolve_peer(member)?
                    .map(|peer| peer.id)
                    .unwrap_or_else(|| member.clone());
                if !is_human && canonical_id == from_peer {
                    continue;
                }
                let session_strategy = if let Some(sid) = room
                    .peer_sessions
                    .get(&canonical_id)
                    .or_else(|| room.peer_sessions.get(member))
                    .filter(|sid| auto_candidate_is_available(state, &room.id, &canonical_id, sid))
                {
                    SessionStrategy::Existing {
                        session_id: sid.clone(),
                        fallback_to_new: true,
                    }
                } else if room.default_cwd.is_some() {
                    SessionStrategy::New {
                        title: None,
                        cwd: room.default_cwd.clone(),
                    }
                } else {
                    SessionStrategy::Auto
                };
                targets.push(TargetRoute {
                    peer_id: canonical_id,
                    session_strategy,
                    model: None,
                });
            }
        }
        if targets.is_empty() {
            return Err(FlockError::InvalidRequest(
                "targets must contain at least one TargetRoute or room must have members"
                    .to_string(),
            ));
        }
    }

    let explicit_title = req
        .room_title
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);

    let initial_title = explicit_title
        .clone()
        .or_else(|| {
            targets.iter().find_map(|t| match &t.session_strategy {
                SessionStrategy::New {
                    title: Some(tit), ..
                } => {
                    let trimmed = tit.trim();
                    if trimmed.is_empty() {
                        None
                    } else {
                        Some(trimmed.to_string())
                    }
                }
                _ => None,
            })
        })
        .or_else(|| derive_room_title_from_content(&req.content));

    // Validate the parent before creating a room or inheriting hops or session affinity.
    let parent_msg = match req.reply_to.as_deref() {
        Some(id) => Some(
            state
                .store
                .get_message(id)?
                .filter(|m| Some(m.room_id.as_str()) == resolved_room_id.as_deref())
                .ok_or_else(|| {
                    FlockError::InvalidRequest(
                        "reply_to must identify a message in this room".into(),
                    )
                })?,
        ),
        None => None,
    };

    // Pre-enqueue guard: validate callability and CloudPull room opt-in BEFORE ensure_room(),
    // so a rejected send can never create an orphan room or partial state.
    for target in &targets {
        if target.peer_id.trim().eq_ignore_ascii_case("human") {
            continue;
        }
        let target_peer = state.store.resolve_peer(&target.peer_id)?.ok_or_else(|| {
            FlockError::NotFound(format!("unknown target peer '{}'", target.peer_id))
        })?;
        if target_peer.harness_kind == flock_core::HarnessKind::Antigravity
            && let SessionStrategy::Existing { session_id, .. } = &target.session_strategy
            && !flock_core::antigravity::validate_session_id(session_id)
        {
            return Err(FlockError::InvalidRequest(
                "Invalid Antigravity session ID".into(),
            ));
        }
        if !target_peer.permissions.can_be_called {
            return Err(FlockError::PermissionDenied(format!(
                "target peer '{}' has can_be_called=false",
                target_peer.id
            )));
        }
        if matches!(target_peer.endpoint, PeerEndpoint::CloudPull { .. }) {
            let room_label = resolved_room_id.as_deref().unwrap_or("<new>");
            let opted_in = existing_room_before
                .as_ref()
                .is_some_and(|room| room.cloud_opt_in_peers.iter().any(|p| p == &target_peer.id));
            if !opted_in {
                return Err(FlockError::PermissionDenied(format!(
                    "room '{}' has not opted in for cloud peer '{}'",
                    room_label, target_peer.id
                )));
            }
        }
    }

    let mut room = state
        .store
        .ensure_room(resolved_room_id.as_deref(), initial_title.as_deref())?;

    if room.archived {
        return Err(FlockError::InvalidRequest(format!(
            "room '{}' is archived; unarchive it before sending messages",
            room.id
        )));
    }

    // Re-verify CloudPull opt-in against the persisted room before mutating anything.
    for target in &targets {
        if target.peer_id.trim().eq_ignore_ascii_case("human") {
            continue;
        }
        let Some(target_peer) = state.store.resolve_peer(&target.peer_id)? else {
            continue;
        };
        if matches!(target_peer.endpoint, PeerEndpoint::CloudPull { .. })
            && !room.cloud_opt_in_peers.iter().any(|p| p == &target_peer.id)
        {
            return Err(FlockError::PermissionDenied(format!(
                "room '{}' has not opted in for cloud peer '{}'",
                room.id, target_peer.id
            )));
        }
    }

    // Announce creation, title and membership changes together after publication.
    let mut room_changed = !existed;
    if existed
        && let Some(ref new_title) = explicit_title
        && (room.title == room.id || room.title.starts_with("Room "))
        && let Some(updated) = state.store.update_room(&room.id, Some(new_title), None)?
    {
        room = updated;
        room_changed = true;
    }

    let now_ms = now_unix_ms();

    // Compute autonomous hop count (reset across quiet inter-round gaps so multi-round rooms never brick)
    let latest_room_msg = if !is_human && !is_system_goal {
        state.store.list_room_messages(&room.id, 1)?.pop()
    } else {
        None
    };
    let hop_count = existing_message.as_ref().map_or_else(
        || {
            compute_autonomous_hop_count(
                is_human || is_system_goal || origin.is_some_and(|o| o.is_human),
                now_ms,
                parent_msg.as_ref(),
                latest_room_msg.as_ref(),
            )
        },
        |m| m.hop_count,
    );

    let recent_msgs = if !is_human && !is_system_goal {
        state.store.list_room_messages(&room.id, 12)?
    } else {
        Vec::new()
    };
    let sanitized_from_session = sanitize_sender_session(
        state,
        &from_peer,
        req.from_session.as_deref(),
        &room.id,
        &recent_msgs,
    );
    let normalized_content = req.content.trim();
    let normalized_reply_to = req
        .reply_to
        .as_deref()
        .map(str::trim)
        .filter(|id| !id.is_empty());

    // Validate every target before writing anything
    let mut validated_targets: Vec<(TargetRoute, Option<PeerProfile>, Option<String>)> =
        Vec::with_capacity(targets.len());
    let mut routing_hints = Vec::new();

    for target in &targets {
        if target.peer_id.trim().eq_ignore_ascii_case("human") {
            if is_human && targets.len() > 1 {
                continue;
            }
            if is_human {
                return Err(FlockError::InvalidRequest(
                    "human cannot send a message to human".to_string(),
                ));
            }
            let max_hops = caller_profile
                .as_ref()
                .map(|c| c.permissions.max_autonomous_hops)
                .unwrap_or(DEFAULT_MAX_AUTONOMOUS_HOPS);
            if hop_count > max_hops {
                return Err(FlockError::HopLimitExceeded {
                    hops: hop_count,
                    max_hops,
                });
            }
            if !normalized_content.is_empty() {
                let is_echo = recent_msgs.iter().any(|m| {
                    (now_ms - m.created_at) <= ECHO_GUARD_WINDOW_MS
                        && m.content.trim() == normalized_content
                        && (m.from_peer == from_peer || m.from_peer == "human")
                        && m.reply_to.as_deref().map(str::trim).filter(|id| !id.is_empty())
                            == normalized_reply_to
                });
                if is_echo {
                    return Err(FlockError::EchoGuard(format!(
                        "duplicate or echoed message between '{from_peer}' and 'human' suppressed"
                    )));
                }
            }
            if validated_targets.iter().any(|(_, p, _)| p.is_none()) {
                continue;
            }
            validated_targets.push((
                TargetRoute {
                    peer_id: "human".to_string(),
                    session_strategy: SessionStrategy::Auto,
                    model: None,
                },
                None,
                None,
            ));
            continue;
        }

        let target_peer = state.store.resolve_peer(&target.peer_id)?.ok_or_else(|| {
            FlockError::NotFound(format!("unknown target peer '{}'", target.peer_id))
        })?;
        let canonical_target_id = target_peer.id.clone();
        if !is_human && from_peer == canonical_target_id {
            let self_echo = match &target.session_strategy {
                SessionStrategy::Auto => true,
                SessionStrategy::Existing { session_id, .. } => {
                    sanitized_from_session.as_deref() == Some(session_id.trim())
                }
                SessionStrategy::New { .. } => false,
            };
            if self_echo {
                continue;
            }
        }

        if !target_peer.permissions.can_be_called {
            return Err(FlockError::PermissionDenied(format!(
                "target peer '{canonical_target_id}' has can_be_called=false"
            )));
        }

        if !is_human && !is_system_goal && !accepts_caller(state, &target_peer, &from_peer) {
            return Err(FlockError::PermissionDenied(format!(
                "peer '{from_peer}' is not in allowed_callers of '{canonical_target_id}'"
            )));
        }

        if !is_human && !is_system_goal {
            let max_hops = caller_profile
                .as_ref()
                .map(|c| {
                    c.permissions
                        .max_autonomous_hops
                        .min(target_peer.permissions.max_autonomous_hops)
                })
                .unwrap_or(target_peer.permissions.max_autonomous_hops);
            if hop_count > max_hops {
                return Err(FlockError::HopLimitExceeded {
                    hops: hop_count,
                    max_hops,
                });
            }
        }

        // An explicit existing session stays explicit. New and auto routes
        // inherit the member checkout before falling back to the room.
        let mut strategy = target.session_strategy.clone();
        let mut reply_to = req.reply_to.as_deref();
        if !matches!(strategy, SessionStrategy::Existing { .. }) {
            let member_tree = state
                .store
                .peer_worktree_id(&room.id, &canonical_target_id)?;
            let binding = member_tree.as_ref().or(room.worktree_id.as_ref());
            if let Some(id) = binding {
                let wt = crate::worktrees::linked_record(state, id).await?;
                match &mut strategy {
                    SessionStrategy::New { cwd, .. } => {
                        if cwd.as_deref().is_none_or(|p| p.trim().is_empty())
                            || *cwd == room.default_cwd
                        {
                            *cwd = Some(wt.path);
                        }
                    }
                    SessionStrategy::Auto => {
                        strategy = SessionStrategy::New {
                            title: None,
                            cwd: Some(wt.path),
                        };
                    }
                    _ => {}
                }
                // A reply from before the binding must not resurrect an old session.
                reply_to = None;
            }
        }
        if matches!(target_peer.endpoint, PeerEndpoint::Local)
            && uses_local_checkout(&target_peer)
            && let SessionStrategy::New { cwd, .. } = &mut strategy
        {
            *cwd =
                resolve_inbound_workspace(state, &canonical_target_id, cwd.as_deref(), None).await;
        }
        let resolved_session = resolve_initial_session(
            state,
            &target_peer,
            &strategy,
            &room.id,
            reply_to,
            &from_peer,
            sanitized_from_session.as_deref(),
        )
        .await?;

        let reply_affinity_applied =
            matches!(&strategy, SessionStrategy::New { .. }) && resolved_session.is_some();
        let effective_strategy = if reply_affinity_applied {
            SessionStrategy::Existing {
                session_id: resolved_session
                    .as_ref()
                    .expect("reply affinity session must be present")
                    .clone(),
                fallback_to_new: false,
            }
        } else {
            strategy
        };

        match &effective_strategy {
            SessionStrategy::New { .. } if !target_peer.permissions.allow_new_session => {
                return Err(FlockError::PermissionDenied(format!(
                    "target peer '{canonical_target_id}' disallows creating new sessions"
                )));
            }
            SessionStrategy::Existing { .. } if !target_peer.permissions.allow_reuse_session => {
                return Err(FlockError::PermissionDenied(format!(
                    "target peer '{canonical_target_id}' disallows reusing existing sessions"
                )));
            }
            _ => {}
        }

        if let SessionStrategy::Existing { session_id, .. } = &target.session_strategy {
            let rooms = other_active_rooms_for_session(
                &state.store,
                &state.active_room_peer_sessions,
                &room.id,
                &canonical_target_id,
                session_id,
            )?;
            if !rooms.is_empty() {
                routing_hints.push(format!(
                    "Explicit cross-room reuse for peer '{canonical_target_id}' and session '{session_id}'. Already bound to active room(s) {}. These rooms will share session context.",
                    rooms.join(", ")
                ));
            }
        }

        if reply_affinity_applied
            && let (Some(parent_id), Some(session_id)) =
                (req.reply_to.as_deref(), resolved_session.as_deref())
        {
            routing_hints.push(format!(
                "reply_to '{parent_id}' automatically routed to the original sender session '{session_id}' instead of creating a new session"
            ));
        }

        // A federated message ID distinguishes a retry from a new send with identical text.
        // Retain the autonomous echo guard for legacy callers without message IDs.
        let identified_send = origin.is_some_and(|o| o.is_human || o.message_link.is_some());
        if !identified_send && !is_human && !is_system_goal && !normalized_content.is_empty() {
            let is_echo = recent_msgs.iter().any(|m| {
                (now_ms - m.created_at) <= ECHO_GUARD_WINDOW_MS
                    && m.content.trim() == normalized_content
                    && (m.from_peer == from_peer || m.from_peer == canonical_target_id)
                    && m.reply_to.as_deref().map(str::trim).filter(|id| !id.is_empty())
                        == normalized_reply_to
            });
            if is_echo {
                return Err(FlockError::EchoGuard(format!(
                    "duplicate or echoed message between '{from_peer}' and '{canonical_target_id}' suppressed"
                )));
            }
        }

        let model = flock_core::validate_model_override(target.model.as_deref())?;
        if model.is_some() && matches!(target_peer.endpoint, PeerEndpoint::Local) {
            if !target_peer.harness_kind.supports_cli_model_override() {
                return Err(FlockError::InvalidRequest(format!(
                    "peer '{}' ({}) does not support per-invocation model override; supported harnesses: chatgpt, claude, pi, kimi, qoder, codebuddy_cn, grok, antigravity (CLI mode)",
                    target_peer.id, target_peer.harness_kind
                )));
            }
            if target_peer.harness_kind == flock_core::HarnessKind::Antigravity
                && target_peer.permissions.dispatch_preference == DispatchPreference::AppOnly
            {
                return Err(FlockError::InvalidRequest(
                    "antigravity GUI/app_only mode does not support per-invocation model override; switch dispatch_preference to app_first or cli_only"
                        .to_string(),
                ));
            }
        }

        let canonical_target = TargetRoute {
            peer_id: canonical_target_id,
            session_strategy: effective_strategy,
            model,
        };
        if validated_targets.iter().any(|(route, _, sid)| {
            route.peer_id == canonical_target.peer_id
                && route.model == canonical_target.model
                && (route.session_strategy == canonical_target.session_strategy
                    || (sid.is_some() && *sid == resolved_session))
        }) {
            continue;
        }
        validated_targets.push((canonical_target, Some(target_peer), resolved_session));
    }
    if validated_targets.is_empty() {
        return Err(FlockError::EchoGuard(format!(
            "peer '{from_peer}' cannot send to its own session"
        )));
    }

    let is_new_message = existing_message.is_none();
    let room_paused = state.store.is_room_paused(&room.id)?;
    let globally_paused = state.store.is_paused()?;
    let message = existing_message.unwrap_or_else(|| ChatMessage {
        id: format!("msg-{}", Uuid::new_v4()),
        room_id: room.id.clone(),
        from_peer: from_peer.clone(),
        from_session: sanitized_from_session.clone(),
        content: req.content,
        reply_to: req.reply_to,
        hop_count,
        attachments: req.attachments.unwrap_or_default(),
        created_at: now_ms,
        token_usage: None,
    });
    let mut direct_remote_hubs: HashSet<String> = HashSet::new();
    if let Some(origin) = origin {
        direct_remote_hubs.insert(origin.hub.to_string());
    }
    for (_, peer_opt, _) in &validated_targets {
        if let Some(tp) = peer_opt
            && let PeerEndpoint::Remote {
                remote_hub_id: Some(ref hid),
                ..
            } = tp.endpoint
        {
            direct_remote_hubs.insert(hid.clone());
        }
    }
    let mut deliveries = Vec::with_capacity(validated_targets.len());
    let mut has_queued = false;
    let mut routes = Vec::with_capacity(validated_targets.len());
    for (target, peer_opt, resolved_session) in validated_targets {
        let is_human_target = peer_opt.is_none();
        let is_cloud_pull_target = peer_opt
            .as_ref()
            .is_some_and(|tp| matches!(tp.endpoint, PeerEndpoint::CloudPull { .. }));
        let is_local = peer_opt
            .as_ref()
            .is_some_and(|p| matches!(p.endpoint, PeerEndpoint::Local));
        let pull_only = if let Some(tp) = peer_opt.as_ref().filter(|_| is_local) {
            tp.permissions.dispatch_preference != DispatchPreference::CliOnly
                && !state.can_peer_push_inbound(tp).await
        } else {
            false
        };
        let mut delivery = new_delivery(&message, target, resolved_session, now_ms, "del-");
        if !is_human_target && (room_paused || globally_paused) {
            delivery.status = DeliveryStatus::WaitingIdle;
            delivery.wait_reason = Some(if globally_paused {
                PAUSED_REASON.into()
            } else {
                ROOM_PAUSED_REASON.into()
            });
        }
        routes.push((is_human_target, is_cloud_pull_target, is_local, pull_only));
        deliveries.push(delivery);
    }

    // A reader must never infer a private message is an untargeted room event.
    {
        let publication = state.hub_inbox.publication(&room.id);
        let _guard = publication.lock().unwrap_or_else(|e| e.into_inner());
        let _delivery_guard = state.lock_delivery_updates();
        for (delivery, &(human, _, _, pull_only)) in deliveries.iter_mut().zip(&routes) {
            if matches!(delivery.session_strategy, SessionStrategy::Auto)
                && delivery.target_session.as_deref().is_some_and(|sid| {
                    !auto_candidate_is_available(state, &room.id, &delivery.target_peer, sid)
                })
            {
                delivery.target_session = None;
            }
            if human {
                delivery.status = DeliveryStatus::Delivered;
                delivery.attempts = 1;
                delivery.delivered_at = Some(now_ms);
            } else if pull_only {
                delivery.wait_reason = Some(LOCAL_PULL_PENDING.into());
            } else if delivery.status == DeliveryStatus::Queued {
                has_queued = true;
            }
        }
        if let Some(origin) = origin {
            state.store.publish_federated_message(
                is_new_message.then_some(&message),
                origin.message_link,
                &deliveries,
                origin
                    .delivery_id
                    .map(|id| (origin.hub, id, origin.origin_room_id)),
            )?;
        } else if let Some(op) = idempotency.as_ref() {
            let (created, existing, existing_deliveries) = state
                .store
                .insert_message_and_deliveries_idempotent(
                    &message,
                    &deliveries,
                    &from_peer,
                    &op.op_id,
                    &op.fingerprint,
                )?;
            if !created {
                return Ok(SendMessageResponse {
                    message_id: existing.id,
                    room_id: existing.room_id,
                    deliveries: existing_deliveries,
                    hints: Vec::new(),
                });
            }
        } else {
            state
                .store
                .insert_message_and_deliveries(&message, &deliveries)?;
        }
    }

    let mut target_peer_ids = Vec::new();
    let mut seen_target_peer_ids = HashSet::new();
    for delivery in &deliveries {
        let peer_id = delivery.target_peer.trim();
        if !peer_id.is_empty()
            && !peer_id.eq_ignore_ascii_case("human")
            && seen_target_peer_ids.insert(peer_id)
        {
            target_peer_ids.push(peer_id.to_owned());
        }
    }
    if !target_peer_ids.is_empty()
        && let Some(updated_room) = state.store.add_room_members(&room.id, &target_peer_ids)?
    {
        room_changed |= updated_room.members != room.members;
        room = updated_room;
    }
    if room.default_cwd.is_none() {
        let inferred_cwd = infer_room_default_cwd(
            &state.store,
            &from_peer,
            sanitized_from_session.as_deref(),
            &deliveries,
        );
        let inferred_cwd =
            resolve_inbound_workspace(state, &from_peer, inferred_cwd.as_deref(), None).await;
        if let Some(ref cwd) = inferred_cwd
            && let Some(updated_room) =
                state
                    .store
                    .set_room_workspace(&room.id, Some(cwd), room.worktree_id.as_deref())?
        {
            room_changed |= updated_room.default_cwd != room.default_cwd;
            room = updated_room;
        }
    }
    if room_changed {
        state.broadcast_ui(WsUiEvent::RoomUpdated(room.clone()));
    }

    for (delivery, (_, is_cloud_pull_target, local, pull_only)) in deliveries.iter().zip(routes) {
        state.broadcast_ui(WsUiEvent::DeliveryUpdated(delivery.clone()));
        if is_cloud_pull_target {
            // Wakeup only: durable CloudPull deliveries stay Queued until claimed via inbox poll.
            state
                .hub_inbox
                .notify_cloud_peer(&delivery.target_peer)
                .await;
        } else if pull_only {
            state.hub_inbox.notify_local_pull(state, &delivery.target_peer).await;
        } else if local
            && matches!(delivery.session_strategy, SessionStrategy::Auto)
            && allows_unscoped_auto_waiter(state, delivery)
            && !state.hub_inbox.absorbs(delivery, &message, state)
        {
            state
                .hub_inbox
                .offer_delivery(state, delivery, message.clone())
                .await;
        }
    }
    state.hub_inbox.notify_room(&room.id).await;
    if has_queued {
        state.queue_notify.notify_one();
    }
    if is_new_message {
        if let Some(ref caller) = caller_profile
            && let Some(adapter) = state.runtime_adapter(caller.harness_kind)
        {
            adapter.on_outbound_message(&from_peer, &message).await;
        }
        state.broadcast_ui(WsUiEvent::MessageCreated(message.clone()));
        let fed_state = Arc::clone(state);
        let fed_msg = message.clone();
        tokio::spawn(async move {
            fed_state
                .federation
                .mirror_local_message_to_federation(&fed_state, &fed_msg, &direct_remote_hubs)
                .await;
        });
    }

    state.schedule_background_index();

    let mut hints = build_send_workspace_hints(state, &deliveries).await;
    hints.extend(routing_hints);

    Ok(SendMessageResponse {
        message_id: message.id,
        room_id: room.id,
        deliveries,
        hints,
    })
}

pub(crate) use flock_core::is_scratch_workspace as is_scratch_or_sentinel_workspace;

async fn build_send_workspace_hints(
    state: &Arc<HubState>,
    deliveries: &[DeliveryRecord],
) -> Vec<String> {
    let mut hints = Vec::new();
    let mut seen_peers = std::collections::HashSet::new();
    for d in deliveries {
        if d.target_peer.eq_ignore_ascii_case("human") {
            continue;
        }
        let Ok(Some(peer)) = state.store.get_peer(&d.target_peer) else {
            continue;
        };
        if matches!(peer.harness_kind, flock_core::HarnessKind::Cloud) {
            continue;
        }
        if !seen_peers.insert(peer.id.clone()) {
            continue;
        }

        let sg_src = crate::state::sessiongraph_source_for_harness(peer.harness_kind)
            .unwrap_or(peer.id.as_str());

        if !matches!(d.session_strategy, SessionStrategy::Existing { .. })
            && state
                .store
                .get_room(&d.room_id)
                .ok()
                .flatten()
                .and_then(|r| r.default_cwd)
                .is_some_and(|cwd| flock_core::local_workspace_dir(&cwd).is_some())
        {
            continue;
        }
        match &d.session_strategy {
            SessionStrategy::Existing { session_id, .. } => {
                if let Some(adapter) = state.runtime_adapter(peer.harness_kind)
                    && !adapter.can_resume_session(&peer, session_id).await
                {
                    hints.push(format!(
                        "Target '{}' session '{}' is an idle Desktop App session without an active flock_wait_inbox listener (delivery will park in waiting_idle). For immediate execution, pass session_strategy={{\"kind\":\"new\",\"cwd\":\"/abs/workspace/path\"}}.",
                        peer.id, session_id
                    ));
                }
            }
            SessionStrategy::New { cwd: None, .. } => {
                hints.push(format_missing_workspace_hint(state, &peer, sg_src).await);
            }
            SessionStrategy::Auto => {
                let pinned_non_scratch = match d.target_session.as_deref() {
                    Some(sid) => state
                        .resolve_session_workspace(&peer.id, sid)
                        .await
                        .is_some_and(|w| !is_scratch_or_sentinel_workspace(&w)),
                    None => false,
                };
                if !pinned_non_scratch {
                    hints.push(format_missing_workspace_hint(state, &peer, sg_src).await);
                }
            }
            SessionStrategy::New { cwd: Some(c), .. } if c.trim().is_empty() => {
                hints.push(format_missing_workspace_hint(state, &peer, sg_src).await);
            }
            SessionStrategy::New { cwd: Some(_), .. } => {}
        }
    }
    hints
}

async fn format_missing_workspace_hint(
    state: &Arc<HubState>,
    peer: &PeerProfile,
    sg_src: &str,
) -> String {
    let mut base = format!(
        "Target '{}' was invoked without an explicit workspace cwd or session_id; it may open in a temporary/scratch directory instead of a project workspace. Discover workspaces with flock_list_sessions(peer_id='{}') or flock_sessiongraph(operation='workspaces', source='{}'), then pass session_strategy={{\"kind\":\"new\",\"cwd\":\"/abs/workspace/path\"}} or {{\"kind\":\"existing\",\"session_id\":\"...\"}}.",
        peer.id, peer.id, sg_src
    );
    if !matches!(peer.endpoint, PeerEndpoint::Remote { .. }) {
        let stored_sessions = state
            .store
            .list_sessions(Some(&peer.id))
            .unwrap_or_default();
        let ws_vals = state
            .list_known_workspaces_for_peer(&peer.id, &stored_sessions, 5)
            .await;
        let samples: Vec<String> = ws_vals
            .into_iter()
            .filter_map(|v| {
                v.get("workspace")
                    .and_then(serde_json::Value::as_str)
                    .map(str::to_string)
            })
            .take(5)
            .collect();
        if !samples.is_empty() {
            base.push_str(&format!(" Known workspaces: {:?}.", samples));
        }
    }
    base
}

fn delivery_targets_cloud_pull(state: &HubState, d: &DeliveryRecord) -> bool {
    state
        .store
        .get_peer(&d.target_peer)
        .ok()
        .flatten()
        .is_some_and(|p| matches!(p.endpoint, PeerEndpoint::CloudPull { .. }))
}

fn is_new_session_key(session_key: &str) -> bool {
    session_key == "__new__" || session_key.starts_with("__new__:")
}

async fn resolve_caller_workspace(
    state: &Arc<HubState>,
    from_peer: &str,
    from_session: Option<&str>,
) -> Option<String> {
    if from_peer == "human" {
        return None;
    }
    let sid = from_session.map(str::trim).filter(|s| !s.is_empty())?;
    state.resolve_session_workspace(from_peer, sid).await
}

/// Returns `true` when `sid` is demonstrably owned by another peer (cross-peer session ID leak / hallucination).
fn is_session_owned_by_other_peer(
    state: &Arc<HubState>,
    peer_id: &str,
    sid: &str,
    room_id: &str,
    recent_msgs: &[ChatMessage],
    recent_deliveries: &[DeliveryRecord],
) -> bool {
    let trimmed = sid.trim();
    if trimmed.is_empty() {
        return false;
    }
    if state
        .store
        .get_session(peer_id, trimmed)
        .ok()
        .flatten()
        .is_some()
    {
        return false;
    }
    if let Ok(all_sessions) = state.store.list_sessions(None)
        && all_sessions
            .iter()
            .any(|s| s.session_id == trimmed && s.peer_id != peer_id)
    {
        return true;
    }
    if recent_msgs
        .iter()
        .any(|m| m.from_session.as_deref() == Some(trimmed) && m.from_peer != peer_id)
    {
        return true;
    }
    let delivered_to_self = recent_deliveries.iter().any(|d| {
        d.room_id == room_id
            && d.status == DeliveryStatus::Delivered
            && d.target_peer == peer_id
            && d.target_session.as_deref() == Some(trimmed)
    });
    if delivered_to_self {
        return false;
    }
    recent_deliveries.iter().any(|d| {
        d.room_id == room_id
            && d.target_session.as_deref() == Some(trimmed)
            && d.target_peer != peer_id
    })
}

/// Drops or repairs a sender `from_session` when the peer accidentally passed another peer's session ID.
fn infer_sender_session_from_deliveries(
    state: &Arc<HubState>,
    from_peer: &str,
    room_id: &str,
    recent_msgs: &[ChatMessage],
    recent_deliveries: &[flock_core::DeliveryRecord],
) -> Option<String> {
    recent_deliveries
        .iter()
        .filter(|d| {
            d.room_id == room_id
                && d.target_peer == from_peer
                && matches!(
                    d.status,
                    DeliveryStatus::Dispatched | DeliveryStatus::Delivered
                )
        })
        .find_map(|d| {
            let candidate = d
                .target_session
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty() && !s.starts_with("__new__:"))?;
            if is_session_owned_by_other_peer(
                state,
                from_peer,
                candidate,
                room_id,
                recent_msgs,
                recent_deliveries,
            ) {
                None
            } else {
                Some(candidate.to_string())
            }
        })
        .or_else(|| {
            let candidate = state.latest_active_room_peer_session(room_id, from_peer)?;
            if is_session_owned_by_other_peer(
                state,
                from_peer,
                &candidate,
                room_id,
                recent_msgs,
                recent_deliveries,
            ) {
                None
            } else {
                Some(candidate)
            }
        })
}

fn sanitize_sender_session(
    state: &Arc<HubState>,
    from_peer: &str,
    raw_from_session: Option<&str>,
    room_id: &str,
    recent_msgs: &[ChatMessage],
) -> Option<String> {
    if from_peer.eq_ignore_ascii_case("human")
        || from_peer == crate::goal::GOAL_SYSTEM_PEER
        || from_peer == "goal-system"
    {
        return raw_from_session
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
    }
    let recent_deliveries = state.store.list_deliveries(None, 200).unwrap_or_default();
    let Some(sid) = raw_from_session.map(str::trim).filter(|s| !s.is_empty()) else {
        return infer_sender_session_from_deliveries(
            state,
            from_peer,
            room_id,
            recent_msgs,
            &recent_deliveries,
        );
    };
    if !is_session_owned_by_other_peer(
        state,
        from_peer,
        sid,
        room_id,
        recent_msgs,
        &recent_deliveries,
    ) {
        return Some(sid.to_string());
    }

    let fallback = infer_sender_session_from_deliveries(
        state,
        from_peer,
        room_id,
        recent_msgs,
        &recent_deliveries,
    );
    tracing::warn!(
        peer = %from_peer,
        room_id = %room_id,
        poisoned_from_session = %sid,
        fallback_session = ?fallback,
        "ignoring cross-peer from_session contamination"
    );
    fallback
}

fn other_active_rooms_for_session(
    store: &flock_store::FlockStore,
    active_sessions: &crate::state::ActiveRoomPeerSessions,
    room_id: &str,
    peer_id: &str,
    session_id: &str,
) -> Result<Vec<String>> {
    let mut rooms = store.other_active_rooms_for_session(room_id, peer_id, session_id)?;
    // A streaming session may be active before the adapter persists its delivery.
    let active: Vec<_> = active_sessions
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .iter()
        .filter(|((room, peer), session)| {
            room != room_id && peer == peer_id && *session == session_id.trim()
        })
        .map(|((room, _), _)| room.clone())
        .collect();
    for id in active {
        if store.get_room(&id)?.is_some_and(|r| !r.archived) {
            rooms.push(id);
        }
    }
    rooms.sort();
    rooms.dedup();
    Ok(rooms)
}

fn auto_candidate_is_available(state: &HubState, room_id: &str, peer_id: &str, sid: &str) -> bool {
    auto_session_is_available(
        &state.store,
        &state.active_room_peer_sessions,
        room_id,
        peer_id,
        sid,
    )
}

pub(crate) fn auto_session_is_available(
    store: &flock_store::FlockStore,
    active_sessions: &crate::state::ActiveRoomPeerSessions,
    room_id: &str,
    peer_id: &str,
    sid: &str,
) -> bool {
    !sid.trim().is_empty()
        && !is_new_session_key(sid)
        && other_active_rooms_for_session(store, active_sessions, room_id, peer_id, sid)
            .is_ok_and(|rooms| rooms.is_empty())
}

fn uses_local_checkout(peer: &PeerProfile) -> bool {
    matches!(
        peer.harness_kind,
        flock_core::HarnessKind::ChatGpt | flock_core::HarnessKind::Antigravity
    )
}

pub(crate) fn room_scoped_auto(peer: &PeerProfile) -> bool {
    uses_local_checkout(peer) && peer.permissions.allow_new_session
}

async fn resolve_initial_session(
    state: &Arc<HubState>,
    peer: &PeerProfile,
    strategy: &SessionStrategy,
    room_id: &str,
    reply_to: Option<&str>,
    from_peer: &str,
    from_session: Option<&str>,
) -> Result<Option<String>> {
    match strategy {
        SessionStrategy::Existing { session_id, .. } => Ok(Some(session_id.clone())),
        SessionStrategy::New { cwd, .. } => {
            if cwd.as_deref().is_some_and(|c| !c.trim().is_empty()) {
                Ok(None)
            } else {
                resolve_reply_affinity_session(state, peer, room_id, reply_to).await
            }
        }
        SessionStrategy::Auto => {
            if !peer.permissions.allow_reuse_session {
                return Ok(None);
            }

            let room_msgs = state.store.list_room_messages(room_id, 50)?;
            let recent_deliveries = state.store.list_deliveries(None, 200)?;

            let mut fallback_room_workspace: Option<String> = None;

            // 1. Reply-to affinity: if replying to a specific message from `peer`, route back to its `from_session`
            if let Some(parent_id) = reply_to
                && let Some(parent) = state.store.get_message(parent_id)?
                && parent.room_id == room_id
                && parent.from_peer == peer.id
                && let Some(sid) = parent.from_session.filter(|s| !s.trim().is_empty())
                && auto_candidate_is_available(state, room_id, &peer.id, &sid)
                && !is_session_owned_by_other_peer(
                    state,
                    &peer.id,
                    &sid,
                    room_id,
                    &room_msgs,
                    &recent_deliveries,
                )
            {
                let can_resume = if peer.permissions.allow_new_session
                    && let Some(adapter) = state.runtime_adapter(peer.harness_kind)
                {
                    adapter.can_resume_session(peer, &sid).await
                } else {
                    true
                };
                if can_resume {
                    return Ok(Some(sid));
                }
                if fallback_room_workspace.is_none()
                    && let Some(ws) = state.resolve_session_workspace(&peer.id, &sid).await
                    && !is_scratch_or_sentinel_workspace(&ws)
                {
                    fallback_room_workspace = Some(ws);
                }
            }

            // 2. Room history affinity: newest resumable message in this room originating from `peer`
            for sid in room_msgs
                .iter()
                .rev()
                .filter(|m| m.from_peer == peer.id)
                .filter_map(|m| m.from_session.as_ref())
                .map(|s| s.trim())
                .filter(|sid| {
                    auto_candidate_is_available(state, room_id, &peer.id, sid)
                        && !is_session_owned_by_other_peer(
                            state,
                            &peer.id,
                            sid,
                            room_id,
                            &room_msgs,
                            &recent_deliveries,
                        )
                })
            {
                let can_resume = if peer.permissions.allow_new_session
                    && let Some(adapter) = state.runtime_adapter(peer.harness_kind)
                {
                    adapter.can_resume_session(peer, sid).await
                } else {
                    true
                };
                if can_resume {
                    return Ok(Some(sid.to_string()));
                }
                if fallback_room_workspace.is_none()
                    && let Some(ws) = state.resolve_session_workspace(&peer.id, sid).await
                    && !is_scratch_or_sentinel_workspace(&ws)
                {
                    fallback_room_workspace = Some(ws);
                }
            }

            // 3. Room delivery affinity: prefer Delivered resumable deliveries in this room targeting `peer`
            for sid in recent_deliveries
                .iter()
                .filter(|d| {
                    d.room_id == room_id
                        && d.target_peer == peer.id
                        && d.status == DeliveryStatus::Delivered
                })
                .filter_map(|d| d.target_session.as_deref())
                .map(str::trim)
                .filter(|sid| {
                    auto_candidate_is_available(state, room_id, &peer.id, sid)
                        && !is_session_owned_by_other_peer(
                            state,
                            &peer.id,
                            sid,
                            room_id,
                            &room_msgs,
                            &recent_deliveries,
                        )
                })
            {
                let can_resume = if peer.permissions.allow_new_session
                    && let Some(adapter) = state.runtime_adapter(peer.harness_kind)
                {
                    adapter.can_resume_session(peer, sid).await
                } else {
                    true
                };
                if can_resume {
                    return Ok(Some(sid.to_string()));
                }
                if fallback_room_workspace.is_none()
                    && let Some(ws) = state.resolve_session_workspace(&peer.id, sid).await
                    && !is_scratch_or_sentinel_workspace(&ws)
                {
                    fallback_room_workspace = Some(ws);
                }
            }
            for sid in recent_deliveries
                .iter()
                .filter(|d| {
                    d.room_id == room_id
                        && d.target_peer == peer.id
                        && d.status != DeliveryStatus::Failed
                        && d.status != DeliveryStatus::Cancelled
                })
                .filter_map(|d| d.target_session.as_deref())
                .map(str::trim)
                .filter(|sid| {
                    auto_candidate_is_available(state, room_id, &peer.id, sid)
                        && !is_session_owned_by_other_peer(
                            state,
                            &peer.id,
                            sid,
                            room_id,
                            &room_msgs,
                            &recent_deliveries,
                        )
                })
            {
                let can_resume = if peer.permissions.allow_new_session
                    && let Some(adapter) = state.runtime_adapter(peer.harness_kind)
                {
                    adapter.can_resume_session(peer, sid).await
                } else {
                    true
                };
                if can_resume {
                    return Ok(Some(sid.to_string()));
                }
                if fallback_room_workspace.is_none()
                    && let Some(ws) = state.resolve_session_workspace(&peer.id, sid).await
                    && !is_scratch_or_sentinel_workspace(&ws)
                {
                    fallback_room_workspace = Some(ws);
                }
            }

            if room_scoped_auto(peer) || matches!(peer.endpoint, PeerEndpoint::Remote { .. }) {
                return Ok(None);
            }
            let caller_workspace = resolve_caller_workspace(state, from_peer, from_session)
                .await
                .or(fallback_room_workspace);
            let caller_workspace = if uses_local_checkout(peer) {
                resolve_inbound_workspace(state, &peer.id, caller_workspace.as_deref(), None).await
            } else {
                caller_workspace
            };

            // 4. Delegate to registered HarnessRuntimeAdapter when present
            if let Some(adapter) = state.runtime_adapter(peer.harness_kind) {
                let ctx = AdapterRoutingContext {
                    room_id: room_id.to_string(),
                    caller_workspace,
                    strategy: strategy.clone(),
                };
                return Ok(adapter
                    .resolve_auto_session(peer, &ctx)
                    .await?
                    .filter(|sid| auto_candidate_is_available(state, room_id, &peer.id, sid)));
            }

            let sessions: Vec<_> = state
                .store
                .list_sessions(Some(&peer.id))?
                .into_iter()
                .filter(|s| auto_candidate_is_available(state, room_id, &peer.id, &s.session_id))
                .collect();

            // 5. Fallback. Prefer an Idle session in the caller's workspace. When there is no
            //    workspace match (or no known caller workspace) and new sessions are allowed,
            //    start a new one instead of hijacking an unrelated session.
            if let Some(ref ws) = caller_workspace
                && let Some(m) = sessions.iter().find(|s| {
                    s.run_state == RunState::Idle
                        && s.workspace_path
                            .as_deref()
                            .is_some_and(|w| workspace_paths_match(w, ws))
                })
            {
                return Ok(Some(m.session_id.clone()));
            }
            if peer.permissions.allow_new_session {
                return Ok(None);
            }
            // New sessions disallowed: fall back to any Idle, then any non-Offline session.
            if let Some(idle) = sessions.iter().find(|s| s.run_state == RunState::Idle) {
                return Ok(Some(idle.session_id.clone()));
            }
            if let Some(active) = sessions.iter().find(|s| s.run_state != RunState::Offline) {
                return Ok(Some(active.session_id.clone()));
            }
            Ok(None)
        }
    }
}

async fn resolve_reply_affinity_session(
    state: &Arc<HubState>,
    peer: &PeerProfile,
    room_id: &str,
    reply_to: Option<&str>,
) -> Result<Option<String>> {
    if !peer.permissions.allow_reuse_session {
        return Ok(None);
    }
    let Some(parent_id) = reply_to else {
        return Ok(None);
    };
    let Some(parent) = state.store.get_message(parent_id)? else {
        return Ok(None);
    };
    if parent.room_id != room_id || parent.from_peer != peer.id {
        return Ok(None);
    }

    let room_msgs = state.store.list_room_messages(room_id, 50)?;
    let recent_deliveries = state.store.list_deliveries(None, 200)?;

    let usable = |sid: &str| {
        let trimmed = sid.trim();
        !trimmed.is_empty()
            && auto_candidate_is_available(state, room_id, &peer.id, trimmed)
            && !is_session_owned_by_other_peer(
                state,
                &peer.id,
                trimmed,
                room_id,
                &room_msgs,
                &recent_deliveries,
            )
    };

    if let Some(sid) = parent
        .from_session
        .as_deref()
        .map(str::trim)
        .filter(|sid| usable(sid))
        && can_resume_target_session(state, peer, sid).await
    {
        return Ok(Some(sid.to_string()));
    }

    for sid in room_msgs
        .iter()
        .rev()
        .filter(|m| m.from_peer == peer.id)
        .filter_map(|m| m.from_session.as_deref())
        .map(str::trim)
        .filter(|sid| usable(sid))
    {
        if can_resume_target_session(state, peer, sid).await {
            return Ok(Some(sid.to_string()));
        }
    }

    for sid in recent_deliveries
        .iter()
        .filter(|d| {
            d.room_id == room_id
                && d.target_peer == peer.id
                && d.status == DeliveryStatus::Delivered
        })
        .filter_map(|d| d.target_session.as_deref())
        .map(str::trim)
        .filter(|sid| usable(sid))
    {
        if can_resume_target_session(state, peer, sid).await {
            return Ok(Some(sid.to_string()));
        }
    }

    Ok(None)
}

async fn can_resume_target_session(
    state: &Arc<HubState>,
    peer: &PeerProfile,
    session_id: &str,
) -> bool {
    if let Some(adapter) = state.runtime_adapter(peer.harness_kind) {
        adapter.can_resume_session(peer, session_id).await
    } else {
        true
    }
}

fn workspace_paths_match(a: &str, b: &str) -> bool {
    fn norm(p: &str) -> String {
        let t = p.trim().replace('\\', "/");
        let t = t.trim_end_matches('/');
        if t.is_empty() {
            "/".to_string()
        } else {
            t.to_string()
        }
    }
    norm(a) == norm(b)
}

pub fn notify_origin_delivery_status(state: &Arc<HubState>, delivery: &DeliveryRecord) {
    let Ok(Some((origin_hub_id, origin_delivery_id, origin_room_id))) =
        state.store.get_delivery_origin_meta(&delivery.id)
    else {
        return;
    };
    let state_clone = Arc::clone(state);
    let delivery_clone = delivery.clone();
    tokio::spawn(async move {
        state_clone
            .federation
            .push_delivery_status_update(
                &state_clone,
                &origin_hub_id,
                &origin_room_id,
                &origin_delivery_id,
                &delivery_clone,
            )
            .await;
    });
}

pub(crate) async fn describe_wait_reason(
    state: &Arc<HubState>,
    peer: &PeerProfile,
    session_key: &str,
) -> String {
    if state.store.is_paused().unwrap_or(false) {
        return PAUSED_REASON.to_string();
    }
    if matches!(peer.endpoint, PeerEndpoint::Remote { .. }) {
        return "remote_peer_offline: remote hub/peer is currently offline".to_string();
    }
    if let Some(adapter) = state.runtime_adapter(peer.harness_kind) {
        if !adapter.is_online(peer).await {
            return format!("peer_offline: target peer '{}' is offline", peer.id);
        }
        if is_new_session_key(session_key) && !peer.permissions.allow_new_session {
            return format!(
                "new_session_disallowed: target peer '{}' has allow_new_session=false",
                peer.id
            );
        }
        if let Some(reason) = adapter.session_wait_reason(peer, session_key).await {
            return reason;
        }
        return format!("session_busy: target session on '{}' is not idle", peer.id);
    }
    if !state.ws_bus.is_connected(&peer.id).await {
        #[cfg(not(feature = "bundled-adapters"))]
        if let Some(hint) = crate::plugins::missing_hint(peer.harness_kind) {
            return hint;
        }
        return format!(
            "peer_offline: adapter WebSocket for '{}' is disconnected",
            peer.id
        );
    }
    if is_new_session_key(session_key) {
        return format!(
            "new_session_disallowed: target peer '{}' has allow_new_session=false",
            peer.id
        );
    }
    match state
        .store
        .get_session(&peer.id, session_key)
        .ok()
        .flatten()
        .map(|s| s.run_state)
    {
        Some(RunState::WaitingApproval) => {
            "waiting_approval: target session is awaiting user approval".to_string()
        }
        Some(RunState::Busy) => "session_busy: target session is currently busy".to_string(),
        _ => format!("session_busy: target session on '{}' is not idle", peer.id),
    }
}

pub fn spawn_queue_worker(state: Arc<HubState>) {
    tokio::spawn(async move {
        if let Ok(recovered) = state.store.recover_deliveries_on_boot() {
            for d in recovered {
                state.broadcast_ui(WsUiEvent::DeliveryUpdated(d));
            }
        }
        let mut last_reconcile = Instant::now() - Duration::from_secs(30);

        loop {
            if state.is_sleeping() {
                state.sleep_wake_notify.notified().await;
                continue;
            }
            if last_reconcile.elapsed() >= Duration::from_secs(30) {
                last_reconcile = Instant::now();
                if state
                    .antigravity_adapter()
                    .has_busy_sessions("antigravity")
                    .await
                    && let Ok(Some(agy_peer)) = state.store.get_peer("antigravity")
                {
                    let changed = state
                        .antigravity_adapter()
                        .reconcile_busy_sessions(&agy_peer)
                        .await;
                    if !changed.is_empty() {
                        for sess in changed {
                            state.broadcast_ui(WsUiEvent::SessionUpdated(sess));
                        }
                        state.broadcast_peer_update("antigravity").await;
                    }
                }
            }
            let next_deadline = match run_queue_tick(&state).await {
                Ok(deadline) => deadline,
                Err(e) => {
                    tracing::error!("queue tick error: {e}");
                    None
                }
            };

            let lease_deadline = state
                .store
                .earliest_active_cloud_lease_until()
                .ok()
                .flatten()
                .map(|lease_ms| {
                    let wait_ms = lease_ms.saturating_sub(now_unix_ms()).max(50) as u64;
                    Instant::now() + Duration::from_millis(wait_ms)
                });

            let combined_deadline = match (next_deadline, lease_deadline) {
                (Some(a), Some(b)) => Some(a.min(b)),
                (Some(a), None) => Some(a),
                (None, Some(b)) => Some(b),
                (None, None) => None,
            };

            let sleep_target = match combined_deadline {
                Some(dl) => dl.min(Instant::now() + Duration::from_secs(10)),
                None => Instant::now() + Duration::from_secs(60),
            };

            tokio::select! {
                _ = state.queue_notify.notified() => {}
                _ = state.sleep_wake_notify.notified() => {}
                _ = sleep_until(sleep_target) => {}
            }
        }
    });
}

struct SessionDispatch {
    state: Arc<HubState>,
    key: (String, String),
}

impl Drop for SessionDispatch {
    fn drop(&mut self) {
        self.state
            .hub_inbox
            .dispatching
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&self.key);
        self.state.queue_notify.notify_one();
    }
}

fn allows_unscoped_auto_waiter(state: &HubState, d: &DeliveryRecord) -> bool {
    d.target_session.is_none()
        && state.hub_inbox.has_peer_waiter(&d.target_peer)
        && state
            .store
            .get_peer(&d.target_peer)
            .ok()
            .flatten()
            .is_some_and(|peer| !room_scoped_auto(&peer))
}

fn waiting_for_reader(state: &HubState, d: &DeliveryRecord) -> Result<bool> {
    if !state.hub_inbox.has_room_waiter(&d.room_id)
        && !state.hub_inbox.has_peer_waiter(&d.target_peer)
        && !state.hub_inbox.awaiting_room_ack(&d.id)
    {
        return Ok(false);
    }
    if !state
        .store
        .get_peer(&d.target_peer)?
        .is_some_and(|p| matches!(p.endpoint, PeerEndpoint::Local))
    {
        return Ok(false);
    }
    Ok((matches!(d.session_strategy, SessionStrategy::Auto)
        && allows_unscoped_auto_waiter(state, d))
        || state
            .store
            .get_message(&d.message_id)?
            .is_some_and(|m| state.hub_inbox.absorbs(d, &m, state)))
}

/// Evaluates all pending deliveries and returns the earliest `Instant` at which a `Debouncing`
/// batch should be re-evaluated for dispatch.
pub async fn run_queue_tick(state: &Arc<HubState>) -> Result<Option<Instant>> {
    let paused = state.store.is_paused()?;
    let reclaimed = state.store.reclaim_expired_cloud_leases(now_unix_ms())?;
    for d in reclaimed {
        state.broadcast_ui(WsUiEvent::DeliveryUpdated(d.clone()));
        state.hub_inbox.notify_cloud_peer(&d.target_peer).await;
        state.broadcast_peer_update(&d.target_peer).await;
    }
    let pending = state.store.list_pending_deliveries()?;
    if pending.is_empty() {
        return Ok(None);
    }

    if paused {
        let _guard = state.lock_delivery_updates();
        if !state.store.is_paused()? {
            state.queue_notify.notify_one();
            return Ok(None);
        }
        for d in pending {
            if delivery_targets_cloud_pull(state, &d)
                || d.wait_reason.as_deref() == Some(LOCAL_PULL_PENDING)
                || state.store.is_room_paused(&d.room_id)?
                || state.store.get_delivery(&d.id)?.as_ref() != Some(&d)
            {
                continue;
            }
            let needs_update = matches!(
                d.status,
                DeliveryStatus::Debouncing | DeliveryStatus::Queued
            ) || (d.status == DeliveryStatus::WaitingIdle
                && d.wait_reason.as_deref() != Some(PAUSED_REASON));
            if needs_update
                && let Some(updated) = state.store.update_delivery(
                    &d.id,
                    DeliveryStatus::WaitingIdle,
                    None,
                    None,
                    None,
                    Some(None),
                    None,
                )?
            {
                let updated = state
                    .store
                    .set_delivery_wait_reason(&updated.id, Some(PAUSED_REASON))?
                    .unwrap_or(updated);
                state.broadcast_ui(WsUiEvent::DeliveryUpdated(updated.clone()));
                notify_origin_delivery_status(state, &updated);
            }
        }
        return Ok(None);
    }

    let mut runnable = Vec::with_capacity(pending.len());
    for d in pending {
        if state.store.request_is_stopped(&d.message_id)? {
            continue;
        }
        if !handoff_still_local(state, &d)? {
            let _guard = state.lock_delivery_updates();
            let cancelled = DeliveryRecord {
                status: DeliveryStatus::Cancelled,
                wait_reason: None,
                debounce_until: None,
                next_retry_at: None,
                ..d.clone()
            };
            if let Some(row) = state.store.update_delivery_if_current(&d, &cancelled, false)? {
                state.broadcast_ui(WsUiEvent::DeliveryUpdated(row));
            }
            continue;
        }
        if state.store.is_room_paused(&d.room_id)? {
            if d.wait_reason.as_deref() != Some(ROOM_PAUSED_REASON)
                && let Some(updated) = state.store.update_delivery(
                    &d.id,
                    DeliveryStatus::WaitingIdle,
                    None,
                    None,
                    None,
                    Some(None),
                    None,
                )?
            {
                let updated = state
                    .store
                    .set_delivery_wait_reason(&updated.id, Some(ROOM_PAUSED_REASON))?
                    .unwrap_or(updated);
                state.broadcast_ui(WsUiEvent::DeliveryUpdated(updated));
            }
            continue;
        }
        runnable.push(d);
    }
    let pending = runnable;

    // Persistent local pulls have their own reader. Even an idle runtime must
    // not dispatch them while no listener is connected.
    let (pulls, pending): (Vec<_>, Vec<_>) = pending.into_iter()
        .partition(|d| d.wait_reason.as_deref() == Some(LOCAL_PULL_PENDING));
    let mut notified = HashSet::new();
    for d in &pulls {
        if notified.insert(&d.target_peer) {
            state.hub_inbox.notify_local_pull(state, &d.target_peer).await;
        }
    }
    refresh_runtime_adapter_states(state, &pending).await;

    let now_ms = now_unix_ms();
    let mut earliest_deadline_ms: Option<i64> = None;

    // Group by (target_peer, session_key)
    let mut groups: BTreeMap<(String, String), Vec<DeliveryRecord>> = BTreeMap::new();
    for mut d in pending {
        // CloudPull deliveries are owned by the pull inbox (/federation/inbox), never push tick.
        if delivery_targets_cloud_pull(state, &d) {
            continue;
        }
        if let Some(retry_at) = d.next_retry_at
            && retry_at > now_ms
        {
            earliest_deadline_ms = Some(earliest_deadline_ms.map_or(retry_at, |m| m.min(retry_at)));
            continue;
        }
        if matches!(d.session_strategy, SessionStrategy::Auto)
            && let Some(sid) = d.target_session.as_deref()
            && !auto_candidate_is_available(state, &d.room_id, &d.target_peer, sid)
        {
            let _guard = state.lock_delivery_updates();
            if state.store.get_delivery(&d.id)?.as_ref() != Some(&d) {
                continue;
            }
            let Some(updated) = state.store.clear_pending_auto_session(&d.id)? else {
                continue;
            };
            d = updated;
            state.broadcast_ui(WsUiEvent::DeliveryUpdated(d.clone()));
        }
        if waiting_for_reader(state, &d)? {
            if matches!(d.session_strategy, SessionStrategy::Auto)
                && allows_unscoped_auto_waiter(state, &d)
                && let Some(message) = state.store.get_message(&d.message_id)?
                && !state.hub_inbox.absorbs(&d, &message, state)
            {
                state.hub_inbox.offer_delivery(state, &d, message).await;
            }
            let check = now_ms + 250;
            earliest_deadline_ms = Some(earliest_deadline_ms.map_or(check, |m| m.min(check)));
            continue;
        }
        if d.target_session.is_none()
            && matches!(d.session_strategy, SessionStrategy::Auto)
            && let Ok(Some(peer)) = state.store.get_peer(&d.target_peer)
        {
            let msg = state.store.get_message(&d.message_id).ok().flatten();
            let reply_to = msg.as_ref().and_then(|m| m.reply_to.as_deref());
            let from_peer = msg
                .as_ref()
                .map(|m| m.from_peer.as_str())
                .unwrap_or(d.from_peer.as_str());
            let from_session = msg.as_ref().and_then(|m| m.from_session.as_deref());
            if let Ok(Some(resolved)) = resolve_initial_session(
                state,
                &peer,
                &d.session_strategy,
                &d.room_id,
                reply_to,
                from_peer,
                from_session,
            )
            .await
            {
                let _guard = state.lock_delivery_updates();
                if state.store.get_delivery(&d.id)?.as_ref() != Some(&d) {
                    continue;
                }
                if !auto_candidate_is_available(state, &d.room_id, &d.target_peer, &resolved) {
                    state.queue_notify.notify_one();
                    continue;
                }
                if let Some(updated) = state.store.update_delivery(
                    &d.id,
                    d.status,
                    Some(&resolved),
                    None,
                    None,
                    None,
                    None,
                )? {
                    d = updated;
                } else {
                    continue;
                }
            }
        }
        let session_key = d
            .target_session
            .clone()
            .unwrap_or_else(|| match d.session_strategy {
                SessionStrategy::New { .. } => format!("__new__:{}:{}", d.room_id, d.id),
                _ => format!("__new__:{}", d.room_id),
            });
        groups
            .entry((d.target_peer.clone(), session_key))
            .or_default()
            .push(d);
    }

    for ((peer_id, session_key), deliveries) in groups {
        let Some(peer) = state.store.get_peer(&peer_id)? else {
            let _guard = state.lock_delivery_updates();
            for d in deliveries {
                if state.store.get_delivery(&d.id)?.as_ref() != Some(&d) {
                    continue;
                }
                if let Some(updated) = state.store.update_delivery(
                    &d.id,
                    DeliveryStatus::Failed,
                    None,
                    Some(d.attempts + 1),
                    Some(Some("unknown target peer")),
                    Some(None),
                    None,
                )? {
                    state.broadcast_ui(WsUiEvent::DeliveryUpdated(updated));
                }
            }
            continue;
        };

        let mut is_idle = is_target_idle(state, &peer, &session_key).await?;
        // Unblock `Auto` or `Existing { fallback_to_new: true }` deliveries pinned to an idle
        // unlistened App-only session by letting them proceed into dispatch, where the adapter
        // can open a fresh visible conversation.
        if !is_idle
            && !is_new_session_key(&session_key)
            && peer.permissions.allow_new_session
            && deliveries.iter().all(|d| {
                matches!(
                    d.session_strategy,
                    SessionStrategy::Auto
                        | SessionStrategy::Existing {
                            fallback_to_new: true,
                            ..
                        }
                )
            })
            && let Some(adapter) = state.runtime_adapter(peer.harness_kind)
            && adapter.is_online(&peer).await
            && !adapter.can_resume_session(&peer, &session_key).await
        {
            is_idle = true;
        }
        let wait_reason = if is_idle {
            None
        } else {
            Some(describe_wait_reason(state, &peer, &session_key).await)
        };

        // A room ACK, pause, or concurrent tick may have won while the adapter was probed.
        // Keep the final snapshot check and claim together, without locking across awaits.
        let _guard = state.lock_delivery_updates();
        if state.store.is_paused()? {
            state.queue_notify.notify_one();
            return Ok(None);
        }
        let key = (peer_id.clone(), session_key.clone());
        if state
            .hub_inbox
            .dispatching
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .contains(&key)
        {
            // The owning dispatch schedules another tick on exit.
            continue;
        }
        let mut current = Vec::with_capacity(deliveries.len());
        for d in deliveries {
            if state.store.get_delivery(&d.id)?.as_ref() == Some(&d) {
                if matches!(d.session_strategy, SessionStrategy::Auto)
                    && d.target_session.as_deref().is_some_and(|sid| {
                        !auto_candidate_is_available(state, &d.room_id, &d.target_peer, sid)
                    })
                {
                    if let Some(updated) = state.store.clear_pending_auto_session(&d.id)? {
                        state.broadcast_ui(WsUiEvent::DeliveryUpdated(updated));
                    }
                    state.queue_notify.notify_one();
                    continue;
                }
                if waiting_for_reader(state, &d)? {
                    let check = now_ms + 250;
                    earliest_deadline_ms =
                        Some(earliest_deadline_ms.map_or(check, |m| m.min(check)));
                    continue;
                }
                current.push(d);
            }
        }
        if let Some(reason) = wait_reason {
            for d in current {
                let needs_update = d.status != DeliveryStatus::WaitingIdle
                    || d.debounce_until.is_some()
                    || d.wait_reason.as_deref() != Some(reason.as_str());
                if needs_update
                    && let Some(updated) = state.store.update_delivery(
                        &d.id,
                        DeliveryStatus::WaitingIdle,
                        None,
                        None,
                        None,
                        Some(None),
                        None,
                    )?
                {
                    let updated = state
                        .store
                        .set_delivery_wait_reason(&updated.id, Some(&reason))?
                        .unwrap_or(updated);
                    state.broadcast_ui(WsUiEvent::DeliveryUpdated(updated.clone()));
                    notify_origin_delivery_status(state, &updated);
                }
            }
            continue;
        }

        // Target is IDLE: move Queued/WaitingIdle -> Debouncing, or dispatch ready Debouncing batch
        let debounce_ms = peer.permissions.debounce_ms as i64;
        let mut debouncing_batch: Vec<DeliveryRecord> = Vec::new();

        for d in current {
            match d.status {
                DeliveryStatus::Queued | DeliveryStatus::WaitingIdle => {
                    let dl = now_ms + debounce_ms;
                    if let Some(updated) = state.store.update_delivery(
                        &d.id,
                        DeliveryStatus::Debouncing,
                        None,
                        None,
                        None,
                        Some(Some(dl)),
                        None,
                    )? {
                        let updated = state
                            .store
                            .set_delivery_wait_reason(&updated.id, None)?
                            .unwrap_or(updated);
                        state.broadcast_ui(WsUiEvent::DeliveryUpdated(updated.clone()));
                        debouncing_batch.push(updated);
                    }
                }
                DeliveryStatus::Debouncing => debouncing_batch.push(d),
                _ => {}
            }
        }

        // Debounce each room independently. Traffic in one room must not keep
        // extending another room's deadline on this session.
        let mut deadlines = BTreeMap::new();
        for d in &debouncing_batch {
            let deadline = d.debounce_until.unwrap_or(now_ms + debounce_ms);
            let latest = deadlines.entry(d.room_id.as_str()).or_insert(deadline);
            *latest = (*latest).max(deadline);
        }

        // Claim ready rows in their original order, then serialize their adapter calls.
        let mut dispatched = Vec::new();
        for d in &debouncing_batch {
            let deadline = deadlines[d.room_id.as_str()];
            if deadline > now_ms {
                earliest_deadline_ms =
                    Some(earliest_deadline_ms.map_or(deadline, |m| m.min(deadline)));
                continue;
            }
            let local = matches!(peer.endpoint, PeerEndpoint::Local);
            let reserved = DeliveryRecord {
                status: DeliveryStatus::Dispatched,
                attempts: d.attempts + u32::from(!local),
                wait_reason: local.then(|| AWAITING_DISPATCH_START.to_owned()),
                debounce_until: None,
                next_retry_at: None,
                ..d.clone()
            };
            if let Some(updated) = state.store.update_delivery_if_current(d, &reserved, true)? {
                state.broadcast_ui(WsUiEvent::DeliveryUpdated(updated.clone()));
                dispatched.push(updated);
            }
        }

        if !dispatched.is_empty() {
            state
                .hub_inbox
                .dispatching
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .insert(key.clone());
            let owner = SessionDispatch {
                state: Arc::clone(state),
                key,
            };
            let state_clone = Arc::clone(state);
            tokio::spawn(async move {
                let _owner = owner;
                // Each adapter request carries one room ID. Preserve session order when
                // consecutive messages belong to different rooms.
                for batch in dispatched.chunk_by(|a, b| {
                    // Federation carries the identity and parent of each original message.
                    !matches!(peer.endpoint, PeerEndpoint::Remote { .. })
                        && a.room_id == b.room_id
                        // One completion must have exactly one request lineage.
                        && !state_clone.store.is_room_ai_handoff_enabled(&a.room_id).unwrap_or(true)
                        && a.session_strategy == b.session_strategy
                        && a.model == b.model
                }) {
                    let active: Vec<_> = batch
                        .iter()
                        .filter(|d| still_dispatched(&state_clone, d))
                        .cloned()
                        .collect();
                    if !active.is_empty() {
                        dispatch_batch(
                            Arc::clone(&state_clone),
                            peer.clone(),
                            session_key.clone(),
                            &active,
                        )
                        .await;
                    }
                }
            });
        }
    }

    Ok(earliest_deadline_ms.map(|dl| {
        let remaining_ms = (dl - now_unix_ms()).max(1) as u64;
        Instant::now() + Duration::from_millis(remaining_ms)
    }))
}

async fn refresh_runtime_adapter_states(state: &Arc<HubState>, pending: &[DeliveryRecord]) {
    let mut by_peer: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let mut seen: HashSet<(String, String)> = HashSet::new();
    for d in pending {
        let Some(ref sid) = d.target_session else {
            continue;
        };
        if seen.insert((d.target_peer.clone(), sid.clone())) {
            by_peer
                .entry(d.target_peer.clone())
                .or_default()
                .push(sid.clone());
        }
    }

    for (peer_id, sids) in by_peer {
        let Ok(Some(peer)) = state.store.get_peer(&peer_id) else {
            continue;
        };
        if matches!(peer.endpoint, PeerEndpoint::CloudPull { .. }) {
            continue;
        }
        let Some(adapter) = state.runtime_adapter(peer.harness_kind) else {
            continue;
        };
        if let Ok(refreshed) = adapter.refresh_session_states(&peer, &sids).await {
            for sess in refreshed {
                let prev = state
                    .store
                    .get_session(&peer.id, &sess.session_id)
                    .ok()
                    .flatten()
                    .map(|s| s.run_state);
                let _ = state.store.upsert_session(&sess);
                if prev != Some(sess.run_state) {
                    state.broadcast_ui(WsUiEvent::SessionUpdated(sess));
                }
            }
        }
    }
}

pub(crate) async fn is_target_idle(
    state: &Arc<HubState>,
    peer: &PeerProfile,
    session_key: &str,
) -> Result<bool> {
    if let PeerEndpoint::Remote {
        remote_hub_id: Some(_),
        ..
    } = peer.endpoint
    {
        return Ok(state.federation.is_remote_peer_online(peer).await);
    }
    if matches!(peer.endpoint, PeerEndpoint::Remote { .. }) {
        return Ok(true);
    }

    if let Some(adapter) = state.runtime_adapter(peer.harness_kind) {
        if !adapter.is_online(peer).await {
            return Ok(false);
        }
        if is_new_session_key(session_key) && !peer.permissions.allow_new_session {
            return Ok(false);
        }
        return adapter.is_session_idle(peer, session_key).await;
    }

    if !state.ws_bus.is_connected(&peer.id).await {
        return Ok(false);
    }
    if is_new_session_key(session_key) {
        return Ok(peer.permissions.allow_new_session);
    }
    let session = state.store.get_session(&peer.id, session_key)?;
    Ok(session.is_some_and(|s| s.run_state == RunState::Idle))
}

// An ACK or cancellation may finish a delivery before the adapter returns.
// Mid-flight CLI session discovery may bind `target_session` (and advance
// `updated_at`) on this same in-flight attempt, so CAS callers must compare
// against the freshly loaded row while holding `lock_delivery_updates`.
fn current_dispatched(state: &HubState, claim: &DeliveryRecord) -> Option<DeliveryRecord> {
    let current = state.store.get_delivery(&claim.id).ok()??;
    if current.status != DeliveryStatus::Dispatched
        || current.attempts != claim.attempts
        || current.wait_reason != claim.wait_reason
    {
        return None;
    }
    let same_or_discovered_session = current.target_session == claim.target_session
        || (claim.target_session.as_deref().is_none_or(is_new_session_key)
            && current
                .target_session
                .as_deref()
                .is_some_and(|s| !s.is_empty() && !is_new_session_key(s)));
    same_or_discovered_session.then_some(current)
}

fn still_dispatched(state: &HubState, claim: &DeliveryRecord) -> bool {
    current_dispatched(state, claim).is_some()
}

fn cancel_stopped_dispatch(state: &Arc<HubState>, claim: &DeliveryRecord) {
    let _guard = state.lock_delivery_updates();
    let Some(current) = current_dispatched(state, claim) else {
        return;
    };
    let next = DeliveryRecord {
        status: DeliveryStatus::Cancelled,
        wait_reason: None,
        debounce_until: None,
        next_retry_at: None,
        ..current.clone()
    };
    if let Ok(Some(updated)) = state.store.update_delivery_if_current(&current, &next, false) {
        state.broadcast_ui(WsUiEvent::DeliveryUpdated(updated.clone()));
        notify_origin_delivery_status(state, &updated);
    }
}

async fn dispatch_batch(
    state: Arc<HubState>,
    peer: PeerProfile,
    session_key: String,
    batch: &[DeliveryRecord],
) {
    let batch: Vec<_> = batch
        .iter()
        .filter_map(|delivery| {
            if !handoff_still_local(&state, delivery).unwrap_or(false)
                || (delivery.id.starts_with(LOCAL_HANDOFF_PREFIX)
                    && !matches!(peer.endpoint, PeerEndpoint::Local))
                || state.store.request_is_stopped(&delivery.message_id).unwrap_or(false)
            {
                cancel_stopped_dispatch(&state, delivery);
                None
            } else {
                Some(delivery.clone())
            }
        })
        .collect();
    if batch.is_empty() {
        return;
    }
    let mut messages = Vec::with_capacity(batch.len());
    for d in &batch {
        if let Ok(Some(m)) = state.store.get_message(&d.message_id) {
            messages.push(m);
        }
    }
    if messages.len() != batch.len() {
        handle_batch_failure(
            &state,
            &peer,
            &batch,
            &FlockError::Internal("messages missing from store".into()),
        )
        .await;
        return;
    }

    let first_msg = &messages[0];
    let first_delivery = &batch[0];

    if matches!(&peer.endpoint, PeerEndpoint::Remote { .. }) {
        let remote_content = format_remote_dispatch_content(&messages);
        let outcome = state
            .federation
            .dispatch_message_to_remote(&state, &peer, first_msg, first_delivery, &remote_content)
            .await;
        match outcome {
            Ok(remote_out) => {
                if let (Some(remote_did), Some(remote_status)) = (
                    remote_out.remote_delivery_id.as_deref(),
                    remote_out.remote_status,
                ) && !remote_status.is_terminal()
                {
                    for d in &batch {
                        let _guard = state.lock_delivery_updates();
                        if !still_dispatched(&state, d) {
                            continue;
                        }
                        if let Ok(Some(updated)) = state.store.set_delivery_remote_waiting(
                            &d.id,
                            remote_out.delivered_session.as_deref(),
                            remote_did,
                            remote_status,
                            remote_out.remote_wait_reason.as_deref(),
                        ) {
                            state.broadcast_ui(WsUiEvent::DeliveryUpdated(updated));
                        }
                    }
                } else {
                    let now = now_unix_ms();
                    for d in &batch {
                        let _guard = state.lock_delivery_updates();
                        if !still_dispatched(&state, d) {
                            continue;
                        }
                        if let Ok(Some(updated)) = state.store.update_delivery(
                            &d.id,
                            DeliveryStatus::Delivered,
                            remote_out.delivered_session.as_deref(),
                            None,
                            Some(None),
                            Some(None),
                            Some(Some(now)),
                        ) {
                            let _ = state.store.set_delivery_wait_reason(&updated.id, None);
                            let refreshed = state
                                .store
                                .get_delivery(&updated.id)
                                .ok()
                                .flatten()
                                .unwrap_or(updated);
                            state.broadcast_ui(WsUiEvent::DeliveryUpdated(refreshed));
                        }
                    }
                }
                state.broadcast_peer_update(&peer.id).await;
                state.schedule_background_index();
            }
            Err(e) => {
                handle_batch_failure(&state, &peer, &batch, &e).await;
                state.broadcast_peer_update(&peer.id).await;
            }
        }
        return;
    }

    let adapter = state.runtime_adapter(peer.harness_kind);
    let mut reserved = batch.to_vec();
    let (started, request, ws_connected) = loop {
        // Async preparation may outlive a cancellation. If even one item
        // changed, rebuild the prompt and workspace from the remaining rows.
        let request = if adapter.is_some() {
            Some(
                prepare_runtime_request(
                    &state, &peer, &session_key, &reserved[0], &messages, None,
                )
                .await,
            )
        } else {
            None
        };
        let connected = adapter.is_none() && state.ws_bus.is_connected(&peer.id).await;
        let _guard = state.lock_delivery_updates();
        match state.store.start_reserved_deliveries(&reserved) {
            Ok(Some(started)) => {
                for d in &started {
                    state.broadcast_ui(WsUiEvent::DeliveryUpdated(d.clone()));
                }
                break (started, request, connected);
            }
            Ok(None) if matches!(state.store.is_paused(), Ok(false)) => {
                let count = reserved.len();
                (reserved, messages) = reserved
                    .into_iter()
                    .zip(messages)
                    .filter(|(d, _)| {
                        matches!(state.store.get_delivery(&d.id), Ok(Some(row)) if &row == d)
                    })
                    .unzip();
                if reserved.is_empty() {
                    return;
                }
                if reserved.len() < count {
                    continue;
                }
            }
            Err(error) => tracing::warn!(%error, "failed to start reserved deliveries"),
            _ => {}
        }
        // No adapter call was made. Relinquish only our own reservations.
        let paused = matches!(state.store.is_paused(), Ok(true));
        for d in &reserved {
            let held = DeliveryRecord {
                status: if paused { DeliveryStatus::WaitingIdle } else { DeliveryStatus::Queued },
                wait_reason: paused.then(|| PAUSED_REASON.to_owned()),
                ..d.clone()
            };
            if let Ok(Some(row)) = state.store.update_delivery_if_current(d, &held, false) {
                state.broadcast_ui(WsUiEvent::DeliveryUpdated(row.clone()));
                notify_origin_delivery_status(&state, &row);
            }
        }
        return;
    };
    let batch = started.as_slice();
    let first_msg = &messages[0];
    let result = match (adapter, request) {
        (Some(adapter), Some(Ok(req))) => {
            let dispatch = async {
                match send_runtime_request(&state, &adapter, &peer, &messages, req).await {
                    Ok(RuntimeDispatchResult::Delivered { session_id, .. }) => Ok(session_id),
                    Ok(RuntimeDispatchResult::DeferredBusy(reason)) => {
                        Err(FlockError::Internal(reason))
                    }
                    Err(error) => Err(error),
                }
            };
            #[cfg(feature = "bundled-adapters")]
            let dispatch = state.with_cli_session_discovery(&peer, &session_key, batch, dispatch);
            dispatch.await
        }
        (_, Some(Err(error))) => Err(error),
        _ if ws_connected => {
            dispatch_ws_adapter(
                &state,
                &peer.id,
                &session_key,
                &batch[0],
                first_msg,
                &format_batched_prompt(&messages),
            )
            .await
        }
        _ => Err(FlockError::Internal(format!(
            "peer '{}' has no active runtime adapter or WebSocket channel",
            peer.id
        ))),
    };

    let mut event = flock_store::Diagnostic::new(
        flock_store::LogSource::Daemon,
        if result.is_ok() { flock_store::LogLevel::Info } else { flock_store::LogLevel::Error },
        &format!("adapter.{:?}", peer.harness_kind),
        if result.is_ok() { "dispatch completed" } else { "dispatch failed" },
    );
    event.correlation = first_msg.id.trim_start_matches("msg-").parse().ok();
    flock_store::record_diagnostic(event);
    match result {
        Ok(delivered_session) => {
            let now = now_unix_ms();
            for d in batch {
                let _guard = state.lock_delivery_updates();
                let Some(current) = current_dispatched(&state, d) else {
                    continue;
                };
                let next = DeliveryRecord {
                    status: DeliveryStatus::Delivered,
                    target_session: delivered_session
                        .clone()
                        .or_else(|| current.target_session.clone()),
                    last_error: None,
                    delivered_at: Some(now),
                    ..current.clone()
                };
                if let Ok(Some(updated)) =
                    state.store.update_delivery_if_current(&current, &next, false)
                {
                    state.broadcast_ui(WsUiEvent::DeliveryUpdated(updated.clone()));
                    notify_origin_delivery_status(&state, &updated);
                }
            }
            state.broadcast_peer_update(&peer.id).await;
            state.schedule_background_index();
        }
        Err(e) => {
            handle_batch_failure(&state, &peer, batch, &e).await;
            state.broadcast_peer_update(&peer.id).await;
        }
    }
}

pub(crate) async fn dispatch_ws_adapter(
    state: &Arc<HubState>,
    peer_id: &str,
    session_key: &str,
    first_delivery: &DeliveryRecord,
    first_msg: &ChatMessage,
    prompt_text: &str,
) -> Result<Option<String>> {
    let target_session = if !is_new_session_key(session_key) {
        session_key.to_string()
    } else {
        let (title, cwd) = match &first_delivery.session_strategy {
            SessionStrategy::New { title, cwd } => (title.clone(), cwd.clone()),
            _ => (None, None),
        };
        let created = state
            .ws_bus
            .send_rpc(
                peer_id,
                "create_session",
                json!({
                    "title": title,
                    "cwd": cwd,
                }),
                Duration::from_secs(10),
            )
            .await?;
        extract_session_id(&created).ok_or_else(|| {
            FlockError::Internal("create_session RPC response missing session_id".to_string())
        })?
    };

    state
        .ws_bus
        .send_rpc(
            peer_id,
            "inject_prompt",
            json!({
                "session_id": target_session,
                "text": prompt_text,
                "request_id": Uuid::new_v4().to_string(),
                "room_id": first_msg.room_id,
                "message_id": first_msg.id,
                "from_peer": first_msg.from_peer,
            }),
            Duration::from_secs(15),
        )
        .await?;

    Ok(Some(target_session))
}



pub(crate) enum RuntimeDispatchResult {
    Delivered {
        session_id: Option<String>,
        channel: String,
    },
    DeferredBusy(String),
}

fn is_transient_busy_defer(reason: &str) -> bool {
    let lower = reason.to_ascii_lowercase();
    lower.contains("currently busy")
        || lower.contains("already in flight")
        || lower.contains("is busy")
}


pub(crate) async fn dispatch_runtime_adapter_with_timeout_or_busy(
    state: &Arc<HubState>,
    adapter: &Arc<dyn HarnessRuntimeAdapter>,
    peer: &PeerProfile,
    session_key: &str,
    first_delivery: &DeliveryRecord,
    messages: &[ChatMessage],
    timeout_secs: Option<u64>,
) -> Result<RuntimeDispatchResult> {
    let request = prepare_runtime_request(
        state,
        peer,
        session_key,
        first_delivery,
        messages,
        timeout_secs,
    )
    .await?;
    send_runtime_request(state, adapter, peer, messages, request).await
}

async fn prepare_runtime_request(
    state: &Arc<HubState>,
    peer: &PeerProfile,
    session_key: &str,
    first_delivery: &DeliveryRecord,
    messages: &[ChatMessage],
    timeout_secs: Option<u64>,
) -> Result<AdapterDispatchRequest> {
    let first_msg = &messages[0];
    let room = state.store.get_room(&first_msg.room_id)?;
    let room_cwd = room.as_ref().and_then(|r| r.default_cwd.as_deref());
    let caller_workspace = if !uses_local_checkout(peer) {
        resolve_caller_workspace(
            state,
            &first_msg.from_peer,
            first_msg.from_session.as_deref(),
        )
        .await
    } else if let Some(cwd) = resolve_inbound_workspace(state, &peer.id, room_cwd, None).await {
        Some(cwd)
    } else {
        let caller = resolve_caller_workspace(
            state,
            &first_msg.from_peer,
            first_msg.from_session.as_deref(),
        )
        .await;
        resolve_inbound_workspace(state, &peer.id, caller.as_deref(), None).await
    };
    let is_new_session = is_new_session_key(session_key);

    let effective_model = if first_delivery
        .model
        .as_deref()
        .is_some_and(|m| !m.trim().is_empty())
    {
        flock_core::validate_model_override(first_delivery.model.as_deref())?
    } else if let Some(room) = room {
        let candidate = room
            .peer_models
            .get(&first_delivery.target_peer)
            .or_else(|| room.peer_models.get(&peer.id))
            .map(String::as_str);
        match flock_core::validate_model_override(candidate)? {
            Some(m)
                if !matches!(peer.endpoint, PeerEndpoint::Local)
                    || peer.harness_kind.supports_cli_model_override() =>
            {
                Some(m)
            }
            _ => None,
        }
    } else {
        None
    };

    let mut strategy = first_delivery.session_strategy.clone();
    if uses_local_checkout(peer)
        && let SessionStrategy::New { cwd, .. } = &mut strategy
    {
        *cwd = resolve_inbound_workspace(state, &peer.id, cwd.as_deref(), None).await;
    }
    Ok(AdapterDispatchRequest {
        peer: peer.clone(),
        room_id: first_msg.room_id.clone(),
        session_key: session_key.to_string(),
        strategy,
        messages: messages.to_vec(),
        caller_workspace,
        is_new_session,
        timeout_secs,
        model: effective_model,
    })
}

async fn send_runtime_request(
    state: &Arc<HubState>,
    adapter: &Arc<dyn HarnessRuntimeAdapter>,
    peer: &PeerProfile,
    messages: &[ChatMessage],
    request: AdapterDispatchRequest,
) -> Result<RuntimeDispatchResult> {
    let first_msg = &messages[0];
    let dispatch_started_at = now_unix_ms();
    let outcome = adapter.dispatch(request).await?;

    if !outcome.delivered {
        let reason = outcome.defer_reason.unwrap_or_else(|| {
            format!(
                "adapter '{}' deferred delivery on channel '{}'",
                peer.id, outcome.channel
            )
        });
        if is_transient_busy_defer(&reason) {
            return Ok(RuntimeDispatchResult::DeferredBusy(reason));
        }
        return Err(FlockError::Internal(reason));
    }

    let actual_sid = outcome.actual_session_id.trim();
    let delivered_session = (!actual_sid.is_empty()).then(|| actual_sid.to_string());
    let real_usage = outcome.token_usage.clone().filter(|u| !u.is_zero());

    if let Some(ref reply) = outcome.direct_reply {
        let input_text = messages
            .iter()
            .map(|m| m.content.as_str())
            .collect::<Vec<_>>()
            .join("\n");
        let reply_token_usage = real_usage.clone().or_else(|| {
            let trimmed = reply.trim();
            (!trimmed.is_empty()).then(|| TokenUsage::estimate_from_text(&input_text, trimmed))
        });
        match post_direct_reply_if_missing(
            state,
            &peer.id,
            delivered_session.clone(),
            &first_msg.room_id,
            &first_msg.id,
            &first_msg.from_peer,
            first_msg.hop_count,
            dispatch_started_at,
            reply,
            reply_token_usage,
        )
        .await
        {
            Ok(false) => {
                if let Some(ref usage) = real_usage {
                    let _ = state.store.attach_token_usage_to_latest_peer_message(
                        &first_msg.room_id,
                        &peer.id,
                        delivered_session.as_deref(),
                        dispatch_started_at,
                        usage,
                    );
                }
            }
            Ok(true) => {}
            Err(error) => {
                // Dispatch succeeded. Retrying the prompt to repair a local reply
                // would duplicate the worker's side effects.
                tracing::warn!(message_id = %first_msg.id, %error, "failed to persist delivered reply");
            }
        }
    } else if let Some(ref usage) = real_usage {
        let _ = state.store.attach_token_usage_to_latest_peer_message(
            &first_msg.room_id,
            &peer.id,
            delivered_session.as_deref(),
            dispatch_started_at,
            usage,
        );
    }

    if outcome.channel == "cli"
        && let Some(ref sid) = delivered_session
    {
        let existing = state.store.get_session(&peer.id, sid).ok().flatten();
        let idle_session = SessionRef {
            peer_id: peer.id.clone(),
            session_id: sid.clone(),
            title: existing.as_ref().and_then(|s| s.title.clone()),
            workspace_path: existing.as_ref().and_then(|s| s.workspace_path.clone()),
            run_state: RunState::Idle,
            updated_at: now_unix_secs(),
            summary: outcome
                .direct_reply
                .as_deref()
                .and_then(|r| summarize_cli_reply(r.trim()))
                .or_else(|| existing.and_then(|s| s.summary)),
            stalled: false,
            busy_since: None,
        };
        let _ = state.store.upsert_session(&idle_session);
        state.broadcast_ui(WsUiEvent::SessionUpdated(idle_session));
        state.queue_notify.notify_one();
    }

    Ok(RuntimeDispatchResult::Delivered {
        session_id: delivered_session,
        channel: outcome.channel,
    })
}

struct HandoffTarget {
    peer: PeerProfile,
    route: Option<(SessionStrategy, Option<String>)>,
}

// The target may have been removed, disabled or rebound while queued.
// An automatic child must never follow its peer into a remote transport.
fn handoff_still_local(state: &HubState, delivery: &DeliveryRecord) -> Result<bool> {
    if !delivery.id.starts_with(LOCAL_HANDOFF_PREFIX) {
        return Ok(true);
    }
    let Some(room) = state.store.get_room(&delivery.room_id)? else {
        return Ok(false);
    };
    if room.archived || !state.store.is_room_ai_handoff_enabled(&room.id)? {
        return Ok(false);
    }
    let Some(peer) = state.store.get_peer(&delivery.target_peer)? else {
        return Ok(false);
    };
    Ok(local_member(&room, &peer)
        && peer.permissions.can_be_called
        && accepts_caller(state, &peer, &delivery.from_peer)
        && state.store.get_peer(&delivery.from_peer)?
            .is_some_and(|sender| local_member(&room, &sender) && sender.permissions.can_initiate))
}

fn accepts_caller(state: &HubState, target: &PeerProfile, sender: &str) -> bool {
    target.permissions.allowed_callers.as_ref().is_none_or(|allowed| {
        allowed.iter().any(|id| {
            id == sender || state.store.resolve_peer(id).ok().flatten()
                .is_some_and(|peer| peer.id == sender)
        })
    })
}

fn local_member(room: &flock_core::Room, peer: &PeerProfile) -> bool {
    room.members.contains(&peer.id)
        && matches!(peer.endpoint, PeerEndpoint::Local)
        && peer.harness_kind != flock_core::HarnessKind::Remote
}

async fn local_handoff_route(
    state: &Arc<HubState>,
    room: &flock_core::Room,
    reply: &ChatMessage,
    peer: &PeerProfile,
) -> Result<Option<(SessionStrategy, Option<String>)>> {
    if !local_member(room, peer) || !peer.permissions.can_be_called {
        return Ok(None);
    }
    if !accepts_caller(state, peer, &reply.from_peer) {
        return Ok(None);
    }
    if !state.is_peer_online(peer).await || !state.can_peer_push_inbound(peer).await {
        return Ok(None);
    }
    // A bound checkout takes precedence over an earlier conversation.
    if let Some(id) = state.store.peer_worktree_id(&room.id, &peer.id)?
        .or_else(|| room.worktree_id.clone())
    {
        if !peer.permissions.allow_new_session {
            return Ok(None);
        }
        let tree = crate::worktrees::linked_record(state, &id).await?;
        return Ok(Some((SessionStrategy::New { title: None, cwd: Some(tree.path) }, None)));
    }
    let session = resolve_initial_session(
        state,
        peer,
        &SessionStrategy::Auto,
        &room.id,
        reply.reply_to.as_deref(),
        &reply.from_peer,
        reply.from_session.as_deref(),
    ).await?;
    if session.is_none() && !peer.permissions.allow_new_session {
        return Ok(None);
    }
    Ok(Some((SessionStrategy::Auto, session)))
}

async fn plan_handoff(
    state: &Arc<HubState>,
    reply: &ChatMessage,
) -> Result<Vec<HandoffTarget>> {
    if reply.reply_to.is_none() || !state.store.is_room_ai_handoff_enabled(&reply.room_id)? {
        return Ok(Vec::new());
    }
    let mentions = extract_mentions(&reply.content, BodyPhase::Final);
    if mentions.is_empty() {
        return Ok(Vec::new());
    }
    let Some(room) = state.store.get_room(&reply.room_id)? else {
        return Ok(Vec::new());
    };
    let peers = state.store.list_peers()?;
    let candidates = resolve_candidates(&mentions, &RoomContext {
        room: &room,
        peers: &peers,
        sender_id: &reply.from_peer,
        paused_ids: &HashSet::new(),
        mapped_remote_ids: &HashSet::new(),
    });
    let mut targets = Vec::new();
    for candidate in candidates {
        let Some(peer) = peers.iter().find(|p| p.id == candidate.peer_id) else {
            continue;
        };
        let route = local_handoff_route(state, &room, reply, peer).await.unwrap_or_else(|error| {
            tracing::warn!(%error, "could not resolve local handoff route");
            None
        });
        targets.push(HandoffTarget { peer: peer.clone(), route });
    }
    Ok(targets)
}

fn handoff_notice(reply: &ChatMessage, reason: &str) -> ChatMessage {
    ChatMessage {
        id: format!("msg-{}", Uuid::new_v4()),
        room_id: reply.room_id.clone(),
        from_peer: "system".into(),
        from_session: None,
        content: format!("Automatic handoff blocked ({reason})."),
        reply_to: reply.reply_to.clone(),
        hop_count: reply.hop_count,
        attachments: Vec::new(),
        created_at: now_unix_ms(),
        token_usage: None,
    }
}

fn publish_handoff(
    state: &Arc<HubState>,
    reply: &ChatMessage,
    started_at: i64,
    mut targets: Vec<HandoffTarget>,
) -> Result<(bool, Vec<DeliveryRecord>, Option<ChatMessage>)> {
    let publication = state.hub_inbox.publication(&reply.room_id);
    let _publication = publication.lock().unwrap_or_else(|e| e.into_inner());
    let _guard = state.lock_delivery_updates();
    let room = state.store.get_room(&reply.room_id)?
        .ok_or_else(|| FlockError::NotFound("missing handoff room".into()))?;
    let sender = state.store.get_peer(&reply.from_peer)?
        .filter(|p| local_member(&room, p) && p.permissions.can_initiate && !room.archived);
    for target in &mut targets {
        let peer = &target.peer;
        if !local_member(&room, peer) || state.store.get_peer(&peer.id)?.as_ref() != Some(peer)
            || target.route.as_ref().and_then(|(_, sid)| sid.as_deref()).is_some_and(|sid| {
                !auto_candidate_is_available(state, &room.id, &peer.id, sid)
            })
        {
            target.route = None;
        }
    }
    state.store.publish_handoff_reply(reply, started_at, |snapshot| {
        // The query scopes this set to the same author, session and dispatch.
        let turn = (room.id.as_str(), reply.reply_to.as_deref().unwrap_or_default());
        let key = |peer: &str| HandoffKey::new(turn, peer, "handoff");
        let mut sent: HashSet<_> = snapshot.previous.iter().map(|id| key(id)).collect();
        let mut deliveries = Vec::new();
        let mut blocked = None;
        let now = now_unix_ms();
        let active = snapshot.in_flight.values().copied().sum::<u32>();
        for target in targets {
            if !sent.insert(key(&target.peer.id)) {
                continue;
            }
            let (Some(sender), Some((strategy, session)), Some(root_at)) =
                (&sender, target.route, snapshot.root_at)
            else {
                blocked = Some("unavailable member or request");
                continue;
            };
            let usage = BudgetUsage {
                depth: snapshot.depth,
                hops: reply.hop_count.saturating_sub(1),
                elapsed_ms: now.saturating_sub(root_at).max(0) as u64,
                active_turns: active.saturating_add(deliveries.len() as u32),
                member_in_flight: snapshot.in_flight.get(&target.peer.id).copied().unwrap_or(0),
            };
            if evaluate_budget(&local_limits(sender, &target.peer), &usage).is_err() {
                blocked = Some("budget exhausted");
                continue;
            }
            if snapshot.stopped || snapshot.paused {
                blocked = Some(if snapshot.stopped { "request stopped" } else { "paused" });
                continue;
            }
            let route = TargetRoute { peer_id: target.peer.id, session_strategy: strategy, model: None };
            // A durable discriminator for stopping only automatic descendants.
            deliveries.push(new_delivery(reply, route, session, now, LOCAL_HANDOFF_PREFIX));
        }
        (deliveries, blocked.map(|reason| handoff_notice(reply, reason)))
    })
}

/// Publish a final assistant reply unless already delivered to the human.
/// An enabled room can also route it to local members still missing this turn.
///
/// Shared by CLI `direct_reply` completions and Antigravity GUI `Stop`-hook transcript fallback.
/// Returns `Ok(true)` when a fallback message was inserted.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn post_direct_reply_if_missing(
    state: &Arc<HubState>,
    peer_id: &str,
    session_id: Option<String>,
    room_id: &str,
    reply_to: &str,
    source_from_peer: &str,
    source_hop_count: u32,
    dispatch_started_at: i64,
    reply_content: &str,
    token_usage: Option<TokenUsage>,
) -> Result<bool> {
    let reply_trimmed = reply_content.trim();
    if reply_trimmed.is_empty() {
        return Ok(false);
    }
    let reply_msg = ChatMessage {
        id: format!("msg-{}", Uuid::new_v4()),
        room_id: room_id.to_string(),
        from_peer: peer_id.to_string(),
        from_session: session_id,
        content: reply_trimmed.to_string(),
        reply_to: (!reply_to.trim().is_empty()).then(|| reply_to.to_string()),
        hop_count: source_hop_count.saturating_add(1),
        attachments: Vec::new(),
        created_at: now_unix_ms(),
        token_usage,
    };
    let targets = plan_handoff(state, &reply_msg).await.unwrap_or_else(|error| {
        tracing::warn!(%error, "handoff planning failed, preserving the final reply");
        Vec::new()
    });
    let publication = if targets.is_empty() {
        None
    } else {
        publish_handoff(state, &reply_msg, dispatch_started_at, targets)
            .map_err(|error| {
                tracing::warn!(%error, "handoff publication failed, preserving the final reply");
            })
            .ok()
    };
    let (published, deliveries, notice) = if let Some(result) = publication {
        result
    } else {
        if reply_already_posted(
            &state.store,
            room_id,
            peer_id,
            reply_msg.from_session.as_deref(),
            reply_to,
            dispatch_started_at,
        ) {
            return Ok(false);
        }
        state.store.insert_message(&reply_msg)?;
        (true, Vec::new(), None)
    };
    let local_only = !deliveries.is_empty() || notice.is_some();
    let routed_to_source = deliveries.iter().any(|d| d.target_peer == source_from_peer);
    if published {
        state.broadcast_ui(WsUiEvent::MessageCreated(reply_msg.clone()));
    }
    for delivery in &deliveries {
        state.broadcast_ui(WsUiEvent::DeliveryUpdated(delivery.clone()));
    }
    if let Some(msg) = notice {
        state.broadcast_ui(WsUiEvent::MessageCreated(msg));
    }
    if published || local_only {
        state.hub_inbox.notify_room(room_id).await;
        state.schedule_background_index();
    }
    if !deliveries.is_empty() {
        state.queue_notify.notify_one();
    }
    if !published {
        return Ok(false);
    }
    if !local_only {
        let fed_state = Arc::clone(state);
        let fed_msg = reply_msg.clone();
        tokio::spawn(async move {
            fed_state
                .federation
                .mirror_local_message_to_federation(&fed_state, &fed_msg, &HashSet::new())
                .await;
        });
    }
    if !routed_to_source
        && !source_from_peer.trim().is_empty()
        && !source_from_peer.eq_ignore_ascii_case("human")
        && source_from_peer != peer_id
        && state.hub_inbox.has_peer_waiter(source_from_peer)
    {
        state
            .hub_inbox
            .push_peer_messages(source_from_peer, vec![reply_msg])
            .await;
    }
    Ok(true)
}

fn derive_room_title_from_content(content: &str) -> Option<String> {
    let first_line = content
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())?;
    let mut tokens: Vec<&str> = first_line.split_whitespace().collect();
    while let Some(first) = tokens.first() {
        let is_mention = first.starts_with('@')
            && first.len() > 1
            && first[1..]
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-');
        if is_mention {
            tokens.remove(0);
        } else {
            break;
        }
    }
    let cleaned = if tokens.is_empty() {
        first_line.to_string()
    } else {
        tokens.join(" ")
    };
    let trimmed = cleaned.trim();
    if trimmed.is_empty() {
        return None;
    }
    let mut short: String = trimmed.chars().take(36).collect();
    if trimmed.chars().count() > 36 {
        short.push_str("...");
    }
    Some(short)
}

fn summarize_cli_reply(text: &str) -> Option<String> {
    let first_line = text.lines().map(str::trim).find(|line| !line.is_empty())?;
    let mut summary: String = first_line.chars().take(120).collect();
    if first_line.chars().count() > 120 {
        summary.push_str("...");
    }
    Some(summary)
}

fn can_retry_dispatch(error: &FlockError) -> bool {
    let FlockError::Internal(reason) = error else {
        return true;
    };
    // A lost acknowledgement after pickup is not a failed send. Reissuing it
    // with a fresh command ID could submit the same prompt twice.
    if reason == flock_core::antigravity::SIDECAR_DELIVERY_UNCERTAIN {
        return false;
    }
    #[cfg(not(feature = "bundled-adapters"))]
    if reason == crate::plugins::DISPATCH_UNCERTAIN {
        return false;
    }
    // The adapter appends its tag after the upstream message. Only read fields
    // inside that final tag, never a retry hint quoted in the message itself.
    !reason
        .rsplit_once("[codex_error ")
        .and_then(|(_, tail)| tail.split_once(']'))
        .is_some_and(|(tag, _)| {
            !tag.contains('[')
                && tag
                    .split_ascii_whitespace()
                    .any(|field| field == "retryable=false")
        })
}

/// Delay after a failed dispatch. The configured limit includes the first attempt.
pub fn retry_delay_ms(attempts: u64, max_retries: u64, base_ms: u64) -> Option<u64> {
    (attempts < max_retries).then(|| {
        let shift = attempts.saturating_sub(1).min(16);
        base_ms.saturating_mul(1u64 << shift).min(60_000)
    })
}

async fn handle_batch_failure(
    state: &Arc<HubState>,
    peer: &PeerProfile,
    batch: &[DeliveryRecord],
    error: &FlockError,
) {
    let retryable = can_retry_dispatch(error);
    let err = &error.to_string();
    let now_ms = now_unix_ms();
    let mut scheduled_retry = false;
    for d in batch {
        let _guard = state.lock_delivery_updates();
        let Some(current) = current_dispatched(state, d) else {
            continue;
        };
        let stopped = state.store.request_is_stopped(&d.message_id).unwrap_or(false);
        let backoff = if retryable {
            retry_delay_ms(
                u64::from(current.attempts),
                u64::from(peer.permissions.max_retries),
                peer.permissions.retry_backoff_ms,
            )
        } else {
            None
        };
        let next = DeliveryRecord {
            status: if stopped {
                DeliveryStatus::Cancelled
            } else if backoff.is_some() {
                DeliveryStatus::Queued
            } else {
                DeliveryStatus::Failed
            },
            last_error: Some(err.clone()),
            wait_reason: None,
            debounce_until: None,
            next_retry_at: backoff.map(|ms| now_ms.saturating_add(ms as i64)),
            ..current.clone()
        };
        if let Ok(Some(updated)) = state.store.update_delivery_if_current(&current, &next, false) {
            state.broadcast_ui(WsUiEvent::DeliveryUpdated(updated.clone()));
            if backoff.is_some() && !stopped {
                scheduled_retry = true;
            } else {
                notify_origin_delivery_status(state, &updated);
            }
        }
    }
    if scheduled_retry {
        state.queue_notify.notify_one();
    }
}

fn extract_session_id(val: &Value) -> Option<String> {
    val.get("session_id")
        .or_else(|| val.get("sessionId"))
        .or_else(|| val.pointer("/session/session_id"))
        .and_then(|v| v.as_str())
        .map(str::to_string)
}

pub(crate) fn format_remote_dispatch_content(messages: &[ChatMessage]) -> String {
    let format_sender = |m: &ChatMessage| -> String {
        match m.from_session.as_deref().filter(|s| !s.trim().is_empty()) {
            Some(sid) => format!("@{} (session: {sid})", m.from_peer),
            None => format!("@{}", m.from_peer),
        }
    };

    if messages.len() <= 1 {
        // Attachment metadata travels separately. Local URIs must stay on this hub.
        return messages
            .first()
            .map(|m| m.content.clone())
            .unwrap_or_default();
    }

    let mut out = format!("[Flock batch: {} messages]", messages.len());
    for (idx, m) in messages.iter().enumerate() {
        let reply_part = m
            .reply_to
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|rid| format!(", reply_to: {rid}"))
            .unwrap_or_default();
        out.push_str(&format!(
            "\n\n--- Message {} from {} (message_id: {}{}) ---\n{}",
            idx + 1,
            format_sender(m),
            m.id,
            reply_part,
            m.content
        ));
        if !m.attachments.is_empty() {
            out.push_str("\nAttachments:");
            for att in &m.attachments {
                out.push_str(&format!("\n- {}", att.name));
            }
        }
    }
    out
}

pub fn format_batched_prompt(messages: &[ChatMessage]) -> String {
    let format_sender = |m: &ChatMessage| -> String {
        match m.from_session.as_deref().filter(|s| !s.trim().is_empty()) {
            Some(sid) => format!("@{} (session: {sid})", m.from_peer),
            None => format!("@{}", m.from_peer),
        }
    };

    if messages.len() == 1 {
        let m = &messages[0];
        let mut out = format!(
            "[Flock message from {} in room {} (message_id: {})]\n{}",
            format_sender(m),
            m.room_id,
            m.id,
            m.content
        );
        if !m.attachments.is_empty() {
            out.push_str("\n\nAttachments:");
            for att in &m.attachments {
                out.push_str(&format!("\n- {}", att.name));
                if let Some(ref uri) = att.uri {
                    out.push_str(&format!(" ({uri})"));
                }
            }
        }
        return out;
    }

    let room_id = &messages[0].room_id;
    let mut out = format!(
        "[Flock batch: {} messages in room {}]",
        messages.len(),
        room_id
    );
    for (idx, m) in messages.iter().enumerate() {
        out.push_str(&format!(
            "\n\n--- Message {} from {} (message_id: {}) ---\n{}",
            idx + 1,
            format_sender(m),
            m.id,
            m.content
        ));
        if !m.attachments.is_empty() {
            out.push_str("\nAttachments:");
            for att in &m.attachments {
                out.push_str(&format!("\n- {}", att.name));
                if let Some(ref uri) = att.uri {
                    out.push_str(&format!(" ({uri})"));
                }
            }
        }
    }
    out
}

#[cfg(test)]
fn should_skip_cli_stdout_reply(
    store: &flock_store::FlockStore,
    room_id: &str,
    peer_id: &str,
    dispatch_started_at: i64,
) -> bool {
    store
        .list_room_messages(room_id, 50)
        .map(|msgs| {
            msgs.iter()
                .any(|m| m.from_peer == peer_id && m.created_at >= dispatch_started_at)
        })
        .unwrap_or(false)
}

fn reply_already_posted(
    store: &flock_store::FlockStore,
    room_id: &str,
    peer_id: &str,
    session: Option<&str>,
    reply_to: &str,
    dispatch_started_at: i64,
) -> bool {
    let human_delivery_message_ids: HashSet<String> = store
        .list_deliveries_filtered(None, Some("human"), Some(room_id), false, 200)
        .map(|deliveries| {
            deliveries
                .into_iter()
                .map(|delivery| delivery.message_id)
                .collect()
        })
        .unwrap_or_default();
    let expected_reply_to = reply_to.trim();
    store
        .list_room_messages(room_id, 50)
        .map(|msgs| {
            msgs.iter().any(|m| {
                m.from_peer == peer_id
                    && m.created_at >= dispatch_started_at
                    && human_delivery_message_ids.contains(&m.id)
                    && session.is_none_or(|expected| m.from_session.as_deref() == Some(expected))
                    && m.reply_to.as_deref().map(str::trim).unwrap_or("") == expected_reply_to
            })
        })
        .unwrap_or(false)
}

fn compute_autonomous_hop_count(
    is_human: bool,
    now_ms: i64,
    parent_msg: Option<&ChatMessage>,
    latest_room_msg: Option<&ChatMessage>,
) -> u32 {
    if is_human {
        return 0;
    }
    if let Some(latest) = latest_room_msg
        && now_ms.saturating_sub(latest.created_at) >= HOP_ROOM_COOLDOWN_MS
    {
        return 1;
    }
    if let Some(parent) = parent_msg {
        return parent.hop_count.saturating_add(1);
    }
    match latest_room_msg {
        Some(last)
            if last.from_peer != "human"
                && now_ms.saturating_sub(last.created_at) < HOP_NEW_ROUND_IDLE_MS =>
        {
            last.hop_count.saturating_add(1)
        }
        _ => 1,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use flock_store::FlockStore;

    #[test]
    fn codex_retry_decision_requires_a_complete_non_retryable_tag() {
        let retry = |msg: &str| can_retry_dispatch(&FlockError::Internal(msg.into()));
        for msg in [
            "failed: full [codex_error category=limit code=contextWindowExceeded retryable=false]",
            "[codex_error category=access_policy code=unauthorized retryable=false] detail",
            "[codex_error category=product_error code=badRequest retryable=false http_status=400]",
        ] {
            assert!(!retry(msg), "{msg}");
        }
        for msg in [
            "[codex_error category=service code=serverOverloaded retryable=true]",
            "[codex_error category=transport code=httpConnectionFailed retryable=true http_status=429]",
            "[codex_error category=unknown code=unknown retryable=true]",
            "retryable=false",
            "[other retryable=false]",
            "[codex_error retryable=true] [other retryable=false]",
            "[codex_error retryable=false] [codex_error category=unknown code=unknown retryable=true]",
            "[codex_error missing [other retryable=false]",
            "[codex_error retryable=false",
            "[codex_error nonretryable=false]",
        ] {
            assert!(retry(msg), "{msg}");
        }
    }

    #[test]
    fn sidecar_unknown_status_is_terminal_for_automatic_retries() {
        let reason = flock_core::antigravity::SIDECAR_DELIVERY_UNCERTAIN;
        assert!(!can_retry_dispatch(&FlockError::Internal(reason.into())));
        assert!(can_retry_dispatch(&FlockError::Internal(
            "before pickup".into()
        )));
    }

    #[test]
    fn should_skip_cli_stdout_reply_only_when_peer_posted_during_turn() {
        let store = FlockStore::open_in_memory().unwrap();
        store
            .ensure_room(Some("room-1"), Some("Test Room"))
            .unwrap();
        let started_at = 1_000_000i64;

        store
            .insert_message(&ChatMessage {
                id: "msg-old".to_string(),
                room_id: "room-1".to_string(),
                from_peer: "antigravity".to_string(),
                from_session: None,
                content: "earlier greeting".to_string(),
                reply_to: None,
                hop_count: 1,
                attachments: Vec::new(),
                created_at: started_at - 10,
                token_usage: None,
            })
            .unwrap();
        store
            .insert_message(&ChatMessage {
                id: "msg-other".to_string(),
                room_id: "room-1".to_string(),
                from_peer: "dsh".to_string(),
                from_session: None,
                content: "prompt".to_string(),
                reply_to: None,
                hop_count: 1,
                attachments: Vec::new(),
                created_at: started_at + 10,
                token_usage: None,
            })
            .unwrap();
        assert!(!should_skip_cli_stdout_reply(
            &store,
            "room-1",
            "antigravity",
            started_at
        ));

        store
            .insert_message(&ChatMessage {
                id: "msg-sent".to_string(),
                room_id: "room-1".to_string(),
                from_peer: "antigravity".to_string(),
                from_session: Some("sess-1".to_string()),
                content: "sent via flock_send".to_string(),
                reply_to: None,
                hop_count: 2,
                attachments: Vec::new(),
                created_at: started_at,
                token_usage: None,
            })
            .unwrap();
        assert!(should_skip_cli_stdout_reply(
            &store,
            "room-1",
            "antigravity",
            started_at
        ));
    }

    #[test]
    fn test_compute_autonomous_hop_count_resets_across_rounds_and_preserves_loop_guard() {
        let make_msg = |id: &str, from_peer: &str, hop_count: u32, created_at: i64| ChatMessage {
            id: id.to_string(),
            room_id: "room-1".to_string(),
            from_peer: from_peer.to_string(),
            from_session: None,
            content: "msg".to_string(),
            reply_to: None,
            hop_count,
            attachments: Vec::new(),
            created_at,
            token_usage: None,
        };

        let now = 10_000_000i64;
        let active_parent = make_msg("m-parent", "dsh", 8, now - 120_000);
        let active_latest = make_msg("m-latest", "dsh", 8, now - 20_000);

        // Human always resets to 0 regardless of room history
        assert_eq!(
            compute_autonomous_hop_count(true, now, Some(&active_parent), Some(&active_latest)),
            0
        );

        // Explicit reply_to within active room cooldown increments parent's hop_count
        // even when that specific parent message is 2 minutes old
        assert_eq!(
            compute_autonomous_hop_count(false, now, Some(&active_parent), Some(&active_latest)),
            9
        );

        // Omitting reply_to within < 90s still increments latest peer message's hop_count
        assert_eq!(
            compute_autonomous_hop_count(false, now, None, Some(&active_latest)),
            9
        );

        // Omitting reply_to after >= 90s quiet starts a fresh round at hop=1
        let quiet_latest = make_msg("m-quiet", "dsh", 8, now - HOP_NEW_ROUND_IDLE_MS);
        assert_eq!(
            compute_autonomous_hop_count(false, now, None, Some(&quiet_latest)),
            1
        );

        // Explicit reply_to after >= 5m room-wide silence also resets to hop=1
        let stale_latest = make_msg("m-stale", "dsh", 8, now - HOP_ROOM_COOLDOWN_MS);
        let stale_parent = make_msg(
            "m-stale-p",
            "antigravity",
            8,
            now - HOP_ROOM_COOLDOWN_MS - 1_000,
        );
        assert_eq!(
            compute_autonomous_hop_count(false, now, Some(&stale_parent), Some(&stale_latest)),
            1
        );
    }

    fn test_peer(id: &str, kind: flock_core::HarnessKind) -> PeerProfile {
        PeerProfile {
            id: id.to_string(),
            display_name: id.to_string(),
            aliases: Vec::new(),
            harness_kind: kind,
            capabilities: Vec::new(),
            description: String::new(),
            endpoint: PeerEndpoint::Local,
            permissions: flock_core::PeerPermissions::default(),
        }
    }

    #[tokio::test]
    async fn auto_reserves_sessions_for_active_rooms_and_existing_warns() {
        let store = FlockStore::open_in_memory().unwrap();
        let mut peer = test_peer("test-pull", flock_core::HarnessKind::Remote);
        peer.permissions.allow_new_session = false;
        store.upsert_peer(&peer).unwrap();
        store
            .ensure_room(Some("old-room"), Some("Active work"))
            .unwrap();
        store
            .upsert_session(&SessionRef {
                peer_id: peer.id.clone(),
                session_id: "shared".into(),
                title: None,
                workspace_path: None,
                run_state: RunState::Idle,
                updated_at: 1,
                summary: None,
                stalled: false,
                busy_since: None,
            })
            .unwrap();
        store
            .insert_message(&ChatMessage {
                id: "old-msg".into(),
                room_id: "old-room".into(),
                from_peer: peer.id.clone(),
                from_session: Some("shared".into()),
                content: "old-room context".into(),
                hop_count: 1,
                created_at: 1,
                reply_to: None,
                attachments: vec![],
                token_usage: None,
            })
            .unwrap();
        let state = HubState::new(store);
        let req = |room: &str, strategy| SendMessageRequest {
            from_peer: Some("human".into()),
            from_session: None,
            room_id: Some(room.into()),
            room_title: Some("New work".into()),
            targets: vec![TargetRoute {
                peer_id: peer.id.clone(),
                session_strategy: strategy,
                model: None,
            }],
            content: "do work".into(),
            reply_to: None,
            attachments: None,
        };
        let auto = validate_and_enqueue(&state, req("fresh-room", SessionStrategy::Auto))
            .await
            .unwrap();
        assert_eq!(auto.deliveries[0].target_session, None);
        let explicit = validate_and_enqueue(
            &state,
            req(
                "explicit-room",
                SessionStrategy::Existing {
                    session_id: "shared".into(),
                    fallback_to_new: false,
                },
            ),
        )
        .await
        .unwrap();
        assert_eq!(
            explicit.deliveries[0].target_session.as_deref(),
            Some("shared")
        );
        assert!(
            explicit.hints.iter().any(|h| h.contains("cross-room")
                && h.contains("old-room")
                && h.contains("shared"))
        );
        for id in ["old-room", "explicit-room"] {
            state.store.update_room(id, None, Some(true)).unwrap();
        }
        let archived = validate_and_enqueue(&state, req("another-room", SessionStrategy::Auto))
            .await
            .unwrap();
        assert_eq!(
            archived.deliveries[0].target_session.as_deref(),
            Some("shared")
        );
    }

    #[tokio::test]
    async fn validate_and_enqueue_sanitizes_cross_peer_from_session() {
        let store = FlockStore::open_in_memory().unwrap();
        let agy = test_peer("antigravity", flock_core::HarnessKind::Antigravity);
        let chatgpt = test_peer("chatgpt", flock_core::HarnessKind::ChatGpt);
        store.upsert_peer(&agy).unwrap();
        store.upsert_peer(&chatgpt).unwrap();
        store
            .upsert_session(&SessionRef {
                peer_id: "antigravity".to_string(),
                session_id: "agy-sess-1".to_string(),
                title: None,
                workspace_path: None,
                run_state: RunState::Idle,
                updated_at: 100,
                summary: None,

                stalled: false,
                busy_since: None,
            })
            .unwrap();
        store
            .ensure_room(Some("room-clean"), Some("Clean"))
            .unwrap();
        store
            .insert_message(&ChatMessage {
                id: "msg-init".to_string(),
                room_id: "room-clean".to_string(),
                from_peer: "antigravity".to_string(),
                from_session: Some("agy-origin".to_string()),
                content: "hi".to_string(),
                reply_to: None,
                hop_count: 1,
                attachments: Vec::new(),
                created_at: 1_000,
                token_usage: None,
            })
            .unwrap();
        store
            .insert_delivery(&DeliveryRecord {
                id: "del-real-cg".to_string(),
                message_id: "msg-init".to_string(),
                room_id: "room-clean".to_string(),
                from_peer: "antigravity".to_string(),
                target_peer: "chatgpt".to_string(),
                target_session: Some("codex-real-1".to_string()),
                session_strategy: SessionStrategy::Auto,
                status: DeliveryStatus::Delivered,
                attempts: 1,
                last_error: None,
                debounce_until: None,
                next_retry_at: None,
                created_at: 1_001,
                updated_at: 1_002,
                delivered_at: Some(1_002),
                lease_until: None,

                wait_reason: None,
                remote_delivery_id: None,
                remote_status: None,
                remote_wait_reason: None,
                model: None,
            })
            .unwrap();

        let state = Arc::new(HubState::new(store));
        let resp = validate_and_enqueue(
            &state,
            SendMessageRequest {
                from_peer: Some("chatgpt".to_string()),
                from_session: Some("agy-sess-1".to_string()),
                room_id: Some("room-clean".to_string()),
                room_title: None,
                targets: vec![TargetRoute {
                    peer_id: "human".to_string(),
                    session_strategy: SessionStrategy::Auto,
                    model: None,
                }],
                content: "reply".to_string(),
                reply_to: None,
                attachments: None,
            },
        )
        .await
        .unwrap();

        let stored = state.store.get_message(&resp.message_id).unwrap().unwrap();
        assert_eq!(stored.from_session.as_deref(), Some("codex-real-1"));
    }

    fn insert_reply_parent(store: &FlockStore, room_id: &str, peer_id: &str, session_id: &str) {
        store
            .ensure_room(Some(room_id), Some("Reply affinity"))
            .unwrap();
        store
            .insert_message(&ChatMessage {
                id: "msg-parent".to_string(),
                room_id: room_id.to_string(),
                from_peer: peer_id.to_string(),
                from_session: Some(session_id.to_string()),
                content: "request".to_string(),
                reply_to: None,
                hop_count: 1,
                attachments: Vec::new(),
                created_at: 1_000,
                token_usage: None,
            })
            .unwrap();
    }

    #[tokio::test]
    async fn pending_auto_reply_drops_affinity_if_another_room_claims_it() {
        let store = FlockStore::open_in_memory().unwrap();
        let mut peer = test_peer("peer-a", flock_core::HarnessKind::Remote);
        peer.permissions.dispatch_preference = DispatchPreference::CliOnly;
        store.upsert_peer(&peer).unwrap();
        insert_reply_parent(&store, "current", &peer.id, "sender-sid");
        let state = HubState::new(store);
        let sent = validate_and_enqueue(
            &state,
            SendMessageRequest {
                from_peer: Some("human".into()),
                from_session: None,
                room_id: Some("current".into()),
                room_title: None,
                targets: vec![TargetRoute {
                    peer_id: peer.id.clone(),
                    session_strategy: SessionStrategy::Auto,
                    model: None,
                }],
                content: "reply".into(),
                reply_to: Some("msg-parent".into()),
                attachments: None,
            },
        )
        .await
        .unwrap();
        let delivery = &sent.deliveries[0];
        assert_eq!(delivery.target_session.as_deref(), Some("sender-sid"));
        state.store.ensure_room(Some("other"), None).unwrap();
        state.record_active_room_peer_session("other", &peer.id, "sender-sid");
        run_queue_tick(&state).await.unwrap();
        let updated = state.store.get_delivery(&delivery.id).unwrap().unwrap();
        assert_eq!(updated.target_session, None);
        assert!(updated.status.is_pending());
    }

    #[tokio::test]
    async fn reply_to_new_route_reuses_original_sender_session() {
        let store = FlockStore::open_in_memory().unwrap();
        let target = test_peer("peer-a", flock_core::HarnessKind::Remote);
        store.upsert_peer(&target).unwrap();
        insert_reply_parent(&store, "room-reply", "peer-a", "sender-sid");
        let state = Arc::new(HubState::new(store));

        let response = validate_and_enqueue(
            &state,
            SendMessageRequest {
                from_peer: Some("human".to_string()),
                from_session: None,
                room_id: Some("room-reply".to_string()),
                room_title: None,
                targets: vec![TargetRoute {
                    peer_id: "peer-a".to_string(),
                    session_strategy: SessionStrategy::New {
                        title: Some("Reply".to_string()),
                        cwd: None,
                    },
                    model: None,
                }],
                content: "answer".to_string(),
                reply_to: Some("msg-parent".to_string()),
                attachments: None,
            },
        )
        .await
        .unwrap();

        assert_eq!(
            response.deliveries[0].target_session.as_deref(),
            Some("sender-sid")
        );
        assert_eq!(
            response.deliveries[0].session_strategy,
            SessionStrategy::Existing {
                session_id: "sender-sid".to_string(),
                fallback_to_new: false,
            }
        );
        assert!(
            response
                .hints
                .iter()
                .any(|hint| hint.contains("automatically routed") && hint.contains("sender-sid"))
        );
    }

    #[tokio::test]
    async fn reply_to_new_route_with_explicit_cwd_keeps_new_session() {
        let store = FlockStore::open_in_memory().unwrap();
        let target = test_peer("peer-a", flock_core::HarnessKind::Remote);
        store.upsert_peer(&target).unwrap();
        insert_reply_parent(&store, "room-reply", "peer-a", "sender-sid");
        let state = Arc::new(HubState::new(store));

        let response = validate_and_enqueue(
            &state,
            SendMessageRequest {
                from_peer: Some("human".to_string()),
                from_session: None,
                room_id: Some("room-reply".to_string()),
                room_title: None,
                targets: vec![TargetRoute {
                    peer_id: "peer-a".to_string(),
                    session_strategy: SessionStrategy::New {
                        title: Some("Reply".to_string()),
                        cwd: Some("/tmp/reply".to_string()),
                    },
                    model: None,
                }],
                content: "answer".to_string(),
                reply_to: Some("msg-parent".to_string()),
                attachments: None,
            },
        )
        .await
        .unwrap();

        assert_eq!(response.deliveries[0].target_session, None);
        assert!(matches!(
            response.deliveries[0].session_strategy,
            SessionStrategy::New {
                cwd: Some(ref c),
                ..
            } if c == "/tmp/reply"
        ));
        assert!(
            !response
                .hints
                .iter()
                .any(|hint| hint.contains("automatically routed"))
        );
    }

    #[tokio::test]
    async fn new_route_without_reply_to_still_creates_a_new_session() {
        let store = FlockStore::open_in_memory().unwrap();
        let target = test_peer("peer-a", flock_core::HarnessKind::Remote);
        store.upsert_peer(&target).unwrap();
        let state = Arc::new(HubState::new(store));

        let response = validate_and_enqueue(
            &state,
            SendMessageRequest {
                from_peer: Some("human".to_string()),
                from_session: None,
                room_id: None,
                room_title: Some("New session".to_string()),
                targets: vec![TargetRoute {
                    peer_id: "peer-a".to_string(),
                    session_strategy: SessionStrategy::New {
                        title: Some("Fresh".to_string()),
                        cwd: Some("/tmp/fresh".to_string()),
                    },
                    model: None,
                }],
                content: "start".to_string(),
                reply_to: None,
                attachments: None,
            },
        )
        .await
        .unwrap();

        assert_eq!(response.deliveries[0].target_session, None);
        assert!(matches!(
            response.deliveries[0].session_strategy,
            SessionStrategy::New { .. }
        ));
    }

    #[tokio::test]
    async fn reply_to_other_peer_keeps_new_session_strategy() {
        let store = FlockStore::open_in_memory().unwrap();
        let parent_peer = test_peer("peer-a", flock_core::HarnessKind::Remote);
        let target_peer = test_peer("peer-b", flock_core::HarnessKind::Remote);
        store.upsert_peer(&parent_peer).unwrap();
        store.upsert_peer(&target_peer).unwrap();
        insert_reply_parent(&store, "room-cross-target", "peer-a", "sender-sid");
        let state = Arc::new(HubState::new(store));

        let response = validate_and_enqueue(
            &state,
            SendMessageRequest {
                from_peer: Some("human".to_string()),
                from_session: None,
                room_id: Some("room-cross-target".to_string()),
                room_title: None,
                targets: vec![TargetRoute {
                    peer_id: "peer-b".to_string(),
                    session_strategy: SessionStrategy::New {
                        title: Some("Separate".to_string()),
                        cwd: Some("/tmp/separate".to_string()),
                    },
                    model: None,
                }],
                content: "separate reply".to_string(),
                reply_to: Some("msg-parent".to_string()),
                attachments: None,
            },
        )
        .await
        .unwrap();

        assert_eq!(response.deliveries[0].target_session, None);
        assert!(matches!(
            response.deliveries[0].session_strategy,
            SessionStrategy::New { .. }
        ));
        assert!(
            !response
                .hints
                .iter()
                .any(|hint| hint.contains("automatically routed"))
        );
    }

    #[tokio::test]
    async fn resolve_initial_session_skips_poisoned_history_and_prefers_delivered() {
        let store = FlockStore::open_in_memory().unwrap();
        let agy = test_peer("antigravity", flock_core::HarnessKind::Antigravity);
        let chatgpt = test_peer("chatgpt", flock_core::HarnessKind::ChatGpt);
        store.upsert_peer(&agy).unwrap();
        store.upsert_peer(&chatgpt).unwrap();
        store
            .upsert_session(&SessionRef {
                peer_id: "antigravity".to_string(),
                session_id: "agy-88bf".to_string(),
                title: None,
                workspace_path: None,
                run_state: RunState::Idle,
                updated_at: 100,
                summary: None,

                stalled: false,
                busy_since: None,
            })
            .unwrap();
        store
            .ensure_room(Some("room-poison"), Some("Poison"))
            .unwrap();
        store
            .insert_message(&ChatMessage {
                id: "msg-1".to_string(),
                room_id: "room-poison".to_string(),
                from_peer: "antigravity".to_string(),
                from_session: Some("agy-origin".to_string()),
                content: "ask".to_string(),
                reply_to: None,
                hop_count: 1,
                attachments: Vec::new(),
                created_at: 1_000,
                token_usage: None,
            })
            .unwrap();
        store
            .insert_delivery(&DeliveryRecord {
                id: "del-ok".to_string(),
                message_id: "msg-1".to_string(),
                room_id: "room-poison".to_string(),
                from_peer: "antigravity".to_string(),
                target_peer: "chatgpt".to_string(),
                target_session: Some("codex-01a2".to_string()),
                session_strategy: SessionStrategy::New {
                    title: None,
                    cwd: None,
                },
                status: DeliveryStatus::Delivered,
                attempts: 1,
                last_error: None,
                debounce_until: None,
                next_retry_at: None,
                created_at: 1_001,
                updated_at: 1_002,
                delivered_at: Some(1_002),
                lease_until: None,

                wait_reason: None,
                remote_delivery_id: None,
                remote_status: None,
                remote_wait_reason: None,
                model: None,
            })
            .unwrap();
        // Legacy poisoned row already in DB (e.g. before sanitization)
        store
            .insert_message(&ChatMessage {
                id: "msg-bad".to_string(),
                room_id: "room-poison".to_string(),
                from_peer: "chatgpt".to_string(),
                from_session: Some("agy-88bf".to_string()),
                content: "answer".to_string(),
                reply_to: Some("msg-1".to_string()),
                hop_count: 2,
                attachments: Vec::new(),
                created_at: 2_000,
                token_usage: None,
            })
            .unwrap();
        // Failed delivery with poisoned target_session
        store
            .insert_delivery(&DeliveryRecord {
                id: "del-fail".to_string(),
                message_id: "msg-bad".to_string(),
                room_id: "room-poison".to_string(),
                from_peer: "claude".to_string(),
                target_peer: "chatgpt".to_string(),
                target_session: Some("agy-88bf".to_string()),
                session_strategy: SessionStrategy::Auto,
                status: DeliveryStatus::Failed,
                attempts: 3,
                last_error: Some("no rollout found".to_string()),
                debounce_until: None,
                next_retry_at: None,
                created_at: 2_001,
                updated_at: 2_002,
                delivered_at: None,
                lease_until: None,

                wait_reason: None,
                remote_delivery_id: None,
                remote_status: None,
                remote_wait_reason: None,
                model: None,
            })
            .unwrap();

        let state = Arc::new(HubState::new(store));
        let resolved = resolve_initial_session(
            &state,
            &chatgpt,
            &SessionStrategy::Auto,
            "room-poison",
            Some("msg-bad"),
            "claude",
            None,
        )
        .await
        .unwrap();

        assert_eq!(resolved.as_deref(), Some("codex-01a2"));
    }

    #[tokio::test]
    async fn mid_turn_new_session_infers_from_session_from_stream_delta() {
        let dir = tempfile::tempdir().unwrap();
        let store = FlockStore::open(dir.path()).unwrap();
        store
            .ensure_room(Some("room-mid"), Some("Mid-turn New Session"))
            .unwrap();
        store
            .insert_message(&ChatMessage {
                id: "msg-req".to_string(),
                room_id: "room-mid".to_string(),
                from_peer: "antigravity".to_string(),
                from_session: Some("agy-1".to_string()),
                content: "run check".to_string(),
                reply_to: None,
                hop_count: 1,
                attachments: Vec::new(),
                created_at: 1_000,
                token_usage: None,
            })
            .unwrap();
        store
            .insert_delivery(&DeliveryRecord {
                id: "del-mid".to_string(),
                message_id: "msg-req".to_string(),
                room_id: "room-mid".to_string(),
                from_peer: "antigravity".to_string(),
                target_peer: "claude".to_string(),
                target_session: Some("__new__:room-mid:msg-req".to_string()),
                session_strategy: SessionStrategy::New {
                    title: Some("Mid".to_string()),
                    cwd: None,
                },
                status: DeliveryStatus::Dispatched,
                attempts: 1,
                last_error: None,
                debounce_until: None,
                next_retry_at: None,
                created_at: 1_001,
                updated_at: 1_001,
                delivered_at: None,
                lease_until: None,

                wait_reason: None,
                remote_delivery_id: None,
                remote_status: None,
                remote_wait_reason: None,
                model: None,
            })
            .unwrap();

        let state = Arc::new(HubState::new(store));
        state.broadcast_ui(WsUiEvent::StreamDelta(flock_core::StreamDeltaPayload {
            peer_id: "claude".to_string(),
            session_id: "claude-real-mid-1".to_string(),
            room_id: Some("room-mid".to_string()),
            message_id: Some("msg-req".to_string()),
            kind: flock_core::StreamDeltaKind::Thinking,
            delta: "checking...".to_string(),
            call_id: None,
            tool_name: None,
            tool_input: None,
            tool_output: None,
            is_error: None,
        }));

        let recent = state.store.list_room_messages("room-mid", 20).unwrap();
        let inferred = sanitize_sender_session(&state, "claude", None, "room-mid", &recent);
        assert_eq!(inferred.as_deref(), Some("claude-real-mid-1"));
    }

    #[test]
    fn format_remote_dispatch_content_preserves_batch_metadata_without_room_id() {
        let m1 = ChatMessage {
            id: "msg-101".to_string(),
            room_id: "origin-secret-room-42".to_string(),
            from_peer: "claude".to_string(),
            from_session: Some("sess-a".to_string()),
            content: "First part".to_string(),
            reply_to: None,
            hop_count: 0,
            attachments: vec![flock_core::Attachment {
                name: "spec.md".to_string(),
                mime_type: Some("text/markdown".to_string()),
                uri: Some("file:///spec.md".to_string()),
                text: None,
            }],
            created_at: 100,
            token_usage: None,
        };
        let single = format_remote_dispatch_content(std::slice::from_ref(&m1));
        assert!(single.starts_with("First part"));
        assert_eq!(single, m1.content);
        assert!(!single.contains("origin-secret-room-42"));
        assert!(!single.contains("[Flock batch:"));

        let m2 = ChatMessage {
            id: "msg-102".to_string(),
            room_id: "origin-secret-room-42".to_string(),
            from_peer: "codex".to_string(),
            from_session: Some("sess-b".to_string()),
            content: "Follow-up reply".to_string(),
            reply_to: Some("msg-101".to_string()),
            hop_count: 1,
            attachments: Vec::new(),
            created_at: 101,
            token_usage: None,
        };
        let batch = format_remote_dispatch_content(&[m1, m2]);
        assert!(batch.contains("[Flock batch: 2 messages]"));
        assert!(!batch.contains("origin-secret-room-42"));
        assert!(
            batch
                .contains("--- Message 1 from @claude (session: sess-a) (message_id: msg-101) ---")
        );
        assert!(batch.contains("--- Message 2 from @codex (session: sess-b) (message_id: msg-102, reply_to: msg-101) ---"));
        assert!(batch.contains("First part"));
        assert!(batch.contains("Follow-up reply"));
        assert!(batch.contains("spec.md"));
        assert!(!batch.contains("file:///"));
    }

    #[tokio::test]
    async fn send_returns_explicit_workspace_hints_when_missing_cwd_or_session() {
        let store = FlockStore::open_in_memory().unwrap();
        let agy = test_peer("antigravity", flock_core::HarnessKind::Antigravity);
        let codex = test_peer("chatgpt", flock_core::HarnessKind::ChatGpt);
        store.upsert_peer(&agy).unwrap();
        store.upsert_peer(&codex).unwrap();
        store
            .upsert_session(&SessionRef {
                peer_id: "antigravity".to_string(),
                session_id: "agy-ws-1".to_string(),
                title: Some("flock".to_string()),
                workspace_path: Some("/Users/dev/flock".to_string()),
                run_state: RunState::Idle,
                updated_at: 100,
                summary: None,

                stalled: false,
                busy_since: None,
            })
            .unwrap();
        let state = Arc::new(HubState::new(store));

        // 1. Bare `auto` with no workspace -> explicit hint returned with known workspace.
        let bare_auto = validate_and_enqueue(
            &state,
            SendMessageRequest {
                from_peer: Some("chatgpt".to_string()),
                from_session: None,
                room_id: None,
                room_title: Some("Hint test".to_string()),
                targets: vec![TargetRoute {
                    peer_id: "antigravity".to_string(),
                    session_strategy: SessionStrategy::Auto,
                    model: None,
                }],
                content: "check /Users/dev/flock".to_string(),
                reply_to: None,
                attachments: None,
            },
        )
        .await
        .unwrap();
        assert_eq!(bare_auto.hints.len(), 1);
        assert!(bare_auto.hints[0].contains("flock_list_sessions"));
        assert!(bare_auto.hints[0].contains("session_strategy"));
        assert!(bare_auto.hints[0].contains("/Users/dev/flock"));

        // 2. Explicit `new` with `cwd` -> no hint.
        let checkout = tempfile::tempdir().unwrap();
        let with_cwd = validate_and_enqueue(
            &state,
            SendMessageRequest {
                from_peer: Some("chatgpt".to_string()),
                from_session: None,
                room_id: None,
                room_title: Some("Cwd test".to_string()),
                targets: vec![TargetRoute {
                    peer_id: "antigravity".to_string(),
                    session_strategy: SessionStrategy::New {
                        title: Some("Work".to_string()),
                        cwd: Some(checkout.path().display().to_string()),
                    },
                    model: None,
                }],
                content: "do work".to_string(),
                reply_to: None,
                attachments: None,
            },
        )
        .await
        .unwrap();
        assert!(with_cwd.hints.is_empty());

        // 3. Explicit `existing` pointing to a resumable session -> no hint.
        let with_existing = validate_and_enqueue(
            &state,
            SendMessageRequest {
                from_peer: Some("chatgpt".to_string()),
                from_session: None,
                room_id: None,
                room_title: Some("Existing test".to_string()),
                targets: vec![TargetRoute {
                    peer_id: "antigravity".to_string(),
                    session_strategy: SessionStrategy::Existing {
                        session_id: "agy-ws-1".to_string(),

                        fallback_to_new: false,
                    },
                    model: None,
                }],
                content: "continue".to_string(),
                reply_to: None,
                attachments: None,
            },
        )
        .await
        .unwrap();
        assert!(with_existing.hints.is_empty());
    }

    #[test]
    fn scratch_workspace_detection_matches_antigravity_scratch_only() {
        assert!(is_scratch_or_sentinel_workspace("antigravity"));
        assert!(is_scratch_or_sentinel_workspace(
            "/Users/admin/.gemini/antigravity/brain/96c97aac-c4ab/scratch"
        ));
        assert!(is_scratch_or_sentinel_workspace(
            "C:\\Users\\dev\\.gemini\\antigravity-cli\\brain\\abc\\scratch\\"
        ));
        assert!(!is_scratch_or_sentinel_workspace("/Users/admin/www/flock"));
        assert!(!is_scratch_or_sentinel_workspace(
            "/Users/admin/www/my-scratch"
        ));
    }

    #[tokio::test]
    async fn auto_skips_unresumable_app_only_session_while_existing_warns() {
        struct UnresumableAppAdapter;

        #[async_trait::async_trait]
        impl flock_core::HarnessRuntimeAdapter for UnresumableAppAdapter {
            fn kind(&self) -> flock_core::HarnessKind {
                flock_core::HarnessKind::Antigravity
            }
            fn capabilities(&self) -> flock_core::AdapterCapabilities {
                flock_core::AdapterCapabilities::default()
            }
            async fn is_online(&self, _peer: &PeerProfile) -> bool {
                true
            }
            async fn list_sessions(
                &self,
                _peer: &PeerProfile,
                _filter: &flock_core::SessionFilter,
            ) -> flock_core::Result<Vec<SessionRef>> {
                Ok(Vec::new())
            }
            async fn resolve_auto_session(
                &self,
                _peer: &PeerProfile,
                _ctx: &AdapterRoutingContext,
            ) -> flock_core::Result<Option<String>> {
                Ok(None)
            }
            async fn refresh_session_states(
                &self,
                _peer: &PeerProfile,
                _session_ids: &[String],
            ) -> flock_core::Result<Vec<SessionRef>> {
                Ok(Vec::new())
            }
            async fn is_session_idle(
                &self,
                _peer: &PeerProfile,
                _session_key: &str,
            ) -> flock_core::Result<bool> {
                Ok(false)
            }
            async fn can_resume_session(&self, _peer: &PeerProfile, session_key: &str) -> bool {
                session_key != "app-only-idle"
            }
            async fn dispatch(
                &self,
                req: AdapterDispatchRequest,
            ) -> flock_core::Result<flock_core::AdapterDispatchOutcome> {
                Ok(flock_core::AdapterDispatchOutcome {
                    actual_session_id: req.session_key,
                    channel: "app_ls".to_string(),
                    delivered: true,
                    defer_reason: None,
                    direct_reply: None,
                    token_usage: None,
                })
            }
        }

        let store = FlockStore::open_in_memory().unwrap();
        let agy = test_peer("antigravity", flock_core::HarnessKind::Antigravity);
        let codex = test_peer("chatgpt", flock_core::HarnessKind::ChatGpt);
        store.upsert_peer(&agy).unwrap();
        store.upsert_peer(&codex).unwrap();
        store
            .upsert_session(&SessionRef {
                peer_id: "antigravity".to_string(),
                session_id: "app-only-idle".to_string(),
                title: Some("App only".to_string()),
                workspace_path: Some("/Users/dev/project-x".to_string()),
                run_state: RunState::Idle,
                updated_at: 100,
                summary: None,

                stalled: false,
                busy_since: None,
            })
            .unwrap();
        store
            .ensure_room(Some("room-app-only"), Some("App"))
            .unwrap();
        store
            .insert_message(&ChatMessage {
                id: "msg-app-1".to_string(),
                room_id: "room-app-only".to_string(),
                from_peer: "antigravity".to_string(),
                from_session: Some("app-only-idle".to_string()),
                content: "initial".to_string(),
                reply_to: None,
                hop_count: 1,
                attachments: Vec::new(),
                created_at: 1000,
                token_usage: None,
            })
            .unwrap();

        let mut state = HubState::new(store);
        Arc::get_mut(&mut state)
            .expect("exclusive Arc in test")
            .runtime_adapters
            .insert(
                flock_core::HarnessKind::Antigravity,
                Arc::new(UnresumableAppAdapter),
            );

        // 1. `Auto` follow-up skips the unresumable AppOnly session so it won't deadlock in WaitingIdle.
        let resolved = resolve_initial_session(
            &state,
            &agy,
            &SessionStrategy::Auto,
            "room-app-only",
            Some("msg-app-1"),
            "chatgpt",
            None,
        )
        .await
        .unwrap();
        assert_eq!(resolved, None);

        // 2. Explicit `Existing` targeting the unresumable AppOnly session stays pinned and emits waiting_idle hint.
        let resp = validate_and_enqueue(
            &state,
            SendMessageRequest {
                from_peer: Some("chatgpt".to_string()),
                from_session: None,
                room_id: Some("room-app-only".to_string()),
                room_title: None,
                targets: vec![TargetRoute {
                    peer_id: "antigravity".to_string(),
                    session_strategy: SessionStrategy::Existing {
                        session_id: "app-only-idle".to_string(),

                        fallback_to_new: false,
                    },
                    model: None,
                }],
                content: "follow up".to_string(),
                reply_to: None,
                attachments: None,
            },
        )
        .await
        .unwrap();
        assert_eq!(
            resp.deliveries[0].target_session.as_deref(),
            Some("app-only-idle")
        );
        assert!(resp.hints.iter().any(|h| h.contains("waiting_idle")));
    }

    #[tokio::test]
    async fn model_override_validation_and_persistence() {
        let store = flock_store::FlockStore::open_in_memory().unwrap();
        let state = HubState::new(store);
        state
            .store
            .upsert_peer(&PeerProfile {
                id: "codex-test".to_string(),
                display_name: "Codex Test".to_string(),
                aliases: vec![],
                harness_kind: flock_core::HarnessKind::ChatGpt,
                capabilities: vec![],
                description: String::new(),
                endpoint: PeerEndpoint::Local,
                permissions: flock_core::PeerPermissions::default(),
            })
            .unwrap();
        state
            .store
            .upsert_peer(&PeerProfile {
                id: "dsh-test".to_string(),
                display_name: "DSH Test".to_string(),
                aliases: vec![],
                harness_kind: flock_core::HarnessKind::DshDesktop,
                capabilities: vec![],
                description: String::new(),
                endpoint: PeerEndpoint::Local,
                permissions: flock_core::PeerPermissions::default(),
            })
            .unwrap();
        state
            .store
            .upsert_peer(&PeerProfile {
                id: "zcode-test".to_string(),
                display_name: "ZCode Test".to_string(),
                aliases: vec![],
                harness_kind: flock_core::HarnessKind::ZCode,
                capabilities: vec![],
                description: String::new(),
                endpoint: PeerEndpoint::Local,
                permissions: flock_core::PeerPermissions::default(),
            })
            .unwrap();
        let mut agy_app_only = flock_core::PeerPermissions::default();
        agy_app_only.dispatch_preference = DispatchPreference::AppOnly;
        state
            .store
            .upsert_peer(&PeerProfile {
                id: "agy-app-only".to_string(),
                display_name: "AGY App Only".to_string(),
                aliases: vec![],
                harness_kind: flock_core::HarnessKind::Antigravity,
                capabilities: vec![],
                description: String::new(),
                endpoint: PeerEndpoint::Local,
                permissions: agy_app_only,
            })
            .unwrap();

        // Supported peer persists normalized model
        let ok_resp = validate_and_enqueue(
            &state,
            SendMessageRequest {
                from_peer: Some("human".to_string()),
                from_session: None,
                room_id: None,
                room_title: Some("Model override".to_string()),
                targets: vec![TargetRoute {
                    peer_id: "codex-test".to_string(),
                    session_strategy: SessionStrategy::New {
                        title: None,
                        cwd: Some("/tmp/repo".to_string()),
                    },
                    model: Some("  custom-model-1  ".to_string()),
                }],
                content: "hi".to_string(),
                reply_to: None,
                attachments: None,
            },
        )
        .await
        .unwrap();
        assert_eq!(ok_resp.deliveries[0].model.as_deref(), Some("custom-model-1"));
        let stored = state
            .store
            .get_delivery(&ok_resp.deliveries[0].id)
            .unwrap()
            .unwrap();
        assert_eq!(stored.model.as_deref(), Some("custom-model-1"));

        // Blank model normalizes to None
        let default_resp = validate_and_enqueue(
            &state,
            SendMessageRequest {
                from_peer: Some("human".to_string()),
                from_session: None,
                room_id: Some(ok_resp.room_id.clone()),
                room_title: None,
                targets: vec![TargetRoute {
                    peer_id: "codex-test".to_string(),
                    session_strategy: SessionStrategy::New {
                        title: None,
                        cwd: Some("/tmp/repo".to_string()),
                    },
                    model: Some("   ".to_string()),
                }],
                content: "default".to_string(),
                reply_to: None,
                attachments: None,
            },
        )
        .await
        .unwrap();
        assert_eq!(default_resp.deliveries[0].model, None);

        // Unsupported harnesses & AppOnly Antigravity reject explicit model
        for peer in ["dsh-test", "zcode-test", "agy-app-only"] {
            let err = validate_and_enqueue(
                &state,
                SendMessageRequest {
                    from_peer: Some("human".to_string()),
                    from_session: None,
                    room_id: None,
                    room_title: None,
                    targets: vec![TargetRoute {
                        peer_id: peer.to_string(),
                        session_strategy: SessionStrategy::New {
                            title: None,
                            cwd: Some("/tmp/repo".to_string()),
                        },
                        model: Some("custom-model-1".to_string()),
                    }],
                    content: "hi".to_string(),
                    reply_to: None,
                    attachments: None,
                },
            )
            .await
            .unwrap_err();
            assert!(
                matches!(err, FlockError::InvalidRequest(_)),
                "expected InvalidRequest for {peer}, got {err:?}"
            );
        }

        // Flag-like model rejected
        let err = validate_and_enqueue(
            &state,
            SendMessageRequest {
                from_peer: Some("human".to_string()),
                from_session: None,
                room_id: None,
                room_title: None,
                targets: vec![TargetRoute {
                    peer_id: "codex-test".to_string(),
                    session_strategy: SessionStrategy::New {
                        title: None,
                        cwd: Some("/tmp/repo".to_string()),
                    },
                    model: Some("--config=x".to_string()),
                }],
                content: "hi".to_string(),
                reply_to: None,
                attachments: None,
            },
        )
        .await
        .unwrap_err();
        assert!(matches!(err, FlockError::InvalidRequest(_)));
    }

    #[tokio::test]
    async fn validate_and_enqueue_infers_peer_from_session_and_supports_flock_goal_system_sender() {
        let store = FlockStore::open_in_memory().unwrap();
        let state = HubState::new(store);
        for (id, allowed_callers, max_hops) in [
            ("chatgpt", None, 4),
            ("restricted", Some(vec!["chatgpt".to_string()]), 1),
        ] {
            state
                .store
                .upsert_peer(&PeerProfile {
                    id: id.into(),
                    display_name: id.into(),
                    aliases: vec![],
                    harness_kind: flock_core::HarnessKind::DshDesktop,
                    capabilities: vec![],
                    description: String::new(),
                    endpoint: PeerEndpoint::Local,
                    permissions: flock_core::PeerPermissions {
                        allowed_callers,
                        max_autonomous_hops: max_hops,
                        ..Default::default()
                    },
                })
                .unwrap();
        }
        state
            .store
            .upsert_session(&SessionRef {
                peer_id: "chatgpt".into(),
                session_id: "sid-chatgpt-q".into(),
                title: None,
                workspace_path: None,
                run_state: RunState::Idle,
                updated_at: 1,
                summary: None,
                stalled: false,
                busy_since: None,
            })
            .unwrap();

        // Missing from_peer + unique from_session infers `chatgpt` instead of `human`.
        let inferred = validate_and_enqueue(
            &state,
            SendMessageRequest {
                from_peer: None,
                from_session: Some("sid-chatgpt-q".into()),
                room_id: Some("room-infer".into()),
                room_title: None,
                targets: vec![TargetRoute {
                    peer_id: "restricted".into(),
                    session_strategy: SessionStrategy::Auto,
                    model: None,
                }],
                content: "inferred sender".into(),
                reply_to: None,
                attachments: None,
            },
        )
        .await
        .unwrap();
        let msg = state
            .store
            .get_message(&inferred.message_id)
            .unwrap()
            .unwrap();
        assert_eq!(msg.from_peer, "chatgpt");
        assert_eq!(msg.hop_count, 1);

        // `flock-goal` system sender bypasses allowed_callers / max_hops and is never recorded as `human`.
        let goal_resp = validate_and_enqueue(
            &state,
            SendMessageRequest {
                from_peer: Some(crate::goal::GOAL_SYSTEM_PEER.into()),
                from_session: None,
                room_id: Some("room-infer".into()),
                room_title: None,
                targets: vec![TargetRoute {
                    peer_id: "restricted".into(),
                    session_strategy: SessionStrategy::Auto,
                    model: None,
                }],
                content: "[Goal Attention: needs_input] check".into(),
                reply_to: Some(inferred.message_id.clone()),
                attachments: None,
            },
        )
        .await
        .unwrap();
        let goal_msg = state
            .store
            .get_message(&goal_resp.message_id)
            .unwrap()
            .unwrap();
        assert_eq!(goal_msg.from_peer, crate::goal::GOAL_SYSTEM_PEER);
        assert_eq!(goal_msg.hop_count, 0);
    }

    #[tokio::test]
    async fn unmatched_foreign_cwd_does_not_become_a_local_room_default() {
        let state = HubState::new(FlockStore::open_in_memory().unwrap());
        let sent = validate_and_enqueue(
            &state,
            SendMessageRequest {
                from_peer: Some("human".into()),
                from_session: None,
                room_id: None,
                room_title: Some("Foreign checkout".into()),
                targets: vec![TargetRoute {
                    peer_id: "chatgpt".into(),
                    model: None,
                    session_strategy: SessionStrategy::New {
                        title: None,
                        cwd: Some(r"/C:\Users\cc\Desktop\missing-stage2-project".into()),
                    },
                }],
                content: "work".into(),
                reply_to: None,
                attachments: None,
            },
        )
        .await
        .unwrap();
        assert_eq!(
            state
                .store
                .get_room(&sent.room_id)
                .unwrap()
                .unwrap()
                .default_cwd,
            None
        );
        assert!(matches!(
            sent.deliveries[0].session_strategy,
            SessionStrategy::New { cwd: None, .. }
        ));
    }

    #[tokio::test]
    async fn validate_and_enqueue_auto_backfills_room_default_cwd() {
        let store = FlockStore::open_in_memory().unwrap();
        let state = HubState::new(store);
        let peer = test_peer("chatgpt", flock_core::HarnessKind::ChatGpt);
        state.store.upsert_peer(&peer).unwrap();

        let alpha = tempfile::tempdir().unwrap();
        let beta = tempfile::tempdir().unwrap();
        let alpha_path = alpha.path().to_str().unwrap();
        let beta_path = beta.path().to_str().unwrap();
        // 1. Auto-created room infers default_cwd from SessionStrategy::New { cwd }.
        let sent_new = validate_and_enqueue(
            &state,
            SendMessageRequest {
                from_peer: Some("human".into()),
                from_session: None,
                room_id: None,
                room_title: Some("Auto CWD".into()),
                targets: vec![TargetRoute {
                    peer_id: "chatgpt".into(),
                    session_strategy: SessionStrategy::New {
                        title: None,
                        cwd: Some(format!("  {alpha_path}  ")),
                    },
                    model: None,
                }],
                content: "hello".into(),
                reply_to: None,
                attachments: None,
            },
        )
        .await
        .unwrap();
        let r1 = state.store.get_room(&sent_new.room_id).unwrap().unwrap();
        assert_eq!(r1.default_cwd.as_deref(), Some(alpha_path));

        // 2. Existing room with default_cwd=None infers from target session workspace_path.
        let r2_init = state
            .store
            .create_room(Some("No CWD Room"), &["chatgpt".into()], None, None)
            .unwrap();
        assert!(r2_init.default_cwd.is_none());
        state
            .store
            .upsert_session(&SessionRef {
                peer_id: "chatgpt".into(),
                session_id: "sess-ws-1".into(),
                title: Some("T".into()),
                workspace_path: Some(beta_path.into()),
                run_state: RunState::Idle,
                updated_at: now_unix_secs(),
                summary: None,
                stalled: false,
                busy_since: None,
            })
            .unwrap();
        let mut rx = state.ui_tx.subscribe();
        validate_and_enqueue(
            &state,
            SendMessageRequest {
                from_peer: Some("human".into()),
                from_session: None,
                room_id: Some(r2_init.id.clone()),
                room_title: None,
                targets: vec![TargetRoute {
                    peer_id: "chatgpt".into(),
                    session_strategy: SessionStrategy::Existing {
                        session_id: "sess-ws-1".into(),
                        fallback_to_new: false,
                    },
                    model: None,
                }],
                content: "continue".into(),
                reply_to: None,
                attachments: None,
            },
        )
        .await
        .unwrap();
        let r2 = state.store.get_room(&r2_init.id).unwrap().unwrap();
        assert_eq!(r2.default_cwd.as_deref(), Some(beta_path));
        let mut saw_room_updated = false;
        while let Ok(ev) = rx.try_recv() {
            if let WsUiEvent::RoomUpdated(r) = ev
                && r.id == r2_init.id
                && r.default_cwd.as_deref() == Some(beta_path)
            {
                saw_room_updated = true;
            }
        }
        assert!(saw_room_updated, "expected RoomUpdated broadcast with inferred default_cwd");
    }

    #[tokio::test]
    async fn dispatch_falls_back_to_room_peer_model_and_records_token_usage() {
        use std::sync::Mutex;

        struct RecordingAdapter {
            seen_models: Arc<Mutex<Vec<Option<String>>>>,
            outcome_usage: Option<TokenUsage>,
            reply_text: Option<String>,
        }

        #[async_trait::async_trait]
        impl HarnessRuntimeAdapter for RecordingAdapter {
            fn kind(&self) -> flock_core::HarnessKind {
                flock_core::HarnessKind::Pi
            }
            fn capabilities(&self) -> flock_core::AdapterCapabilities {
                flock_core::AdapterCapabilities::default()
            }
            async fn is_online(&self, _peer: &PeerProfile) -> bool {
                true
            }
            async fn list_sessions(
                &self,
                _peer: &PeerProfile,
                _filter: &flock_core::SessionFilter,
            ) -> flock_core::Result<Vec<SessionRef>> {
                Ok(vec![])
            }
            async fn resolve_auto_session(
                &self,
                _peer: &PeerProfile,
                _ctx: &AdapterRoutingContext,
            ) -> flock_core::Result<Option<String>> {
                Ok(None)
            }
            async fn refresh_session_states(
                &self,
                _peer: &PeerProfile,
                _session_ids: &[String],
            ) -> flock_core::Result<Vec<SessionRef>> {
                Ok(vec![])
            }
            async fn is_session_idle(
                &self,
                _peer: &PeerProfile,
                _session_key: &str,
            ) -> flock_core::Result<bool> {
                Ok(true)
            }
            async fn dispatch(
                &self,
                req: AdapterDispatchRequest,
            ) -> flock_core::Result<flock_core::AdapterDispatchOutcome> {
                self.seen_models.lock().unwrap().push(req.model);
                Ok(flock_core::AdapterDispatchOutcome {
                    actual_session_id: req.session_key,
                    channel: "cli".to_string(),
                    delivered: true,
                    defer_reason: None,
                    direct_reply: self.reply_text.clone(),
                    token_usage: self.outcome_usage.clone(),
                })
            }
        }

        let store = FlockStore::open_in_memory().unwrap();
        let pi_peer = test_peer("pi", flock_core::HarnessKind::Pi);
        store.upsert_peer(&pi_peer).unwrap();
        let room = store
            .create_room(Some("Fallback Room"), &["pi".into()], None, None)
            .unwrap();
        store
            .set_room_peer_models(
                &room.id,
                &[("pi".to_string(), "openai/gpt-5".to_string())]
                    .into_iter()
                    .collect(),
            )
            .unwrap();

        let prompt_msg = ChatMessage {
            id: "msg-prompt-1".into(),
            room_id: room.id.clone(),
            from_peer: "human".into(),
            from_session: None,
            content: "Please summarize this module.".into(),
            reply_to: None,
            hop_count: 0,
            attachments: vec![],
            created_at: now_unix_ms() - 500,
            token_usage: None,
        };
        store.insert_message(&prompt_msg).unwrap();

        let delivery_none_model = DeliveryRecord {
            id: "del-1".into(),
            message_id: prompt_msg.id.clone(),
            room_id: room.id.clone(),
            from_peer: "human".into(),
            target_peer: "pi".into(),
            target_session: None,
            session_strategy: SessionStrategy::Auto,
            status: DeliveryStatus::Dispatched,
            attempts: 1,
            last_error: None,
            debounce_until: None,
            next_retry_at: None,
            created_at: prompt_msg.created_at,
            updated_at: prompt_msg.created_at,
            delivered_at: None,
            lease_until: None,
            wait_reason: None,
            remote_delivery_id: None,
            remote_status: None,
            remote_wait_reason: None,
            model: None,
        };

        let seen = Arc::new(Mutex::new(Vec::new()));
        let state = HubState::new(store);

        // 1. Estimated usage when adapter returns direct_reply without provider usage.
        let est_adapter: Arc<dyn HarnessRuntimeAdapter> = Arc::new(RecordingAdapter {
            seen_models: Arc::clone(&seen),
            outcome_usage: None,
            reply_text: Some("Summary ready.".into()),
        });
        dispatch_runtime_adapter_with_timeout_or_busy(
            &state,
            &est_adapter,
            &pi_peer,
            "sid-est",
            &delivery_none_model,
            &[prompt_msg.clone()],
            None,
        )
        .await
        .unwrap();
        assert_eq!(seen.lock().unwrap().as_slice(), &[Some("openai/gpt-5".into())]);

        let msgs = state.store.list_room_messages(&room.id, 10).unwrap();
        let reply_est = msgs.iter().find(|m| m.from_peer == "pi").unwrap();
        let est_usage = reply_est.token_usage.as_ref().expect("estimated token usage");
        assert!(est_usage.estimated);
        assert!(est_usage.total_tokens > 0);

        // 2. Exact provider usage preferred over estimation; explicit delivery model wins.
        let mut delivery_explicit = delivery_none_model.clone();
        delivery_explicit.id = "del-2".into();
        delivery_explicit.model = Some("explicit/model".into());
        let exact = TokenUsage {
            input_tokens: 77,
            output_tokens: 33,
            cache_read_tokens: 11,
            cache_write_tokens: 0,
            total_tokens: 121,
            estimated: false,
        };
        let exact_adapter: Arc<dyn HarnessRuntimeAdapter> = Arc::new(RecordingAdapter {
            seen_models: Arc::clone(&seen),
            outcome_usage: Some(exact.clone()),
            reply_text: Some("Exact reply.".into()),
        });
        let prompt_msg_2 = ChatMessage {
            id: "msg-prompt-2".into(),
            created_at: now_unix_ms() - 10,
            ..prompt_msg
        };
        state.store.insert_message(&prompt_msg_2).unwrap();
        dispatch_runtime_adapter_with_timeout_or_busy(
            &state,
            &exact_adapter,
            &pi_peer,
            "sid-exact",
            &delivery_explicit,
            &[prompt_msg_2],
            None,
        )
        .await
        .unwrap();
        assert_eq!(
            seen.lock().unwrap().as_slice(),
            &[Some("openai/gpt-5".into()), Some("explicit/model".into())]
        );

        let msgs2 = state.store.list_room_messages(&room.id, 10).unwrap();
        let reply_exact = msgs2
            .iter()
            .find(|m| m.content == "Exact reply.")
            .unwrap();
        assert_eq!(reply_exact.token_usage, Some(exact));
    }
}
