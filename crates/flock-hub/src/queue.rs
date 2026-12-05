use crate::antigravity::{create_conversation, get_conversation};
use crate::cli_runner::{
    is_cli_harness, CliInvocationMode, CliRunRequest, CliSessionBusyGuard, CliStreamEvent,
};
use crate::state::HubState;
use flock_core::{
    now_unix_ms, now_unix_secs, ChatMessage, DeliveryRecord, DeliveryStatus, FlockError,
    HarnessKind, PeerEndpoint, PeerProfile, Result, RunState, SendMessageRequest,
    SendMessageResponse, SessionFilter, SessionRef, SessionStrategy, StreamDeltaPayload,
    TargetRoute, WsUiEvent, DEFAULT_MAX_AUTONOMOUS_HOPS,
};
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashSet};
use std::sync::Arc;
use std::time::Duration;
use tokio::time::{sleep_until, Instant};
use uuid::Uuid;

const ECHO_GUARD_WINDOW_MS: i64 = 60_000;

/// Quiet gap (90s) after which a new top-level (`reply_to: None`) peer message in a room
/// starts a fresh round (`hop_count = 1`) instead of inheriting hops from finished earlier rounds.
const HOP_NEW_ROUND_IDLE_MS: i64 = 90_000;

/// Room-wide silence window (5 minutes) after which even an explicit `reply_to` resets
/// the autonomous hop counter so long-lived rooms are never permanently bricked.
const HOP_ROOM_COOLDOWN_MS: i64 = 300_000;

