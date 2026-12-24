use crate::filter::{
    check_path_collisions, hard_deny_reason, scan_bytes_for_secrets, validate_rel_path,
};
use flock_core::{
    now_unix_ms, FlockError, ManifestDiffSummary, ManifestEntry, ManifestEntryKind, Result,
    SecretScanFinding, SkippedEntryInfo, WorkspaceManifest, WORKSPACE_MANIFEST_SCHEMA_VERSION,
};
use ignore::WalkBuilder;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fs::File;
use std::io::Read;
use std::path::Path;

#[derive(Debug, Clone)]
pub struct ScanLimits {
    pub max_file_bytes: u64,
    pub max_total_bytes: u64,
    pub max_file_count: u64,
    pub scan_secrets: bool,
}

impl Default for ScanLimits {
    fn default() -> Self {
        Self {
            max_file_bytes: flock_core::DEFAULT_PROJECTION_MAX_FILE_BYTES,
            max_total_bytes: flock_core::DEFAULT_PROJECTION_MAX_BYTES,
            max_file_count: flock_core::DEFAULT_PROJECTION_MAX_FILE_COUNT,
            scan_secrets: true,
        }
    }
}

#[derive(Debug, Clone)]
pub struct ScanOutcome {
    pub manifest: WorkspaceManifest,
    pub denied_count: usize,
    pub skipped: Vec<SkippedEntryInfo>,
    pub secret_findings: Vec<SecretScanFinding>,
}

/// Computes deterministic BLAKE3 tree hash over sorted manifest entries.
pub fn compute_tree_hash(entries: &[ManifestEntry]) -> String {
    let mut hasher = blake3::Hasher::new();
    hasher.update(&WORKSPACE_MANIFEST_SCHEMA_VERSION.to_be_bytes());
    hasher.update(b"|blake3|");
    for entry in entries {
        let kind_tag = match entry.kind {
            ManifestEntryKind::Regular => b"R",
            ManifestEntryKind::Tombstone => b"T",
        };
        hasher.update(kind_tag);
        hasher.update(b"|");
        hasher.update(entry.path.as_bytes());
        hasher.update(b"|");
        hasher.update(entry.blake3.as_deref().unwrap_or("").as_bytes());
        hasher.update(b"|");
        hasher.update(&entry.size.to_be_bytes());
        hasher.update(if entry.executable { b"|1\n" } else { b"|0\n" });
    }
    hasher.finalize().to_hex().to_string()
}

/// Computes an immutable revision identifier bound to parent revision + tree hash.
pub fn compute_revision_id(parent_revision: Option<&str>, tree_hash: &str) -> String {
    let mut hasher = blake3::Hasher::new();
    hasher.update(b"flock-proj-rev-v1|");
    hasher.update(parent_revision.unwrap_or("root").as_bytes());
    hasher.update(b"|");
    hasher.update(tree_hash.as_bytes());
    format!("rev-{}", &hasher.finalize().to_hex()[..16])
}

