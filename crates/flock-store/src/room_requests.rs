//! Durable room request lineage. Only a live publication may assert ownership.
//! Imports and low-level legacy writes intentionally have no guessed request.
use super::{
    AWAITING_DISPATCH_START, DELIVERY_COLUMNS, FlockStore, HandoffSnapshot, room_pause_key,
    row_to_delivery, stop_request_key,
};
use flock_core::{ChatMessage, DeliveryRecord, DeliveryStatus, FlockError, Result, now_unix_ms};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params, params_from_iter};
use serde::Serialize;
use std::collections::HashMap;

#[derive(Debug, Default, Clone, Copy)]
pub struct RequestOrigin<'a> {
    /// The explicit Human action. A quote by itself is always a fresh request.
    pub supplement_request_id: Option<&'a str>,
    /// A trusted source delivery is required even when the new channel has no parent.
    pub parent_message_id: Option<&'a str>,
    pub local_node_id: Option<&'a str>,
    pub round_topic: Option<&'a str>,
    pub purpose: Option<&'a str>,
    /// Only populated by the Hub after resolving a Human confirmation.
    pub confirmation: Option<&'a HumanConfirmation>,
    /// Legacy sends with omitted targets expand the room before async routing.
    pub broadcast_room: Option<&'a flock_core::Room>,
}

pub(super) fn verify_broadcast_on(
    conn: &Connection,
    expected: &flock_core::Room,
    deliveries: &[DeliveryRecord],
) -> Result<()> {
    let changed = || FlockError::Conflict("broadcast membership or workspace changed".into());
    let room = FlockStore::get_room_on(conn, &expected.id)?.ok_or_else(changed)?;
    if room.archived
        || room.members != expected.members
        || room.default_cwd != expected.default_cwd
        || room.worktree_id != expected.worktree_id
        || room.peer_sessions != expected.peer_sessions
    {
        return Err(changed());
    }
    for d in deliveries {
        let peer = FlockStore::get_peer_on(conn, &d.target_peer)?.ok_or_else(changed)?;
        if !matches!(peer.endpoint, flock_core::PeerEndpoint::Local) {
            continue;
        }
        let member_path = match FlockStore::peer_worktree_id_on(conn, &room.id, &d.target_peer)? {
            Some(id) => Some(
                conn.query_row("SELECT path FROM worktrees WHERE id=?1", [id], |row| {
                    row.get::<_, String>(0)
                })
                .optional()
                .map_err(storage)?
                .ok_or_else(changed)?,
            ),
            None => None,
        };
        let project = member_path.as_deref().or(room.default_cwd.as_deref());
        if let Some(expected) = project.filter(|p| !flock_core::is_scratch_workspace(p)) {
            let actual = match &d.session_strategy {
                flock_core::SessionStrategy::Existing { session_id, .. } => {
                    FlockStore::get_session_on(conn, &d.target_peer, session_id)?
                        .and_then(|s| s.workspace_path)
                }
                flock_core::SessionStrategy::New { cwd, .. } => cwd.clone(),
                flock_core::SessionStrategy::Auto => None,
            };
            if !actual
                .as_deref()
                .is_some_and(|p| flock_core::workspace_paths_match(p, expected))
            {
                return Err(changed());
            }
        }
    }
    Ok(())
}

#[derive(Debug, Clone)]
pub struct HumanConfirmation {
    pub room: flock_core::Room,
    pub targets: Vec<ConfirmedTarget>,
}

#[derive(Debug, Clone)]
pub struct ConfirmedTarget {
    pub peer: flock_core::PeerProfile,
    pub route: flock_core::TargetRoute,
    pub member_worktree: Option<String>,
    pub workspace: Option<String>,
}