pub async fn validate_and_enqueue(
    state: &Arc<HubState>,
    req: SendMessageRequest,
) -> Result<SendMessageResponse> {
    if req.targets.is_empty() {
        return Err(FlockError::InvalidRequest(
            "targets must contain at least one TargetRoute".to_string(),
        ));
    }
    let has_attachments = req
        .attachments
        .as_ref()
        .is_some_and(|atts| !atts.is_empty());
    if req.content.trim().is_empty() && !has_attachments {
        return Err(FlockError::InvalidRequest(
            "message content cannot be empty".to_string(),
        ));
    }

    let from_peer = req
        .from_peer
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("human")
        .to_string();
    let is_human = from_peer == "human";

    let caller_profile = if !is_human {
        let p = state.store.get_peer(&from_peer)?;
        if let Some(ref caller) = p {
            if !caller.permissions.can_initiate {
                return Err(FlockError::PermissionDenied(format!(
                    "peer '{from_peer}' is not allowed to initiate calls (can_initiate=false)"
                )));
            }
        }
        p
    } else {
        None
    };

    let explicit_title = req
        .room_title
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);

    let initial_title = explicit_title
        .clone()
        .or_else(|| {
            req.targets.iter().find_map(|t| match &t.session_strategy {
                SessionStrategy::New { title: Some(tit), .. } => {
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

    let existed = req
        .room_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .and_then(|id| state.store.get_room(id).ok().flatten())
        .is_some();

    let mut room = state
        .store
        .ensure_room(req.room_id.as_deref(), initial_title.as_deref())?;

    if room.archived {
        return Err(FlockError::InvalidRequest(format!(
            "room '{}' is archived; unarchive it before sending messages",
            room.id
        )));
    }

    if existed {
        if let Some(ref new_title) = explicit_title {
            if room.title == room.id || room.title.starts_with("Room ") {
                if let Some(updated) = state.store.update_room(&room.id, Some(new_title), None)? {
                    room = updated;
                    state.broadcast_ui(WsUiEvent::RoomUpdated(room.clone()));
                }
            }
        }
    } else {
        state.broadcast_ui(WsUiEvent::RoomUpdated(room.clone()));
    }

    let now_ms = now_unix_ms();

    // Compute autonomous hop count (reset across quiet inter-round gaps so multi-round rooms never brick)
    let latest_room_msg = if !is_human {
        state.store.list_room_messages(&room.id, 1)?.pop()
    } else {
        None
    };
    let parent_msg = if !is_human {
        match req.reply_to.as_deref() {
            Some(parent_id) => state.store.get_message(parent_id)?,
            None => None,
        }
    } else {
        None
    };
    let hop_count = compute_autonomous_hop_count(
        is_human,
        now_ms,
        parent_msg.as_ref(),
        latest_room_msg.as_ref(),
    );

    let recent_msgs = if !is_human {
        state.store.list_room_messages(&room.id, 12)?
    } else {
        Vec::new()
    };
    let normalized_content = req.content.trim();

    // Validate every target before writing anything
    let mut validated_targets: Vec<(TargetRoute, Option<PeerProfile>, Option<String>)> =
        Vec::with_capacity(req.targets.len());

    for target in &req.targets {
        if target.peer_id.trim().eq_ignore_ascii_case("human") {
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
                });
                if is_echo {
                    return Err(FlockError::EchoGuard(format!(
                        "duplicate or echoed message between '{from_peer}' and 'human' suppressed"
                    )));
                }
            }
            validated_targets.push((
                TargetRoute {
                    peer_id: "human".to_string(),
                    session_strategy: SessionStrategy::Auto,
                },
                None,
                None,
            ));
            continue;
        }

        let target_peer = state
            .store
            .get_peer(&target.peer_id)?
            .ok_or_else(|| FlockError::NotFound(format!("unknown target peer '{}'", target.peer_id)))?;

        if !target_peer.permissions.can_be_called {
            return Err(FlockError::PermissionDenied(format!(
                "target peer '{}' has can_be_called=false",
                target.peer_id
            )));
        }

        if !is_human {
            if let Some(ref allowed) = target_peer.permissions.allowed_callers {
                if !allowed.iter().any(|c| c == &from_peer) {
                    return Err(FlockError::PermissionDenied(format!(
                        "peer '{from_peer}' is not in allowed_callers of '{}'",
                        target.peer_id
                    )));
                }
            }
        }

        match &target.session_strategy {
            SessionStrategy::New { .. } if !target_peer.permissions.allow_new_session => {
                return Err(FlockError::PermissionDenied(format!(
                    "target peer '{}' disallows creating new sessions",
                    target.peer_id
                )));
            }
            SessionStrategy::Existing { .. } if !target_peer.permissions.allow_reuse_session => {
                return Err(FlockError::PermissionDenied(format!(
                    "target peer '{}' disallows reusing existing sessions",
                    target.peer_id
                )));
            }
            _ => {}
        }

        if !is_human {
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

        let resolved_session = resolve_initial_session(
            state,
            &target_peer,
            &target.session_strategy,
            &room.id,
            req.reply_to.as_deref(),
            &from_peer,
            req.from_session.as_deref(),
        )
        .await?;

        // Echo guard for autonomous peers
        if !is_human {
            if from_peer == target.peer_id {
                match &target.session_strategy {
                    SessionStrategy::Auto => {
                        return Err(FlockError::EchoGuard(format!(
                            "peer '{from_peer}' cannot self-send with Auto session strategy"
                        )));
                    }
                    SessionStrategy::Existing { session_id }
                        if req.from_session.as_deref() == Some(session_id.as_str()) =>
                    {
                        return Err(FlockError::EchoGuard(format!(
                            "peer '{from_peer}' cannot send to its own session '{session_id}'"
                        )));
                    }
                    _ => {}
                }
            }

            if !normalized_content.is_empty() {
                let is_echo = recent_msgs.iter().any(|m| {
                    (now_ms - m.created_at) <= ECHO_GUARD_WINDOW_MS
                        && m.content.trim() == normalized_content
                        && (m.from_peer == from_peer || m.from_peer == target.peer_id)
                });
                if is_echo {
                    return Err(FlockError::EchoGuard(format!(
                        "duplicate or echoed message between '{from_peer}' and '{}' suppressed",
                        target.peer_id
                    )));
                }
            }
        }

        validated_targets.push((target.clone(), Some(target_peer), resolved_session));
    }

    let message = ChatMessage {
        id: format!("msg-{}", Uuid::new_v4()),
        room_id: room.id.clone(),
        from_peer: from_peer.clone(),
        from_session: req.from_session.clone(),
        content: req.content,
        reply_to: req.reply_to,
        hop_count,
        attachments: req.attachments.unwrap_or_default(),
        created_at: now_ms,
    };
    state.store.insert_message(&message)?;
    if from_peer == "antigravity" {
        if let Some(conv_id) = message
            .from_session
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            state.agy_tailer.stop_tail(conv_id).await;
        }
    }
    state.broadcast_ui(WsUiEvent::MessageCreated(message.clone()));

    let mut deliveries = Vec::with_capacity(validated_targets.len());
    let mut has_queued = false;
    for (target, peer_opt, resolved_session) in validated_targets {
        let is_human_target = peer_opt.is_none();
        let delivery = DeliveryRecord {
            id: format!("del-{}", Uuid::new_v4()),
            message_id: message.id.clone(),
            room_id: room.id.clone(),
            from_peer: from_peer.clone(),
            target_peer: target.peer_id,
            target_session: resolved_session,
            session_strategy: target.session_strategy,
            status: if is_human_target {
                DeliveryStatus::Delivered
            } else {
                has_queued = true;
                DeliveryStatus::Queued
            },
            attempts: if is_human_target { 1 } else { 0 },
            last_error: None,
            debounce_until: None,
            next_retry_at: None,
            created_at: now_ms,
            updated_at: now_ms,
            delivered_at: if is_human_target { Some(now_ms) } else { None },
        };
        state.store.insert_delivery(&delivery)?;
        state.broadcast_ui(WsUiEvent::DeliveryUpdated(delivery.clone()));
        deliveries.push(delivery);
    }

    if has_queued {
        state.queue_notify.notify_one();
    }

    Ok(SendMessageResponse {
        message_id: message.id,
        room_id: room.id,
        deliveries,
    })
}

fn is_new_session_key(session_key: &str) -> bool {
    session_key == "__new__" || session_key.starts_with("__new__:")
}

fn normalize_workspace_for_compare(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    #[cfg(windows)]
    {
        let mut s = trimmed.replace('/', "\\");
        if let Some(rest) = s.strip_prefix(r"\\?\") {
            s = rest.to_string();
        }
        while s.len() > 3 && s.ends_with('\\') {
            s.pop();
        }
        if s.len() == 2 && s.as_bytes()[1] == b':' {
            s.push('\\');
        }
        Some(s.to_lowercase())
    }
    #[cfg(not(windows))]
    {
        let mut s = trimmed.to_string();
        while s.len() > 1 && s.ends_with('/') {
            s.pop();
        }
        Some(s)
    }
}

fn workspaces_match(a: &str, b: &str) -> bool {
    match (
        normalize_workspace_for_compare(a),
        normalize_workspace_for_compare(b),
    ) {
        (Some(na), Some(nb)) => na == nb,
        _ => false,
    }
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

async fn resolve_new_cli_cwd(
    state: &Arc<HubState>,
    explicit_cwd: Option<&str>,
    from_peer: &str,
    from_session: Option<&str>,
) -> Option<String> {
    if let Some(dir) = explicit_cwd.map(str::trim).filter(|s| !s.is_empty()) {
        return Some(dir.to_string());
    }
    if let Some(caller_wp) = resolve_caller_workspace(state, from_peer, from_session).await {
        if std::path::Path::new(&caller_wp).is_dir() {
            return Some(caller_wp);
        }
    }
    let home = flock_core::user_home_dir();
    if home.is_dir() {
        return Some(home.to_string_lossy().into_owned());
    }
    None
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
        SessionStrategy::Existing { session_id } => Ok(Some(session_id.clone())),
        SessionStrategy::New { .. } => Ok(None),
        SessionStrategy::Auto => {
            if !peer.permissions.allow_reuse_session {
                return Ok(None);
            }

            // 1. Reply-to affinity: if replying to a specific message from `peer`, route back to its `from_session`
            if let Some(parent_id) = reply_to {
                if let Some(parent) = state.store.get_message(parent_id)? {
                    if parent.from_peer == peer.id {
                        if let Some(sid) = parent.from_session.filter(|s| !s.trim().is_empty()) {
                            return Ok(Some(sid));
                        }
                    }
                }
            }

            // 2. Room history affinity: newest message in this room originating from `peer`
            let room_msgs = state.store.list_room_messages(room_id, 50)?;
            if let Some(sid) = room_msgs
                .iter()
                .rev()
                .find(|m| m.from_peer == peer.id)
                .and_then(|m| m.from_session.as_ref())
                .filter(|s| !s.trim().is_empty())
                .cloned()
            {
                return Ok(Some(sid));
            }

            // 3. Room delivery affinity: any prior delivery in this room targeting `peer`
            let recent_deliveries = state.store.list_deliveries(None, 200)?;
            if let Some(sid) = recent_deliveries
                .iter()
                .find(|d| d.room_id == room_id && d.target_peer == peer.id)
                .and_then(|d| d.target_session.as_ref())
                .filter(|s| !s.trim().is_empty())
                .cloned()
            {
                return Ok(Some(sid));
            }

            // 3b. For Codex, prefer interactive / Codex Desktop sessions over headless `codex_exec` threads
            if peer.harness_kind == HarnessKind::Codex {
                if let Some(sid) = state
                    .find_preferred_cli_auto_session(&peer.id, peer.harness_kind)
                    .await
                {
                    return Ok(Some(sid));
                }
            }

            // 3c. For non-Codex CLI peers (e.g. Claude Code, OpenCode, Gemini CLI), when no
            // room-local affinity exists yet, align with the caller's workspace instead of
            // hijacking an unrelated repository's idle session.
            if is_cli_harness(peer.harness_kind) && peer.harness_kind != HarnessKind::Codex {
                if let Some(caller_wp) =
                    resolve_caller_workspace(state, from_peer, from_session).await
                {
                    let cli_sessions = state
                        .list_sessions_filtered_for_peer(
                            &peer.id,
                            &SessionFilter {
                                limit: Some(200),
                                ..Default::default()
                            },
                        )
                        .await?;
                    if let Some(matched) = cli_sessions.iter().find(|s| {
                        s.run_state == RunState::Idle
                            && s.workspace_path
                                .as_deref()
                                .is_some_and(|wp| workspaces_match(wp, &caller_wp))
                    }) {
                        return Ok(Some(matched.session_id.clone()));
                    }
                    if peer.permissions.allow_new_session {
                        return Ok(None);
                    }
                }
            }

            let sessions = state.store.list_sessions(Some(&peer.id))?;

            // 4. For Antigravity, strongly prefer sessions actively listening via `wait-inbox`
            if peer.harness_kind == HarnessKind::Antigravity {
                let waiters = state.agy_inbox.waiter_session_ids().await;
                if !waiters.is_empty() {
                    if let Some(idle_waiter) = waiters.iter().find(|wid| {
                        sessions
                            .iter()
                            .any(|s| &s.session_id == *wid && s.run_state == RunState::Idle)
                    }) {
                        return Ok(Some(idle_waiter.clone()));
                    }
                    return Ok(Some(waiters[0].clone()));
                }
            }

            // 5. Fallback: Prefer Idle, then Busy/WaitingApproval, then any non-Offline session
            if let Some(idle) = sessions.iter().find(|s| s.run_state == RunState::Idle) {
                return Ok(Some(idle.session_id.clone()));
            }
            if let Some(active) = sessions.iter().find(|s| s.run_state != RunState::Offline) {
                return Ok(Some(active.session_id.clone()));
            }
            if peer.harness_kind == HarnessKind::Antigravity {
                if let Some(entry) = state.agy_registry.any_entry().await {
                    return Ok(Some(entry.conversation_id));
                }
            }
            Ok(None)
        }
    }
}

pub fn spawn_queue_worker(state: Arc<HubState>) {
    tokio::spawn(async move {
        if let Ok(recovered) = state.store.recover_deliveries_on_boot() {
            for d in recovered {
                state.broadcast_ui(WsUiEvent::DeliveryUpdated(d));
            }
        }

        loop {
            let next_deadline = match run_queue_tick(&state).await {
                Ok(deadline) => deadline,
                Err(e) => {
                    tracing::error!("queue tick error: {e}");
                    None
                }
            };

            let poll_interval = Duration::from_millis(500);
            let sleep_target = match next_deadline {
                Some(dl) => dl.min(Instant::now() + poll_interval),
                None => Instant::now() + poll_interval,
            };

            tokio::select! {
                _ = state.queue_notify.notified() => {}
                _ = sleep_until(sleep_target) => {}
            }
        }
    });
}

/// Evaluates all pending deliveries and returns the earliest `Instant` at which a `Debouncing`
/// batch should be re-evaluated for dispatch.
pub async fn run_queue_tick(state: &Arc<HubState>) -> Result<Option<Instant>> {
    let paused = state.store.is_paused()?;
    let pending = state.store.list_pending_deliveries()?;
    if pending.is_empty() {
        return Ok(None);
    }

    if paused {
        for d in pending {
            if d.status == DeliveryStatus::Debouncing || d.status == DeliveryStatus::Queued {
                if let Some(updated) = state.store.update_delivery(
                    &d.id,
                    DeliveryStatus::WaitingIdle,
                    None,
                    None,
                    None,
                    Some(None),
                    None,
                )? {
                    state.broadcast_ui(WsUiEvent::DeliveryUpdated(updated));
                }
            }
        }
        return Ok(None);
    }

    // Best-effort refresh of Antigravity session states for pending deliveries
    refresh_antigravity_states(state, &pending).await;

    let now_ms = now_unix_ms();
    let mut earliest_deadline_ms: Option<i64> = None;

    // Group by (target_peer, session_key)
    let mut groups: BTreeMap<(String, String), Vec<DeliveryRecord>> = BTreeMap::new();
    for mut d in pending {
        if let Some(retry_at) = d.next_retry_at {
            if retry_at > now_ms {
                earliest_deadline_ms =
                    Some(earliest_deadline_ms.map_or(retry_at, |m| m.min(retry_at)));
                continue;
            }
        }
        if d.target_session.is_none() && matches!(d.session_strategy, SessionStrategy::Auto) {
            if let Ok(Some(peer)) = state.store.get_peer(&d.target_peer) {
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
                    if let Ok(Some(updated)) = state.store.update_delivery(
                        &d.id,
                        d.status,
                        Some(&resolved),
                        None,
                        None,
                        None,
                        None,
                    ) {
                        d = updated;
                    } else {
                        d.target_session = Some(resolved);
                    }
                }
            }
        }
        let session_key = d
            .target_session
            .clone()
            .unwrap_or_else(|| format!("__new__:{}", d.room_id));
        groups
            .entry((d.target_peer.clone(), session_key))
            .or_default()
            .push(d);
    }

    for ((peer_id, session_key), deliveries) in groups {
        let Some(peer) = state.store.get_peer(&peer_id)? else {
            for d in deliveries {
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

        let is_idle = is_target_idle(state, &peer, &session_key).await?;
        if !is_idle {
            // Busy / WaitingApproval / Offline -> reset any Debouncing back to WaitingIdle!
            for d in deliveries {
                if d.status != DeliveryStatus::WaitingIdle || d.debounce_until.is_some() {
                    if let Some(updated) = state.store.update_delivery(
                        &d.id,
                        DeliveryStatus::WaitingIdle,
                        None,
                        None,
                        None,
                        Some(None),
                        None,
                    )? {
                        state.broadcast_ui(WsUiEvent::DeliveryUpdated(updated));
                    }
                }
            }
            continue;
        }

        // Target is IDLE: move Queued/WaitingIdle -> Debouncing, or dispatch ready Debouncing batch
        let debounce_ms = peer.permissions.debounce_ms as i64;
        let mut debouncing_batch: Vec<DeliveryRecord> = Vec::new();
        let mut group_deadline_ms: Option<i64> = None;

        for d in deliveries {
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
                        state.broadcast_ui(WsUiEvent::DeliveryUpdated(updated.clone()));
                        group_deadline_ms = Some(group_deadline_ms.map_or(dl, |m| m.max(dl)));
                        debouncing_batch.push(updated);
                    }
                }
                DeliveryStatus::Debouncing => {
                    let dl = d.debounce_until.unwrap_or(now_ms + debounce_ms);
                    group_deadline_ms = Some(group_deadline_ms.map_or(dl, |m| m.max(dl)));
                    debouncing_batch.push(d);
                }
                _ => {}
            }
        }

        let Some(deadline_ms) = group_deadline_ms else {
            continue;
        };

        if now_ms >= deadline_ms && !debouncing_batch.is_empty() {
            // For CLI harnesses without a live WS adapter, synchronously acquire the in-memory
            // busy slot BEFORE spawning (including per-room `__new__:{room_id}` slots) so
            // concurrent deliveries cannot race through `is_target_idle`.
            let ws_connected = state.adapters.read().await.contains_key(&peer.id);
            let cli_busy_guard = if matches!(peer.endpoint, PeerEndpoint::Local)
                && !ws_connected
                && is_cli_harness(peer.harness_kind)
            {
                match state.cli_runner.try_acquire_session(&peer.id, &session_key) {
                    Some(guard) => Some(guard),
                    None => {
                        for d in debouncing_batch {
                            if let Some(updated) = state.store.update_delivery(
                                &d.id,
                                DeliveryStatus::WaitingIdle,
                                None,
                                None,
                                None,
                                Some(None),
                                None,
                            )? {
                                state.broadcast_ui(WsUiEvent::DeliveryUpdated(updated));
                            }
                        }
                        continue;
                    }
                }
            } else {
                None
            };

            // Mark all deliveries in this batch Dispatched synchronously before spawning task
            let mut dispatched = Vec::with_capacity(debouncing_batch.len());
            for d in debouncing_batch {
                if let Some(updated) = state.store.update_delivery(
                    &d.id,
                    DeliveryStatus::Dispatched,
                    None,
                    Some(d.attempts + 1),
                    None,
                    Some(None),
                    None,
                )? {
                    state.broadcast_ui(WsUiEvent::DeliveryUpdated(updated.clone()));
                    dispatched.push(updated);
                }
            }

            if !dispatched.is_empty() {
                let state_clone = Arc::clone(state);
                let peer_clone = peer.clone();
                let sk_clone = session_key.clone();
                tokio::spawn(async move {
                    dispatch_batch(state_clone, peer_clone, sk_clone, dispatched, cli_busy_guard)
                        .await;
                });
            }
        } else {
            earliest_deadline_ms = Some(earliest_deadline_ms.map_or(deadline_ms, |m| m.min(deadline_ms)));
        }
    }

    Ok(earliest_deadline_ms.map(|dl| {
        let remaining_ms = (dl - now_unix_ms()).max(1) as u64;
        Instant::now() + Duration::from_millis(remaining_ms)
    }))
}

