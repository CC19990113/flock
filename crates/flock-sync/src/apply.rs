use crate::blob_store::BlobStore;
use crate::filter::{
    ensure_no_symlink_ancestors, is_safe_apply_target, scan_bytes_for_secrets, validate_safe_id,
};
use crate::manifest::{is_eol_only_diff, is_executable, regular_entries_map, validate_revision_id};
use flock_core::{
    FlockError, ManifestEntry, ManifestEntryKind, ProjectionApplyConflict, ProjectionApplyResult,
    ProjectionFileDiff, Result, WorkspaceManifest,
};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use uuid::Uuid;

// Use one-component *at operations so replacing an ancestor after validation
// cannot redirect I/O. Keep the ABI definitions local (no new crate dependency).
#[cfg(any(
    target_vendor = "apple",
    all(
        target_os = "linux",
        any(target_arch = "x86_64", target_arch = "aarch64")
    )
))]
mod relative {
    use std::ffi::{CString, c_char, c_int};
    use std::fs::{File, OpenOptions};
    use std::io;
    use std::os::fd::{AsRawFd, FromRawFd};
    use std::os::unix::fs::OpenOptionsExt;
    use std::path::Path;

    #[cfg(target_vendor = "apple")]
    mod flags {
        pub type Mode = u16;
        pub const O_NOFOLLOW: i32 = 0x100;
        pub const O_DIRECTORY: i32 = 0x100000;
        pub const O_CLOEXEC: i32 = 0x1000000;
        pub const O_NONBLOCK: i32 = 4;
        pub const O_CREAT_EXCL: i32 = 0x200 | 0x800;
    }
    #[cfg(target_os = "linux")]
    mod flags {
        pub type Mode = u32;
        pub const O_NOFOLLOW: i32 = if cfg!(target_arch = "aarch64") {
            0x8000
        } else {
            0x20000
        };
        pub const O_DIRECTORY: i32 = O_NOFOLLOW >> 1;
        pub const O_CLOEXEC: i32 = 0x80000;
        pub const O_NONBLOCK: i32 = 0x800;
        pub const O_CREAT_EXCL: i32 = 0x40 | 0x80;
    }
    use flags::*;

    unsafe extern "C" {
        fn openat(fd: c_int, name: *const c_char, flags: c_int, ...) -> c_int;
        fn mkdirat(fd: c_int, name: *const c_char, mode: Mode) -> c_int;
        fn renameat(src: c_int, from: *const c_char, dst: c_int, to: *const c_char) -> c_int;
        fn unlinkat(fd: c_int, name: *const c_char, flags: c_int) -> c_int;
    }

    pub(super) struct Dir(File);

    impl Dir {
        pub fn root(path: &Path) -> io::Result<Self> {
            OpenOptions::new()
                .read(true)
                .custom_flags(O_NOFOLLOW | O_DIRECTORY)
                .open(path)
                .map(Self)
        }

        fn open(&self, name: &str, flags: c_int) -> io::Result<File> {
            let name = CString::new(name)?;
            // SAFETY: Both the directory and NUL-terminated name outlive the
            // syscall. The variadic mode is supplied even when unused.
            let fd = unsafe {
                openat(
                    self.0.as_raw_fd(),
                    name.as_ptr(),
                    flags | O_NOFOLLOW | O_CLOEXEC,
                    0o600_u32,
                )
            };
            if fd < 0 {
                return Err(io::Error::last_os_error());
            }
            // SAFETY: Successful openat transfers ownership of a fresh fd.
            Ok(unsafe { File::from_raw_fd(fd) })
        }

        pub fn child(&self, name: &str) -> io::Result<Self> {
            self.open(name, O_DIRECTORY).map(Self)
        }

        pub fn mkdir(&self, name: &str) -> io::Result<()> {
            let name = CString::new(name)?;
            // SAFETY: The borrowed directory and name remain valid for this call.
            let rc = unsafe { mkdirat(self.0.as_raw_fd(), name.as_ptr(), 0o777) };
            status(rc)
        }

        pub fn read(&self, name: &str) -> io::Result<File> {
            self.open(name, O_NONBLOCK)
        }

        pub fn create_new(&self, name: &str) -> io::Result<File> {
            self.open(name, 1 /* O_WRONLY */ | O_CREAT_EXCL)
        }