/// Scans `root` honoring nested `.gitignore` and hard deny list, computing raw-byte BLAKE3 hashes
/// with pre/post metadata stability checks to guarantee consistent snapshots.
pub fn scan_workspace(
    root: &Path,
    projection_id: &str,
    parent_revision: Option<&str>,
    limits: &ScanLimits,
) -> Result<ScanOutcome> {
    let canonical_root = std::fs::canonicalize(root).map_err(|e| {
        FlockError::InvalidRequest(format!("invalid workspace root '{}': {e}", root.display()))
    })?;
    if !canonical_root.is_dir() {
        return Err(FlockError::InvalidRequest(format!(
            "workspace root '{}' is not a directory",
            canonical_root.display()
        )));
    }

    let mut walker = WalkBuilder::new(&canonical_root);
    walker
        .hidden(false)
        .follow_links(false)
        .require_git(false)
        .git_ignore(true)
        .git_exclude(true)
        .git_global(false)
        .parents(true)
        .filter_entry(|entry| {
            // Always prune `.git` immediately.
            !(entry.depth() > 0 && entry.file_name() == ".git")
        });

    let mut entries: Vec<ManifestEntry> = Vec::new();
    let mut denied_count = 0usize;
    let mut skipped: Vec<SkippedEntryInfo> = Vec::new();
    let mut secret_findings: Vec<SecretScanFinding> = Vec::new();
    let mut total_bytes = 0u64;
    let mut all_paths: Vec<String> = Vec::new();

    for item in walker.build() {
        let entry = match item {
            Ok(e) => e,
            Err(err) => {
                skipped.push(SkippedEntryInfo {
                    path: ".".into(),
                    reason: format!("walk_error:{err}"),
                });
                continue;
            }
        };
        if entry.depth() == 0 {
            continue;
        }
        let abs = entry.path();
        let Ok(rel_os) = abs.strip_prefix(&canonical_root) else {
            continue;
        };
        let raw_rel = rel_os.to_string_lossy().replace('\\', "/");

        let meta = match std::fs::symlink_metadata(abs) {
            Ok(m) => m,
            Err(e) => {
                skipped.push(SkippedEntryInfo {
                    path: raw_rel,
                    reason: format!("stat_error:{e}"),
                });
                continue;
            }
        };
        let ft = meta.file_type();
        if ft.is_dir() {
            continue;
        }
        if ft.is_symlink() {
            skipped.push(SkippedEntryInfo {
                path: raw_rel,
                reason: "symlink_rejected".into(),
            });
            continue;
        }
        if !ft.is_file() {
            skipped.push(SkippedEntryInfo {
                path: raw_rel,
                reason: "special_file_rejected".into(),
            });
            continue;
        }

        if let Some(reason) = hard_deny_reason(&raw_rel) {
            denied_count += 1;
            if skipped.len() < 50 {
                skipped.push(SkippedEntryInfo {
                    path: raw_rel,
                    reason: reason.into(),
                });
            }
            continue;
        }

        let clean_rel = validate_rel_path(&raw_rel)?;
        if meta.len() > limits.max_file_bytes {
            return Err(FlockError::InvalidRequest(format!(
                "file '{clean_rel}' ({} bytes) exceeds projection_max_file_bytes ({})",
                meta.len(),
                limits.max_file_bytes
            )));
        }
        if entries.len() as u64 >= limits.max_file_count {
            return Err(FlockError::InvalidRequest(format!(
                "workspace exceeds projection_max_file_count ({})",
                limits.max_file_count
            )));
        }
        let next_total = total_bytes.saturating_add(meta.len());
        if next_total > limits.max_total_bytes {
            return Err(FlockError::InvalidRequest(format!(
                "workspace total size ({next_total} bytes) exceeds projection_max_bytes ({})",
                limits.max_total_bytes
            )));
        }

        let (digest, size, file_secrets) = hash_file_stable(abs, &clean_rel, limits.scan_secrets)?;
        let executable = is_executable(&meta);

        total_bytes = total_bytes.saturating_add(size);
        all_paths.push(clean_rel.clone());
        secret_findings.extend(file_secrets);
        entries.push(ManifestEntry {
            path: clean_rel,
            kind: ManifestEntryKind::Regular,
            blake3: Some(digest),
            size,
            executable,
        });
    }

    check_path_collisions(&all_paths)?;
    entries.sort_by(|a, b| a.path.cmp(&b.path));

    // Emit explicit tombstones for entries removed relative to parent manifest when caller provides them separately
    // (handled by `with_tombstones`).
    let tree_hash = compute_tree_hash(&entries);
    let revision = compute_revision_id(parent_revision, &tree_hash);
    let total_files = entries
        .iter()
        .filter(|e| e.kind == ManifestEntryKind::Regular)
        .count() as u64;

    Ok(ScanOutcome {
        manifest: WorkspaceManifest {
            schema_version: WORKSPACE_MANIFEST_SCHEMA_VERSION,
            projection_id: projection_id.to_string(),
            revision,
            parent_revision: parent_revision.map(str::to_string),
            tree_hash,
            total_files,
            total_bytes,
            entries,
            created_at: now_unix_ms(),
        },
        denied_count,
        skipped,
        secret_findings,
    })
}