impl HumanConfirmation {
    /// Run inside the publication transaction, after any idempotent replay
    /// but before allocating a channel. No adapter calls or async gaps here.
    pub(super) fn verify_on(
        &self,
        conn: &Connection,
        msg: &ChatMessage,
        deliveries: &[DeliveryRecord],
    ) -> Result<()> {
        let changed = || FlockError::Conflict(
            "room membership or binding changed, preview the message again".into(),
        );
        let expected = &self.room;
        let room = FlockStore::get_room_on(conn, &msg.room_id)?.ok_or_else(changed)?;
        if msg.from_peer != "human"
            || expected.id != room.id
            || expected.members != room.members
            || expected.default_cwd != room.default_cwd
            || expected.worktree_id != room.worktree_id
            || expected.peer_sessions != room.peer_sessions
            || expected.peer_models != room.peer_models
            || expected.cloud_opt_in_peers != room.cloud_opt_in_peers
            || expected.authority_hub_id != room.authority_hub_id
            || expected.authority_epoch != room.authority_epoch
            || expected.archived != room.archived
            || self.targets.len() != deliveries.len()
        {
            return Err(changed());
        }
        for (target, delivery) in self.targets.iter().zip(deliveries) {
            let id = &target.peer.id;
            let peer = FlockStore::get_peer_on(conn, id)?.ok_or_else(changed)?;
            if delivery.target_peer != *id
                || delivery.session_strategy != target.route.session_strategy
                || delivery.model != target.route.model
                || peer.endpoint != target.peer.endpoint
                || peer.permissions != target.peer.permissions
                || peer.harness_kind != target.peer.harness_kind
                || peer.aliases != target.peer.aliases
                || FlockStore::peer_worktree_id_on(conn, &room.id, id)? != target.member_worktree
            {
                return Err(changed());
            }
            if let flock_core::SessionStrategy::Existing { session_id, .. } = &target.route.session_strategy {
                let workspace = FlockStore::get_session_on(conn, id, session_id)?
                    .and_then(|session| session.workspace_path);
                if delivery.target_session.as_ref() != Some(session_id) || workspace != target.workspace {
                    return Err(changed());
                }
            } else if delivery.target_session.is_some() {
                // An unresolved Auto must not gain a concrete session after preview.
                return Err(changed());
            }
        }
        Ok(())
    }
}

/// A request is named by its first persisted message. Every target's turn is
/// named by its delivery, with retries versioned by delivery.attempts. Leave
/// turn_id empty on multi-target questions until a specific member responds.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RoomRequest {
    pub request_id: String,
    pub root_request_id: String,
    pub source_message_id: Option<String>,
    pub turn_id: Option<String>,
    pub parent_turn_id: Option<String>,
    pub return_channel_id: String,
    pub return_message_id: String,
    pub return_peer: String,
    pub return_session: Option<String>,
    pub request_stopped: bool,
    pub round_id: Option<String>,
    pub round_authority_epoch: Option<u64>,
    pub purpose: Option<String>,
}

fn storage(err: rusqlite::Error) -> FlockError {
    FlockError::Storage(err.to_string())
}

pub(crate) fn init_room_requests_schema(conn: &Connection) -> Result<()> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS room_message_requests (
            message_id TEXT PRIMARY KEY REFERENCES messages(id) ON DELETE CASCADE,
            room_id TEXT NOT NULL REFERENCES rooms(id) ON DELETE CASCADE,
            request_id TEXT NOT NULL,
            root_request_id TEXT NOT NULL,
            source_message_id TEXT,
            turn_id TEXT,
            parent_turn_id TEXT,
            return_channel_id TEXT NOT NULL,
            return_message_id TEXT NOT NULL,
            return_peer TEXT NOT NULL,
            return_session TEXT,
            depth INTEGER NOT NULL,
            round_id TEXT,
            round_authority_epoch INTEGER,
            purpose TEXT
        );
        CREATE INDEX IF NOT EXISTS idx_request_source
            ON room_message_requests(source_message_id);
        CREATE INDEX IF NOT EXISTS idx_request_root
            ON room_message_requests(room_id, root_request_id);",
    )
    .map_err(storage)?;
    FlockStore::ensure_column_exists(conn, "room_message_requests", "round_id", "TEXT")?;
    FlockStore::ensure_column_exists(conn, "room_message_requests", "purpose", "TEXT")?;
    FlockStore::ensure_column_exists(
        conn,
        "room_message_requests",
        "round_authority_epoch",
        "INTEGER",
    )
}

const SELECT_REQUEST: &str = "SELECT request_id, root_request_id, source_message_id,
    turn_id, parent_turn_id, return_channel_id, return_message_id, return_peer, return_session,
    EXISTS(SELECT 1 FROM meta WHERE key = 'stop_request:' || message_id), message_id, depth,
    round_id, round_authority_epoch, purpose
    FROM room_message_requests WHERE room_id = ?1";

