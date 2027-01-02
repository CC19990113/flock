pub(crate) mod evidence;
mod loops;
pub(crate) mod remote_loop;

use crate::queue::{
    dispatch_runtime_adapter_with_timeout_or_busy, dispatch_ws_adapter, RuntimeDispatchResult,
};
use crate::state::{ActiveGoalDispatch, HubState};
use flock_core::{
    now_unix_ms, strip_windows_verbatim_prefix, ChatMessage, CreateGoalRequest, DeliveryRecord,
    DeliveryStatus, DispatchPreference, FlockError, Goal, GoalAttentionPayload, GoalCallbackMode,
    GoalControlRequest, GoalDeletedPayload, GoalDetail, GoalEvent, GoalStatus, GoalTask,
    GoalTaskReportRequest, GoalTaskStatus, HarnessKind, InboundMode, PeerEndpoint, PeerProfile,
    Result, Room, RoomDeletedPayload, RunState, SendMessageRequest, SessionStrategy, TargetRoute,
    WsAdapterTransport, WsUiEvent, DEFAULT_GOAL_LEASE_SECS,
};
use std::collections::{HashMap, HashSet, VecDeque};
use std::process::Stdio;
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::process::Command;
use uuid::Uuid;

/// Trusted caller identity derived strictly from the authenticated transport layer
/// (`AuthRole` + `x-flock-peer` / `?peer=`), never elevated by untrusted request body fields.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CallerIdentity {
    /// Authenticated human/admin caller (`admin.token` without a non-human peer override).
    Human,
    /// Authenticated peer caller (canonical peer ID).
    Peer(String),
    /// Authenticated inbound webhook, identified by the server-side registration.
    Webhook { sender: String, pinned_workspace: bool },
}

impl CallerIdentity {
    pub fn is_human(&self) -> bool {
        matches!(self, Self::Human)
    }

    pub fn peer_id(&self) -> Option<&str> {
        match self {
            Self::Human | Self::Webhook { .. } => None,
            Self::Peer(id) => Some(id.as_str()),
        }
    }

    pub fn as_str(&self) -> &str {
        match self {
            Self::Human => "human",
            Self::Peer(id) | Self::Webhook { sender: id, .. } => id.as_str(),
        }
    }
}

pub const GOAL_SYSTEM_PEER: &str = "flock-goal";
pub const MAX_TASKS_PER_GOAL: usize = 64;
pub const MAX_GOAL_NESTING_DEPTH: u32 = 3;
pub const MAX_CHILD_GOALS_PER_ROOT: usize = 16;
pub const MAX_TEXT_FIELD_BYTES: usize = 8192;
pub const MAX_VERIFY_OUTPUT_BYTES: usize = 4096;
pub const DEFAULT_VERIFY_TIMEOUT_SECS: u64 = 120;
pub const MAX_VERIFY_TIMEOUT_SECS: u64 = 600;
// Allow the initial abort and transport cancellation (5s each) to settle
// before one final shutdown attempt for a retained workspace lock.
const SHUTDOWN_GRACE_MS: i64 = 60_000;

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct VerifyOutcome {
    pub passed: bool,
    pub exit_code: Option<i32>,
    pub timed_out: bool,
    pub output_tail: String,
    pub stderr_tail: String,
}

fn truncate_utf8_head(raw: &str, max_bytes: usize) -> String {
    if raw.len() <= max_bytes {
        return raw.to_string();
    }
    let mut end = max_bytes.min(raw.len());
    while end > 0 && !raw.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}...(truncated)", &raw[..end])
}

fn truncate_utf8_tail(raw: &str, max_bytes: usize) -> String {
    if raw.len() <= max_bytes {
        return raw.to_string();
    }
    const PREFIX: &str = "...(truncated)\n";
    let prefix = if max_bytes >= PREFIX.len() { PREFIX } else { "" };
    let mut start = raw.len().saturating_sub(max_bytes - prefix.len());
    while start < raw.len() && !raw.is_char_boundary(start) {
        start += 1;
    }
    format!("{prefix}{}", &raw[start..])
}

fn fnv1a_32_hex(input: &str) -> String {
    let mut hash: u32 = 0x811c_9dc5;
    for b in input.as_bytes() {
        hash ^= u32::from(*b);
        hash = hash.wrapping_mul(0x0100_0193);
    }
    format!("{hash:08x}")
}

pub fn sanitize_lock_segment(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    let mut replaced = false;
    let cleaned: String = trimmed
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | '/') {
                c
            } else {
                replaced = true;
                '_'
            }
        })
        .collect();
    if replaced {
        // Append a deterministic hash suffix so distinct non-ASCII or punctuation keys
        // (e.g. `数据库` vs `构建锁`, `a:b` vs `a?b`) never collide into the same lock.
        format!("{cleaned}-{}", fnv1a_32_hex(trimmed))
    } else {
        cleaned
    }
}

pub fn normalize_lock_key(canonical_workspace: &str, raw: Option<&str>) -> String {
    match raw.map(str::trim).filter(|s| !s.is_empty()) {
        None => format!("workspace:{canonical_workspace}"),
        Some(custom) => {
            if let Some(rest) = custom
                .strip_prefix("global:")
                .or_else(|| custom.strip_prefix("GLOBAL:"))
            {
                let cleaned = sanitize_lock_segment(rest);
                if !cleaned.is_empty() {
                    return format!("global::{cleaned}");
                }
            }
            let cleaned = sanitize_lock_segment(custom);
            if cleaned.is_empty() {
                format!("workspace:{canonical_workspace}")
            } else {
                format!("workspace:{canonical_workspace}::{cleaned}")
            }
        }
    }
}

async fn resolve_peer_inbound_mode(state: &HubState, peer: &PeerProfile) -> InboundMode {
    state.peer_inbound_capabilities(peer).await.0
}

async fn insert_goal_room_message(
    state: &Arc<HubState>,
    goal: &Goal,
    content: String,
) -> Result<ChatMessage> {
    let msg = state.store.insert_goal_message(goal, goal_message(goal, content))?;
    notify_goal_message(state, &msg).await?;
    Ok(msg)
}

fn goal_message(goal: &Goal, content: String) -> ChatMessage {
    ChatMessage {
        id: format!("msg-{}", Uuid::new_v4()),
        room_id: goal.room_id.clone(),
        from_peer: GOAL_SYSTEM_PEER.to_string(),
        from_session: None,
        content,
        reply_to: None,
        hop_count: 0,
        attachments: Vec::new(),
        created_at: now_unix_ms(),
        token_usage: None,
    }
}

async fn notify_goal_message(state: &HubState, msg: &ChatMessage) -> Result<()> {
    let channel = state.store.message_channel_id(&msg.room_id, &msg.id)?
        .ok_or_else(|| FlockError::Storage("missing Goal message channel".into()))?;
    state.broadcast_message_created(msg.clone());
    state.hub_inbox.notify_channel(&msg.room_id, &channel).await;
    Ok(())
}

async fn report_stop(state: &Arc<HubState>, detail: &GoalDetail, pending: bool) -> Result<()> {
    let receipt = if pending { "Worker exit unconfirmed. Workspace lock retained." }
        else { "No unconfirmed worker remains." };
    let message = format!("[flock-goal:cancelled] {} ({}). {receipt}", detail.goal.title, detail.goal.id);
    let msg = goal_message(&detail.goal, message);
    if let Some(saved) = state.store.insert_goal_cancel_notice(&detail.goal, msg)? {
        notify_goal_message(state, &saved).await?;
        state.broadcast_ui(WsUiEvent::GoalUpdated(detail.clone()));
    }
    Ok(())
}

/// The stop transaction already fenced the DAG. Do external shutdown outside
/// the Store and delivery guards, retaining every unconfirmed workspace lock.
pub(crate) async fn finish_request_stop(
    state: &Arc<HubState>, request_id: &str,
) -> Result<Option<serde_json::Value>> {
    let Some(message) = state.store.get_message(request_id)? else { return Ok(None) };
    let Some(detail) = state.store.get_goal_for_request(&message.room_id, request_id)? else {
        return Ok(None);
    };
    let goal = &detail.goal;
    let mut pending = Vec::new();
    if goal.status == GoalStatus::Cancelled {
        let mut ids = state.store.list_descendant_goal_ids(&goal.id)?;
        ids.push(goal.id.clone());
        for id in ids {
            let Some(stopped) = state.store.get_goal_detail(&id)? else { continue };
            for task in &stopped.tasks {
                if task.status != GoalTaskStatus::Cancelled {
                    continue;
                }
                // Manual approval can run a verifier after NeedsReview released
                // the worker lock. Wait for this task and attempt's verifier
                // even when there is no worker session left to cancel.
                state.hub_inbox.goal_operations.stop(task).await;
                if state.store.cancelled_worker_unconfirmed(&task.id)?
                    || (state.store.find_held_lock_by_task(&task.id)?.is_some()
                        && !stop_and_release_task(state, task, None).await?) {
                    pending.push(task.id.clone());
                }
            }
        }
        if let Some(fresh) = state.store.get_goal_detail(&goal.id)? {
            report_stop(state, &fresh, !pending.is_empty()).await?;
        }
    }
    Ok(Some(serde_json::json!({
        "goal_id": goal.id,
        "status": goal.status,
        "stop_status": if !pending.is_empty() { "unconfirmed" }
            else if goal.status == GoalStatus::Cancelled { "stopped" } else { "already_terminal" },
        "unconfirmed_tasks": pending,
    })))
}

pub async fn validate_and_create_goal(
    state: &Arc<HubState>,
    caller: &CallerIdentity,
    req: CreateGoalRequest,
) -> Result<GoalDetail> {
    create_goal(state, caller, req, None, None).await
}

/// Bind a trusted room request ID without overloading any CreateGoalRequest fields.
pub async fn create_room_goal_for_request(
    state: &Arc<HubState>,
    caller: &CallerIdentity,
    room_id: &str,
    request_id: &str,
    req: CreateGoalRequest,
) -> Result<GoalDetail> {
    if !caller.is_human() {
        return Err(FlockError::PermissionDenied("room DAGs require human initiation".into()));
    }
    validate_room_goal(&req)?;
    let request_id = request_id.trim();
    let channel = crate::queue::ChannelPlan::resolve(state, Some(room_id), Some(request_id), None, None).await?;
    if !channel.is_main() {
        for task in &req.tasks {
            let peer = task.assignee_peer.trim();
            if !channel.includes_member(state, peer)?
                || !state.store.resolve_peer(peer)?.is_some_and(|p| matches!(p.endpoint, PeerEndpoint::Local))
            {
                return Err(FlockError::InvalidRequest(
                    "a subchannel Goal requires local assignees in that channel".into(),
                ));
            }
        }
    }
    create_goal(state, caller, req, Some(room_id), Some(request_id)).await
}

#[derive(serde::Deserialize)]
pub struct CreateRoomGoalRequest {
    #[serde(default)]
    request_id: Option<String>,
    #[serde(flatten)]
    pub(crate) goal: CreateGoalRequest,
}

pub(crate) async fn create_room_goal(
    state: &Arc<HubState>,
    room_id: &str,
    body: CreateRoomGoalRequest,
) -> Result<GoalDetail> {
    let req = body.goal;
    if let Some(id) = body.request_id {
        return create_room_goal_for_request(state, &CallerIdentity::Human, room_id, &id, req).await;
    }
    validate_room_goal(&req)?;
    create_goal(state, &CallerIdentity::Human, req, Some(room_id), None).await
}

fn validate_room_goal(req: &CreateGoalRequest) -> Result<()> {
    if req.from_peer.as_deref().is_some_and(|p| p != "human")
        || req.from_session.is_some() || req.tasks.iter().any(|t| t.loop_config.is_some())
    {
        return Err(FlockError::InvalidRequest("room DAGs require human initiation and non-loop tasks".into()));
    }
    Ok(())
}

