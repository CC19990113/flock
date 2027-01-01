use crate::{FlockStore, ROOM_COLUMNS, hydrate_room, row_to_room};
use flock_core::{FlockError, Result, Room, RoomSummary, now_unix_ms};
use rusqlite::{OptionalExtension, TransactionBehavior, params};

/// Only user-editable fields; the writer supplies the authenticated identity separately.
pub struct RoomSummaryDraft {
    pub content: String,
    pub conclusion: Option<String>,
    pub completed: Vec<String>,
    pub open_issues: Vec<String>,
    pub next_steps: Vec<String>,
    pub source_message_id: Option<String>,
}

fn storage(err: rusqlite::Error) -> FlockError {
    FlockError::Storage(err.to_string())
}

impl FlockStore {
    /// A missing draft clears the summary. The flag indicates a committed change, not a replay.
    pub fn write_room_summary(
        &self,
        room_id: &str,
        author: &str,
        draft: Option<RoomSummaryDraft>,
        base_rev: Option<u64>,
        idempotency_key: Option<String>,
    ) -> Result<(Room, bool)> {
        let mut draft = draft;
        if let Some(summary) = draft.as_mut() {
            summary.source_message_id = summary.source_message_id.take().and_then(|source| {
                let trimmed = source.trim();
                (!trimmed.is_empty()).then(|| trimmed.to_owned())
            });
        }
        let idempotency_key = idempotency_key.filter(|key| !key.trim().is_empty());
        // Serialize the membership/source checks and revision comparison with the write,
        // including against other SQLite connections to the same database.
        let mut conn = self.lock_conn()?;
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(storage)?;
        let (room, clear_key) = tx
            .query_row(
                &format!(
                    "SELECT {ROOM_COLUMNS}, summary_clear_idempotency_key FROM rooms WHERE id = ?1"
                ),
                [room_id],
                |row| {
                    Ok((
                        row_to_room(row)?,
                        row.get::<_, Option<String>>("summary_clear_idempotency_key")?,
                    ))
                },
            )
            .optional()
            .map_err(storage)?
            .ok_or_else(|| FlockError::NotFound(format!("unknown room '{room_id}'")))?;
        let mut room = hydrate_room(&tx, room)?;
        if author != "human" && !room.members.iter().any(|member| member == author) {
            return Err(FlockError::PermissionDenied(
                "room summary requires room membership".into(),
            ));
        }
        if let Some(source) = draft.as_ref().and_then(|d| d.source_message_id.as_ref()) {
            let valid: bool = tx
                .query_row(
                    "SELECT EXISTS(SELECT 1 FROM messages WHERE id = ?1 AND room_id = ?2)",
                    params![source, room_id],
                    |row| row.get(0),
                )
                .map_err(storage)?;
            if !valid {
                return Err(FlockError::InvalidRequest(
                    "source_message_id must identify a message in this room".into(),
                ));
            }
        }
        // The stored summary distinguishes set from clear. Keep set keys in the existing
        // JSON (including pre-migration rows); only clear needs a key outside the JSON.
        let replay_key = match (&draft, &room.summary) {
            (Some(_), Some(summary)) => summary.idempotency_key.as_ref(),
            (None, None) => clear_key.as_ref(),
            _ => None,
        };
        // Only a retry of the same operation may carry a stale base_rev.
        if idempotency_key.is_some() && idempotency_key.as_ref() == replay_key {
            return Ok((room, false));
        }
        if let Some(base) = base_rev
            && base != room.summary_rev
        {
            return Err(FlockError::Conflict(format!(
                "summary base_rev {base} does not match current revision {}",
                room.summary_rev
            )));
        }
        if draft.is_none() && room.summary.is_none() {
            return Ok((room, false));
        }

        let (set_key, clear_key) = if draft.is_some() {
            (idempotency_key, None)
        } else {
            (None, idempotency_key)
        };
        let now = now_unix_ms();
        room.summary_rev += 1;
        room.updated_at = room.updated_at.max(now);
        room.summary = draft.map(|d| RoomSummary {
            content: d.content,
            conclusion: d.conclusion,
            completed: d.completed,
            open_issues: d.open_issues,
            next_steps: d.next_steps,
            updated_by: author.to_owned(),
            updated_at: now,
            source_message_id: d.source_message_id,
            rev: room.summary_rev,
            idempotency_key: set_key,
        });
        let summary_json = room
            .summary
            .as_ref()
            .map(serde_json::to_string)
            .transpose()?;
        tx.execute(
            "UPDATE rooms SET summary_json = ?2, summary_rev = ?3, updated_at = ?4,
                    summary_clear_idempotency_key = ?5 WHERE id = ?1",
            params![
                room_id,
                summary_json,
                room.summary_rev,
                room.updated_at,
                clear_key
            ],
        )
        .map_err(storage)?;
        tx.commit().map_err(storage)?;
        Ok((room, true))
    }
}
