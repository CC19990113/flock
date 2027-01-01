use crate::{
    FlockStore, ROOM_COLUMNS, RoomSummary, hydrate_room, normalize_optional_room_text, row_to_room,
};
use flock_core::{FlockError, Result, Room, now_unix_ms};
use rusqlite::{OptionalExtension, Transaction, TransactionBehavior, params};

impl FlockStore {
    /// The store assigns the revision. Retries must still pass the authority fence,
    /// but may use the base revision from before the original write.
    pub fn set_room_summary(
        &self,
        room_id: &str,
        mut summary: RoomSummary,
        base_rev: Option<u64>,
        expected_authority_epoch: Option<u64>,
    ) -> Result<Room> {
        // Blank keys are absent; nonblank keys are opaque and compare exactly.
        summary.idempotency_key = summary.idempotency_key.filter(|key| !key.trim().is_empty());
        self.with_room_write(room_id, |tx, room, current_rev| {
            if let Some(expected) = expected_authority_epoch
                && expected != room.authority_epoch
            {
                return Err(FlockError::InvalidRequest(format!(
                    "room authority epoch conflict for '{room_id}': expected {expected}, current authority_epoch {}",
                    room.authority_epoch
                )));
            }
            if let Some(key) = summary.idempotency_key.as_deref()
                && room.summary.as_ref().and_then(|s| s.idempotency_key.as_deref()) == Some(key)
            {
                return Ok(());
            }
            write_summary(tx, room, Some(summary), base_rev, current_rev)
        })
    }

    /// Every successful clear advances the stored revision, even if already empty.
    /// This prevents a writer holding a pre-clear revision from reviving old data.
    pub fn clear_room_summary(&self, room_id: &str, base_rev: Option<u64>) -> Result<Room> {
        self.with_room_write(room_id, |tx, room, current_rev| {
            write_summary(tx, room, None, base_rev, current_rev)
        })
    }

    pub fn set_room_authority(
        &self,
        room_id: &str,
        authority_hub_id: Option<&str>,
        bump_epoch: bool,
    ) -> Result<Room> {
        self.with_room_write(room_id, |tx, room, _| {
            room.authority_hub_id = normalize_optional_room_text(authority_hub_id);
            if bump_epoch {
                room.authority_epoch = next_counter(room.authority_epoch, "authority_epoch")?;
            }
            room.updated_at = now_unix_ms();
            tx.execute(
                "UPDATE rooms SET authority_hub_id = ?2, authority_epoch = ?3, updated_at = ?4
                 WHERE id = ?1",
                params![
                    room.id,
                    room.authority_hub_id,
                    room.authority_epoch,
                    room.updated_at
                ],
            )
            .map_err(storage_error)?;
            Ok(())
        })
    }

    // Acquire the SQLite write lock before reading CAS state, also across connections.
    fn with_room_write(
        &self,
        room_id: &str,
        update: impl FnOnce(&Transaction<'_>, &mut Room, u64) -> Result<()>,
    ) -> Result<Room> {
        let mut conn = self.lock_conn()?;
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(storage_error)?;
        let (mut room, current_rev) = tx
            .query_row(
                &format!("SELECT {ROOM_COLUMNS}, summary_rev FROM rooms WHERE id = ?1"),
                [room_id],
                |row| Ok((row_to_room(row)?, row.get("summary_rev")?)),
            )
            .optional()
            .map_err(storage_error)?
            .ok_or_else(|| FlockError::NotFound(format!("unknown room '{room_id}'")))?;
        update(&tx, &mut room, current_rev)?;
        let room = hydrate_room(&tx, room)?;
        tx.commit().map_err(storage_error)?;
        Ok(room)
    }
}

fn write_summary(
    tx: &Transaction<'_>,
    room: &mut Room,
    mut summary: Option<RoomSummary>,
    base_rev: Option<u64>,
    current_rev: u64,
) -> Result<()> {
    if let Some(base) = base_rev
        && base != current_rev
    {
        return Err(FlockError::InvalidRequest(format!(
            "room summary revision conflict for '{}': base_rev {base}, current summary_rev {current_rev}",
            room.id
        )));
    }
    let next_rev = next_counter(current_rev, "summary_rev")?;
    if let Some(value) = &mut summary {
        value.rev = next_rev;
    }
    let json = summary.as_ref().map(serde_json::to_string).transpose()?;
    room.updated_at = now_unix_ms();
    tx.execute(
        "UPDATE rooms SET summary_json = ?2, summary_rev = ?3, updated_at = ?4 WHERE id = ?1",
        params![room.id, json, next_rev, room.updated_at],
    )
    .map_err(storage_error)?;
    room.summary = summary;
    Ok(())
}

// SQLite INTEGER is signed; never wrap or reuse a CAS value at its limit.
fn next_counter(current: u64, column: &str) -> Result<u64> {
    if current >= i64::MAX as u64 {
        return Err(FlockError::Storage(format!("room {column} exhausted")));
    }
    Ok(current + 1)
}

fn storage_error(error: rusqlite::Error) -> FlockError {
    FlockError::Storage(error.to_string())
}