async fn create_goal(
    state: &Arc<HubState>,
    caller: &CallerIdentity,
    req: CreateGoalRequest,
    existing_room: Option<&str>,
    request_id: Option<&str>,
) -> Result<GoalDetail> {
    let fingerprint = if request_id.is_some() {
        Some(blake3::hash(&serde_json::to_vec(&req)?).to_hex().to_string())
    } else {
        None
    };
    let title = req.title.trim().to_string();
    if title.is_empty() {
        return Err(FlockError::InvalidRequest(
            "goal title cannot be empty".to_string(),
        ));
    }
    let description = req.description.trim().to_string();
    if description.is_empty() {
        return Err(FlockError::InvalidRequest(
            "goal description cannot be empty".to_string(),
        ));
    }
    let raw_ws = strip_windows_verbatim_prefix(req.workspace_path.trim());
    if raw_ws.is_empty() {
        return Err(FlockError::InvalidRequest(
            "workspace_path cannot be empty".to_string(),
        ));
    }

    if req.tasks.is_empty() {
        return Err(FlockError::InvalidRequest(
            "goal must contain at least one task".to_string(),
        ));
    }
    if req.tasks.len() > MAX_TASKS_PER_GOAL {
        return Err(FlockError::InvalidRequest(format!(
            "goal cannot exceed {MAX_TASKS_PER_GOAL} tasks (got {})",
            req.tasks.len()
        )));
    }

    // Pass 1 prelude: inspect assignees first so all-remote Goals can specify a remote-OS workspace_path
    let mut assignee_profiles: Vec<PeerProfile> = Vec::with_capacity(req.tasks.len());
    let mut has_local_task_without_override = false;
    for t in &req.tasks {
        let key = t.key.trim();
        let assignee = state
            .store
            .resolve_peer(t.assignee_peer.trim())?
            .ok_or_else(|| {
                FlockError::NotFound(format!(
                    "unknown assignee_peer '{}' on task '{key}'",
                    t.assignee_peer
                ))
            })?;
        if !matches!(assignee.endpoint, PeerEndpoint::Remote { .. }) {
            let has_task_ws = t
                .workspace_path
                .as_deref()
                .map(str::trim)
                .is_some_and(|s| !s.is_empty());
            if !has_task_ws {
                has_local_task_without_override = true;
            }
        }
        assignee_profiles.push(assignee);
    }

    let canonical_workspace = match std::fs::canonicalize(&raw_ws) {
        Ok(p) => {
            if !p.is_dir() {
                return Err(FlockError::InvalidRequest(format!(
                    "workspace_path '{raw_ws}' is not a directory"
                )));
            }
            strip_windows_verbatim_prefix(&p.to_string_lossy())
        }
        Err(e) => {
            if has_local_task_without_override {
                return Err(FlockError::InvalidRequest(format!(
                    "invalid workspace_path '{raw_ws}': {e}"
                )));
            }
            raw_ws.clone()
        }
    };

    let body_from_peer = req
        .from_peer
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());

    let (is_human, origin_peer) = match caller {
        CallerIdentity::Human => {
            if let Some(fp) = body_from_peer {
                if fp.eq_ignore_ascii_case("human") {
                    (true, "human".to_string())
                } else {
                    let resolved = state
                        .store
                        .resolve_peer(fp)?
                        .map(|p| p.id)
                        .ok_or_else(|| FlockError::NotFound(format!("unknown origin peer '{fp}'")))?;
                    (false, resolved)
                }
            } else {
                (true, "human".to_string())
            }
        }
        CallerIdentity::Webhook { sender, .. } => (false, sender.clone()),
        CallerIdentity::Peer(pid) => {
            if body_from_peer.is_some_and(|fp| fp.eq_ignore_ascii_case("human")) {
                return Err(FlockError::PermissionDenied(
                    "peer credentials cannot spoof human identity in from_peer".to_string(),
                ));
            }
            let resolved = state
                .store
                .resolve_peer(pid)?
                .map(|p| p.id)
                .ok_or_else(|| FlockError::NotFound(format!("unknown origin peer '{pid}'")))?;
            (false, resolved)
        }
    };

    let requested_cb = req.callback_mode.unwrap_or(GoalCallbackMode::Notify);
    let effective_cb = if is_human || matches!(caller, CallerIdentity::Webhook { .. }) {
        GoalCallbackMode::Notify
    } else if let Some(origin_profile) = state.store.resolve_peer(&origin_peer)? {
        let mode = resolve_peer_inbound_mode(state, &origin_profile).await;
        match mode {
            InboundMode::PushGui => requested_cb,
            InboundMode::PushCli | InboundMode::PullInbox => GoalCallbackMode::Notify,
        }
    } else {
        GoalCallbackMode::Notify
    };

    // Pass 1: validate keys, assignees & optional per-invocation model overrides
    let mut keys_seen = HashSet::new();
    let mut key_to_idx = HashMap::new();
    let mut resolved_assignees = Vec::with_capacity(req.tasks.len());
    let mut resolved_models = Vec::with_capacity(req.tasks.len());
    for (idx, t) in req.tasks.iter().enumerate() {
        let key = t.key.trim();
        if key.is_empty() {
            return Err(FlockError::InvalidRequest(
                "task key cannot be empty".to_string(),
            ));
        }
        if !keys_seen.insert(key.to_string()) {
            return Err(FlockError::InvalidRequest(format!(
                "duplicate task key '{key}'"
            )));
        }
        if t.instruction.trim().is_empty() {
            return Err(FlockError::InvalidRequest(format!(
                "task '{key}' instruction cannot be empty"
            )));
        }
        let assignee = &assignee_profiles[idx];
        if !assignee.permissions.can_be_called {
            return Err(FlockError::PermissionDenied(format!(
                "assignee_peer '{}' has can_be_called=false",
                assignee.id
            )));
        }
        let model = flock_core::validate_model_override(t.model.as_deref())?;
        if model.is_some() && matches!(assignee.endpoint, PeerEndpoint::Local) {
            if !assignee.harness_kind.supports_cli_model_override() {
                return Err(FlockError::InvalidRequest(format!(
                    "task '{key}' assignee '{}' ({}) does not support per-invocation model override; supported harnesses: chatgpt, claude, pi, kimi, qoder, codebuddy_cn, grok, antigravity (CLI mode)",
                    assignee.id, assignee.harness_kind
                )));
            }
            if assignee.harness_kind == flock_core::HarnessKind::Antigravity
                && assignee.permissions.dispatch_preference == DispatchPreference::AppOnly
            {
                return Err(FlockError::InvalidRequest(format!(
                    "task '{key}' assignee antigravity is in app_only mode which does not support per-invocation model override; switch dispatch_preference to app_first or cli_only"
                )));
            }
        }
        key_to_idx.insert(key.to_string(), idx);
        resolved_assignees.push(assignee.id.clone());
        resolved_models.push(model);
    }

    // Pass 2: validate blocked_by references, deduplicate, and run Kahn cycle detection
    let n = req.tasks.len();
    let mut indegree = vec![0usize; n];
    let mut adj = vec![Vec::<usize>::new(); n];
    let mut normalized_deps: Vec<Vec<String>> = Vec::with_capacity(n);

    for (idx, t) in req.tasks.iter().enumerate() {
        let key = t.key.trim();
        let mut seen_dep = HashSet::new();
        let mut deps = Vec::new();
        for dep_raw in &t.blocked_by {
            let dep = dep_raw.trim();
            if dep.is_empty() {
                return Err(FlockError::InvalidRequest(format!(
                    "task '{key}' has an empty blocked_by key"
                )));
            }
            if dep == key {
                return Err(FlockError::InvalidRequest(format!(
                    "task '{key}' cannot block on itself"
                )));
            }
            let Some(&dep_idx) = key_to_idx.get(dep) else {
                return Err(FlockError::InvalidRequest(format!(
                    "task '{key}' references unknown blocked_by key '{dep}'"
                )));
            };
            if seen_dep.insert(dep.to_string()) {
                deps.push(dep.to_string());
                adj[dep_idx].push(idx);
                indegree[idx] += 1;
            }
        }
        normalized_deps.push(deps);
    }

    let mut queue: VecDeque<usize> = indegree
        .iter()
        .enumerate()
        .filter_map(|(i, &deg)| (deg == 0).then_some(i))
        .collect();
    let mut visited = 0usize;
    while let Some(u) = queue.pop_front() {
        visited += 1;
        for &v in &adj[u] {
            indegree[v] -= 1;
            if indegree[v] == 0 {
                queue.push_back(v);
            }
        }
    }
    if visited != n {
        return Err(FlockError::InvalidRequest(
            "goal task dependency graph contains a cycle".to_string(),
        ));
    }

    let mut resolved_parent_task_id = req
        .parent_task_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let mut resolved_parent_goal_id = req
        .parent_goal_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);

    if let Some(ref ptid) = resolved_parent_task_id {
        let parent_task = state
            .store
            .get_goal_task(local_task_id(ptid))?
            .filter(|task| task.id == *ptid || current_local_handle(state, task, ptid))
            .ok_or_else(|| FlockError::NotFound(format!("unknown parent_task_id '{ptid}'")))?;
        if let Some(ref pgid) = resolved_parent_goal_id {
            if pgid != &parent_task.goal_id {
                return Err(FlockError::InvalidRequest(format!(
                    "parent_task_id '{ptid}' belongs to goal '{}', not '{pgid}'",
                    parent_task.goal_id
                )));
            }
        } else {
            resolved_parent_goal_id = Some(parent_task.goal_id.clone());
        }
        resolved_parent_task_id = Some(parent_task.id);
    }

    let parent_goal_detail = if let Some(ref pgid) = resolved_parent_goal_id {
        let parent = state
            .store
            .get_goal_detail(pgid)?
            .ok_or_else(|| FlockError::NotFound(format!("unknown parent_goal_id '{pgid}'")))?;
        if parent.goal.status.is_terminal() {
            return Err(FlockError::InvalidRequest(format!(
                "cannot attach child goal to terminal parent goal '{pgid}' (status={})",
                parent.goal.status
            )));
        }
        Some(parent)
    } else {
        resolved_parent_task_id = None;
        None
    };

    let (depth, root_goal_id, inherited_lease_secs) = if let Some(ref parent) = parent_goal_detail {
        let next_depth = parent.goal.depth.saturating_add(1);
        if next_depth > MAX_GOAL_NESTING_DEPTH {
            return Err(FlockError::InvalidRequest(format!(
                "goal nesting depth {next_depth} exceeds maximum allowed depth {MAX_GOAL_NESTING_DEPTH}"
            )));
        }
        let root_id = parent
            .goal
            .root_goal_id
            .clone()
            .unwrap_or_else(|| parent.goal.id.clone());
        let existing_children = state.store.count_goals_under_root(&root_id)?;
        if existing_children >= MAX_CHILD_GOALS_PER_ROOT {
            return Err(FlockError::InvalidRequest(format!(
                "root goal '{root_id}' already has {existing_children} child goals (max {MAX_CHILD_GOALS_PER_ROOT})"
            )));
        }
        (next_depth, Some(root_id), Some(parent.goal.lease_timeout_secs))
    } else {
        (0, None, None)
    };

    let parent_held_lock = if let Some(ref ptid) = resolved_parent_task_id {
        state.store.find_held_lock_by_task(ptid)?
    } else {
        None
    };

    let has_verify_cmd = req
        .tasks
        .iter()
        .any(|t| t.verify_cmd.as_deref().is_some_and(|c| !c.trim().is_empty()));
    let has_loop = req.tasks.iter().any(|t| t.loop_config.as_ref().is_some_and(|cfg| cfg.enabled));
    let unpinned_workspace = matches!(caller, CallerIdentity::Webhook { pinned_workspace: false, .. });
    let initial_status = if !is_human && (has_verify_cmd || has_loop || unpinned_workspace) {
        GoalStatus::PendingApproval
    } else {
        GoalStatus::Active
    };

    let now = now_unix_ms();
    let goal_id = format!("goal-{}", Uuid::new_v4());
    let room_id = existing_room.map(str::to_owned).unwrap_or_else(|| format!("room-{}", Uuid::new_v4()));
    let lease_timeout_secs = req
        .lease_timeout_secs
        .or(inherited_lease_secs)
        .unwrap_or(DEFAULT_GOAL_LEASE_SECS)
        .clamp(60, 86_400);

    let room = Room {
        id: room_id.clone(),
        title: format!("[Goal] {title}"),
        archived: false,
        created_at: now,
        updated_at: now,
        goal_id: Some(goal_id.clone()),
        summary: None,
        summary_rev: 0,
        authority_hub_id: None,
        authority_epoch: 0,
        cloud_opt_in_peers: Vec::new(),
        members: Vec::new(),
        default_cwd: None,
        worktree_id: None,
        peer_sessions: std::collections::HashMap::new(),
        peer_models: std::collections::HashMap::new(),
    };

    let goal = Goal {
        id: goal_id.clone(),
        title: truncate_utf8_head(&title, 256),
        description: truncate_utf8_head(&description, MAX_TEXT_FIELD_BYTES),
        acceptance: req
            .acceptance
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|s| truncate_utf8_head(s, MAX_TEXT_FIELD_BYTES)),
        workspace_path: raw_ws,
        canonical_workspace: canonical_workspace.clone(),
        origin_peer: origin_peer.clone(),
        origin_session: req
            .from_session
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string),
        room_id: room_id.clone(),
        status: initial_status,
        callback_mode: effective_cb,
        lease_timeout_secs,
        parent_goal_id: resolved_parent_goal_id.clone(),
        parent_task_id: resolved_parent_task_id.clone(),
        root_goal_id,
        depth,
        created_at: now,
        updated_at: now,
    };

    let mut tasks = Vec::with_capacity(n);
    for (idx, t) in req.tasks.into_iter().enumerate() {
        let verify_cmd = t
            .verify_cmd
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|s| truncate_utf8_head(s, 2048));
        let task_key = t.key.trim().to_string();
        let raw_task_ws = t
            .workspace_path
            .as_deref()
            .map(|s| strip_windows_verbatim_prefix(s.trim()))
            .filter(|s| !s.is_empty());
        let assignee_profile = &assignee_profiles[idx];
        let (task_workspace_path, lock_scope) = match &assignee_profile.endpoint {
            PeerEndpoint::Remote {
                remote_hub_id,
                url,
                ..
            } => {
                let hub_scope = remote_hub_id.as_deref().unwrap_or(url.as_str());
                let lock_scope = {
                    let eff_ws = raw_task_ws.as_deref().unwrap_or(&canonical_workspace);
                    format!("remote:{hub_scope}:{eff_ws}")
                };
                (raw_task_ws, lock_scope)
            }
            PeerEndpoint::Local | PeerEndpoint::CloudPull { .. } => {
                if let Some(ref tws) = raw_task_ws {
                    let canon = std::fs::canonicalize(tws).map_err(|e| {
                        FlockError::InvalidRequest(format!(
                            "invalid task workspace_path '{tws}' on task '{task_key}': {e}"
                        ))
                    })?;
                    if !canon.is_dir() {
                        return Err(FlockError::InvalidRequest(format!(
                            "task workspace_path '{tws}' on task '{task_key}' is not a directory"
                        )));
                    }
                    let canon_str = strip_windows_verbatim_prefix(&canon.to_string_lossy());
                    (Some(canon_str.clone()), canon_str)
                } else {
                    (None, canonical_workspace.clone())
                }
            }
        };
        let normalized_lock = if t.loop_config.as_ref().is_some_and(|c| c.enabled)
            && let Some(projection) = &t.projection
        {
            // All rounds write the origin tree. Serialize with ordinary writers there.
            remote_loop::check_projection(state, &canonical_workspace, assignee_profile, projection)?;
            normalize_lock_key(&canonical_workspace, None)
        } else {
            normalize_lock_key(&lock_scope, t.lock_key.as_deref())
        };
        if let (Some(held), Some(ptid)) = (parent_held_lock.as_deref(), resolved_parent_task_id.as_deref())
            && normalized_lock == held
        {
            return Err(FlockError::InvalidRequest(format!(
                "deadlock prevented: child task '{task_key}' requires lock '{normalized_lock}', which is already held by running parent task '{ptid}'; pass a distinct lock_key (e.g. 'sub-{task_key}') on child tasks"
            )));
        }
        let task_title = {
            let trimmed = t.title.trim();
            if trimmed.is_empty() {
                task_key.as_str()
            } else {
                trimmed
            }
        };
        let loop_state = loops::prepare(state, &goal, &t, assignee_profile, resolved_models[idx].as_deref())?;
        let first_slot = loop_state.as_ref().and_then(|s| s.slot());
        let first_peer = first_slot.map(|s| s.peer.clone()).unwrap_or_else(|| resolved_assignees[idx].clone());
        let first_model = first_slot.and_then(|s| s.model.clone()).or_else(|| resolved_models[idx].clone());
        tasks.push(GoalTask {
            loop_state,
            id: format!("gtask-{}", Uuid::new_v4()),
            goal_id: goal_id.clone(),
            key: task_key.clone(),
            title: truncate_utf8_head(task_title, 256),
            instruction: truncate_utf8_head(t.instruction.trim(), MAX_TEXT_FIELD_BYTES),
            assignee_peer: first_peer,
            blocked_by: normalized_deps[idx].clone(),
            workspace_path: task_workspace_path,
            projection: t.projection.clone(),
            lock_key: Some(normalized_lock),
            blocked_by_lock_holder: None,
            verify_cmd,
            model: first_model,
            status: GoalTaskStatus::Pending,
            completion_source: None,
            approved_by: None,
            summary: None,
            question: None,
            pending_answer: None,
            verify_output: None,
            worker_session_id: None,
            dispatch_message_id: None,
            delivery_id: None,
            attempt: 0,
            retry_count: 0,
            started_at: None,
            lease_expires_at: None,
            created_at: now,
            updated_at: now,
        });
    }

    let initial_event = GoalEvent {
        id: format!("gevt-{}", Uuid::new_v4()),
        goal_id: goal_id.clone(),
        task_id: None,
        kind: "created".to_string(),
        detail: format!(
            "Created by '{}' with {} tasks (status={})",
            origin_peer,
            tasks.len(),
            initial_status
        ),
        created_at: now,
    };

    // Ordinary tasks keep their original route. Loop rotations select their own slot.
    let remote_tasks: Vec<_> = tasks.iter().zip(&assignee_profiles)
        .filter(|(t, p)| t.loop_state.is_none() && matches!(p.endpoint, PeerEndpoint::Remote { .. }))
        .map(|(t, _)| t.id.as_str())
        .collect();
    let detail = state.store.create_goal_with_request(
        existing_room.is_none().then_some(&room), &goal, &tasks, &initial_event, request_id, &remote_tasks, fingerprint.as_deref(),
    )?;
    if detail.goal.id != goal.id {
        // A replay must not repeat the creation announcement or wake workers.
        return Ok(detail);
    }
    if existing_room.is_some() {
        if let Ok(Some(updated)) = state.store.get_room(&room_id) {
            state.broadcast_ui(WsUiEvent::RoomUpdated(updated));
        }
    } else {
        state.broadcast_ui(WsUiEvent::RoomUpdated(room));
    }
    let _ = insert_goal_room_message(
        state,
        &detail.goal,
        format!(
            "[flock-goal] Goal \"{}\" created by @{} ({} tasks, status={}).",
            detail.goal.title,
            detail.goal.origin_peer,
            detail.tasks.len(),
            detail.goal.status
        ),
    ).await;
    state.broadcast_ui(WsUiEvent::GoalUpdated(detail.clone()));

    if let Some(ref parent) = parent_goal_detail {
        let _ = insert_goal_room_message(
            state,
            &parent.goal,
            format!(
                "[flock-goal:child:created] Child goal \"{}\" ({}) created by @{} ({} tasks, status={}, room={}).",
                detail.goal.title,
                detail.goal.id,
                detail.goal.origin_peer,
                detail.tasks.len(),
                detail.goal.status,
                detail.goal.room_id
            ),
        ).await;
    }

    if detail.goal.status == GoalStatus::PendingApproval {
        let cmds: Vec<String> = detail
            .tasks
            .iter()
            .filter_map(|t| {
                if let Some(run) = &t.loop_state {
                    let rotation: Vec<_> = run.config.rotation.iter().map(|slot|
                        format!("{} ({}, {})", slot.peer, slot.role, slot.model.as_deref().unwrap_or("default"))
                    ).collect();
                    Some(format!("• [{}] max_rounds={} max_duration_secs={} rotation={} verify_cmd={}",
                        t.key, run.config.max_rounds, run.config.max_duration_secs,
                        if rotation.is_empty() { t.assignee_peer.clone() } else { rotation.join(" → ") },
                        t.verify_cmd.as_deref().unwrap_or("(none)")))
                } else {
                    t.verify_cmd.as_ref().map(|c| format!("• [{}] `{}`", t.key, c))
                }
            })
            .collect();
        let msg = format!(
            "Goal requires user approval before running in {}:\n{}",
            detail.goal.canonical_workspace,
            cmds.join("\n")
        );
        emit_goal_attention(state, &detail, None, "pending_approval", &msg).await;
    } else {
        state.goal_notify.notify_one();
    }

    Ok(detail)
}

pub fn spawn_goal_worker(state: Arc<HubState>) {
    tokio::spawn(async move {
        loop {
            if state.is_sleeping() {
                state.sleep_wake_notify.notified().await;
                continue;
            }
            if let Err(error) = loops::sweep(&state).await {
                tracing::error!("loop watchdog failed: {error}");
            }
            if let Err(error) = recover_stopped_task_locks(&state, now_unix_ms()).await {
                tracing::error!("failed to recover stopped goal task locks: {error}");
            }
            if let Ok(expired) = state.store.expire_stale_leases_mark_only(now_unix_ms()) {
                if !expired.is_empty() {
                    let expired_tasks: Vec<GoalTask> = expired.iter()
                        .filter(|(_, task)| task.loop_state.is_none())
                        .map(|(_, task)| task.clone()).collect();
                    if let Err(error) = stop_and_release(&state, &expired_tasks).await {
                        tracing::error!("failed to release expired task locks: {error}");
                    }
                }
                for (detail, task) in expired {
                    emit_goal_attention(
                        &state,
                        &detail,
                        Some(&task),
                        "needs_review",
                        &format!(
                            "Task [{}] \"{}\" lease expired without flock_goal(report); awaiting review.",
                            task.key, task.title
                        ),
                    )
                    .await;
                }
            }

            if !state.store.is_paused().unwrap_or(false) {
                match state.store.claim_next_ready_tasks(now_unix_ms(), 4) {
                    Ok(claimed) => {
                        for (goal, task, upstream) in claimed {
                            if let Ok(Some(detail)) = state.store.get_goal_detail(&goal.id) {
                                state.broadcast_ui(WsUiEvent::GoalUpdated(detail));
                            }
                            spawn_tracked_task_dispatch(Arc::clone(&state), goal, task, upstream);
                        }
                    }
                    Err(e) => {
                        tracing::warn!("goal worker claim_next_ready_tasks failed: {e}");
                    }
                }
            }

            let wait_dur = if state.store.has_active_goals_or_tasks().unwrap_or(false) {
                Duration::from_secs(5)
            } else {
                Duration::from_secs(60)
            };

            tokio::select! {
                _ = state.goal_notify.notified() => {},
                _ = state.sleep_wake_notify.notified() => {},
                _ = tokio::time::sleep(wait_dur) => {},
            }
        }
    });
}

fn format_task_dispatch_prompt(
    goal: &Goal,
    task: &GoalTask,
    dispatch_id: &str,
    upstream: &[GoalTask],
) -> String {
    let effective_ws = task
        .workspace_path
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(&goal.workspace_path);
    let mut header = format!(
        "[Flock Goal Task]\ngoal_id: {}\ntask_id: {}\ntask_key: {}\ntitle: {}\nworkspace: `{}`",
        goal.id, dispatch_id, task.key, task.title, effective_ws
    );
    if let Some(ref pgid) = goal.parent_goal_id {
        header.push_str(&format!("\nparent_goal_id: {pgid}"));
    }
    if let Some(ref ptid) = goal.parent_task_id {
        header.push_str(&format!("\nparent_task_id: {ptid}"));
    }
    if let Some(ref sid) = task.worker_session_id.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        header.push_str(&format!("\nworker_session_id: {sid}"));
    }
    let mut out = format!("{header}\n\n## Goal\n{}", goal.description);
    if let Some(ref acc) = goal.acceptance {
        out.push_str(&format!("\n\n## Acceptance Criteria\n{acc}"));
    }
    if !upstream.is_empty() {
        out.push_str("\n\n## Completed Upstream Dependencies");
        for dep in upstream {
            let sum = dep
                .summary
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or("(no summary recorded)");
            out.push_str(&format!("\n- [{}] {}: {}", dep.key, dep.title, sum));
        }
    }
    if let Some(ref ans) = task.pending_answer {
        out.push_str(&format!("\n\n## Answer to Your Previous Question\n{ans}"));
    }
    out.push_str(&format!("\n\n## Your Task Instruction\n{}", task.instruction));
    if let Some(run) = &task.loop_state {
        loops::append_prompt(&mut out, task, run, dispatch_id);
        out.push_str("\nAfter reporting, make no further edits or tool calls. End this turn immediately.");
    }
    out.push_str(&format!(
        "\n\n## Mandatory Reporting Protocol\nFor attempt #{attempt}, use the task_id below. If you know your current session ID, include it as from_session when reporting.\nWhen finished (or if blocked), call `flock_goal` with ONE of these valid calls:\n\
- Completed:\n  `flock_goal(operation=\"report\", task_id=\"{tid}\", status=\"done\", summary=\"Concise summary of changes\")`\n\
- Blocked needing user/origin clarification:\n  `flock_goal(operation=\"report\", task_id=\"{tid}\", status=\"needs_input\", question=\"Specific question\")`\n\
- Failed:\n  `flock_goal(operation=\"report\", task_id=\"{tid}\", status=\"failed\", summary=\"Failure reason\")`\n\
- Long-running task (> {}s)? Extend lease anytime with:\n  `flock_goal(operation=\"control\", goal_id=\"{gid}\", action=\"renew_lease\", task_id=\"{tid}\")`",
        goal.lease_timeout_secs,
        attempt = task.attempt,
        tid = dispatch_id,
        gid = goal.id,
    ));
    out
}

struct InflightTaskGuard {
    state: Arc<HubState>,
    task_id: String,
    attempt: Option<u32>,
    runtime_pending: bool,
    tx: tokio::sync::watch::Sender<bool>,
    rx: tokio::sync::watch::Receiver<bool>,
}

impl InflightTaskGuard {
    fn finish(mut self) {
        self.attempt = None;
    }

    fn interrupted(&self, attempt: u32) -> Result<Option<GoalDetail>> {
        if self.runtime_pending
            && let Some(task) = self.state.store.get_goal_task(&self.task_id)?
            && task.attempt == attempt && task.loop_state.is_some()
        {
            // A lost connection or unwinding adapter may still have submitted work.
            return self.state.store.interrupt_loop(
                &task, "shutdown_unconfirmed",
                "Dispatch interrupted. Workspace lock held pending exit confirmation.", now_unix_ms(),
            );
        }
        let reason = "Dispatch interrupted before handoff. Inspect the workspace before retrying.";
        self.state.store.transition_attempt_and_release_lock(
            &self.task_id, Some(attempt), &[GoalTaskStatus::Running], GoalTaskStatus::NeedsReview,
            Some(reason.into()), None, None, false, "dispatch_interrupted", reason, now_unix_ms(),
        ).map(|transition| transition.map(|(detail, _, _)| detail))
    }
}

impl Drop for InflightTaskGuard {
    fn drop(&mut self) {
        // Unwinding or aborting before handoff must not strand a claim.
        // Pauses, cancellations and newer attempts own their own cleanup.
        if let Some(attempt) = self.attempt {
            match self.interrupted(attempt) {
                Ok(Some(detail)) => {
                    self.state.broadcast_ui(WsUiEvent::GoalUpdated(detail));
                    self.state.goal_notify.notify_one();
                }
                Ok(None) => {}
                Err(error) => {
                    tracing::error!(task_id = %self.task_id, %error, "dispatch cleanup failed")
                }
            }
        }
        if let Ok(mut map) = self.state.active_goal_dispatches.lock()
            && let Some(existing) = map.get(&self.task_id)
            && existing.done_rx.same_channel(&self.rx)
        {
            map.remove(&self.task_id);
        }
        // A closed channel without a completion signal means abort raced an
        // adapter call whose delivery outcome is still unknown.
        if !self.runtime_pending {
            let _ = self.tx.send(true);
        }
    }
}