        pub fn rename(&self, from: &str, to: &str) -> io::Result<()> {
            let fd = self.0.as_raw_fd();
            let (from, to) = (CString::new(from)?, CString::new(to)?);
            // SAFETY: Both names and the shared directory fd are live for the call.
            status(unsafe { renameat(fd, from.as_ptr(), fd, to.as_ptr()) })
        }

        pub fn remove(&self, name: &str) -> io::Result<()> {
            let name = CString::new(name)?;
            // SAFETY: The borrowed directory and name remain valid for this call.
            status(unsafe { unlinkat(self.0.as_raw_fd(), name.as_ptr(), 0) })
        }
    }

    fn status(rc: c_int) -> io::Result<()> {
        if rc == 0 {
            Ok(())
        } else {
            Err(io::Error::last_os_error())
        }
    }
}

#[cfg(not(any(
    target_vendor = "apple",
    all(
        target_os = "linux",
        any(target_arch = "x86_64", target_arch = "aarch64")
    )
)))]
mod relative {
    use std::fs::{self, File};
    use std::io;
    use std::path::{Path, PathBuf};

    pub(super) struct Dir(PathBuf);

    impl Dir {
        pub fn root(path: &Path) -> io::Result<Self> {
            if !path.symlink_metadata()?.is_dir() {
                return Err(io::Error::other("expected a non-symlink directory"));
            }
            Ok(Self(path.to_owned()))
        }
        pub fn child(&self, name: &str) -> io::Result<Self> {
            Self::root(&self.0.join(name))
        }
        pub fn mkdir(&self, name: &str) -> io::Result<()> {
            fs::create_dir(self.0.join(name))
        }
        pub fn read(&self, name: &str) -> io::Result<File> {
            File::open(self.0.join(name))
        }
        pub fn create_new(&self, name: &str) -> io::Result<File> {
            File::create_new(self.0.join(name))
        }
        pub fn rename(&self, from: &str, to: &str) -> io::Result<()> {
            fs::rename(self.0.join(from), self.0.join(to))
        }
        pub fn remove(&self, name: &str) -> io::Result<()> {
            fs::remove_file(self.0.join(name))
        }
    }
}

/// A validated relative name. Recheck the filesystem on every operation,
/// including when a path was already accepted by plan_apply.
pub(crate) struct CheckedPath<'a> {
    root: &'a Path,
    rel: String,
}

impl<'a> CheckedPath<'a> {
    pub(crate) fn new(root: &'a Path, rel: &str) -> Result<Self> {
        Ok(Self {
            root,
            rel: is_safe_apply_target(rel)?,
        })
    }