fn read_request(row: &rusqlite::Row<'_>) -> rusqlite::Result<RoomRequest> {
    Ok(RoomRequest {
        request_id: row.get(0)?,
        root_request_id: row.get(1)?,
        source_message_id: row.get(2)?,
        turn_id: row.get(3)?,
        parent_turn_id: row.get(4)?,
        return_channel_id: row.get(5)?,
        return_message_id: row.get(6)?,
        return_peer: row.get(7)?,
        return_session: row.get(8)?,
        request_stopped: row.get(9)?,
        round_id: row.get(12)?,
        round_authority_epoch: row.get(13)?,
        purpose: row.get(14)?,
    })
}

fn request_on(conn: &Connection, room: &str, id: &str) -> Result<Option<(RoomRequest, u32)>> {
    conn.query_row(
        &format!("{SELECT_REQUEST} AND message_id = ?2"),
        params![room, id],
        |row| Ok((read_request(row)?, row.get(11)?)),
    )
    .optional()
    .map_err(storage)
}

impl FlockStore {
    pub fn room_request(&self, room_id: &str, message_id: &str) -> Result<Option<RoomRequest>> {
        let conn = self.lock_conn()?;
        Ok(request_on(&conn, room_id, message_id)?.map(|(r, _)| r))
    }

    /// A child answer delivered to the original coordinator resumes its
    /// immediately enclosing turn. Never infer a session from proximity.
    pub fn continuation_parent(
        &self,
        room_id: &str,
        message_id: &str,
        actor: &str,
        session: Option<&str>,
    ) -> Result<Option<String>> {
        let Some(session) = session.filter(|s| !s.trim().is_empty() && !flock_core::is_new_session_key(s)) else {
            return Ok(None);
        };
        let conn = self.lock_conn()?;
        conn.query_row(
            "WITH replies AS (
                 SELECT r.message_id, r.room_id, r.root_request_id, r.return_message_id,
                        r.parent_turn_id, r.return_peer, r.return_session, r.turn_id, r.source_message_id
                 FROM room_message_requests r
                 WHERE r.room_id=?1 AND r.message_id=?2 AND r.request_id<>r.message_id
                   AND r.request_id<>r.root_request_id AND r.purpose IN ('answer','final')
                 UNION ALL
                 SELECT r.message_id, r.room_id, r.root_request_id, q.return_message_id,
                        q.parent_turn_id, rr.return_peer, rr.return_session, rr.source_delivery_id, r.source_message_id
                 FROM room_message_requests r
                 JOIN room_returns rr ON rr.message_id=r.message_id AND rr.source_delivery_id=r.parent_turn_id
                 JOIN room_message_requests q ON q.message_id=r.source_message_id AND q.room_id=r.room_id
                    AND q.root_request_id=r.root_request_id AND q.return_peer=rr.return_peer
                    AND q.return_session=rr.return_session
                 WHERE r.room_id=?1 AND r.message_id=?2 AND r.purpose='handoff'
             )
             SELECT r.return_message_id FROM replies r
             JOIN room_message_requests p ON p.message_id=r.return_message_id
                 AND p.room_id=r.room_id AND p.root_request_id=r.root_request_id
             JOIN deliveries original ON original.id=r.parent_turn_id
                 AND original.message_id=p.message_id AND original.room_id=p.room_id
                 AND original.target_peer=r.return_peer AND original.target_session=r.return_session
             JOIN deliveries resumed ON resumed.message_id=r.message_id AND resumed.room_id=r.room_id
                 AND resumed.target_peer=r.return_peer AND resumed.target_session=r.return_session
             JOIN messages m ON m.id=r.message_id AND m.room_id=r.room_id
             JOIN deliveries child ON child.id=r.turn_id AND child.room_id=r.room_id
                 AND child.message_id=r.source_message_id AND child.target_peer=m.from_peer
                 AND child.target_session=m.from_session
             WHERE r.return_peer=?3 AND r.return_session=?4
               AND NOT EXISTS (SELECT 1 FROM meta WHERE key='stop_request:' || r.source_message_id)",
            params![room_id, message_id, actor, session],
            |row| row.get(0),
        ).optional().map_err(storage)
    }

    pub fn room_requests_for_messages(
        &self,
        room_id: &str,
        message_ids: &[String],
    ) -> Result<HashMap<String, RoomRequest>> {
        let conn = self.lock_conn()?;
        let mut result = HashMap::new();
        for ids in message_ids.chunks(500) {
            let placeholders = vec!["?"; ids.len()].join(",");
            let mut stmt = conn
                .prepare(&format!(
                    "{SELECT_REQUEST} AND message_id IN ({placeholders})"
                ))
                .map_err(storage)?;
            let args = std::iter::once(room_id).chain(ids.iter().map(String::as_str));
            let rows = stmt
                .query_map(params_from_iter(args), |r| {
                    Ok((r.get(10)?, read_request(r)?))
                })
                .map_err(storage)?;
            for row in rows {
                let (id, request) = row.map_err(storage)?;
                result.insert(id, request);
            }
        }
        Ok(result)
    }
}

