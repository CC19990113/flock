//! Pure helpers for evaluating AI handoffs. Nothing here initiates a delivery.

use std::collections::{HashMap, HashSet};
use std::ops::Range;

use flock_core::{PeerEndpoint, PeerProfile, Room, normalize_peer_alias};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum BodyPhase {
    Streaming,
    Final,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Mention<'a> {
    /// Original spelling without the leading `@`.
    pub token: &'a str,
    /// Byte range of the entire mention, including `@`, in the unmodified body.
    pub span: Range<usize>,
}

/// Scan a complete final body. Streaming fragments are never actionable.
pub fn extract_mentions(body: &str, phase: BodyPhase) -> Vec<Mention<'_>> {
    if phase != BodyPhase::Final {
        return Vec::new();
    }

    let mut mentions = Vec::new();
    let mut fence = None;
    let mut inline_ticks = 0;
    let mut offset = 0;
    for line in body.split_inclusive('\n') {
        let base = offset;
        offset += line.len();
        let trimmed = line.trim_start();
        if let Some((marker, width)) = fence {
            let rest = trimmed.trim_start_matches(marker);
            if trimmed.len() - rest.len() >= width && rest.trim().is_empty() {
                fence = None;
            }
            continue;
        }
        let content = strip_list_markers(trimmed);
        if content.starts_with('>') {
            continue;
        }
        if inline_ticks == 0
            && let Some(marker @ ('`' | '~')) = content.chars().next()
        {
            let width = content.len() - content.trim_start_matches(marker).len();
            if width >= 3 {
                fence = Some((marker, width));
                continue;
            }
        }

        // Only an equally long run closes inline code. Leave an unclosed
        // span opaque across lines, even when it contains shorter runs.
        let mut cursor = 0;
        while let Some(index) = line[cursor..].find('`') {
            let at = cursor + index;
            if inline_ticks == 0 {
                scan_text(&line[cursor..at], base + cursor, &mut mentions);
                let escapes = line[..at].bytes().rev().take_while(|&b| b == b'\\').count();
                if escapes % 2 == 1 {
                    cursor = at + 1;
                    continue;
                }
            }
            let width = line[at..].len() - line[at..].trim_start_matches('`').len();
            if inline_ticks == 0 {
                inline_ticks = width;
            } else if inline_ticks == width {
                inline_ticks = 0;
            }
            cursor = at + width;
        }
        if inline_ticks == 0 {
            scan_text(&line[cursor..], base + cursor, &mut mentions);
        }
    }
    mentions
}

// Lists can introduce quotes or fenced blocks on the same line.
fn strip_list_markers(mut text: &str) -> &str {
    while let Some((marker, rest)) = text.split_once(char::is_whitespace) {
        let ordered = marker
            .strip_suffix(['.', ')'])
            .is_some_and(|number| !number.is_empty() && number.bytes().all(|b| b.is_ascii_digit()));
        if !ordered && !matches!(marker, "-" | "+" | "*") {
            break;
        }
        text = rest.trim_start();
    }
    text
}

fn scan_text<'a>(text: &'a str, offset: usize, mentions: &mut Vec<Mention<'a>>) {
    // Check the whole word before trimming punctuation. A path or URL can
    // contain what looks like a delimited mention (for example, "/(@dev)").
    let mut start = offset;
    let boundary = |c: char| c.is_whitespace() || "，、。；：！？（【“‘".contains(c);
    for raw in text.split_inclusive(boundary) {
        let base = start;
        start += raw.len();
        if !raw.contains('@') || raw.contains(['/', '\\']) {
            continue;
        }
        let mut pos = base;
        for part in raw.split_inclusive([',', ';']) {
            let word = part.trim_start_matches(['(', '[', '{', '"', '\'']);
            let at = pos + part.len() - word.len();
            pos += part.len();
            let Some(tail) = word.strip_prefix('@') else {
                continue;
            };
            let token = tail.trim_end_matches(|c| boundary(c) || ".,;:!?)]}）】”’\"'".contains(c));
            if !token.is_empty()
                && token
                    .chars()
                    .all(|c| c.is_alphanumeric() || "-_.".contains(c))
            {
                mentions.push(Mention {
                    token,
                    span: at..at + 1 + token.len(),
                });
            }
        }
    }
}

/// A caller-provided room snapshot. All membership and policy sets use
/// canonical profile IDs, never aliases, session IDs, or endpoint URLs.
pub struct RoomContext<'a> {
    pub room: &'a Room,
    pub peers: &'a [PeerProfile],
    pub sender_id: &'a str,
    pub paused_ids: &'a HashSet<String>,
    /// Non-local seats whose remote identity the caller has already mapped.
    pub mapped_remote_ids: &'a HashSet<String>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Candidate {
    pub peer_id: String,
}

