use crate::{
    FlockStore,
    room_requests::{RequestOrigin, RoomRequest},
};
use flock_core::{
    ChatMessage, DeliveryRecord, FlockError, Result, RoomRound, RoomRoundDenial, RoomRoundStatus,
    canonicalize_participants, now_unix_ms, validate_round_authority,
};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use uuid::Uuid;

const COLUMNS: &str = "round_id, room_id, root_id, topic, canonical_participants_json,
    coordinator_peer, status, authority_epoch, created_at, updated_at";

#[derive(Debug, serde::Serialize)]
pub struct ClaimRoundResult {
    pub round: RoomRound,
    pub created: bool,
}

/// Preserve typed denials up to the HTTP boundary (forbidden vs conflict).
#[derive(Debug, thiserror::Error)]
pub enum RoomRoundWriteError {
    #[error(transparent)]
    Denied(#[from] RoomRoundDenial),
    #[error(transparent)]
    Store(#[from] FlockError),
}

fn storage(err: rusqlite::Error) -> FlockError {
    FlockError::Storage(err.to_string())
}

pub(crate) fn init_room_rounds_schema(conn: &Connection) -> Result<()> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS room_rounds (
            round_id TEXT PRIMARY KEY NOT NULL,
            room_id TEXT NOT NULL REFERENCES rooms(id) ON DELETE CASCADE,
            root_id TEXT NOT NULL,
            topic TEXT NOT NULL,
            canonical_participants_json TEXT NOT NULL,
            coordinator_peer TEXT NOT NULL,
            status TEXT NOT NULL CHECK (status IN ('open', 'closed')),
            authority_epoch INTEGER NOT NULL CHECK (typeof(authority_epoch) = 'integer' AND authority_epoch >= 0),
            created_at INTEGER NOT NULL,
            updated_at INTEGER NOT NULL,
            UNIQUE(room_id, root_id, topic, canonical_participants_json)
        );
        CREATE INDEX IF NOT EXISTS idx_room_rounds_room_created
            ON room_rounds(room_id, created_at DESC, round_id);
        CREATE INDEX IF NOT EXISTS idx_request_round
            ON room_message_requests(room_id, round_id);
        CREATE TABLE IF NOT EXISTS room_summary_authority (
            room_id TEXT PRIMARY KEY NOT NULL REFERENCES rooms(id) ON DELETE CASCADE,
            summary_rev INTEGER NOT NULL,
            room_epoch INTEGER NOT NULL,
            author TEXT NOT NULL,
            round_id TEXT,
            round_epoch INTEGER
        );",
    )
    .map_err(storage)
}

fn map_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<RoomRound> {
    let status = match row.get_ref(6)?.as_str()? {
        "open" => RoomRoundStatus::Open,
        "closed" => RoomRoundStatus::Closed,
        other => {
            return Err(rusqlite::Error::FromSqlConversionFailure(
                6,
                rusqlite::types::Type::Text,
                format!("unknown room round status: {other}").into(),
            ));
        }
    };
    Ok(RoomRound {
        round_id: row.get(0)?,
        room_id: row.get(1)?,
        root_id: row.get(2)?,
        topic: row.get(3)?,
        canonical_participants_json: row.get(4)?,
        coordinator_peer: row.get(5)?,
        status,
        // FromSql<u64> rejects negative or non-integer SQLite values.
        authority_epoch: row.get(7)?,
        created_at: row.get(8)?,
        updated_at: row.get(9)?,
    })
}

fn require_room(conn: &Connection, room_id: &str) -> Result<()> {
    conn.query_row("SELECT 1 FROM rooms WHERE id = ?1", [room_id], |_| Ok(()))
        .optional()
        .map_err(storage)?
        .ok_or_else(|| FlockError::NotFound(format!("unknown room '{room_id}'")))
}

fn find_round(conn: &Connection, room_id: &str, round_id: &str) -> Result<Option<RoomRound>> {
    conn.query_row(
        &format!("SELECT {COLUMNS} FROM room_rounds WHERE room_id = ?1 AND round_id = ?2"),
        params![room_id, round_id],
        map_row,
    )
    .optional()
    .map_err(storage)
}