fn single_turn(deliveries: &[DeliveryRecord]) -> Option<String> {
    let mut actions = deliveries.iter().filter(|d| d.target_peer != "human");
    let first = actions.next()?;
    actions.next().is_none().then(|| first.id.clone())
}

pub(crate) fn source_turn(
    conn: &Connection,
    msg: &ChatMessage,
    parent: &str,
) -> Result<Option<DeliveryRecord>> {
    let mut matches = FlockStore::deliveries_for_message_on(conn, parent)?
        .into_iter()
        .filter(|d| {
            d.room_id == msg.room_id
                && d.target_peer == msg.from_peer
                && d.target_session
                    .as_ref()
                    .is_none_or(|s| Some(s) == msg.from_session.as_ref())
        });
    let result = matches.next();
    Ok(if matches.next().is_none() {
        result
    } else {
        None
    })
}

fn root(msg: &ChatMessage, channel: &str, deliveries: &[DeliveryRecord]) -> RoomRequest {
    RoomRequest {
        request_id: msg.id.clone(),
        root_request_id: msg.id.clone(),
        source_message_id: None,
        turn_id: single_turn(deliveries),
        parent_turn_id: None,
        return_channel_id: channel.to_owned(),
        return_message_id: msg.id.clone(),
        return_peer: msg.from_peer.clone(),
        return_session: msg.from_session.clone(),
        request_stopped: false,
        round_id: None,
        round_authority_epoch: None,
        purpose: None,
    }
}

