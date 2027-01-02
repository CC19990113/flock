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

#[derive(Debug, PartialEq, Eq)]
struct SummaryAuthority {
    author: String,
    room_epoch: u64,
    round: Option<(String, u64)>,
}

impl SummaryAuthority {
    fn current(tx: &Transaction<'_>, room: &Room) -> Result<Option<Self>> {
        tx.query_row(
            "SELECT author, room_epoch, round_id, round_epoch FROM room_summary_authority
             WHERE room_id=?1 AND summary_rev=?2",
            params![room.id, room.summary_rev],
            |row| {
                Ok(Self {
                    author: row.get(0)?,
                    room_epoch: row.get(1)?,
                    round: row.get::<_, Option<String>>(2)?.zip(row.get(3)?),
                })
            },
        )
        .optional()
        .map_err(storage_error)
    }

    fn save(&self, tx: &Transaction<'_>, room: &Room) -> Result<()> {
        tx.execute(
            "INSERT INTO room_summary_authority
             (room_id, summary_rev, room_epoch, author, round_id, round_epoch)
             VALUES (?1,?2,?3,?4,?5,?6) ON CONFLICT(room_id) DO UPDATE SET
             summary_rev=excluded.summary_rev, room_epoch=excluded.room_epoch, author=excluded.author,
             round_id=excluded.round_id, round_epoch=excluded.round_epoch",
            params![room.id, room.summary_rev, self.room_epoch, self.author,
                self.round.as_ref().map(|r| &r.0), self.round.as_ref().map(|r| r.1)],
        ).map_err(storage_error)?;
        Ok(())
    }
}

fn check_round(
    tx: &Transaction<'_>,
    room: &Room,
    author: &str,
    (round_id, epoch): &(String, u64),
) -> Result<()> {
    use crate::RoomRoundWriteError::{Denied, Store};
    let round = crate::room_rounds::authorized_round(tx, &room.id, round_id, author, Some(*epoch))
        .map_err(|err| match err {
            Store(err) => err,
            Denied(reason @ flock_core::RoomRoundDenial::ProposalOnly) => {
                FlockError::PermissionDenied(reason.to_string())
            }
            Denied(reason) => FlockError::Conflict(reason.to_string()),
        })?;
    let stopped: bool = tx
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM meta WHERE key = ?1)",
            [crate::stop_request_key(&round.root_id)],
            |row| row.get(0),
        )
        .map_err(storage_error)?;
    if stopped {
        return Err(FlockError::Conflict("round request stopped".into()));
    }
    Ok(())
}