/// Adds explicit tombstone entries for paths that existed as Regular files in `base`
/// but are absent in `next`, keeping `entries` sorted and recomputing `tree_hash`/`revision`.
pub fn attach_tombstones(base: &WorkspaceManifest, next: &mut WorkspaceManifest) {
    let present: BTreeSet<String> = next
        .entries
        .iter()
        .filter(|e| e.kind == ManifestEntryKind::Regular)
        .map(|e| e.path.clone())
        .collect();
    let existing_tombstones: BTreeSet<String> = next
        .entries
        .iter()
        .filter(|e| e.kind == ManifestEntryKind::Tombstone)
        .map(|e| e.path.clone())
        .collect();
    for entry in &base.entries {
        if entry.kind == ManifestEntryKind::Regular
            && !present.contains(entry.path.as_str())
            && !existing_tombstones.contains(&entry.path)
        {
            next.entries.push(ManifestEntry {
                path: entry.path.clone(),
                kind: ManifestEntryKind::Tombstone,
                blake3: None,
                size: 0,
                executable: false,
            });
        }
    }
    next.entries.sort_by(|a, b| a.path.cmp(&b.path));
    next.parent_revision = Some(base.revision.clone());
    next.tree_hash = compute_tree_hash(&next.entries);
    next.revision = compute_revision_id(Some(&base.revision), &next.tree_hash);
}

/// Compares `base` (may be `None` for initial seed) against `target` manifest and computes
/// added/modified/deleted paths plus missing blob digests.
pub fn diff_manifests(
    base: Option<&WorkspaceManifest>,
    target: &WorkspaceManifest,
    available_blobs: &BTreeSet<String>,
) -> ManifestDiffSummary {
    let mut base_map: BTreeMap<&str, &ManifestEntry> = BTreeMap::new();
    let mut base_hashes: BTreeSet<&str> = BTreeSet::new();
    if let Some(b) = base {
        for e in &b.entries {
            if e.kind == ManifestEntryKind::Regular {
                base_map.insert(e.path.as_str(), e);
                if let Some(h) = e.blake3.as_deref() {
                    base_hashes.insert(h);
                }
            }
        }
    }

    let mut summary = ManifestDiffSummary::default();
    let mut seen_missing: BTreeSet<String> = BTreeSet::new();

    for entry in &target.entries {
        match entry.kind {
            ManifestEntryKind::Tombstone => {
                if base_map.contains_key(entry.path.as_str()) {
                    summary.deleted.push(entry.path.clone());
                }
            }
            ManifestEntryKind::Regular => {
                let hash = entry.blake3.as_deref().unwrap_or("");
                match base_map.get(entry.path.as_str()) {
                    None => {
                        summary.added.push(entry.path.clone());
                        if base_hashes.contains(hash) {
                            summary.renamed_zero_copy.push(entry.path.clone());
                        }
                    }
                    Some(prev) => {
                        if prev.blake3.as_deref() != Some(hash) || prev.executable != entry.executable {
                            summary.modified.push(entry.path.clone());
                        }
                    }
                }
                if !hash.is_empty()
                    && !available_blobs.contains(hash)
                    && seen_missing.insert(hash.to_string())
                {
                    summary.missing_blobs.push(hash.to_string());
                }
            }
        }
    }

    // Detect deletions when target omits a base entry even without explicit tombstone.
    if base.is_some() {
        let target_regular: BTreeSet<&str> = target
            .entries
            .iter()
            .filter(|e| e.kind == ManifestEntryKind::Regular)
            .map(|e| e.path.as_str())
            .collect();
        let already_deleted: BTreeSet<String> = summary.deleted.iter().cloned().collect();
        for path in base_map.keys() {
            if !target_regular.contains(path) && !already_deleted.contains(*path) {
                summary.deleted.push((*path).to_string());
            }
        }
    }

    summary
}

