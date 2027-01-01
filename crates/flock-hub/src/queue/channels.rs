//! Keep channel selection separate from delivery routes. In particular a reply
//! may wake just one participant without changing the conversation's identity.
use crate::state::HubState;
use flock_core::{
    ChannelParticipant, FlockError, MAIN_CHANNEL_ID, PeerEndpoint, PeerProfile, Result,
    RoomChannelKey, SendMessageRequest, SendMessageResponse, normalize_peer_alias,
};
use serde::{Deserialize, Serialize};

#[derive(Debug, Deserialize)]
pub struct ChannelSendRequest {
    #[serde(flatten)]
    pub request: SendMessageRequest,
    #[serde(default)]
    pub channel_id: Option<String>,
    #[serde(default)]
    pub channel_peers: Option<Vec<String>>,
}

impl From<SendMessageRequest> for ChannelSendRequest {
    fn from(request: SendMessageRequest) -> Self {
        Self {
            request,
            channel_id: None,
            channel_peers: None,
        }
    }
}

#[derive(Debug, Serialize)]
pub struct ChannelSendResponse {
    #[serde(flatten)]
    pub response: SendMessageResponse,
    pub channel_id: String,
}

fn participant(state: &HubState, local: &str, peer: PeerProfile) -> Result<ChannelParticipant> {
    match peer.endpoint {
        PeerEndpoint::Local => Ok((local.to_owned(), peer.id)),
        PeerEndpoint::CloudPull {
            node_id: Some(node),
            ..
        } => Ok((node, peer.id)),
        PeerEndpoint::Remote {
            remote_hub_id: Some(hub),
            remote_peer_id: Some(id),
            ..
        } => {
            let node = state
                .store
                .list_remote_hubs()?
                .into_iter()
                .find(|h| h.id == hub)
                .and_then(|h| h.remote_node_id)
                .ok_or_else(|| {
                    FlockError::InvalidRequest("channel peer has no stable remote node_id".into())
                })?;
            Ok((node, id))
        }
        _ => Err(FlockError::InvalidRequest(
            "channel peer lacks a stable node/peer identity".into(),
        )),
    }
}

pub(super) struct ChannelPlan {
    // None means a new explicit set. Do not allocate a row until all routes pass validation.
    pub id: Option<String>,
    participants: Vec<ChannelParticipant>,
    local_node: String,
}

impl ChannelPlan {
    pub async fn resolve(
        state: &HubState,
        room_id: Option<&str>,
        parent: Option<&str>,
        requested: Option<&str>,
        peers: Option<&[String]>,
    ) -> Result<Self> {
        let inherited = if let Some(parent) = parent {
            let invalid = || {
                FlockError::InvalidRequest("reply_to must identify a message in this room".into())
            };
            Some(
                state
                    .store
                    .message_channel_id(room_id.ok_or_else(invalid)?, parent)?
                    .ok_or_else(invalid)?,
            )
        } else {
            None
        };
        if let (Some(explicit), Some(parent)) = (requested, &inherited)
            && explicit != parent
        {
            return Err(FlockError::InvalidRequest(
                "channel_id conflicts with reply_to".into(),
            ));
        }
        let selected = inherited.as_deref().or(requested);
        if selected == Some(MAIN_CHANNEL_ID) || (selected.is_none() && peers.is_none()) {
            if peers.is_some() {
                return Err(FlockError::InvalidRequest(
                    "channel_peers cannot select main".into(),
                ));
            }
            return Ok(Self {
                id: Some(MAIN_CHANNEL_ID.into()),
                participants: vec![],
                local_node: String::new(),
            });
        }

        let local_node = state.federation.config_snapshot().await.node_id;
        let mut participants = Vec::new();
        let key = if let Some(peers) = peers {
            for name in peers {
                if normalize_peer_alias(name).as_deref() == Some("human") {
                    continue;
                }
                let peer = state.store.resolve_peer(name)?.ok_or_else(|| {
                    FlockError::InvalidRequest(format!("unknown channel peer '{name}'"))
                })?;
                participants.push(participant(state, &local_node, peer)?);
            }
            participants.sort_unstable();
            participants.dedup();
            Some(RoomChannelKey::new(&participants)?)
        } else {
            None
        };

        let id = if let Some(id) = selected {
            let invalid = || FlockError::InvalidRequest("unknown channel_id in room".into());
            let channel = state
                .store
                .get_room_channel(room_id.ok_or_else(invalid)?, id)?
                .ok_or_else(invalid)?;
            if key.is_some_and(|k| k.as_json() != channel.canonical_key_json) {
                return Err(FlockError::InvalidRequest(
                    "channel_peers conflicts with channel_id or reply_to".into(),
                ));
            }
            participants = serde_json::from_str(&channel.canonical_key_json)?;
            Some(channel.channel_id)
        } else if let (Some(room), Some(key)) = (room_id, key) {
            state
                .store
                .room_channel_by_key(room, &key)?
                .map(|c| c.channel_id)
        } else {
            None
        };
        Ok(Self {
            id,
            participants,
            local_node,
        })
    }

    /// An empty targets array broadcasts only to the intersection of room members
    /// and this channel, never to every member just because the room is readable.
    pub fn includes_member(&self, state: &HubState, member: &str) -> Result<bool> {
        if self.is_main() {
            return Ok(true);
        }
        let Some(peer) = state.store.resolve_peer(member)? else {
            return Ok(false);
        };
        Ok(self
            .participants
            .contains(&participant(state, &self.local_node, peer)?))
    }

    pub fn is_main(&self) -> bool {
        self.id.as_deref() == Some(MAIN_CHANNEL_ID)
    }

    pub fn ensure(self, state: &HubState, room: &str, from: &str) -> Result<String> {
        if let Some(id) = self.id {
            return Ok(id);
        }
        let label = self
            .participants
            .iter()
            .map(|(_, peer)| peer.as_str())
            .collect::<Vec<_>>()
            .join(", ");
        Ok(state
            .store
            .ensure_room_channel(
                room,
                &RoomChannelKey::new(&self.participants)?,
                &label,
                from,
                flock_store::RoomChannelRole::LocalNode(&self.local_node),
                None,
            )?
            .channel_id)
    }
}
