use crate::{
    handoff::{BodyPhase, extract_mentions},
    queue::ChannelPlan,
    state::HubState,
};
use flock_core::{
    Attachment, FlockError, PeerEndpoint, Result, SessionStrategy, TargetRoute,
    normalize_peer_alias,
};
use flock_store::FlockStore;
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::Arc,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum HumanReplyStrategy {
    #[default]
    Single,
    All,
    MentionOnly,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HumanMessageRequest {
    pub op_id: String,
    pub content: String,
    #[serde(default)]
    pub targets: Vec<String>,
    #[serde(default)]
    pub reply_to: Option<String>,
    #[serde(default)]
    pub reply_strategy: HumanReplyStrategy,
    #[serde(default)]
    pub attachments: Option<Vec<Attachment>>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct HumanTargetPlan {
    pub targets: Vec<TargetRoute>,
    pub reply_strategy: HumanReplyStrategy,
    pub mentioned_peers: Vec<String>,
    pub quoted_peer: Option<String>,
    pub fingerprint: String,
}

fn invalid(message: impl Into<String>) -> FlockError {
    FlockError::InvalidRequest(message.into())
}

/// HTTP adds channel and preview information without changing legacy Rust callers.
#[derive(Debug, Deserialize, Serialize)]
pub struct HumanChannelMessageRequest {
    #[serde(flatten)]
    pub message: HumanMessageRequest,
    #[serde(default)]
    pub channel_id: Option<String>,
    #[serde(default)]
    pub channel_peers: Option<Vec<String>>,
    #[serde(default)]
    pub routes: Vec<TargetRoute>,
    #[serde(default, skip_serializing)]
    pub preview_fingerprint: Option<String>,
    #[serde(default)]
    pub supplement_request_id: Option<String>,
}

impl HumanChannelMessageRequest {
    // A retry must be independent of subsequent room edits and allocation of a
    // draft channel ID. Only the confirmation token is excluded from the input.
    pub fn operation_fingerprint(&self, room_id: &str) -> Result<String> {
        fingerprint(&(room_id, self))
    }

    /// PR 71 stored the serialized resolved plan for main-channel operations.
    /// A request with any additional routing instruction cannot be that retry.
    pub fn matches_legacy_operation(&self, store: &FlockStore, room_id: &str, prior: &str) -> bool {
        prior.starts_with('{')
            && self.channel_id.as_deref().is_none_or(|id| id == "main")
            && self.channel_peers.is_none()
            && self.routes.is_empty()
            && self.supplement_request_id.is_none()
            && resolve_human_targets(store, Some(room_id), &self.message)
                .is_ok_and(|plan| plan.fingerprint == prior)
    }
}

fn fingerprint(input: &impl Serialize) -> Result<String> {
    Ok(blake3::hash(&serde_json::to_vec(input)?)
        .to_hex()
        .to_string())
}

pub struct HumanChannelPlan {
    pub confirmation: flock_store::room_requests::HumanConfirmation,
    pub channel_peers: Vec<String>,
    pub plan: HumanTargetPlan,
    pub channel_id: Option<String>,
    pub workspaces: BTreeMap<String, Option<String>>,
}

fn mention_names(store: &FlockStore, content: &str, members: &[String]) -> Result<Vec<String>> {
    let peers = store.list_peers()?;
    let mut names = Vec::new();
    for mention in extract_mentions(content, BodyPhase::Final) {
        let name = mention.token;
        let key = normalize_peer_alias(name);
        let mut matches = peers
            .iter()
            .filter(|peer| members.is_empty() || members.contains(&peer.id))
            .filter(|peer| {
                std::iter::once(&peer.id)
                    .chain(&peer.aliases)
                    .any(|alias| normalize_peer_alias(alias) == key)
            });
        let owner = matches.next();
        if matches.next().is_some() {
            return Err(invalid(format!("ambiguous @mention '{name}'")));
        }
        names.push(owner.map_or_else(|| name.to_owned(), |peer| peer.id.clone()));
    }
    Ok(names)
}

fn canonical_target(
    store: &FlockStore,
    raw: &str,
    room_id: Option<&str>,
    members: &[String],
) -> Result<String> {
    let trimmed = raw.trim().trim_start_matches('@');
    if trimmed.is_empty() || normalize_peer_alias(trimmed).as_deref() == Some("human") {
        return Err(invalid("human target must name a non-human peer"));
    }
    let peer = store
        .resolve_peer(trimmed)?
        .ok_or_else(|| FlockError::NotFound(format!("unknown target peer '{trimmed}'")))?;
    if !peer.permissions.can_be_called {
        return Err(FlockError::PermissionDenied(format!(
            "target peer '{}' has can_be_called=false",
            peer.id
        )));
    }
    if room_id.is_some() && !members.iter().any(|member| member == &peer.id) {
        return Err(invalid(format!(
            "target peer '{}' is not a member of this room",
            peer.id
        )));
    }
    Ok(peer.id)
}

fn canonical_set(
    store: &FlockStore,
    raw: impl IntoIterator<Item = impl AsRef<str>>,
    room_id: Option<&str>,
    members: &[String],
) -> Result<BTreeSet<String>> {
    raw.into_iter()
        .map(|value| canonical_target(store, value.as_ref(), room_id, members))
        .collect()
}

fn room_members(store: &FlockStore, room_id: Option<&str>) -> Result<Vec<String>> {
    let Some(room_id) = room_id.map(str::trim).filter(|id| !id.is_empty()) else {
        return Ok(Vec::new());
    };
    let room = store
        .get_room(room_id)?
        .ok_or_else(|| FlockError::NotFound(format!("unknown room '{room_id}'")))?;
    Ok(room.members)
}

pub fn resolve_human_targets(
    store: &FlockStore,
    room_id: Option<&str>,
    request: &HumanMessageRequest,
) -> Result<HumanTargetPlan> {
    let members = room_members(store, room_id)?;
    resolve_scoped_targets(store, room_id, request, &members)
}

fn resolve_scoped_targets(
    store: &FlockStore,
    room_id: Option<&str>,
    request: &HumanMessageRequest,
    members: &[String],
) -> Result<HumanTargetPlan> {
    if request.content.trim().is_empty()
        && request
            .attachments
            .as_ref()
            .is_none_or(|attachments| attachments.is_empty())
    {
        return Err(invalid("message content cannot be empty"));
    }
    if request.op_id.trim().is_empty() {
        return Err(invalid("op_id cannot be empty"));
    }

    let explicit = canonical_set(store, &request.targets, room_id, members)?;
    let mentioned = canonical_set(
        store,
        mention_names(store, &request.content, members)?,
        room_id,
        members,
    )?;

    let quoted_peer = if let Some(reply_to) = request.reply_to.as_deref() {
        let room_id = room_id.ok_or_else(|| invalid("reply_to requires a room"))?;
        let message = store
            .get_message(reply_to.trim())?
            .filter(|message| message.room_id == room_id)
            .ok_or_else(|| invalid("reply_to must identify a message in this room"))?;
        if normalize_peer_alias(&message.from_peer).as_deref() == Some("human") {
            None
        } else {
            Some(canonical_target(
                store,
                &message.from_peer,
                Some(room_id),
                members,
            )?)
        }
    } else {
        None
    };
    let quoted = quoted_peer.iter().cloned().collect::<BTreeSet<_>>();

    let mut selected: Option<(&str, BTreeSet<String>)> = None;
    for (source, candidates) in [
        ("explicit targets", explicit.clone()),
        ("mentions", mentioned.clone()),
        ("quoted author", quoted.clone()),
    ] {
        if candidates.is_empty() {
            continue;
        }
        if let Some((previous_source, previous)) = selected.as_ref()
            && previous != &candidates
        {
            return Err(invalid(format!(
                "conflicting human target sources: {previous_source} and {source}"
            )));
        }
        selected = Some((source, candidates));
    }

    if request.reply_strategy == HumanReplyStrategy::MentionOnly && mentioned.is_empty() {
        return Err(invalid("mention_only requires at least one @mention"));
    }

    let selected = selected.map(|(_, set)| set).unwrap_or_else(|| {
        members
            .iter()
            .filter_map(|member| canonical_target(store, member, room_id, members).ok())
            .collect()
    });
    let selected = if selected.is_empty() && room_id.is_none() {
        return Err(invalid(
            "a new room requires at least one explicit human target",
        ));
    } else {
        selected
    };

    if selected.is_empty() {
        return Err(invalid("room has no eligible human target"));
    }
    if request.reply_strategy == HumanReplyStrategy::Single && selected.len() != 1 {
        return Err(invalid(
            "single reply strategy requires exactly one human target",
        ));
    }
    if request.reply_strategy == HumanReplyStrategy::MentionOnly && selected != mentioned {
        return Err(invalid("mention_only target set must match @mentions"));
    }

    let targets: Vec<_> = selected
        .iter()
        .map(|peer_id| TargetRoute {
            peer_id: peer_id.clone(),
            session_strategy: SessionStrategy::Auto,
            model: None,
        })
        .collect();
    let fingerprint = serde_json::to_string(&json!({
        "room_id": room_id,
        "content": request.content,
        "reply_to": request.reply_to,
        "reply_strategy": request.reply_strategy,
        "targets": targets,
        "attachments": request.attachments,
    }))?;

    Ok(HumanTargetPlan {
        targets,
        reply_strategy: request.reply_strategy,
        mentioned_peers: mentioned.into_iter().collect(),
        quoted_peer,
        fingerprint,
    })
}

/// Resolve against the same channel key used by queue publication. No channel
/// or message rows are allocated during preview.
pub async fn resolve_human_channel(
    state: &Arc<HubState>,
    room_id: &str,
    input: &HumanChannelMessageRequest,
) -> Result<HumanChannelPlan> {
    let store = &state.store;
    let room = crate::routes::lookup_room(state, room_id)?;
    if room.archived {
        return Err(FlockError::Conflict("the room is archived".into()));
    }
    let mut request = input.message.clone();
    let mut selected_channel = input.channel_id.as_deref();
    let supplement;
    let mut recipients = BTreeMap::new();
    if let Some(request_id) = input.supplement_request_id.as_deref() {
        let original = store
            .get_channel_message(room_id, request_id)?
            .filter(|m| m.message.from_peer == "human")
            .ok_or_else(|| invalid("supplement requires a human request in this room"))?;
        if !store
            .room_request(room_id, request_id)?
            .is_some_and(|r| r.request_id == request_id)
        {
            return Err(invalid("supplement requires an attributed request"));
        }
        if store.request_is_stopped(request_id)? {
            return Err(FlockError::Conflict("this request has been stopped".into()));
        }
        if selected_channel.is_some_and(|id| id != original.channel_id) {
            return Err(invalid("supplement must remain in the original channel"));
        }
        supplement = original.channel_id;
        selected_channel = Some(&supplement);
        for delivery in store.list_deliveries_for_message(request_id)? {
            recipients.insert(delivery.target_peer.clone(), delivery);
        }
        if recipients.is_empty() {
            return Err(invalid("no original targets to supplement"));
        }
        if request.targets.is_empty() && request.reply_strategy != HumanReplyStrategy::MentionOnly {
            request.targets = recipients.keys().cloned().collect();
            if request.targets.len() > 1 {
                request.reply_strategy = HumanReplyStrategy::All;
            }
        }
    }
    let channel = ChannelPlan::resolve(
        state,
        Some(room_id),
        request.reply_to.as_deref(),
        selected_channel,
        input.channel_peers.as_deref(),
    )
    .await?;
    if let Some(names) = &input.channel_peers {
        for name in names {
            if normalize_peer_alias(name).as_deref() != Some("human") {
                canonical_target(store, name, Some(room_id), &room.members)?;
            }
        }
    }
    let mut members = Vec::new();
    for member in &room.members {
        if normalize_peer_alias(member).as_deref() != Some("human")
            && channel.includes_member(state, member)?
        {
            members.push(member.clone());
        }
    }
    members.sort_unstable();
    let mut plan = resolve_scoped_targets(store, Some(room_id), &request, &members)?;
    let mut routes = BTreeMap::new();
    for route in &input.routes {
        let id = canonical_target(store, &route.peer_id, Some(room_id), &room.members)?;
        if routes.insert(id, route).is_some() {
            return Err(invalid("duplicate route for the same target"));
        }
    }
    let mut workspaces = BTreeMap::new();
    let mut bindings = Vec::new();
    let mut confirmed = Vec::new();
    for target in &mut plan.targets {
        let id = &target.peer_id;
        let peer = store
            .get_peer(id)?
            .ok_or_else(|| invalid("unknown target"))?;
        if !channel.is_main() && !matches!(peer.endpoint, PeerEndpoint::Local) {
            return Err(invalid(
                "channel delivery requires a channel-aware remote transport",
            ));
        }
        if matches!(peer.endpoint, PeerEndpoint::CloudPull { .. })
            && !room.cloud_opt_in_peers.contains(id)
        {
            return Err(FlockError::PermissionDenied(format!(
                "room has not opted in for cloud peer '{id}'"
            )));
        }
        if let Some(route) = routes.get(id) {
            target.session_strategy = route.session_strategy.clone();
            target.model = route.model.clone();
        }
        let mut original_workspace = None;
        if input.supplement_request_id.is_some() {
            let prior = recipients
                .get(id)
                .ok_or_else(|| invalid("supplement target was not in original request"))?;
            if matches!(peer.endpoint, PeerEndpoint::Local) {
                original_workspace = match &prior.session_strategy {
                    SessionStrategy::New { cwd, .. } => cwd.clone(),
                    _ => store.delivery_workspace(prior)?,
                };
            }
            if let Some(sid) = prior
                .target_session
                .as_deref()
                .filter(|s| !s.trim().is_empty() && !flock_core::is_new_session_key(s))
            {
                target.session_strategy = SessionStrategy::Existing {
                    session_id: sid.to_owned(),
                    fallback_to_new: false,
                };
            } else {
                target.session_strategy = prior.session_strategy.clone();
            }
            target.model = prior.model.clone();
        } else {
            target.model = flock_core::validate_model_override(
                target
                    .model
                    .as_ref()
                    .or_else(|| room.peer_models.get(id))
                    .map(String::as_str),
            )?;
        }
        let member_tree = store.peer_worktree_id(room_id, id)?;
        let tree = member_tree.as_ref().or(room.worktree_id.as_ref());
        if tree.is_none()
            && matches!(target.session_strategy, SessionStrategy::Auto)
            && let Some(parent) = request.reply_to.as_deref()
            && let Some(message) = store.get_message(parent)?
            && let Some(sid) =
                crate::queue::cross_room_reply_session(state, &peer, room_id, &message).await?
        {
            target.session_strategy = SessionStrategy::Existing {
                session_id: sid,
                fallback_to_new: false,
            };
        }
        // Freeze a known Auto route or a legacy cwd-less New reply before preview.
        // An explicit worktree takes precedence over historical affinity.
        if tree.is_none()
            && (matches!(target.session_strategy, SessionStrategy::Auto)
                || matches!(&target.session_strategy, SessionStrategy::New { cwd, .. }
                    if cwd.as_deref().is_none_or(|path| path.trim().is_empty())))
            && let Some(sid) = crate::queue::resolve_initial_session(
                state,
                &peer,
                &target.session_strategy,
                room_id,
                request.reply_to.as_deref(),
                ("human", None),
                room.default_cwd.as_deref(),
            )
            .await?
        {
            target.session_strategy = SessionStrategy::Existing {
                session_id: sid,
                fallback_to_new: false,
            };
        }
        if let Some(tree) = tree {
            // An explicit checkout stays explicit even when its path happens
            // to equal the room default. Only fill an omitted path.
            match &mut target.session_strategy {
                SessionStrategy::New { cwd, .. }
                    if cwd.as_deref().is_none_or(|path| path.trim().is_empty()) =>
                {
                    *cwd = Some(crate::worktrees::linked_record(state, tree).await?.path);
                }
                SessionStrategy::Auto => {
                    target.session_strategy = SessionStrategy::New {
                        title: None,
                        cwd: Some(crate::worktrees::linked_record(state, tree).await?.path),
                    };
                }
                _ => {}
            }
        }
        // A confirmed push that needs a new session must keep the displayed
        // checkout through queue delays. Pull-only Auto stays claimable by its
        // qualified listener and does not acquire a synthetic new-session key.
        if let Some(cwd) = room.default_cwd.as_deref()
            && tree.is_none()
            && matches!(peer.endpoint, PeerEndpoint::Local)
            && peer.permissions.allow_new_session
            && !matches!(target.session_strategy, SessionStrategy::Existing { .. })
            && (peer.permissions.dispatch_preference == flock_core::DispatchPreference::CliOnly
                || state.can_peer_push_inbound(&peer).await)
        {
            match &mut target.session_strategy {
                SessionStrategy::Auto => {
                    target.session_strategy = SessionStrategy::New {
                        title: None,
                        cwd: Some(cwd.to_owned()),
                    };
                }
                SessionStrategy::New { cwd: path, .. }
                    if path.as_deref().is_none_or(|s| s.trim().is_empty()) =>
                {
                    *path = Some(cwd.to_owned());
                }
                _ => {}
            }
        }
        crate::queue::validate_local_checkout(&peer, &mut target.session_strategy)?;
        let workspace = match &mut target.session_strategy {
            SessionStrategy::Existing {
                session_id,
                fallback_to_new,
            } => {
                *session_id = session_id.trim().to_owned();
                *fallback_to_new = false;
                if session_id.is_empty()
                    || flock_core::is_new_session_key(session_id)
                    || !peer.permissions.allow_reuse_session
                {
                    return Err(invalid(format!(
                        "invalid or unavailable existing session for '{id}'"
                    )));
                }
                store
                    .get_session(id, session_id)?
                    .and_then(|s| s.workspace_path)
            }
            SessionStrategy::New {
                cwd: Some(path), ..
            } if !path.trim().is_empty() => Some(path.clone()),
            _ => {
                if let Some(tree) = tree {
                    Some(crate::worktrees::linked_record(state, tree).await?.path)
                } else {
                    room.default_cwd.clone()
                }
            }
        };
        if let Some(original) = original_workspace.filter(|p| !flock_core::is_scratch_workspace(p))
            && !workspace
                .as_deref()
                .is_some_and(|p| flock_core::workspace_paths_match(p, &original))
        {
            return Err(FlockError::Conflict(format!(
                "the original workspace for '{id}' is unavailable, restore it before supplementing"
            )));
        }
        if matches!(target.session_strategy, SessionStrategy::New { .. })
            && !peer.permissions.allow_new_session
        {
            return Err(invalid(format!("new sessions are disabled for '{id}'")));
        }
        bindings.push(json!([
            id,
            peer.harness_kind,
            peer.endpoint,
            peer.permissions,
            tree,
            room.peer_sessions.get(id)
        ]));
        confirmed.push(flock_store::room_requests::ConfirmedTarget {
            peer,
            route: target.clone(),
            member_worktree: member_tree,
            workspace: workspace.clone(),
        });
        workspaces.insert(id.clone(), workspace);
    }
    plan.fingerprint = fingerprint(&(
        input.operation_fingerprint(room_id)?,
        &room.members,
        &room.default_cwd,
        &room.authority_hub_id,
        room.authority_epoch,
        &members,
        &plan.targets,
        &bindings,
        &workspaces,
    ))?;
    Ok(HumanChannelPlan {
        confirmation: flock_store::room_requests::HumanConfirmation { room, targets: confirmed },
        channel_peers: if channel.is_main() {
            Vec::new()
        } else {
            members
        },
        plan,
        channel_id: channel.id,
        workspaces,
    })
}
