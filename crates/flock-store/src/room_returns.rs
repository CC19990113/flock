//! A direct return has both a source turn and a destination. Receipt order
//! must not change whether the tool or the adapter owns the stored result.
use super::{FlockStore, MESSAGE_COLUMNS, row_to_message};
use flock_core::{ChatMessage, DeliveryRecord, DeliveryStatus, FlockError, Result, TokenUsage};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};

fn storage(error: rusqlite::Error) -> FlockError {
    FlockError::Storage(error.to_string())
}

struct ReturnRoute {
    delivery_id: String,
    attempt: u32,
    peer: String,
    session: Option<String>,
}

fn route_on(conn: &Connection, msg: &ChatMessage, recording: bool) -> Result<Option<ReturnRoute>> {
    if matches!(msg.from_peer.as_str(), "human" | "system") {
        return Ok(None);
    }
    let (Some(parent), Some(session)) = (
        msg.reply_to.as_deref(),
        msg.from_session.as_deref().filter(|s| !s.trim().is_empty()),
    ) else {
        return Ok(None);
    };
    // A tool can post while a New process is still discovering its native
    // ID. Keep the provisional attempt in the ledger, but never match or
    // charge it until the adapter independently confirms the same session.
    let mut stmt = conn
        .prepare(
            "SELECT d.id,d.attempts,p.from_peer,p.from_session
         FROM messages p JOIN deliveries d ON p.id=d.message_id AND d.room_id=p.room_id
         WHERE p.id=?1 AND p.room_id=?2 AND d.target_peer=?3
           AND (d.target_session=?4 OR (?5 AND d.target_session IS NULL
                AND d.status=?6 AND d.attempts>0 AND d.wait_reason IS NULL))
         LIMIT 2",
        )
        .map_err(storage)?;
    let mut rows = stmt
        .query(params![
            parent,
            msg.room_id,
            msg.from_peer,
            session,
            recording,
            serde_json::to_string(&DeliveryStatus::Dispatched)?
        ])
        .map_err(storage)?;
    let Some(row) = rows.next().map_err(storage)? else {
        return Ok(None);
    };
    let route = ReturnRoute {
        delivery_id: row.get(0).map_err(storage)?,
        attempt: row.get(1).map_err(storage)?,
        peer: row.get(2).map_err(storage)?,
        session: row.get(3).map_err(storage)?,
    };
    if rows.next().map_err(storage)?.is_some() || (route.peer != "human" && route.session.is_none())
    {
        return Ok(None);
    }
    Ok(Some(route))
}

impl ReturnRoute {
    fn matches(&self, delivery: &DeliveryRecord) -> bool {
        delivery.target_peer == self.peer
            && (self.peer == "human" || delivery.target_session == self.session)
    }
}

