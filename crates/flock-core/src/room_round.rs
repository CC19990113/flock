//! A round is identified by a room, root, topic and *unordered* participant set.
use crate::{FlockError, Result};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RoomRoundStatus {
    Open,
    Closed,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RoomRound {
    pub round_id: String,
    pub room_id: String,
    pub root_id: String,
    pub topic: String,
    pub canonical_participants_json: String,
    pub coordinator_peer: String,
    pub status: RoomRoundStatus,
    pub authority_epoch: u64,
    pub created_at: i64,
    pub updated_at: i64,
}

/// Preserve the node namespace and tuple boundaries, including for IDs containing
/// punctuation. Sorting happens on the trimmed IDs, not their JSON encodings.
/// Node IDs are opaque here: callers resolve aliases only in their own namespace.
pub fn canonicalize_participants<N: AsRef<str>, P: AsRef<str>>(
    participants: &[(N, P)],
) -> Result<String> {
    let mut unique = BTreeSet::new();
    for (node, peer) in participants {
        let pair = (node.as_ref().trim(), peer.as_ref().trim());
        if pair.0.is_empty() || pair.1.is_empty() {
            return Err(FlockError::InvalidRequest(
                "round participants require non-empty node_id and peer_id".into(),
            ));
        }
        unique.insert(pair);
    }
    if unique.is_empty() {
        return Err(FlockError::InvalidRequest(
            "a round requires at least one participant".into(),
        ));
    }
    Ok(serde_json::to_string(&unique)?)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum RoomRoundDenial {
    #[error(
        "only human or the round coordinator may publish a summary or close the round; other peers are proposal-only"
    )]
    ProposalOnly,
    #[error("room round is closed")]
    Closed,
    #[error("stale authority_epoch: expected {expected}, current {current}")]
    StaleEpoch { expected: u64, current: u64 },
    #[error("cannot close round: authority_epoch exhausted")]
    EpochExhausted,
}

/// Shared authority check for summary publication and explicit closure.
pub fn validate_round_authority(
    round: &RoomRound,
    caller_peer: &str,
    expected_authority_epoch: u64,
) -> std::result::Result<(), RoomRoundDenial> {
    if caller_peer != "human" && caller_peer != round.coordinator_peer {
        return Err(RoomRoundDenial::ProposalOnly);
    }
    if round.status != RoomRoundStatus::Open {
        return Err(RoomRoundDenial::Closed);
    }
    if expected_authority_epoch != round.authority_epoch {
        return Err(RoomRoundDenial::StaleEpoch {
            expected: expected_authority_epoch,
            current: round.authority_epoch,
        });
    }
    Ok(())
}

pub fn can_publish_summary_with_epoch(
    round: &RoomRound,
    caller_peer: &str,
    expected_authority_epoch: u64,
) -> bool {
    validate_round_authority(round, caller_peer, expected_authority_epoch).is_ok()
}

/// Eligibility only. A write must also check the writer's observed epoch.
pub fn can_publish_summary(round: &RoomRound, caller_peer: &str) -> bool {
    can_publish_summary_with_epoch(round, caller_peer, round.authority_epoch)
}