/// Resolve the round inside the same SQLite write lock as the revision CAS.
/// An independent source is evidence of a separate post. Dropping the source
/// on an edit or clear is never a way to drop the saved coordinator check.
fn summary_authority(
    tx: &Transaction<'_>,
    room: &Room,
    author: &str,
    source: Option<&str>,
    current: Option<&SummaryAuthority>,
    guards: &SummaryGuards<'_>,
) -> Result<SummaryAuthority> {
    let mut binding = guards.round.map(|(id, epoch)| (id.to_owned(), epoch));
    if let Some(source) = source {
        let (id, epoch, root, stopped): (Option<String>, Option<u64>, String, bool) = tx
            .query_row(
                "SELECT q.round_id, q.round_authority_epoch, COALESCE(q.root_request_id,m.id),
             EXISTS(SELECT 1 FROM meta WHERE key='stop_request:' || m.id)
             FROM messages m LEFT JOIN room_message_requests q
             ON m.id=q.message_id AND m.room_id=q.room_id WHERE m.id=?1 AND m.room_id=?2",
                params![source, room.id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            )
            .optional()
            .map_err(storage_error)?
            .ok_or_else(|| {
                FlockError::InvalidRequest(
                    "source_message_id must identify a message in this room".into(),
                )
            })?;
        if author != "human" || binding.is_some() {
            if stopped {
                return Err(FlockError::Conflict("source request stopped".into()));
            }
            if let Some(id) = id {
                let observed = (
                    id,
                    epoch
                        .ok_or_else(|| FlockError::Conflict("missing source round epoch".into()))?,
                );
                if binding
                    .as_ref()
                    .is_some_and(|requested| *requested != observed)
                {
                    return Err(FlockError::Conflict(
                        "source round or authority_epoch conflict".into(),
                    ));
                }
                binding = Some(observed);
            } else {
                // An older explicit claim can name the root directly, without
                // a message-to-round link. Do not guess among several topics.
                let mut stmt = tx
                    .prepare(
                        "SELECT round_id, COALESCE((SELECT MIN(q.round_authority_epoch)
                       FROM room_message_requests q WHERE q.room_id=?1 AND q.round_id=r.round_id),
                       r.authority_epoch) FROM room_rounds r WHERE room_id=?1 AND root_id=?2
                     AND (?3 IS NULL OR round_id=?3) LIMIT 2",
                    )
                    .map_err(storage_error)?;
                let rows = stmt
                    .query_map(
                        params![room.id, root, binding.as_ref().map(|r| &r.0)],
                        |r| Ok((r.get::<_, String>(0)?, r.get::<_, u64>(1)?)),
                    )
                    .map_err(storage_error)?
                    .collect::<rusqlite::Result<Vec<_>>>()
                    .map_err(storage_error)?;
                match rows.as_slice() {
                    [] if binding.is_some() => {
                        return Err(FlockError::Conflict(
                            "source does not belong to the supplied round".into(),
                        ));
                    }
                    [] => (),
                    [round] => {
                        binding.get_or_insert_with(|| round.clone());
                    }
                    _ => {
                        return Err(FlockError::Conflict(
                            "multiple rounds for source, supply round_id and epoch".into(),
                        ));
                    }
                }
            }
        }
    }
    if author != "human" {
        if let Some(previous) = current.and_then(|s| s.round.as_ref()) {
            if binding.as_ref() != Some(previous) {
                // An active conclusion still belongs to its coordinator. Once
                // that discussion ends, a new, source-backed round can write
                // the next revision without first asking Human to clear it.
                // A clear or an unsourced update cannot change ownership.
                let successor = source.is_some()
                    && binding.as_ref().is_some_and(|(id, _)| id != &previous.0)
                    && tx
                        .query_row(
                            "SELECT EXISTS(SELECT 1 FROM room_rounds r
                         WHERE room_id=?1 AND round_id=?2 AND (status='closed'
                         OR EXISTS(SELECT 1 FROM meta WHERE key='stop_request:' || r.root_id)))",
                            params![room.id, previous.0],
                            |row| row.get::<_, bool>(0),
                        )
                        .map_err(storage_error)?;
                if !successor {
                    check_round(tx, room, author, previous)?;
                }
            }
            if source.is_none() && binding.is_none() {
                binding = Some(previous.clone());
            }
        } else if binding.is_none() && source.is_none() {
            // A first publication without provenance by a participant must
            // still respect an existing claim, even after it was closed.
            let mut stmt = tx
                .prepare(
                    "SELECT round_id, COALESCE((SELECT MIN(q.round_authority_epoch)
                       FROM room_message_requests q WHERE q.room_id=?1 AND q.round_id=r.round_id),
                       r.authority_epoch) FROM room_rounds r
                 WHERE room_id=?1 AND (coordinator_peer=?2 OR EXISTS(
                     SELECT 1 FROM json_each(canonical_participants_json) p
                     WHERE json_extract(p.value,'$[1]')=?2
                       AND (?3 IS NULL OR json_extract(p.value,'$[0]') IN ('local',?3)))) LIMIT 2",
                )
                .map_err(storage_error)?;
            let rows = stmt
                .query_map(params![room.id, author, guards.local_node_id], |r| {
                    Ok((r.get::<_, String>(0)?, r.get::<_, u64>(1)?))
                })
                .map_err(storage_error)?
                .collect::<rusqlite::Result<Vec<_>>>()
                .map_err(storage_error)?;
            match rows.as_slice() {
                [] => (),
                [round] => binding = Some(round.clone()),
                _ => {
                    return Err(FlockError::Conflict(
                        "ambiguous summary, supply source_message_id or round_id and epoch".into(),
                    ));
                }
            }
        }
    }
    if let Some(round) = &binding {
        check_round(tx, room, author, round)?;
    }
    Ok(SummaryAuthority {
        author: author.into(),
        room_epoch: room.authority_epoch,
        round: binding,
    })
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
            let current = SummaryAuthority::current(tx, room)?;
            let mut authority = None;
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
                authority = Some(summary_authority(
                    tx,
                    room,
                    author,
                    summary
                        .as_ref()
                        .and_then(|s| s.source_message_id.as_deref()),
                    current.as_ref(),
                    &guards,
                )?);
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
                if authority.is_some() {
                    if let (Some(draft), Some(saved)) = (&mut summary, &room.summary) {
                        draft.rev = saved.rev;
                        draft.updated_at = saved.updated_at;
                        draft.idempotency_key.clone_from(&saved.idempotency_key);
                    }
                    if (current.is_some() && current != authority) || summary != room.summary {
                        return Err(FlockError::Conflict(
                            "summary idempotency_key reused with a different operation".into(),
                        ));
                    }
                }
                return Ok(false);
            }
            if base_rev.is_none()
                && room.summary_rev != 0
                && authority.as_ref().is_some_and(|a| {
                    a.author != "human"
                        && (a.round.is_some()
                            || current.as_ref().is_some_and(|prior| prior.round.is_some()))
                })
            {
                return Err(FlockError::Conflict(
                    "round summary requires current base_rev".into(),
                ));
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
            if let Some(authority) = authority {
                authority.save(tx, room)?;
            }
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
