//! Stable room-local channels. A room's main channel is not a member set.

use crate::{FlockError, Result};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;

pub const MAIN_CHANNEL_ID: &str = "main";

/// Authority-allocated IDs are opaque ASCII, including on federation links.
pub fn valid_subset_channel_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 64
        && !id.eq_ignore_ascii_case(MAIN_CHANNEL_ID)
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
}

pub fn canonical_channel_key(participants: &[ChannelParticipant]) -> Result<String> {
    Ok(RoomChannelKey::new(participants)?.0)
}

/// `(stable node ID, canonical peer ID)`. The originating hub must resolve
/// aliases first; a display name or a routed `machine:peer` is not a peer ID.
pub type ChannelParticipant = (String, String);

/// A non-empty, canonical subset key. Keep the encoding private so callers
/// cannot pass an arbitrary JSON string (or the main channel) to the store.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RoomChannelKey(String);

impl RoomChannelKey {
    pub fn new(participants: &[ChannelParticipant]) -> Result<Self> {
        Self::encode(participants, false)
    }

    pub fn including_human(participants: &[ChannelParticipant]) -> Result<Self> {
        Self::encode(participants, true)
    }

    pub fn as_json(&self) -> &str {
        &self.0
    }

    fn encode(participants: &[ChannelParticipant], include_human: bool) -> Result<Self> {
        // Rust str ordering is lexicographic UTF-8 byte order. Compare the two
        // components before JSON escaping, never a joined or rendered label.
        let mut pairs = BTreeSet::new();
        for (node, peer) in participants {
            if [node, peer].iter().any(|id| {
                id.is_empty()
                    || id.contains('\u{feff}')
                    || id.chars().any(|c| c.is_whitespace() || c.is_control())
            }) || peer.starts_with('@')
                || peer.contains(':')
                || peer.eq_ignore_ascii_case("all")
            {
                return Err(FlockError::InvalidRequest(
                    "channel participants require a stable node ID and canonical peer ID".into(),
                ));
            }
            let peer = if peer.eq_ignore_ascii_case("human") {
                if !include_human {
                    continue;
                }
                "human"
            } else {
                peer.as_str()
            };
            pairs.insert((node.as_str(), peer));
        }
        if pairs.is_empty() {
            return Err(FlockError::InvalidRequest(
                "a subset channel requires at least one participant".into(),
            ));
        }
        Ok(Self(serde_json::to_string(&pairs)?))
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RoomChannel {
    pub room_id: String,
    pub channel_id: String,
    /// Compact JSON array of pairs, or `[]` for the built-in main channel.
    pub canonical_key_json: String,
    pub display_label: String,
    pub created_by: String,
    pub created_at: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RoomChannelSummary {
    #[serde(flatten)]
    pub channel: RoomChannel,
    pub message_count: usize,
    pub last_at: Option<i64>,
}
