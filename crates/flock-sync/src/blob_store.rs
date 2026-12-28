use crate::apply::CheckedPath;
use crate::filter::{is_safe_apply_target, validate_blake3_hex};
use crate::manifest::set_executable;
use flock_core::{FlockError, ManifestEntry, ManifestEntryKind, Result, WorkspaceManifest};
use std::collections::{BTreeSet, HashMap};
use std::fs::{self, File};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use uuid::Uuid;

/// Maximum decompression expansion ratio allowed when decoding zstd payloads (guards against zip bombs).
pub const MAX_ZSTD_RATIO: u64 = 64;

/// Content-addressed BLAKE3 blob store laid out as `<root>/<h[0..2]>/<h>`.
#[derive(Debug, Clone)]
pub struct BlobStore {
    root: PathBuf,
}

impl BlobStore {
    pub fn new(root: PathBuf) -> Self {
        Self { root }
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn ensure_root(&self) -> Result<()> {
        fs::create_dir_all(&self.root).map_err(|e| {
            FlockError::Internal(format!(
                "failed to create blob store '{}': {e}",
                self.root.display()
            ))
        })
    }

    pub fn blob_path(&self, digest: &str) -> Result<PathBuf> {
        let hex = validate_blake3_hex(digest)?;
        Ok(self.root.join(&hex[..2]).join(&hex))
    }

    pub fn has_blob(&self, digest: &str) -> bool {
        self.blob_path(digest).is_ok_and(|p| p.is_file())
    }

    pub fn blob_size(&self, digest: &str) -> Result<u64> {
        let p = self.blob_path(digest)?;
        let meta = fs::metadata(&p).map_err(|e| {
            FlockError::NotFound(format!("blob '{digest}' not found: {e}"))
        })?;
        Ok(meta.len())
    }

    /// Lists all valid blob hex digests currently stored on disk.
    pub fn list_blobs(&self) -> BTreeSet<String> {
        let mut out = BTreeSet::new();
        let Ok(shards) = fs::read_dir(&self.root) else {
            return out;
        };
        for shard in shards.flatten() {
            let sp = shard.path();
            if !sp.is_dir() {
                continue;
            }
            let Ok(files) = fs::read_dir(&sp) else {
                continue;
            };
            for file in files.flatten() {
                if let Some(name) = file.file_name().to_str()
                    && name.len() == 64
                    && name.bytes().all(|b| b.is_ascii_hexdigit())
                {
                    out.insert(name.to_ascii_lowercase());
                }
            }
        }
        out
    }

    /// Atomically stores raw bytes verified against `expected_hash` (if provided).
    pub fn put_raw_bytes(&self, expected_hash: Option<&str>, bytes: &[u8]) -> Result<String> {
        let actual = blake3::hash(bytes).to_hex().to_string();
        if let Some(exp) = expected_hash {
            let exp_norm = validate_blake3_hex(exp)?;
            if actual != exp_norm {
                return Err(FlockError::InvalidRequest(format!(
                    "blob blake3 mismatch: expected {exp_norm}, got {actual}"
                )));
            }
        }
        let target = self.blob_path(&actual)?;
        if target.is_file()
            && let Ok(existing) = fs::read(&target)
            && blake3::hash(&existing).to_hex().to_string() == actual
        {
            return Ok(actual);
        }
        if let Some(parent) = target.parent() {
            fs::create_dir_all(parent).map_err(|e| {
                FlockError::Internal(format!(
                    "failed to create blob shard '{}': {e}",
                    parent.display()
                ))
            })?;
        }
        let tmp = target.with_extension(format!("tmp-{}", Uuid::new_v4().simple()));
        {
            let mut f = File::create(&tmp).map_err(|e| {
                FlockError::Internal(format!("failed to create temp blob '{}': {e}", tmp.display()))
            })?;
            if let Err(e) = f.write_all(bytes).and_then(|_| f.sync_all()) {
                let _ = fs::remove_file(&tmp);
                return Err(FlockError::Internal(format!(
                    "failed to write temp blob '{}': {e}",
                    tmp.display()
                )));
            }
        }
        fs::rename(&tmp, &target).map_err(|e| {
            let _ = fs::remove_file(&tmp);
            FlockError::Internal(format!(
                "failed to commit blob '{}': {e}",
                target.display()
            ))
        })?;
        Ok(actual)
    }

    /// Stores a zstd-compressed blob stream while enforcing max file bytes & decompression ratio.
    pub fn put_zstd_bytes(
        &self,
        expected_hash: &str,
        compressed: &[u8],
        max_raw_bytes: u64,
    ) -> Result<u64> {
        let ratio_cap = (compressed.len() as u64)
            .saturating_mul(MAX_ZSTD_RATIO)
            .max(1024 * 1024)
            .min(max_raw_bytes);
        let mut decoder = zstd::stream::read::Decoder::new(compressed).map_err(|e| {
            FlockError::InvalidRequest(format!("invalid zstd blob stream: {e}"))
        })?;
        let mut raw = Vec::new();
        let mut buf = [0u8; 32 * 1024];
        let mut hasher = blake3::Hasher::new();
        loop {
            let n = decoder.read(&mut buf).map_err(|e| {
                FlockError::InvalidRequest(format!("zstd decode error: {e}"))
            })?;
            if n == 0 {
                break;
            }
            if raw.len() as u64 + n as u64 > max_raw_bytes {
                return Err(FlockError::InvalidRequest(format!(
                    "decompressed blob exceeds max_file_bytes ({max_raw_bytes})"
                )));
            }
            if raw.len() as u64 + n as u64 > ratio_cap {
                return Err(FlockError::InvalidRequest(
                    "zstd blob decompression ratio exceeded safety limit".into(),
                ));
            }
            hasher.update(&buf[..n]);
            raw.extend_from_slice(&buf[..n]);
        }
        let actual = hasher.finalize().to_hex().to_string();
        let exp = validate_blake3_hex(expected_hash)?;
        if actual != exp {
            return Err(FlockError::InvalidRequest(format!(
                "blob blake3 mismatch: expected {exp}, got {actual}"
            )));
        }
        self.put_raw_bytes(Some(&exp), &raw)?;
        Ok(raw.len() as u64)
    }

    pub fn get_raw_bytes(&self, digest: &str) -> Result<Vec<u8>> {
        let p = self.blob_path(digest)?;
        fs::read(&p).map_err(|e| {
            FlockError::NotFound(format!("blob '{digest}' not found: {e}"))
        })
    }

    pub fn get_raw_bytes_verified(&self, digest: &str) -> Result<Vec<u8>> {
        let expected = validate_blake3_hex(digest)?;
        let rel = format!("{}/{expected}", &expected[..2]);
        let mut file = CheckedPath::new(&self.root, &rel)?
            .open()?
            .ok_or_else(|| FlockError::NotFound(format!("blob '{expected}' not found")))?;
        let mut bytes = Vec::new();
        file.read_to_end(&mut bytes)?;
        verify_bytes(&expected, &bytes)?;
        Ok(bytes)
    }

    pub fn get_zstd_bytes(&self, digest: &str) -> Result<Vec<u8>> {
        let raw = self.get_raw_bytes_verified(digest)?;
        zstd::stream::encode_all(raw.as_slice(), 3).map_err(|e| {
            FlockError::Internal(format!("failed to zstd-compress blob '{digest}': {e}"))
        })
    }

    /// Only ingest the version that was scanned and approved for this projection.
    pub fn ingest_manifest_entry(&self, root: &Path, entry: &ManifestEntry) -> Result<()> {
        let expected = entry_hash(entry)?;
        let bytes = read_manifest_file(root, entry)?;
        self.put_raw_bytes(Some(expected), &bytes)?;
        Ok(())
    }

    /// Pack the snapshot without consulting the live workspace again.
    pub fn pack_tar_zst(&self, manifest: &WorkspaceManifest) -> Result<Vec<u8>> {
        pack_snapshot(manifest, |_, hash| self.get_raw_bytes_verified(hash))
    }

    /// Reads a file from `src_root` and ingests it into the blob store, returning its BLAKE3 hash.
    pub fn ingest_file(&self, path: &Path) -> Result<(String, u64)> {
        let bytes = fs::read(path).map_err(|e| {
            FlockError::Internal(format!("failed to read '{}': {e}", path.display()))
        })?;
        let size = bytes.len() as u64;
        let hash = self.put_raw_bytes(None, &bytes)?;
        Ok((hash, size))
    }

    /// Removes blobs not present in `keep_hashes`. Returns `(removed_count, reclaimed_bytes)`.
    pub fn gc_unreferenced(&self, keep_hashes: &BTreeSet<String>) -> (usize, u64) {
        let mut removed = 0usize;
        let mut reclaimed = 0u64;
        let Ok(shards) = fs::read_dir(&self.root) else {
            return (0, 0);
        };
        for shard in shards.flatten() {
            let sp = shard.path();
            if !sp.is_dir() {
                continue;
            }
            let Ok(files) = fs::read_dir(&sp) else {
                continue;
            };
            for file in files.flatten() {
                let fp = file.path();
                if let Some(name) = file.file_name().to_str() {
                    let key = name.to_ascii_lowercase();
                    if key.starts_with(".tmp") || key.contains(".tmp-") {
                        let sz = fs::metadata(&fp).map(|m| m.len()).unwrap_or(0);
                        if fs::remove_file(&fp).is_ok() {
                            reclaimed = reclaimed.saturating_add(sz);
                        }
                        continue;
                    }
                    if key.len() == 64
                        && key.bytes().all(|b| b.is_ascii_hexdigit())
                        && !keep_hashes.contains(&key)
                    {
                        let sz = fs::metadata(&fp).map(|m| m.len()).unwrap_or(0);
                        if fs::remove_file(&fp).is_ok() {
                            removed += 1;
                            reclaimed = reclaimed.saturating_add(sz);
                        }
                    }
                }
            }
            // Remove empty shard directory silently.
            let _ = fs::remove_dir(&sp);
        }
        (removed, reclaimed)
    }
}

fn entry_hash(entry: &ManifestEntry) -> Result<&str> {
    entry
        .blake3
        .as_deref()
        .ok_or_else(|| FlockError::InvalidRequest(format!("missing blake3 for '{}'", entry.path)))
}

fn verify_bytes(expected: &str, bytes: &[u8]) -> Result<()> {
    let actual = blake3::hash(bytes).to_hex();
    if actual.as_str() != expected {
        return Err(FlockError::Internal(format!(
            "blob integrity check failed for '{expected}': got '{actual}'"
        )));
    }
    Ok(())
}

fn read_manifest_file(root: &Path, entry: &ManifestEntry) -> Result<Vec<u8>> {
    let file = CheckedPath::new(root, &entry.path)?
        .open()?
        .ok_or_else(|| FlockError::NotFound(format!("missing file '{}'", entry.path)))?;
    let mut bytes = Vec::new();
    file.take(entry.size.saturating_add(1))
        .read_to_end(&mut bytes)?;
    if bytes.len() as u64 != entry.size {
        return Err(FlockError::InvalidRequest(format!(
            "file size changed since scan: '{}'",
            entry.path
        )));
    }
    Ok(bytes)
}

/// Compatibility API for local callers. Verify the exact bytes passed to tar.
pub fn pack_tar_zst(workspace_root: &Path, manifest: &WorkspaceManifest) -> Result<Vec<u8>> {
    pack_snapshot(manifest, |entry, hash| {
        let bytes = read_manifest_file(workspace_root, entry)?;
        verify_bytes(&validate_blake3_hex(hash)?, &bytes)?;
        Ok(bytes)
    })
}

fn pack_snapshot(
    manifest: &WorkspaceManifest,
    load: impl Fn(&ManifestEntry, &str) -> Result<Vec<u8>>,
) -> Result<Vec<u8>> {
    let mut encoder = zstd::stream::Encoder::new(Vec::new(), 3)
        .map_err(|e| FlockError::Internal(format!("failed to create zstd encoder: {e}")))?;
    {
        let mut builder = tar::Builder::new(&mut encoder);
        builder.mode(tar::HeaderMode::Deterministic);
        for entry in &manifest.entries {
            if entry.kind != ManifestEntryKind::Regular {
                continue;
            }
            let clean = is_safe_apply_target(&entry.path)?;
            let bytes = load(entry, entry_hash(entry)?)?;
            if bytes.len() as u64 != entry.size {
                return Err(FlockError::InvalidRequest(format!(
                    "archive size mismatch for '{clean}'"
                )));
            }
            let mut header = tar::Header::new_gnu();
            header.set_size(entry.size);
            header.set_mode(if entry.executable { 0o755 } else { 0o644 });
            header.set_entry_type(tar::EntryType::Regular);
            header.set_cksum();
            builder
                .append_data(&mut header, &clean, bytes.as_slice())
                .map_err(|e| {
                    FlockError::Internal(format!("failed to append '{clean}' to tar: {e}"))
                })?;
        }
        builder
            .finish()
            .map_err(|e| FlockError::Internal(format!("failed to finalize tar builder: {e}")))?;
    }
    encoder
        .finish()
        .map_err(|e| FlockError::Internal(format!("failed to finalize zstd archive: {e}")))
}

/// Safely unpacks a `.tar.zst` archive into `blob_store` by manually iterating entries.
/// **NEVER calls `tar::Archive::unpack`.**
/// Rejects symlinks, hardlinks, FIFOs, devices, unknown paths, size mismatches, hash mismatches,
/// and excessive decompression ratios.
pub fn unpack_tar_zst_verified(
    archive_bytes: &[u8],
    expected_manifest: &WorkspaceManifest,
    blob_store: &BlobStore,
    max_file_bytes: u64,
    max_total_bytes: u64,
) -> Result<u64> {
    let expected: HashMap<&str, (&str, u64)> = expected_manifest
        .entries
        .iter()
        .filter(|e| e.kind == ManifestEntryKind::Regular)
        .filter_map(|e| e.blake3.as_deref().map(|h| (e.path.as_str(), (h, e.size))))
        .collect();

    let decoder = zstd::stream::read::Decoder::new(archive_bytes)
        .map_err(|e| FlockError::InvalidRequest(format!("invalid tar.zst stream: {e}")))?;
    let mut archive = tar::Archive::new(decoder);
    let mut total_unpacked = 0u64;
    let ratio_cap = (archive_bytes.len() as u64)
        .saturating_mul(MAX_ZSTD_RATIO)
        .max(2 * 1024 * 1024)
        .min(max_total_bytes);

    let entries = archive
        .entries()
        .map_err(|e| FlockError::InvalidRequest(format!("invalid tar archive entries: {e}")))?;
    let mut seen_paths = BTreeSet::new();
    let max_entries = expected.len();

    for item in entries {
        if seen_paths.len() >= max_entries {
            return Err(FlockError::InvalidRequest(
                "tar archive contains more entries than declared in manifest".into(),
            ));
        }
        let mut entry = item
            .map_err(|e| FlockError::InvalidRequest(format!("corrupt tar entry: {e}")))?;
        let etype = entry.header().entry_type();
        if etype != tar::EntryType::Regular {
            return Err(FlockError::PermissionDenied(format!(
                "tar entry rejected (non-regular type {etype:?})"
            )));
        }
        let raw_path = entry
            .path()
            .map_err(|e| FlockError::InvalidRequest(format!("invalid tar entry path: {e}")))?
            .to_string_lossy()
            .to_string();
        let clean = is_safe_apply_target(&raw_path)?;
        if !seen_paths.insert(clean.clone()) {
            return Err(FlockError::InvalidRequest(format!(
                "duplicate tar entry rejected: '{clean}'"
            )));
        }
        let Some(&(exp_hash, exp_size)) = expected.get(clean.as_str()) else {
            return Err(FlockError::InvalidRequest(format!(
                "unexpected tar entry not in manifest: '{clean}'"
            )));
        };
        if exp_size > max_file_bytes {
            return Err(FlockError::InvalidRequest(format!(
                "tar entry '{clean}' exceeds max_file_bytes ({max_file_bytes})"
            )));
        }
        // Account for 512-byte tar header overhead against zip-bomb caps.
        total_unpacked = total_unpacked.saturating_add(512);
        if total_unpacked > max_total_bytes.saturating_add((max_entries as u64).saturating_mul(1024)) {
            return Err(FlockError::InvalidRequest(
                "tar.zst total unpacked size exceeded safety/quota limit".into(),
            ));
        }

        let mut raw = Vec::with_capacity(exp_size.min(64 * 1024) as usize);
        let mut buf = [0u8; 32 * 1024];
        loop {
            let n = entry
                .read(&mut buf)
                .map_err(|e| FlockError::InvalidRequest(format!("tar read error on '{clean}': {e}")))?;
            if n == 0 {
                break;
            }
            if raw.len() as u64 + n as u64 > exp_size || raw.len() as u64 + n as u64 > max_file_bytes {
                return Err(FlockError::InvalidRequest(format!(
                    "tar entry '{clean}' exceeded declared size ({exp_size})"
                )));
            }
            total_unpacked = total_unpacked.saturating_add(n as u64);
            if total_unpacked > max_total_bytes.saturating_add((max_entries as u64).saturating_mul(1024))
                || total_unpacked > ratio_cap
            {
                return Err(FlockError::InvalidRequest(
                    "tar.zst total unpacked size exceeded safety/quota limit".into(),
                ));
            }
            raw.extend_from_slice(&buf[..n]);
        }
        if raw.len() as u64 != exp_size {
            return Err(FlockError::InvalidRequest(format!(
                "tar entry '{clean}' size mismatch: expected {exp_size}, got {}",
                raw.len()
            )));
        }
        blob_store.put_raw_bytes(Some(exp_hash), &raw)?;
    }

    Ok(total_unpacked)
}

/// Materializes every Regular entry in `manifest` from `blob_store` into a fresh staging dir,
/// then atomically replaces `target_dir` while preserving an optional `.git` dir inside `target_dir`.
pub fn materialize_manifest_to_dir(
    manifest: &WorkspaceManifest,
    blob_store: &BlobStore,
    target_dir: &Path,
    staging_dir: &Path,
) -> Result<()> {
    if staging_dir.exists() {
        let _ = fs::remove_dir_all(staging_dir);
    }
    fs::create_dir_all(staging_dir).map_err(|e| {
        FlockError::Internal(format!(
            "failed to create staging dir '{}': {e}",
            staging_dir.display()
        ))
    })?;

    for entry in &manifest.entries {
        if entry.kind != ManifestEntryKind::Regular {
            continue;
        }
        let clean = is_safe_apply_target(&entry.path)?;
        let hash = entry.blake3.as_deref().ok_or_else(|| {
            FlockError::InvalidRequest(format!("missing blake3 for '{clean}'"))
        })?;
        let bytes = blob_store.get_raw_bytes_verified(hash)?;
        if bytes.len() as u64 != entry.size {
            let _ = fs::remove_dir_all(staging_dir);
            return Err(FlockError::InvalidRequest(format!(
                "stored blob size mismatch for '{clean}': declared {}, actual {}",
                entry.size,
                bytes.len()
            )));
        }
        let dest = staging_dir.join(&clean);
        if let Some(parent) = dest.parent() {
            fs::create_dir_all(parent).map_err(|e| {
                FlockError::Internal(format!(
                    "failed to create dir '{}': {e}",
                    parent.display()
                ))
            })?;
        }
        fs::write(&dest, &bytes).map_err(|e| {
            FlockError::Internal(format!("failed to write '{}': {e}", dest.display()))
        })?;
        set_executable(&dest, entry.executable)?;
    }

    if target_dir.try_exists()? {
        activate_staging(target_dir, staging_dir, |from, to| fs::rename(from, to))?;
    } else {
        if let Some(parent) = target_dir.parent() {
            fs::create_dir_all(parent).map_err(|e| {
                FlockError::Internal(format!(
                    "failed to create sandbox parent '{}': {e}",
                    parent.display()
                ))
            })?;
        }
        fs::rename(staging_dir, target_dir).map_err(|e| {
            let _ = fs::remove_dir_all(staging_dir);
            FlockError::Internal(format!(
                "failed to move staging dir into '{}': {e}",
                target_dir.display()
            ))
        })?;
    }

    Ok(())
}

// Keep the old tree until both the Git baseline and the staged tree are in place.
fn activate_staging(
    target: &Path,
    staging: &Path,
    activate: impl FnOnce(&Path, &Path) -> std::io::Result<()>,
) -> Result<()> {
    let old = target.with_extension(format!("old-{}", Uuid::new_v4().simple()));
    let old_git = old.join(".git");
    let staged_git = staging.join(".git");
    let preserve_git = target.join(".git").try_exists()?;
    if preserve_git && staged_git.try_exists()? {
        return Err(FlockError::InvalidRequest(
            "staging already contains .git".into(),
        ));
    }
    fs::rename(target, &old)?;
    let mut moved_git = false;
    let swap = (|| {
        if preserve_git {
            fs::rename(&old_git, &staged_git)?;
            moved_git = true;
        }
        activate(staging, target)
    })();
    if let Err(err) = swap {
        let restore = (|| -> std::io::Result<()> {
            if moved_git {
                fs::rename(&staged_git, &old_git)?;
            }
            fs::rename(&old, target)
        })();
        if let Err(restore_err) = restore {
            return Err(FlockError::Internal(format!(
                "sandbox swap failed: {err}, recovery failed: {restore_err} (old: {}, staging: {})",
                old.display(),
                staging.display()
            )));
        }
        let _ = fs::remove_dir_all(staging);
        return Err(FlockError::Internal(format!("sandbox swap failed: {err}")));
    }
    let _ = fs::remove_dir_all(old);
    Ok(())
}

/// Recursively computes disk usage in bytes of `path` (0 if missing; never follows symlinks).
pub fn compute_dir_size(path: &Path) -> u64 {
    if !path.exists() {
        return 0;
    }
    let Ok(meta) = fs::symlink_metadata(path) else {
        return 0;
    };
    if meta.file_type().is_symlink() {
        return 0;
    }
    if meta.is_file() {
        return meta.len();
    }
    let mut total = 0u64;
    let Ok(entries) = fs::read_dir(path) else {
        return 0;
    };
    for entry in entries.flatten() {
        let p = entry.path();
        if let Ok(m) = fs::symlink_metadata(&p) {
            if m.file_type().is_symlink() {
                continue;
            }
            if m.is_file() {
                total = total.saturating_add(m.len());
            } else if m.is_dir() {
                total = total.saturating_add(compute_dir_size(&p));
            }
        }
    }
    total
}

#[cfg(test)]
mod audit_swap {
    use super::*;

