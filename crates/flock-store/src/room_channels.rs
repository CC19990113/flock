use super::{DELIVERY_COLUMNS, FlockStore, MESSAGE_COLUMNS, row_to_delivery, row_to_message};
use flock_core::{
    ChannelMessage, ChannelParticipant, ChatMessage, DeliveryRecord, FlockError, MAIN_CHANNEL_ID,
    Result, RoomChannel, canonical_channel_key, now_unix_ms,
};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use uuid::Uuid;

fn storage(e: rusqlite::Error) -> FlockError {
    FlockError::Storage(e.to_string())
}

// Main is implicit for every room, including pre-migration rooms. No participant
// set (even the entire member list) can alias it. Never count deliveries as messages.
const CHANNELS: &str = "WITH channels AS (
    SELECT id AS room_id, 'main' AS channel_id, '[]' AS canonical_key_json,
           'Main' AS display_label, 'system' AS created_by, created_at FROM rooms WHERE id = ?1
    UNION ALL
    SELECT room_id, channel_id, canonical_key_json, display_label, created_by, created_at
    FROM room_channels WHERE room_id = ?1
)
SELECT c.*, (SELECT COUNT(*) FROM messages WHERE room_id = c.room_id AND channel_id = c.channel_id),
            (SELECT MAX(created_at) FROM messages WHERE room_id = c.room_id AND channel_id = c.channel_id)
FROM channels c";

fn channel_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<RoomChannel> {
    Ok(RoomChannel {
        room_id: row.get(0)?,
        channel_id: row.get(1)?,
        canonical_key_json: row.get(2)?,
        display_label: row.get(3)?,
        created_by: row.get(4)?,
        created_at: row.get(5)?,
        message_count: row.get(6)?,
        last_at: row.get(7)?,
    })
}

