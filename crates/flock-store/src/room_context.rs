//! Receipt-based progress for on-demand local handoffs. Reading a room or
//! claiming an inbox item never updates these cursors.
use super::{DELIVERY_COLUMNS, FlockStore, MESSAGE_COLUMNS, row_to_delivery, row_to_message};
use flock_core::{
    ChatMessage, DeliveryRecord, DeliveryStatus, FlockError, MAIN_CHANNEL_ID, Result,
    SessionStrategy,
    room_context::{
        AuthorizedContext, ContextError, MemberCursor, MemberKey, PreparedContext,
        advance_if_delivered, build_for_member,
    },
};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};

fn storage(error: rusqlite::Error) -> FlockError {
    FlockError::Storage(error.to_string())
}

pub(super) fn init_room_context_schema(conn: &Connection) -> Result<()> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS room_context_cursors (
             room_id TEXT NOT NULL REFERENCES rooms(id) ON DELETE CASCADE,
             channel_id TEXT NOT NULL,
             root_id TEXT NOT NULL,
             round_id TEXT NOT NULL,
             peer_id TEXT NOT NULL,
             session_id TEXT NOT NULL,
             after_message_id TEXT NOT NULL REFERENCES messages(id) ON DELETE CASCADE,
             PRIMARY KEY(room_id, channel_id, root_id, round_id, peer_id, session_id)
         )",
    )
    .map_err(storage)
}

#[derive(Debug)]
struct Scope {
    member: MemberKey,
    channel: String,
    root: String,
    round: String,
}

/// The scope stays paired with the core receipt proof until the local CAS
/// succeeds. A caller cannot substitute a channel or member at commit time.
#[derive(Debug)]
pub struct HandoffContext {
    scope: Scope,
    prepared: PreparedContext,
}

impl HandoffContext {
    pub fn text(&self) -> &str {
        self.prepared.text()
    }
}

impl Scope {
    fn cursor(&self, conn: &Connection) -> Result<Option<MemberCursor>> {
        let key = &self.member;
        conn.query_row(
            "SELECT after_message_id FROM room_context_cursors
             WHERE room_id=?1 AND channel_id=?2 AND root_id=?3 AND round_id=?4
               AND peer_id=?5 AND session_id=?6",
            params![
                key.room_id,
                self.channel,
                self.root,
                self.round,
                key.peer_id,
                key.session_id
            ],
            |row| {
                Ok(MemberCursor {
                    member: key.clone(),
                    after_message_id: row.get(0)?,
                })
            },
        )
        .optional()
        .map_err(storage)
    }

    fn load(
        &self,
        conn: &Connection,
        direct: &ChatMessage,
        source: &str,
        after: Option<&str>,
        budget: usize,
    ) -> Result<AuthorizedContext> {
        // Cross-channel transfers can name their original turn without
        // granting access to its contents. Never resolve that ID globally.
        let pinned = |id: &str| {
            conn.query_row(
                &format!(
                    "SELECT {MESSAGE_COLUMNS} FROM messages
                    WHERE room_id=?1 AND channel_id=?2 AND id=?3"
                ),
                params![direct.room_id, self.channel, id],
                row_to_message,
            )
            .optional()
            .map_err(storage)
        };
        let original = pinned(&self.root)?.unwrap_or_else(|| direct.clone());
        let references = if source == self.root {
            Vec::new()
        } else {
            pinned(source)?.into_iter().collect()
        };
        let mut stmt = conn
            .prepare(&format!(
                "SELECT {MESSAGE_COLUMNS} FROM messages
             WHERE room_id=?1 AND channel_id=?2 AND id NOT IN (?3, ?4)
               AND (created_at,rowid) < (SELECT created_at,rowid FROM messages WHERE id=?5)
               AND (?6 IS NULL OR (created_at,rowid) >
                    (SELECT created_at,rowid FROM messages WHERE id=?6))
               AND id IN (SELECT message_id FROM room_message_requests
                          WHERE room_id=?1 AND root_request_id=?3
                            AND (round_id IS NULL OR round_id=?7))
             ORDER BY created_at DESC,rowid DESC"
            ))
            .map_err(storage)?;
        let rows = stmt
            .query_map(
                params![
                    direct.room_id,
                    self.channel,
                    self.root,
                    source,
                    direct.id,
                    after,
                    self.round
                ],
                row_to_message,
            )
            .map_err(storage)?;
        // Include the first overflowing item so the renderer knows to show
        // its omission marker without materializing an unbounded transcript.
        let mut history = Vec::new();
        let mut bytes = 0;
        for row in rows {
            let item = row.map_err(storage)?;
            bytes += item.id.len() + item.from_peer.len() + item.content.len();
            history.push(item);
            if bytes > budget {
                break;
            }
        }
        history.reverse();
        Ok(AuthorizedContext {
            original,
            references,
            history,
        })
    }
}

fn stored_delivery(conn: &Connection, row: &DeliveryRecord) -> Result<bool> {
    let current = conn
        .query_row(
            &format!("SELECT {DELIVERY_COLUMNS} FROM deliveries WHERE id=?1"),
            params![row.id],
            row_to_delivery,
        )
        .optional()
        .map_err(storage)?;
    Ok(current.as_ref() == Some(row))
}

