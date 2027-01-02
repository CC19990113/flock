use crate::FlockStore;
use flock_core::{FlockError, Result, WorktreeRecord};
use rusqlite::types::Value as SqlValue;
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params, params_from_iter};

const WORKTREE_COLUMNS: &str = "id, repo_root, name, path, branch, base_ref, cow_backend, sparse_paths_json, artifacts_json, room_id, goal_id, session_id, ttl_secs, created_at, last_used_at";

pub(crate) fn init_worktrees_schema(conn: &Connection) -> Result<()> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS worktrees (
            id TEXT PRIMARY KEY,
            repo_root TEXT NOT NULL,
            name TEXT NOT NULL,
            path TEXT NOT NULL,
            branch TEXT NOT NULL,
            base_ref TEXT NOT NULL,
            cow_backend TEXT NOT NULL,
            sparse_paths_json TEXT NOT NULL DEFAULT '[]',
            artifacts_json TEXT NOT NULL DEFAULT '[]',
            room_id TEXT,
            goal_id TEXT,
            session_id TEXT,
            ttl_secs INTEGER,
            created_at INTEGER NOT NULL,
            last_used_at INTEGER NOT NULL
        );
        CREATE UNIQUE INDEX IF NOT EXISTS idx_worktrees_path ON worktrees (path);
        CREATE INDEX IF NOT EXISTS idx_worktrees_repo_root ON worktrees (repo_root);
        CREATE INDEX IF NOT EXISTS idx_worktrees_room_id ON worktrees (room_id);
        CREATE INDEX IF NOT EXISTS idx_worktrees_goal_id ON worktrees (goal_id);
        CREATE INDEX IF NOT EXISTS idx_rooms_worktree ON rooms (worktree_id);
        CREATE TABLE IF NOT EXISTS room_peer_worktrees (
            room_id TEXT NOT NULL,
            peer_id TEXT NOT NULL,
            worktree_id TEXT,
            changed_at INTEGER NOT NULL,
            PRIMARY KEY (room_id, peer_id)
        );
        CREATE INDEX IF NOT EXISTS idx_room_peer_worktree ON room_peer_worktrees(worktree_id);
        CREATE TRIGGER IF NOT EXISTS release_room_worktree AFTER DELETE ON rooms
        BEGIN
            DELETE FROM room_peer_worktrees WHERE room_id = OLD.id;
            UPDATE worktrees SET room_id = (SELECT r.id FROM rooms r WHERE r.worktree_id = worktrees.id ORDER BY r.id LIMIT 1)
            WHERE room_id = OLD.id;
        END;
        CREATE TRIGGER IF NOT EXISTS rebind_room_worktree AFTER UPDATE OF worktree_id ON rooms
        WHEN NEW.worktree_id IS NOT OLD.worktree_id
        BEGIN
            UPDATE worktrees SET room_id = (SELECT r.id FROM rooms r WHERE r.worktree_id = worktrees.id ORDER BY r.id LIMIT 1)
            WHERE id = OLD.worktree_id AND room_id = OLD.id;
            DELETE FROM room_peer_worktrees WHERE room_id = OLD.id;
            UPDATE worktrees SET room_id = COALESCE(room_id, NEW.id) WHERE id = NEW.worktree_id;
        END;",
    )
    .map_err(|e| FlockError::Storage(e.to_string()))
}

impl FlockStore {
    pub fn upsert_worktree(&self, record: &WorktreeRecord) -> Result<()> {
        self.upsert_worktree_for_peer(record, None)
    }

    pub fn peer_worktree_id(&self, room: &str, peer: &str) -> Result<Option<String>> {
        let conn = self.lock_conn()?;
        Self::peer_worktree_id_on(&conn, room, peer)
    }

    pub(super) fn peer_worktree_id_on(
        conn: &Connection,
        room: &str,
        peer: &str,
    ) -> Result<Option<String>> {
        conn
            .query_row(
                "SELECT worktree_id FROM room_peer_worktrees WHERE room_id=?1 AND peer_id=?2",
                params![room, peer],
                |row| row.get::<_, Option<String>>(0),
            )
            .optional()
            .map(Option::flatten)
            .map_err(|e| FlockError::Storage(e.to_string()))
    }