impl FlockStore {
    pub(super) fn init_room_channels(conn: &Connection) -> Result<()> {
        // init_schema already holds an IMMEDIATE transaction. The column must be
        // added before creating its index on databases from previous releases.
        Self::ensure_column_exists(
            conn,
            "messages",
            "channel_id",
            "TEXT NOT NULL DEFAULT 'main'",
        )?;
        conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS room_channels (
                room_id TEXT NOT NULL REFERENCES rooms(id) ON DELETE CASCADE,
                channel_id TEXT NOT NULL CHECK (channel_id <> 'main'),
                canonical_key_json TEXT NOT NULL CHECK (canonical_key_json <> '[]'),
                display_label TEXT NOT NULL,
                created_by TEXT NOT NULL,
                created_at INTEGER NOT NULL,
                UNIQUE(room_id, channel_id),
                UNIQUE(room_id, canonical_key_json)
            );
            CREATE INDEX IF NOT EXISTS idx_messages_room_channel_created
                ON messages(room_id, channel_id, created_at DESC);",
        )
        .map_err(storage)
    }

    /// Only trusted replication code can supply an authority-allocated ID. A send
    /// by ID selects an existing channel; it cannot choose the ID of a new one.
    pub fn ensure_room_channel(
        &self,
        room_id: &str,
        participants: &[ChannelParticipant],
        display_label: &str,
        created_by: &str,
        channel_id: Option<&str>,
    ) -> Result<RoomChannel> {
        let key = canonical_channel_key(participants)?;
        if room_id.trim().is_empty()
            || display_label.trim().is_empty()
            || created_by.trim().is_empty()
        {
            return Err(FlockError::InvalidRequest(
                "room channel requires a room, display label and creator".into(),
            ));
        }
        if channel_id.is_some_and(|id| {
            id.eq_ignore_ascii_case(MAIN_CHANNEL_ID)
                || id.is_empty()
                || id.len() > 64
                || !id
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
        }) {
            return Err(FlockError::InvalidRequest(
                "invalid allocated channel_id".into(),
            ));
        }
        let mut conn = self.lock_conn()?;
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(storage)?;
        let lookup = format!("{CHANNELS} WHERE canonical_key_json = ?2");
        if let Some(existing) = tx
            .query_row(&lookup, params![room_id, key], channel_row)
            .optional()
            .map_err(storage)?
        {
            if channel_id.is_some_and(|id| id != existing.channel_id) {
                return Err(FlockError::InvalidRequest(
                    "conflicting authority channel_id".into(),
                ));
            }
            tx.commit().map_err(storage)?;
            return Ok(existing);
        }
        // v1 links do not prove which hub is the authority. Only unlinked rooms
        // may allocate locally. Check inside the same transaction as allocation.
        let linked = tx
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM federation_room_links WHERE local_room_id = ?1)
             FROM rooms WHERE id = ?1",
                [room_id],
                |r| r.get::<_, bool>(0),
            )
            .optional()
            .map_err(storage)?
            .ok_or_else(|| FlockError::NotFound(format!("room {room_id}")))?;
        if linked && channel_id.is_none() {
            return Err(FlockError::InvalidRequest(
                "linked room requires an authority-assigned channel_id".into(),
            ));
        }
        loop {
            let id = channel_id
                .map(str::to_owned)
                .unwrap_or_else(|| format!("ch-{}", &Uuid::new_v4().simple().to_string()[..12]));
            let inserted = tx.execute(
                "INSERT INTO room_channels(room_id, channel_id, canonical_key_json, display_label, created_by, created_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)
                 ON CONFLICT(room_id, channel_id) DO NOTHING",
                params![room_id, id, key, display_label, created_by, now_unix_ms()],
            ).map_err(storage)?;
            if inserted == 1 {
                break;
            }
            if channel_id.is_some() {
                return Err(FlockError::InvalidRequest(
                    "authority channel_id already belongs to another subset".into(),
                ));
            }
        }
        let channel = tx
            .query_row(&lookup, params![room_id, key], channel_row)
            .map_err(storage)?;
        tx.commit().map_err(storage)?;
        Ok(channel)
    }

    pub fn get_room_channel(&self, room_id: &str, channel_id: &str) -> Result<Option<RoomChannel>> {
        self.lock_conn()?
            .query_row(
                &format!("{CHANNELS} WHERE channel_id = ?2"),
                params![room_id, channel_id],
                channel_row,
            )
            .optional()
            .map_err(storage)
    }

    pub fn room_channel_by_key(&self, room_id: &str, key: &str) -> Result<Option<RoomChannel>> {
        self.lock_conn()?
            .query_row(
                &format!("{CHANNELS} WHERE canonical_key_json = ?2"),
                params![room_id, key],
                channel_row,
            )
            .optional()
            .map_err(storage)
    }

    /// Match the entire turn, not a fixed window of the last N messages.
    pub fn peer_posted_in_channel_since(
        &self,
        room_id: &str,
        channel_id: &str,
        peer: &str,
        session: Option<&str>,
        parent: Option<&str>,
        since_ms: i64,
    ) -> Result<bool> {
        self.lock_conn()?
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM messages
                 WHERE room_id = ?1 AND channel_id = ?2 AND from_peer = ?3
                   AND (?4 IS NULL OR from_session IS NULL OR from_session = ?4)
                   AND (?5 IS NULL OR reply_to IS NULL OR reply_to = ?5)
                   AND created_at >= ?6)",
                params![room_id, channel_id, peer, session, parent, since_ms],
                |r| r.get(0),
            )
            .map_err(storage)
    }

    pub fn list_room_channels(&self, room_id: &str) -> Result<Vec<RoomChannel>> {
        let conn = self.lock_conn()?;
        let mut stmt = conn
            .prepare(&format!(
                "{CHANNELS} ORDER BY channel_id <> 'main', created_at, channel_id"
            ))
            .map_err(storage)?;
        stmt.query_map([room_id], channel_row)
            .map_err(storage)?
            .collect::<rusqlite::Result<_>>()
            .map_err(storage)
    }

    pub(super) fn message_channel_on(
        conn: &Connection,
        room_id: &str,
        id: &str,
    ) -> Result<Option<String>> {
        conn.query_row(
            "SELECT channel_id FROM messages WHERE room_id = ?1 AND id = ?2",
            params![room_id, id],
            |r| r.get(0),
        )
        .optional()
        .map_err(storage)
    }

    pub fn message_channel_id(&self, room_id: &str, id: &str) -> Result<Option<String>> {
        let conn = self.lock_conn()?;
        Self::message_channel_on(&conn, room_id, id)
    }

    pub fn insert_message_in_channel(&self, msg: &ChatMessage, channel_id: &str) -> Result<()> {
        let mut conn = self.lock_conn()?;
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(storage)?;
        if channel_id != MAIN_CHANNEL_ID && !tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM room_channels WHERE room_id = ?1 AND channel_id = ?2)",
            params![msg.room_id, channel_id], |r| r.get::<_, bool>(0),
        ).map_err(storage)? {
            return Err(FlockError::InvalidRequest("unknown channel_id in room".into()));
        }
        if let Some(parent) = &msg.reply_to
            && Self::message_channel_on(&tx, &msg.room_id, parent)?.as_deref() != Some(channel_id)
        {
            return Err(FlockError::InvalidRequest(
                "reply_to does not match channel_id".into(),
            ));
        }
        Self::insert_channel_message_on(&tx, msg, channel_id)?;
        tx.commit().map_err(storage)
    }

    pub fn list_room_channel_history(
        &self,
        room_id: &str,
        channel_id: Option<&str>,
        limit: usize,
    ) -> Result<Vec<ChannelMessage>> {
        let conn = self.lock_conn()?;
        let filter = if channel_id.is_some() {
            "AND channel_id = ?3"
        } else {
            ""
        };
        let mut stmt = conn
            .prepare(&format!(
                "SELECT {MESSAGE_COLUMNS}, channel_id FROM messages WHERE room_id = ?1 {filter}
             ORDER BY created_at DESC, rowid DESC LIMIT ?2"
            ))
            .map_err(storage)?;
        let limit = i64::try_from(limit).unwrap_or(i64::MAX);
        let read = |row: &rusqlite::Row<'_>| {
            Ok(ChannelMessage {
                message: row_to_message(row)?,
                channel_id: row.get(10)?,
            })
        };
        let mut messages = match channel_id {
            Some(id) => stmt.query_map(params![room_id, limit, id], read),
            None => stmt.query_map(params![room_id, limit], read),
        }
        .map_err(storage)?
        .collect::<rusqlite::Result<Vec<_>>>()
        .map_err(storage)?;
        messages.reverse();
        Ok(messages)
    }

    pub fn list_room_messages_in_channel(
        &self,
        room_id: &str,
        channel_id: &str,
        limit: usize,
    ) -> Result<Vec<ChatMessage>> {
        Ok(self
            .list_room_channel_history(room_id, Some(channel_id), limit)?
            .into_iter()
            .map(|m| m.message)
            .collect())
    }

    pub fn list_channel_deliveries(
        &self,
        room_id: &str,
        channel_id: &str,
        peer: Option<&str>,
        limit: usize,
    ) -> Result<Vec<DeliveryRecord>> {
        let conn = self.lock_conn()?;
        let mut stmt = conn
            .prepare(&format!(
                "SELECT {DELIVERY_COLUMNS} FROM deliveries d WHERE d.room_id = ?1
             AND (?3 IS NULL OR d.target_peer = ?3)
             AND EXISTS (SELECT 1 FROM messages m WHERE m.id = d.message_id
                         AND m.room_id = ?1 AND m.channel_id = ?2)
             ORDER BY d.created_at DESC, d.rowid DESC LIMIT ?4"
            ))
            .map_err(storage)?;
        stmt.query_map(
            params![
                room_id,
                channel_id,
                peer,
                i64::try_from(limit).unwrap_or(i64::MAX)
            ],
            row_to_delivery,
        )
        .map_err(storage)?
        .collect::<rusqlite::Result<_>>()
        .map_err(storage)
    }
}