/// Computes `HashMap<path, ManifestEntry>` for regular entries in a manifest.
pub fn regular_entries_map(manifest: &WorkspaceManifest) -> HashMap<String, ManifestEntry> {
    manifest
        .entries
        .iter()
        .filter(|e| e.kind == ManifestEntryKind::Regular)
        .map(|e| (e.path.clone(), e.clone()))
        .collect()
}

/// Hashes a single file handle and verifies size/mtime did not change mid-read.
pub fn hash_file_stable(
    path: &Path,
    rel_path: &str,
    scan_secrets: bool,
) -> Result<(String, u64, Vec<SecretScanFinding>)> {
    let mut file = File::open(path).map_err(|e| {
        FlockError::Internal(format!("failed to open '{}': {e}", path.display()))
    })?;
    let meta_before = file.metadata().map_err(|e| {
        FlockError::Internal(format!("failed to stat '{}': {e}", path.display()))
    })?;
    let mut hasher = blake3::Hasher::new();
    let mut buf = [0u8; 64 * 1024];
    let mut total = 0u64;
    let mut sample: Vec<u8> = Vec::new();
    let secret_cap = 256 * 1024usize;

    loop {
        let n = file.read(&mut buf).map_err(|e| {
            FlockError::Internal(format!("failed to read '{}': {e}", path.display()))
        })?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
        total = total.saturating_add(n as u64);
        if scan_secrets && sample.len() < secret_cap {
            let take = n.min(secret_cap - sample.len());
            sample.extend_from_slice(&buf[..take]);
        }
    }

    let meta_after = file.metadata().map_err(|e| {
        FlockError::Internal(format!("failed to re-stat '{}': {e}", path.display()))
    })?;
    if meta_before.len() != meta_after.len()
        || meta_before.modified().ok() != meta_after.modified().ok()
    {
        return Err(FlockError::InvalidRequest(format!(
            "file '{rel_path}' changed during snapshot scan; retry when idle"
        )));
    }

    let findings = if scan_secrets {
        scan_bytes_for_secrets(rel_path, &sample)
    } else {
        Vec::new()
    };

    Ok((hasher.finalize().to_hex().to_string(), total, findings))
}

/// Checks if two byte slices differ only by CRLF vs LF line endings.
pub fn is_eol_only_diff(a: &[u8], b: &[u8]) -> bool {
    if a == b {
        return false;
    }
    let norm = |bytes: &[u8]| -> Vec<u8> {
        let mut out = Vec::with_capacity(bytes.len());
        let mut i = 0;
        while i < bytes.len() {
            if bytes[i] == b'\r' && i + 1 < bytes.len() && bytes[i + 1] == b'\n' {
                out.push(b'\n');
                i += 2;
            } else {
                out.push(bytes[i]);
                i += 1;
            }
        }
        out
    };
    norm(a) == norm(b)
}

#[cfg(unix)]
pub fn is_executable(meta: &std::fs::Metadata) -> bool {
    use std::os::unix::fs::PermissionsExt;
    meta.permissions().mode() & 0o111 != 0
}

#[cfg(not(unix))]
pub fn is_executable(_meta: &std::fs::Metadata) -> bool {
    false
}

#[cfg(unix)]
pub fn set_executable(path: &Path, executable: bool) -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    let mode = if executable { 0o755 } else { 0o644 };
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).map_err(|e| {
        FlockError::Internal(format!("failed to chmod '{}': {e}", path.display()))
    })
}

#[cfg(not(unix))]
pub fn set_executable(_path: &Path, _executable: bool) -> Result<()> {
    Ok(())
}

/// Validates that a revision ID strictly matches `rev-<16 lowercase hex chars>`.
pub fn validate_revision_id(raw: &str) -> Result<String> {
    let trimmed = raw.trim();
    let Some(hex) = trimmed.strip_prefix("rev-") else {
        return Err(FlockError::InvalidRequest(format!(
            "invalid revision id '{raw}': must match rev-<16 hex>"
        )));
    };
    if hex.len() != 16 || !hex.bytes().all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase()) {
        return Err(FlockError::InvalidRequest(format!(
            "invalid revision id '{raw}': must match rev-<16 lowercase hex>"
        )));
    }
    Ok(trimmed.to_string())
}

