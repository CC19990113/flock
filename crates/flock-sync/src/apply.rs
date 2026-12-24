use crate::blob_store::BlobStore;
use crate::filter::{ensure_no_symlink_ancestors, is_safe_apply_target};
use crate::manifest::{hash_file_stable, is_eol_only_diff, is_executable, regular_entries_map, set_executable};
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
    pub entries: Vec<BackupRecord>,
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
        if local_hash.as_deref() == Some(remote_hash) {
            if let Ok(meta) = fs::metadata(&local_path) {
                if is_executable(&meta) == cand_entry.executable {
                    continue;
                }
            }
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

/// Applies `plan` atomically with pre-image backups.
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
    if !plan.conflicts.is_empty() {
        return Ok(ProjectionApplyResult {
            projection_id: projection_id.to_string(),
            revision: revision.to_string(),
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
            projection_id: projection_id.to_string(),
            revision: revision.to_string(),
            applied: true,
            written_files: 0,
            deleted_files: 0,
            backup_dir: None,
            conflicts: Vec::new(),
            diffs: plan.diffs,
        });
    }

    let backup_dir: PathBuf = backups_root
        .join(projection_id)
        .join(format!("{revision}-{}", &Uuid::new_v4().simple().to_string()[..8]));
    fs::create_dir_all(&backup_dir).map_err(|e| {
        FlockError::Internal(format!(
            "failed to create backup dir '{}': {e}",
            backup_dir.display()
        ))
    })?;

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
        projection_id: projection_id.to_string(),
        revision: revision.to_string(),
        entries: backup_entries,
    };
    fs::write(
        backup_dir.join("manifest.json"),
        serde_json::to_vec_pretty(&bmanifest).unwrap_or_default(),
    )
    .map_err(|e| FlockError::Internal(format!("failed to write backup manifest: {e}")))?;

    // Phase 2: Atomic writes & verified deletes.
    let mut written = 0usize;
    let mut deleted = 0usize;
    for op in &plan.ops {
        match op {
            PlannedOp::Write {
                path,
                blake3,
                executable,
                ..
            } => {
                let target = local_root.join(path);
                if let Some(parent) = target.parent() {
                    fs::create_dir_all(parent).map_err(|e| {
                        FlockError::Internal(format!(
                            "failed to create target parent '{}': {e}",
                            parent.display()
                        ))
                    })?;
                }
                let bytes = blob_store.get_raw_bytes(blake3)?;
                let tmp = target.with_extension(format!("flock-tmp-{}", Uuid::new_v4().simple()));
                fs::write(&tmp, &bytes).map_err(|e| {
                    FlockError::Internal(format!("failed to write temp '{}': {e}", tmp.display()))
                })?;
                set_executable(&tmp, *executable)?;
                fs::rename(&tmp, &target).map_err(|e| {
                    let _ = fs::remove_file(&tmp);
                    FlockError::Internal(format!("failed to rename into '{}': {e}", target.display()))
                })?;
                written += 1;
            }
            PlannedOp::Delete { path, base_hash } => {
                let target = local_root.join(path);
                if target.is_file() {
                    let (cur_hash, _, _) = hash_file_stable(&target, path, false)?;
                    if cur_hash != *base_hash {
                        return Err(FlockError::InvalidRequest(format!(
                            "file '{path}' changed right before delete; backup retained at {}",
                            backup_dir.display()
                        )));
                    }
                    fs::remove_file(&target).map_err(|e| {
                        FlockError::Internal(format!("failed to delete '{}': {e}", target.display()))
                    })?;
                    deleted += 1;
                }
            }
        }
    }

    Ok(ProjectionApplyResult {
        projection_id: projection_id.to_string(),
        revision: revision.to_string(),
        applied: true,
        written_files: written,
        deleted_files: deleted,
        backup_dir: Some(backup_dir.to_string_lossy().to_string()),
        conflicts: Vec::new(),
        diffs: plan.diffs,
    })
}

/// Restores a previously written backup snapshot produced by [`apply_plan`].
pub fn rollback_backup(backup_dir: &Path, local_root: &Path) -> Result<usize> {
    let manifest_bytes = fs::read(backup_dir.join("manifest.json")).map_err(|e| {
        FlockError::NotFound(format!(
            "backup manifest missing in '{}': {e}",
            backup_dir.display()
        ))
    })?;
    let manifest: BackupManifest = serde_json::from_slice(&manifest_bytes).map_err(|e| {
        FlockError::Internal(format!("corrupt backup manifest: {e}"))
    })?;
    let mut restored = 0usize;
    for entry in manifest.entries {
        let clean = is_safe_apply_target(&entry.path)?;
        ensure_no_symlink_ancestors(local_root, &clean)?;
        let target = local_root.join(&clean);
        if entry.existed {
            if let Some(backup_rel) = entry.backup_rel {
                let src = backup_dir.join(backup_rel);
                if let Some(parent) = target.parent() {
                    fs::create_dir_all(parent).map_err(|e| {
                        FlockError::Internal(format!(
                            "failed to create dir '{}': {e}",
                            parent.display()
                        ))
                    })?;
                }
                fs::copy(&src, &target).map_err(|e| {
                    FlockError::Internal(format!(
                        "failed to restore '{}' -> '{}': {e}",
                        src.display(),
                        target.display()
                    ))
                })?;
                set_executable(&target, entry.executable)?;
                restored += 1;
            }
        } else if target.is_file() {
            fs::remove_file(&target).map_err(|e| {
                FlockError::Internal(format!(
                    "failed to remove newly added file '{}': {e}",
                    target.display()
                ))
            })?;
            restored += 1;
        }
    }
    Ok(restored)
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
                out.push_str(&format!("-{a}\n+{b}\n"));
                i += 1;
                j += 1;
                emitted += 2;
            }
            (Some(a), None) => {
                out.push_str(&format!("-{a}\n"));
                i += 1;
                emitted += 1;
            }
            (None, Some(b)) => {
                out.push_str(&format!("+{b}\n"));
                j += 1;
                emitted += 1;
            }
            (None, None) => break,
        }
    }
    Some(out)
}
