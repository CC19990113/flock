//! Durable native completions. Only the publication is retried, never the
//! adapter call. Dequeue and publication share the same SQLite transaction.
use super::FlockStore;
use flock_core::{ChatMessage, FlockError, Result};
use rusqlite::{Connection, params};

fn storage(error: rusqlite::Error) -> FlockError {
    FlockError::Storage(error.to_string())
}

pub(super) fn init_schema(conn: &Connection) -> Result<()> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS room_reply_outbox (
             reply_id TEXT PRIMARY KEY,
             room_id TEXT NOT NULL REFERENCES rooms(id) ON DELETE CASCADE,
             parent_id TEXT REFERENCES messages(id) ON DELETE CASCADE,
             reply_json TEXT NOT NULL,
             started_at INTEGER NOT NULL,
             retry_after INTEGER NOT NULL,
             attempts INTEGER NOT NULL DEFAULT 0,
             last_error TEXT
         );
         CREATE INDEX IF NOT EXISTS idx_room_outbox_retry ON room_reply_outbox(retry_after);",
    )
    .map_err(storage)
}

impl FlockStore {
    /// The reply ID is stable through a failed insertion, a restart, or
    /// competing workers. The normal path publishes immediately.
    pub fn stage_room_reply(&self, reply: &ChatMessage, started_at: i64) -> Result<()> {
        let conn = self.lock_conn()?;
        conn.execute(
            "INSERT INTO room_reply_outbox(reply_id, room_id, parent_id, reply_json, started_at, retry_after)
             VALUES(?1, ?2, ?3, ?4, ?5, ?6)",
            params![reply.id, reply.room_id, reply.reply_to, serde_json::to_string(reply)?,
                started_at, reply.created_at.saturating_add(30_000)],
        ).map_err(storage)?;
        Ok(())
    }

    pub fn defer_room_reply(&self, id: &str, error: &str, now: i64) -> Result<()> {
        let conn = self.lock_conn()?;
        conn.execute(
            "UPDATE room_reply_outbox SET attempts=attempts+1, last_error=?2,
             retry_after=?3 + CASE WHEN attempts=0 THEN 0 ELSE MIN(60000, 500 << MIN(7, attempts)) END
             WHERE reply_id=?1",
            params![id, error, now],
        ).map_err(storage)?;
        Ok(())
    }

    pub fn pending_room_replies(&self, now: i64) -> Result<Vec<(ChatMessage, i64)>> {
        let conn = self.lock_conn()?;
        let mut stmt = conn
            .prepare(
                "SELECT reply_json, started_at FROM room_reply_outbox
             WHERE retry_after<=?1 ORDER BY retry_after, rowid LIMIT 32",
            )
            .map_err(storage)?;
        let rows = stmt
            .query_map(params![now], |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?))
            })
            .map_err(storage)?;
        rows.map(|row| {
            let (json, started_at) = row.map_err(storage)?;
            Ok((serde_json::from_str(&json)?, started_at))
        })
        .collect()
    }

    pub fn earliest_room_reply_retry(&self) -> Result<Option<i64>> {
        let conn = self.lock_conn()?;
        conn.query_row(
            "SELECT MIN(retry_after) FROM room_reply_outbox",
            [],
            |row| row.get(0),
        )
        .map_err(storage)
    }
}
