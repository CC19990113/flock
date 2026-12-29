use crate::FlockStore;
use flock_core::{
    FlockError, Result, RoomApproval, RoomApprovalKind, RoomApprovalScope, RoomApprovalSource,
    RoomApprovalStatus,
};
use rusqlite::{Connection, OptionalExtension, params, params_from_iter};
use rusqlite::types::Value as SqlValue;

const ROOM_APPROVAL_COLUMNS: &str = "id, room_id, peer_id, session_id, source, kind, title, detail, payload_json, status, decision_note, scope, created_at, resolved_at";

pub(crate) fn init_room_approvals_schema(conn: &Connection) -> Result<()> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS room_approvals (
            id TEXT PRIMARY KEY,
            room_id TEXT NOT NULL,
            peer_id TEXT NOT NULL,
            session_id TEXT,
            source TEXT NOT NULL,
            kind TEXT NOT NULL,
            title TEXT NOT NULL,
            detail TEXT NOT NULL,
            payload_json TEXT,
            status TEXT NOT NULL,
            decision_note TEXT,
            scope TEXT,
            created_at INTEGER NOT NULL,
            resolved_at INTEGER
        );
        CREATE INDEX IF NOT EXISTS idx_room_approvals_room_created
            ON room_approvals (room_id, created_at DESC);
        CREATE INDEX IF NOT EXISTS idx_room_approvals_status_created
            ON room_approvals (status, created_at DESC);",
    )
    .map_err(|e| FlockError::Storage(e.to_string()))
}

fn map_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<RoomApproval> {
    let source_raw: String = row.get(4)?;
    let kind_raw: String = row.get(5)?;
    let status_raw: String = row.get(9)?;
    let scope_raw: Option<String> = row.get(11)?;
    Ok(RoomApproval {
        id: row.get(0)?,
        room_id: row.get(1)?,
        peer_id: row.get(2)?,
        session_id: row.get(3)?,
        source: RoomApprovalSource::parse_str(&source_raw).unwrap_or(RoomApprovalSource::Mcp),
        kind: RoomApprovalKind::parse_str(&kind_raw).unwrap_or(RoomApprovalKind::Custom),
        title: row.get(6)?,
        detail: row.get(7)?,
        payload_json: row.get(8)?,
        status: RoomApprovalStatus::parse_str(&status_raw).unwrap_or(RoomApprovalStatus::Pending),
        decision_note: row.get(10)?,
        scope: scope_raw.as_deref().and_then(RoomApprovalScope::parse_str),
        created_at: row.get(12)?,
        resolved_at: row.get(13)?,
    })
}