    #[test]
    fn blob_archive_uses_only_the_verified_snapshot() {
        let tmp = tempfile::tempdir().unwrap();
        let workspace = tmp.path().join("workspace");
        fs::create_dir(&workspace).unwrap();
        let file = workspace.join("file");
        fs::write(&file, b"before").unwrap();
        let manifest = crate::scan_workspace(&workspace, "proj", None, &Default::default())
            .unwrap()
            .manifest;
        let entry = &manifest.entries[0];
        let hash = entry.blake3.as_deref().unwrap();
        let store = BlobStore::new(tmp.path().join("blobs"));
        store.ingest_manifest_entry(&workspace, entry).unwrap();

        fs::write(&file, b"edited").unwrap();
        assert!(store.ingest_manifest_entry(&workspace, entry).is_err());
        assert_eq!(store.list_blobs().len(), 1);
        fs::remove_file(file).unwrap();
        let archive = store.pack_tar_zst(&manifest).unwrap();
        let remote = BlobStore::new(tmp.path().join("remote"));
        unpack_tar_zst_verified(&archive, &manifest, &remote, 1024, 4096).unwrap();
        assert_eq!(remote.get_raw_bytes_verified(hash).unwrap(), b"before");

        let blob = store.blob_path(hash).unwrap();
        fs::write(&blob, b"edited").unwrap();
        assert!(store.pack_tar_zst(&manifest).is_err());
        assert!(store.get_zstd_bytes(hash).is_err());
        #[cfg(unix)]
        {
            fs::remove_file(&blob).unwrap();
            std::os::unix::fs::symlink(remote.blob_path(hash).unwrap(), blob).unwrap();
            assert!(store.pack_tar_zst(&manifest).is_err());
        }
    }