/// Must run before commit under the same writer lock as channel allocation,
/// delivery insertion and op_id. Only evidence from this room may be used.
pub(crate) fn record_request_on(
    conn: &Connection,
    msg: &ChatMessage,
    channel: &str,
    deliveries: &[DeliveryRecord],
    origin: &RequestOrigin<'_>,
) -> Result<()> {
    let explicit = origin.parent_message_id;
    let human = msg.from_peer == "human";
    let actionable = deliveries.iter().any(|d| d.target_peer != "human");
    let is_final = origin.purpose == Some("final");
    if let Some(purpose) = origin.purpose
        && !matches!(purpose, "message" | "question" | "progress" | "handoff" | "answer" | "final")
    {
        return Err(FlockError::InvalidRequest("unknown or reserved message purpose".into()));
    }
    // A final is a direct reply. The publication transaction validates that
    // reply_to belongs to this channel before recording any return evidence.
    if is_final && (human || msg.reply_to.is_none()) {
        return Err(FlockError::InvalidRequest("final requires a same-channel reply_to".into()));
    }
    if explicit.is_some()
        && (human
            || msg
                .reply_to
                .as_deref()
                .is_some_and(|id| Some(id) != explicit))
    {
        return Err(FlockError::InvalidRequest(
            "invalid parent_message_id".into(),
        ));
    }
    let (r, depth) = if let Some(id) = origin.supplement_request_id {
        let invalid = || {
            FlockError::InvalidRequest(
                "supplement_request_id must be a Human request in the same room and channel".into(),
            )
        };
        let (mut parent, depth) = request_on(conn, &msg.room_id, id)?.ok_or_else(invalid)?;
        if !human
            || parent.request_id != id
            || parent.return_peer != "human"
            || parent.return_channel_id != channel
        {
            return Err(invalid());
        }
        if parent.request_stopped {
            return Err(FlockError::InvalidRequest("request stopped".into()));
        }
        parent.parent_turn_id = parent.turn_id.take();
        parent.turn_id = single_turn(deliveries);
        parent.source_message_id = Some(id.to_owned());
        (parent, depth)
    } else if human {
        (root(msg, channel, deliveries), 0)
    } else if let Some(source) = explicit.or(msg.reply_to.as_deref()) {
        let invalid = || {
            FlockError::InvalidRequest(
                "parent_message_id does not identify this member's turn in the room".into(),
            )
        };
        let Some((mut parent, depth)) = request_on(conn, &msg.room_id, source)? else {
            // Historical quotes carry no evidence. Refuse an asserted transfer.
            return if explicit.is_some() || is_final {
                Err(invalid())
            } else {
                Ok(())
            };
        };
        if parent.request_stopped && actionable {
            return Err(FlockError::InvalidRequest("request stopped".into()));
        }
        let Some(actor) = source_turn(conn, msg, source)? else {
            return if explicit.is_some() || is_final {
                Err(invalid())
            } else {
                Ok(())
            };
        };
        if is_final && (deliveries.len() != 1
            || deliveries[0].target_peer != parent.return_peer
            || (parent.return_peer != "human" && (parent.return_session.is_none()
                || deliveries[0].target_session != parent.return_session))
            || actor.target_session.is_none() || actor.target_session != msg.from_session)
        {
            return Err(FlockError::InvalidRequest("final requires its original session and return destination".into()));
        }
        let child = deliveries.iter().any(|d| {
            d.target_peer != "human"
                && (d.target_peer != parent.return_peer
                    || (parent.return_session.is_some()
                        && d.target_session != parent.return_session))
        });
        if child {
            let source_channel =
                FlockStore::message_channel_on(conn, &msg.room_id, source)?.ok_or_else(invalid)?;
            parent.request_id = msg.id.clone();
            parent.return_channel_id = source_channel;
            parent.return_message_id = source.to_owned();
            parent.return_peer = msg.from_peer.clone();
            parent.return_session = msg.from_session.clone();
            parent.parent_turn_id = Some(actor.id);
            parent.turn_id = single_turn(deliveries);
        } else {
            parent.turn_id = Some(actor.id);
        }
        parent.source_message_id = Some(source.to_owned());
        (parent, depth.saturating_add(1))
    } else if actionable {
        (root(msg, channel, deliveries), 0)
    } else {
        return Ok(());
    };
    let (round_id, round_authority_epoch) =
        super::room_rounds::publication_round_on(conn, msg, deliveries, &r, origin)?;
    let purpose = origin.purpose.unwrap_or(match () {
        _ if msg.from_peer == "system" => "system",
        _ if human && actionable => "question",
        _ if human => "message",
        _ if r.request_id == msg.id && r.source_message_id.is_some() => "handoff",
        _ if r.request_id == msg.id => "question",
        _ => "answer",
    });
    if is_final && let Some(turn_id) = r.turn_id.as_deref() {
        FlockStore::ensure_unique_final_on(conn, &msg.room_id, turn_id, &msg.id)?;
    }
    conn.execute(
        "INSERT INTO room_message_requests (
            message_id, room_id, request_id, root_request_id, source_message_id, turn_id,
            parent_turn_id, return_channel_id, return_message_id, return_peer, return_session, depth,
            round_id, round_authority_epoch, purpose
        ) VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15)",
        params![
            msg.id,
            msg.room_id,
            r.request_id,
            r.root_request_id,
            r.source_message_id,
            r.turn_id,
            r.parent_turn_id,
            r.return_channel_id,
            r.return_message_id,
            r.return_peer,
            r.return_session,
            depth,
            round_id,
            round_authority_epoch,
            purpose
        ],
    )
    .map_err(storage)?;
    if r.request_stopped {
        mark_stopped(conn, &msg.id, now_unix_ms())?;
    }
    Ok(())
}

fn mark_stopped(conn: &Connection, id: &str, now: i64) -> Result<()> {
    // Retain the first stop time. The existing queue and claim CAS gates also
    // read this key, including on #71 databases reopened after an upgrade.
    conn.execute(
        "INSERT OR IGNORE INTO meta(key,value) VALUES (?1,?2)",
        params![stop_request_key(id), now.to_string()],
    )
    .map_err(storage)?;
    Ok(())
}

