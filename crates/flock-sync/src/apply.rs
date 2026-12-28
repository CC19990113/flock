use crate::blob_store::BlobStore;
use crate::filter::{ensure_no_symlink_ancestors, is_safe_apply_target, scan_bytes_for_secrets, validate_safe_id};
use crate::manifest::{
    hash_file_stable, is_eol_only_diff, is_executable, regular_entries_map, set_executable,
    validate_revision_id,
};
use flock_core::{
    FlockError, ManifestEntry, ManifestEntryKind, ProjectionApplyConflict, ProjectionApplyResult,
    ProjectionFileDiff, Result, WorkspaceManifest,
};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use uuid::Uuid;

#[derive(Debug, Clone)]
pub enum PlannedOp {
    Write {
        path: String,
        blake3: String,
        executable: bool,
        base_hash: Option<String>,
        change: &'static str,
    },
    Delete {
        path: String,
        base_hash: String,
    },
}

#[derive(Debug, Clone)]
pub struct ApplyPlan {
    pub ops: Vec<PlannedOp>,
    pub conflicts: Vec<ProjectionApplyConflict>,
    pub diffs: Vec<ProjectionFileDiff>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct BackupRecord {
    pub path: String,
    pub existed: bool,
    pub executable: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub backup_rel: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct BackupManifest {
    pub projection_id: String,
    pub revision: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pre_apply_revision: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pre_apply_manifest_json: Option<String>,
    pub entries: Vec<BackupRecord>,
}

#[derive(Debug, Clone)]
pub struct RollbackOutcome {
    pub restored_files: usize,
    pub pre_apply_revision: Option<String>,
    pub pre_apply_manifest_json: Option<String>,
}

/// Computes a strict 3-way apply plan between `base`, `candidate`, and current files in `local_root`.
/// Any path where `local_hash != base_hash` (or colliding untracked file) is recorded as a `Conflict`.
pub fn plan_apply(
    base: &WorkspaceManifest,
    candidate: &WorkspaceManifest,
    local_root: &Path,
    blob_store: &BlobStore,
) -> Result<ApplyPlan> {
    let base_map = regular_entries_map(base);
    let mut ops = Vec::new();
    let mut conflicts = Vec::new();
    let mut diffs = Vec::new();

    let mut cand_regular: BTreeMap<&str, &ManifestEntry> = BTreeMap::new();
    let mut cand_tombstones: BTreeSet<&str> = BTreeSet::new();
    for entry in &candidate.entries {
        match entry.kind {
            ManifestEntryKind::Regular => {
                cand_regular.insert(entry.path.as_str(), entry);
            }
            ManifestEntryKind::Tombstone => {
                cand_tombstones.insert(entry.path.as_str());
            }
        }
    }

    // Check added & modified entries.
    for (rel, cand_entry) in &cand_regular {
        let clean = match is_safe_apply_target(rel) {
            Ok(p) => p,
            Err(e) => {
                conflicts.push(ProjectionApplyConflict {
                    path: (*rel).to_string(),
                    reason: format!("unsafe_target: {e}"),
                    base_hash: base_map.get(*rel).and_then(|b| b.blake3.clone()),
                    local_hash: None,
                    remote_hash: cand_entry.blake3.clone(),
                });
                continue;
            }
        };
        if let Err(e) = ensure_no_symlink_ancestors(local_root, &clean) {
            conflicts.push(ProjectionApplyConflict {
                path: clean,
                reason: format!("symlink_ancestor: {e}"),
                base_hash: base_map.get(*rel).and_then(|b| b.blake3.clone()),
                local_hash: None,
                remote_hash: cand_entry.blake3.clone(),
            });
            continue;
        }

        let remote_hash = cand_entry.blake3.as_deref().unwrap_or("");
        let base_entry = base_map.get(*rel);
        let base_hash = base_entry.and_then(|b| b.blake3.as_deref());
        let base_exec = base_entry.is_some_and(|b| b.executable);

        // Skip entries completely unchanged from base.
        if base_hash == Some(remote_hash) && base_exec == cand_entry.executable {
            continue;
        }

        let local_path = local_root.join(&clean);
        let (local_hash, local_bytes) = if local_path.is_file() {
            let (h, _, _) = hash_file_stable(&local_path, &clean, false)?;
            let b = fs::read(&local_path).ok();
            (Some(h), b)
        } else {
            (None, None)
        };

        let remote_bytes = blob_store.get_raw_bytes(remote_hash).ok();
        let eol_only = match (local_bytes.as_deref(), remote_bytes.as_deref()) {
            (Some(lb), Some(rb)) => is_eol_only_diff(lb, rb),
            _ => false,
        };
        let change = if base_entry.is_none() { "added" } else { "modified" };
        let unified_diff = build_compact_diff(
            &clean,
            local_bytes.as_deref(),
            remote_bytes.as_deref(),
            change,
        );
        diffs.push(ProjectionFileDiff {
            path: clean.clone(),
            change: change.to_string(),
            unified_diff,
            eol_only,
        });

        // Already matches remote desired content -> idempotent no-op.
        if local_hash.as_deref() == Some(remote_hash)
            && let Ok(meta) = fs::metadata(&local_path)
            && is_executable(&meta) == cand_entry.executable
        {
            continue;
        }

        let conflict_reason = match (base_hash, local_hash.as_deref()) {
            (None, Some(_)) => Some("local_untracked_file_exists"),
            (Some(bh), Some(lh)) if lh != bh => Some("local_modified_since_base"),
            (Some(_), None) => Some("local_deleted_since_base"),
            _ => None,
        };
        if let Some(reason) = conflict_reason {
            conflicts.push(ProjectionApplyConflict {
                path: clean,
                reason: reason.to_string(),
                base_hash: base_hash.map(str::to_string),
                local_hash,
                remote_hash: Some(remote_hash.to_string()),
            });
            continue;
        }

        ops.push(PlannedOp::Write {
            path: clean,
            blake3: remote_hash.to_string(),
            executable: cand_entry.executable,
            base_hash: base_hash.map(str::to_string),
            change,
        });
    }

    // Check deletions (explicit tombstone or omitted base entry).
    let mut delete_candidates: BTreeSet<&str> = cand_tombstones;
    for path in base_map.keys() {
        if !cand_regular.contains_key(path.as_str()) {
            delete_candidates.insert(path.as_str());
        }
    }
    for rel in delete_candidates {
        let Some(base_entry) = base_map.get(rel) else {
            continue;
        };
        let Some(base_hash) = base_entry.blake3.as_deref() else {
            continue;
        };
        let clean = match is_safe_apply_target(rel) {
            Ok(p) => p,
            Err(e) => {
                conflicts.push(ProjectionApplyConflict {
                    path: rel.to_string(),
                    reason: format!("unsafe_delete: {e}"),
                    base_hash: Some(base_hash.to_string()),
                    local_hash: None,
                    remote_hash: None,
                });
                continue;
            }
        };
        let local_path = local_root.join(&clean);
        if !local_path.exists() {
            // Already deleted locally -> idempotent.
            continue;
        }
        if let Err(e) = ensure_no_symlink_ancestors(local_root, &clean) {
            conflicts.push(ProjectionApplyConflict {
                path: clean,
                reason: format!("symlink_ancestor: {e}"),
                base_hash: Some(base_hash.to_string()),
                local_hash: None,
                remote_hash: None,
            });
            continue;
        }
        let (local_hash, _, _) = hash_file_stable(&local_path, &clean, false)?;
        let local_bytes = fs::read(&local_path).ok();
        diffs.push(ProjectionFileDiff {
            path: clean.clone(),
            change: "deleted".to_string(),
            unified_diff: build_compact_diff(&clean, local_bytes.as_deref(), None, "deleted"),
            eol_only: false,
        });
        if local_hash != base_hash {
            conflicts.push(ProjectionApplyConflict {
                path: clean,
                reason: "delete_conflict_local_modified".to_string(),
                base_hash: Some(base_hash.to_string()),
                local_hash: Some(local_hash),
                remote_hash: None,
            });
            continue;
        }
        ops.push(PlannedOp::Delete {
            path: clean,
            base_hash: base_hash.to_string(),
        });
    }

    Ok(ApplyPlan {
        ops,
        conflicts,
        diffs,
    })
}

/// Applies `plan` atomically with pre-image backups, TOCTOU re-verification, and
/// automatic rollback if any write/delete fails mid-batch.
/// By default (per user decision), ANY conflict stops the ENTIRE batch before touching disk
/// so the workspace is never left half-updated.
pub fn apply_plan(
    projection_id: &str,
    revision: &str,
    plan: ApplyPlan,
    local_root: &Path,
    blob_store: &BlobStore,
    backups_root: &Path,
) -> Result<ProjectionApplyResult> {
    apply_plan_with_base(
        projection_id,
        revision,
        None,
        plan,
        local_root,
        blob_store,
        backups_root,
    )
}

pub fn apply_plan_with_base(
    projection_id: &str,
    revision: &str,
    base_manifest: Option<&WorkspaceManifest>,
    plan: ApplyPlan,
    local_root: &Path,
    blob_store: &BlobStore,
    backups_root: &Path,
) -> Result<ProjectionApplyResult> {
    let safe_proj_id = validate_safe_id(projection_id, "projection_id")?;
    let safe_rev = validate_revision_id(revision)?;
    if !plan.conflicts.is_empty() {
        return Ok(ProjectionApplyResult {
            projection_id: safe_proj_id,
            revision: safe_rev,
            applied: false,
            written_files: 0,
            deleted_files: 0,
            backup_dir: None,
            conflicts: plan.conflicts,
            diffs: plan.diffs,
        });
    }
    if plan.ops.is_empty() {
        return Ok(ProjectionApplyResult {
            projection_id: safe_proj_id,
            revision: safe_rev,
            applied: true,
            written_files: 0,
            deleted_files: 0,
            backup_dir: None,
            conflicts: Vec::new(),
            diffs: plan.diffs,
        });
    }

    fs::create_dir_all(backups_root).map_err(|e| {
        FlockError::Internal(format!(
            "failed to create backups root '{}': {e}",
            backups_root.display()
        ))
    })?;
    let canon_backups_root = fs::canonicalize(backups_root).map_err(|e| {
        FlockError::Internal(format!("failed to canonicalize backups root: {e}"))
    })?;
    let backup_dir: PathBuf = canon_backups_root
        .join(&safe_proj_id)
        .join(format!("{safe_rev}-{}", &Uuid::new_v4().simple().to_string()[..8]));
    fs::create_dir_all(&backup_dir).map_err(|e| {
        FlockError::Internal(format!(
            "failed to create backup dir '{}': {e}",
            backup_dir.display()
        ))
    })?;
    let canon_backup_dir = fs::canonicalize(&backup_dir).map_err(|e| {
        FlockError::Internal(format!("failed to canonicalize backup dir: {e}"))
    })?;
    if !canon_backup_dir.starts_with(&canon_backups_root) || canon_backup_dir == canon_backups_root {
        return Err(FlockError::PermissionDenied(
            "backup directory escaped projection backups root".into(),
        ));
    }

    // Phase 1: Backup all pre-images before modifying any file.
    let mut backup_entries = Vec::with_capacity(plan.ops.len());
    for op in &plan.ops {
        let rel = match op {
            PlannedOp::Write { path, .. } | PlannedOp::Delete { path, .. } => path.as_str(),
        };
        let target = local_root.join(rel);
        if target.is_file() {
            let meta = fs::metadata(&target).map_err(|e| {
                FlockError::Internal(format!("stat backup target '{}': {e}", target.display()))
            })?;
            let dest = backup_dir.join("files").join(rel);
            if let Some(parent) = dest.parent() {
                fs::create_dir_all(parent).map_err(|e| {
                    FlockError::Internal(format!(
                        "failed to create backup subdir '{}': {e}",
                        parent.display()
                    ))
                })?;
            }
            fs::copy(&target, &dest).map_err(|e| {
                FlockError::Internal(format!(
                    "failed to backup '{}' to '{}': {e}",
                    target.display(),
                    dest.display()
                ))
            })?;
            backup_entries.push(BackupRecord {
                path: rel.to_string(),
                existed: true,
                executable: is_executable(&meta),
                backup_rel: Some(format!("files/{rel}")),
            });
        } else {
            backup_entries.push(BackupRecord {
                path: rel.to_string(),
                existed: false,
                executable: false,
                backup_rel: None,
            });
        }
    }
    let bmanifest = BackupManifest {
        projection_id: safe_proj_id.clone(),
        revision: safe_rev.clone(),
        pre_apply_revision: base_manifest.map(|m| m.revision.clone()),
        pre_apply_manifest_json: base_manifest.map(serde_json::to_string).transpose()?,
        entries: backup_entries,
    };
    fs::write(
        canon_backup_dir.join("manifest.json"),
        serde_json::to_vec_pretty(&bmanifest)?,
    )
    .map_err(|e| FlockError::Internal(format!("failed to write backup manifest: {e}")))?;

    let (written, deleted) =
        apply_operations(&plan, local_root, blob_store, &canon_backup_dir, &bmanifest)?;

    Ok(ProjectionApplyResult {
        projection_id: safe_proj_id,
        revision: safe_rev,
        applied: true,
        written_files: written,
        deleted_files: deleted,
        backup_dir: Some(canon_backup_dir.to_string_lossy().to_string()),
        conflicts: Vec::new(),
        diffs: plan.diffs,
    })
}

fn apply_operations(
    plan: &ApplyPlan,
    local_root: &Path,
    blob_store: &BlobStore,
    canon_backup_dir: &Path,
    bmanifest: &BackupManifest,
) -> Result<(usize, usize)> {
    // Phase 2: Atomic writes & verified deletes with TOCTOU preimage checks + auto-rollback on error.
    let mut written = 0usize;
    let mut deleted = 0usize;
    let mut completed = Vec::new();
    let phase2: Result<()> = (|| {
        for (op, entry) in plan.ops.iter().zip(&bmanifest.entries) {
            match op {
                PlannedOp::Write {
                    path,
                    blake3,
                    executable,
                    base_hash,
                    ..
                } => {
                    let target = local_root.join(path);
                    let cur_hash = if target.is_file() {
                        Some(hash_file_stable(&target, path, false)?.0)
                    } else {
                        None
                    };
                    if cur_hash.as_deref() != base_hash.as_deref() {
                        return Err(FlockError::InvalidRequest(format!(
                            "TOCTOU conflict: '{path}' changed before apply"
                        )));
                    }
                    if let Some(parent) = target.parent() {
                        fs::create_dir_all(parent).map_err(|e| {
                            FlockError::Internal(format!(
                                "failed to create target parent '{}': {e}",
                                parent.display()
                            ))
                        })?;
                    }
                    let bytes = blob_store.get_raw_bytes_verified(blake3)?;
                    let tmp =
                        target.with_extension(format!("flock-tmp-{}", Uuid::new_v4().simple()));
                    fs::write(&tmp, &bytes).map_err(|e| {
                        FlockError::Internal(format!(
                            "failed to write temp '{}': {e}",
                            tmp.display()
                        ))
                    })?;
                    set_executable(&tmp, *executable)?;
                    fs::rename(&tmp, &target).map_err(|e| {
                        let _ = fs::remove_file(&tmp);
                        FlockError::Internal(format!(
                            "failed to rename into '{}': {e}",
                            target.display()
                        ))
                    })?;
                    completed.push(entry);
                    written += 1;
                }
                PlannedOp::Delete { path, base_hash } => {
                    let target = local_root.join(path);
                    if target.is_file() {
                        let (cur_hash, _, _) = hash_file_stable(&target, path, false)?;
                        if cur_hash != *base_hash {
                            return Err(FlockError::InvalidRequest(format!(
                                "TOCTOU conflict: '{path}' changed before delete"
                            )));
                        }
                        fs::remove_file(&target).map_err(|e| {
                            FlockError::Internal(format!(
                                "failed to delete '{}': {e}",
                                target.display()
                            ))
                        })?;
                        completed.push(entry);
                        deleted += 1;
                    }
                }
            }
        }
        Ok(())
    })();

    if let Err(err) = phase2 {
        let mut failures = Vec::new();
        for entry in completed.into_iter().rev() {
            if let Err(restore_err) = restore_entry(canon_backup_dir, local_root, entry) {
                failures.push(format!("{}: {restore_err}", entry.path));
            }
        }
        let cause = format!("{err} (backup: {})", canon_backup_dir.display());
        if !failures.is_empty() {
            return Err(FlockError::Internal(format!(
                "{cause}, rollback failed: {}",
                failures.join(", ")
            )));
        }
        return Err(match err {
            FlockError::InvalidRequest(_) => FlockError::InvalidRequest(cause),
            FlockError::NotFound(_) => FlockError::NotFound(cause),
            FlockError::PermissionDenied(_) => FlockError::PermissionDenied(cause),
            _ => FlockError::Internal(cause),
        });
    }

    Ok((written, deleted))
}

/// Restores a previously written backup snapshot produced by [`apply_plan`].
pub fn rollback_backup(backup_dir: &Path, local_root: &Path) -> Result<usize> {
    Ok(rollback_backup_with_meta(backup_dir, local_root, None)?.restored_files)
}

/// Restores a backup snapshot while optionally enforcing containment under `backups_root`,
/// returning both restored file count and pre-apply revision metadata for DB state rollback.
pub fn rollback_backup_with_meta(
    backup_dir: &Path,
    local_root: &Path,
    backups_root: Option<&Path>,
) -> Result<RollbackOutcome> {
    let canon_backup = fs::canonicalize(backup_dir).map_err(|e| {
        FlockError::NotFound(format!(
            "backup directory missing '{}': {e}",
            backup_dir.display()
        ))
    })?;
    if let Some(root) = backups_root {
        let canon_root = fs::canonicalize(root).map_err(|e| {
            FlockError::NotFound(format!(
                "backups root missing '{}': {e}",
                root.display()
            ))
        })?;
        if !canon_backup.starts_with(&canon_root) || canon_backup == canon_root {
            return Err(FlockError::PermissionDenied(format!(
                "refusing rollback outside backups root: '{}'",
                canon_backup.display()
            )));
        }
    }
    let manifest_bytes = fs::read(canon_backup.join("manifest.json")).map_err(|e| {
        FlockError::NotFound(format!(
            "backup manifest missing in '{}': {e}",
            canon_backup.display()
        ))
    })?;
    let manifest: BackupManifest = serde_json::from_slice(&manifest_bytes)
        .map_err(|e| FlockError::Internal(format!("corrupt backup manifest: {e}")))?;
    let mut restored = 0usize;
    for entry in &manifest.entries {
        restored += restore_entry(&canon_backup, local_root, entry)?;
    }
    Ok(RollbackOutcome {
        restored_files: restored,
        pre_apply_revision: manifest.pre_apply_revision,
        pre_apply_manifest_json: manifest.pre_apply_manifest_json,
    })
}

fn restore_entry(canon_backup: &Path, local_root: &Path, entry: &BackupRecord) -> Result<usize> {
    let clean = is_safe_apply_target(&entry.path)?;
    ensure_no_symlink_ancestors(local_root, &clean)?;
    let target = local_root.join(&clean);
    if entry.existed {
        if let Some(backup_rel) = &entry.backup_rel {
            let safe_b = crate::filter::validate_rel_path(backup_rel)?;
            let src = canon_backup.join(safe_b);
            if let Some(parent) = target.parent() {
                fs::create_dir_all(parent).map_err(|e| {
                    FlockError::Internal(format!(
                        "failed to restore '{}' -> '{}': {e}",
                        src.display(),
                        target.display()
                    ))
                })?;
            }
            // fs::copy restores the backup's full mode, including restricted access.
            fs::copy(&src, &target).map_err(|e| {
                FlockError::Internal(format!(
                    "failed to restore '{}' -> '{}': {e}",
                    src.display(),
                    target.display()
                ))
            })?;
            return Ok(1);
        }
        return Err(FlockError::Internal(format!(
            "missing backup for {}",
            entry.path
        )));
    } else if target.is_file() {
        fs::remove_file(&target).map_err(|e| {
            FlockError::Internal(format!(
                "failed to remove newly added file '{}': {e}",
                target.display()
            ))
        })?;
        return Ok(1);
    }
    Ok(0)
}

fn build_compact_diff(
    rel_path: &str,
    old_bytes: Option<&[u8]>,
    new_bytes: Option<&[u8]>,
    change: &str,
) -> Option<String> {
    let old_text = old_bytes
        .filter(|b| b.len() <= 256 * 1024 && !b.iter().take(2048).any(|&c| c == 0))
        .and_then(|b| std::str::from_utf8(b).ok());
    let new_text = new_bytes
        .filter(|b| b.len() <= 256 * 1024 && !b.iter().take(2048).any(|&c| c == 0))
        .and_then(|b| std::str::from_utf8(b).ok());
    let (old_s, new_s) = match change {
        "added" => ("", new_text?),
        "deleted" => (old_text?, ""),
        _ => (old_text?, new_text?),
    };
    let old_lines: Vec<&str> = old_s.lines().collect();
    let new_lines: Vec<&str> = new_s.lines().collect();
    let mut out = format!("--- a/{rel_path}\n+++ b/{rel_path}\n");
    let max_preview = 60usize;
    let mut emitted = 0usize;
    let mut i = 0usize;
    let mut j = 0usize;
    while i < old_lines.len() || j < new_lines.len() {
        if emitted >= max_preview {
            out.push_str("... (diff truncated)\n");
            break;
        }
        match (old_lines.get(i), new_lines.get(j)) {
            (Some(a), Some(b)) if a == b => {
                i += 1;
                j += 1;
            }
            (Some(a), Some(b)) => {
                let ra = mask_secret_line(rel_path, a);
                let rb = mask_secret_line(rel_path, b);
                out.push_str(&format!("-{ra}\n+{rb}\n"));
                i += 1;
                j += 1;
                emitted += 2;
            }
            (Some(a), None) => {
                let ra = mask_secret_line(rel_path, a);
                out.push_str(&format!("-{ra}\n"));
                i += 1;
                emitted += 1;
            }
            (None, Some(b)) => {
                let rb = mask_secret_line(rel_path, b);
                out.push_str(&format!("+{rb}\n"));
                j += 1;
                emitted += 1;
            }
            (None, None) => break,
        }
    }
    Some(out)
}

fn mask_secret_line(rel_path: &str, line: &str) -> String {
    if !scan_bytes_for_secrets(rel_path, line.as_bytes()).is_empty() {
        "[REDACTED SECRET LINE]".to_string()
    } else {
        line.to_string()
    }
}

#[cfg(test)]
mod audit_apply {
    use super::*;

    #[cfg(unix)]
    #[test]
    fn rollback_preserves_private_file_permissions() {
        use std::os::unix::fs::PermissionsExt;

        let tmp = tempfile::tempdir().unwrap();
        let local = tmp.path().join("local");
        fs::create_dir(&local).unwrap();
        let file = local.join("notes");
        fs::write(&file, b"before").unwrap();
        fs::set_permissions(&file, fs::Permissions::from_mode(0o600)).unwrap();
        let store = BlobStore::new(tmp.path().join("blobs"));
        let plan = ApplyPlan {
            ops: vec![PlannedOp::Delete {
                path: "notes".into(),
                base_hash: store.put_raw_bytes(None, b"before").unwrap(),
            }],
            conflicts: vec![],
            diffs: vec![],
        };
        let result = apply_plan(
            "proj",
            "rev-0000000000000001",
            plan,
            &local,
            &store,
            &tmp.path().join("backups"),
        )
        .unwrap();
        assert!(!file.exists());
        rollback_backup(Path::new(&result.backup_dir.unwrap()), &local).unwrap();
        assert_eq!(
            fs::metadata(file).unwrap().permissions().mode() & 0o777,
            0o600
        );
    }

    #[test]
    fn rollback_only_reverts_completed_operations() {
        let tmp = tempfile::tempdir().unwrap();
        let local = tmp.path().join("local");
        fs::create_dir(&local).unwrap();
        let store = BlobStore::new(tmp.path().join("blobs"));
        let before = store.put_raw_bytes(None, b"before").unwrap();
        let after = store.put_raw_bytes(None, b"after").unwrap();
        fs::write(local.join("a"), "before").unwrap();
        fs::write(local.join("b"), "before").unwrap();
        fs::write(local.join("c"), "conflict").unwrap();
        let plan = ApplyPlan {
            ops: vec![
                PlannedOp::Write {
                    path: "a".into(),
                    blake3: after,
                    executable: false,
                    base_hash: Some(before.clone()),
                    change: "modified",
                },
                PlannedOp::Delete {
                    path: "b".into(),
                    base_hash: before.clone(),
                },
                PlannedOp::Delete {
                    path: "c".into(),
                    base_hash: before,
                },
            ],
            conflicts: vec![],
            diffs: vec![],
        };
        let backup = tmp.path().join("backups");
        fs::create_dir_all(backup.join("files")).unwrap();
        let mut entries = Vec::new();
        for path in ["a", "b", "c"] {
            fs::copy(local.join(path), backup.join("files").join(path)).unwrap();
            entries.push(BackupRecord {
                path: path.into(),
                existed: true,
                executable: false,
                backup_rel: Some(format!("files/{path}")),
            });
        }
        let manifest = BackupManifest {
            projection_id: "proj".into(),
            revision: String::new(),
            pre_apply_revision: None,
            pre_apply_manifest_json: None,
            entries,
        };
        fs::write(local.join("c"), "external").unwrap();
        let error = apply_operations(&plan, &local, &store, &backup, &manifest)
            .unwrap_err()
            .to_string();
        assert!(error.contains("conflict") && error.contains("backups"));
        assert_eq!(fs::read(local.join("a")).unwrap(), b"before");
        assert_eq!(fs::read(local.join("b")).unwrap(), b"before");
        assert_eq!(fs::read(local.join("c")).unwrap(), b"external");

        fs::remove_file(backup.join("files/b")).unwrap();
        let error = apply_operations(&plan, &local, &store, &backup, &manifest)
            .unwrap_err()
            .to_string();
        assert!(
            error.contains("rollback failed")
                && error.contains("failed to restore")
                && error.contains("conflict")
                && error.contains("backups")
        );
        assert_eq!(fs::read(local.join("a")).unwrap(), b"before");
    }
}