fn spawn_tracked_task_dispatch(
    state: Arc<HubState>,
    goal: Goal,
    task: GoalTask,
    upstream: Vec<GoalTask>,
) {
    let task_id = task.id.clone();
    let mut map = state
        .active_goal_dispatches
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    // Claims can be paused and reclaimed before their dispatch is registered.
    // Never replace (and then abort) the newer attempt's handle.
    if !matches!(state.store.get_goal_task(&task_id), Ok(Some(ref current))
        if current.attempt == task.attempt && current.status == GoalTaskStatus::Running)
    {
        return;
    }
    let prev = map
        .get(&task_id)
        .map(|d| (d.abort_handle.clone(), d.done_rx.clone()));
    let (done_tx, done_rx) = tokio::sync::watch::channel(false);
    let st_for_task = Arc::clone(&state);
    let guard = InflightTaskGuard {
        state: Arc::clone(&state),
        task_id: task_id.clone(),
        attempt: Some(task.attempt),
        runtime_pending: false,
        tx: done_tx,
        rx: done_rx.clone(),
    };
    let join_handle = tokio::spawn(async move {
        dispatch_claimed_task(st_for_task, goal, task, upstream, guard, prev).await;
    });
    map.insert(
        task_id,
        ActiveGoalDispatch {
            abort_handle: join_handle.abort_handle(),
            done_rx,
        },
    );
}

async fn dispatch_claimed_task(
    state: Arc<HubState>,
    goal: Goal,
    task: GoalTask,
    upstream: Vec<GoalTask>,
    mut inflight_guard: InflightTaskGuard,
    prev: Option<(tokio::task::AbortHandle, tokio::sync::watch::Receiver<bool>)>,
) {
    if let Some((prev_abort, mut prev_done_rx)) = prev {
        prev_abort.abort();
        let _ = tokio::time::timeout(
            Duration::from_secs(5),
            prev_done_rx.wait_for(|done| *done),
        )
        .await;
    }

    let task = match state.store.get_goal_task(&task.id) {
        Ok(Some(fresh)) if fresh.attempt == task.attempt && fresh.status == GoalTaskStatus::Running => {
            fresh
        }
        Ok(Some(_)) | Ok(None) => {
            drop(inflight_guard);
            return;
        }
        Err(_) => task,
    };

    match loops::preflight(&state, &goal, &task).await {
        Ok(true) => {}
        Ok(false) => return inflight_guard.finish(),
        Err(error) => {
            tracing::error!(%error, "loop preflight failed");
            return;
        }
    }
    let Some(peer) = resolve_task_peer(&state, &task).ok().flatten() else {
        let _ = fail_dispatched_task(&state, &task, "Assignee unavailable or changed, delivery unconfirmed").await;
        inflight_guard.finish();
        return;
    };

    // A remote New submission returns no session ID. Give its existing
    // opaque task ID an attempt scope so its first callback can bind safely.
    // Answers continue the same inbound task and federation link.
    let remote = matches!(peer.endpoint, PeerEndpoint::Remote { .. });
    let is_answer_resume = remote
        && task.pending_answer.is_some()
        && state
            .store
            .get_federation_goal_link(remote_task_id(&task))
            .ok()
            .flatten()
            .is_some();
    let dispatch_id = if is_answer_resume {
        remote_task_id(&task).to_owned()
    } else if remote && task.loop_state.is_some() {
        format!("{}-attempt-{}-loop", task.id, task.attempt)
    } else if task.attempt > 1 && (remote || task.loop_state.is_some()
        || state.store.is_request_goal(&goal.id).unwrap_or(true))
    {
        format!("{}-attempt-{}", task.id, task.attempt)
    } else {
        task.id.clone()
    };
    let prompt_text = format_task_dispatch_prompt(&goal, &task, &dispatch_id, &upstream);
    let msg = match insert_goal_room_message(
        &state,
        &goal,
        format!(
            "[flock-goal] Dispatching task [{}] \"{}\" → @{} (attempt #{}):\n\n{}",
            task.key, task.title, peer.id, task.attempt, prompt_text
        ),
    ).await {
        Ok(m) => m,
        Err(e) => {
            let _ = fail_dispatched_task(&state, &task, &format!("failed to insert room message: {e}")).await;
            inflight_guard.finish();
            return;
        }
    };

    // An answer may reuse the asking worker. A room's last session can
    // belong to an earlier attempt or a different task on the same peer.
    let answer_sid = (task.pending_answer.is_some()
        || task.loop_state.as_ref().is_some_and(|r| !r.config.fresh_session && r.completed_rounds > 0))
        .then(|| concrete(task.worker_session_id.as_deref()))
        .flatten()
        .map(str::to_owned);

    let strategy = match answer_sid {
        Some(sid) => SessionStrategy::Existing { session_id: sid, fallback_to_new: false },
        None => {
            let short_gid: String = goal
                .id
                .strip_prefix("goal-")
                .unwrap_or(&goal.id)
                .chars()
                .take(8)
                .collect();
            let effective_ws = task
                .workspace_path
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or(&goal.workspace_path);
            SessionStrategy::New {
                title: Some(format!("[Goal #{short_gid}/{}] {}", task.key, task.title)),
                cwd: Some(effective_ws.to_string()),
            }
        }
    };

    let session_key = match &strategy {
        SessionStrategy::Existing { session_id, .. } => session_id.clone(),
        _ => format!("__new__:{}:{}:a{}", goal.room_id, task.id, task.attempt),
    };

    let now = now_unix_ms();
    let ephemeral_delivery = DeliveryRecord {
        id: if remote && dispatch_id != task.id {
            // Persist the remote handle across restarts and answer resumes.
            dispatch_id.clone()
        } else {
            format!("gdel-{}", Uuid::new_v4())
        },
        message_id: msg.id.clone(),
        room_id: goal.room_id.clone(),
        from_peer: GOAL_SYSTEM_PEER.to_string(),
        target_peer: peer.id.clone(),
        target_session: match &strategy {
            SessionStrategy::Existing { session_id, .. } => Some(session_id.clone()),
            _ => None,
        },
        session_strategy: strategy,
        status: DeliveryStatus::Dispatched,
        attempts: 1,
        last_error: None,
        debounce_until: None,
        created_at: now,
        updated_at: now,
        delivered_at: None,
        next_retry_at: None,
        lease_until: None,
        wait_reason: None,
        remote_delivery_id: None,
        remote_status: None,
        remote_wait_reason: None,
        model: task.model.clone(),
    };

    // A delivery ID is the shutdown path's evidence that submission may
    // have happened. Do not set it while waiting for an idle adapter.
    let bind_for_submission = || {
        matches!(
            state.store.record_attempt_binding(
                &task.id,
                Some(task.attempt),
                ephemeral_delivery.target_session.as_deref(),
                Some(&msg.id),
                Some(&ephemeral_delivery.id),
            ),
            Ok(Some(t)) if t.status == GoalTaskStatus::Running
        )
    };

    let dispatch_res: Result<(Option<String>, String)> = match &peer.endpoint {
        PeerEndpoint::Remote { .. } => {
            let effective_ws = task
                .workspace_path
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or(&goal.workspace_path);
            if !bind_for_submission() {
                return;
            }
            inflight_guard.runtime_pending = task.loop_state.is_some();
            if is_answer_resume {
                let ans = task.pending_answer.as_deref().unwrap_or("");
                state
                    .federation
                    .answer_remote_goal_task(
                        &state,
                        &peer,
                        &dispatch_id,
                        ans,
                        task.worker_session_id.as_deref(),
                        task.loop_state.as_ref().and(task.model.clone()),
                    )
                    .await
                    .map(|()| (ephemeral_delivery.target_session.clone(), "remote".to_string()))
            } else {
                state
                    .federation
                    .dispatch_goal_task_to_remote(
                        &state,
                        &peer,
                        &goal.id,
                        &goal.room_id,
                        &dispatch_id,
                        &task.key,
                        &task.title,
                        effective_ws,
                        &prompt_text,
                        goal.lease_timeout_secs,
                        task.loop_state.as_ref().and(task.model.clone()),
                        if task.loop_state.is_some() && task.projection.is_some() {
                            None
                        } else {
                            task.verify_cmd.clone()
                        },
                        task.projection.clone(),
                    )
                    .await
                    .map(|()| (ephemeral_delivery.target_session.clone(), "remote".to_string()))
            }
        }
        PeerEndpoint::Local | PeerEndpoint::CloudPull { .. } => {
            if let Some(adapter) = state.runtime_adapter(peer.harness_kind) {
                let is_doomed_dispatch = !adapter.is_online(&peer).await
                    || (peer.harness_kind == HarnessKind::DshDesktop
                        && peer.permissions.dispatch_preference == DispatchPreference::CliOnly);
                let skip_idle_wait = is_doomed_dispatch
                    || (peer.harness_kind == HarnessKind::Antigravity
                        && peer.permissions.dispatch_preference != DispatchPreference::CliOnly);
                if !skip_idle_wait {
                    // During a slow CLI exit the dispatch handle can be gone
                    // before the session receipt arrives. The room's latest
                    // session is an idle hint only, never an answer binding.
                    let exiting_session = if task.pending_answer.is_some()
                        && ephemeral_delivery.target_session.is_none()
                    {
                        state.latest_active_room_peer_session(&goal.room_id, &peer.id)
                    } else {
                        None
                    };
                    let idle_key = exiting_session.as_deref().unwrap_or(&session_key);
                    let idle_deadline = Instant::now() + Duration::from_secs(30);
                    loop {
                        let still_valid = state
                            .store
                            .get_goal_task(&task.id)
                            .ok()
                            .flatten()
                            .is_some_and(|t| {
                                t.attempt == task.attempt && t.status == GoalTaskStatus::Running
                            });
                        if !still_valid {
                            drop(inflight_guard);
                            return;
                        }
                        if adapter
                            .is_session_idle(&peer, idle_key)
                            .await
                            .unwrap_or(true)
                        {
                            break;
                        }
                        let remaining = idle_deadline.saturating_duration_since(Instant::now());
                        if remaining.is_zero() {
                            break;
                        }
                        let step = remaining.min(Duration::from_millis(250));
                        tokio::select! {
                            _ = state.queue_notify.notified() => {}
                            _ = tokio::time::sleep(step) => {}
                        }
                    }
                }

                const LOCAL_BUSY_RETRY_ATTEMPTS: usize = 5;
                let mut res = Err(FlockError::Internal("unreachable".to_string()));
                for attempt in 0..LOCAL_BUSY_RETRY_ATTEMPTS {
                    let still_valid = state
                        .store
                        .get_goal_task(&task.id)
                        .ok()
                        .flatten()
                        .is_some_and(|t| {
                            t.attempt == task.attempt && t.status == GoalTaskStatus::Running
                        });
                    if !still_valid {
                        drop(inflight_guard);
                        return;
                    }
                    // The idle wait can outlast a short budget or a stop file can appear.
                    if task.loop_state.is_some() {
                        match loops::preflight(&state, &goal, &task).await {
                            Ok(true) => {}
                            Ok(false) => return inflight_guard.finish(),
                            Err(error) => {
                                tracing::error!(%error, "loop preflight failed after idle wait");
                                return;
                            }
                        }
                    }
                    // The runtime may defer without submitting anything. Only
                    // persist its delivery ID after it returns Delivered.
                    inflight_guard.runtime_pending = true;
                    let outcome = dispatch_runtime_adapter_with_timeout_or_busy(
                        &state,
                        &adapter,
                        &peer,
                        &session_key,
                        &ephemeral_delivery,
                        std::slice::from_ref(&msg),
                        Some(goal.lease_timeout_secs),
                    )
                    .await;
                    inflight_guard.runtime_pending = task.loop_state.is_some() && outcome.is_err();
                    match outcome {
                        Ok(RuntimeDispatchResult::Delivered {
                            session_id,
                            channel,
                        }) => {
                            res = Ok((session_id, channel));
                            break;
                        }
                        Ok(RuntimeDispatchResult::DeferredBusy(reason)) => {
                            if attempt + 1 >= LOCAL_BUSY_RETRY_ATTEMPTS {
                                res = Err(FlockError::Internal(reason));
                                break;
                            }
                            tokio::select! {
                                _ = state.queue_notify.notified() => {}
                                _ = tokio::time::sleep(Duration::from_millis(250)) => {}
                            }
                        }
                        Err(e) => {
                            res = Err(e);
                            break;
                        }
                    }
                }
                res
            } else if state.ws_bus.is_connected(&peer.id).await {
                if !bind_for_submission() {
                    return;
                }
                inflight_guard.runtime_pending = task.loop_state.is_some();
                dispatch_ws_adapter(
                    &state,
                    &peer.id,
                    &session_key,
                    &ephemeral_delivery,
                    &msg,
                    &prompt_text,
                )
                .await
                .map(|sid| (sid, "ws".to_string()))
            } else {
                Err(FlockError::Internal(format!(
                    "peer '{}' has no active runtime adapter or WebSocket channel",
                    peer.id
                )))
            }
        }
    };

    match dispatch_res {
        Ok((delivered_session, channel)) => {
            inflight_guard.runtime_pending = false;
            let latest_task = state.store.record_attempt_binding(
                &task.id,
                Some(task.attempt),
                concrete(delivered_session.as_deref()),
                Some(&msg.id),
                Some(&ephemeral_delivery.id),
            );
            if matches!(latest_task, Ok(None))
                && let Err(error) = state.store.record_stopped_attempt_delivery(
                    &task.id,
                    task.attempt,
                    concrete(delivered_session.as_deref()),
                    &ephemeral_delivery.id,
                )
            {
                tracing::error!(task_id = %task.id, %error, "failed to save late delivery");
            }
            inflight_guard.finish();
            if let Ok(Some(detail)) = state.store.get_goal_detail(&goal.id) {
                state.broadcast_ui(WsUiEvent::GoalUpdated(detail));
            }
            let observed = match latest_task {
                Ok(Some(current)) if current.status == GoalTaskStatus::Running => Some(current),
                // The watchdog can mark a loop while the synchronous CLI is still exiting.
                Ok(None) if task.loop_state.is_some() => Some(task.clone()),
                _ => None,
            };
            if channel == "cli"
                // Synchronous CLI process exited; check if worker forgot to call flock_goal(report)
                && let Some(latest_task) = observed
            {
                let trailing = state
                    .store
                    .goal_dispatch_output(&latest_task)
                    .ok()
                    .flatten()
                    .unwrap_or_default();
                finish_task_attempt(&state, &latest_task, &trailing).await;
            }
        }
        Err(e) => {
            if inflight_guard.runtime_pending {
                // Let the guard fence this attempt just as it would on an adapter panic.
                return;
            }
            if let Ok(Some(latest_task)) = state.store.get_goal_task(&task.id)
                && latest_task.attempt == task.attempt
                && latest_task.status == GoalTaskStatus::Running
            {
                let reason = if remote {
                    format!("Remote dispatch failed, delivery unconfirmed: {e}")
                } else {
                    e.to_string()
                };
                let _ = fail_dispatched_task(&state, &task, &reason).await;
            }
            inflight_guard.finish();
        }
    }
}

async fn fail_dispatched_task(state: &Arc<HubState>, task: &GoalTask, err_msg: &str) -> Result<()> {
    let _permit = state.hub_inbox.goal_operations.enter(&task.id).await;
    fail_dispatched_task_locked(state, task, err_msg).await
}

// Caller holds the task operation permit through the transition.
async fn fail_dispatched_task_locked(state: &Arc<HubState>, task: &GoalTask, err_msg: &str) -> Result<()> {
    let summary = truncate_utf8_head(err_msg, MAX_TEXT_FIELD_BYTES);
    if let Some((detail, task, _)) = state.store.transition_attempt_and_release_lock(
        &task.id,
        Some(task.attempt),
        &[GoalTaskStatus::Running],
        GoalTaskStatus::Failed,
        Some(summary.clone()),
        None,
        None,
        false,
        "failed",
        &format!("Dispatch failed: {summary}"),
        now_unix_ms(),
    )? {
        emit_goal_attention(
            state,
            &detail,
            Some(&task),
            "failed",
            &format!("Task [{}] \"{}\" failed: {summary}", task.key, task.title),
        )
        .await;
    }
    Ok(())
}

// A task ID survives pause/resume and retries. A concrete session from an
// earlier attempt must not overwrite an already bound replacement.
fn concrete(id: Option<&str>) -> Option<&str> {
    id.map(str::trim)
        .filter(|s| !s.is_empty() && !flock_core::is_new_session_key(s))
}

fn conflicting_worker_session(task: &GoalTask, incoming: Option<&str>) -> bool {
    // A synchronous CLI can report before dispatch returns its session ID.
    matches!(
        (concrete(task.worker_session_id.as_deref()), concrete(incoming)),
        (Some(bound), Some(reported)) if bound != reported
    )
}

pub(crate) fn local_task_id(remote_id: &str) -> &str {
    remote_id
        .split_once("-attempt-")
        .map_or(remote_id, |(id, _)| id)
}

fn current_local_handle(state: &HubState, task: &GoalTask, handle: &str) -> bool {
    if task.attempt > 1 && (task.loop_state.is_some()
        || state.store.is_request_goal(&task.goal_id).unwrap_or(true))
    {
        handle == format!("{}-attempt-{}", task.id, task.attempt)
    } else {
        handle == task.id
    }
}

fn resolve_task_peer(state: &HubState, task: &GoalTask) -> Result<Option<PeerProfile>> {
    let Some(peer) = state.store.resolve_peer(&task.assignee_peer)? else {
        return Ok(None);
    };
    if peer.id != task.assignee_peer
        || (task.loop_state.is_none() && !matches!(peer.endpoint, PeerEndpoint::Remote { .. })
            && state.store.goal_task_was_remote(&task.id)?)
    {
        return Ok(None);
    }
    Ok(Some(peer))
}

// A bare ID is still valid for a local CLI that reports before its receipt arrives.
// At the origin a remote replacement must return through the attempt-scoped path.
fn requires_remote_callback(state: &HubState, task: &GoalTask) -> Result<bool> {
    if task.attempt <= 1 && task.loop_state.is_none() {
        return Ok(state.store.is_request_goal(&task.goal_id)? && state.store.goal_task_was_remote(&task.id)?);
    }
    Ok(remote_task_id(task) != task.id
        || resolve_task_peer(state, task)?
            .is_none_or(|peer| matches!(peer.endpoint, PeerEndpoint::Remote { .. })))
}

fn remote_task_id(task: &GoalTask) -> &str {
    task.delivery_id
        .as_deref()
        .filter(|id| local_task_id(id) == task.id)
        .unwrap_or(&task.id)
}

fn current_remote_attempt(task: &GoalTask, remote_id: &str) -> bool {
    // An answer increments the local attempt but continues the existing
    // remote task, including when that task was itself created by a retry.
    if task.loop_state.is_some() {
        return task.delivery_id.as_deref() == Some(remote_id)
            && (remote_id == format!("{}-attempt-{}-loop", task.id, task.attempt)
                || (task.pending_answer.is_some() && remote_id.ends_with("-loop")));
    }
    remote_id == remote_task_id(task)
        && (task.attempt == 1
            || task.pending_answer.is_some()
            || remote_id == format!("{}-attempt-{}", task.id, task.attempt))
}

fn accepts_remote_session(task: &GoalTask, remote_id: &str, session: Option<&str>) -> bool {
    current_remote_attempt(task, remote_id) && !conflicting_worker_session(task, session)
}

/// Workers opt in with a JSON summary containing version, summary and findings.
/// Ordinary summaries (including unrelated JSON) retain their text semantics.
fn report_summary(raw: Option<&str>) -> Result<(Option<String>, Option<Vec<serde_json::Value>>)> {
    let Some(text) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok((None, None));
    };
    if text.starts_with('{')
        && let Ok(mut value) = serde_json::from_str::<serde_json::Value>(text)
        && value.get("version").is_some() && value.get("findings").is_some()
    {
        let invalid = || FlockError::InvalidRequest(
            "expected a bounded v1 report with a text summary and an array of findings".into(),
        );
        if text.len() > MAX_TEXT_FIELD_BYTES || value["version"].as_u64() != Some(1) {
            return Err(invalid());
        }
        let serde_json::Value::Array(items) = value["findings"].take() else {
            return Err(invalid());
        };
        if items.iter().any(|item| item.as_object().is_none_or(|obj| obj.is_empty())) {
            return Err(invalid());
        }
        let summary = value["summary"].as_str().ok_or_else(invalid)?.trim();
        return Ok(((!summary.is_empty()).then(|| summary.to_owned()), Some(items)));
    }
    Ok((Some(truncate_utf8_head(text, MAX_TEXT_FIELD_BYTES)), None))
}