async fn refresh_antigravity_states(state: &Arc<HubState>, pending: &[DeliveryRecord]) {
    let mut seen = HashSet::new();
    for d in pending {
        if d.target_peer != "antigravity" {
            continue;
        }
        let Some(ref sid) = d.target_session else {
            continue;
        };
        if !seen.insert(sid.clone()) {
            continue;
        }
        let entry = match state.agy_registry.get(sid).await {
            Some(e) => Some(e),
            None => state.agy_registry.any_entry().await,
        };
        if let Some(entry) = entry {
            if let Ok(sess) = get_conversation(&state.http_client, &entry, sid).await {
                let prev = state
                    .store
                    .get_session("antigravity", sid)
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

async fn is_target_idle(
    state: &Arc<HubState>,
    peer: &PeerProfile,
    session_key: &str,
) -> Result<bool> {
    if matches!(peer.endpoint, PeerEndpoint::Remote { .. }) {
        return Ok(true);
    }

    let ws_connected = state.adapters.read().await.contains_key(&peer.id);

    if is_new_session_key(session_key) {
        if !peer.permissions.allow_new_session {
            return Ok(false);
        }
        return match peer.harness_kind {
            HarnessKind::Antigravity => {
                Ok(!state.agy_registry.is_empty().await
                    || !state.agy_inbox.waiter_session_ids().await.is_empty())
            }
            HarnessKind::DshDesktop => Ok(ws_connected),
            HarnessKind::ClaudeCode
            | HarnessKind::Codex
            | HarnessKind::OpenCode
            | HarnessKind::GeminiCli => {
                if ws_connected {
                    return Ok(true);
                }
                Ok(state.cli_runner.is_available(peer.harness_kind)
                    && !state.cli_runner.is_session_busy(&peer.id, session_key))
            }
            _ => Ok(ws_connected),
        };
    }

    let session = state.store.get_session(&peer.id, session_key)?;
    match peer.harness_kind {
        HarnessKind::DshDesktop => {
            if !ws_connected {
                return Ok(false);
            }
            Ok(session.is_some_and(|s| s.run_state == RunState::Idle))
        }
        HarnessKind::Antigravity => {
            if let Some(s) = session {
                return Ok(s.run_state == RunState::Idle);
            }
            // If wait-inbox is actively listening for this session ID, treat as Idle
            Ok(state.agy_inbox.has_waiter(session_key).await)
        }
        HarnessKind::ClaudeCode
        | HarnessKind::Codex
        | HarnessKind::OpenCode
        | HarnessKind::GeminiCli => {
            if ws_connected {
                return Ok(session.is_some_and(|s| s.run_state == RunState::Idle));
            }
            if !state.cli_runner.is_available(peer.harness_kind) {
                return Ok(false);
            }
            if state.cli_runner.is_session_busy(&peer.id, session_key) {
                return Ok(false);
            }
            if session
                .as_ref()
                .is_some_and(|s| matches!(s.run_state, RunState::Busy | RunState::WaitingApproval))
            {
                return Ok(false);
            }
            Ok(true)
        }
        _ => {
            if ws_connected {
                Ok(session.is_some_and(|s| s.run_state == RunState::Idle))
            } else {
                Ok(false)
            }
        }
    }
}

async fn dispatch_batch(
    state: Arc<HubState>,
    peer: PeerProfile,
    session_key: String,
    batch: Vec<DeliveryRecord>,
    cli_busy_guard: Option<CliSessionBusyGuard>,
) {
    let mut messages = Vec::with_capacity(batch.len());
    for d in &batch {
        if let Ok(Some(m)) = state.store.get_message(&d.message_id) {
            messages.push(m);
        }
    }
    if messages.is_empty() {
        handle_batch_failure(&state, &peer, &batch, "messages missing from store").await;
        return;
    }

    let prompt_text = format_batched_prompt(&messages);
    let first_msg = &messages[0];
    let first_delivery = &batch[0];

    let result: Result<Option<String>> = match &peer.endpoint {
        PeerEndpoint::Remote { url, auth_ref: _ } => {
            let endpoint = format!("{}/api/v1/messages", url.trim_end_matches('/'));
            let req_body = json!({
                "from_peer": first_msg.from_peer,
                "from_session": first_msg.from_session,
                "room_id": first_msg.room_id,
                "targets": [{
                    "peer_id": peer.id,
                    "session_strategy": first_delivery.session_strategy,
                }],
                "content": prompt_text,
            });
            match state
                .http_client
                .post(&endpoint)
                .json(&req_body)
                .timeout(Duration::from_secs(10))
                .send()
                .await
            {
                Ok(r) if r.status().is_success() => Ok(first_delivery.target_session.clone()),
                Ok(r) => Err(FlockError::Internal(format!(
                    "remote peer HTTP {}",
                    r.status()
                ))),
                Err(e) => Err(FlockError::Internal(format!("remote peer failed: {e}"))),
            }
        }
        PeerEndpoint::Local => match peer.harness_kind {
            HarnessKind::Antigravity => {
                drop(cli_busy_guard);
                dispatch_antigravity(
                    &state,
                    &peer,
                    &session_key,
                    first_delivery,
                    &messages,
                    &prompt_text,
                )
                .await
            }
            kind if is_cli_harness(kind) => {
                // Live WS adapter takes precedence over headless CLI runner when connected
                if state.adapters.read().await.contains_key(&peer.id) {
                    drop(cli_busy_guard);
                    dispatch_ws_adapter(
                        &state,
                        &peer.id,
                        &session_key,
                        first_delivery,
                        first_msg,
                        &prompt_text,
                    )
                    .await
                } else {
                    dispatch_cli_runner(
                        &state,
                        &peer,
                        &session_key,
                        &batch,
                        first_msg,
                        &prompt_text,
                        cli_busy_guard,
                    )
                    .await
                }
            }
            _ => {
                drop(cli_busy_guard);
                dispatch_ws_adapter(
                    &state,
                    &peer.id,
                    &session_key,
                    first_delivery,
                    first_msg,
                    &prompt_text,
                )
                .await
            }
        },
    };

    match result {
        Ok(delivered_session) => {
            let now = now_unix_ms();
            for d in &batch {
                if let Ok(Some(updated)) = state.store.update_delivery(
                    &d.id,
                    DeliveryStatus::Delivered,
                    delivered_session.as_deref(),
                    None,
                    Some(None),
                    Some(None),
                    Some(Some(now)),
                ) {
                    state.broadcast_ui(WsUiEvent::DeliveryUpdated(updated));
                }
            }
            state.broadcast_peer_update(&peer.id).await;
        }
        Err(e) => {
            handle_batch_failure(&state, &peer, &batch, &e.to_string()).await;
            state.broadcast_peer_update(&peer.id).await;
        }
    }
}

async fn dispatch_ws_adapter(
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

async fn dispatch_antigravity(
    state: &Arc<HubState>,
    peer: &PeerProfile,
    session_key: &str,
    first_delivery: &DeliveryRecord,
    messages: &[ChatMessage],
    prompt_text: &str,
) -> Result<Option<String>> {
    if !is_new_session_key(session_key) {
        if state.agy_inbox.has_waiter(session_key).await {
            state
                .agy_inbox
                .push_messages(session_key, messages.to_vec())
                .await;
            state
                .agy_tailer
                .start_tail(
                    state.ui_tx.clone(),
                    session_key.to_string(),
                    messages[0].room_id.clone(),
                    messages[0].id.clone(),
                    false,
                )
                .await;
            return Ok(Some(session_key.to_string()));
        }

        // If nobody is listening on `wait-inbox` for `session_key` and strategy is Auto/New,
        // open a visible Antigravity conversation instead of silently dropping into an unlistened inbox.
        if matches!(
            first_delivery.session_strategy,
            SessionStrategy::Auto | SessionStrategy::New { .. }
        ) && peer.permissions.allow_new_session
        {
            if let Some(entry) = state.agy_registry.any_entry().await {
                let room_title = format!("Flock: {}", messages[0].room_id);
                let title = match &first_delivery.session_strategy {
                    SessionStrategy::New { title, .. } => title.as_deref().or(Some(room_title.as_str())),
                    _ => Some(room_title.as_str()),
                };
                let conv_id =
                    create_conversation(&state.http_client, &entry, title, prompt_text).await?;
                state
                    .agy_tailer
                    .start_tail(
                        state.ui_tx.clone(),
                        conv_id.clone(),
                        messages[0].room_id.clone(),
                        messages[0].id.clone(),
                        true,
                    )
                    .await;
                return Ok(Some(conv_id));
            }
        }

        tracing::warn!(
            session = %session_key,
            "dispatch_antigravity: no active wait-inbox listener; buffering into session inbox"
        );
        state
            .agy_inbox
            .push_messages(session_key, messages.to_vec())
            .await;
        state
            .agy_tailer
            .start_tail(
                state.ui_tx.clone(),
                session_key.to_string(),
                messages[0].room_id.clone(),
                messages[0].id.clone(),
                false,
            )
            .await;
        return Ok(Some(session_key.to_string()));
    }

    let entry = state.agy_registry.any_entry().await.ok_or_else(|| {
        FlockError::Internal(
            "no Antigravity language server registered in memory; run `flock agy register-env`"
                .to_string(),
        )
    })?;
    let title = match &first_delivery.session_strategy {
        SessionStrategy::New { title, .. } => title.as_deref(),
        _ => None,
    };
    let conv_id = create_conversation(&state.http_client, &entry, title, prompt_text).await?;
    state
        .agy_tailer
        .start_tail(
            state.ui_tx.clone(),
            conv_id.clone(),
            messages[0].room_id.clone(),
            messages[0].id.clone(),
            true,
        )
        .await;
    Ok(Some(conv_id))
}

async fn dispatch_cli_runner(
    state: &Arc<HubState>,
    peer: &PeerProfile,
    session_key: &str,
    batch: &[DeliveryRecord],
    first_msg: &ChatMessage,
    prompt_text: &str,
    mut cli_busy_guard: Option<CliSessionBusyGuard>,
) -> Result<Option<String>> {
    let first_delivery = &batch[0];
    let is_new = is_new_session_key(session_key);
    let mode = if is_new {
        let (title, explicit_cwd) = match &first_delivery.session_strategy {
            SessionStrategy::New { title, cwd } => (title.clone(), cwd.clone()),
            _ => (None, None),
        };
        let cwd = resolve_new_cli_cwd(
            state,
            explicit_cwd.as_deref(),
            &first_msg.from_peer,
            first_msg.from_session.as_deref(),
        )
        .await;
        CliInvocationMode::New { cwd, title }
    } else {
        let cwd = state.resolve_session_workspace(&peer.id, session_key).await;
        CliInvocationMode::Existing {
            session_id: session_key.to_string(),
            cwd,
        }
    };

    if cli_busy_guard.is_none() {
        let guard = state
            .cli_runner
            .try_acquire_session(&peer.id, session_key)
            .ok_or_else(|| {
                FlockError::Internal(format!(
                    "CLI session '{session_key}' on peer '{}' is already busy",
                    peer.id
                ))
            })?;
        cli_busy_guard = Some(guard);
    }

    let existing_session = if !is_new {
        state.store.get_session(&peer.id, session_key).ok().flatten()
    } else {
        None
    };

    if !is_new {
        let busy_session = SessionRef {
            peer_id: peer.id.clone(),
            session_id: session_key.to_string(),
            title: existing_session.as_ref().and_then(|s| s.title.clone()),
            workspace_path: existing_session
                .as_ref()
                .and_then(|s| s.workspace_path.clone())
                .or_else(|| mode.cwd().map(str::to_string)),
            run_state: RunState::Busy,
            updated_at: now_unix_secs(),
            summary: existing_session.as_ref().and_then(|s| s.summary.clone()),
        };
        let _ = state.store.upsert_session(&busy_session);
        state.broadcast_ui(WsUiEvent::SessionUpdated(busy_session));
        state.broadcast_peer_update(&peer.id).await;
    }

    let mut stream_session_id = if !is_new {
        session_key.to_string()
    } else {
        format!("pending-{}", first_delivery.id)
    };
    let ui_tx = state.ui_tx.clone();
    let stream_peer_id = peer.id.clone();
    let stream_room_id = first_msg.room_id.clone();
    let stream_msg_id = first_msg.id.clone();
    let dispatch_started_at = now_unix_ms();

    let discovered_guard: Arc<std::sync::Mutex<Option<CliSessionBusyGuard>>> =
        Arc::new(std::sync::Mutex::new(None));
    let discovered_sid: Arc<std::sync::Mutex<Option<String>>> =
        Arc::new(std::sync::Mutex::new(None));
    let batch_ids: Vec<String> = batch.iter().map(|d| d.id.clone()).collect();
    let state_cb = Arc::clone(state);
    let discovered_guard_cb = Arc::clone(&discovered_guard);
    let discovered_sid_cb = Arc::clone(&discovered_sid);
    let mode_cwd_cb = mode.cwd().map(str::to_string);
    let mode_title_cb = mode.title().map(str::to_string);

    let run_result = state
        .cli_runner
        .run_streaming(
            CliRunRequest {
                peer_id: peer.id.clone(),
                harness_kind: peer.harness_kind,
                mode: mode.clone(),
                prompt: prompt_text.to_string(),
                timeout: None,
            },
            move |ev| match ev {
                CliStreamEvent::SessionDiscovered(sid) => {
                    stream_session_id = sid.clone();
                    let is_first_discovery = discovered_sid_cb
                        .lock()
                        .map(|mut g| {
                            if g.as_deref() == Some(sid.as_str()) {
                                false
                            } else {
                                *g = Some(sid.clone());
                                true
                            }
                        })
                        .unwrap_or(false);
                    if is_new && is_first_discovery {
                        if let Some(guard) =
                            state_cb.cli_runner.try_acquire_session(&stream_peer_id, &sid)
                        {
                            if let Ok(mut g) = discovered_guard_cb.lock() {
                                *g = Some(guard);
                            }
                        }
                        for did in &batch_ids {
                            if let Ok(Some(updated)) = state_cb.store.update_delivery(
                                did,
                                DeliveryStatus::Dispatched,
                                Some(&sid),
                                None,
                                None,
                                None,
                                None,
                            ) {
                                let _ = ui_tx.send(WsUiEvent::DeliveryUpdated(updated));
                            }
                        }
                        let busy_session = SessionRef {
                            peer_id: stream_peer_id.clone(),
                            session_id: sid,
                            title: mode_title_cb.clone(),
                            workspace_path: mode_cwd_cb.clone(),
                            run_state: RunState::Busy,
                            updated_at: now_unix_secs(),
                            summary: None,
                        };
                        let _ = state_cb.store.upsert_session(&busy_session);
                        let _ = ui_tx.send(WsUiEvent::SessionUpdated(busy_session));
                    }
                }
                CliStreamEvent::Delta {
                    kind,
                    delta,
                    call_id,
                    tool_name,
                    tool_input,
                    tool_output,
                    is_error,
                } => {
                    let _ = ui_tx.send(WsUiEvent::StreamDelta(StreamDeltaPayload {
                        peer_id: stream_peer_id.clone(),
                        session_id: stream_session_id.clone(),
                        room_id: Some(stream_room_id.clone()),
                        message_id: Some(stream_msg_id.clone()),
                        kind,
                        delta,
                        call_id,
                        tool_name,
                        tool_input,
                        tool_output,
                        is_error,
                    }));
                }
            },
        )
        .await;

    // Release busy guards before marking session Idle and notifying queue.
    drop(cli_busy_guard);
    if let Ok(mut g) = discovered_guard.lock() {
        g.take();
    }

    let output = match run_result {
        Ok(out) => out,
        Err(err) => {
            if !is_new {
                let idle_session = SessionRef {
                    peer_id: peer.id.clone(),
                    session_id: session_key.to_string(),
                    title: existing_session.as_ref().and_then(|s| s.title.clone()),
                    workspace_path: existing_session
                        .as_ref()
                        .and_then(|s| s.workspace_path.clone())
                        .or_else(|| mode.cwd().map(str::to_string)),
                    run_state: RunState::Idle,
                    updated_at: now_unix_secs(),
                    summary: existing_session.as_ref().and_then(|s| s.summary.clone()),
                };
                let _ = state.store.upsert_session(&idle_session);
                state.broadcast_ui(WsUiEvent::SessionUpdated(idle_session));
                state.broadcast_peer_update(&peer.id).await;
            } else if let Some(sid) = discovered_sid.lock().ok().and_then(|g| g.clone()) {
                let idle_session = SessionRef {
                    peer_id: peer.id.clone(),
                    session_id: sid,
                    title: mode.title().map(str::to_string),
                    workspace_path: mode.cwd().map(str::to_string),
                    run_state: RunState::Idle,
                    updated_at: now_unix_secs(),
                    summary: None,
                };
                let _ = state.store.upsert_session(&idle_session);
                state.broadcast_ui(WsUiEvent::SessionUpdated(idle_session));
                state.broadcast_peer_update(&peer.id).await;
            }
            state.queue_notify.notify_one();
            return Err(err);
        }
    };

    let resolved_session_id = output
        .session_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .or_else(|| (!is_new).then(|| session_key.to_string()))
        .unwrap_or_else(|| format!("{}-{}", peer.id, Uuid::new_v4()));

    let reply_trimmed = output.reply_text.trim();
    let already_posted_to_room =
        should_skip_cli_stdout_reply(&state.store, &first_msg.room_id, &peer.id, dispatch_started_at);
    if !reply_trimmed.is_empty() && !already_posted_to_room {
        // Post CLI assistant reply directly to the room (no outbound deliveries created -> echo/loop safe).
        let reply_msg = ChatMessage {
            id: format!("msg-{}", Uuid::new_v4()),
            room_id: first_msg.room_id.clone(),
            from_peer: peer.id.clone(),
            from_session: Some(resolved_session_id.clone()),
            content: reply_trimmed.to_string(),
            reply_to: Some(first_msg.id.clone()),
            hop_count: first_msg.hop_count.saturating_add(1),
            attachments: Vec::new(),
            created_at: now_unix_ms(),
        };
        state.store.insert_message(&reply_msg)?;
        state.broadcast_ui(WsUiEvent::MessageCreated(reply_msg));
    }

    if !is_new && resolved_session_id != session_key {
        if let Ok(Some(mut old)) = state.store.get_session(&peer.id, session_key) {
            old.run_state = RunState::Idle;
            old.updated_at = now_unix_secs();
            let _ = state.store.upsert_session(&old);
            state.broadcast_ui(WsUiEvent::SessionUpdated(old));
        }
    }

    let idle_session = SessionRef {
        peer_id: peer.id.clone(),
        session_id: resolved_session_id.clone(),
        title: existing_session
            .as_ref()
            .and_then(|s| s.title.clone())
            .or_else(|| mode.title().map(str::to_string)),
        workspace_path: existing_session
            .as_ref()
            .and_then(|s| s.workspace_path.clone())
            .or_else(|| mode.cwd().map(str::to_string)),
        run_state: RunState::Idle,
        updated_at: now_unix_secs(),
        summary: summarize_cli_reply(reply_trimmed)
            .or_else(|| existing_session.as_ref().and_then(|s| s.summary.clone())),
    };
    state.store.upsert_session(&idle_session)?;
    let stored = state
        .store
        .get_session(&peer.id, &resolved_session_id)?
        .unwrap_or(idle_session);
    state.broadcast_ui(WsUiEvent::SessionUpdated(stored));
    state.broadcast_peer_update(&peer.id).await;
    state.queue_notify.notify_one();

    Ok(Some(resolved_session_id))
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
    let first_line = text
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())?;
    let mut summary: String = first_line.chars().take(120).collect();
    if first_line.chars().count() > 120 {
        summary.push_str("...");
    }
    Some(summary)
}

async fn handle_batch_failure(
    state: &Arc<HubState>,
    peer: &PeerProfile,
    batch: &[DeliveryRecord],
    err: &str,
) {
    let now_ms = now_unix_ms();
    let mut scheduled_retry = false;
    for d in batch {
        if d.attempts < peer.permissions.max_retries {
            let shift = d.attempts.saturating_sub(1).min(16);
            let backoff_ms = peer
                .permissions
                .retry_backoff_ms
                .saturating_mul(1u64 << shift)
                .min(60_000) as i64;
            let next_retry_at = now_ms + backoff_ms;
            if let Ok(Some(updated)) =
                state
                    .store
                    .schedule_delivery_retry(&d.id, d.attempts, err, next_retry_at)
            {
                state.broadcast_ui(WsUiEvent::DeliveryUpdated(updated));
                scheduled_retry = true;
            }
        } else if let Ok(Some(updated)) = state.store.update_delivery(
            &d.id,
            DeliveryStatus::Failed,
            None,
            None,
            Some(Some(err)),
            Some(None),
            None,
        ) {
            state.broadcast_ui(WsUiEvent::DeliveryUpdated(updated));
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

pub(crate) fn should_skip_cli_stdout_reply(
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

fn compute_autonomous_hop_count(
    is_human: bool,
    now_ms: i64,
    parent_msg: Option<&ChatMessage>,
    latest_room_msg: Option<&ChatMessage>,
) -> u32 {
    if is_human {
        return 0;
    }
    if let Some(latest) = latest_room_msg {
        if now_ms.saturating_sub(latest.created_at) >= HOP_ROOM_COOLDOWN_MS {
            return 1;
        }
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
    fn should_skip_cli_stdout_reply_only_when_peer_posted_during_turn() {
        let store = FlockStore::open_in_memory().unwrap();
        store.ensure_room(Some("room-1"), Some("Test Room")).unwrap();
        let started_at = 1_000_000i64;

        store
            .insert_message(&ChatMessage {
                id: "msg-old".to_string(),
                room_id: "room-1".to_string(),
                from_peer: "claude".to_string(),
                from_session: None,
                content: "earlier greeting".to_string(),
                reply_to: None,
                hop_count: 1,
                attachments: Vec::new(),
                created_at: started_at - 10,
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
            })
            .unwrap();
        assert!(!should_skip_cli_stdout_reply(
            &store,
            "room-1",
            "claude",
            started_at
        ));

        store
            .insert_message(&ChatMessage {
                id: "msg-sent".to_string(),
                room_id: "room-1".to_string(),
                from_peer: "claude".to_string(),
                from_session: Some("sess-1".to_string()),
                content: "sent via flock_send".to_string(),
                reply_to: None,
                hop_count: 2,
                attachments: Vec::new(),
                created_at: started_at,
            })
            .unwrap();
        assert!(should_skip_cli_stdout_reply(
            &store,
            "room-1",
            "claude",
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
        let stale_parent = make_msg("m-stale-p", "codex", 8, now - HOP_ROOM_COOLDOWN_MS - 1_000);
        assert_eq!(
            compute_autonomous_hop_count(false, now, Some(&stale_parent), Some(&stale_latest)),
            1
        );
    }
}