    pub fn upsert_worktree_for_peer(
        &self,
        record: &WorktreeRecord,
        peer_id: Option<&str>,
    ) -> Result<()> {
        for (field, value) in [
            ("id", record.id.as_str()),
            ("repo_root", record.repo_root.as_str()),
            ("name", record.name.as_str()),
            ("path", record.path.as_str()),
        ] {
            if value.trim().is_empty() {
                return Err(FlockError::InvalidRequest(format!(
                    "worktree {field} cannot be empty"
                )));
            }
        }
        let ttl_secs = record
            .ttl_secs
            .map(|value| {
                i64::try_from(value).map_err(|_| {
                    FlockError::InvalidRequest(
                        "worktree ttl_secs exceeds SQLite INTEGER".to_string(),
                    )
                })
            })
            .transpose()?;
        let sparse_paths_json = serde_json::to_string(&record.sparse_paths)?;
        let artifacts_json = serde_json::to_string(&record.artifacts)?;
        let cow_backend = serde_json::to_string(&record.cow_backend)?;
        let mut conn = self.lock_conn()?;
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(|e| FlockError::Storage(e.to_string()))?;

        // Existing installations may already have duplicate names. Refuse new
        // conflicts without making startup depend on a unique-index migration.
        let duplicate: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM worktrees WHERE repo_root = ?1 AND name = ?2 AND id <> ?3)",
            params![record.repo_root, record.name, record.id], |row| row.get(0),
        ).map_err(|e| FlockError::Storage(e.to_string()))?;
        if duplicate {
            return Err(FlockError::InvalidRequest(format!(
                "worktree name '{}' already in use in repository",
                record.name
            )));
        }
        let path_owner: Option<String> = tx
            .query_row(
                "SELECT id FROM worktrees WHERE path = ?1",
                params![record.path],
                |row| row.get(0),
            )
            .optional()
            .map_err(|e| FlockError::Storage(e.to_string()))?;
        if let Some(owner) = path_owner
            && owner != record.id
        {
            return Err(FlockError::InvalidRequest(format!(
                "worktree path '{}' is already owned by '{owner}'",
                record.path
            )));
        }

        tx.execute(
            "INSERT INTO worktrees (
                id, repo_root, name, path, branch, base_ref, cow_backend,
                sparse_paths_json, artifacts_json, room_id, goal_id, session_id,
                ttl_secs, created_at, last_used_at
            ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15)
            ON CONFLICT(id) DO UPDATE SET
                repo_root = excluded.repo_root,
                name = excluded.name,
                path = excluded.path,
                branch = excluded.branch,
                base_ref = excluded.base_ref,
                cow_backend = excluded.cow_backend,
                sparse_paths_json = excluded.sparse_paths_json,
                artifacts_json = excluded.artifacts_json,
                room_id = excluded.room_id,
                goal_id = excluded.goal_id,
                session_id = excluded.session_id,
                ttl_secs = excluded.ttl_secs,
                created_at = excluded.created_at,
                last_used_at = excluded.last_used_at",
            params![
                record.id,
                record.repo_root,
                record.name,
                record.path,
                record.branch,
                record.base_ref,
                cow_backend,
                sparse_paths_json,
                artifacts_json,
                record.room_id,
                record.goal_id,
                record.session_id,
                ttl_secs,
                record.created_at,
                record.last_used_at,
            ],
        )
        .map_err(|e| {
            if e.to_string()
                .contains("UNIQUE constraint failed: worktrees.path")
            {
                FlockError::InvalidRequest(format!(
                    "worktree path '{}' is already owned by another worktree",
                    record.path
                ))
            } else {
                FlockError::Storage(e.to_string())
            }
        })?;
        if let Some(peer) = peer_id {
            let changed = tx.execute(
                "INSERT INTO room_peer_worktrees (room_id, peer_id, worktree_id, changed_at)
                 SELECT id, ?2, ?3, ?4 FROM rooms WHERE id=?1
                 AND EXISTS (SELECT 1 FROM json_each(members_json) WHERE value = ?2)
                 ON CONFLICT(room_id,peer_id) DO UPDATE SET worktree_id=excluded.worktree_id, changed_at=excluded.changed_at",
                params![record.room_id, peer, record.id, flock_core::now_unix_ms()]).map_err(|e| FlockError::Storage(e.to_string()))?;
            if changed == 0 {
                return Err(FlockError::InvalidRequest(
                    "peer_id must identify a member of room_id".into(),
                ));
            }
        }
        tx.commit()
            .map_err(|e| FlockError::Storage(e.to_string()))?;
        Ok(())
    }

    pub fn get_worktree(&self, id: &str) -> Result<Option<WorktreeRecord>> {
        let conn = self.lock_conn()?;
        let sql = format!("SELECT {WORKTREE_COLUMNS} FROM worktrees WHERE id = ?1");
        conn.query_row(&sql, params![id], row_to_worktree)
            .optional()
            .map_err(|e| FlockError::Storage(e.to_string()))
    }

    pub fn get_worktree_by_repo_and_name(
        &self,
        repo_root: &str,
        name: &str,
    ) -> Result<Option<WorktreeRecord>> {
        let conn = self.lock_conn()?;
        let sql =
            format!("SELECT {WORKTREE_COLUMNS} FROM worktrees WHERE repo_root = ?1 AND name = ?2");
        let mut stmt = conn
            .prepare(&sql)
            .map_err(|e| FlockError::Storage(e.to_string()))?;
        let mut rows = stmt
            .query_map(params![repo_root, name], row_to_worktree)
            .map_err(|e| FlockError::Storage(e.to_string()))?;
        let first = rows
            .next()
            .transpose()
            .map_err(|e| FlockError::Storage(e.to_string()))?;
        if rows.next().is_some() {
            return Err(FlockError::InvalidRequest(format!(
                "ambiguous worktree name '{name}', use its id"
            )));
        }
        Ok(first)
    }

    pub fn list_worktrees(
        &self,
        repo_root: Option<&str>,
        room_id: Option<&str>,
        goal_id: Option<&str>,
    ) -> Result<Vec<WorktreeRecord>> {
        let conn = self.lock_conn()?;
        let mut conditions = Vec::new();
        let mut values = Vec::new();
        if let Some(repo_root) = repo_root {
            conditions.push("repo_root = ?".to_string());
            values.push(SqlValue::Text(repo_root.to_string()));
        }
        if let Some(room_id) = room_id {
            conditions.push(
                "(room_id = ? OR id IN (SELECT worktree_id FROM rooms WHERE id = ?))".to_string(),
            );
            values.push(SqlValue::Text(room_id.to_string()));
            values.push(SqlValue::Text(room_id.to_string()));
        }
        if let Some(goal_id) = goal_id {
            conditions.push("goal_id = ?".to_string());
            values.push(SqlValue::Text(goal_id.to_string()));
        }
        let mut sql = format!("SELECT {WORKTREE_COLUMNS} FROM worktrees");
        if !conditions.is_empty() {
            sql.push_str(" WHERE ");
            sql.push_str(&conditions.join(" AND "));
        }
        sql.push_str(" ORDER BY last_used_at DESC, id ASC");
        let mut stmt = conn
            .prepare(&sql)
            .map_err(|e| FlockError::Storage(e.to_string()))?;
        let rows = stmt
            .query_map(params_from_iter(values), row_to_worktree)
            .map_err(|e| FlockError::Storage(e.to_string()))?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row.map_err(|e| FlockError::Storage(e.to_string()))?);
        }
        Ok(out)
    }

    pub fn touch_worktree(&self, id: &str, ts: i64) -> Result<bool> {
        let conn = self.lock_conn()?;
        let changed = conn
            .execute(
                "UPDATE worktrees SET last_used_at = ?2 WHERE id = ?1",
                params![id, ts],
            )
            .map_err(|e| FlockError::Storage(e.to_string()))?;
        Ok(changed > 0)
    }

    /// A clean HEAD can still belong to a running task.
    pub fn worktree_in_use(&self, wt: &WorktreeRecord) -> Result<Option<&'static str>> {
        let conn = self.lock_conn()?;
        let reason: i64 = conn.query_row(
            "SELECT CASE
            WHEN EXISTS(SELECT 1 FROM worktrees WHERE repo_root = ?2 AND id <> ?1) THEN 5
            WHEN EXISTS(SELECT 1 FROM rooms WHERE archived = 0 AND
                (worktree_id = ?1 OR default_cwd = ?2 OR id = ?3)) THEN 1
            WHEN EXISTS(SELECT 1 FROM goals WHERE status NOT IN ('completed','failed','cancelled')
                AND (id = ?4 OR workspace_path = ?2 OR canonical_workspace = ?2)) THEN 2
            WHEN EXISTS(SELECT 1 FROM sessions WHERE run_state IN (?6,?7)
                AND (session_id = ?5 OR workspace_path = ?2 OR
                substr(workspace_path, 1, length(?2) + 1) IN (?2 || '/', ?2 || char(92)))) THEN 3
            WHEN EXISTS(SELECT 1 FROM deliveries d WHERE d.status IN (?8,?9)
                AND (d.room_id = ?3 OR d.target_session = ?5 OR
                d.room_id IN (SELECT id FROM rooms WHERE worktree_id = ?1)
                OR CASE WHEN json_valid(d.session_strategy_json) THEN json_extract(d.session_strategy_json, '$.cwd') = ?2 ELSE 0 END)) THEN 4
            ELSE 0 END",
            params![wt.id,wt.path,wt.room_id,wt.goal_id,wt.session_id,
                serde_json::to_string(&flock_core::RunState::Busy)?,
                serde_json::to_string(&flock_core::RunState::WaitingApproval)?,
                serde_json::to_string(&flock_core::DeliveryStatus::Queued)?,
                serde_json::to_string(&flock_core::DeliveryStatus::Dispatched)?], |row| row.get(0),
        ).map_err(|e| FlockError::Storage(e.to_string()))?;
        Ok(match reason {
            1 => Some("active room"),
            2 => Some("active goal"),
            3 => Some("active session"),
            4 => Some("pending delivery"),
            5 => Some("parent of a managed checkout"),
            _ => None,
        })
    }

    pub fn delete_worktree(&self, id: &str) -> Result<bool> {
        let mut conn = self.lock_conn()?;
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(|e| FlockError::Storage(e.to_string()))?;
        tx.execute(
            "UPDATE room_peer_worktrees SET worktree_id=NULL, changed_at=?2 WHERE worktree_id=?1",
            params![id, flock_core::now_unix_ms()],
        )
        .map_err(|e| FlockError::Storage(e.to_string()))?;
        tx.execute("UPDATE rooms SET worktree_id = NULL, default_cwd = NULL, updated_at = ?2,
            workspace_changed_at = ?2 WHERE worktree_id = ?1 OR (worktree_id IS NULL AND default_cwd = (SELECT path FROM worktrees WHERE id = ?1))",
            params![id,flock_core::now_unix_ms()]).map_err(|e| FlockError::Storage(e.to_string()))?;
        let deleted = tx
            .execute("DELETE FROM worktrees WHERE id = ?1", params![id])
            .map_err(|e| FlockError::Storage(e.to_string()))?;
        tx.commit()
            .map_err(|e| FlockError::Storage(e.to_string()))?;
        Ok(deleted > 0)
    }
}