    // The fixed backup prefix is outside the workspace path length/depth limits.
    fn backup_in<'b>(&self, root: &'b Path) -> CheckedPath<'b> {
        CheckedPath {
            root,
            rel: format!("files/{}", self.rel),
        }
    }

    fn metadata(&self) -> Result<Option<fs::Metadata>> {
        if fs::symlink_metadata(self.root)?.is_symlink() {
            return Err(FlockError::PermissionDenied("symlink root rejected".into()));
        }
        ensure_no_symlink_ancestors(self.root, &self.rel)?;
        match fs::symlink_metadata(self.root.join(&self.rel)) {
            Ok(meta) if !meta.is_symlink() && meta.is_file() => Ok(Some(meta)),
            Ok(_) => Err(FlockError::PermissionDenied(format!(
                "non-regular file rejected: '{}'",
                self.rel
            ))),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e.into()),
        }
    }

    fn parent(&self, create: bool) -> Result<(relative::Dir, &str)> {
        let mut dir = relative::Dir::root(self.root)?;
        let mut components = self.rel.split('/');
        let name = components.next_back().expect("validated path");
        for component in components {
            dir = match dir.child(component) {
                Err(e) if create && e.kind() == io::ErrorKind::NotFound => {
                    dir.mkdir(component)?;
                    dir.child(component)?
                }
                result => result?,
            };
        }
        Ok((dir, name))
    }

    pub(crate) fn open(&self) -> Result<Option<File>> {
        let Some(meta) = self.metadata()? else {
            return Ok(None);
        };
        let (dir, name) = self.parent(false)?;
        let file = dir.read(name)?;
        check_identity(&meta, &file.metadata()?)?;
        Ok(Some(file))
    }

    fn create_new(&self) -> Result<File> {
        self.metadata()?;
        let (dir, name) = self.parent(true)?;
        Ok(dir.create_new(name)?)
    }

    fn read_for_diff(&self) -> Result<Option<(Vec<u8>, fs::Metadata)>> {
        let Some(mut file) = self.open()? else {
            return Ok(None);
        };
        let meta = file.metadata()?;
        let mut bytes = Vec::new();
        file.read_to_end(&mut bytes)?;
        check_identity(&meta, &file.metadata()?)?;
        Ok(Some((bytes, meta)))
    }

    fn preimage(&self) -> Result<Option<(String, fs::Metadata)>> {
        let Some(mut file) = self.open()? else {
            return Ok(None);
        };
        let meta = file.metadata()?;
        let mut hasher = blake3::Hasher::new();
        io::copy(&mut file, &mut hasher)?;
        check_identity(&meta, &file.metadata()?)?;
        Ok(Some((hasher.finalize().to_hex().to_string(), meta)))
    }

    fn recheck(&self, before: Option<&fs::Metadata>) -> Result<()> {
        match (before, self.metadata()?) {
            (Some(old), Some(current)) => check_identity(old, &current),
            (None, None) => Ok(()),
            _ => Err(FlockError::InvalidRequest(format!(
                "TOCTOU conflict: '{}' changed during apply",
                self.rel
            ))),
        }
    }

    fn replace(
        &self,
        before: Option<&fs::Metadata>,
        fill: impl FnOnce(&mut File) -> Result<()>,
    ) -> Result<()> {
        self.recheck(before)?;
        let (dir, name) = self.parent(true)?;
        let tmp = format!(".flock-tmp-{}", Uuid::new_v4().simple());
        let mut file = dir.create_new(&tmp)?;
        let result = (|| {
            fill(&mut file)?;
            self.recheck(before)?;
            let tmp_path = self.root.join(&self.rel).with_file_name(&tmp);
            check_identity(&file.metadata()?, &fs::symlink_metadata(tmp_path)?)?;
            dir.rename(&tmp, name)?;
            Ok(())
        })();
        if result.is_err() {
            let _ = dir.remove(&tmp);
        }
        result
    }

    fn remove(&self, before: &fs::Metadata) -> Result<()> {
        let (dir, name) = self.parent(false)?;
        self.recheck(Some(before))?;
        Ok(dir.remove(name)?)
    }
}

