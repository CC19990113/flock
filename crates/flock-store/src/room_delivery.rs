//! Publication and pause always use the same SQLite writer as dispatch.
use super::{
    AWAITING_DISPATCH_START, DELIVERY_COLUMNS, FlockStore, GLOBAL_PAUSED_REASON,
    LOCAL_PULL_PENDING, LOCAL_PULL_TAKEN, ROOM_PAUSED_REASON, room_pause_key, row_to_delivery,
};
use flock_core::{DeliveryRecord, DeliveryStatus, FlockError, Result, now_unix_ms};
use rusqlite::{Connection, TransactionBehavior, params};

fn storage(error: rusqlite::Error) -> FlockError {
    FlockError::Storage(error.to_string())
}

pub(super) fn init_room_delivery_schema(conn: &Connection) -> Result<()> {
    // Legacy snapshots may contain wait_reason=local_pull_pending even for
    // WaitingIdle. Never infer a route for old Delivered or terminal rows.
    FlockStore::ensure_column_exists(
        conn,
        "deliveries",
        "local_pull",
        "INTEGER NOT NULL DEFAULT 0",
    )?;
    conn.execute(
        "UPDATE deliveries SET local_pull = 1
         WHERE local_pull = 0 AND wait_reason IN (?1, ?2)",
        params![LOCAL_PULL_PENDING, LOCAL_PULL_TAKEN],
    )
    .map_err(storage)?;
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS room_returns (
             message_id TEXT PRIMARY KEY REFERENCES messages(id) ON DELETE CASCADE,
             source_delivery_id TEXT NOT NULL REFERENCES deliveries(id) ON DELETE CASCADE,
             source_attempt INTEGER NOT NULL,
             return_peer TEXT NOT NULL,
             return_session TEXT
         );
         CREATE INDEX IF NOT EXISTS idx_room_returns_source ON room_returns(source_delivery_id, source_attempt);
         CREATE INDEX IF NOT EXISTS idx_local_pull
             ON deliveries(target_peer, status, created_at) WHERE local_pull = 1;",
    )
    .map_err(storage)?;
    FlockStore::ensure_column_exists(
        conn,
        "room_returns",
        "native_fallback",
        "INTEGER NOT NULL DEFAULT 0",
    )?;
    // A #71 delivery inserted while paused may already be stranded even
    // when its room was later resumed. Only touch the known pause markers.
    FlockStore::refresh_pause_on(conn, None, true)?;
    Ok(())
}

impl FlockStore {
    pub fn session_dispatch_active(&self, peer: &str, session: &str) -> Result<bool> {
        let conn = self.lock_conn()?;
        Self::session_dispatch_active_on(&conn, peer, session)
    }