    #[cfg(unix)]
    #[test]
    fn pack_tar_zst_rejects_symlinks_even_when_the_bytes_match() {
        use std::os::unix::fs::symlink;

        for swapped in ["dir", "dir/file"] {
            let tmp = tempfile::tempdir().unwrap();
            let root = tmp.path().join("workspace");
            fs::create_dir_all(root.join("dir")).unwrap();
            fs::write(root.join("dir/file"), b"before").unwrap();
            let manifest = crate::scan_workspace(&root, "proj", None, &Default::default())
                .unwrap()
                .manifest;
            let saved = tmp.path().join("saved");
            fs::rename(root.join(swapped), &saved).unwrap();
            symlink(&saved, root.join(swapped)).unwrap();
            assert!(matches!(
                pack_tar_zst(&root, &manifest),
                Err(FlockError::PermissionDenied(_))
            ));
        }
    }

    #[test]
    fn pack_tar_zst_rejects_changed_content_and_bad_sizes() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("file");
        fs::write(&path, b"before").unwrap();
        let mut manifest = crate::scan_workspace(tmp.path(), "proj", None, &Default::default())
            .unwrap()
            .manifest;
        fs::write(&path, b"edited").unwrap();
        assert!(pack_tar_zst(tmp.path(), &manifest).is_err());
        fs::write(&path, b"before").unwrap();
        manifest.entries[0].size += 1;
        assert!(pack_tar_zst(tmp.path(), &manifest).is_err());
    }

    #[test]
    fn failed_activation_restores_baseline_and_old_tree() {
        let tmp = tempfile::tempdir().unwrap();
        let target = tmp.path().join("target");
        let staging = tmp.path().join("staging");
        fs::create_dir_all(target.join(".git")).unwrap();
        fs::write(target.join(".git/marker"), "baseline").unwrap();
        fs::write(target.join("old"), "content").unwrap();
        fs::create_dir(&staging).unwrap();
        fs::write(staging.join(".git"), "in use").unwrap();
        assert!(activate_staging(&target, &staging, |_, _| Ok(())).is_err());
        assert!(target.join(".git/marker").is_file());
        if staging.join(".git").is_file() {
            fs::remove_file(staging.join(".git")).unwrap();
        }
        fs::create_dir_all(&staging).unwrap();
        assert!(
            activate_staging(&target, &staging, |_, _| Err(std::io::Error::other(
                "activation failed"
            )))
            .is_err()
        );
        assert_eq!(fs::read(target.join(".git/marker")).unwrap(), b"baseline");
        assert_eq!(fs::read(target.join("old")).unwrap(), b"content");
    }
}
