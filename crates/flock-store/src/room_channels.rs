use super::{DELIVERY_COLUMNS, FlockStore, MESSAGE_COLUMNS, row_to_delivery, row_to_message};
use flock_core::{
    ChannelMessage, ChatMessage, DeliveryRecord, FlockError, MAIN_CHANNEL_ID, Result, RoomChannel,
    RoomChannelKey, RoomChannelSummary, now_unix_ms,
};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use uuid::Uuid;

const CHANNEL_COLUMNS: &str =
    "room_id, channel_id, canonical_key_json, display_label, created_by, created_at";

/// Chosen by trusted hub code for the room, never by a wire request.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RoomChannelRole<'a> {
    /// A local send may only allocate when this node owns the room.
    LocalNode(&'a str),
    Authority,
    Replica,
}

fn storage(err: rusqlite::Error) -> FlockError {
    FlockError::Storage(err.to_string())
}

pub(crate) fn init_room_channels_schema(conn: &Connection) -> Result<()> {
    // init_schema holds an IMMEDIATE transaction. Upgrade legacy messages
    // before creating the dependent index; the DEFAULT also covers old rows.
    FlockStore::ensure_column_exists(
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
            UNIQUE (room_id, channel_id),
            UNIQUE (room_id, canonical_key_json)
        );
        CREATE INDEX IF NOT EXISTS idx_messages_room_channel_created
            ON messages (room_id, channel_id, created_at);",
    )
    .map_err(storage)
}

fn row_to_channel(row: &rusqlite::Row<'_>) -> rusqlite::Result<RoomChannel> {
    Ok(RoomChannel {
        room_id: row.get(0)?,
        channel_id: row.get(1)?,
        canonical_key_json: row.get(2)?,
        display_label: row.get(3)?,
        created_by: row.get(4)?,
        created_at: row.get(5)?,
    })
}

fn ensure_room_channel_on(
    tx: &Connection,
    room_id: &str,
    key: &RoomChannelKey,
    display_label: &str,
    created_by: &str,
    role: RoomChannelRole<'_>,
    channel_id: Option<&str>,
) -> Result<RoomChannel> {
    let existing = tx
        .query_row(
            &format!(
                "SELECT {CHANNEL_COLUMNS} FROM room_channels
                  WHERE room_id = ?1 AND canonical_key_json = ?2"
            ),
            params![room_id, key.as_json()],
            row_to_channel,
        )
        .optional()
        .map_err(storage)?;
    if let Some(existing) = existing {
        if channel_id.is_some_and(|id| id != existing.channel_id) {
            return Err(FlockError::InvalidRequest(
                "channel ID conflicts with the existing subset mapping".into(),
            ));
        }
        return Ok(existing);
    }
    let room_exists: bool = tx
        .query_row(
            "SELECT EXISTS (SELECT 1 FROM rooms WHERE id = ?1)",
            [room_id],
            |row| row.get(0),
        )
        .map_err(storage)?;
    if !room_exists {
        return Err(FlockError::NotFound(format!("room {room_id}")));
    }
    if let RoomChannelRole::LocalNode(node) = role {
        let allowed: bool = tx
            .query_row(
                "SELECT CASE WHEN authority_hub_id IS NULL THEN NOT EXISTS(
                SELECT 1 FROM federation_room_links WHERE local_room_id = ?1
            ) ELSE authority_hub_id = ?2 END FROM rooms WHERE id = ?1",
                params![room_id, node],
                |r| r.get(0),
            )
            .map_err(storage)?;
        if !allowed || channel_id.is_some() || node.trim().is_empty() {
            return Err(FlockError::InvalidRequest(
                "room requires an authority-assigned channel_id".into(),
            ));
        }
    }
    if role == RoomChannelRole::Replica && channel_id.is_none() {
        return Err(FlockError::InvalidRequest(
            "a new replica channel requires an authority-assigned ID".into(),
        ));
    }

    let sql = format!(
        "INSERT INTO room_channels ({CHANNEL_COLUMNS}) VALUES (?1, ?2, ?3, ?4, ?5, ?6)
         ON CONFLICT(room_id, channel_id) DO NOTHING RETURNING {CHANNEL_COLUMNS}"
    );
    loop {
        let id = channel_id
            .map(str::to_owned)
            .unwrap_or_else(|| format!("ch-{}", &Uuid::new_v4().simple().to_string()[..12]));
        if let Some(channel) = tx
            .query_row(
                &sql,
                params![
                    room_id,
                    id,
                    key.as_json(),
                    display_label,
                    created_by,
                    now_unix_ms()
                ],
                row_to_channel,
            )
            .optional()
            .map_err(storage)?
        {
            return Ok(channel);
        }
        // Retry a random collision, never substitute a different ID for
        // one already assigned by an authority.
        if channel_id.is_some() {
            return Err(FlockError::InvalidRequest(
                "channel ID already belongs to a different subset in this room".into(),
            ));
        }
    }
}

impl FlockStore {
    /// Resolve a subset by identity, not its label. Only the room authority
    /// may allocate an ID. A replica can look up an existing mapping without
    /// an ID, but must supply the authority's ID to install a new one.
    /// Neither role can change a previously established ID or subset.
    pub fn ensure_room_channel(
        &self,
        room_id: &str,
        key: &RoomChannelKey,
        display_label: &str,
        created_by: &str,
        role: RoomChannelRole<'_>,
        channel_id: Option<&str>,
    ) -> Result<RoomChannel> {
        if room_id.trim().is_empty()
            || display_label.trim().is_empty()
            || created_by.trim().is_empty()
        {
            return Err(FlockError::InvalidRequest(
                "room channel requires a room, display label and creator".into(),
            ));
        }
        if channel_id.is_some_and(|id| !flock_core::valid_subset_channel_id(id)) {
            return Err(FlockError::InvalidRequest(
                "invalid subset channel ID".into(),
            ));
        }

        // Serialize lookup and allocation across independent connections, not
        // just clones of the same FlockStore. First creation owns the metadata.
        let mut conn = self.lock_conn()?;
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(storage)?;
        let channel = ensure_room_channel_on(
            &tx,
            room_id,
            key,
            display_label,
            created_by,
            role,
            channel_id,
        )?;
        tx.commit().map_err(storage)?;
        Ok(channel)
    }

