//! Correlate a native @mention with an explicit tool transfer, in either order.
//! Delivery attempts are mutable, so retain the attempt observed at publication.
use super::{
    FlockStore,
    room_requests::{RequestOrigin, source_turn},
};
use flock_core::{
    ChatMessage, DeliveryRecord, DeliveryStatus, FlockError, Result, SessionStrategy,
};
use rusqlite::{Connection, OptionalExtension, params};

fn storage(error: rusqlite::Error) -> FlockError {
    FlockError::Storage(error.to_string())
}

pub(super) fn init_schema(conn: &Connection) -> Result<()> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS room_handoff_sources (
            message_id TEXT PRIMARY KEY REFERENCES room_message_requests(message_id) ON DELETE CASCADE,
            execution_id TEXT NOT NULL REFERENCES deliveries(id) ON DELETE CASCADE,
            attempt INTEGER NOT NULL,
            topic TEXT NOT NULL,
            native INTEGER NOT NULL
        );
        CREATE INDEX IF NOT EXISTS idx_room_handoff_execution
            ON room_handoff_sources(execution_id,attempt,topic);",
    ).map_err(storage)
}

pub(super) struct HandoffSource {
    execution: String,
    attempt: u32,
    topic: String,
}

impl FlockStore {
    /// Let the publication transaction correlate a native mention, including
    /// the same wording sent to a subset of its targets. An identical tool
    /// operation in this execution/topic still goes through the echo guard.
    pub fn skip_handoff_echo(
        &self,
        msg: &ChatMessage,
        origin: &RequestOrigin<'_>,
        previous_message_id: &str,
    ) -> Result<bool> {
        let conn = self.lock_conn()?;
        let Some(source) = HandoffSource::resolve(&conn, msg, origin)? else {
            return Ok(false);
        };
        conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM room_handoff_sources h JOIN messages m ON h.message_id=m.id
             WHERE h.message_id=?1 AND m.room_id=?2 AND m.from_peer=?3 AND
               (h.native=1 OR h.execution_id<>?4 OR h.attempt<>?5 OR h.topic<>?6))",
            params![previous_message_id,msg.room_id,msg.from_peer,source.execution,source.attempt,source.topic],
            |r| r.get(0),
        ).map_err(storage)
    }
}

impl HandoffSource {
    pub(super) fn resolve(
        conn: &Connection,
        msg: &ChatMessage,
        origin: &RequestOrigin<'_>,
    ) -> Result<Option<Self>> {
        let Some(parent) = origin.parent_message_id.or(msg.reply_to.as_deref()) else {
            return Ok(None);
        };
        if matches!(msg.from_peer.as_str(), "human" | "system")
            || !matches!(origin.purpose, None | Some("handoff" | "question"))
            || msg
                .from_session
                .as_deref()
                .is_none_or(|s| s.trim().is_empty())
            || msg.reply_to.as_deref().is_some_and(|id| id != parent)
        {
            return Ok(None);
        }
        let Some(actor) = source_turn(conn, msg, parent)? else {
            return Ok(None);
        };
        let Some(topic) = conn
            .query_row(
                "SELECT COALESCE(?3, r.topic, 'review') FROM room_message_requests q
             LEFT JOIN room_rounds r ON r.room_id=q.room_id AND r.round_id=q.round_id
             WHERE q.room_id=?1 AND q.message_id=?2",
                params![msg.room_id, parent, origin.round_topic.map(str::trim)],
                |r| r.get::<_, String>(0),
            )
            .optional()
            .map_err(storage)?
        else {
            return Ok(None);
        };
        // A child result resumes the coordinator on a fresh delivery. The
        // visible quote still points to the original question in its channel.
        let resumed = if actor.status != DeliveryStatus::Dispatched {
            conn.query_row(
                "SELECT d.id,d.attempts FROM room_message_requests a
                 JOIN room_returns rr ON rr.message_id=a.message_id
                 JOIN room_message_requests q ON q.message_id=a.source_message_id AND q.room_id=a.room_id
                    AND q.root_request_id=a.root_request_id AND q.return_peer=rr.return_peer
                    AND q.return_session=rr.return_session
                 JOIN deliveries d ON d.message_id=a.message_id AND d.room_id=a.room_id
                    AND d.target_peer=rr.return_peer AND d.target_session=rr.return_session
                 WHERE a.room_id=?1 AND q.return_message_id=?2 AND q.parent_turn_id=?3
                    AND a.purpose IN ('answer','final','handoff') AND d.target_peer=?4 AND d.target_session=?5
                    AND d.attempts>0 AND d.status IN (?6,?7) AND d.created_at<=?8
                    AND NOT EXISTS (SELECT 1 FROM meta WHERE key='stop_request:' || q.message_id)
                 ORDER BY d.updated_at DESC, d.rowid DESC LIMIT 1",
                params![
                    msg.room_id,
                    parent,
                    actor.id,
                    msg.from_peer,
                    msg.from_session,
                    serde_json::to_string(&DeliveryStatus::Dispatched)?,
                    serde_json::to_string(&DeliveryStatus::Delivered)?,
                    msg.created_at
                ],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()
            .map_err(storage)?
        } else {
            None
        };
        let (execution, attempt) = resumed.unwrap_or((actor.id, actor.attempts));
        Ok(Some(Self {
            execution,
            attempt,
            topic,
        }))
    }

    pub(super) fn record(&self, conn: &Connection, msg: &ChatMessage, native: bool) -> Result<()> {
        conn.execute(
            "INSERT INTO room_handoff_sources(message_id,execution_id,attempt,topic,native)
             SELECT message_id,?2,?3,?4,?5 FROM room_message_requests
             WHERE message_id=?1 AND message_id=request_id AND purpose IN ('handoff','question')",
            params![msg.id, self.execution, self.attempt, self.topic, native],
        )
        .map_err(storage)?;
        Ok(())
    }

    /// Tools keep their own operation identity. Only a native dispatch can
    /// satisfy a later explicit handoff. A callback also sees earlier tools.
    pub(super) fn previous(
        &self,
        conn: &Connection,
        msg: &ChatMessage,
        native_only: bool,
    ) -> Result<Vec<(String, String)>> {
        let mut stmt = conn
            .prepare(
                "SELECT DISTINCT d.target_peer,h.message_id FROM room_handoff_sources h
             JOIN deliveries d ON d.message_id=h.message_id
             JOIN messages m ON m.id=h.message_id
             WHERE h.execution_id=?1 AND h.attempt=?2 AND h.topic=?3
               AND m.room_id=?4 AND m.from_peer=?5 AND m.from_session=?6
               AND (NOT ?7 OR h.native=1) AND d.target_peer<>'human'",
            )
            .map_err(storage)?;
        stmt.query_map(
            params![
                self.execution,
                self.attempt,
                self.topic,
                msg.room_id,
                msg.from_peer,
                msg.from_session,
                native_only
            ],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .map_err(storage)?
        .collect::<rusqlite::Result<_>>()
        .map_err(storage)
    }
}

pub(super) fn validate_reuse(requested: &DeliveryRecord, saved: &DeliveryRecord) -> Result<()> {
    let compatible = match &requested.session_strategy {
        SessionStrategy::Auto => true,
        SessionStrategy::Existing { session_id, .. } => {
            saved.target_session.as_ref() == Some(session_id)
        }
        SessionStrategy::New { .. } => false,
    };
    if !compatible || requested.model.is_some() && requested.model != saved.model {
        return Err(FlockError::Conflict(format!(
            "automatic handoff to '{}' already published with another session or model",
            requested.target_peer
        )));
    }
    Ok(())
}
