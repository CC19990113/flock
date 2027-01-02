use super::{DELIVERY_COLUMNS, FlockStore, MESSAGE_COLUMNS, row_to_delivery, row_to_message};
use flock_core::{
    ChannelMessage, ChatMessage, DeliveryRecord, FlockError, MAIN_CHANNEL_ID, Result, RoomChannel,
    RoomChannelKey, RoomChannelSummary, now_unix_ms,
};
use rusqlite::{
    Connection, OptionalExtension, TransactionBehavior, params, params_from_iter,
    types::Value as SqlValue,
};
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

fn row_to_channel_message(row: &rusqlite::Row<'_>) -> rusqlite::Result<ChannelMessage> {
    Ok(ChannelMessage {
        message: row_to_message(row)?,
        channel_id: row.get(10)?,
    })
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

fn channel_matches_key(
    conn: &Connection,
    room_id: &str,
    channel_id: &str,
    key: &RoomChannelKey,
) -> Result<bool> {
    conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM room_channels
                       WHERE room_id = ?1 AND channel_id = ?2 AND canonical_key_json = ?3)",
        params![room_id, channel_id, key.as_json()],
        |row| row.get(0),
    )
    .map_err(storage)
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
        self.publish_message_with_deliveries_idempotent(
            msg,
            channel_id,
            key,
            display_label,
            local_node,
            deliveries,
            None,
        )
        .map(|(_, _, _, id)| id)
    }

    /// Returns (created, persisted message, current deliveries, actual channel).
    /// Check op_id before allocating a channel, including across independent stores.
    #[allow(clippy::too_many_arguments)]
    pub fn publish_message_with_deliveries_idempotent(
        &self,
        msg: &ChatMessage,
        channel_id: Option<&str>,
        key: Option<&RoomChannelKey>,
        display_label: &str,
        local_node: &str,
        deliveries: &[DeliveryRecord],
        op: Option<(&str, &str, &str)>,
    ) -> Result<(bool, ChatMessage, Vec<DeliveryRecord>, String)> {
        self.publish_room_request(
            msg,
            channel_id,
            key,
            display_label,
            local_node,
            deliveries,
            op,
            &Default::default(),
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub fn publish_room_request(
        &self,
        msg: &ChatMessage,
        channel_id: Option<&str>,
        key: Option<&RoomChannelKey>,
        display_label: &str,
        local_node: &str,
        deliveries: &[DeliveryRecord],
        op: Option<(&str, &str, &str)>,
        provenance: &super::room_requests::RequestOrigin<'_>,
    ) -> Result<(bool, ChatMessage, Vec<DeliveryRecord>, String)> {
        self.publish_room_request_with_updates(
            msg, channel_id, key, display_label, local_node, deliveries, op, provenance,
            &mut Vec::new(),
        )
    }

    /// Use refreshed IDs only after a successful commit. They describe
    /// existing messages whose purpose, attachments or usage changed.
    #[allow(clippy::too_many_arguments)]
    pub fn publish_room_request_with_updates(
        &self,
        msg: &ChatMessage,
        channel_id: Option<&str>,
        key: Option<&RoomChannelKey>,
        display_label: &str,
        local_node: &str,
        deliveries: &[DeliveryRecord],
        op: Option<(&str, &str, &str)>,
        provenance: &super::room_requests::RequestOrigin<'_>,
        refreshed: &mut Vec<String>,
    ) -> Result<(bool, ChatMessage, Vec<DeliveryRecord>, String)> {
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
        if let Some((sender, op_id, fingerprint)) = op
            && let Some((id, room_id, prior)) = Self::message_op_on(&tx, sender, op_id)?
        {
            if prior != fingerprint || room_id != msg.room_id {
                return Err(FlockError::InvalidRequest(
                    "op_id was already used for a different human message".into(),
                ));
            }
            let existing = Self::channel_message_on(&tx, &room_id, &id)?
                .ok_or_else(|| FlockError::Storage("missing message for op_id".into()))?;
            let same_key = match key {
                Some(k) => channel_matches_key(&tx, &room_id, &existing.channel_id, k)?,
                None => true,
            };
            if channel_id.is_some_and(|c| c != existing.channel_id) || !same_key {
                return Err(FlockError::InvalidRequest(
                    "op_id refers to another channel".into(),
                ));
            }
            let rows = Self::deliveries_for_message_on(&tx, &id)?;
            tx.commit().map_err(storage)?;
            return Ok((false, existing.message, rows, existing.channel_id));
        }
        if let Some(confirmation) = provenance.confirmation {
            confirmation.verify_on(&tx, msg, deliveries)?;
        }
        if let Some(room) = provenance.broadcast_room {
            super::room_requests::verify_broadcast_on(&tx, room, deliveries)?;
        }
        let source = super::room_handoffs::HandoffSource::resolve(&tx, msg, provenance)?;
        if source.is_some() && channel_id.is_none() {
            tx.execute_batch("SAVEPOINT handoff_channel").map_err(storage)?;
        }
        let resolved_channel_id = if let Some(id) = channel_id {
            if let Some(key) = key
                && !channel_matches_key(&tx, &msg.room_id, id, key)?
            {
                return Err(FlockError::InvalidRequest(
                    "channel ID conflicts with participant key".into(),
                ));
            }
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
        let mut remaining = Vec::new();
        if let Some(source) = &source {
            let previous = source.previous(&tx, msg, true)?;
            let mut matched = None;
            for d in deliveries {
                let Some((_, id)) = previous.iter().find(|(peer, _)| peer == &d.target_peer) else {
                    remaining.push(d.clone());
                    continue;
                };
                let saved = Self::channel_message_on(&tx, &msg.room_id, id)?
                    .ok_or_else(|| FlockError::Storage("missing handoff message".into()))?;
                if saved.message.attachments != msg.attachments {
                    return Err(FlockError::Conflict(format!(
                        "automatic handoff to '{}' already published in channel '{}' as '{}' with different attachments",
                        d.target_peer, saved.channel_id, id
                    )));
                }
                let prior = Self::deliveries_for_message_on(&tx, id)?;
                let delivery = prior.iter().find(|row| row.target_peer == d.target_peer)
                    .ok_or_else(|| FlockError::Storage("missing handoff delivery".into()))?;
                super::room_handoffs::validate_reuse(d, delivery)?;
                if let Some((other, _)) = &matched && *other != id {
                    return Err(FlockError::Conflict("targets already published in separate handoffs".into()));
                }
                matched = Some((id, saved));
            }
            if remaining.is_empty() && let Some((id, saved)) = matched {
                let mut rows = Self::deliveries_for_message_on(&tx, id)?;
                rows.retain(|row| deliveries.iter().any(|d| d.target_peer == row.target_peer));
                if msg.reply_to.is_some() && saved.channel_id != resolved_channel_id {
                    return Err(FlockError::InvalidRequest("reply_to belongs to another channel".into()));
                }
                // A tool may propose a child channel after an automatic main
                // channel dispatch. Never leave an empty channel behind.
                if channel_id.is_none() {
                    tx.execute_batch("ROLLBACK TO handoff_channel; RELEASE handoff_channel")
                        .map_err(storage)?;
                }
                if let Some((sender, op_id, fingerprint)) = op {
                    Self::record_op_on(&tx, sender, op_id, fingerprint, &saved.message)?;
                }
                tx.commit().map_err(storage)?;
                return Ok((false, saved.message, rows, saved.channel_id));
            }
        }
        let deliveries = if source.is_some() { remaining.as_slice() } else { deliveries };
        // A late explicit return may arrive after the adapter's fallback.
        // Do not suppress an independent call or a multi-target handoff.
        if let [back] = deliveries
            && let Some(saved) = Self::matching_return_on(
                &tx,
                msg,
                &resolved_channel_id,
                None,
                Some(back),
                provenance.purpose,
                refreshed,
            )?
        {
            let mut rows = Self::deliveries_for_message_on(&tx, &saved.id)?;
            // A mixed native reply can also ask another member for help.
            // A retry of its return only owns the confirmed destination.
            rows.retain(|row| {
                row.target_peer == back.target_peer
                    && (back.target_peer == "human" || row.target_session == back.target_session)
            });
            if let Some((sender, op_id, fingerprint)) = op {
                Self::record_op_on(&tx, sender, op_id, fingerprint, &saved)?;
            }
            tx.commit().map_err(storage)?;
            return Ok((false, saved, rows, resolved_channel_id));
        }
        Self::insert_checked_channel_message_on(&tx, msg, &resolved_channel_id)?;
        for delivery in deliveries {
            if delivery.message_id != msg.id || delivery.room_id != msg.room_id {
                return Err(FlockError::InvalidRequest(
                    "delivery does not belong to the published message".into(),
                ));
            }
            Self::insert_routed_delivery_on(&tx, delivery, None, provenance.confirmation)?;
        }
        if let Some((sender, op_id, fingerprint)) = op {
            Self::record_op_on(&tx, sender, op_id, fingerprint, msg)?;
        }
        let rows = Self::deliveries_for_message_on(&tx, &msg.id)?;
        let provenance = super::room_requests::RequestOrigin {
            local_node_id: provenance.local_node_id
                .filter(|node| !node.trim().is_empty())
                .or_else(|| (!local_node.trim().is_empty()).then_some(local_node)),
            ..*provenance
        };
        super::room_requests::record_request_on(&tx, msg, &resolved_channel_id, &rows, &provenance)?;
        Self::record_return_on(&tx, msg, &rows, false)?;
        if let Some(source) = source {
            source.record(&tx, msg, false)?;
        }
        if provenance.purpose == Some("final") {
            Self::supersede_transcripts_on(&tx, msg, refreshed)?;
        }
        tx.commit().map_err(storage)?;
        Ok((true, msg.clone(), rows, resolved_channel_id))
    }

    fn record_op_on(
        conn: &Connection,
        sender: &str,
        op_id: &str,
        fingerprint: &str,
        msg: &ChatMessage,
    ) -> Result<()> {
        let metadata = serde_json::json!({
            "message_id": msg.id,
            "room_id": msg.room_id,
            "fingerprint": fingerprint,
        });
        conn.execute(
            "INSERT INTO meta(key, value) VALUES (?1, ?2)",
            params![super::message_op_key(sender, op_id), metadata.to_string()],
        )
        .map_err(storage)?;
        Ok(())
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

    /// Supplied session and parent IDs require exact matches, even for legacy rows.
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
                   AND (?4 IS NULL OR from_session = ?4)
                   AND (?5 IS NULL OR reply_to = ?5)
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

    pub(super) fn insert_checked_channel_message_on(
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

    fn channel_message_on(
        conn: &Connection,
        room_id: &str,
        id: &str,
    ) -> Result<Option<ChannelMessage>> {
        conn.query_row(
            &format!(
                "SELECT {MESSAGE_COLUMNS}, channel_id FROM messages WHERE room_id = ?1 AND id = ?2"
            ),
            params![room_id, id],
            row_to_channel_message,
        )
        .optional()
        .map_err(storage)
    }

    pub fn get_channel_message(
        &self,
        room_id: &str,
        message_id: &str,
    ) -> Result<Option<ChannelMessage>> {
        let conn = self.lock_conn()?;
        Self::channel_message_on(&conn, room_id, message_id)
    }

    pub fn list_room_channel_history_page(
        &self,
        room_id: &str,
        channel_id: Option<&str>,
        after: Option<&str>,
        before: Option<&str>,
        limit: usize,
    ) -> Result<(Vec<ChannelMessage>, bool)> {
        if after.is_some() && before.is_some() {
            return Err(FlockError::InvalidRequest(
                "after_message_id and before_message_id are mutually exclusive".into(),
            ));
        }
        self.channel_page(
            room_id,
            channel_id,
            after.or(before),
            limit.clamp(1, 500),
            after.is_none(),
        )
    }

    pub fn list_room_channel_messages_after(
        &self,
        room_id: &str,
        channel_id: Option<&str>,
        after: Option<&str>,
        limit: usize,
    ) -> Result<(Vec<ChannelMessage>, bool)> {
        let limit = if limit == 0 { 50 } else { limit.min(200) };
        let after = after.map(str::trim).filter(|id| !id.is_empty());
        self.channel_page(room_id, channel_id, after, limit, false)
    }

    /// A registered reader can only receive messages strictly after its cursor.
    /// Use the same ordering and scope as channel_page, including timestamp ties.
    pub fn channel_message_follows(
        &self,
        room_id: &str,
        channel_id: &str,
        message_id: &str,
        anchor_id: &str,
    ) -> Result<bool> {
        let conn = self.lock_conn()?;
        conn.query_row(
            "SELECT EXISTS (
                SELECT 1 FROM messages m JOIN messages a
                  ON m.room_id = a.room_id AND m.channel_id = a.channel_id
                WHERE m.room_id = ?1 AND m.channel_id = ?2 AND m.id = ?3 AND a.id = ?4
                  AND (m.created_at, m.rowid) > (a.created_at, a.rowid)
             )",
            params![room_id, channel_id, message_id, anchor_id],
            |row| row.get(0),
        )
        .map_err(storage)
    }

    /// Read the anchor in the same scope as the page. Timestamp ties follow
    /// insertion order, including across reconnects and both page directions.
    pub(super) fn channel_page(
        &self,
        room_id: &str,
        channel_id: Option<&str>,
        anchor: Option<&str>,
        limit: usize,
        backwards: bool,
    ) -> Result<(Vec<ChannelMessage>, bool)> {
        let conn = self.lock_conn()?;
        let (direction, cmp, field) = if backwards {
            ("DESC", "<", "before_message_id")
        } else {
            ("ASC", ">", "after_message_id")
        };
        let mut args = vec![
            SqlValue::Text(room_id.to_owned()),
            SqlValue::Integer((limit + 1) as i64),
        ];
        let mut predicate = String::new();
        if let Some(id) = anchor.map(str::trim) {
            if id.is_empty() {
                return Err(FlockError::InvalidRequest(format!("empty {field}")));
            }
            let (time, rowid): (i64, i64) = conn
                .query_row(
                    "SELECT created_at, rowid FROM messages
                     WHERE id = ?1 AND room_id = ?2 AND (?3 IS NULL OR channel_id = ?3)",
                    params![id, room_id, channel_id],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )
                .optional()
                .map_err(storage)?
                .ok_or_else(|| FlockError::InvalidRequest(format!("unknown {field} in room")))?;
            predicate = format!("AND (created_at, rowid) {cmp} (?3, ?4)");
            args.extend([SqlValue::Integer(time), SqlValue::Integer(rowid)]);
        }
        if let Some(id) = channel_id {
            predicate.push_str(if anchor.is_some() {
                " AND channel_id = ?5"
            } else {
                " AND channel_id = ?3"
            });
            args.push(SqlValue::Text(id.to_owned()));
        }
        let sql = format!(
            "SELECT {MESSAGE_COLUMNS}, channel_id FROM messages WHERE room_id = ?1 {predicate}
             ORDER BY created_at {direction}, rowid {direction} LIMIT ?2"
        );
        let mut stmt = conn.prepare(&sql).map_err(storage)?;
        let mut out = stmt
            .query_map(params_from_iter(args), row_to_channel_message)
            .and_then(|rows| rows.collect::<rusqlite::Result<Vec<_>>>())
            .map_err(storage)?;
        let has_more = out.len() > limit;
        out.truncate(limit);
        if backwards {
            out.reverse();
        }
        Ok((out, has_more))
    }

    /// The callers project exactly their page. Avoid any recency window or
    /// parameter count limit, including when several peers share one message.
    pub fn list_deliveries_for_messages(
        &self,
        room_id: &str,
        message_ids: &[&str],
    ) -> Result<Vec<DeliveryRecord>> {
        if message_ids.is_empty() {
            return Ok(Vec::new());
        }
        let conn = self.lock_conn()?;
        let sql = format!(
            "SELECT {DELIVERY_COLUMNS} FROM deliveries
             WHERE room_id = ?1 AND message_id IN (SELECT value FROM json_each(?2))
             ORDER BY created_at, rowid"
        );
        let ids = serde_json::to_string(message_ids)?;
        conn.prepare(&sql)
            .and_then(|mut stmt| {
                stmt.query_map(params![room_id, ids], row_to_delivery)?
                    .collect::<rusqlite::Result<_>>()
            })
            .map_err(storage)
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
        let mut messages = match channel_id {
            Some(id) => stmt.query_map(params![room_id, limit, id], row_to_channel_message),
            None => stmt.query_map(params![room_id, limit], row_to_channel_message),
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