    /// Atomically resolve/allocate a local channel and publish its message and
    /// deliveries. The transaction intentionally owns channel creation so a
    /// failed final membership check or delivery insert cannot leave an empty
    /// room_channels row or a partially published message.
    pub fn publish_message_with_deliveries(
        &self,
        msg: &ChatMessage,
        channel_id: Option<&str>,
        key: Option<&RoomChannelKey>,
        display_label: &str,
        local_node: &str,
        deliveries: &[DeliveryRecord],
    ) -> Result<String> {
        if msg.room_id.trim().is_empty()
            || (channel_id.is_none()
                && (display_label.trim().is_empty() || msg.from_peer.trim().is_empty()))
        {
            return Err(FlockError::InvalidRequest(
                "room publication requires a room, display label and creator".into(),
            ));
        }
        let mut conn = self.lock_conn()?;
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(storage)?;
        let resolved_channel_id = if let Some(id) = channel_id {
            id.to_owned()
        } else {
            let key = key.ok_or_else(|| {
                FlockError::InvalidRequest("new room channel requires a participant key".into())
            })?;
            ensure_room_channel_on(
                &tx,
                &msg.room_id,
                key,
                display_label,
                &msg.from_peer,
                RoomChannelRole::LocalNode(local_node),
                None,
            )?
            .channel_id
        };
        Self::insert_checked_channel_message_on(&tx, msg, &resolved_channel_id)?;
        for delivery in deliveries {
            if delivery.message_id != msg.id || delivery.room_id != msg.room_id {
                return Err(FlockError::InvalidRequest(
                    "delivery does not belong to the published message".into(),
                ));
            }
            Self::insert_delivery_on(&tx, delivery, None)?;
        }
        tx.commit().map_err(storage)?;
        Ok(resolved_channel_id)
    }

    /// The main channel exists for every real room, including empty and
    /// migrated rooms. It never participates in subset lookup or allocation.
    pub fn list_room_channels(&self, room_id: &str) -> Result<Vec<RoomChannelSummary>> {
        let conn = self.lock_conn()?;
        let sql = format!(
            "WITH channels ({CHANNEL_COLUMNS}) AS (
                SELECT id, ?2, '[]', 'Main', 'system', created_at FROM rooms WHERE id = ?1
                UNION ALL
                SELECT {CHANNEL_COLUMNS} FROM room_channels WHERE room_id = ?1
             ), stats AS (
                SELECT channel_id, COUNT(*) AS message_count, MAX(created_at) AS last_at
                FROM messages WHERE room_id = ?1 GROUP BY channel_id
             )
             SELECT c.*, COALESCE(s.message_count, 0), s.last_at
             FROM channels c LEFT JOIN stats s ON s.channel_id = c.channel_id
             ORDER BY c.channel_id = ?2 DESC, s.last_at DESC, c.created_at, c.channel_id"
        );
        let mut stmt = conn.prepare(&sql).map_err(storage)?;
        let rows = stmt
            .query_map(params![room_id, MAIN_CHANNEL_ID], |row| {
                Ok(RoomChannelSummary {
                    channel: row_to_channel(row)?,
                    message_count: row.get(6)?,
                    last_at: row.get(7)?,
                })
            })
            .map_err(storage)?;
        rows.collect::<rusqlite::Result<_>>().map_err(storage)
    }

    pub fn get_room_channel(&self, room_id: &str, channel_id: &str) -> Result<Option<RoomChannel>> {
        self.lock_conn()?
            .query_row(
                &format!(
                    "SELECT {CHANNEL_COLUMNS} FROM room_channels WHERE room_id=?1 AND channel_id=?2"
                ),
                params![room_id, channel_id],
                row_to_channel,
            )
            .optional()
            .map_err(storage)
    }

    pub fn room_channel_by_key(
        &self,
        room_id: &str,
        key: &RoomChannelKey,
    ) -> Result<Option<RoomChannel>> {
        self.lock_conn()?.query_row(&format!("SELECT {CHANNEL_COLUMNS} FROM room_channels WHERE room_id=?1 AND canonical_key_json=?2"),params![room_id,key.as_json()],row_to_channel).optional().map_err(storage)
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
        Self::insert_checked_channel_message_on(&tx, msg, channel_id)?;
        tx.commit().map_err(storage)
    }

    fn insert_checked_channel_message_on(
        tx: &Connection,
        msg: &ChatMessage,
        channel_id: &str,
    ) -> Result<()> {
        if channel_id != MAIN_CHANNEL_ID && !tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM room_channels WHERE room_id = ?1 AND channel_id = ?2)",
            params![msg.room_id, channel_id], |r| r.get::<_, bool>(0),
        ).map_err(storage)? {
            return Err(FlockError::InvalidRequest("unknown channel_id in room".into()));
        }
        if let Some(parent) = &msg.reply_to
            && Self::message_channel_on(tx, &msg.room_id, parent)?.as_deref() != Some(channel_id)
        {
            return Err(FlockError::InvalidRequest(
                "reply_to does not match channel_id".into(),
            ));
        }
        Self::insert_channel_message_on(tx, msg, channel_id)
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