impl FlockStore {
    /// Direct responses to explicit tools may resume their original session
    /// even in rooms that never opted into automatic mentions. Recheck the
    /// persisted return, including the source attempt, before local dispatch.
    pub fn is_explicit_tool_return(&self, delivery: &DeliveryRecord) -> Result<bool> {
        let conn = self.lock_conn()?;
        conn.query_row(
            "SELECT EXISTS(
                SELECT 1 FROM room_returns rr
                JOIN deliveries source ON source.id=rr.source_delivery_id
                    AND source.attempts=rr.source_attempt
                JOIN room_message_requests q ON q.message_id=source.message_id
                    AND q.room_id=source.room_id
                JOIN room_handoff_sources h ON h.message_id=q.message_id AND h.native=0
                JOIN room_message_requests answer ON answer.message_id=rr.message_id
                    AND answer.room_id=q.room_id AND answer.source_message_id=q.message_id
                JOIN messages m ON m.id=answer.message_id AND m.from_peer=source.target_peer
                    AND m.from_session=source.target_session
                WHERE rr.message_id=?1 AND q.room_id=?2 AND rr.native_fallback=1
                    AND rr.return_peer=?3 AND rr.return_session=?4 AND source.target_peer=?5
                    AND q.parent_turn_id IS NOT NULL AND q.request_id=q.message_id
                    AND q.purpose IN ('question','handoff') AND answer.purpose IN ('answer','final')
            )",
            params![
                delivery.message_id,
                delivery.room_id,
                delivery.target_peer,
                delivery.target_session,
                delivery.from_peer
            ],
            |r| r.get(0),
        )
        .map_err(storage)
    }

    pub(super) fn record_return_on(
        conn: &Connection,
        msg: &ChatMessage,
        deliveries: &[DeliveryRecord],
        native: bool,
    ) -> Result<()> {
        let Some(route) = route_on(conn, msg, true)? else {
            return Ok(());
        };
        if !deliveries.iter().any(|d| route.matches(d)) {
            return Ok(());
        }
        // A native reply can also ask a new member for help. Its request
        // remains a handoff, while the original destination gets a separate
        // return entry. Explicit questions and progress are never answers.
        conn.execute(
            "INSERT INTO room_returns(message_id,source_delivery_id,source_attempt,return_peer,return_session,native_fallback)
             SELECT ?1,?2,?3,?4,?5,?6 FROM room_message_requests
             WHERE message_id=?1 AND (
                 (turn_id=?2 AND purpose IN ('answer','final')) OR
                 (?7 AND parent_turn_id=?2 AND purpose='handoff' AND request_id=message_id)
             )",
            params![msg.id,route.delivery_id,route.attempt,route.peer,route.session,native,
                native && deliveries.len() > 1 && route.peer != "human"],
        ).map_err(storage)?;
        Ok(())
    }

    // A later, different explicit final is authoritative. Keep the original
    // transcript, usage and receipt, but it is no longer a second answer.
    // Never demote an explicit answer, a sibling attempt or a progress note.
    pub(super) fn supersede_transcripts_on(
        conn: &Connection,
        msg: &ChatMessage,
        refreshed: &mut Vec<String>,
    ) -> Result<()> {
        let mut stmt = conn
            .prepare(
                "UPDATE room_message_requests SET purpose='message'
             WHERE purpose='answer' AND room_id=?1 AND message_id IN (
                 SELECT prior.message_id FROM room_returns current
                 JOIN room_returns prior ON prior.source_delivery_id=current.source_delivery_id
                    AND prior.source_attempt=current.source_attempt
                    AND prior.return_peer=current.return_peer
                    AND prior.return_session IS current.return_session
                 JOIN messages old ON old.id=prior.message_id
                 JOIN messages chosen ON chosen.id=current.message_id
                 WHERE current.message_id=?2 AND prior.native_fallback=1
                   AND old.channel_id=chosen.channel_id AND old.from_session=chosen.from_session
                   AND old.reply_to=chosen.reply_to AND old.id<>chosen.id
             ) RETURNING message_id",
            )
            .map_err(storage)?;
        let rows = stmt
            .query_map(params![msg.room_id, msg.id], |row| row.get(0))
            .map_err(storage)?;
        for row in rows {
            refreshed.push(row.map_err(storage)?);
        }
        Ok(())
    }

    /// A turn is identified by its source delivery. A confirmed return on
    /// a mixed handoff owns the same final slot as a standalone final.
    pub(super) fn ensure_unique_final_on(
        conn: &Connection,
        room: &str,
        turn: &str,
        message: &str,
    ) -> Result<()> {
        let taken = conn
            .query_row(
                "SELECT EXISTS(
                SELECT 1 FROM room_message_requests
                WHERE room_id=?1 AND turn_id=?2 AND message_id<>?3 AND purpose='final'
                UNION ALL
                SELECT 1 FROM room_returns rr
                JOIN room_message_requests r ON r.message_id=rr.message_id
                WHERE r.room_id=?1 AND rr.source_delivery_id=?2 AND r.message_id<>?3
                   AND r.purpose='handoff' AND rr.native_fallback=0
             )",
                params![room, turn, message],
                |row| row.get::<_, bool>(0),
            )
            .map_err(storage)?;
        if taken {
            return Err(FlockError::Conflict(
                "turn has already published its final answer".into(),
            ));
        }
        Ok(())
    }

    pub(super) fn matching_return_on(
        conn: &Connection,
        msg: &ChatMessage,
        channel_id: &str,
        fallback_since: Option<i64>,
        destination: Option<&DeliveryRecord>,
        purpose: Option<&str>,
        refreshed: &mut Vec<String>,
    ) -> Result<Option<ChatMessage>> {
        if !matches!(purpose, None | Some("answer" | "final")) {
            return Ok(None);
        }
        let Some(route) = route_on(conn, msg, false)? else {
            return Ok(None);
        };
        if destination.is_some_and(|d| !route.matches(d)) {
            return Ok(None);
        }
        let sql = format!(
            "SELECT {MESSAGE_COLUMNS} FROM messages
             WHERE room_id=?1 AND channel_id=?2 AND from_peer=?3 AND from_session=?4
               AND reply_to=?5 AND (?6 IS NULL OR created_at>=?6)
               AND id IN (SELECT rr.message_id FROM room_returns rr
                          JOIN room_message_requests r ON r.message_id=rr.message_id
                          WHERE rr.source_delivery_id=?8 AND rr.source_attempt=?9
                            AND rr.return_peer=?10 AND rr.return_session IS ?11
                            AND r.purpose IN ('answer','final','handoff')
                            AND (messages.content=?7 OR (?6 IS NOT NULL AND
                                (r.purpose='final' OR (r.purpose='handoff' AND rr.native_fallback=0)))))
             ORDER BY EXISTS(SELECT 1 FROM room_message_requests r
                             WHERE r.message_id=messages.id AND r.purpose='final') DESC,
                      rowid LIMIT 1"
        );
        let Some(mut saved) = conn
            .query_row(
                &sql,
                params![
                    msg.room_id,
                    channel_id,
                    msg.from_peer,
                    msg.from_session,
                    msg.reply_to,
                    fallback_since,
                    msg.content,
                    route.delivery_id,
                    route.attempt,
                    route.peer,
                    route.session
                ],
                row_to_message,
            )
            .optional()
            .map_err(storage)?
        else {
            return Ok(None);
        };
        let mut changed = false;
        if !msg.attachments.is_empty()
            && msg.attachments != saved.attachments
            && conn
                .query_row(
                    "SELECT EXISTS(SELECT 1 FROM deliveries WHERE message_id=?1
                     AND (target_peer<>?2 OR target_session IS NOT ?3))",
                    params![saved.id, route.peer, route.session],
                    |row| row.get::<_, bool>(0),
                )
                .map_err(storage)?
        {
            return Err(FlockError::Conflict(
                "cannot amend attachments on a reply already shared with other targets".into(),
            ));
        }
        if !msg.attachments.is_empty()
            && !saved.attachments.is_empty()
            && saved.attachments != msg.attachments
        {
            return Ok(None);
        }
        if !msg.attachments.is_empty() && saved.attachments.is_empty() {
            conn.execute(
                "UPDATE messages SET attachments_json=?1 WHERE id=?2",
                params![serde_json::to_string(&msg.attachments)?, saved.id],
            )
            .map_err(storage)?;
            saved.attachments = msg.attachments.clone();
            changed = true;
        }
        // For a mixed native post, the child request must keep its own
        // purpose and return destination. Confirm only the return entry.
        if purpose == Some("final") {
            Self::ensure_unique_final_on(conn, &msg.room_id, &route.delivery_id, &saved.id)?;
            let mixed = conn.execute(
                "UPDATE room_returns SET native_fallback=0
                 WHERE message_id=?1 AND native_fallback=1 AND EXISTS(
                    SELECT 1 FROM room_message_requests r WHERE r.message_id=?1 AND r.purpose='handoff'
                 )",
                [&saved.id],
            ).map_err(storage)?;
            let promoted = conn
                .execute(
                    "UPDATE room_message_requests SET purpose='final'
                 WHERE message_id=?1 AND purpose='answer'",
                    [&saved.id],
                )
                .map_err(storage)?;
            if mixed > 0 || promoted > 0 {
                Self::supersede_transcripts_on(conn, &saved, refreshed)?;
            }
            changed |= promoted > 0;
        }
        if let Some(usage) = &msg.token_usage {
            changed |= Self::fill_return_usage_on(conn, &mut saved, usage)?;
        }
        if changed {
            refreshed.push(saved.id.clone());
        }
        Ok(Some(saved))
    }

    /// A completion without transcript text must have only one possible
    /// result. Do not charge the latest message or a previous attempt.
    pub fn attach_return_usage(
        &self,
        room: &str,
        source_message_id: &str,
        peer: &str,
        session: Option<&str>,
        started_at: i64,
        usage: &TokenUsage,
    ) -> Result<bool> {
        Ok(self
            .attach_return_usage_with_update(
                room,
                source_message_id,
                peer,
                session,
                started_at,
                usage,
            )?
            .is_some())
    }

    pub fn attach_return_usage_with_update(
        &self,
        room: &str,
        source_message_id: &str,
        peer: &str,
        session: Option<&str>,
        started_at: i64,
        usage: &TokenUsage,
    ) -> Result<Option<ChatMessage>> {
        let Some(session) = session.filter(|s| !s.trim().is_empty()) else {
            return Ok(None);
        };
        if usage.is_zero() {
            return Ok(None);
        }
        let mut conn = self.lock_conn()?;
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(storage)?;
        let sql = format!(
            "SELECT {MESSAGE_COLUMNS} FROM messages m
             WHERE room_id=?1 AND reply_to=?2 AND from_peer=?3 AND from_session=?4
               AND created_at>=?5 AND id IN (
                SELECT rr.message_id FROM room_returns rr
                JOIN room_message_requests r ON r.message_id=rr.message_id
                JOIN deliveries d ON d.id=rr.source_delivery_id AND d.attempts=rr.source_attempt
                WHERE d.room_id=?1 AND d.message_id=?2 AND d.target_peer=?3 AND d.target_session=?4
                  AND r.purpose IN ('answer','final','handoff')
               ) LIMIT 2"
        );
        let mut candidates = tx
            .prepare(&sql)
            .and_then(|mut stmt| {
                stmt.query_map(
                    params![room, source_message_id, peer, session, started_at],
                    row_to_message,
                )?
                .collect::<rusqlite::Result<Vec<_>>>()
            })
            .map_err(storage)?;
        let [saved] = candidates.as_mut_slice() else {
            return Ok(None);
        };
        let changed = Self::fill_return_usage_on(&tx, saved, usage)?;
        tx.commit().map_err(storage)?;
        Ok(changed.then(|| saved.clone()))
    }

    fn fill_return_usage_on(
        conn: &Connection,
        saved: &mut ChatMessage,
        usage: &TokenUsage,
    ) -> Result<bool> {
        if usage.is_zero()
            || saved
                .token_usage
                .as_ref()
                .is_some_and(|old| !old.is_zero() && (!old.estimated || usage.estimated))
        {
            return Ok(false);
        }
        conn.execute(
            "UPDATE messages SET token_usage_json=?1 WHERE id=?2",
            params![serde_json::to_string(usage)?, saved.id],
        )
        .map_err(storage)?;
        saved.token_usage = Some(usage.clone());
        Ok(true)
    }
}