fn row_to_worktree(row: &rusqlite::Row<'_>) -> rusqlite::Result<WorktreeRecord> {
    let cow_backend_raw: String = row.get(6)?;
    let sparse_paths_raw: String = row.get(7)?;
    let artifacts_raw: String = row.get(8)?;
    let ttl_secs: Option<i64> = row.get(12)?;
    let ttl_secs = ttl_secs
        .map(|value| {
            u64::try_from(value).map_err(|_| {
                rusqlite::Error::FromSqlConversionFailure(
                    12,
                    rusqlite::types::Type::Integer,
                    Box::new(std::io::Error::new(
                        std::io::ErrorKind::InvalidData,
                        "negative worktree ttl_secs",
                    )),
                )
            })
        })
        .transpose()?;
    let cow_backend = serde_json::from_str(&cow_backend_raw).map_err(|error| {
        rusqlite::Error::FromSqlConversionFailure(6, rusqlite::types::Type::Text, Box::new(error))
    })?;
    let sparse_paths = serde_json::from_str(&sparse_paths_raw).map_err(|error| {
        rusqlite::Error::FromSqlConversionFailure(7, rusqlite::types::Type::Text, Box::new(error))
    })?;
    let artifacts = serde_json::from_str(&artifacts_raw).map_err(|error| {
        rusqlite::Error::FromSqlConversionFailure(8, rusqlite::types::Type::Text, Box::new(error))
    })?;
    Ok(WorktreeRecord {
        id: row.get(0)?,
        repo_root: row.get(1)?,
        name: row.get(2)?,
        path: row.get(3)?,
        branch: row.get(4)?,
        base_ref: row.get(5)?,
        cow_backend,
        sparse_paths,
        artifacts,
        room_id: row.get(9)?,
        goal_id: row.get(10)?,
        session_id: row.get(11)?,
        ttl_secs,
        created_at: row.get(13)?,
        last_used_at: row.get(14)?,
    })
}
