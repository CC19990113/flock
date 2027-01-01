use crate::{
    FlockStore, ROOM_COLUMNS, RoomSummary, hydrate_room, normalize_optional_room_text, row_to_room,
};
use flock_core::{FlockError, Result, Room, now_unix_ms};
use rusqlite::{OptionalExtension, Transaction, TransactionBehavior, params};

/// Only user-editable fields; the writer supplies the authenticated identity separately.
pub struct RoomSummaryDraft {
    pub content: String,
    pub conclusion: Option<String>,
    pub completed: Vec<String>,
    pub open_issues: Vec<String>,
    pub next_steps: Vec<String>,
    pub source_message_id: Option<String>,
}

#[derive(Default)]
pub struct SummaryGuards<'a> {
    pub expected_authority_epoch: Option<u64>,
    pub local_node_id: Option<&'a str>,
    /// Optional (round ID, round epoch), independent of the room epoch.
    pub round: Option<(&'a str, u64)>,
}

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
        let key = summary.idempotency_key.take();
        self.commit_summary(
            room_id,
            None,
            Some(summary),
            base_rev,
            key,
            SummaryGuards {
                expected_authority_epoch,
                ..Default::default()
            },
        )
        .map(|(room, _)| room)
    }

    /// A fresh clear fences earlier writers even if the summary was already empty.
    pub fn clear_room_summary(
        &self,
        room_id: &str,
        base_rev: Option<u64>,
        expected_authority_epoch: Option<u64>,
    ) -> Result<Room> {
        self.commit_summary(
            room_id,
            None,
            None,
            base_rev,
            None,
            SummaryGuards {
                expected_authority_epoch,
                ..Default::default()
            },
        )
        .map(|(room, _)| room)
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
        .map(|(room, _)| room)
    }

    /// A missing draft clears the summary. The flag indicates a committed change, not a replay.
    pub fn write_room_summary(
        &self,
        room_id: &str,
        author: &str,
        draft: Option<RoomSummaryDraft>,
        base_rev: Option<u64>,
        idempotency_key: Option<String>,
    ) -> Result<(Room, bool)> {
        self.write_room_summary_guarded(
            room_id,
            author,
            draft,
            base_rev,
            idempotency_key,
            SummaryGuards::default(),
        )
    }

    pub fn write_room_summary_guarded(
        &self,
        room_id: &str,
        author: &str,
        draft: Option<RoomSummaryDraft>,
        base_rev: Option<u64>,
        idempotency_key: Option<String>,
        guards: SummaryGuards<'_>,
    ) -> Result<(Room, bool)> {
        let mut draft = draft;
        if let Some(summary) = draft.as_mut() {
            summary.source_message_id = summary.source_message_id.take().and_then(|source| {
                let trimmed = source.trim();
                (!trimmed.is_empty()).then(|| trimmed.to_owned())
            });
        }
        let summary = draft.map(|d| RoomSummary {
            content: d.content,
            conclusion: d.conclusion,
            completed: d.completed,
            open_issues: d.open_issues,
            next_steps: d.next_steps,
            updated_by: author.to_owned(),
            updated_at: now_unix_ms(),
            source_message_id: d.source_message_id,
            rev: 0,
            idempotency_key: None,
        });
        self.commit_summary(
            room_id,
            Some(author),
            summary,
            base_rev,
            idempotency_key,
            guards,
        )
    }

    fn commit_summary(
        &self,
        room_id: &str,
        author: Option<&str>,
        mut summary: Option<RoomSummary>,
        base_rev: Option<u64>,
        idempotency_key: Option<String>,
        guards: SummaryGuards<'_>,
    ) -> Result<(Room, bool)> {
        let idempotency_key = idempotency_key.filter(|key| !key.trim().is_empty());
        self.with_room_write(room_id, |tx, room, clear_key| {
            if let Some(author) = author {
                if let Some(authority) = room.authority_hub_id.as_deref()
                    && guards.local_node_id != Some(authority)
                {
                    return Err(FlockError::PermissionDenied(
                        "only the room authority may write its summary".into(),
                    ));
                }
                if author != "human"
                    && !room
                        .members
                        .iter()
                        .any(|member| member.eq_ignore_ascii_case(author))
                {
                    return Err(FlockError::PermissionDenied(
                        "room summary requires room membership".into(),
                    ));
                }
                if let Some((round_id, epoch)) = guards.round {
                    use crate::RoomRoundWriteError::{Denied, Store};
                    crate::room_rounds::authorized_round(
                        tx,
                        room_id,
                        round_id,
                        author,
                        Some(epoch),
                    )
                    .map_err(|err| match err {
                        Store(err) => err,
                        Denied(reason @ flock_core::RoomRoundDenial::ProposalOnly) => {
                            FlockError::PermissionDenied(reason.to_string())
                        }
                        Denied(reason) => FlockError::Conflict(reason.to_string()),
                    })?;
                }
                if let Some(source) = summary.as_ref().and_then(|d| d.source_message_id.as_ref()) {
                    let valid: bool = tx
                        .query_row(
                            "SELECT EXISTS(SELECT 1 FROM messages WHERE id = ?1 AND room_id = ?2)",
                            params![source, room_id],
                            |row| row.get(0),
                        )
                        .map_err(storage_error)?;
                    if !valid {
                        return Err(FlockError::InvalidRequest(
                            "source_message_id must identify a message in this room".into(),
                        ));
                    }
                }
            }
            if let Some(expected) = guards.expected_authority_epoch
                && expected != room.authority_epoch
            {
                return Err(FlockError::Conflict(format!(
                    "room authority_epoch conflict: expected {expected}, current {}",
                    room.authority_epoch
                )));
            }
            // The stored summary distinguishes set from clear. Keep set keys in the existing
            // JSON (including pre-migration rows); only clear needs a key outside the JSON.
            let replay_key = match (&summary, &room.summary) {
                (Some(_), Some(summary)) => summary.idempotency_key.as_ref(),
                (None, None) => clear_key.as_ref(),
                _ => None,
            };
            // Only a retry of the same operation may carry a stale base_rev.
            if idempotency_key.is_some() && idempotency_key.as_ref() == replay_key {
                return Ok(false);
            }
            if let Some(base) = base_rev
                && base != room.summary_rev
            {
                return Err(FlockError::Conflict(format!(
                    "summary_rev conflict: base_rev {base} does not match current revision {}",
                    room.summary_rev
                )));
            }
            let (set_key, clear_key) = if summary.is_some() {
                (idempotency_key, None)
            } else {
                (None, idempotency_key)
            };
            room.summary_rev = next_counter(room.summary_rev, "summary_rev")?;
            room.updated_at = room.updated_at.max(now_unix_ms());
            if let Some(value) = &mut summary {
                value.rev = room.summary_rev;
                value.idempotency_key = set_key;
            }
            room.summary = summary;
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
            .map_err(storage_error)?;
            Ok(true)
        })
    }

    // Acquire the SQLite write lock before reading CAS state, also across connections.
    fn with_room_write<T>(
        &self,
        room_id: &str,
        update: impl FnOnce(&Transaction<'_>, &mut Room, Option<String>) -> Result<T>,
    ) -> Result<(Room, T)> {
        let mut conn = self.lock_conn()?;
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(storage_error)?;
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
            .map_err(storage_error)?
            .ok_or_else(|| FlockError::NotFound(format!("unknown room '{room_id}'")))?;
        let mut room = hydrate_room(&tx, room)?;
        let result = update(&tx, &mut room, clear_key)?;
        tx.commit().map_err(storage_error)?;
        Ok((room, result))
    }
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