pub async fn handle_task_report(
    state: &Arc<HubState>,
    caller: &CallerIdentity,
    task_id: &str,
    req: GoalTaskReportRequest,
) -> Result<GoalDetail> {
    let task_id = task_id.trim();
    if task_id.is_empty() {
        return Err(FlockError::InvalidRequest("task_id cannot be empty".to_string()));
    }
    let Some(task) = state.store.get_goal_task(local_task_id(task_id))? else {
        if let Some(inbound) = state.store.get_federation_inbound_task(task_id)? {
            let settling = remote_loop::is_loop(&inbound.task_id)
                && matches!(req.status, GoalTaskStatus::Done | GoalTaskStatus::Continue);
            let status_reported = if settling { GoalTaskStatus::Running } else { req.status };
            let summary_reported = req.summary.clone();
            let sid_reported = req.session_id.clone();
            crate::federation::forward_inbound_goal_report(state, caller, &inbound, req).await?;
            let now = now_unix_ms();
            return Ok(GoalDetail {
                goal: Goal {
                    id: inbound.origin_goal_id.clone(),
                    title: format!("Remote Goal {}", inbound.origin_goal_id),
                    description: String::new(),
                    acceptance: None,
                    workspace_path: inbound.workspace_path.clone().unwrap_or_default(),
                    canonical_workspace: inbound.workspace_path.clone().unwrap_or_default(),
                    origin_peer: inbound.origin_node_id.clone(),
                    origin_session: None,
                    room_id: inbound.local_room_id.clone(),
                    status: GoalStatus::Active,
                    callback_mode: GoalCallbackMode::Notify,
                    lease_timeout_secs: DEFAULT_GOAL_LEASE_SECS,
                    parent_goal_id: None,
                    parent_task_id: None,
                    root_goal_id: None,
                    depth: 0,
                    created_at: inbound.created_at,
                    updated_at: now,
                },
                tasks: vec![GoalTask {
                    loop_state: None,
                    id: inbound.task_id,
                    goal_id: inbound.origin_goal_id,
                    key: "remote".to_string(),
                    title: "Remote Task".to_string(),
                    instruction: String::new(),
                    assignee_peer: inbound.remote_peer_id,
                    blocked_by: Vec::new(),
                    workspace_path: inbound.workspace_path,
                    projection: None,
                    lock_key: None,
                    blocked_by_lock_holder: None,
                    verify_cmd: inbound.verify_cmd,
                    model: None,
                    status: status_reported,
                    completion_source: (!settling).then(|| "remote_reported".to_string()),
                    approved_by: None,
                    summary: summary_reported,
                    question: None,
                    pending_answer: None,
                    verify_output: None,
                    worker_session_id: sid_reported.or(inbound.worker_session_id),
                    dispatch_message_id: None,
                    delivery_id: None,
                    attempt: 1,
                    retry_count: 0,
                    started_at: Some(inbound.created_at),
                    lease_expires_at: None,
                    created_at: inbound.created_at,
                    updated_at: now,
                }],
                recent_events: Vec::new(),
            });
        }
        return Err(FlockError::NotFound(format!("unknown goal task '{task_id}'")));
    };
    if requires_remote_callback(state, &task)? {
        return Err(FlockError::InvalidRequest("this task requires a remote worker callback".into()));
    }
    if !current_local_handle(state, &task, task_id) {
        return Err(FlockError::InvalidRequest("stale attempt, use the task_id in the dispatch".into()));
    }
    let task_id = task.id.as_str();
    let _permit = state.hub_inbox.goal_operations.enter(task_id).await;
    let task = state
        .store
        .get_goal_task(task_id)?
        .filter(|fresh| fresh.attempt == task.attempt)
        .ok_or_else(|| FlockError::InvalidRequest("task attempt changed during report".into()))?;
    let Some(goal_detail) = state.store.get_goal_detail(&task.goal_id)? else {
        return Err(FlockError::NotFound(format!("unknown goal '{}'", task.goal_id)));
    };

    if !caller.is_human() {
        let canonical_caller = match caller.peer_id() {
            Some(pid) => state
                .store
                .resolve_peer(pid)?
                .map(|p| p.id)
                .unwrap_or_else(|| pid.to_string()),
            None => String::new(),
        };
        if canonical_caller != task.assignee_peer {
            return Err(FlockError::PermissionDenied(format!(
                "peer '{canonical_caller}' cannot report task '{}' assigned to '{}'",
                task.key, task.assignee_peer
            )));
        }
    }

    if !matches!(
        req.status,
        GoalTaskStatus::Done | GoalTaskStatus::NeedsInput | GoalTaskStatus::Failed | GoalTaskStatus::Continue
    ) {
        return Err(FlockError::InvalidRequest(
            "report status must be 'done', 'continue', 'needs_input', or 'failed'".to_string(),
        ));
    }

    if (req.status == GoalTaskStatus::Continue || req.handoff.is_some()) && task.loop_state.is_none() {
        return Err(FlockError::InvalidRequest("continue and handoff require an enabled loop".into()));
    }
    if conflicting_worker_session(&task, req.session_id.as_deref()) {
        return Err(FlockError::InvalidRequest(
            "report session does not match the current task attempt".into(),
        ));
    }
    if task.status == GoalTaskStatus::Cancelled || goal_detail.goal.status == GoalStatus::Cancelled {
        return Err(FlockError::InvalidRequest(format!(
            "task '{}' is cancelled and no longer accepts reports",
            task.key
        )));
    }

    // Idempotent return if already transitioned to the same status (or already Done)
    if task.status == req.status || task.status == GoalTaskStatus::Done {
        return Ok(goal_detail);
    }
    // Recover gracefully if an interactive worker (e.g. DSH) had a premature turn-end fallback
    // (`needs_review` with no failed `verify_output`) and then submitted its real `flock_goal(report)`.
    let recoverable_fallback_review =
        task.status == GoalTaskStatus::NeedsReview
            && task.verify_output.is_none()
            && state.store.is_turn_end_review(task_id)?;
    if task.status != GoalTaskStatus::Running && !recoverable_fallback_review {
        return Err(FlockError::InvalidRequest(format!(
            "task '{}' is '{}' (expected 'running')",
            task.key, task.status
        )));
    }
    if let Some(run) = &task.loop_state {
        if task.status != GoalTaskStatus::Running {
            return Err(FlockError::InvalidRequest("loop is no longer running".into()));
        }
        return loops::accept_report(state, &task, run, req);
    }
    let allowed_from = &[task.status];

    let (summary_opt, findings) = report_summary(req.summary.as_deref())?;
    let question_opt = req
        .question
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| truncate_utf8_head(s, MAX_TEXT_FIELD_BYTES));

    let question = question_opt
        .or_else(|| summary_opt.clone())
        .unwrap_or_default();
    if req.status == GoalTaskStatus::NeedsInput && question.is_empty() {
        return Err(FlockError::InvalidRequest(
            "question cannot be empty when reporting needs_input".to_string(),
        ));
    }
    // A room can contain several tasks for this peer. Leave the binding
    // untouched on a sessionless report until the dispatch receipt arrives.
    if let Some(sid) = concrete(req.session_id.as_deref())
        && state
            .store
            .record_attempt_binding(&task.id, Some(task.attempt), Some(sid), None, None)?
            .is_none()
    {
        return Err(FlockError::InvalidRequest(
            "task attempt is no longer current".into(),
        ));
    }

    match req.status {
        GoalTaskStatus::NeedsInput => {
            let q = question;
            if let Some((detail, updated_task, _)) = state.store.transition_attempt_with_findings(
                &task.id,
                Some(task.attempt),
                allowed_from,
                GoalTaskStatus::NeedsInput,
                summary_opt,
                Some(q.clone()),
                None,
                true,
                "needs_input",
                &format!("Worker '{}' asked: {}", task.assignee_peer, truncate_utf8_head(&q, 240)),
                now_unix_ms(),
                findings.as_deref(),
            )? {
                emit_goal_attention(
                    state,
                    &detail,
                    Some(&updated_task),
                    "needs_input",
                    &format!("Task [{}] \"{}\" needs input: {q}", updated_task.key, updated_task.title),
                )
                .await;
                state.goal_notify.notify_one();
                return Ok(detail);
            }
        }
        GoalTaskStatus::Failed => {
            let err_summary = summary_opt.unwrap_or_else(|| "Reported failed without summary".to_string());
            if let Some((detail, updated_task, _)) = state.store.transition_attempt_with_findings(
                &task.id,
                Some(task.attempt),
                allowed_from,
                GoalTaskStatus::Failed,
                Some(err_summary.clone()),
                None,
                None,
                true,
                "failed",
                &format!("Worker '{}' reported failed", task.assignee_peer),
                now_unix_ms(),
                findings.as_deref(),
            )? {
                emit_goal_attention(
                    state,
                    &detail,
                    Some(&updated_task),
                    "failed",
                    &format!("Task [{}] \"{}\" failed: {err_summary}", updated_task.key, updated_task.title),
                )
                .await;
                return Ok(detail);
            }
        }
        GoalTaskStatus::Done => {
            if let Some(ref cmd) = task.verify_cmd {
                let verify_ws = task
                    .workspace_path
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .unwrap_or(&goal_detail.goal.canonical_workspace);
                let Some(verify) = run_verify_cmd_with_lease_renewal(
                    state,
                    &task,
                    verify_ws,
                    cmd,
                    DEFAULT_VERIFY_TIMEOUT_SECS,
                )
                .await
                else {
                    return Err(FlockError::InvalidRequest(
                        "verification interrupted".into(),
                    ));
                };
                let verify_note = format!(
                    "verify_cmd `{}` => passed={} exit={:?} timed_out={}\n{}",
                    cmd, verify.passed, verify.exit_code, verify.timed_out, verify.output_tail
                );
                let verify_tail = truncate_utf8_tail(&verify_note, MAX_VERIFY_OUTPUT_BYTES);
                if verify.passed {
                    if let Some((detail, updated_task, _)) = state.store.transition_attempt_with_findings(
                        &task.id,
                        Some(task.attempt),
                        allowed_from,
                        GoalTaskStatus::Done,
                        summary_opt,
                        None,
                        Some(verify_tail),
                        true,
                        "verified",
                        &format!("Task [{}] reported done and passed verify_cmd", task.key),
                        now_unix_ms(),
                        findings.as_deref(),
                    )? {
                        after_task_done(state, &detail, &updated_task).await;
                        return Ok(detail);
                    }
                } else if let Some((detail, updated_task, _)) = state.store.transition_attempt_with_findings(
                    &task.id,
                    Some(task.attempt),
                    allowed_from,
                    GoalTaskStatus::NeedsReview,
                    summary_opt,
                    None,
                    Some(verify_tail.clone()),
                    true,
                    "needs_review",
                    &format!("Task [{}] failed verify_cmd; moved to needs_review", task.key),
                    now_unix_ms(),
                    findings.as_deref(),
                )? {
                    emit_goal_attention(
                        state,
                        &detail,
                        Some(&updated_task),
                        "needs_review",
                        &format!(
                            "Task [{}] \"{}\" verify_cmd failed:\n{}",
                            updated_task.key, updated_task.title, verify_tail
                        ),
                    )
                    .await;
                    return Ok(detail);
                }
            } else if let Some((detail, updated_task, _)) = state.store.transition_attempt_with_findings(
                &task.id,
                Some(task.attempt),
                allowed_from,
                GoalTaskStatus::Done,
                summary_opt,
                None,
                None,
                true,
                "reported",
                &format!("Task [{}] reported done by '{}'", task.key, task.assignee_peer),
                now_unix_ms(),
                findings.as_deref(),
            )? {
                after_task_done(state, &detail, &updated_task).await;
                return Ok(detail);
            }
        }
        _ => {}
    }

    let fresh = state
        .store
        .get_goal_detail(&task.goal_id)?
        .ok_or_else(|| FlockError::NotFound(format!("goal '{}' disappeared", task.goal_id)))?;
    if fresh
        .tasks
        .iter()
        .any(|t| t.id == task.id && t.attempt == task.attempt && t.status == req.status)
    {
        Ok(fresh)
    } else {
        Err(FlockError::InvalidRequest(
            "task changed during report".into(),
        ))
    }
}

async fn after_task_done(state: &Arc<HubState>, detail: &GoalDetail, task: &GoalTask) {
    state.broadcast_ui(WsUiEvent::GoalUpdated(detail.clone()));
    if detail.goal.status == GoalStatus::Completed {
        emit_goal_attention(
            state,
            detail,
            Some(task),
            "completed",
            &format!("Goal \"{}\" completed ({} tasks done).", detail.goal.title, detail.tasks.len()),
        )
        .await;
    } else if detail.goal.status == GoalStatus::Failed {
        emit_goal_attention(state, detail, Some(task), "failed",
            &format!("Goal \"{}\" has failed tasks. Successful results retained.", detail.goal.title)).await;
    } else {
        let _ = insert_goal_room_message(
            state,
            &detail.goal,
            format!(
                "[flock-goal] Task [{}] \"{}\" done. Checking downstream tasks...",
                task.key, task.title
            ),
        ).await;
        state.goal_notify.notify_one();
    }
}

pub async fn handle_task_turn_finished(
    state: &Arc<HubState>,
    task_id: &str,
    trailing_output: &str,
) {
    let Ok(Some(task)) = state.store.get_goal_task(local_task_id(task_id)) else {
        return;
    };
    if !current_local_handle(state, &task, task_id)
        || requires_remote_callback(state, &task).unwrap_or(true)
    {
        return;
    }
    finish_task_attempt(state, &task, trailing_output).await;
}

async fn finish_task_attempt(state: &Arc<HubState>, observed: &GoalTask, trailing_output: &str) {
    let _permit = state.hub_inbox.goal_operations.enter(&observed.id).await;
    let Ok(Some(goal_detail)) = state.store.get_goal_detail(&observed.goal_id) else {
        return;
    };
    // Use the generation captured before the settle delay or CLI shutdown.
    // The store also checks it inside the eventual transition transaction.
    let Some(task) = goal_detail.tasks.iter().find(|task| {
        task.id == observed.id && task.attempt == observed.attempt
    }) else {
        return;
    };
    if task.loop_state.is_some() {
        // Generic turn-end notifications can precede CLI exit. Only the dispatch
        // return drops its guard, and this check must also cover blocked attempts.
        if state.active_goal_dispatches.lock().unwrap_or_else(|e| e.into_inner())
            .contains_key(&task.id)
        {
            return;
        }
        let task = match loops::confirmed_exit(state, task) {
            Ok(Some(task)) => task,
            Ok(None) => return,
            Err(error) => {
                tracing::error!(task_id = %task.id, %error, "loop exit confirmation failed");
                return;
            }
        };
        let Some(run) = &task.loop_state else { return };
        if let Err(error) = loops::finish_turn(state, &goal_detail.goal, &task, run, trailing_output, None).await {
            tracing::error!(task_id = %task.id, %error, "loop settlement failed");
        }
        return;
    }
    if task.status != GoalTaskStatus::Running {
        return;
    }
    let trailing_trimmed = trailing_output.trim();
    let snippet = (!trailing_trimmed.is_empty())
        .then(|| truncate_utf8_tail(trailing_trimmed, MAX_VERIFY_OUTPUT_BYTES));

    let is_remote_assignee = resolve_task_peer(state, task).ok().flatten()
        .is_none_or(|p| matches!(p.endpoint, PeerEndpoint::Remote { .. }));

    if let Some(ref cmd) = task.verify_cmd {
        if is_remote_assignee {
            let summary_text = snippet.unwrap_or_else(|| {
                format!(
                    "Remote worker finished turn without calling flock_goal(report); verify_cmd `{cmd}` was not auto-verified."
                )
            });
            if let Ok(Some((detail, updated_task, _))) = state.store.transition_attempt_and_release_lock(
                &task.id,
                Some(task.attempt),
                &[GoalTaskStatus::Running],
                GoalTaskStatus::NeedsReview,
                Some(summary_text),
                None,
                None,
                false,
                "turn_end_review",
                &format!(
                    "Remote task [{}] turn ended without report; awaiting review",
                    task.key
                ),
                now_unix_ms(),
            ) {
                emit_goal_attention(
                    state,
                    &detail,
                    Some(&updated_task),
                    "needs_review",
                    &format!(
                        "Remote task [{}] \"{}\" finished turn without flock_goal(report); review before approving.",
                        updated_task.key, updated_task.title
                    ),
                )
                .await;
            }
            return;
        }
        let verify_ws = task
            .workspace_path
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(&goal_detail.goal.canonical_workspace);
        let Some(verify) = run_verify_cmd_with_lease_renewal(
            state,
            task,
            verify_ws,
            cmd,
            DEFAULT_VERIFY_TIMEOUT_SECS,
        )
        .await
        else {
            return;
        };
        let verify_note = format!(
            "Auto-verified after turn end (worker omitted flock_goal report):\nverify_cmd `{}` => passed={} exit={:?} timed_out={}\n{}",
            cmd, verify.passed, verify.exit_code, verify.timed_out, verify.output_tail
        );
        let verify_tail = truncate_utf8_tail(&verify_note, MAX_VERIFY_OUTPUT_BYTES);
        if verify.passed {
            if let Ok(Some((detail, updated_task, _))) = state.store.transition_attempt_and_release_lock(
                &task.id,
                Some(task.attempt),
                &[GoalTaskStatus::Running],
                GoalTaskStatus::Done,
                snippet.or_else(|| Some("Verified by verify_cmd after turn completion.".to_string())),
                None,
                Some(verify_tail),
                true,
                "verified",
                &format!("Task [{}] passed verify_cmd on turn end fallback", task.key),
                now_unix_ms(),
            ) {
                after_task_done(state, &detail, &updated_task).await;
            }
        } else if let Ok(Some((detail, updated_task, _))) = state.store.transition_attempt_and_release_lock(
            &task.id,
            Some(task.attempt),
            &[GoalTaskStatus::Running],
            GoalTaskStatus::NeedsReview,
            snippet,
            None,
            Some(verify_tail.clone()),
            true,
            "needs_review",
            &format!("Task [{}] turn ended without report and verify_cmd failed", task.key),
            now_unix_ms(),
        ) {
            emit_goal_attention(
                state,
                &detail,
                Some(&updated_task),
                "needs_review",
                &format!(
                    "Task [{}] \"{}\" ended without flock_goal(report) and failed verify_cmd:\n{}",
                    updated_task.key, updated_task.title, verify_tail
                ),
            )
            .await;
        }
        return;
    }

    let summary_text = snippet.unwrap_or_else(|| {
        "Worker turn completed without calling flock_goal(report); review output before approving."
            .to_string()
    });
    if let Ok(Some((detail, updated_task, _))) = state.store.transition_attempt_and_release_lock(
        &task.id,
        Some(task.attempt),
        &[GoalTaskStatus::Running],
        GoalTaskStatus::NeedsReview,
        Some(summary_text.clone()),
        None,
        None,
        false,
        "turn_end_review",
        &format!("Task [{}] turn ended without flock_goal(report); awaiting approval", task.key),
        now_unix_ms(),
    ) {
        emit_goal_attention(
            state,
            &detail,
            Some(&updated_task),
            "needs_review",
            &format!(
                "Task [{}] \"{}\" finished turn without flock_goal(report); review and approve to unlock downstream.",
                updated_task.key, updated_task.title
            ),
        )
        .await;
    }
}