fn reserved_target(name: &str) -> bool {
    ["everyone", "all", "human"]
        .iter()
        .any(|id| name.eq_ignore_ascii_case(id))
}

/// Resolve peer IDs and aliases only within the room, in first-mention order.
pub fn resolve_candidates(mentions: &[Mention<'_>], context: &RoomContext<'_>) -> Vec<Candidate> {
    let members: HashSet<_> = context.room.members.iter().collect();
    // None means multiple owners. Index before applying eligibility rules:
    // pausing one owner must never silently redirect a shared name.
    let mut names: HashMap<String, Option<&PeerProfile>> = HashMap::new();
    for peer in context.peers.iter().filter(|p| members.contains(&p.id)) {
        for name in std::iter::once(&peer.id).chain(&peer.aliases) {
            if let Some(key) = normalize_peer_alias(name) {
                let owner = names.entry(key).or_insert(Some(peer));
                if owner.is_some_and(|other| other.id != peer.id) {
                    *owner = None;
                }
            }
        }
    }

    let mut seen = HashSet::new();
    let mut candidates = Vec::new();
    for mention in mentions {
        let Some(key) = normalize_peer_alias(mention.token) else {
            continue;
        };
        if reserved_target(&key) {
            continue;
        }
        if let Some(Some(peer)) = names.get(&key)
            && !reserved_target(&peer.id)
            && peer.id != context.sender_id
            && peer.permissions.can_be_called
            && !context.paused_ids.contains(&peer.id)
            && (matches!(peer.endpoint, PeerEndpoint::Local)
                || context.mapped_remote_ids.contains(&peer.id))
            && seen.insert(&peer.id)
        {
            candidates.push(Candidate {
                peer_id: peer.id.clone(),
            });
        }
    }
    candidates
}

/// Source-independent identity shared by explicit tools and body mentions.
#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub struct HandoffKey {
    room_id: String,
    turn_id: String,
    target_peer: String,
    purpose: String,
}

impl HandoffKey {
    /// Supply the same (room ID, turn ID), canonical target ID and purpose
    /// for both sources. Each component is compared verbatim.
    pub fn new((room_id, turn_id): (&str, &str), canonical_target: &str, purpose: &str) -> Self {
        Self {
            room_id: room_id.to_owned(),
            turn_id: turn_id.to_owned(),
            target_peer: canonical_target.to_owned(),
            purpose: purpose.to_owned(),
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct BudgetLimits {
    pub max_depth: u32,
    pub max_hops: u32,
    pub max_elapsed_ms: u64,
    pub max_active_turns: u32,
    pub max_member_concurrency: u32,
}

/// Current request usage before admitting the proposed handoff.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct BudgetUsage {
    pub depth: u32,
    pub hops: u32,
    pub elapsed_ms: u64,
    pub active_turns: u32,
    /// Concurrent work already in flight for this target member.
    pub member_in_flight: u32,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum BudgetExceeded {
    Depth,
    Hops,
    Elapsed,
    ActiveTurns,
    MemberConcurrency,
}

/// Return the first exhausted budget in declaration order. Each counter
/// needs room for one more unit. Time expires at elapsed_ms >= max_elapsed_ms.
/// Direct comparisons reject zero limits and never increment a full counter.
pub fn evaluate_budget(limits: &BudgetLimits, usage: &BudgetUsage) -> Result<(), BudgetExceeded> {
    if usage.depth >= limits.max_depth {
        Err(BudgetExceeded::Depth)
    } else if usage.hops >= limits.max_hops {
        Err(BudgetExceeded::Hops)
    } else if usage.elapsed_ms >= limits.max_elapsed_ms {
        Err(BudgetExceeded::Elapsed)
    } else if usage.active_turns >= limits.max_active_turns {
        Err(BudgetExceeded::ActiveTurns)
    } else if usage.member_in_flight >= limits.max_member_concurrency {
        Err(BudgetExceeded::MemberConcurrency)
    } else {
        Ok(())
    }
}

/// Local automatic deliveries are bounded even if both peers allow long chains.
/// Explicit tools retain their own routing policy.
pub(crate) fn local_limits(sender: &PeerProfile, target: &PeerProfile) -> BudgetLimits {
    BudgetLimits {
        max_depth: 8,
        max_hops: sender.permissions.max_autonomous_hops.min(target.permissions.max_autonomous_hops),
        max_elapsed_ms: 15 * 60 * 1000,
        max_active_turns: 8,
        max_member_concurrency: 1,
    }
}
