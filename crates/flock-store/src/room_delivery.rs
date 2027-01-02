//! Publication and pause always use the same SQLite writer as dispatch.
use super::{
    AWAITING_DISPATCH_START, DELIVERY_COLUMNS, FlockStore, GLOBAL_PAUSED_REASON,
    LOCAL_PULL_PENDING, LOCAL_PULL_TAKEN, ROOM_PAUSED_REASON, room_pause_key, row_to_delivery,
};
use flock_core::{
    DeliveryRecord, DeliveryStatus, FlockError, Result, SessionStrategy, now_unix_ms,
};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};

fn storage(error: rusqlite::Error) -> FlockError {
    FlockError::Storage(error.to_string())
}

pub(super) fn init_room_delivery_schema(conn: &Connection) -> Result<()> {
    // A route can remain unclaimed across a room rebind and a reboot.
    // NULL leaves old deliveries and unscoped rooms on their existing policy.
    FlockStore::ensure_column_exists(conn, "deliveries", "delivery_workspace", "TEXT")?;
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
    /// Resolve defaults once, in the same transaction as publication. A review
    /// must return to the original coordinator's execution, even if the room
    /// or that session was reconfigured while the reviewer was working.
    pub(super) fn pin_delivery_route_on_insert(
        conn: &Connection,
        d: &mut DeliveryRecord,
        confirmation: Option<&super::room_requests::HumanConfirmation>,
    ) -> Result<Option<String>> {
        if d.target_peer == "human" {
            return Ok(None);
        }
        let Some(peer) = Self::get_peer_on(conn, &d.target_peer)?
            .filter(|peer| matches!(peer.endpoint, flock_core::PeerEndpoint::Local))
        else {
            return Ok(None);
        };
        if d.from_peer != "human"
            && !matches!(d.session_strategy, SessionStrategy::New { .. })
            && let Some(sid) = d.target_session.as_deref()
            && let Some((project, model)) = conn
                .query_row(
                    "SELECT COALESCE(src.delivery_workspace,
                                 json_extract(src.session_strategy_json, '$.cwd')), src.model
                 FROM messages m
                 JOIN room_message_requests q ON q.message_id=m.reply_to AND q.room_id=m.room_id
                 JOIN deliveries src ON src.id=q.parent_turn_id AND src.room_id=m.room_id
                 WHERE m.id=?1 AND m.room_id=?2 AND q.return_peer=?3 AND q.return_session=?4
                   AND src.target_peer=?3 AND src.target_session=?4",
                    params![d.message_id, d.room_id, d.target_peer, sid],
                    |row| {
                        Ok((
                            row.get::<_, Option<String>>(0)?,
                            row.get::<_, Option<String>>(1)?,
                        ))
                    },
                )
                .optional()
                .map_err(storage)?
        {
            d.session_strategy = SessionStrategy::Existing {
                session_id: sid.to_owned(),
                fallback_to_new: false,
            };
            d.model = d.model.take().or(model);
            if let Some(path) = project.filter(|p| !flock_core::is_scratch_workspace(p)) {
                return Ok(Some(path));
            }
        } else if confirmation.is_none()
            && d.model.is_none()
            && peer.harness_kind.supports_cli_model_override()
        {
            let model: Option<String> = conn
                .query_row(
                    "SELECT value FROM rooms r, json_each(r.peer_models_json) models
                 WHERE r.id=?1 AND models.key=?2",
                    params![d.room_id, d.target_peer],
                    |row| row.get(0),
                )
                .optional()
                .map_err(storage)?;
            d.model = flock_core::validate_model_override(model.as_deref())?;
        }
        if matches!(d.session_strategy, SessionStrategy::New { .. }) {
            return Ok(None);
        }
        let path: Option<String> = conn
            .query_row(
                "SELECT CASE WHEN ?5 OR EXISTS (
                SELECT 1 FROM messages m JOIN messages parent ON parent.id=m.reply_to
                WHERE m.id=?1 AND m.room_id=?2 AND parent.room_id=?2
                  AND parent.from_peer=?3 AND parent.from_session=?4
             ) THEN (SELECT workspace_path FROM sessions WHERE peer_id=?3 AND session_id=?4)
             ELSE (SELECT default_cwd FROM rooms WHERE id=?2) END",
                params![
                    d.message_id,
                    d.room_id,
                    d.target_peer,
                    d.target_session,
                    matches!(
                        d.session_strategy,
                        flock_core::SessionStrategy::Existing { .. }
                    )
                ],
                |row| row.get(0),
            )
            .map_err(storage)?;
        Ok(path.filter(|p| !flock_core::is_scratch_workspace(p)))
    }

    pub fn delivery_workspace(&self, d: &DeliveryRecord) -> Result<Option<String>> {
        if matches!(d.session_strategy, flock_core::SessionStrategy::New { .. }) {
            return Ok(None);
        }
        let conn = self.lock_conn()?;
        Self::delivery_workspace_on(&conn, d)
    }

    fn delivery_workspace_on(conn: &Connection, d: &DeliveryRecord) -> Result<Option<String>> {
        conn.query_row(
            "SELECT (SELECT delivery_workspace FROM deliveries WHERE id=?1 AND room_id=?2 AND target_peer=?3)",
            params![d.id, d.room_id, d.target_peer],
            |row| row.get(0),
        ).map_err(storage)
    }

    /// The same eligibility check runs when offering work and again in
    /// the SQLite write transaction that actually takes or starts it.
    pub fn delivery_session_matches(&self, d: &DeliveryRecord, sid: Option<&str>) -> Result<bool> {
        let conn = self.lock_conn()?;
        Self::delivery_session_matches_on(&conn, d, sid)
    }

    /// An adapter lookup can finish after a newer registration. Only fill
    /// missing workspace evidence. Preserve a live session's state and owner.
    pub fn remember_session_workspace(&self, session: &flock_core::SessionRef) -> Result<()> {
        let Some(path) = session.workspace_path.as_deref() else {
            return Ok(());
        };
        let conn = self.lock_conn()?;
        conn.execute(
            "INSERT INTO sessions (peer_id, session_id, title, workspace_path, run_state,
                                   updated_at, summary, stalled, busy_since)
             VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9)
             ON CONFLICT(peer_id, session_id) DO UPDATE SET workspace_path=excluded.workspace_path
             WHERE sessions.workspace_path IS NULL",
            params![
                session.peer_id,
                session.session_id,
                session.title,
                path,
                serde_json::to_string(&session.run_state)?,
                session.updated_at,
                session.summary,
                session.stalled,
                session.busy_since
            ],
        )
        .map_err(storage)?;
        Ok(())
    }

    pub(super) fn delivery_session_matches_on(
        conn: &Connection,
        d: &DeliveryRecord,
        sid: Option<&str>,
    ) -> Result<bool> {
        let Some(project) = Self::delivery_workspace_on(conn, d)? else {
            return Ok(true);
        };
        let Some(sid) = sid else {
            return Ok(false);
        };
        Ok(Self::get_session_on(conn, &d.target_peer, sid)?
            .and_then(|s| s.workspace_path)
            .is_some_and(|path| flock_core::workspace_paths_match(&path, &project)))
    }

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