type StopRows = (Vec<DeliveryRecord>, Vec<DeliveryRecord>);

impl FlockStore {
    pub fn stop_room_request(&self, request_id: &str) -> Result<Option<Vec<DeliveryRecord>>> {
        Ok(self
            .stop_room_request_with_changes(request_id)?
            .map(|(all, _)| all))
    }

    /// The first set includes running and remote targets without claiming to
    /// have terminated them. Only rows in the second set need notifications.
    pub fn stop_room_request_with_changes(&self, request_id: &str) -> Result<Option<StopRows>> {
        self.stop_request_on_lineage(request_id, false)
    }

    pub(super) fn stop_request_on_lineage(
        &self,
        id: &str,
        legacy: bool,
    ) -> Result<Option<StopRows>> {
        let mut conn = self.lock_conn()?;
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(storage)?;
        let result = Self::stop_lineage_on(&tx, id, legacy)?;
        tx.commit().map_err(storage)?;
        Ok(result)
    }

    /// A retry reuses the delivery ID. Retire only the review subtrees
    /// emitted by the old attempt, before any listener can claim their
    /// pending returns for the new one. Other targets and quotes stay live.
    pub(super) fn retire_handoffs_on(
        tx: &Connection,
        prior: &DeliveryRecord,
    ) -> Result<Vec<DeliveryRecord>> {
        let children = tx
            .prepare(
                "SELECT h.message_id FROM room_handoff_sources h
                 JOIN room_message_requests q ON q.message_id=h.message_id AND q.room_id=?3
                 WHERE h.execution_id=?1 AND h.attempt=?2 AND q.request_id=q.message_id
                   AND q.source_message_id IS NOT NULL
                   AND NOT EXISTS (SELECT 1 FROM meta WHERE key='stop_request:' || h.message_id)",
            )
            .and_then(|mut stmt| {
                stmt.query_map(params![prior.id, prior.attempts, prior.room_id], |row| {
                    row.get::<_, String>(0)
                })?
                .collect::<rusqlite::Result<Vec<_>>>()
            })
            .map_err(storage)?;
        let mut retired = Vec::new();
        for id in children {
            if let Some((rows, _)) = Self::stop_lineage_on(tx, &id, false)? {
                retired.extend(rows);
            }
        }
        Ok(retired)
    }

    fn stop_lineage_on(tx: &Connection, id: &str, legacy: bool) -> Result<Option<StopRows>> {
        // Materialize only trusted edges. A new Human quote and an imported
        // row have no source edge, regardless of what reply_to points at.
        let ids = tx
            .prepare(
                "WITH RECURSIVE owned(id,room_id) AS (
                SELECT m.id,m.room_id FROM messages m
                LEFT JOIN room_message_requests r ON m.id=r.message_id
                WHERE m.id=?1 AND (r.request_id=m.id OR ?2)
                UNION
                SELECT r.message_id,r.room_id FROM room_message_requests r JOIN owned p
                ON p.id=r.source_message_id AND p.room_id=r.room_id
            ) SELECT id FROM owned",
            )
            .and_then(|mut stmt| {
                stmt.query_map(params![id, legacy], |row| row.get::<_, String>(0))?
                    .collect::<rusqlite::Result<Vec<_>>>()
            })
            .map_err(storage)?;
        if ids.is_empty() {
            return Ok(None);
        }
        let now = now_unix_ms();
        let cancelled = serde_json::to_string(&DeliveryStatus::Cancelled)?;
        let queued = serde_json::to_string(&DeliveryStatus::Queued)?;
        let waiting = serde_json::to_string(&DeliveryStatus::WaitingIdle)?;
        let debouncing = serde_json::to_string(&DeliveryStatus::Debouncing)?;
        let dispatched = serde_json::to_string(&DeliveryStatus::Dispatched)?;
        let mut stmt = tx
            .prepare(&format!(
                "UPDATE deliveries SET status=?1, debounce_until=NULL, next_retry_at=NULL,
                wait_reason=NULL, lease_until=NULL, updated_at=MAX(updated_at+1,?2)
             WHERE message_id=?3 AND (status IN (?4,?5,?6) OR (status=?7 AND wait_reason=?8))
             RETURNING {DELIVERY_COLUMNS}"
            ))
            .map_err(storage)?;
        let mut all = Vec::new();
        let mut changed = Vec::new();
        for msg in ids {
            mark_stopped(tx, &msg, now)?;
            let rows = stmt
                .query_map(
                    params![
                        cancelled,
                        now,
                        msg,
                        queued,
                        waiting,
                        debouncing,
                        dispatched,
                        AWAITING_DISPATCH_START
                    ],
                    row_to_delivery,
                )
                .map_err(storage)?;
            for row in rows {
                changed.push(row.map_err(storage)?);
            }
            all.extend(Self::deliveries_for_message_on(tx, &msg)?);
        }
        drop(stmt);
        crate::goals::cancel_request_goals_on(tx, id, now)?;
        Ok(Some((all, changed)))
    }
}

