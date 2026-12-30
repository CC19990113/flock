use crate::FlockStore;
use flock_core::{
    now_unix_ms, FlockError, ManifestEntryKind, ProjectionRole, ProjectionStatus, Result,
    WorkspaceManifest, WorkspaceProjectionRecord,
};
use rusqlite::{params, OptionalExtension};
use std::collections::BTreeSet;

const PROJECTION_COLUMNS: &str = "id, role, peer_hub_id, origin_node_id, origin_workspace, sandbox_path, status, base_revision, head_revision, candidate_revision, base_manifest_json, candidate_manifest_json, file_count, size_bytes, conflict_summary_json, last_backup_dir, last_error, confirmed, created_at, updated_at, expires_at, origin_acked_at";

fn row_to_projection(row: &rusqlite::Row<'_>) -> rusqlite::Result<WorkspaceProjectionRecord> {
    let role_raw: String = row.get(1)?;
    let status_raw: String = row.get(6)?;
    let file_count: i64 = row.get(12)?;
    let size_bytes: i64 = row.get(13)?;
    let confirmed_int: i64 = row.get(17)?;
    Ok(WorkspaceProjectionRecord {
        id: row.get(0)?,
        role: ProjectionRole::from_db_str(&role_raw),
        peer_hub_id: row.get(2)?,
        origin_node_id: row.get(3)?,
        origin_workspace: row.get(4)?,
        sandbox_path: row.get(5)?,
        status: ProjectionStatus::from_db_str(&status_raw),
        base_revision: row.get(7)?,
        head_revision: row.get(8)?,
        candidate_revision: row.get(9)?,
        base_manifest_json: row.get(10)?,
        candidate_manifest_json: row.get(11)?,
        file_count: file_count.max(0) as u64,
        size_bytes: size_bytes.max(0) as u64,
        conflict_summary_json: row.get(14)?,
        last_backup_dir: row.get(15)?,
        last_error: row.get(16)?,
        confirmed: confirmed_int != 0,
        created_at: row.get(18)?,
        updated_at: row.get(19)?,
        expires_at: row.get(20)?,
        origin_acked_at: row.get(21)?,
    })
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProjectionLockLease {
    pub projection_id: String,
    pub holder_task_id: String,
    pub writer_epoch: u64,
    pub locked_at: i64,
    pub lease_until: i64,
}

impl FlockStore {
    pub fn upsert_workspace_projection(&self, rec: &WorkspaceProjectionRecord) -> Result<()> {
        let conn = self.lock_conn()?;
        conn.execute(
            "INSERT INTO workspace_projections (
                id, role, peer_hub_id, origin_node_id, origin_workspace, sandbox_path,
                status, base_revision, head_revision, candidate_revision,
                base_manifest_json, candidate_manifest_json, file_count, size_bytes,
                conflict_summary_json, last_backup_dir, last_error, confirmed,
                created_at, updated_at, expires_at, origin_acked_at
             ) VALUES (
                ?1, ?2, ?3, ?4, ?5, ?6,
                ?7, ?8, ?9, ?10,
                ?11, ?12, ?13, ?14,
                ?15, ?16, ?17, ?18,
                ?19, ?20, ?21, ?22
             )
             ON CONFLICT(id) DO UPDATE SET
                role = excluded.role,
                peer_hub_id = excluded.peer_hub_id,
                origin_node_id = excluded.origin_node_id,
                origin_workspace = excluded.origin_workspace,
                sandbox_path = excluded.sandbox_path,
                status = excluded.status,
                base_revision = excluded.base_revision,
                head_revision = excluded.head_revision,
                candidate_revision = excluded.candidate_revision,
                base_manifest_json = excluded.base_manifest_json,
                candidate_manifest_json = excluded.candidate_manifest_json,
                file_count = excluded.file_count,
                size_bytes = excluded.size_bytes,
                conflict_summary_json = excluded.conflict_summary_json,
                last_backup_dir = excluded.last_backup_dir,
                last_error = excluded.last_error,
                confirmed = excluded.confirmed,
                updated_at = excluded.updated_at,
                expires_at = excluded.expires_at,
                origin_acked_at = excluded.origin_acked_at",
            params![
                rec.id,
                rec.role.as_str(),
                rec.peer_hub_id,
                rec.origin_node_id,
                rec.origin_workspace,
                rec.sandbox_path,
                rec.status.as_str(),
                rec.base_revision,
                rec.head_revision,
                rec.candidate_revision,
                rec.base_manifest_json,
                rec.candidate_manifest_json,
                rec.file_count as i64,
                rec.size_bytes as i64,
                rec.conflict_summary_json,
                rec.last_backup_dir,
                rec.last_error,
                if rec.confirmed { 1i64 } else { 0i64 },
                rec.created_at,
                rec.updated_at,
                rec.expires_at,
                rec.origin_acked_at,
            ],
        )
        .map_err(|e| FlockError::Storage(e.to_string()))?;
        Ok(())
    }

    pub fn get_workspace_projection(&self, id: &str) -> Result<Option<WorkspaceProjectionRecord>> {
        let conn = self.lock_conn()?;
        let sql = format!("SELECT {PROJECTION_COLUMNS} FROM workspace_projections WHERE id = ?1");
        conn.query_row(&sql, params![id], row_to_projection)
            .optional()
            .map_err(|e| FlockError::Storage(e.to_string()))
    }

    pub fn list_workspace_projections(&self) -> Result<Vec<WorkspaceProjectionRecord>> {
        let conn = self.lock_conn()?;
        let sql = format!(
            "SELECT {PROJECTION_COLUMNS} FROM workspace_projections ORDER BY updated_at DESC, id ASC"
        );
        let mut stmt = conn
            .prepare(&sql)
            .map_err(|e| FlockError::Storage(e.to_string()))?;
        let rows = stmt
            .query_map([], row_to_projection)
            .map_err(|e| FlockError::Storage(e.to_string()))?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r.map_err(|e| FlockError::Storage(e.to_string()))?);
        }
        Ok(out)
    }

    pub fn delete_workspace_projection(&self, id: &str) -> Result<Option<WorkspaceProjectionRecord>> {
        let existing = self.get_workspace_projection(id)?;
        let conn = self.lock_conn()?;
        conn.execute(
            "DELETE FROM workspace_projection_locks WHERE projection_id = ?1",
            params![id],
        )
        .map_err(|e| FlockError::Storage(e.to_string()))?;
        conn.execute("DELETE FROM workspace_projections WHERE id = ?1", params![id])
            .map_err(|e| FlockError::Storage(e.to_string()))?;
        Ok(existing)
    }

    pub fn list_expired_workspace_projections(
        &self,
        now_ms: i64,
    ) -> Result<Vec<WorkspaceProjectionRecord>> {
        let conn = self.lock_conn()?;
        let sql = format!(
            "SELECT {PROJECTION_COLUMNS} FROM workspace_projections
             WHERE role = 'worker' AND expires_at IS NOT NULL AND expires_at <= ?1
               AND NOT EXISTS (
                   SELECT 1 FROM workspace_projection_locks l
                   WHERE l.projection_id = workspace_projections.id AND l.lease_until > ?1
               )
             ORDER BY expires_at ASC"
        );
        let mut stmt = conn
            .prepare(&sql)
            .map_err(|e| FlockError::Storage(e.to_string()))?;
        let rows = stmt
            .query_map(params![now_ms], row_to_projection)
            .map_err(|e| FlockError::Storage(e.to_string()))?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r.map_err(|e| FlockError::Storage(e.to_string()))?);
        }
        Ok(out)
    }

    /// Acquires an exclusive cross-origin single-writer lock on `projection_id`.
    /// Returns `Ok(Some(lease))` when acquired/renewed by the same holder, or `Ok(None)` when busy.
    pub fn try_acquire_projection_lock(
        &self,
        projection_id: &str,
        holder_task_id: &str,
        lease_ms: i64,
    ) -> Result<Option<ProjectionLockLease>> {
        let now = now_unix_ms();
        let lease_until = now.saturating_add(lease_ms.max(1_000));
        let mut conn = self.lock_conn()?;
        let tx = conn
            .transaction()
            .map_err(|e| FlockError::Storage(e.to_string()))?;
        let existing: Option<(String, i64, i64)> = tx
            .query_row(
                "SELECT holder_task_id, writer_epoch, lease_until
                 FROM workspace_projection_locks WHERE projection_id = ?1",
                params![projection_id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()
            .map_err(|e| FlockError::Storage(e.to_string()))?;

        match existing {
            Some((holder, _epoch, until)) if holder != holder_task_id && until > now => Ok(None),
            Some((holder, epoch, _)) if holder == holder_task_id => {
                tx.execute(
                    "UPDATE workspace_projection_locks SET lease_until = ?2 WHERE projection_id = ?1",
                    params![projection_id, lease_until],
                )
                .map_err(|e| FlockError::Storage(e.to_string()))?;
                tx.commit().map_err(|e| FlockError::Storage(e.to_string()))?;
                Ok(Some(ProjectionLockLease {
                    projection_id: projection_id.to_string(),
                    holder_task_id: holder_task_id.to_string(),
                    writer_epoch: epoch.max(1) as u64,
                    locked_at: now,
                    lease_until,
                }))
            }
            Some((_, epoch, _)) => {
                let next_epoch = epoch.max(0) + 1;
                tx.execute(
                    "UPDATE workspace_projection_locks
                     SET holder_task_id = ?2, writer_epoch = ?3, locked_at = ?4, lease_until = ?5
                     WHERE projection_id = ?1",
                    params![projection_id, holder_task_id, next_epoch, now, lease_until],
                )
                .map_err(|e| FlockError::Storage(e.to_string()))?;
                tx.commit().map_err(|e| FlockError::Storage(e.to_string()))?;
                Ok(Some(ProjectionLockLease {
                    projection_id: projection_id.to_string(),
                    holder_task_id: holder_task_id.to_string(),
                    writer_epoch: next_epoch as u64,
                    locked_at: now,
                    lease_until,
                }))
            }
            None => {
                tx.execute(
                    "INSERT INTO workspace_projection_locks
                        (projection_id, holder_task_id, writer_epoch, locked_at, lease_until)
                     VALUES (?1, ?2, 1, ?3, ?4)",
                    params![projection_id, holder_task_id, now, lease_until],
                )
                .map_err(|e| FlockError::Storage(e.to_string()))?;
                tx.commit().map_err(|e| FlockError::Storage(e.to_string()))?;
                Ok(Some(ProjectionLockLease {
                    projection_id: projection_id.to_string(),
                    holder_task_id: holder_task_id.to_string(),
                    writer_epoch: 1,
                    locked_at: now,
                    lease_until,
                }))
            }
        }
    }

    pub fn release_owned_projection_lock(&self, projection_id: &str, holder: &str) -> Result<bool> {
        self.lock_conn()?.execute(
            "DELETE FROM workspace_projection_locks WHERE projection_id=?1 AND holder_task_id=?2",
            params![projection_id, holder],
        ).map(|count| count == 1).map_err(|e| FlockError::Storage(e.to_string()))
    }

    pub fn touch_projection_ack(&self, projection_id: &str, origin: &str, now: i64, expires_at: i64) -> Result<()> {
        // Do not write a stale manifest back over a concurrent promotion.
        self.lock_conn()?.execute(
            "UPDATE workspace_projections SET origin_acked_at=?3, updated_at=?3, expires_at=?4
             WHERE id=?1 AND role='worker' AND origin_node_id=?2",
            params![projection_id, origin, now, expires_at],
        ).map_err(|e| FlockError::Storage(e.to_string()))?;
        Ok(())
    }

    pub fn release_projection_lock(
        &self,
        projection_id: &str,
        holder_task_id: Option<&str>,
    ) -> Result<()> {
        let conn = self.lock_conn()?;
        match holder_task_id {
            Some(holder) => {
                conn.execute(
                    "DELETE FROM workspace_projection_locks WHERE projection_id = ?1 AND holder_task_id = ?2",
                    params![projection_id, holder],
                )
            }
            None => conn.execute(
                "DELETE FROM workspace_projection_locks WHERE projection_id = ?1",
                params![projection_id],
            ),
        }
        .map_err(|e| FlockError::Storage(e.to_string()))?;
        Ok(())
    }

    /// Releases any projection locks held by `holder_task_id` (used when an inbound goal task finishes or cancels).
    /// Intentionally does NOT delete any sandbox directory — sandboxes persist until origin ack + TTL or user deletion.
    pub fn release_projection_locks_by_holder(&self, holder_task_id: &str) -> Result<()> {
        let conn = self.lock_conn()?;
        conn.execute(
            "DELETE FROM workspace_projection_locks WHERE holder_task_id = ?1",
            params![holder_task_id],
        )
        .map_err(|e| FlockError::Storage(e.to_string()))?;
        Ok(())
    }

    /// Bound the wait for an origin ACK without reviving an expired writer.
    pub fn hold_loop_projection_for_ack(&self, holder: &str, now: i64) -> Result<()> {
        self.lock_conn()?.execute(
            "UPDATE workspace_projection_locks SET lease_until=?2
             WHERE holder_task_id=?1 AND lease_until>?3",
            params![holder, now.saturating_add(180_000), now],
        ).map_err(|e| FlockError::Storage(e.to_string()))?;
        Ok(())
    }

    /// Extends `lease_until` for all projection locks currently held by `holder_task_id`.
    /// Returns the number of lock rows renewed.
    pub fn renew_projection_locks_by_holder(
        &self,
        holder_task_id: &str,
        lease_ms: i64,
    ) -> Result<usize> {
        let lease_until = now_unix_ms().saturating_add(lease_ms.max(1_000));
        let conn = self.lock_conn()?;
        let updated = conn
            .execute(
                "UPDATE workspace_projection_locks SET lease_until = ?2 WHERE holder_task_id = ?1",
                params![holder_task_id, lease_until],
            )
            .map_err(|e| FlockError::Storage(e.to_string()))?;
        Ok(updated)
    }

    /// Atomically verifies `expected_head` against the current stored `head_revision` and writes `rec`.
    /// Rejects omitted `expected_head` when an existing row already has a committed `head_revision`.
    pub fn commit_worker_projection_cas(
        &self,
        rec: &WorkspaceProjectionRecord,
        expected_head: Option<&str>,
    ) -> Result<()> {
        let mut conn = self.lock_conn()?;
        let tx = conn
            .transaction()
            .map_err(|e| FlockError::Storage(e.to_string()))?;
        let current_head: Option<Option<String>> = tx
            .query_row(
                "SELECT head_revision FROM workspace_projections WHERE id = ?1",
                params![rec.id],
                |r| r.get(0),
            )
            .optional()
            .map_err(|e| FlockError::Storage(e.to_string()))?;
        match current_head {
            Some(existing) => {
                if existing.as_deref() != expected_head {
                    return Err(FlockError::InvalidRequest(format!(
                        "atomic CAS conflict on projection '{}': expected head {:?}, actual {:?}",
                        rec.id, expected_head, existing
                    )));
                }
            }
            None => {
                if expected_head.is_some() {
                    return Err(FlockError::InvalidRequest(format!(
                        "atomic CAS conflict on projection '{}': projection does not exist for expected head {:?}",
                        rec.id, expected_head
                    )));
                }
            }
        }
        tx.execute(
            "INSERT INTO workspace_projections (
                id, role, peer_hub_id, origin_node_id, origin_workspace, sandbox_path,
                status, base_revision, head_revision, candidate_revision,
                base_manifest_json, candidate_manifest_json, file_count, size_bytes,
                conflict_summary_json, last_backup_dir, last_error, confirmed,
                created_at, updated_at, expires_at, origin_acked_at
             ) VALUES (
                ?1, ?2, ?3, ?4, ?5, ?6,
                ?7, ?8, ?9, ?10,
                ?11, ?12, ?13, ?14,
                ?15, ?16, ?17, ?18,
                ?19, ?20, ?21, ?22
             )
             ON CONFLICT(id) DO UPDATE SET
                role = excluded.role,
                origin_node_id = excluded.origin_node_id,
                sandbox_path = excluded.sandbox_path,
                status = excluded.status,
                base_revision = excluded.base_revision,
                head_revision = excluded.head_revision,
                candidate_revision = excluded.candidate_revision,
                base_manifest_json = excluded.base_manifest_json,
                candidate_manifest_json = excluded.candidate_manifest_json,
                file_count = excluded.file_count,
                size_bytes = excluded.size_bytes,
                last_error = excluded.last_error,
                confirmed = excluded.confirmed,
                updated_at = excluded.updated_at,
                expires_at = excluded.expires_at",
            params![
                rec.id,
                rec.role.as_str(),
                rec.peer_hub_id,
                rec.origin_node_id,
                rec.origin_workspace,
                rec.sandbox_path,
                rec.status.as_str(),
                rec.base_revision,
                rec.head_revision,
                rec.candidate_revision,
                rec.base_manifest_json,
                rec.candidate_manifest_json,
                rec.file_count as i64,
                rec.size_bytes as i64,
                rec.conflict_summary_json,
                rec.last_backup_dir,
                rec.last_error,
                if rec.confirmed { 1i64 } else { 0i64 },
                rec.created_at,
                rec.updated_at,
                rec.expires_at,
                rec.origin_acked_at,
            ],
        )
        .map_err(|e| FlockError::Storage(e.to_string()))?;
        tx.commit().map_err(|e| FlockError::Storage(e.to_string()))?;
        Ok(())
    }

    /// Atomically promotes a worker projection's staged candidate revision to `base`/`head`
    /// once origin has applied it, preventing round-2 CAS divergence.
    pub fn promote_worker_projection_candidate_cas(
        &self,
        projection_id: &str,
        promote_revision: &str,
        now_ms: i64,
        expires_at: i64,
    ) -> Result<bool> {
        self.promote_projection_for_holder(projection_id, promote_revision, now_ms, expires_at, None)
    }

    /// For loop handoffs, advance the worker revision and release its exact writer in one transaction.
    pub fn promote_projection_for_holder(
        &self,
        projection_id: &str,
        promote_revision: &str,
        now_ms: i64,
        expires_at: i64,
        holder: Option<&str>,
    ) -> Result<bool> {
        let mut conn = self.lock_conn()?;
        let tx = conn
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
            .map_err(|e| FlockError::Storage(e.to_string()))?;
        let row: Option<(Option<String>, Option<String>)> = tx
            .query_row(
                "SELECT candidate_revision, candidate_manifest_json
                 FROM workspace_projections WHERE id = ?1 AND role = 'worker'
                 AND (?2 IS NOT NULL OR NOT EXISTS (
                     SELECT 1 FROM workspace_projection_locks
                     WHERE projection_id=?1 AND lease_until>?3 AND holder_task_id GLOB '*-attempt-*-loop'
                 ))",
                params![projection_id, holder, now_ms],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()
            .map_err(|e| FlockError::Storage(e.to_string()))?;
        let Some((Some(cand_rev), Some(cand_json))) = row else {
            return Ok(false);
        };
        if cand_rev != promote_revision {
            return Ok(false);
        }
        if let Some(id) = holder {
            let released = tx.execute(
                "DELETE FROM workspace_projection_locks
                 WHERE projection_id=?1 AND holder_task_id=?2 AND lease_until>?3",
                params![projection_id, id, now_ms],
            ).map_err(|e| FlockError::Storage(e.to_string()))?;
            if released != 1 {
                return Ok(false);
            }
        }
        tx.execute(
            "UPDATE workspace_projections
             SET base_revision = ?2,
                 head_revision = ?2,
                 base_manifest_json = ?3,
                 candidate_revision = NULL,
                 candidate_manifest_json = NULL,
                 status = 'ready',
                 origin_acked_at = ?4,
                 expires_at = ?5,
                 updated_at = ?4
             WHERE id = ?1 AND role = 'worker'",
            params![projection_id, cand_rev, cand_json, now_ms, expires_at],
        )
        .map_err(|e| FlockError::Storage(e.to_string()))?;
        tx.commit().map_err(|e| FlockError::Storage(e.to_string()))?;
        Ok(true)
    }

    /// Collects every BLAKE3 blob hash referenced by active `base_manifest_json` or
    /// `candidate_manifest_json` across all stored projections.
    pub fn list_active_projection_blob_hashes(&self) -> Result<BTreeSet<String>> {
        let recs = self.list_workspace_projections()?;
        let mut keep = BTreeSet::new();
        for rec in recs {
            for raw in [rec.base_manifest_json, rec.candidate_manifest_json]
                .into_iter()
                .flatten()
            {
                let manifest = serde_json::from_str::<WorkspaceManifest>(&raw).map_err(|e| {
                    FlockError::Storage(format!(
                        "invalid active manifest for projection {}: {e}",
                        rec.id
                    ))
                })?;
                for entry in manifest.entries {
                    if entry.kind == ManifestEntryKind::Regular {
                        let hash = entry.blake3.ok_or_else(|| {
                            FlockError::Storage(format!(
                                "missing blob digest for projection {}",
                                rec.id
                            ))
                        })?;
                        if hash.len() != 64 || !hash.bytes().all(|b| b.is_ascii_hexdigit()) {
                            return Err(FlockError::Storage(format!(
                                "invalid blob digest for projection {}",
                                rec.id
                            )));
                        }
                        keep.insert(hash.to_ascii_lowercase());
                    }
                }
            }
        }
        Ok(keep)
    }
}
