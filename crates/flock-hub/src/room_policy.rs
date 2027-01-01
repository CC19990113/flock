use flock_core::{
    Attachment, FlockError, Result, SessionStrategy, TargetRoute, normalize_peer_alias,
};
use flock_store::FlockStore;
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::collections::BTreeSet;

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

fn mention_names(content: &str) -> Vec<String> {
    let mut names = Vec::new();
    let mut chars = content.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch != '@' {
            continue;
        }
        let mut name = String::new();
        while let Some(next) = chars.peek().copied() {
            if next.is_ascii_alphanumeric() || matches!(next, '_' | '-' | '.') {
                name.push(next);
                chars.next();
            } else {
                break;
            }
        }
        if !name.is_empty() && !names.iter().any(|existing| existing == &name) {
            names.push(name);
        }
    }
    names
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

    let members = room_members(store, room_id)?;
    let explicit = canonical_set(store, &request.targets, room_id, &members)?;
    let mentioned = canonical_set(store, mention_names(&request.content), room_id, &members)?;

    let quoted_peer = if let Some(reply_to) = request.reply_to.as_deref() {
        let room_id = room_id.ok_or_else(|| invalid("reply_to requires a room"))?;
        let message = store
            .get_message(reply_to.trim())?
            .filter(|message| message.room_id == room_id)
            .ok_or_else(|| invalid("reply_to must identify a message in this room"))?;
        Some(canonical_target(store, &message.from_peer, Some(room_id), &members)?)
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
            .filter_map(|member| canonical_target(store, member, room_id, &members).ok())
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