pub(super) fn handoff_snapshot_on<'a>(
    conn: &Connection,
    reply: &ChatMessage,
    previous: &'a [String],
) -> Result<HandoffSnapshot<'a>> {
    // Unknown history is observable but cannot launch new automatic work.
    let mut snapshot = HandoffSnapshot {
        previous,
        depth: 0,
        root_at: None,
        stopped: false,
        paused: false,
        in_flight: HashMap::new(),
    };
    let Some(source) = reply.reply_to.as_deref() else {
        return Ok(snapshot);
    };
    let Some((parent, depth)) = request_on(conn, &reply.room_id, source)? else {
        return Ok(snapshot);
    };
    let Some(actor) = source_turn(conn, reply, source)? else {
        return Ok(snapshot);
    };
    snapshot.depth = depth;
    snapshot.stopped = parent.request_stopped;
    (snapshot.root_at, snapshot.paused) = conn
        .query_row(
            "SELECT created_at, EXISTS(SELECT 1 FROM meta WHERE key = ?3 OR
            (key='global_paused' AND value IN ('1','true')))
         FROM messages WHERE id=?1 AND room_id=?2",
            params![
                parent.root_request_id,
                reply.room_id,
                room_pause_key(&reply.room_id)
            ],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .map_err(storage)?;
    let queued = serde_json::to_string(&DeliveryStatus::Queued)?;
    let waiting = serde_json::to_string(&DeliveryStatus::WaitingIdle)?;
    let debouncing = serde_json::to_string(&DeliveryStatus::Debouncing)?;
    let dispatched = serde_json::to_string(&DeliveryStatus::Dispatched)?;
    snapshot.in_flight = conn
        .prepare(
            "SELECT d.target_peer, COUNT(*) FROM deliveries d JOIN room_message_requests r
           ON d.message_id=r.message_id AND d.room_id=r.room_id
         WHERE r.room_id=?1 AND r.root_request_id=?2 AND d.id<>?3
           AND d.status IN (?4,?5,?6,?7)
         GROUP BY d.target_peer",
        )
        .and_then(|mut stmt| {
            stmt.query_map(
                params![
                    reply.room_id,
                    parent.root_request_id,
                    actor.id,
                    queued,
                    waiting,
                    debouncing,
                    dispatched
                ],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )?
            .collect::<rusqlite::Result<_>>()
        })
        .map_err(storage)?;
    Ok(snapshot)
}

/// A distinct origin_delivery_id may add another target to an already
/// published federated message. It cannot be treated as a new request, or
/// reopen stopped work. Legacy history remains unowned.
pub(super) fn extend_federated_request_on(
    conn: &Connection,
    delivery: &DeliveryRecord,
) -> Result<()> {
    let Some((request, _)) = request_on(conn, &delivery.room_id, &delivery.message_id)? else {
        return Ok(());
    };
    if request.request_stopped {
        return Err(FlockError::InvalidRequest("request stopped".into()));
    }
    if request.request_id == delivery.message_id {
        let rows = FlockStore::deliveries_for_message_on(conn, &delivery.message_id)?;
        conn.execute(
            "UPDATE room_message_requests SET turn_id=?1 WHERE message_id=?2 AND room_id=?3",
            params![single_turn(&rows), delivery.message_id, delivery.room_id],
        )
        .map_err(storage)?;
    }
    Ok(())
}