pub async fn on_session_turn_completed(
    state: Arc<HubState>,
    peer_id: &str,
    session_id: &str,
    room_id: Option<&str>,
    content: &str,
) {
    let local_match = state
        .store
        .find_task_for_turn_completion(peer_id, session_id, room_id)
        .ok()
        .flatten();
    let inbound_match = if local_match.is_none() {
        state
            .store
            .find_federation_inbound_task_by_worker_session(peer_id, session_id, room_id)
            .ok()
            .flatten()
            .filter(|inbound| {
                inbound.worker_session_id.as_deref() == Some(session_id)
                    && room_id
                        .map(str::trim)
                        .filter(|rid| !rid.is_empty())
                        .is_none_or(|rid| inbound.local_room_id == rid)
            })
    } else {
        None
    };

    if local_match.is_none() && inbound_match.is_none() {
        return;
    }

    // For interactive PushGui peers (e.g. DSH Desktop / Antigravity), a single assistant stream
    // `end` frame can occur between tool-calling steps while the agent continues working.
    // Wait a brief settle window and verify both the task is still Running AND the session
    // remained Idle before treating the turn as finished and releasing the workspace lock.
    let is_loop = local_match.as_ref().is_some_and(|(_, t)| t.loop_state.is_some())
        || inbound_match.as_ref().is_some_and(|t| remote_loop::is_loop(&t.task_id));
    let settle_ms = state.gui_turn_settle_ms.load(Ordering::Relaxed);
    if settle_ms > 0
        && let Ok(Some(peer)) = state.store.resolve_peer(peer_id)
        && (is_loop
            // A GUI can disconnect in the middle of a tool call. Losing the push
            // channel must not turn its last stream frame into immediate completion.
            || (peer.harness_kind == HarnessKind::DshDesktop
                && peer.permissions.dispatch_preference != DispatchPreference::CliOnly)
            || resolve_peer_inbound_mode(&state, &peer).await == InboundMode::PushGui)
    {
        tokio::time::sleep(Duration::from_millis(settle_ms)).await;
        let session_still_idle = state
            .store
            .get_session(&peer.id, session_id)
            .ok()
            .flatten()
            .map_or(!is_loop, |s| s.run_state == RunState::Idle);
        if !session_still_idle {
            tracing::debug!(
                peer = %peer.id,
                session_id = %session_id,
                "skipping premature turn_completed fallback: GUI session resumed active work during settle window"
            );
            return;
        }
    }

    if is_loop && !state.store.get_session(peer_id, session_id).ok().flatten()
        .is_some_and(|s| s.run_state == RunState::Idle)
    {
        return;
    }
    if let Some((_goal, task)) = local_match {
        if requires_remote_callback(&state, &task).unwrap_or(true) {
            return;
        }
        finish_task_attempt(&state, &task, content).await;
    } else if let Some(inbound) = inbound_match {
        // The settle delay can span a rebind, including reuse of a session in another room.
        let still_active = state
            .store
            .get_federation_inbound_task(&inbound.task_id)
            .ok()
            .flatten()
            .is_some_and(|fresh| {
                fresh.created_at == inbound.created_at
                    && fresh.origin_node_id == inbound.origin_node_id
                    && fresh.origin_goal_id == inbound.origin_goal_id
                    && fresh.origin_room_id == inbound.origin_room_id
                    && fresh.remote_peer_id == inbound.remote_peer_id
                    && fresh.local_room_id == inbound.local_room_id
                    && fresh.worker_session_id == inbound.worker_session_id
                    && !fresh.awaiting_input
            });
        if still_active {
            crate::federation::forward_inbound_goal_turn_finished(
                &state,
                &inbound,
                Some(session_id),
                content,
            )
            .await;
        }
    }
}

pub async fn on_session_approval_blocked(
    state: Arc<HubState>,
    peer_id: &str,
    session_id: &str,
    room_id: Option<&str>,
    reason: &str,
) {
    let Ok(Some((goal, task))) =
        state
            .store
            .find_running_task_by_worker_session(peer_id, session_id, room_id)
    else {
        return;
    };
    let Ok(Some(detail)) = state.store.get_goal_detail(&goal.id) else {
        return;
    };
    emit_goal_attention(
        &state,
        &detail,
        Some(&task),
        "needs_review",
        &format!(
            "Task [{}] \"{}\" is blocked waiting for host approval in {}: {}",
            task.key, task.title, peer_id, reason
        ),
    )
    .await;
}

pub async fn handle_goal_control(
    state: &Arc<HubState>,
    caller: &CallerIdentity,
    goal_id: &str,
    req: GoalControlRequest,
) -> Result<GoalDetail> {
    control_goal_with_receipt(state, caller, goal_id, req, false).await
}

/// HTTP clients receive the persisted Goal and its shutdown receipts. Callers
/// that require synchronous worker exit keep the stricter Rust API above.
pub(crate) async fn control_goal_with_receipt(
    state: &Arc<HubState>,
    caller: &CallerIdentity,
    goal_id: &str,
    req: GoalControlRequest,
    allow_pending_cancel: bool,
) -> Result<GoalDetail> {
    let goal_id = goal_id.trim();
    let Some(existing) = state.store.get_goal_detail(goal_id)? else {
        if req.action.trim().eq_ignore_ascii_case("renew_lease")
            && let Some(tid) = req
                .task_id
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            && let Some(inbound) = state.store.get_federation_inbound_task(tid)?
        {
            if inbound.origin_goal_id != goal_id || (!caller.is_human()
                && caller.peer_id().map(|id| state.store.resolve_peer(id)).transpose()?
                    .flatten().as_ref().map(|p| p.id.as_str()) != Some(inbound.remote_peer_id.as_str()))
            {
                return Err(FlockError::PermissionDenied("remote lease requires the assigned worker and Goal".into()));
            }
            let extend_secs = req
                .text
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .and_then(|s| s.parse::<u64>().ok());
            state
                .federation
                .push_event_to_node(
                    state,
                    &inbound.origin_node_id,
                    inbound.origin_callback_url.as_deref(),
                    inbound.origin_callback_token.as_deref(),
                    flock_core::FederationPushEvent::GoalTaskLeaseRenew {
                        task_id: tid.to_string(),
                        extend_secs,
                    },
                )
                .await?;
            let secs = extend_secs.unwrap_or(DEFAULT_GOAL_LEASE_SECS).clamp(60, 7200);
            let _ = state
                .store
                .renew_projection_locks_by_holder(tid, (secs as i64) * 1000);
            let now = now_unix_ms();
            return Ok(GoalDetail {
                goal: Goal {
                    id: inbound.origin_goal_id,
                    title: "Remote Goal".to_string(),
                    description: String::new(),
                    acceptance: None,
                    workspace_path: inbound.workspace_path.clone().unwrap_or_default(),
                    canonical_workspace: inbound.workspace_path.unwrap_or_default(),
                    origin_peer: inbound.origin_node_id,
                    origin_session: None,
                    room_id: inbound.local_room_id,
                    status: GoalStatus::Active,
                    callback_mode: GoalCallbackMode::Notify,
                    lease_timeout_secs: extend_secs.unwrap_or(DEFAULT_GOAL_LEASE_SECS),
                    parent_goal_id: None,
                    parent_task_id: None,
                    root_goal_id: None,
                    depth: 0,
                    created_at: inbound.created_at,
                    updated_at: now,
                },
                tasks: Vec::new(),
                recent_events: Vec::new(),
            });
        }
        return Err(FlockError::NotFound(format!("unknown goal '{goal_id}'")));
    };

    if !caller.is_human()
        && req
            .from_peer
            .as_deref()
            .map(str::trim)
            .is_some_and(|fp| fp.eq_ignore_ascii_case("human"))
    {
        return Err(FlockError::PermissionDenied(
            "peer credentials cannot spoof human identity in from_peer".to_string(),
        ));
    }

    let is_human = caller.is_human();
    let canonical_caller = if is_human {
        "human".to_string()
    } else {
        match caller.peer_id() {
            Some(pid) => state
                .store
                .resolve_peer(pid)?
                .map(|p| p.id)
                .unwrap_or_else(|| pid.to_string()),
            None => String::new(),
        }
    };
    let action = req.action.trim().to_ascii_lowercase();
    let now = now_unix_ms();

    let is_assigned_worker_renew = action == "renew_lease"
        && !is_human
        && req
            .task_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .is_some_and(|tid| {
                existing
                    .tasks
                    .iter()
                    .any(|t| current_local_handle(state, t, tid) && t.assignee_peer == canonical_caller)
            });

    let has_ancestor_origin_access = if !is_human && canonical_caller != existing.goal.origin_peer {
        let mut allowed = false;
        for ancestor_id in [
            existing.goal.parent_goal_id.as_deref(),
            existing.goal.root_goal_id.as_deref(),
        ]
        .into_iter()
        .flatten()
        {
            if let Ok(Some(anc)) = state.store.get_goal_detail(ancestor_id)
                && anc.goal.origin_peer == canonical_caller
            {
                allowed = true;
                break;
            }
        }
        allowed
    } else {
        false
    };
    if !is_human
        && canonical_caller != existing.goal.origin_peer
        && !has_ancestor_origin_access
        && !is_assigned_worker_renew
    {
        return Err(FlockError::PermissionDenied(format!(
            "only human or origin_peer '{}' may control goal '{}' (got '{}')",
            existing.goal.origin_peer, goal_id, canonical_caller
        )));
    }

    let _permit = if matches!(action.as_str(), "retry" | "approve" | "answer")
        && let Some(id) = req
            .task_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        && let Some(observed) = existing.tasks.iter().find(|t| t.id == id)
    {
        let permit = state.hub_inbox.goal_operations.enter(id).await;
        if !matches!(state.store.get_goal_task(id)?, Some(ref t)
            if t.attempt == observed.attempt && t.status == observed.status)
        {
            return Err(FlockError::InvalidRequest(
                "task changed during control".into(),
            ));
        }
        // Fence before retry can abort a dispatch or approval can run a verifier.
        if !is_human && action == "retry" && observed.status == GoalTaskStatus::NeedsReview {
            return Err(FlockError::PermissionDenied(
                "only a human may retry a task awaiting review".into(),
            ));
        }
        if matches!(action.as_str(), "retry" | "approve")
            && state.store.find_held_lock_by_task(id)?.is_some()
        {
            return Err(FlockError::InvalidRequest(
                "worker exit is unconfirmed; workspace lock retained".into(),
            ));
        }
        Some(permit)
    } else {
        None
    };

    match action.as_str() {
        "approve" => {
            if !is_human {
                return Err(FlockError::PermissionDenied(
                    "only human/admin may approve pending_approval goals or needs_review tasks"
                        .to_string(),
                ));
            }
            let task_id_opt = req
                .task_id
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty());
            if let Some(tid) = task_id_opt
                && let Some(task) = existing.tasks.iter().find(|t| t.id == tid)
                && task.status == GoalTaskStatus::NeedsReview
                && let Some(ref proj_ref) = task.projection
            {
                let force_override = req
                    .text
                    .as_deref()
                    .map(str::trim)
                    .is_some_and(|s| {
                        s.eq_ignore_ascii_case("force")
                            || s.to_ascii_lowercase().starts_with("force ")
                    });
                if !force_override {
                    if let Some(proj) = state
                        .store
                        .get_workspace_projection(&proj_ref.projection_id)?
                        && proj.role == flock_core::ProjectionRole::Origin
                        && proj.candidate_manifest_json.is_some()
                        && proj.status != flock_core::ProjectionStatus::Applied
                        && proj.head_revision != proj.candidate_revision
                    {
                        let apply_out =
                            crate::workspace_sync::apply_origin_candidate_and_promote(
                                state,
                                &proj_ref.projection_id,
                            )
                            .await?;
                        if !apply_out.applied || !apply_out.conflicts.is_empty() {
                            return Err(FlockError::InvalidRequest(format!(
                                "projection '{}' still has {} unresolved conflict(s); resolve conflicts locally or pass 'force' note to override",
                                proj_ref.projection_id,
                                apply_out.conflicts.len()
                            )));
                        }
                    }
                    if let Some(ref cmd) = task.verify_cmd
                        && !cmd.trim().is_empty()
                    {
                        let ws_for_verify = state
                            .store
                            .get_workspace_projection(&proj_ref.projection_id)?
                            .and_then(|r| r.origin_workspace)
                            .or_else(|| task.workspace_path.clone())
                            .unwrap_or_else(|| existing.goal.workspace_path.clone());
                        let Some(outcome) = run_verify_cmd_with_lease_renewal(
                            state,
                            task,
                            &ws_for_verify,
                            cmd,
                            existing.goal.lease_timeout_secs,
                        )
                        .await
                        else {
                            return Err(FlockError::InvalidRequest("approval interrupted".into()));
                        };
                        let truncated = Some(truncate_utf8_tail(
                            &outcome.output_tail,
                            MAX_VERIFY_OUTPUT_BYTES,
                        ));
                        if outcome.passed {
                            if let Some((detail, updated_task, _)) =
                                state.store.transition_attempt_and_release_lock(
                                    &task.id,
                                    Some(task.attempt),
                                    &[GoalTaskStatus::NeedsReview],
                                    GoalTaskStatus::Done,
                                    task.summary.clone(),
                                    None,
                                    truncated,
                                    true,
                                    "verified_local_projection",
                                    "Projection applied and local verify_cmd passed on manual approve",
                                    now,
                                )?
                            {
                                after_task_done(state, &detail, &updated_task).await;
                                return Ok(detail);
                            }
                            return Err(FlockError::InvalidRequest(
                                "task changed during approval".into(),
                            ));
                        } else {
                            if let Some((detail, _, _)) =
                                state.store.transition_attempt_and_release_lock(
                                    &task.id,
                                    Some(task.attempt),
                                    &[GoalTaskStatus::NeedsReview],
                                    GoalTaskStatus::NeedsReview,
                                    task.summary.clone(),
                                    Some(format!(
                                        "Local verify_cmd failed during approve for projection '{}'.",
                                        proj_ref.projection_id
                                    )),
                                    truncated,
                                    false,
                                    "verify_failed_on_approve",
                                    "Projection approve re-verify failed",
                                    now,
                                )?
                            {
                                state.broadcast_ui(WsUiEvent::GoalUpdated(detail));
                            }
                            return Err(FlockError::InvalidRequest(format!(
                                "local verify_cmd failed during approve for projection '{}' (pass 'force' note to override)",
                                proj_ref.projection_id
                            )));
                        }
                    }
                }
            }
            let detail = state.store.approve_goal_or_task_with_note(
                goal_id,
                task_id_opt,
                req.text.as_deref(),
                now,
            )?;
            state.broadcast_ui(WsUiEvent::GoalUpdated(detail.clone()));
            if detail.goal.status == GoalStatus::Completed {
                emit_goal_attention(
                    state,
                    &detail,
                    None,
                    "completed",
                    &format!("Goal \"{}\" completed.", detail.goal.title),
                )
                .await;
            } else {
                let _ = insert_goal_room_message(
                    state,
                    &detail.goal,
                    "[flock-goal] Approved; continuing execution.".to_string(),
                ).await;
                state.goal_notify.notify_one();
            }
            Ok(detail)
        }
        "skip_verify" => {
            if !is_human {
                return Err(FlockError::PermissionDenied(
                    "only human/admin may skip_verify on pending_approval goals".to_string(),
                ));
            }
            let detail = state.store.approve_goal_without_verify(goal_id, now)?;
            let _ = insert_goal_room_message(
                state,
                &detail.goal,
                "[flock-goal] Verification commands skipped; continuing task execution without verify_cmd."
                    .to_string(),
            ).await;
            state.broadcast_ui(WsUiEvent::GoalUpdated(detail.clone()));
            state.goal_notify.notify_one();
            Ok(detail)
        }
        "answer" => {
            let task_id = req
                .task_id
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| FlockError::InvalidRequest("answer requires task_id".to_string()))?;
            let answer_text = req
                .text
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| FlockError::InvalidRequest("answer requires non-empty text".to_string()))?;
            if answer_text.len() > MAX_TEXT_FIELD_BYTES {
                return Err(FlockError::InvalidRequest(format!(
                    "answer cannot exceed {MAX_TEXT_FIELD_BYTES} UTF-8 bytes"
                )));
            }
            if !existing.tasks.iter().any(|t| t.id == task_id && t.status == GoalTaskStatus::NeedsInput) {
                return Err(FlockError::InvalidRequest(format!(
                    "answer requires a task in 'needs_input' in goal '{goal_id}'"
                )));
            }

            // If the first turn called flock_goal(report, needs_input) over MCP while its CLI
            // subprocess is still exiting, wait briefly so worker_session_id persists first.
            let inflight_rx = state
                .active_goal_dispatches
                .lock()
                .ok()
                .and_then(|map| map.get(task_id).map(|d| d.done_rx.clone()));
            if let Some(mut rx) = inflight_rx {
                let _ = tokio::time::timeout(Duration::from_secs(15), rx.wait_for(|done| *done)).await;
            }

            let (detail, claimed_task, claimed_now) =
                state
                    .store
                    .answer_needs_input_task(goal_id, task_id, answer_text, now_unix_ms())?;
            state.broadcast_ui(WsUiEvent::GoalUpdated(detail.clone()));

            if claimed_now {
                let upstream: Vec<GoalTask> = detail
                    .tasks
                    .iter()
                    .filter(|t| claimed_task.blocked_by.contains(&t.key))
                    .cloned()
                    .collect();
                spawn_tracked_task_dispatch(
                    Arc::clone(state),
                    detail.goal.clone(),
                    claimed_task,
                    upstream,
                );
            } else {
                state.goal_notify.notify_one();
            }
            Ok(detail)
        }
        "retry" => {
            let task_id = req
                .task_id
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| FlockError::InvalidRequest("retry requires task_id".to_string()))?;
            if matches!(
                existing.goal.status,
                GoalStatus::Completed | GoalStatus::Cancelled
            ) {
                return Err(FlockError::InvalidRequest(format!(
                    "goal '{goal_id}' is already {}",
                    existing.goal.status
                )));
            }
            let Some(target_task) = existing.tasks.iter().find(|t| t.id == task_id) else {
                return Err(FlockError::NotFound(format!(
                    "unknown task '{task_id}' in goal '{goal_id}'"
                )));
            };
            if !matches!(
                target_task.status,
                GoalTaskStatus::Failed | GoalTaskStatus::NeedsReview
            ) {
                return Err(FlockError::InvalidRequest(format!(
                    "task '{}' is '{}' and cannot be retried",
                    target_task.key, target_task.status
                )));
            }
            // Snapshot the handle while holding the same lock as registration.
            let previous = {
                let map = state
                    .active_goal_dispatches
                    .lock()
                    .unwrap_or_else(|e| e.into_inner());
                if !matches!(state.store.get_goal_task(task_id)?, Some(ref t)
                    if t.attempt == target_task.attempt && t.status == target_task.status)
                {
                    return Err(FlockError::InvalidRequest("retry attempt changed".into()));
                }
                map.get(task_id)
                    .map(|d| (d.abort_handle.clone(), d.done_rx.clone()))
            };
            if let Some((abort, mut done)) = previous {
                abort.abort();
                if tokio::time::timeout(Duration::from_secs(5), done.wait_for(|done| *done))
                    .await
                    .is_err()
                {
                    return Err(FlockError::InvalidRequest(
                        "previous dispatch is still stopping".into(),
                    ));
                }
                let mut map = state
                    .active_goal_dispatches
                    .lock()
                    .unwrap_or_else(|e| e.into_inner());
                if map
                    .get(task_id)
                    .is_some_and(|d| d.done_rx.same_channel(&done))
                {
                    map.remove(task_id);
                }
            }
            if !matches!(state.store.get_goal_task(task_id)?, Some(ref t)
                if t.attempt == target_task.attempt && t.status == target_task.status)
            {
                return Err(FlockError::InvalidRequest("retry attempt changed".into()));
            }
            if let Some(run) = &target_task.loop_state
                && let Some(reason) = loops::stop_file(&existing.goal, run)
            {
                return Err(FlockError::InvalidRequest(format!("{reason} still present or unsafe")));
            }
            if target_task.loop_state.is_some() {
                remote_loop::check_task_projection(state, &existing.goal, target_task)?;
            }
            let guidance = req.text.as_deref().map(|s| truncate_utf8_head(s.trim(), MAX_TEXT_FIELD_BYTES));
            let detail = state.store.retry_task_with_guidance(
                goal_id, task_id, now_unix_ms(), is_human, guidance.as_deref(),
            )?;
            state.broadcast_ui(WsUiEvent::GoalUpdated(detail.clone()));
            state.goal_notify.notify_one();
            Ok(detail)
        }
        "pause" | "resume" | "cancel" => {
            let (changed, running) = state.store.control_goal_tree_mark_only(
                goal_id,
                &action,
                req.text.as_deref(),
                now,
            )?;
            if changed.is_empty() {
                if action != "resume" {
                    for task in &existing.tasks {
                        if task.status != GoalTaskStatus::Running
                            && state.store.find_held_lock_by_task(&task.id)?.is_some()
                        {
                            if allow_pending_cancel && action == "cancel"
                                && has_cancel_receipt(&existing, &task.id)
                            {
                                continue;
                            }
                            return Err(FlockError::Internal(format!(
                                "worker shutdown not confirmed, retaining lock for {}", task.id
                            )));
                        }
                    }
                }
                return state
                    .store
                    .get_goal_detail(goal_id)?
                    .ok_or_else(|| FlockError::NotFound(format!("unknown goal '{goal_id}'")));
            }
            if action != "resume" {
                let affected: Vec<_> = changed.iter().flat_map(|d| d.tasks.clone()).collect();
                // A disconnected HTTP client must not strand locks during worker shutdown.
                let cleanup = Arc::clone(state);
                let stopped = tokio::spawn(async move {
                    // Manual review verifiers have no running lease.
                    for task in &affected {
                        cleanup.hub_inbox.goal_operations.stop(task).await;
                    }
                    pending_shutdown_tasks(&cleanup, &running).await
                })
                .await
                .map_err(|e| FlockError::Storage(e.to_string()))??;
                if !stopped.is_empty() {
                    if action == "cancel" && let Some(fresh) = state.store.get_goal_detail(goal_id)? {
                        if state.store.is_request_goal(goal_id)? {
                            report_stop(state, &fresh, true).await?;
                        } else {
                            state.broadcast_ui(WsUiEvent::GoalUpdated(fresh.clone()));
                        }
                        if allow_pending_cancel && stopped.iter().all(|id| has_cancel_receipt(&fresh, id)) {
                            return Ok(fresh);
                        }
                    }
                    return Err(shutdown_error(&stopped));
                }
            }
            state.goal_notify.notify_one();
            for detail in changed {
                if action == "cancel" {
                    if state.store.is_request_goal(&detail.goal.id)? {
                        report_stop(state, &detail, false).await?;
                        continue;
                    }
                    let text = if detail.goal.id == goal_id {
                        format!("[flock-goal] Goal \"{}\" cancelled.", detail.goal.title)
                    } else {
                        format!(
                            "[flock-goal] Child goal \"{}\" cancelled (Cascaded from cancelled parent goal '{goal_id}').",
                            detail.goal.title
                        )
                    };
                    let _ = insert_goal_room_message(
                        state,
                        &detail.goal,
                        text,
                    ).await;
                }
                if let Some(fresh) = state.store.get_goal_detail(&detail.goal.id)? {
                    state.broadcast_ui(WsUiEvent::GoalUpdated(fresh));
                }
            }
            if action == "cancel"
                && let Some(ref pgid) = existing.goal.parent_goal_id
                && let Some(parent) = state.store.get_goal_detail(pgid)?
            {
                let _ = insert_goal_room_message(
                    state,
                    &parent.goal,
                    format!(
                        "[flock-goal:child:cancelled] Child goal \"{}\" ({}) cancelled.",
                        existing.goal.title, goal_id
                    ),
                ).await;
            }
            state
                .store
                .get_goal_detail(goal_id)?
                .ok_or_else(|| FlockError::NotFound(format!("unknown goal '{goal_id}'")))
        }
        "renew_lease" => {
            let task_id = req
                .task_id
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| {
                    FlockError::InvalidRequest("renew_lease requires task_id".to_string())
                })?;
            let extend_secs = req
                .text
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .and_then(|s| s.parse::<u64>().ok())
                .unwrap_or(existing.goal.lease_timeout_secs)
                .clamp(60, 7200);
            let task = existing
                .tasks
                .iter()
                .find(|task| current_local_handle(state, task, task_id) || (is_human && task.id == task_id))
                .ok_or_else(|| {
                    FlockError::NotFound(format!("unknown task '{task_id}' in goal '{goal_id}'"))
                })?;
            if !is_human && requires_remote_callback(state, task)? {
                return Err(FlockError::InvalidRequest("remote retry requires a scoped renewal".into()));
            }
            let detail = state.store.renew_attempt_lease(
                goal_id,
                &task.id,
                Some(task.attempt),
                extend_secs,
                &canonical_caller,
                now,
            )?;
            state.broadcast_ui(WsUiEvent::GoalUpdated(detail.clone()));
            Ok(detail)
        }
        other => Err(FlockError::InvalidRequest(format!(
            "unsupported goal control action '{other}'; expected approve | skip_verify | answer | retry | pause | resume | cancel | renew_lease"
        ))),
    }
}