impl FlockStore {
    pub fn prepare_handoff_context(
        &self,
        delivery: &DeliveryRecord,
        direct: &ChatMessage,
        channel: &str,
        local_node: &str,
        budget: usize,
    ) -> std::result::Result<Option<HandoffContext>, ContextError> {
        let Some(session_id) = delivery
            .target_session
            .as_deref()
            .filter(|s| !s.trim().is_empty() && !flock_core::is_new_session_key(s))
        else {
            return Ok(None);
        };
        if matches!(direct.from_peer.as_str(), "human" | "system")
            || delivery.target_peer == "human"
            || delivery.target_peer == direct.from_peer
            || matches!(delivery.session_strategy, SessionStrategy::New { .. })
            || direct
                .from_session
                .as_deref()
                .is_none_or(|s| s.trim().is_empty() || flock_core::is_new_session_key(s))
        {
            return Ok(None);
        }
        let mut conn = self.lock_conn()?;
        let tx = conn.transaction().map_err(storage)?;
        if !Self::room_ai_handoff_enabled_on(&tx, &direct.room_id)?
            || !stored_delivery(&tx, delivery)?
        {
            return Ok(None);
        }
        // Require live request ownership, the sender's actual upstream turn
        // and an explicit destination in this channel. A mention in text,
        // an imported quote or a pending return cannot authorize history.
        let lineage = tx
            .query_row(
                "SELECT r.root_request_id, COALESCE(r.round_id,''), r.source_message_id
             FROM room_message_requests r
             JOIN messages m ON m.id=r.message_id AND m.room_id=r.room_id
             JOIN deliveries parent ON parent.id=r.parent_turn_id AND parent.room_id=m.room_id
                AND parent.message_id=r.source_message_id AND parent.target_peer=m.from_peer
                AND parent.target_session=m.from_session
                AND (parent.status=?11 OR (parent.status=?12 AND parent.delivered_at IS NOT NULL))
             JOIN rooms ON rooms.id=m.room_id
             WHERE m.id=?1 AND m.room_id=?2 AND m.channel_id=?3 AND m.from_peer=?4
               AND m.from_session IS ?5 AND m.content=?6 AND m.reply_to IS ?7
               AND r.message_id=r.request_id AND r.purpose IN ('handoff','question')
               AND NOT EXISTS (SELECT 1 FROM meta WHERE key='stop_request:' || m.id)
               AND EXISTS (SELECT 1 FROM json_each(rooms.members_json) WHERE value=?8)
               AND (?3=?9 OR EXISTS (
                    SELECT 1 FROM room_channels c, json_each(c.canonical_key_json) p
                    WHERE c.room_id=m.room_id AND c.channel_id=m.channel_id
                      AND json_extract(p.value,'$[0]')=?10 AND json_extract(p.value,'$[1]')=?8))",
                params![
                    direct.id,
                    direct.room_id,
                    channel,
                    direct.from_peer,
                    direct.from_session,
                    direct.content,
                    direct.reply_to,
                    delivery.target_peer,
                    MAIN_CHANNEL_ID,
                    local_node,
                    serde_json::to_string(&DeliveryStatus::Dispatched).map_err(FlockError::from)?,
                    serde_json::to_string(&DeliveryStatus::Delivered).map_err(FlockError::from)?,
                ],
                |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, String>(1)?,
                        row.get::<_, String>(2)?,
                    ))
                },
            )
            .optional()
            .map_err(storage)?;
        let Some((root, round, source)) = lineage else {
            return Ok(None);
        };
        let scope = Scope {
            member: MemberKey {
                room_id: direct.room_id.clone(),
                peer_id: delivery.target_peer.clone(),
                session_id: session_id.into(),
            },
            channel: channel.into(),
            root,
            round,
        };
        let cursor = scope.cursor(&tx)?;
        if let Some(cursor) = &cursor {
            let later: bool = tx
                .query_row(
                    "SELECT EXISTS(SELECT 1 FROM messages a, messages b
                    WHERE a.id=?1 AND b.id=?2 AND a.room_id=b.room_id AND a.channel_id=b.channel_id
                      AND (a.created_at,a.rowid) < (b.created_at,b.rowid))",
                    params![cursor.after_message_id, direct.id],
                    |row| row.get(0),
                )
                .map_err(storage)?;
            if !later {
                return Ok(None);
            }
        }
        let prepared = build_for_member(
            &scope.member,
            delivery,
            direct,
            cursor.as_ref(),
            budget,
            |after| scope.load(&tx, direct, &source, after, budget),
        )?;
        Ok(prepared.map(|prepared| HandoffContext { scope, prepared }))
    }

    pub fn confirm_handoff_context(
        &self,
        context: &HandoffContext,
        receipt: &DeliveryRecord,
    ) -> Result<bool> {
        let mut conn = self.lock_conn()?;
        // Read, verify and update under one writer lock, including across
        // independent Store handles. Late receipts cannot rewind the cursor.
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(storage)?;
        let scope = &context.scope;
        let current = scope.cursor(&tx)?;
        let Some(next) = advance_if_delivered(current.as_ref(), &context.prepared, receipt) else {
            return Ok(false);
        };
        if !stored_delivery(&tx, receipt)? {
            return Ok(false);
        }
        let key = next.member;
        tx.execute(
            "INSERT INTO room_context_cursors
                (room_id, channel_id, root_id, round_id, peer_id, session_id, after_message_id)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
             ON CONFLICT DO UPDATE SET after_message_id=excluded.after_message_id",
            params![
                key.room_id,
                scope.channel,
                scope.root,
                scope.round,
                key.peer_id,
                key.session_id,
                next.after_message_id
            ],
        )
        .map_err(storage)?;
        tx.commit().map_err(storage)?;
        Ok(true)
    }
}