impl FlockStore {
    pub fn insert_room_approval(&self, approval: &RoomApproval) -> Result<()> {
        if approval.id.trim().is_empty() {
            return Err(FlockError::InvalidRequest(
                "room approval id cannot be empty".to_string(),
            ));
        }
        if approval.room_id.trim().is_empty() {
            return Err(FlockError::InvalidRequest(
                "room approval room_id cannot be empty".to_string(),
            ));
        }
        let conn = self.lock_conn()?;
        conn.execute(
            "INSERT INTO room_approvals (
                id, room_id, peer_id, session_id, source, kind, title, detail,
                payload_json, status, decision_note, scope, created_at, resolved_at
            ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14)",
            params![
                approval.id,
                approval.room_id,
                approval.peer_id,
                approval.session_id,
                approval.source.as_str(),
                approval.kind.as_str(),
                approval.title,
                approval.detail,
                approval.payload_json,
                approval.status.as_str(),
                approval.decision_note,
                approval.scope.map(RoomApprovalScope::as_str),
                approval.created_at,
                approval.resolved_at,
            ],
        )
        .map_err(|e| FlockError::Storage(e.to_string()))?;
        Ok(())
    }

    pub fn get_room_approval(&self, id: &str) -> Result<Option<RoomApproval>> {
        let conn = self.lock_conn()?;
        let sql = format!("SELECT {ROOM_APPROVAL_COLUMNS} FROM room_approvals WHERE id = ?1");
        conn.query_row(&sql, params![id], map_row)
            .optional()
            .map_err(|e| FlockError::Storage(e.to_string()))
    }

    pub fn list_room_approvals(
        &self,
        room_id: &str,
        status: Option<RoomApprovalStatus>,
    ) -> Result<Vec<RoomApproval>> {
        self.list_approvals(Some(room_id), status)
    }

    pub fn list_pending_approvals(&self) -> Result<Vec<RoomApproval>> {
        self.list_approvals(None, Some(RoomApprovalStatus::Pending))
    }

    pub fn list_approvals(
        &self,
        room_id: Option<&str>,
        status: Option<RoomApprovalStatus>,
    ) -> Result<Vec<RoomApproval>> {
        let conn = self.lock_conn()?;
        let mut clauses: Vec<&'static str> = Vec::new();
        let mut values: Vec<SqlValue> = Vec::new();
        if let Some(rid) = room_id.map(str::trim).filter(|s| !s.is_empty()) {
            clauses.push("room_id = ?");
            values.push(SqlValue::Text(rid.to_string()));
        }
        if let Some(st) = status {
            clauses.push("status = ?");
            values.push(SqlValue::Text(st.as_str().to_string()));
        }
        let where_sql = if clauses.is_empty() {
            String::new()
        } else {
            format!(" WHERE {}", clauses.join(" AND "))
        };
        let sql = format!(
            "SELECT {ROOM_APPROVAL_COLUMNS} FROM room_approvals{where_sql} ORDER BY created_at DESC, id ASC"
        );
        let mut stmt = conn
            .prepare(&sql)
            .map_err(|e| FlockError::Storage(e.to_string()))?;
        let rows = stmt
            .query_map(params_from_iter(values), map_row)
            .map_err(|e| FlockError::Storage(e.to_string()))?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row.map_err(|e| FlockError::Storage(e.to_string()))?);
        }
        Ok(out)
    }

    /// Atomically transitions a `pending` room approval to a terminal status.
    /// Returns `Ok(None)` when the approval does not exist or is already resolved.
    pub fn resolve_room_approval(
        &self,
        id: &str,
        status: RoomApprovalStatus,
        note: Option<&str>,
        scope: Option<RoomApprovalScope>,
        resolved_at: i64,
    ) -> Result<Option<RoomApproval>> {
        if !status.is_terminal() {
            return Err(FlockError::InvalidRequest(format!(
                "cannot resolve room approval to non-terminal status '{status}'"
            )));
        }
        let normalized_note = note
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        let conn = self.lock_conn()?;
        let changed = conn
            .execute(
                "UPDATE room_approvals
                 SET status = ?2, decision_note = ?3, scope = ?4, resolved_at = ?5
                 WHERE id = ?1 AND status = 'pending'",
                params![
                    id,
                    status.as_str(),
                    normalized_note,
                    scope.map(RoomApprovalScope::as_str),
                    resolved_at,
                ],
            )
            .map_err(|e| FlockError::Storage(e.to_string()))?;
        if changed == 0 {
            return Ok(None);
        }
        let sql = format!("SELECT {ROOM_APPROVAL_COLUMNS} FROM room_approvals WHERE id = ?1");
        conn.query_row(&sql, params![id], map_row)
            .optional()
            .map_err(|e| FlockError::Storage(e.to_string()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample(id: &str, room_id: &str, status: RoomApprovalStatus, created_at: i64) -> RoomApproval {
        RoomApproval {
            id: id.to_string(),
            room_id: room_id.to_string(),
            peer_id: "chatgpt".to_string(),
            session_id: Some("sess-1".to_string()),
            source: RoomApprovalSource::CodexRpc,
            kind: RoomApprovalKind::Command,
            title: "Run tests".to_string(),
            detail: "cargo test".to_string(),
            payload_json: Some("{\"command\":\"cargo test\"}".to_string()),
            status,
            decision_note: None,
            scope: None,
            created_at,
            resolved_at: None,
        }
    }

    #[test]
    fn room_approvals_crud_and_atomic_resolve() {
        let store = FlockStore::open_in_memory().unwrap();
        let a1 = sample("appr-1", "room-a", RoomApprovalStatus::Pending, 100);
        let a2 = sample("appr-2", "room-b", RoomApprovalStatus::Pending, 200);
        let a3 = sample("appr-3", "room-a", RoomApprovalStatus::Denied, 150);
        store.insert_room_approval(&a1).unwrap();
        store.insert_room_approval(&a2).unwrap();
        store.insert_room_approval(&a3).unwrap();

        assert_eq!(store.get_room_approval("appr-1").unwrap(), Some(a1.clone()));
        assert_eq!(store.get_room_approval("missing").unwrap(), None);

        let pending = store.list_pending_approvals().unwrap();
        assert_eq!(
            pending.iter().map(|a| a.id.as_str()).collect::<Vec<_>>(),
            vec!["appr-2", "appr-1"]
        );

        let room_a_all = store.list_room_approvals("room-a", None).unwrap();
        assert_eq!(room_a_all.len(), 2);
        let room_a_pending = store
            .list_room_approvals("room-a", Some(RoomApprovalStatus::Pending))
            .unwrap();
        assert_eq!(room_a_pending.len(), 1);
        assert_eq!(room_a_pending[0].id, "appr-1");

        let resolved = store
            .resolve_room_approval(
                "appr-1",
                RoomApprovalStatus::Approved,
                Some("  looks good  "),
                Some(RoomApprovalScope::Session),
                500,
            )
            .unwrap()
            .expect("should resolve pending");
        assert_eq!(resolved.status, RoomApprovalStatus::Approved);
        assert_eq!(resolved.decision_note.as_deref(), Some("looks good"));
        assert_eq!(resolved.scope, Some(RoomApprovalScope::Session));
        assert_eq!(resolved.resolved_at, Some(500));

        // Second resolve must be a no-op returning None.
        let second = store
            .resolve_room_approval(
                "appr-1",
                RoomApprovalStatus::Denied,
                Some("too late"),
                Some(RoomApprovalScope::Once),
                600,
            )
            .unwrap();
        assert_eq!(second, None);

        // Reject non-terminal resolve target.
        assert!(store
            .resolve_room_approval("appr-2", RoomApprovalStatus::Pending, None, None, 700)
            .is_err());
    }
}