fn has_cancel_receipt(detail: &GoalDetail, task_id: &str) -> bool {
    detail.goal.status == GoalStatus::Cancelled
        && detail.recent_events.iter().any(|event| {
            event.kind == "shutdown_pending" && event.task_id.as_deref() == Some(task_id)
        })
}

fn shutdown_error(tasks: &[String]) -> FlockError {
    FlockError::Internal(format!(
        "worker shutdown not confirmed, retaining locks until shutdown retry for {}",
        tasks.join(", ")
    ))
}

async fn pending_shutdown_tasks(state: &Arc<HubState>, tasks: &[GoalTask]) -> Result<Vec<String>> {
    let mut uncertain = Vec::new();
    for task in tasks {
        if !stop_and_release_task(state, task, None).await? {
            uncertain.push(task.id.clone());
        }
    }
    if !uncertain.is_empty() {
        state.goal_notify.notify_one();
    }
    Ok(uncertain)
}

async fn stop_and_release(state: &Arc<HubState>, tasks: &[GoalTask]) -> Result<()> {
    let uncertain = pending_shutdown_tasks(state, tasks).await?;
    if !uncertain.is_empty() {
        return Err(shutdown_error(&uncertain));
    }
    Ok(())
}

async fn recover_stopped_task_locks(state: &Arc<HubState>, now: i64) -> Result<()> {
    let cutoff = now.saturating_sub(SHUTDOWN_GRACE_MS);
    for task in state.store.stopped_tasks_with_locks(cutoff)? {
        if task.loop_state.is_some() {
            // Time passing cannot establish that a loop writer exited.
            continue;
        }
        stop_and_release_task(state, &task, Some(now)).await?;
    }
    Ok(())
}

async fn stop_and_release_task(
    state: &Arc<HubState>,
    task: &GoalTask,
    recovery: Option<i64>,
) -> Result<bool> {
    state.hub_inbox.goal_operations.stop(task).await;
    // Serialize the initial stop with the sweep and recheck ownership before
    // cancelling a session that may have been reused in the meantime.
    let _permit = state.hub_inbox.goal_operations.enter(&task.id).await;
    if recovery.is_none() && state.store.cancelled_worker_unconfirmed(&task.id)? {
        return Ok(false);
    }
    if state.store.find_held_lock_by_task(&task.id)?.is_none()
        || !matches!(state.store.get_goal_task(&task.id)?, Some(ref t)
            if t.attempt == task.attempt && t.status != GoalTaskStatus::Running)
    {
        return Ok(true);
    }
    if stop_dispatch(state, task, recovery.is_some()).await {
        state
            .store
            .release_stopped_task_locks(std::slice::from_ref(task))?;
    } else if let Some(now) = recovery {
        tracing::warn!(task_id = %task.id, attempt = task.attempt,
            "worker shutdown still unconfirmed after grace period, releasing stopped task lock");
        state.store.release_unconfirmed_task_lock(task, now)?;
    } else {
        return Ok(false);
    }
    Ok(true)
}

async fn stop_dispatch(state: &Arc<HubState>, task: &GoalTask, retry: bool) -> bool {
    let active = {
        let map = state
            .active_goal_dispatches
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        // Keep the handle available for recovery if abort times out.
        map.get(&task.id)
            .map(|d| (d.abort_handle.clone(), d.done_rx.clone()))
    };
    let timeout = Duration::from_secs(5);
    // An aborted runtime call can leave no receipt. On recovery, retry
    // cancellation when possible and audit any unconfirmed release.
    let mut unknown_outcome = retry;
    if let Some((abort, mut done)) = active {
        abort.abort();
        match tokio::time::timeout(timeout, done.wait_for(|done| *done)).await {
            Err(_) => return false,
            Ok(Err(_)) => unknown_outcome = true,
            Ok(Ok(_)) => unknown_outcome = false,
        }
        let mut map = state
            .active_goal_dispatches
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if map
            .get(&task.id)
            .is_some_and(|d| d.done_rx.same_channel(&done))
        {
            map.remove(&task.id);
        }
    }
    // A successful runtime submission may have raced the stop snapshot.
    // Read its binding only after the dispatch guard has finished writing.
    let current = match state.store.get_goal_task(&task.id) {
        Ok(Some(t)) if t.attempt == task.attempt && t.status != GoalTaskStatus::Running => t,
        Ok(_) => return true,
        Err(_) => return false,
    };
    let task = &current;
    if task.delivery_id.is_none() && !unknown_outcome {
        return true;
    }
    let Ok(Some(peer)) = resolve_task_peer(state, task) else {
        return false;
    };
    if matches!(peer.endpoint, PeerEndpoint::Remote { .. }) {
        let accepted = tokio::time::timeout(
            timeout,
            state.federation.cancel_remote_goal_task(
                state,
                &peer,
                remote_task_id(task),
                concrete(task.worker_session_id.as_deref()),
                Some("cancelled"),
            ),
        )
        .await
        .is_ok_and(|r| r.is_ok());
        // A remote cancel only acknowledges the request, not a worker exit.
        if !retry && let Err(error) = state.store.record_shutdown_pending(task, accepted, now_unix_ms()) {
            tracing::error!(task_id = %task.id, %error, "failed to record pending remote shutdown");
        }
        return false;
    }
    let Some(sid) = concrete(task.worker_session_id.as_deref()) else {
        // Dropping the local future cannot confirm that a submitted
        // adapter or WebSocket turn stopped on the peer.
        return false;
    };
    let accepted = if let Some(adapter) = state.runtime_adapter(peer.harness_kind) {
        tokio::time::timeout(timeout, adapter.cancel_session(&peer, sid))
            .await
            .is_ok_and(|r| r.is_ok())
    } else {
        state
            .ws_bus
            .send_rpc(
                &peer.id,
                "cancel_session",
                serde_json::json!({ "session_id": sid }),
                timeout,
            )
            .await
            .is_ok()
    };
    // The default cancel_session is a no-op. Preserve the existing audited
    // shutdown grace period if there is no independent evidence of idle.
    accepted && (task.loop_state.is_none() || (!unknown_outcome
        && state.store.get_session(&peer.id, sid).ok().flatten()
            .is_some_and(|s| s.run_state == RunState::Idle)))
}

pub async fn handle_delete_goal(
    state: &Arc<HubState>,
    caller: &CallerIdentity,
    goal_id: &str,
) -> Result<()> {
    let goal_id = goal_id.trim();
    if !caller.is_human() {
        return Err(FlockError::PermissionDenied(
            "only human/admin may delete goals".to_string(),
        ));
    }
    if state.store.get_goal_detail(goal_id)?.is_none() {
        return Err(FlockError::NotFound(format!("unknown goal '{goal_id}'")));
    }
    let Some(deleted_room_id) = state.store.delete_goal(goal_id)? else {
        return Err(FlockError::NotFound(format!("unknown goal '{goal_id}'")));
    };
    state.broadcast_ui(WsUiEvent::GoalDeleted(GoalDeletedPayload {
        id: goal_id.to_string(),
    }));
    if let Some(room) = state.store.get_room(&deleted_room_id)? {
        state.broadcast_ui(WsUiEvent::RoomUpdated(room));
    } else {
        state.broadcast_ui(WsUiEvent::RoomDeleted(RoomDeletedPayload {
            id: deleted_room_id,
        }));
    }
    Ok(())
}

/// Decodes process stdout/stderr bytes into UTF-8.
/// Fast-paths valid UTF-8; on Windows falls back to OEM codepage (e.g. CP936/GBK) then ANSI
/// codepage via `MultiByteToWideChar` so localized Windows shell errors never garble into ``.
pub fn decode_process_output(bytes: &[u8]) -> String {
    if let Ok(utf8) = std::str::from_utf8(bytes) {
        return utf8.to_string();
    }
    #[cfg(windows)]
    {
        if let Some(decoded) = decode_windows_codepage(bytes, 1, 0x0000_0008) // CP_OEMCP + MB_ERR_INVALID_CHARS
            .or_else(|| decode_windows_codepage(bytes, 0, 0)) // CP_ACP
        {
            return decoded;
        }
    }
    String::from_utf8_lossy(bytes).into_owned()
}

#[cfg(windows)]
fn decode_windows_codepage(bytes: &[u8], codepage: u32, flags: u32) -> Option<String> {
    if bytes.is_empty() {
        return Some(String::new());
    }
    unsafe extern "system" {
        fn MultiByteToWideChar(
            code_page: u32,
            dw_flags: u32,
            lp_multi_byte_str: *const u8,
            cb_multi_byte: i32,
            lp_wide_char_str: *mut u16,
            cch_wide_char: i32,
        ) -> i32;
    }
    let len = i32::try_from(bytes.len()).ok()?;
    let needed =
        unsafe { MultiByteToWideChar(codepage, flags, bytes.as_ptr(), len, std::ptr::null_mut(), 0) };
    if needed <= 0 {
        return None;
    }
    let mut wide = vec![0u16; needed as usize];
    let written = unsafe {
        MultiByteToWideChar(
            codepage,
            flags,
            bytes.as_ptr(),
            len,
            wide.as_mut_ptr(),
            needed,
        )
    };
    if written <= 0 {
        return None;
    }
    wide.truncate(written as usize);
    Some(String::from_utf16_lossy(&wide))
}

fn kill_process_tree(pid: u32) {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        let _ = std::process::Command::new("taskkill")
            .args(["/PID", &pid.to_string(), "/T", "/F"])
            .creation_flags(CREATE_NO_WINDOW)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }
    #[cfg(unix)]
    {
        unsafe extern "C" {
            fn kill(pid: i32, sig: i32) -> i32;
        }
        const SIGKILL: i32 = 9;
        // Negative PID targets the entire process group created via `process_group(0)`.
        let _ = unsafe { kill(-(pid as i32), SIGKILL) };
    }
}

struct ProcessTreeKillGuard {
    pid: Option<u32>,
}

impl ProcessTreeKillGuard {
    fn new(pid: Option<u32>) -> Self {
        Self { pid }
    }

    fn disarm(&mut self) {
        self.pid = None;
    }
}

impl Drop for ProcessTreeKillGuard {
    fn drop(&mut self) {
        if let Some(pid) = self.pid.take() {
            kill_process_tree(pid);
        }
    }
}

// Per-Hub task permits serialize completion and control across generations.
// After acquiring a permit, callers re-read the attempt before any side effect.
#[derive(Default)]
pub(crate) struct GoalOperations {
    tasks: std::sync::Mutex<HashMap<String, std::sync::Weak<tokio::sync::Mutex<()>>>>,
    verifying: std::sync::Mutex<HashMap<String, tokio::sync::watch::Sender<bool>>>,
}

impl GoalOperations {
    pub(crate) async fn enter(&self, id: &str) -> tokio::sync::OwnedMutexGuard<()> {
        let permit = {
            let mut tasks = self.tasks.lock().unwrap_or_else(|e| e.into_inner());
            tasks.retain(|_, gate| gate.strong_count() > 0);
            let slot = tasks.entry(id.to_owned()).or_default();
            slot.upgrade().unwrap_or_else(|| {
                let gate = Arc::new(tokio::sync::Mutex::new(()));
                *slot = Arc::downgrade(&gate);
                gate
            })
        };
        permit.lock_owned().await
    }

    fn register(&self, task: &GoalTask) -> Verification<'_> {
        let key = format!("{}:{}", task.id, task.attempt);
        let (tx, cancel) = tokio::sync::watch::channel(false);
        self.verifying
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(key.clone(), tx);
        Verification {
            operations: self,
            key,
            cancel,
        }
    }

    async fn stop(&self, task: &GoalTask) {
        let key = format!("{}:{}", task.id, task.attempt);
        let tx = self
            .verifying
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(&key)
            .cloned();
        if let Some(tx) = tx {
            tx.send_replace(true);
            // The receiver outlives the command future and its process tree guard.
            tx.closed().await;
        }
    }
}

struct Verification<'a> {
    operations: &'a GoalOperations,
    key: String,
    cancel: tokio::sync::watch::Receiver<bool>,
}

impl Drop for Verification<'_> {
    fn drop(&mut self) {
        self.operations
            .verifying
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&self.key);
    }
}

async fn run_verify_cmd_with_lease_renewal(
    state: &Arc<HubState>,
    task: &GoalTask,
    canonical_workspace: &str,
    cmd: &str,
    timeout_secs: u64,
) -> Option<VerifyOutcome> {
    // A concurrent stop either sees this registration or changes the
    // snapshot before the command starts.
    let mut verification = state.hub_inbox.goal_operations.register(task);
    let detail = state.store.get_goal_detail(&task.goal_id).ok()??;
    if matches!(
        detail.goal.status,
        GoalStatus::Paused | GoalStatus::Cancelled | GoalStatus::Completed
    ) || !detail
        .tasks
        .iter()
        .any(|t| t.id == task.id && t.attempt == task.attempt && t.status == task.status)
    {
        return None;
    }
    let running = task.status == GoalTaskStatus::Running;
    let clamped_secs = timeout_secs.clamp(5, MAX_VERIFY_TIMEOUT_SECS);
    let renew = |seconds: u64| {
        let now = now_unix_ms();
        matches!(
            state.store.extend_attempt_lease(
                &task.id,
                Some(task.attempt),
                now.saturating_add(seconds as i64 * 1000),
                now,
            ),
            Ok(true)
        )
    };
    if running && !renew(clamped_secs + 60) {
        return None;
    }

    let command = run_verify_cmd(canonical_workspace, cmd, clamped_secs);
    tokio::pin!(command);
    loop {
        tokio::select! {
            biased;
            _ = verification.cancel.changed() => return None,
            outcome = &mut command => return Some(outcome),
            _ = tokio::time::sleep(Duration::from_secs(30)), if running => {
                if !renew(90) {
                    return None;
                }
            }
        }
    }
}

pub async fn run_verify_cmd(
    canonical_workspace: &str,
    cmd: &str,
    timeout_secs: u64,
) -> VerifyOutcome {
    let clamped_secs = timeout_secs.clamp(5, MAX_VERIFY_TIMEOUT_SECS);
    let effective_cwd = strip_windows_verbatim_prefix(canonical_workspace);

    #[cfg(windows)]
    let mut command = {
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        let mut c = Command::new("cmd");
        // `/D` disables AutoRun; `/S` strips strictly the single outer quote pair and preserves
        // all inner quotes verbatim (preventing Rust CRT `\"` escaping from breaking PowerShell).
        c.raw_arg("/D")
            .raw_arg("/S")
            .raw_arg("/C")
            .raw_arg(format!("\"{cmd}\""))
            .creation_flags(CREATE_NO_WINDOW);
        c
    };

    #[cfg(not(windows))]
    let mut command = {
        let mut c = Command::new("sh");
        c.args(["-c", cmd]);
        #[cfg(unix)]
        {
            c.process_group(0);
        }
        c
    };

    command
        .current_dir(&effective_cwd)
        .env_remove("FLOCK_ADMIN_TOKEN")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);

    let child = match command.spawn() {
        Ok(c) => c,
        Err(e) => {
            return VerifyOutcome {
                passed: false,
                exit_code: None,
                timed_out: false,
                stderr_tail: String::new(),
                output_tail: format!("failed to spawn verify_cmd: {e}"),
            };
        }
    };
    // Drop the tree guard before the waiter that owns the kill-on-drop
    // child. Otherwise Windows may terminate cmd.exe first, leaving its
    // verifier children running without a live parent for taskkill /T.
    let pid = child.id();
    let mut output = std::pin::pin!(child.wait_with_output());
    let mut tree_guard = ProcessTreeKillGuard::new(pid);

    match tokio::time::timeout(Duration::from_secs(clamped_secs), &mut output).await {
        Ok(Ok(out)) => {
            tree_guard.disarm();
            let mut combined = String::new();
            let stdout = decode_process_output(&out.stdout);
            let stderr = decode_process_output(&out.stderr);
            if !stdout.is_empty() {
                combined.push_str(&stdout);
            }
            if !stderr.is_empty() {
                if !combined.is_empty() && !combined.ends_with('\n') {
                    combined.push('\n');
                }
                combined.push_str(&stderr);
            }
            VerifyOutcome {
                passed: out.status.success(),
                exit_code: out.status.code(),
                timed_out: false,
                output_tail: truncate_utf8_tail(combined.trim(), MAX_VERIFY_OUTPUT_BYTES),
                stderr_tail: truncate_utf8_tail(stderr.trim(), MAX_VERIFY_OUTPUT_BYTES),
            }
        }
        Ok(Err(e)) => VerifyOutcome {
            passed: false,
            exit_code: None,
            timed_out: false,
            stderr_tail: String::new(),
            output_tail: format!("verify_cmd wait failed: {e}"),
        },
        Err(_) => {
            // Explicitly kill the entire process tree before returning timeout.
            drop(tree_guard);
            VerifyOutcome {
                passed: false,
                exit_code: None,
                timed_out: true,
                stderr_tail: String::new(),
                output_tail: format!("verify_cmd timed out after {clamped_secs}s"),
            }
        }
    }
}