pub(super) fn authorized_round(
    conn: &Connection,
    room_id: &str,
    round_id: &str,
    caller_peer: &str,
    expected_authority_epoch: Option<u64>,
) -> std::result::Result<RoomRound, RoomRoundWriteError> {
    let round = find_round(conn, room_id, round_id)?
        .ok_or_else(|| FlockError::NotFound(format!("unknown room round '{round_id}'")))?;
    validate_round_authority(
        &round,
        caller_peer,
        expected_authority_epoch.unwrap_or(round.authority_epoch),
    )?;
    Ok(round)
}

/// Publication already owns the SQLite writer. Claim in that transaction so a
/// failed message, delivery or request never leaves an orphan coordinator.
fn claim_on<N: AsRef<str>, P: AsRef<str>>(
    tx: &Connection,
    room_id: &str,
    root_id: &str,
    topic: &str,
    participants: &[(N, P)],
    coordinator_peer: &str,
) -> Result<ClaimRoundResult> {
    let root_id = root_id.trim();
    let topic = topic.trim();
    let coordinator_peer = coordinator_peer.trim();
    if root_id.is_empty() || topic.is_empty() || coordinator_peer.is_empty() {
        return Err(FlockError::InvalidRequest(
            "round requires non-empty root_id, topic and coordinator_peer".into(),
        ));
    }
    if topic.len() > 256 || topic.chars().any(char::is_control) {
        return Err(FlockError::InvalidRequest("invalid round_topic".into()));
    }
    let canonical = canonicalize_participants(participants)?;
    require_room(tx, room_id)?;
    let now = now_unix_ms();
    let created = tx
        .execute(
            "INSERT INTO room_rounds (
                    round_id, room_id, root_id, topic, canonical_participants_json,
                    coordinator_peer, status, authority_epoch, created_at, updated_at
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, 'open', 1, ?7, ?7)
                 ON CONFLICT(room_id, root_id, topic, canonical_participants_json) DO NOTHING",
            params![
                format!("round-{}", Uuid::new_v4()),
                room_id,
                root_id,
                topic,
                canonical,
                coordinator_peer,
                now,
            ],
        )
        .map_err(storage)?
        == 1;
    let round = tx
        .query_row(
            &format!(
                "SELECT {COLUMNS} FROM room_rounds WHERE room_id = ?1 AND root_id = ?2
                     AND topic = ?3 AND canonical_participants_json = ?4"
            ),
            params![room_id, root_id, topic, canonical],
            map_row,
        )
        .map_err(storage)?;
    Ok(ClaimRoundResult { round, created })
}

/// Preserve node-qualified identities. Unknown remote identities cannot be
/// treated as a similarly named local member.
fn participant(conn: &Connection, local: &str, peer: &str) -> Result<Option<(String, String)>> {
    use flock_core::PeerEndpoint;
    let json: Option<String> = conn
        .query_row(
            "SELECT endpoint_json FROM peers WHERE id = ?1",
            [peer],
            |row| row.get(0),
        )
        .optional()
        .map_err(storage)?
        .flatten();
    let endpoint = json
        .as_deref()
        .map(serde_json::from_str)
        .transpose()?
        .unwrap_or_default();
    Ok(match endpoint {
        PeerEndpoint::Local => Some((local.to_owned(), peer.to_owned())),
        PeerEndpoint::CloudPull {
            node_id: Some(node),
            ..
        } => Some((node, peer.to_owned())),
        PeerEndpoint::Remote {
            remote_hub_id: Some(hub),
            remote_peer_id: Some(id),
            ..
        } => {
            let node: Option<String> = conn
                .query_row(
                    "SELECT remote_node_id FROM remote_hubs WHERE id = ?1",
                    [hub],
                    |row| row.get(0),
                )
                .optional()
                .map_err(storage)?
                .flatten();
            node.map(|node| (node, id))
        }
        _ => None,
    })
}

/// Check at publication time, after any asynchronous route planning.
pub(super) fn stale_source_on(conn: &Connection, room_id: &str, message_id: &str) -> Result<bool> {
    conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM room_message_requests q
         LEFT JOIN room_rounds r ON r.room_id=q.room_id AND r.round_id=q.round_id
         WHERE q.room_id=?1 AND q.message_id=?2 AND q.round_id IS NOT NULL
           AND (r.status IS NOT 'open' OR r.authority_epoch IS NOT q.round_authority_epoch))",
        params![room_id, message_id],
        |row| row.get(0),
    )
    .map_err(storage)
}