    pub(super) fn session_dispatch_active_on(
        conn: &Connection,
        peer: &str,
        session: &str,
    ) -> Result<bool> {
        if session.trim().is_empty() {
            return Ok(false);
        }
        conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM deliveries
             WHERE target_peer=?1 AND target_session=?2 AND status=?3
               AND local_pull=0 AND lease_until IS NULL
               AND wait_reason IS NOT ?4 AND wait_reason IS NOT ?5)",
            params![
                peer,
                session,
                serde_json::to_string(&DeliveryStatus::Dispatched)?,
                AWAITING_DISPATCH_START,
                super::DISPATCH_RESULT_UNKNOWN
            ],
            |row| row.get(0),
        )
        .map_err(storage)
    }

    pub fn set_paused(&self, paused: bool) -> Result<()> {
        self.set_global_paused(paused).map(|_| ())
    }

    pub fn set_global_paused(&self, paused: bool) -> Result<Vec<DeliveryRecord>> {
        self.set_pause(None, paused)
    }

    pub fn set_room_paused(&self, room_id: &str, paused: bool) -> Result<Vec<DeliveryRecord>> {
        self.set_pause(Some(room_id), paused)
    }

    fn set_pause(&self, room_id: Option<&str>, paused: bool) -> Result<Vec<DeliveryRecord>> {
        let mut conn = self.lock_conn()?;
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(storage)?;
        let key = room_id
            .map(room_pause_key)
            .unwrap_or_else(|| "global_paused".into());
        if paused {
            tx.execute(
                "INSERT INTO meta(key,value) VALUES(?1,'1')
                 ON CONFLICT(key) DO UPDATE SET value=excluded.value",
                [key],
            )
            .map_err(storage)?;
        } else {
            tx.execute("DELETE FROM meta WHERE key = ?1", [key])
                .map_err(storage)?;
        }
        let changed = Self::refresh_pause_on(&tx, room_id, false)?;
        tx.commit().map_err(storage)?;
        Ok(changed)
    }

    // The global and per-room entries in meta are independent. Recompute
    // the display state from both in this write transaction. Never consume a
    // stale queue snapshot or cancel a dispatch which actually started.
    fn refresh_pause_on(
        conn: &Connection,
        room_id: Option<&str>,
        migrating: bool,
    ) -> Result<Vec<DeliveryRecord>> {
        let sql = format!(
            "WITH pending AS MATERIALIZED (
                SELECT id, CASE
                    WHEN EXISTS (SELECT 1 FROM meta WHERE key='global_paused' AND value IN ('1','true')) THEN ?2
                    WHEN EXISTS (SELECT 1 FROM meta WHERE key='room_pause:' || d.room_id) THEN ?3
                    ELSE NULL END AS reason
                FROM deliveries d
                WHERE (?1 IS NULL OR room_id = ?1)
                  AND (status IN (?4,?5,?6)
                       OR (status=?8 AND wait_reason=?9))
                  AND (NOT ?10 OR wait_reason IN (?2, ?3, ?7))
                  AND NOT EXISTS (SELECT 1 FROM meta WHERE key='stop_request:' || d.message_id)
             )
             UPDATE deliveries AS d
             SET status = CASE WHEN p.reason IS NULL THEN ?4 ELSE ?6 END,
                 wait_reason = CASE WHEN p.reason IS NULL AND d.local_pull=1 THEN ?7 ELSE p.reason END,
                 updated_at = MAX(d.updated_at + 1, ?11), debounce_until = NULL
             FROM pending p
             WHERE d.id=p.id AND (
                 (p.reason IS NOT NULL AND (d.status <> ?6 OR d.wait_reason IS NOT p.reason))
                 OR (p.reason IS NULL AND d.status=?6 AND d.wait_reason IN (?2,?3,?7))
             )
             RETURNING {DELIVERY_COLUMNS}"
        );
        let mut stmt = conn.prepare(&sql).map_err(storage)?;
        stmt.query_map(
            params![
                room_id,
                GLOBAL_PAUSED_REASON,
                ROOM_PAUSED_REASON,
                serde_json::to_string(&DeliveryStatus::Queued)?,
                serde_json::to_string(&DeliveryStatus::Debouncing)?,
                serde_json::to_string(&DeliveryStatus::WaitingIdle)?,
                LOCAL_PULL_PENDING,
                serde_json::to_string(&DeliveryStatus::Dispatched)?,
                AWAITING_DISPATCH_START,
                migrating,
                now_unix_ms(),
            ],
            row_to_delivery,
        )
        .map_err(storage)?
        .collect::<rusqlite::Result<_>>()
        .map_err(storage)
    }

    pub(super) fn apply_pause_on_insert(
        conn: &Connection,
        d: &DeliveryRecord,
    ) -> Result<Option<DeliveryRecord>> {
        if !matches!(
            d.status,
            DeliveryStatus::Queued | DeliveryStatus::WaitingIdle
        ) {
            return Ok(None);
        }
        let paused: Option<String> = conn.query_row(
            "SELECT CASE
               WHEN EXISTS(SELECT 1 FROM meta WHERE key='global_paused' AND value IN ('1','true')) THEN ?1
               WHEN EXISTS(SELECT 1 FROM meta WHERE key=?2) THEN ?3 END",
            params![GLOBAL_PAUSED_REASON, room_pause_key(&d.room_id), ROOM_PAUSED_REASON],
            |row| row.get(0),
        ).map_err(storage)?;
        if paused.is_none()
            && !matches!(
                d.wait_reason.as_deref(),
                Some(ROOM_PAUSED_REASON | GLOBAL_PAUSED_REASON)
            )
        {
            return Ok(None);
        }
        Ok(Some(DeliveryRecord {
            status: if paused.is_some() {
                DeliveryStatus::WaitingIdle
            } else {
                DeliveryStatus::Queued
            },
            wait_reason: paused,
            debounce_until: None,
            ..d.clone()
        }))
    }
}