pub async fn emit_goal_attention(
    state: &Arc<HubState>,
    detail: &GoalDetail,
    task: Option<&GoalTask>,
    kind: &str,
    message: &str,
) {
    // The linked completion was committed with its task transition.
    if kind == "completed" && let Ok(Some(msg)) = state.store.goal_completion_message(&detail.goal) {
        let _ = notify_goal_message(state, &msg).await;
    } else if let Err(error) = insert_goal_room_message(
        state,
        &detail.goal,
        format!("[flock-goal:{kind}] {message}"),
    ).await {
        tracing::error!(goal_id = %detail.goal.id, %error, "failed to publish Goal attention");
    }

    // Mirror nested child goal attention / completion events into the parent goal's room
    // so the parent origin and observers have direct visibility without polling child rooms.
    if let Some(ref parent_gid) = detail.goal.parent_goal_id
        && let Ok(Some(parent)) = state.store.get_goal_detail(parent_gid)
    {
        let _ = insert_goal_room_message(
            state,
            &parent.goal,
            format!(
                "[flock-goal:child:{kind}] Child goal \"{}\" ({}) — {}",
                detail.goal.title,
                detail.goal.id,
                truncate_utf8_head(message, 512)
            ),
        ).await;
    }

    let payload = GoalAttentionPayload {
        goal_id: detail.goal.id.clone(),
        goal_title: detail.goal.title.clone(),
        room_id: detail.goal.room_id.clone(),
        task_id: task.map(|t| t.id.clone()),
        task_title: task.map(|t| t.title.clone()),
        kind: kind.to_string(),
        message: truncate_utf8_head(message, 1024),
    };
    state.broadcast_ui(WsUiEvent::GoalUpdated(detail.clone()));
    state.broadcast_ui(WsUiEvent::GoalAttention(payload));

    // If an Antigravity origin session is actively blocked on `flock_wait_inbox(session_id=...)`,
    // push the Goal attention message directly into its inbox so it wakes immediately regardless
    // of `callback_mode` (even under default `notify`), without interrupting idle non-waiting sessions.
    let mut woke_active_waiter = false;
    if detail.goal.origin_peer == "antigravity"
        && let Some(ref origin_sid) = detail.goal.origin_session
        && state.antigravity_adapter().inbox().has_waiter(origin_sid).await
    {
        let wake_msg = ChatMessage {
            id: format!("msg-goal-{}", Uuid::new_v4()),
            room_id: detail.goal.room_id.clone(),
            from_peer: GOAL_SYSTEM_PEER.to_string(),
            from_session: None,
            content: format!(
                "[flock-goal:{kind}] {} (goal_id={}, status={}, room_id={})\nUse `flock_goal(operation=\"get\", goal_id=\"{}\")` or `flock_goal(operation=\"control\", ...)` to respond.",
                truncate_utf8_head(message, 1024),
                detail.goal.id,
                detail.goal.status,
                detail.goal.room_id,
                detail.goal.id
            ),
            reply_to: None,
            hop_count: 0,
            attachments: Vec::new(),
            created_at: now_unix_ms(),
            token_usage: None,
        };
        state
            .antigravity_adapter()
            .inbox()
            .push_messages(origin_sid, vec![wake_msg])
            .await;
        woke_active_waiter = true;
    }

    // Only inject back into origin_session for push_gui origins when callback_mode=inject AND session is Idle.
    // push_cli (cc/codex/grok/codebuddy_cn/zcode/qoder/kimi/pi) NEVER auto-injects/resumes interactive user sessions.
    if !woke_active_waiter
        && detail.goal.callback_mode == GoalCallbackMode::Inject
        && detail.goal.origin_peer != "human"
        && let Some(ref origin_sid) = detail.goal.origin_session
        && let Ok(Some(origin_profile)) = state.store.resolve_peer(&detail.goal.origin_peer)
        && resolve_peer_inbound_mode(state, &origin_profile).await == InboundMode::PushGui
    {
        let is_idle = state
            .store
            .get_session(&origin_profile.id, origin_sid)
            .ok()
            .flatten()
            .is_some_and(|s| s.run_state == RunState::Idle);
        if is_idle {
            let req = SendMessageRequest {
                from_peer: Some(GOAL_SYSTEM_PEER.to_string()),
                from_session: None,
                room_id: Some(detail.goal.room_id.clone()),
                room_title: None,
                targets: vec![TargetRoute {
                    peer_id: origin_profile.id,
                    session_strategy: SessionStrategy::Existing {
                        session_id: origin_sid.clone(),
                    
                        fallback_to_new: false,
                    },
                    model: None,
                }],
                content: format!(
                    "[Goal Attention: {kind}] {} (goal_id={}, room_id={})\nUse `flock_goal(operation=\"get\", goal_id=\"{}\")` or `flock_goal(operation=\"control\", ...)` to respond.",
                    truncate_utf8_head(message, 512),
                    detail.goal.id,
                    detail.goal.room_id,
                    detail.goal.id
                ),
                reply_to: None,
                attachments: None,
            };
    let _ = crate::queue::validate_and_enqueue(state, req).await;
        }
    }
}

/// An outbound socket is bound to the registered remote hub by the dialer.
/// Inbound sockets and HTTP must present a verified node identity. Never
/// accept a Hello claim, a missing source, or a callback for a local task.
pub(crate) fn check_callback_source(
    state: &HubState,
    handle: &str,
    source_hub: Option<&str>,
    source_node: Option<&str>,
    from_peer: Option<&str>,
) -> Result<()> {
    let denied = || FlockError::PermissionDenied(format!("unmatched Goal callback source for '{handle}'"));
    let task = state.store.get_goal_task(local_task_id(handle))?.ok_or_else(denied)?;
    let (hub_id, peer_id) = match state.store.get_federation_goal_link(handle)? {
        Some(link) if link.local_goal_id == task.goal_id => (link.remote_hub_id, link.remote_peer_id),
        Some(_) => return Err(denied()),
        None => {
            // A fast worker can report before goal_dispatch returns its link.
            if task.delivery_id.is_none() || !current_remote_attempt(&task, handle) {
                return Err(denied());
            }
            let peer = resolve_task_peer(state, &task)?.ok_or_else(denied)?;
            let PeerEndpoint::Remote { remote_hub_id: Some(hub), remote_peer_id, .. } = peer.endpoint
                else { return Err(denied()) };
            (hub, remote_peer_id.unwrap_or_else(|| peer.id.rsplit(':').next().unwrap_or(&peer.id).to_owned()))
        }
    };
    let hub = state.store.get_remote_hub(&hub_id)?.filter(|h| h.enabled).ok_or_else(denied)?;
    if source_hub.is_some_and(|id| id != hub.id)
        || source_node.is_some_and(|node| Some(node) != hub.remote_node_id.as_deref())
        || (source_hub.is_none() && source_node.is_none())
        || from_peer.is_some_and(|peer| peer != peer_id)
    {
        return Err(denied());
    }
    Ok(())
}

pub async fn handle_remote_task_report(
    state: &Arc<HubState>,
    remote_id: &str,
    status: GoalTaskStatus,
    summary: Option<String>,
    question: Option<String>,
    verify_output: Option<String>,
    session_id: Option<String>,
) -> Result<()> {
    let task_id = local_task_id(remote_id);
    let Some(task) = state.store.get_goal_task(task_id)? else {
        return Err(FlockError::NotFound(format!("unknown goal task '{task_id}'")));
    };
    let _permit = state.hub_inbox.goal_operations.enter(task_id).await;
    let Some(task) = state
        .store
        .get_goal_task(task_id)?
        .filter(|t| t.attempt == task.attempt)
    else {
        return Ok(());
    };
    if !accepts_remote_session(&task, remote_id, session_id.as_deref())
        || !matches!(
            task.status,
            GoalTaskStatus::Running | GoalTaskStatus::NeedsReview
        )
    {
        return Ok(());
    }
    if task.loop_state.is_none() && !matches!(status,
        GoalTaskStatus::Done | GoalTaskStatus::NeedsReview | GoalTaskStatus::Failed | GoalTaskStatus::NeedsInput
    ) {
        return Ok(());
    }
    let (summary_opt, findings) = if task.loop_state.is_some() {
        // Loop reports have their own protocol. Preserve the original plain-text limit.
        let text = summary.as_deref().map(str::trim).filter(|s| !s.is_empty())
            .map(|s| truncate_utf8_head(s, MAX_TEXT_FIELD_BYTES));
        (text, None)
    } else {
        report_summary(summary.as_deref())?
    };
    let task = if task.status == GoalTaskStatus::NeedsReview && task.loop_state.is_some() {
        let Some(resumed) = loops::resume_remote_exit(state, &task, status, verify_output.as_deref())?
        else { return Ok(()) };
        resumed
    } else if task.status == GoalTaskStatus::NeedsReview && !state.store.is_turn_end_review(task_id)? {
        return Ok(());
    } else {
        task
    };
    if let Some(sid) = concrete(session_id.as_deref())
        && state
            .store
            .record_attempt_binding(&task.id, Some(task.attempt), Some(sid), None, None)?
            .is_none()
    {
        return Ok(());
    }
    let question_opt = question
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| truncate_utf8_head(s, MAX_TEXT_FIELD_BYTES));
    if let Some(run) = &task.loop_state {
        if !matches!(status, GoalTaskStatus::NeedsInput | GoalTaskStatus::Failed) {
            return remote_loop::receive(state, &task, run, status, verify_output.as_deref(), session_id).await;
        }
        if run.phase != flock_core::GoalLoopPhase::Executing {
            return Err(FlockError::InvalidRequest("loop report already accepted".into()));
        }
    }
    let verify_opt = verify_output
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| truncate_utf8_tail(s, MAX_VERIFY_OUTPUT_BYTES));

    let allowed_from = &[task.status];
    match status {
        GoalTaskStatus::Done => {
            if let Some(ref proj_ref) = task.projection {
                // Pull remote candidate diff, run 3-way conflict check, auto-apply (with backup) if clean,
                // and run verify_cmd locally against the UPDATED workspace (never against stale local code).
                let pull_res =
                    crate::workspace_sync::pull_candidate_for_projection(state, &proj_ref.projection_id)
                        .await;
                if let Err(err) = pull_res {
                    let msg = format!(
                        "Remote worker '{}' finished, but pulling projection '{}' failed: {err}",
                        task.assignee_peer, proj_ref.projection_id
                    );
                    if let Some((detail, _, _)) = state.store.transition_attempt_with_findings(
                        &task.id,
                        Some(task.attempt),
                        allowed_from,
                        GoalTaskStatus::NeedsReview,
                        summary_opt,
                        Some(msg.clone()),
                        verify_opt,
                        false,
                        "projection_pull_failed",
                        &msg,
                        now_unix_ms(),
                        findings.as_deref(),
                    )? {
                        state.broadcast_ui(WsUiEvent::GoalUpdated(detail.clone()));
                    }
                    return Ok(());
                }

                let cfg = state.federation.config_snapshot().await;
                if !cfg.projection_auto_apply {
                    let msg = format!(
                        "Remote worker '{}' finished; candidate pulled for projection '{}'. Manual apply required (projection_auto_apply=false).",
                        task.assignee_peer, proj_ref.projection_id
                    );
                    if let Some((detail, _, _)) = state.store.transition_attempt_with_findings(
                        &task.id,
                        Some(task.attempt),
                        allowed_from,
                        GoalTaskStatus::NeedsReview,
                        summary_opt,
                        Some(msg.clone()),
                        verify_opt,
                        false,
                        "projection_review_required",
                        &msg,
                        now_unix_ms(),
                        findings.as_deref(),
                    )? {
                        state.broadcast_ui(WsUiEvent::GoalUpdated(detail.clone()));
                    }
                    return Ok(());
                }

                let apply_res =
                    crate::workspace_sync::apply_origin_candidate_and_promote(
                        state,
                        &proj_ref.projection_id,
                    )
                    .await;
                let apply_out = match apply_res {
                    Ok(out) => out,
                    Err(err) => {
                        let msg = format!(
                            "Auto-apply failed for projection '{}': {err}",
                            proj_ref.projection_id
                        );
                        if let Some((detail, _, _)) = state.store.transition_attempt_with_findings(
                            &task.id,
                            Some(task.attempt),
                            allowed_from,
                            GoalTaskStatus::NeedsReview,
                            summary_opt,
                            Some(msg.clone()),
                            verify_opt,
                            false,
                            "projection_apply_failed",
                            &msg,
                            now_unix_ms(),
                            findings.as_deref(),
                        )? {
                            state.broadcast_ui(WsUiEvent::GoalUpdated(detail.clone()));
                        }
                        return Ok(());
                    }
                };
                if !apply_out.applied || !apply_out.conflicts.is_empty() {
                    let msg = format!(
                        "Projection '{}' has {} conflict(s); auto-apply halted whole batch for preview.",
                        proj_ref.projection_id,
                        apply_out.conflicts.len()
                    );
                    if let Some((detail, _, _)) = state.store.transition_attempt_with_findings(
                        &task.id,
                        Some(task.attempt),
                        allowed_from,
                        GoalTaskStatus::NeedsReview,
                        summary_opt,
                        Some(msg.clone()),
                        verify_opt,
                        false,
                        "projection_conflict",
                        &msg,
                        now_unix_ms(),
                        findings.as_deref(),
                    )? {
                        state.broadcast_ui(WsUiEvent::GoalUpdated(detail.clone()));
                    }
                    return Ok(());
                }

                // If task carries a verify_cmd, execute it locally on the newly applied origin workspace!
                if let Some(ref cmd) = task.verify_cmd {
                    let ws_for_verify = state
                        .store
                        .get_workspace_projection(&proj_ref.projection_id)?
                        .and_then(|r| r.origin_workspace)
                        .or_else(|| task.workspace_path.clone())
                        .unwrap_or_default();
                    if !ws_for_verify.trim().is_empty() {
                        let timeout_secs = state
                            .store
                            .get_goal_detail(&task.goal_id)?
                            .map(|d| d.goal.lease_timeout_secs)
                            .unwrap_or(900);
                        let Some(outcome) = run_verify_cmd_with_lease_renewal(
                            state,
                            &task,
                            &ws_for_verify,
                            cmd,
                            timeout_secs,
                        )
                        .await
                        else {
                            return Ok(());
                        };
                        let truncated = Some(truncate_utf8_tail(
                            &outcome.output_tail,
                            MAX_VERIFY_OUTPUT_BYTES,
                        ));
                        if outcome.passed {
                            if let Some((detail, updated_task, _)) =
                                state.store.transition_attempt_with_findings(
                                    &task.id,
                                    Some(task.attempt),
                                    allowed_from,
                                    GoalTaskStatus::Done,
                                    summary_opt,
                                    None,
                                    truncated,
                                    true,
                                    "verified_local_projection",
                                    &format!(
                                        "Projection '{}' applied ({} written, {} deleted) and local verify_cmd passed",
                                        proj_ref.projection_id,
                                        apply_out.written_files,
                                        apply_out.deleted_files
                                    ),
                                    now_unix_ms(),
                                    findings.as_deref(),
                                )?
                            {
                                after_task_done(state, &detail, &updated_task).await;
                            }
                        } else if let Some((detail, _, _)) =
                            state.store.transition_attempt_with_findings(
                                &task.id,
                                Some(task.attempt),
                                allowed_from,
                                GoalTaskStatus::NeedsReview,
                                summary_opt,
                                Some(format!(
                                    "Local verify_cmd failed after applying projection '{}'.",
                                    proj_ref.projection_id
                                )),
                                truncated,
                                false,
                                "verify_failed_local_projection",
                                &format!(
                                    "Projection '{}' applied but local verify_cmd failed",
                                    proj_ref.projection_id
                                ),
                                now_unix_ms(),
                                findings.as_deref(),
                            )?
                        {
                            state.broadcast_ui(WsUiEvent::GoalUpdated(detail.clone()));
                        }
                        return Ok(());
                    }
                    let reason = "Projection applied without a local verification workspace";
                    if let Some((detail, task, _)) =
                        state.store.transition_attempt_with_findings(
                            &task.id,
                            Some(task.attempt),
                            allowed_from,
                            GoalTaskStatus::NeedsReview,
                            summary_opt,
                            Some(reason.into()),
                            None,
                            false,
                            "missing_verification_workspace",
                            reason,
                            now_unix_ms(),
                            findings.as_deref(),
                        )?
                    {
                        emit_goal_attention(state, &detail, Some(&task), "needs_review", reason)
                            .await;
                    }
                    return Ok(());
                }
            }
            if let Some((detail, updated_task, _)) = state.store.transition_attempt_with_findings(
                &task.id,
                Some(task.attempt),
                allowed_from,
                GoalTaskStatus::Done,
                summary_opt,
                None,
                verify_opt,
                true,
                if task.verify_cmd.is_some() {
                    "verified"
                } else {
                    "reported"
                },
                &format!("Remote worker '{}' reported done", task.assignee_peer),
                now_unix_ms(),
                findings.as_deref(),
            )? {
                after_task_done(state, &detail, &updated_task).await;
            }
        }
        GoalTaskStatus::NeedsInput => {
            let q = question_opt
                .or_else(|| summary_opt.clone())
                .unwrap_or_else(|| "Remote worker requested input".to_string());
            if let Some((detail, updated_task, _)) = state.store.transition_attempt_with_findings(
                &task.id,
                Some(task.attempt),
                allowed_from,
                GoalTaskStatus::NeedsInput,
                summary_opt,
                Some(q.clone()),
                None,
                true,
                "needs_input",
                &format!("Remote worker '{}' asked: {}", task.assignee_peer, truncate_utf8_head(&q, 240)),
                now_unix_ms(),
                findings.as_deref(),
            )? {
                emit_goal_attention(
                    state,
                    &detail,
                    Some(&updated_task),
                    "needs_input",
                    &format!("Task [{}] \"{}\" needs input: {q}", updated_task.key, updated_task.title),
                )
                .await;
            }
        }
        GoalTaskStatus::NeedsReview => {
            let mut pulled_note = "";
            if let Some(ref proj_ref) = task.projection {
                match crate::workspace_sync::pull_candidate_for_projection(
                    state,
                    &proj_ref.projection_id,
                )
                .await
                {
                    Ok(_) => {
                        pulled_note =
                            "\n(Candidate diff pulled for preview via flock workspace diff.)";
                    }
                    Err(err) => {
                        tracing::warn!(
                            projection_id = %proj_ref.projection_id,
                            task_id = %task.id,
                            error = %err,
                            "best-effort candidate pull failed on remote needs_review report"
                        );
                    }
                }
            }
            if let Some((detail, updated_task, _)) = state.store.transition_attempt_with_findings(
                &task.id,
                Some(task.attempt),
                allowed_from,
                GoalTaskStatus::NeedsReview,
                summary_opt,
                None,
                verify_opt.clone(),
                true,
                "needs_review",
                &format!("Remote task [{}] moved to needs_review", task.key),
                now_unix_ms(),
                findings.as_deref(),
            )? {
                emit_goal_attention(
                    state,
                    &detail,
                    Some(&updated_task),
                    "needs_review",
                    &format!(
                        "Task [{}] \"{}\" awaiting review{}{pulled_note}",
                        updated_task.key,
                        updated_task.title,
                        verify_opt
                            .as_deref()
                            .map(|v| format!(":\n{v}"))
                            .unwrap_or_default()
                    ),
                )
                .await;
            }
        }
        GoalTaskStatus::Failed => {
            let mut pulled_note = "";
            if verify_opt.is_some()
                && let Some(ref proj_ref) = task.projection
            {
                match crate::workspace_sync::pull_candidate_for_projection(
                    state,
                    &proj_ref.projection_id,
                )
                .await
                {
                    Ok(_) => {
                        pulled_note =
                            "\n(Candidate diff pulled for preview via flock workspace diff.)";
                    }
                    Err(err) => {
                        tracing::warn!(
                            projection_id = %proj_ref.projection_id,
                            task_id = %task.id,
                            error = %err,
                            "best-effort candidate pull failed on remote failed verify report"
                        );
                    }
                }
            }
            let err_summary = summary_opt.unwrap_or_else(|| "Remote worker reported failed".to_string());
            if let Some((detail, updated_task, _)) = state.store.transition_attempt_with_findings(
                &task.id,
                Some(task.attempt),
                allowed_from,
                GoalTaskStatus::Failed,
                Some(err_summary.clone()),
                None,
                verify_opt,
                true,
                "failed",
                &format!("Remote worker '{}' reported failed", task.assignee_peer),
                now_unix_ms(),
                findings.as_deref(),
            )? {
                emit_goal_attention(
                    state,
                    &detail,
                    Some(&updated_task),
                    "failed",
                    &format!(
                        "Task [{}] \"{}\" failed: {err_summary}{pulled_note}",
                        updated_task.key, updated_task.title
                    ),
                )
                .await;
            }
        }
        _ => {}
    }
    Ok(())
}