/// A return or a late result keeps the observed epoch of its question. Only a
/// new, directed question in an opted-in room can acquire coordination. The
/// root and source turn have already been verified by record_request_on.
pub(super) fn publication_round_on(
    conn: &Connection,
    msg: &ChatMessage,
    deliveries: &[DeliveryRecord],
    request: &RoomRequest,
    origin: &RequestOrigin<'_>,
) -> Result<(Option<String>, Option<u64>)> {
    let inherited = (request.round_id.clone(), request.round_authority_epoch);
    if request.request_id != msg.id
        && request.round_id.is_none()
        && request.return_peer == "human"
        && msg.from_peer != "human"
        && matches!(origin.purpose, None | Some("final" | "answer"))
        && let Some(actor) = &request.turn_id
    {
        // A coordinator returning to the original channel can name the
        // original parent only. Do not guess if it requested several reviews.
        let mut stmt = conn
            .prepare(
                "SELECT DISTINCT q.round_id, q.round_authority_epoch
             FROM room_message_requests q JOIN room_rounds r ON r.round_id=q.round_id
             WHERE q.room_id=?1 AND q.root_request_id=?2 AND q.parent_turn_id=?3
               AND q.return_peer=?4 AND q.return_session IS ?5 AND r.coordinator_peer=?4
               AND q.message_id=q.request_id
               AND NOT EXISTS (SELECT 1 FROM meta WHERE key='stop_request:' || q.message_id)
             LIMIT 2",
            )
            .map_err(storage)?;
        let rows = stmt
            .query_map(
                params![
                    msg.room_id,
                    request.root_request_id,
                    actor,
                    msg.from_peer,
                    msg.from_session
                ],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .map_err(storage)?
            .collect::<rusqlite::Result<Vec<_>>>()
            .map_err(storage)?;
        if let [binding] = rows.as_slice() {
            return Ok(binding.clone());
        }
    }
    let has_target = deliveries
        .iter()
        .any(|d| d.target_peer != "human" && d.target_peer != msg.from_peer);
    if !has_target || matches!(msg.from_peer.as_str(), "human" | "system") {
        return Ok(inherited);
    }
    if let Some(source) = request.source_message_id.as_deref()
        && stale_source_on(conn, &msg.room_id, source)?
    {
        return Err(FlockError::Conflict(
            "cannot extend a closed or stale discussion".into(),
        ));
    }
    if request.request_id != msg.id
        || matches!(
            origin.purpose,
            Some("message" | "progress" | "answer" | "final")
        )
        || !FlockStore::room_ai_handoff_enabled_on(conn, &msg.room_id)?
    {
        return Ok(inherited);
    }
    let node = origin
        .local_node_id
        .map(str::trim)
        .filter(|id| !id.is_empty())
        .unwrap_or("local");
    let mut participants = Vec::with_capacity(deliveries.len() + 1);
    for peer in std::iter::once(msg.from_peer.as_str()).chain(
        deliveries
            .iter()
            .filter(|d| d.target_peer != "human")
            .map(|d| d.target_peer.as_str()),
    ) {
        let Some(identity) = participant(conn, node, peer)? else {
            // Existing federation routes may lack a stable node ID.
            return Ok(inherited);
        };
        participants.push(identity);
    }
    let parent = request
        .round_id
        .as_deref()
        .map(|id| find_round(conn, &msg.room_id, id))
        .transpose()?
        .flatten();
    // No model inference from generated text. A named topic is stable across
    // retries and directions, while an unnamed question inherits its parent.
    let topic = origin
        .round_topic
        .map(str::trim)
        .or_else(|| parent.as_ref().map(|round| round.topic.as_str()))
        .unwrap_or("review");
    let round = claim_on(
        conn,
        &msg.room_id,
        &request.root_request_id,
        topic,
        &participants,
        &msg.from_peer,
    )?
    .round;
    if round.status != RoomRoundStatus::Open {
        return Err(FlockError::Conflict("room round is closed".into()));
    }
    Ok((Some(round.round_id), Some(round.authority_epoch)))
}

impl FlockStore {
    /// First claimant wins coordination. Retries (even after closure) return the
    /// original row without changing its coordinator, epoch or timestamps.
    pub fn claim_room_round<N: AsRef<str>, P: AsRef<str>>(
        &self,
        room_id: &str,
        root_id: &str,
        topic: &str,
        participants: &[(N, P)],
        coordinator_peer: &str,
    ) -> Result<ClaimRoundResult> {
        let mut conn = self.lock_conn()?;
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(storage)?;
        // A caller may quote an existing child as its source. Resolve it to
        // the stored root under the same lock instead of creating a parallel
        // coordination relationship. Retain legacy standalone topic IDs.
        let source = tx.query_row(
            "SELECT m.room_id, COALESCE(q.root_request_id,m.id),
             EXISTS(SELECT 1 FROM meta WHERE key='stop_request:'||m.id)
             FROM messages m LEFT JOIN room_message_requests q ON m.id=q.message_id AND m.room_id=q.room_id
             WHERE m.id=?1", [root_id.trim()],
            |r| Ok((r.get::<_,String>(0)?, r.get::<_,String>(1)?, r.get::<_,bool>(2)?))
        ).optional().map_err(storage)?;
        if let Some((room, _, stopped)) = &source {
            if room != room_id {
                return Err(FlockError::InvalidRequest(
                    "round source belongs to another room".into(),
                ));
            }
            if *stopped {
                return Err(FlockError::Conflict("round request stopped".into()));
            }
        }
        let root_id = source
            .as_ref()
            .map(|(_, root, _)| root.as_str())
            .unwrap_or(root_id);
        let claim = claim_on(&tx, room_id, root_id, topic, participants, coordinator_peer)?;
        tx.commit().map_err(storage)?;
        Ok(claim)
    }

    pub fn get_room_round(&self, room_id: &str, round_id: &str) -> Result<Option<RoomRound>> {
        let conn = self.lock_conn()?;
        find_round(&conn, room_id, round_id)
    }

    pub fn list_room_rounds(&self, room_id: &str) -> Result<Vec<RoomRound>> {
        let conn = self.lock_conn()?;
        require_room(&conn, room_id)?;
        let mut stmt = conn
            .prepare(&format!(
                "SELECT {COLUMNS} FROM room_rounds WHERE room_id = ?1 ORDER BY created_at DESC, round_id"
            ))
            .map_err(storage)?;
        stmt.query_map([room_id], map_row)
            .map_err(storage)?
            .collect::<rusqlite::Result<_>>()
            .map_err(storage)
    }

    /// Point-in-time guard, not a transferable grant. Summary writes repeat
    /// `authorized_round` inside their own write transaction.
    pub fn check_summary_publish_permission(
        &self,
        room_id: &str,
        round_id: &str,
        caller_peer: &str,
        expected_authority_epoch: u64,
    ) -> std::result::Result<RoomRound, RoomRoundWriteError> {
        let conn = self.lock_conn()?;
        authorized_round(
            &conn,
            room_id,
            round_id,
            caller_peer,
            Some(expected_authority_epoch),
        )
    }

    pub fn close_round(
        &self,
        room_id: &str,
        round_id: &str,
        caller_peer: &str,
        expected_authority_epoch: Option<u64>,
    ) -> std::result::Result<RoomRound, RoomRoundWriteError> {
        let mut conn = self.lock_conn()?;
        // Reserve the SQLite writer before reading authority, including when
        // another process is concurrently attempting to close this round.
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(storage)?;
        let round = authorized_round(
            &tx,
            room_id,
            round_id,
            caller_peer,
            expected_authority_epoch,
        )?;
        // SQLite would promote an overflowing INTEGER addition to REAL.
        if round.authority_epoch >= i64::MAX as u64 {
            return Err(RoomRoundDenial::EpochExhausted.into());
        }
        let closed = tx
            .query_row(
                &format!(
                    "UPDATE room_rounds
                     SET status = 'closed', authority_epoch = authority_epoch + 1, updated_at = ?3
                     WHERE room_id = ?1 AND round_id = ?2 RETURNING {COLUMNS}"
                ),
                params![room_id, round_id, now_unix_ms()],
                map_row,
            )
            .map_err(storage)?;
        tx.commit().map_err(storage)?;
        Ok(closed)
    }
}