/// Validates a manifest received over the network before trusting its paths/hashes/totals/revision.
pub fn validate_manifest(
    manifest: &WorkspaceManifest,
    max_file_bytes: u64,
    max_total_bytes: u64,
    max_file_count: u64,
) -> Result<()> {
    if manifest.schema_version != WORKSPACE_MANIFEST_SCHEMA_VERSION {
        return Err(FlockError::InvalidRequest(format!(
            "unsupported manifest schema_version {}",
            manifest.schema_version
        )));
    }
    crate::filter::validate_safe_id(&manifest.projection_id, "projection_id")?;
    validate_revision_id(&manifest.revision)?;
    if let Some(ref parent_rev) = manifest.parent_revision {
        validate_revision_id(parent_rev)?;
    }
    if manifest.entries.len() as u64 > max_file_count.saturating_mul(2).max(max_file_count) {
        return Err(FlockError::InvalidRequest(
            "manifest entry count exceeds limit".into(),
        ));
    }
    let mut regular_count = 0u64;
    let mut total_bytes = 0u64;
    let mut paths = Vec::with_capacity(manifest.entries.len());
    for entry in &manifest.entries {
        let clean = crate::filter::is_safe_apply_target(&entry.path)?;
        if clean != entry.path {
            return Err(FlockError::InvalidRequest(format!(
                "non-normalized path in manifest: '{}' != '{clean}'",
                entry.path
            )));
        }
        paths.push(clean);
        match entry.kind {
            ManifestEntryKind::Regular => {
                regular_count += 1;
                if regular_count > max_file_count {
                    return Err(FlockError::InvalidRequest(format!(
                        "manifest exceeds max_file_count ({max_file_count})"
                    )));
                }
                let hash = entry.blake3.as_deref().ok_or_else(|| {
                    FlockError::InvalidRequest(format!(
                        "regular entry '{}' missing blake3 hash",
                        entry.path
                    ))
                })?;
                crate::filter::validate_blake3_hex(hash)?;
                if entry.size > max_file_bytes {
                    return Err(FlockError::InvalidRequest(format!(
                        "manifest entry '{}' ({} bytes) exceeds max_file_bytes ({max_file_bytes})",
                        entry.path, entry.size
                    )));
                }
                total_bytes = total_bytes.saturating_add(entry.size);
                if total_bytes > max_total_bytes {
                    return Err(FlockError::InvalidRequest(format!(
                        "manifest total_bytes ({total_bytes}) exceeds max_total_bytes ({max_total_bytes})"
                    )));
                }
            }
            ManifestEntryKind::Tombstone => {
                if entry.blake3.is_some() || entry.size != 0 {
                    return Err(FlockError::InvalidRequest(format!(
                        "tombstone entry '{}' must have no hash and size 0",
                        entry.path
                    )));
                }
            }
        }
    }
    check_path_collisions(&paths)?;
    if manifest.total_files != regular_count {
        return Err(FlockError::InvalidRequest(format!(
            "manifest total_files mismatch (claimed {}, actual {regular_count})",
            manifest.total_files
        )));
    }
    if manifest.total_bytes != total_bytes {
        return Err(FlockError::InvalidRequest(format!(
            "manifest total_bytes mismatch (claimed {}, actual {total_bytes})",
            manifest.total_bytes
        )));
    }
    let expected_tree = compute_tree_hash(&manifest.entries);
    if manifest.tree_hash != expected_tree {
        return Err(FlockError::InvalidRequest(format!(
            "manifest tree_hash mismatch (expected {expected_tree}, got {})",
            manifest.tree_hash
        )));
    }
    let expected_rev = compute_revision_id(manifest.parent_revision.as_deref(), &expected_tree);
    if manifest.revision != expected_rev {
        return Err(FlockError::InvalidRequest(format!(
            "manifest revision mismatch (expected {expected_rev}, got {})",
            manifest.revision
        )));
    }
    Ok(())
}