fn check_identity(meta: &fs::Metadata, opened: &fs::Metadata) -> Result<()> {
    if !meta.is_file() || !opened.is_file() {
        return Err(FlockError::PermissionDenied(
            "expected a regular file".into(),
        ));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if (meta.dev(), meta.ino()) != (opened.dev(), opened.ino()) {
            return Err(FlockError::PermissionDenied(
                "file replaced during operation".into(),
            ));
        }
    }
    if meta.len() != opened.len() || meta.modified().ok() != opened.modified().ok() {
        return Err(FlockError::InvalidRequest(
            "TOCTOU conflict: file changed during operation".into(),
        ));
    }
    Ok(())
}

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

        let local = CheckedPath::new(local_root, &clean)?.read_for_diff()?;
        let local_bytes = local.as_ref().map(|(bytes, _)| bytes.as_slice());
        let local_hash = local_bytes.map(|bytes| blake3::hash(bytes).to_hex().to_string());
        let remote_bytes = blob_store.get_raw_bytes_verified(remote_hash).ok();
        let eol_only = match (local_bytes, remote_bytes.as_deref()) {
            (Some(lb), Some(rb)) => is_eol_only_diff(lb, rb),
            _ => false,
        };
        let change = if base_entry.is_none() {
            "added"
        } else {
            "modified"
        };
        let unified_diff = build_compact_diff(&clean, local_bytes, remote_bytes.as_deref(), change);
        diffs.push(ProjectionFileDiff {
            path: clean.clone(),
            change: change.to_string(),
            unified_diff,
            eol_only,
        });

        // Already matches remote desired content -> idempotent no-op.
        if local_hash.as_deref() == Some(remote_hash)
            && let Some((_, meta)) = &local
            && is_executable(meta) == cand_entry.executable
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
        let Some((local_bytes, _)) = CheckedPath::new(local_root, &clean)?.read_for_diff()? else {
            // Already deleted locally -> idempotent.
            continue;
        };
        let local_hash = blake3::hash(&local_bytes).to_hex().to_string();
        diffs.push(ProjectionFileDiff {
            path: clean.clone(),
            change: "deleted".to_string(),
            unified_diff: build_compact_diff(&clean, Some(&local_bytes), None, "deleted"),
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
    let snapshot = format!("{safe_rev}-{}", Uuid::new_v4().simple());
    let backup_dir: PathBuf = canon_backups_root.join(&safe_proj_id).join(&snapshot);
    ensure_no_symlink_ancestors(&canon_backups_root, &safe_proj_id)?;
    let root = relative::Dir::root(&canon_backups_root)?;
    if let Err(e) = root.mkdir(&safe_proj_id)
        && e.kind() != io::ErrorKind::AlreadyExists
    {
        return Err(e.into());
    }
    root.child(&safe_proj_id)?.mkdir(&snapshot)?;
    let canon_backup_dir = fs::canonicalize(&backup_dir)
        .map_err(|e| FlockError::Internal(format!("failed to canonicalize backup dir: {e}")))?;
    if !canon_backup_dir.starts_with(&canon_backups_root) || canon_backup_dir == canon_backups_root
    {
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
        let target = CheckedPath::new(local_root, rel)?;
        if let Some(mut src) = target.open()? {
            let meta = src.metadata()?;
            let backup = target.backup_in(&canon_backup_dir);
            let mut dest = backup.create_new()?;
            io::copy(&mut src, &mut dest)?;
            check_identity(&meta, &src.metadata()?)?;
            dest.set_permissions(meta.permissions())?;
            backup_entries.push(BackupRecord {
                path: target.rel,
                existed: true,
                executable: is_executable(&meta),
                backup_rel: Some(backup.rel),
            });
        } else {
            backup_entries.push(BackupRecord {
                path: target.rel,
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
    CheckedPath::new(&canon_backup_dir, "manifest.json")?
        .create_new()?
        .write_all(&serde_json::to_vec_pretty(&bmanifest)?)?;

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
                    let target = CheckedPath::new(local_root, path)?;
                    let current = target.preimage()?;
                    if current.as_ref().map(|(hash, _)| hash) != base_hash.as_ref() {
                        return Err(FlockError::InvalidRequest(format!(
                            "TOCTOU conflict: '{path}' changed before apply"
                        )));
                    }
                    let bytes = blob_store.get_raw_bytes_verified(blake3)?;
                    target.replace(current.as_ref().map(|(_, meta)| meta), |file| {
                        file.write_all(&bytes)?;
                        #[cfg(unix)]
                        {
                            use std::os::unix::fs::PermissionsExt;
                            let mode = if *executable { 0o755 } else { 0o644 };
                            file.set_permissions(fs::Permissions::from_mode(mode))?;
                        }
                        Ok(())
                    })?;
                    completed.push(entry);
                    written += 1;
                }
                PlannedOp::Delete { path, base_hash } => {
                    let target = CheckedPath::new(local_root, path)?;
                    if let Some((cur_hash, meta)) = target.preimage()? {
                        if cur_hash != *base_hash {
                            return Err(FlockError::InvalidRequest(format!(
                                "TOCTOU conflict: '{path}' changed before delete"
                            )));
                        }
                        target.remove(&meta)?;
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
    let mut manifest_file = CheckedPath::new(&canon_backup, "manifest.json")?
        .open()?
        .ok_or_else(|| {
            FlockError::NotFound(format!(
                "backup manifest missing in '{}'",
                canon_backup.display()
            ))
        })?;
    let mut manifest_bytes = Vec::new();
    manifest_file.read_to_end(&mut manifest_bytes)?;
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
    let target = CheckedPath::new(local_root, &entry.path)?;
    let before = target.metadata()?;
    if entry.existed {
        let backup = target.backup_in(canon_backup);
        if entry.backup_rel.as_deref() != Some(backup.rel.as_str()) {
            return Err(FlockError::PermissionDenied(format!(
                "invalid backup path for '{}'",
                entry.path
            )));
        }
        let mut src = backup.open()?.ok_or_else(|| {
            FlockError::Internal(format!(
                "failed to restore '{}': backup missing",
                entry.path
            ))
        })?;
        let meta = src.metadata()?;
        // Replace the directory entry, preserving the backup mode without
        // ever writing through a hard link or opening the old target for write.
        target.replace(before.as_ref(), |tmp| {
            io::copy(&mut src, &mut *tmp)?;
            check_identity(&meta, &src.metadata()?)?;
            tmp.set_permissions(meta.permissions())?;
            Ok(())
        })?;
        return Ok(1);
    }
    if let Some(meta) = before {
        target.remove(&meta)?;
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

    #[cfg(any(
        target_vendor = "apple",
        all(
            target_os = "linux",
            any(target_arch = "x86_64", target_arch = "aarch64")
        )
    ))]
    #[test]
    fn parent_swap_during_staging_aborts_and_cleans_the_original_directory() {
        let tmp = tempfile::tempdir().unwrap();
        let parent = tmp.path().join("dir");
        let moved = tmp.path().join("moved");
        let outside = tmp.path().join("outside");
        fs::create_dir(&parent).unwrap();
        fs::create_dir(&outside).unwrap();
        let target = CheckedPath::new(tmp.path(), "dir/new").unwrap();
        let result = target.replace(None, |file| {
            file.write_all(b"staged")?;
            fs::rename(&parent, &moved)?;
            std::os::unix::fs::symlink(&outside, &parent)?;
            Ok(())
        });
        assert!(matches!(result, Err(FlockError::PermissionDenied(_))));
        assert_eq!(fs::read_dir(moved).unwrap().count(), 0);
        assert_eq!(fs::read_dir(outside).unwrap().count(), 0);
    }

    #[test]
    fn backup_prefix_does_not_reduce_the_workspace_depth_limit() {
        let tmp = tempfile::tempdir().unwrap();
        let path = "d/".repeat(crate::filter::MAX_PROJECTION_PATH_DEPTH - 1) + "notes";
        let (local, backup) = deleted_file_backup(tmp.path(), &path);
        rollback_backup(&backup, &local).unwrap();
        assert_eq!(fs::read(local.join(path)).unwrap(), b"before");
    }

    #[cfg(unix)]
    #[test]
    fn deletion_preview_rejects_dangling_symlink() {
        let tmp = tempfile::tempdir().unwrap();
        let local = tmp.path();
        let scan = || {
            crate::scan_workspace(local, "proj", None, &Default::default())
                .unwrap()
                .manifest
        };
        let candidate = scan();
        let file = local.join("file");
        fs::write(&file, b"before").unwrap();
        let base = scan();
        fs::remove_file(&file).unwrap();
        std::os::unix::fs::symlink(local.join("missing"), &file).unwrap();
        let store = BlobStore::new(local.join("blobs"));
        let plan = plan_apply(&base, &candidate, local, &store).unwrap();
        assert!(plan.ops.is_empty());
        assert_eq!(plan.conflicts.len(), 1);
        assert!(plan.conflicts[0].reason.contains("symlink"));
    }

    fn deleted_file_backup(root: &Path, path: &str) -> (PathBuf, PathBuf) {
        let local = root.join("local");
        fs::create_dir_all(local.join(path).parent().unwrap()).unwrap();
        fs::write(local.join(path), b"before").unwrap();
        let store = BlobStore::new(root.join("blobs"));
        let plan = ApplyPlan {
            ops: vec![PlannedOp::Delete {
                path: path.into(),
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
            &root.join("backups"),
        )
        .unwrap();
        (local, PathBuf::from(result.backup_dir.unwrap()))
    }

    #[cfg(unix)]
    #[test]
    fn rollback_replaces_hard_link_without_changing_the_other_inode_or_mode() {
        use std::os::unix::fs::{MetadataExt, PermissionsExt};

        let tmp = tempfile::tempdir().unwrap();
        let (local, backup) = deleted_file_backup(tmp.path(), "dir/file");
        let target = local.join("dir/file");
        let original = tmp.path().join("original");
        fs::write(&original, b"other").unwrap();
        for mode in [0o600, 0o400] {
            fs::set_permissions(&original, fs::Permissions::from_mode(mode)).unwrap();
            fs::hard_link(&original, &target).unwrap();
            assert_eq!(rollback_backup(&backup, &local).unwrap(), 1);
            assert_eq!(fs::read(&target).unwrap(), b"before");
            assert_eq!(fs::read(&original).unwrap(), b"other");
            let meta = fs::metadata(&original).unwrap();
            assert_eq!(meta.mode() & 0o777, mode);
            assert_ne!(meta.ino(), fs::metadata(&target).unwrap().ino());
            fs::remove_file(&target).unwrap();
        }
    }

    #[cfg(unix)]
    #[test]
    fn rollback_rejects_symlinks_in_source_and_destination() {
        use std::os::unix::fs::symlink;

        for swap in [
            "files/dir",
            "files/dir/file",
            "dir",
            "dir/file",
            "manifest.json",
        ] {
            let tmp = tempfile::tempdir().unwrap();
            let (local, backup) = deleted_file_backup(tmp.path(), "dir/file");
            let target = local.join("dir/file");
            fs::write(&target, b"current").unwrap();
            let outside = tmp.path().join("outside");
            let path = if swap.starts_with("dir") {
                local.join(swap)
            } else {
                backup.join(swap)
            };
            fs::rename(&path, &outside).unwrap();
            symlink(&outside, &path).unwrap();
            assert!(rollback_backup(&backup, &local).is_err(), "{swap}");
            assert_eq!(fs::read(target).unwrap(), b"current");
        }
    }

    #[cfg(unix)]
    #[test]
    fn apply_rechecks_symlinks_between_backup_and_mutation() {
        use std::os::unix::fs::symlink;

        let tmp = tempfile::tempdir().unwrap();
        let local = tmp.path().join("local");
        let outside = tmp.path().join("outside");
        let store = BlobStore::new(tmp.path().join("blobs"));
        let before = store.put_raw_bytes(None, b"before").unwrap();
        let after = store.put_raw_bytes(None, b"after").unwrap();
        fs::create_dir(&local).unwrap();
        fs::create_dir(&outside).unwrap();
        fs::write(outside.join("file"), b"before").unwrap();
        symlink(&outside, local.join("dir")).unwrap();
        symlink(outside.join("file"), local.join("link")).unwrap();
        symlink(outside.join("missing"), local.join("dangling")).unwrap();
        for path in ["dir/file", "link", "dir/new", "dangling"] {
            let existed = matches!(path, "dir/file" | "link");
            let manifest = BackupManifest {
                projection_id: "proj".into(),
                revision: String::new(),
                pre_apply_revision: None,
                pre_apply_manifest_json: None,
                entries: vec![BackupRecord {
                    path: path.into(),
                    existed,
                    executable: false,
                    backup_rel: None,
                }],
            };
            let mut ops = vec![PlannedOp::Write {
                path: path.into(),
                blake3: after.clone(),
                executable: true,
                base_hash: existed.then(|| before.clone()),
                change: if existed { "modified" } else { "added" },
            }];
            if existed {
                ops.push(PlannedOp::Delete {
                    path: path.into(),
                    base_hash: before.clone(),
                });
            }
            for op in ops {
                let plan = ApplyPlan {
                    ops: vec![op],
                    conflicts: vec![],
                    diffs: vec![],
                };
                let result = apply_operations(&plan, &local, &store, tmp.path(), &manifest);
                assert!(
                    matches!(result, Err(FlockError::PermissionDenied(_))),
                    "{path}: {result:?}"
                );
                assert_eq!(fs::read(outside.join("file")).unwrap(), b"before");
                assert!(!outside.join("new").exists());
            }
        }
    }

    #[cfg(unix)]
    #[test]
    fn apply_rejects_symlinks_swapped_in_after_planning_before_backup() {
        use std::os::unix::fs::symlink;

        for ancestor in [true, false] {
            let tmp = tempfile::tempdir().unwrap();
            let local = tmp.path().join("local");
            let outside = tmp.path().join("outside");
            let backups = tmp.path().join("backups");
            let store = BlobStore::new(tmp.path().join("blobs"));
            fs::create_dir_all(local.join("dir")).unwrap();
            fs::create_dir(&outside).unwrap();
            let scan = || {
                crate::scan_workspace(&local, "proj", None, &Default::default())
                    .unwrap()
                    .manifest
            };
            let candidate = scan();
            fs::write(local.join("dir/file"), b"before").unwrap();
            let base = scan();
            let plan = plan_apply(&base, &candidate, &local, &store).unwrap();
            assert_eq!(plan.ops.len(), 1);

            let swapped = if ancestor { "dir" } else { "dir/file" };
            let saved = outside.join("saved");
            fs::rename(local.join(swapped), &saved).unwrap();
            symlink(&saved, local.join(swapped)).unwrap();
            let result = apply_plan("proj", &candidate.revision, plan, &local, &store, &backups);
            assert!(matches!(result, Err(FlockError::PermissionDenied(_))));
            assert_eq!(fs::read(local.join("dir/file")).unwrap(), b"before");
            assert_eq!(crate::compute_dir_size(&backups), 0);
        }
    }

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