pub async fn handle_remote_task_lease_renew(
    state: &Arc<HubState>,
    remote_id: &str,
    extend_secs: Option<u64>,
) -> Result<()> {
    let task_id = local_task_id(remote_id);
    let Some(task) = state.store.get_goal_task(task_id)? else {
        return Ok(());
    };
    let Some(detail) = state.store.get_goal_detail(&task.goal_id)? else {
        return Ok(());
    };
    if task.status != GoalTaskStatus::Running || !current_remote_attempt(&task, remote_id) {
        return Ok(());
    }
    let secs = extend_secs
        .unwrap_or(detail.goal.lease_timeout_secs)
        .clamp(60, 7200);
    let updated = state.store.renew_attempt_lease(
        &task.goal_id,
        task_id,
        Some(task.attempt),
        secs,
        &task.assignee_peer,
        now_unix_ms(),
    )?;
    state.broadcast_ui(WsUiEvent::GoalUpdated(updated));
    Ok(())
}

pub async fn handle_remote_task_turn_finished(
    state: &Arc<HubState>,
    remote_id: &str,
    session_id: Option<&str>,
    output_text: Option<&str>,
    error_text: Option<&str>,
) {
    let task_id = local_task_id(remote_id);
    let Ok(Some(observed)) = state.store.get_goal_task(task_id) else {
        return;
    };
    let permit = state.hub_inbox.goal_operations.enter(task_id).await;
    let Ok(Some(task)) = state.store.get_goal_task(task_id) else {
        return;
    };
    let failure = error_text.map(str::trim).filter(|s| !s.is_empty());
    if task.attempt != observed.attempt
        || task.status != GoalTaskStatus::Running
        || !accepts_remote_session(&task, remote_id, session_id)
        // A worker can fail before it sends its final result, even after Exited.
        // Ignore ordinary turn ends and never interrupt a verifier already running.
        || task.loop_state.as_ref().is_some_and(|run| {
            run.report.is_some()
                && (!failure.is_some_and(remote_loop::is_terminal_failure)
                    || !matches!(
                        run.phase,
                        flock_core::GoalLoopPhase::Settling | flock_core::GoalLoopPhase::AwaitingWorker
                    ))
        })
    {
        return;
    }
    if let Some(sid) = concrete(session_id)
        && !matches!(
            state.store.record_attempt_binding(task_id, Some(task.attempt), Some(sid), None, None),
            Ok(Some(_))
        )
    {
        return;
    }
    if let Some(err) = failure {
        let _ = fail_dispatched_task_locked(state, &task, err).await;
        return;
    }
    drop(permit);
    finish_task_attempt(state, &task, output_text.unwrap_or("")).await;
}

#[cfg(test)]
mod tests {
    use super::*;
    use flock_store::FlockStore;

    #[tokio::test]
    async fn room_dag_reuses_the_room_and_links_dependencies() {
        use axum::{Json, extract::{Extension, Path, State}, http::HeaderMap};
        use crate::auth::AuthRole;

        let state = HubState::new(FlockStore::open_in_memory().unwrap());
        let workspace = tempfile::tempdir().unwrap();
        let room = state.store.create_room(Some("Plan"), &["dsh".into()], None, None).unwrap();
        let req: CreateGoalRequest = serde_json::from_value(serde_json::json!({
            "title": "DAG", "description": "Plan and review", "workspace_path": workspace.path(),
            "tasks": [
                {"key":"plan", "instruction":"Plan", "assignee_peer":"dsh"},
                {"key":"review", "instruction":"Review", "assignee_peer":"dsh", "blocked_by":["plan"]}
            ]
        })).unwrap();
        let submit = |headers| crate::routes::create_room_goal(
            Path(room.id.clone()), State(state.clone()), Extension(AuthRole::Admin),
            headers, Json(CreateRoomGoalRequest { goal: req.clone(), request_id: None }),
        );
        let mut headers = HeaderMap::new();
        headers.insert("x-flock-peer", "dsh".parse().unwrap());
        assert!(submit(headers).await.is_err());
        let detail = submit(HeaderMap::new()).await.map_err(|err| err.0).unwrap().0;
        assert_eq!(detail.goal.room_id, room.id);
        let plan = detail.tasks.iter().find(|t| t.key == "plan").unwrap();
        let review = detail.tasks.iter().find(|t| t.key == "review").unwrap();
        assert_eq!(review.blocked_by, vec![plan.key.clone()]);
        assert_eq!(state.store.get_room(&room.id).unwrap().unwrap().goal_id, Some(detail.goal.id));
    }

    async fn claim(state: &Arc<HubState>) -> (Goal, GoalTask) {
        let workspace = tempfile::tempdir().unwrap();
        let req = serde_json::from_value(serde_json::json!({
            "title": "Goal dispatch",
            "description": "Exercise worker lifecycle",
            "workspace_path": workspace.path(),
            "lease_timeout_secs": 60,
            "tasks": [{"key": "job", "instruction": "Check", "assignee_peer": "dsh"}]
        }))
        .unwrap();
        validate_and_create_goal(state, &CallerIdentity::Human, req)
            .await
            .unwrap();
        let (goal, task, _) = state
            .store
            .claim_next_ready_tasks(now_unix_ms(), 1)
            .unwrap()
            .pop()
            .unwrap();
        (goal, task)
    }

    fn report(status: GoalTaskStatus, session: Option<&str>) -> GoalTaskReportRequest {
        GoalTaskReportRequest {
            handoff: None,
            status,
            summary: Some("worker result".into()),
            question: None,
            session_id: session.map(str::to_owned),
            from_peer: None,
        }
    }

    #[tokio::test]
    async fn resumed_turn_accepts_missing_session_but_rejects_a_different_worker() {
        let state = HubState::new(FlockStore::open_in_memory().unwrap());
        let (goal, task) = claim(&state).await;
        let worker = CallerIdentity::Peer(task.assignee_peer.clone());
        state
            .store
            .set_goal_pause_state(&goal.id, true, now_unix_ms())
            .unwrap();
        state
            .store
            .set_goal_pause_state(&goal.id, false, now_unix_ms())
            .unwrap();
        let (_, next, _) = state
            .store
            .claim_next_ready_tasks(now_unix_ms(), 1)
            .unwrap()
            .pop()
            .unwrap();
        assert_eq!(next.attempt, 2);
        state
            .store
            .record_attempt_binding(&task.id, Some(2), Some("current"), None, None)
            .unwrap()
            .unwrap();
        assert!(
            handle_task_report(
                &state,
                &worker,
                &task.id,
                report(GoalTaskStatus::Done, Some("previous"))
            )
            .await
            .is_err()
        );
        handle_task_turn_finished(&state, &task.id, "worker output").await;
        assert!(state.store.is_turn_end_review(&task.id).unwrap());
        let done = handle_task_report(
            &state,
            &worker,
            &task.id,
            report(GoalTaskStatus::Done, None),
        )
        .await
        .unwrap();
        assert_eq!(done.tasks[0].worker_session_id.as_deref(), Some("current"));
        assert_eq!(done.goal.status, GoalStatus::Completed);
    }

    #[tokio::test]
    async fn remote_answer_keeps_the_original_or_retried_handle_for_renew_and_report() {
        for retry in [false, true] {
            let state = HubState::new(FlockStore::open_in_memory().unwrap());
            let (goal, task) = claim(&state).await;
            let id = &task.id;
            let remote = if retry {
                fail_dispatched_task(&state, &task, "retry").await.unwrap();
                state.store.retry_task(&goal.id, id, now_unix_ms()).unwrap();
                state
                    .store
                    .claim_next_ready_tasks(now_unix_ms(), 1)
                    .unwrap();
                let remote = format!("{id}-attempt-2");
                state
                    .store
                    .record_attempt_binding(id, Some(2), None, None, Some(&remote))
                    .unwrap()
                    .unwrap();
                remote
            } else {
                id.clone()
            };
            handle_remote_task_report(
                &state,
                &remote,
                GoalTaskStatus::NeedsInput,
                None,
                Some("Which?".into()),
                None,
                None,
            )
            .await
            .unwrap();
            let (_, next, claimed) = state
                .store
                .answer_needs_input_task(&goal.id, id, "first", now_unix_ms())
                .unwrap();
            assert!(claimed);
            let wrong = if retry {
                id.clone()
            } else {
                format!("{id}-attempt-2")
            };
            handle_remote_task_lease_renew(&state, &wrong, Some(1200))
                .await
                .unwrap();
            handle_remote_task_turn_finished(&state, &wrong, None, None, Some("late")).await;
            assert_eq!(state.store.get_goal_task(id).unwrap().unwrap(), next);
            handle_remote_task_lease_renew(&state, &remote, Some(600))
                .await
                .unwrap();
            assert!(
                state
                    .store
                    .get_goal_task(id)
                    .unwrap()
                    .unwrap()
                    .lease_expires_at
                    > next.lease_expires_at
            );
            handle_remote_task_turn_finished(&state, &remote, None, Some("output"), None).await;
            assert!(state.store.is_turn_end_review(id).unwrap());
            handle_remote_task_report(
                &state,
                &remote,
                GoalTaskStatus::Done,
                None,
                None,
                None,
                Some("current".into()),
            )
            .await
            .unwrap();
            assert_eq!(
                state.store.get_goal_task(id).unwrap().unwrap().status,
                GoalTaskStatus::Done
            );
        }
    }

    #[tokio::test]
    async fn retry_allows_cli_report_before_dispatch_returns_and_sessionless_renewal() {
        let state = HubState::new(FlockStore::open_in_memory().unwrap());
        let (goal, task) = claim(&state).await;
        let worker = CallerIdentity::Peer(task.assignee_peer.clone());
        handle_task_report(
            &state,
            &worker,
            &task.id,
            report(GoalTaskStatus::Failed, Some("first")),
        )
        .await
        .unwrap();
        state
            .store
            .retry_task(&goal.id, &task.id, now_unix_ms())
            .unwrap();
        let (_, next, _) = state
            .store
            .claim_next_ready_tasks(now_unix_ms(), 1)
            .unwrap()
            .pop()
            .unwrap();
        assert_eq!(next.attempt, 2);
        assert_eq!(next.worker_session_id, None);
        let renew = GoalControlRequest {
            action: "renew_lease".into(),
            task_id: Some(task.id.clone()),
            text: Some("600".into()),
            from_peer: None,
        };
        let renewed = handle_goal_control(&state, &worker, &goal.id, renew)
            .await
            .unwrap();
        assert!(renewed.tasks[0].lease_expires_at > next.lease_expires_at);
        let done = handle_task_report(
            &state,
            &worker,
            &task.id,
            report(GoalTaskStatus::Done, Some("second")),
        )
        .await
        .unwrap();
        assert_eq!(done.goal.status, GoalStatus::Completed);
        assert_eq!(done.tasks[0].worker_session_id.as_deref(), Some("second"));
    }

    enum TestAdapter {
        Busy(Arc<tokio::sync::Notify>),
        Panic,
        PauseDuringDelivery(FlockStore),
    }

    #[async_trait::async_trait]
    impl flock_core::HarnessRuntimeAdapter for TestAdapter {
        fn kind(&self) -> HarnessKind {
            HarnessKind::DshDesktop
        }
        fn capabilities(&self) -> flock_core::AdapterCapabilities {
            Default::default()
        }
        async fn is_online(&self, _: &PeerProfile) -> bool {
            true
        }
        async fn list_sessions(
            &self,
            _: &PeerProfile,
            _: &flock_core::SessionFilter,
        ) -> Result<Vec<flock_core::SessionRef>> {
            Ok(vec![])
        }
        async fn resolve_auto_session(
            &self,
            _: &PeerProfile,
            _: &flock_core::AdapterRoutingContext,
        ) -> Result<Option<String>> {
            Ok(None)
        }
        async fn refresh_session_states(
            &self,
            _: &PeerProfile,
            _: &[String],
        ) -> Result<Vec<flock_core::SessionRef>> {
            Ok(vec![])
        }
        async fn is_session_idle(&self, _: &PeerProfile, _: &str) -> Result<bool> {
            Ok(true)
        }
        async fn dispatch(
            &self,
            req: flock_core::AdapterDispatchRequest,
        ) -> Result<flock_core::AdapterDispatchOutcome> {
            let delivered = match self {
                Self::Panic => panic!("dispatch panic"),
                Self::Busy(busy) => {
                    busy.notify_one();
                    false
                }
                Self::PauseDuringDelivery(store) => {
                    let goal = store.get_goal_by_room(&req.room_id)?.unwrap().goal;
                    store.control_goal_tree_mark_only(&goal.id, "pause", None, now_unix_ms())?;
                    true
                }
            };
            Ok(flock_core::AdapterDispatchOutcome {
                actual_session_id: String::new(),
                channel: "gui".into(),
                delivered,
                defer_reason: (!delivered).then(|| "session is busy".into()),
                direct_reply: None,
                token_usage: None,
            })
        }
    }

    fn with_adapter(adapter: impl FnOnce(FlockStore) -> TestAdapter) -> Arc<HubState> {
        let mut state = HubState::new(FlockStore::open_in_memory().unwrap());
        let adapter = adapter(state.store.clone());
        Arc::get_mut(&mut state)
            .unwrap()
            .runtime_adapters
            .insert(HarnessKind::DshDesktop, Arc::new(adapter));
        state
    }

    #[tokio::test]
    async fn answer_does_not_rebind_another_tasks_room_session() {
        check_unbound_answer(false).await;
    }

    #[tokio::test]
    async fn answer_after_retry_does_not_rebind_a_previous_room_session() {
        check_unbound_answer(true).await;
    }

    async fn check_unbound_answer(retry: bool) {
        let busy = Arc::new(tokio::sync::Notify::new());
        let state = with_adapter(|_| TestAdapter::Busy(busy.clone()));
        let (goal, task) = claim(&state).await;
        let worker = CallerIdentity::Peer(task.assignee_peer.clone());
        state.record_active_room_peer_session(&goal.room_id, &task.assignee_peer, "old");
        if retry {
            fail_dispatched_task(&state, &task, "retry").await.unwrap();
            state
                .store
                .retry_task(&goal.id, &task.id, now_unix_ms())
                .unwrap();
            state
                .store
                .claim_next_ready_tasks(now_unix_ms(), 1)
                .unwrap();
        }
        let asked = handle_task_report(
            &state,
            &worker,
            &task.id,
            report(GoalTaskStatus::NeedsInput, None),
        )
        .await
        .unwrap();
        assert!(asked.tasks[0].worker_session_id.is_none());
        handle_goal_control(
            &state,
            &CallerIdentity::Human,
            &goal.id,
            GoalControlRequest {
                action: "answer".into(),
                task_id: Some(task.id.clone()),
                text: Some("continue".into()),
                from_peer: None,
            },
        )
        .await
        .unwrap();
        tokio::time::timeout(Duration::from_secs(5), busy.notified())
            .await
            .unwrap();
        let done = handle_task_report(
            &state,
            &worker,
            &task.id,
            report(GoalTaskStatus::Done, Some("current")),
        )
        .await
        .unwrap();
        assert_eq!(done.tasks[0].attempt, if retry { 3 } else { 2 });
        assert_eq!(done.goal.status, GoalStatus::Completed);
    }

    #[tokio::test]
    async fn delivery_racing_pause_still_requires_shutdown_confirmation() {
        let state = with_adapter(TestAdapter::PauseDuringDelivery);
        let (goal, task) = claim(&state).await;
        spawn_tracked_task_dispatch(state.clone(), goal, task.clone(), vec![]);
        let mut done = state.active_goal_dispatches.lock().unwrap()[&task.id]
            .done_rx
            .clone();
        tokio::time::timeout(Duration::from_secs(5), done.changed())
            .await
            .unwrap()
            .unwrap();
        // The pause snapshot predates the runtime's successful return.
        assert!(
            stop_and_release(&state, std::slice::from_ref(&task))
                .await
                .is_err()
        );
        assert!(
            state
                .store
                .find_held_lock_by_task(&task.id)
                .unwrap()
                .is_some()
        );
        recover_stopped_task_locks(&state, i64::MAX).await.unwrap();
        assert!(
            state
                .store
                .find_held_lock_by_task(&task.id)
                .unwrap()
                .is_none()
        );
    }

    #[tokio::test]
    async fn busy_dispatch_can_pause_without_a_submitted_delivery() {
        let busy = Arc::new(tokio::sync::Notify::new());
        let state = with_adapter(|_| TestAdapter::Busy(busy.clone()));
        let (goal, task) = claim(&state).await;
        spawn_tracked_task_dispatch(state.clone(), goal, task.clone(), vec![]);
        tokio::time::timeout(Duration::from_secs(5), busy.notified())
            .await
            .unwrap();
        assert!(
            state
                .store
                .get_goal_task(&task.id)
                .unwrap()
                .unwrap()
                .delivery_id
                .is_none()
        );
        let (_, stopping) = state
            .store
            .control_goal_tree_mark_only(&task.goal_id, "pause", None, now_unix_ms())
            .unwrap();
        stop_and_release(&state, &stopping).await.unwrap();
        assert!(
            state
                .store
                .find_held_lock_by_task(&task.id)
                .unwrap()
                .is_none()
        );
    }

    #[tokio::test]
    async fn panicking_dispatch_marks_review_and_releases_its_lock() {
        let state = with_adapter(|_| TestAdapter::Panic);
        let (goal, task) = claim(&state).await;
        spawn_tracked_task_dispatch(state.clone(), goal, task.clone(), vec![]);
        let mut done = state.active_goal_dispatches.lock().unwrap()[&task.id]
            .done_rx
            .clone();
        // A panic during an adapter call closes the channel without acknowledgement.
        tokio::time::timeout(Duration::from_secs(5), done.changed())
            .await
            .unwrap()
            .unwrap_err();
        let stopped = state.store.get_goal_task(&task.id).unwrap().unwrap();
        assert_eq!(stopped.status, GoalTaskStatus::NeedsReview);
        assert!(
            state
                .store
                .find_held_lock_by_task(&task.id)
                .unwrap()
                .is_none()
        );
        assert!(
            !state
                .active_goal_dispatches
                .lock()
                .unwrap()
                .contains_key(&task.id)
        );
        state
            .store
            .retry_task(&task.goal_id, &task.id, now_unix_ms())
            .unwrap();
    }

    #[tokio::test]
    async fn unconfirmed_shutdown_retains_lock_until_recovery_and_unblocks_controls() {
        for action in ["pause", "cancel", "retry", "approve"] {
            let state = HubState::new(FlockStore::open_in_memory().unwrap());
            let (goal, task) = claim(&state).await;
            let store = &state.store;
            store
                .record_attempt_binding(&task.id, Some(task.attempt), None, None, Some("submitted"))
                .unwrap()
                .unwrap();
            let now = task.lease_expires_at.unwrap();
            let stopping = match action {
                "pause" | "cancel" => {
                    store
                        .control_goal_tree_mark_only(&goal.id, action, None, now)
                        .unwrap()
                        .1
                }
                _ => vec![
                    store
                        .expire_stale_leases_mark_only(now)
                        .unwrap()
                        .pop()
                        .unwrap()
                        .1,
                ],
            };
            assert!(stop_and_release(&state, &stopping).await.is_err());
            recover_stopped_task_locks(&state, now + SHUTDOWN_GRACE_MS - 1)
                .await
                .unwrap();
            assert!(store.find_held_lock_by_task(&task.id).unwrap().is_some());
            recover_stopped_task_locks(&state, now + SHUTDOWN_GRACE_MS)
                .await
                .unwrap();
            assert!(store.find_held_lock_by_task(&task.id).unwrap().is_none());
            let detail = store.get_goal_detail(&goal.id).unwrap().unwrap();
            assert!(
                detail
                    .recent_events
                    .iter()
                    .any(|e| e.kind == "shutdown_unconfirmed")
            );
            match action {
                "pause" => {
                    store
                        .control_goal_tree_mark_only(&goal.id, "resume", None, now)
                        .unwrap();
                    let (_, next, _) = store.claim_next_ready_tasks(now, 1).unwrap().pop().unwrap();
                    assert_eq!(next.attempt, 2);
                    recover_stopped_task_locks(&state, i64::MAX).await.unwrap();
                    assert!(store.find_held_lock_by_task(&task.id).unwrap().is_some());
                }
                "cancel" => assert!(store.delete_goal(&goal.id).unwrap().is_some()),
                "retry" => assert_eq!(
                    store.retry_task(&goal.id, &task.id, now).unwrap().tasks[0].status,
                    GoalTaskStatus::Pending
                ),
                "approve" => assert_eq!(
                    store
                        .approve_goal_or_task(&goal.id, Some(&task.id), now)
                        .unwrap()
                        .goal
                        .status,
                    GoalStatus::Completed
                ),
                _ => unreachable!(),
            }
        }
    }
}
