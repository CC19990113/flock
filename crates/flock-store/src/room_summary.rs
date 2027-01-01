use crate::{FlockStore, ROOM_COLUMNS, hydrate_room, row_to_room};
use flock_core::{FlockError, Result, Room, RoomSummary, now_unix_ms};
use rusqlite::{OptionalExtension, TransactionBehavior, params};
use uuid::Uuid;

impl FlockStore {
    /// Atomically checks membership, source ownership and the previous revision.
    /// `author` is supplied by the authenticated transport, never by the summary body.
    pub fn publish_room_summary(
        &self,
        room_id: &str,
        author: &str,
        content: &str,
        source_message_id: Option<&str>,
        expected_revision: Option<&str>,
    ) -> Result<Room> {
        let content = content.trim();
        if content.len() > 32_000 {
            return Err(FlockError::InvalidRequest(
                "summary exceeds 32000 bytes".into(),
            ));
        }
        let mut conn = self.lock_conn()?;
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(|error| FlockError::Storage(error.to_string()))?;
        let sql = format!("SELECT {ROOM_COLUMNS} FROM rooms WHERE id = ?1");
        let room = tx
            .query_row(&sql, params![room_id], row_to_room)
            .optional()
            .map_err(|error| FlockError::Storage(error.to_string()))?
            .ok_or_else(|| FlockError::NotFound(format!("unknown room '{room_id}'")))?;
        let mut room = hydrate_room(&tx, room)?;
        if author != "human" && !room.members.iter().any(|member| member == author) {
            return Err(FlockError::PermissionDenied(
                "only room members can publish a summary".into(),
            ));
        }
        if room
            .summary
            .as_ref()
            .map(|summary| summary.revision.as_str())
            != expected_revision
        {
            return Err(FlockError::InvalidRequest(
                "summary revision conflict; refresh the room before publishing".into(),
            ));
        }
        if let Some(source) = source_message_id {
            let belongs: bool = tx
                .query_row(
                    "SELECT EXISTS(SELECT 1 FROM messages WHERE id = ?1 AND room_id = ?2)",
                    params![source, room_id],
                    |row| row.get(0),
                )
                .map_err(|error| FlockError::Storage(error.to_string()))?;
            if !belongs {
                return Err(FlockError::InvalidRequest(
                    "source message must belong to this room".into(),
                ));
            }
        }
        let now = now_unix_ms();
        let summary = RoomSummary {
            content: content.into(),
            revision: Uuid::new_v4().to_string(),
            updated_by: author.into(),
            updated_at: now,
            source_message_id: if content.is_empty() {
                None
            } else {
                source_message_id.map(str::to_string)
            },
        };
        tx.execute(
            "UPDATE rooms SET summary_json = ?2, updated_at = ?3 WHERE id = ?1",
            params![room_id, serde_json::to_string(&summary)?, now],
        )
        .map_err(|error| FlockError::Storage(error.to_string()))?;
        tx.commit()
            .map_err(|error| FlockError::Storage(error.to_string()))?;
        room.summary = Some(summary);
        room.updated_at = now;
        Ok(room)
    }
}
