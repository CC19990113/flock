use crate::{DELIVERY_COLUMNS, FlockStore, row_to_delivery};
use flock_core::{
    ChatMessage, DeliveryRecord, FEDERATION_HISTORY_BYTES, FEDERATION_HISTORY_ID_PREFIX,
    FEDERATION_HISTORY_LIMIT, FederationHistoryMessage, FlockError, Result, now_unix_ms,
};
use rusqlite::{OptionalExtension, params};
use uuid::Uuid;

fn storage(e: rusqlite::Error) -> FlockError {
    FlockError::Storage(e.to_string())
}

/// A live dispatch may reply to a history row which is not yet in SQLite.
/// Reserve only that row's local ID; all writes still share the dispatch transaction.
pub struct StagedHistory<'a> {
    source: &'a str,
    rows: &'a [FederationHistoryMessage],
    parent: Option<(&'a str, String)>,
}

fn history_id() -> String {
    format!("{FEDERATION_HISTORY_ID_PREFIX}{}", Uuid::new_v4())
}

impl<'a> StagedHistory<'a> {
    pub fn new(
        source: &'a str,
        rows: &'a [FederationHistoryMessage],
        parent: Option<&str>,
    ) -> Self {
        let parent = rows
            .iter()
            .find(|row| Some(row.id.as_str()) == parent)
            .map(|row| (row.id.as_str(), history_id()));
        Self {
            source,
            rows,
            parent,
        }
    }

    pub fn local_parent(&self) -> Option<&str> {
        self.parent.as_ref().map(|(_, id)| id.as_str())
    }
}

impl FlockStore {
    /// Only rows strictly older than the dispatch, including for equal timestamps.
    /// Never turn a concurrent live send to the same hub into a read-only row.
    pub fn federation_history_before(
        &self,
        room: &str,
        before_id: &str,
        destination: &str,
    ) -> Result<Option<Vec<FederationHistoryMessage>>> {
        let conn = self.lock_conn()?;
        let mut stmt = conn.prepare(
            "SELECT m.id, m.from_peer, m.content, m.reply_to, m.created_at
             FROM messages m WHERE m.room_id = ?1
               AND m.channel_id = (SELECT channel_id FROM messages WHERE id = ?2 AND room_id = ?1)
               AND (m.created_at, m.rowid) <
                   (SELECT created_at, rowid FROM messages WHERE id = ?2 AND room_id = ?1)
               AND m.id NOT LIKE ?3 AND length(CAST(m.content AS BLOB)) <= ?4
               AND NOT EXISTS (
                   SELECT 1 FROM deliveries d JOIN peers p ON p.id = d.target_peer
                   WHERE d.message_id = m.id AND json_extract(p.endpoint_json, '$.remote_hub_id') = ?5
               )
             ORDER BY m.created_at DESC, m.rowid DESC LIMIT ?6",
        ).map_err(storage)?;
        let rows = stmt
            .query_map(
                params![
                    room,
                    before_id,
                    format!("{FEDERATION_HISTORY_ID_PREFIX}%"),
                    FEDERATION_HISTORY_BYTES,
                    destination,
                    FEDERATION_HISTORY_LIMIT
                ],
                |row| {
                    Ok(FederationHistoryMessage {
                        id: row.get(0)?,
                        from_peer: row.get(1)?,
                        content: row.get(2)?,
                        reply_to: row.get(3)?,
                        created_at: row.get(4)?,
                    })
                },
            )
            .map_err(storage)?;
        let mut snapshot = Vec::new();
        let mut bytes = 2;
        for row in rows {
            let row = row.map_err(storage)?;
            let size = serde_json::to_vec(&row)?.len() + usize::from(!snapshot.is_empty());
            if bytes + size > FEDERATION_HISTORY_BYTES {
                break;
            }
            bytes += size;
            snapshot.push(row);
        }
        snapshot.reverse();
        Ok((!snapshot.is_empty()).then_some(snapshot))
    }

    /// This is deliberately not queue publication: no deliveries, sessions, or notifications.
    /// All rows and their source-scoped links commit together or not at all.
    pub fn import_federation_history(
        &self,
        source: &str,
        room: &str,
        rows: &[FederationHistoryMessage],
    ) -> Result<()> {
        let mut conn = self.lock_conn()?;
        let tx = conn.transaction().map_err(storage)?;
        Self::import_federation_history_on(&tx, room, &StagedHistory::new(source, rows, None))?;
        tx.commit().map_err(storage)
    }

    pub(super) fn import_federation_history_on(
        tx: &rusqlite::Transaction<'_>,
        room: &str,
        history: &StagedHistory<'_>,
    ) -> Result<()> {
        let source = history.source;
        let rows = history.rows;
        if rows.len() > FEDERATION_HISTORY_LIMIT
            || serde_json::to_vec(rows)?.len() > FEDERATION_HISTORY_BYTES
        {
            return Err(FlockError::InvalidRequest(
                "initial_history exceeds federation limits".into(),
            ));
        }
        let lookup = |id: &str| -> Result<Option<String>> {
            tx.query_row(
                "SELECT local_message_id FROM federation_message_links
                 WHERE remote_hub_id = ?1 AND remote_message_id = ?2 AND room_id = ?3",
                params![source, id, room],
                |r| r.get(0),
            )
            .optional()
            .map_err(storage)
        };
        let now = now_unix_ms();
        for row in rows {
            if lookup(&row.id)?.is_some() {
                continue;
            }
            let msg = ChatMessage {
                id: history
                    .parent
                    .as_ref()
                    .filter(|(remote, _)| *remote == row.id)
                    .map(|(_, id)| id.clone())
                    .unwrap_or_else(history_id),
                room_id: room.to_owned(),
                from_peer: format!("remote:{}", row.from_peer),
                from_session: None,
                content: row.content.clone(),
                reply_to: row.reply_to.as_deref().map(lookup).transpose()?.flatten(),
                hop_count: 0,
                attachments: Vec::new(),
                created_at: row.created_at.min(now),
                token_usage: None,
            };
            Self::insert_message_on(tx, &msg)?;
            Self::link_federation_message_on(tx, source, &row.id, &msg.id, room)?;
        }
        Ok(())
    }

    /// Check a stream frame without fetching or decoding the message body and attachments.
    pub fn federation_message_in_room(&self, id: &str, room: &str) -> Result<bool> {
        self.lock_conn()?
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM messages WHERE id = ?1 AND room_id = ?2)",
                params![id, room],
                |row| row.get(0),
            )
            .map_err(storage)
    }

    /// Delivery identity survives reconnects independently of the message and target
    /// claimed by a retry. A message mirrored to B may still have originated on A:
    /// check the actual delivery origin, not only the presence of a message link.
    /// Unbound credentials additionally need a link in their token-specific namespace.
    pub fn federation_dispatch_by_origin(
        &self,
        origin_hub: &str,
        source: &str,
        room: &str,
        delivery: &str,
    ) -> Result<Option<DeliveryRecord>> {
        let conn = self.lock_conn()?;
        let sql = format!(
            "SELECT {DELIVERY_COLUMNS} FROM deliveries d
             WHERE d.room_id = ?1 AND d.origin_delivery_id = ?2 AND d.origin_hub_id = ?3
             AND (?3 = ?4 OR EXISTS (SELECT 1 FROM federation_message_links l
                                     WHERE l.local_message_id = d.message_id AND l.room_id = d.room_id
                                       AND l.remote_hub_id = ?4))"
        );
        conn.query_row(
            &sql,
            params![room, delivery, origin_hub, source],
            row_to_delivery,
        )
        .optional()
        .map_err(storage)
    }
}
