use crate::FlockStore;
use flock_core::{
    FlockError, Result, RoomRound, RoomRoundDenial, RoomRoundStatus, canonicalize_participants,
    now_unix_ms, validate_round_authority,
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
            ON room_rounds(room_id, created_at DESC, round_id);",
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
        let root_id = root_id.trim();
        let topic = topic.trim();
        let coordinator_peer = coordinator_peer.trim();
        if root_id.is_empty() || topic.is_empty() || coordinator_peer.is_empty() {
            return Err(FlockError::InvalidRequest(
                "round requires non-empty root_id, topic and coordinator_peer".into(),
            ));
        }
        let canonical = canonicalize_participants(participants)?;
        let mut conn = self.lock_conn()?;
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(storage)?;
        require_room(&tx, room_id)?;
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
        tx.commit().map_err(storage)?;
        Ok(ClaimRoundResult { round, created })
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
