//! Filesystem operations that never follow symlinks while walking a tree.
use crate::{WorktreeCowBackend as Backend, WorktreeDiskUsage};
use std::fs::{self, File, Metadata};
use std::io::{self, ErrorKind};
use std::path::Path;

#[cfg(any(windows, test))]
mod blocks;
#[cfg(windows)]
pub(crate) mod windows;

#[derive(Clone, Copy, Default)]
pub(crate) struct CopyPlan {
    #[cfg(windows)]
    cluster: Option<u64>,
}

impl CopyPlan {
    // Query capabilities once per checkout or artifact, not per descendant.
    pub(crate) fn between(_src: &Path, _dst_dir: &Path) -> Self {
        Self {
            #[cfg(windows)]
            cluster: windows::clone_cluster(_src, _dst_dir),
        }
    }
}

#[cfg(target_os = "macos")]
unsafe extern "C" {
    fn clonefile(src: *const std::ffi::c_char, dst: *const std::ffi::c_char, flags: u32) -> i32;
}

#[cfg(all(target_os = "linux", target_env = "musl"))]
type IoctlRequest = std::ffi::c_int;
#[cfg(all(target_os = "linux", not(target_env = "musl")))]
type IoctlRequest = std::ffi::c_ulong;

#[cfg(target_os = "linux")]
unsafe extern "C" {
    fn ioctl(fd: std::ffi::c_int, request: IoctlRequest, ...) -> std::ffi::c_int;
}

#[cfg(target_os = "macos")]
fn should_fallback_clonefile(raw_errno: Option<i32>) -> bool {
    // Darwin EXDEV, ENOTSUP, EOPNOTSUPP, EINVAL and ENOSYS.
    matches!(raw_errno, Some(18 | 45 | 102 | 22 | 78))
}

#[cfg(target_os = "macos")]
fn apfs_clone(src: &Path, dst: &Path) -> io::Result<bool> {
    use std::{ffi::CString, os::unix::ffi::OsStrExt};
    let src = CString::new(src.as_os_str().as_bytes())?;
    let dst = CString::new(dst.as_os_str().as_bytes())?;
    const CLONE_NOFOLLOW: u32 = 0x0001;
    // SAFETY: both CStrings own NUL-terminated buffers whose pointers remain
    // valid for the entire synchronous call. clonefile retains neither pointer.
    if unsafe { clonefile(src.as_ptr(), dst.as_ptr(), CLONE_NOFOLLOW) } == 0 {
        return Ok(true);
    }
    let err = io::Error::last_os_error();
    if should_fallback_clonefile(err.raw_os_error()) {
        Ok(false)
    } else {
        Err(err)
    }
}

#[cfg(target_os = "macos")]
fn clear_partial_directory(dst: &Path) -> io::Result<()> {
    // clonefile may create a prefix of the tree before rejecting a descendant.
    // The byte-copy fallback expects an absent destination.
    match dst.symlink_metadata() {
        Ok(meta) if meta.is_dir() => fs::remove_dir_all(dst),
        Ok(_) => Err(ErrorKind::AlreadyExists.into()),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e),
    }
}

pub(crate) fn is_link_or_junction(meta: &Metadata) -> bool {
    if meta.file_type().is_symlink() {
        return true;
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0400;
        if meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return true;
        }
    }
    false
}

#[cfg(unix)]
pub(crate) fn link(target: &Path, dst: &Path, _: bool) -> io::Result<()> {
    std::os::unix::fs::symlink(target, dst)
}

#[cfg(windows)]
pub(crate) fn link(target: &Path, dst: &Path, dir: bool) -> io::Result<()> {
    use std::os::windows::fs::{symlink_dir, symlink_file};
    if !dir {
        return symlink_file(target, dst);
    }
    match symlink_dir(target, dst) {
        Ok(()) => Ok(()),
        Err(err)
            if err.kind() == ErrorKind::PermissionDenied
                || matches!(err.raw_os_error(), Some(1314)) =>
        {
            windows::junction(target, dst)
        }
        Err(err) => Err(err),
    }
}

#[cfg(not(any(unix, windows)))]
pub(crate) fn link(_: &Path, _: &Path, _: bool) -> io::Result<()> {
    Err(ErrorKind::Unsupported.into())
}

/// Clone one file or directory into an absent destination. A mixed directory
/// reports fallback if any regular file required a byte copy.
pub fn clone_path(src: &Path, dst: &Path) -> io::Result<Backend> {
    clone_with_plan(src, dst, None)
}

pub(crate) fn clone_with_plan(
    src: &Path,
    dst: &Path,
    plan: Option<CopyPlan>,
) -> io::Result<Backend> {
    let meta = fs::symlink_metadata(src)?;
    match dst.symlink_metadata() {
        Ok(_) => return Err(ErrorKind::AlreadyExists.into()),
        Err(e) if e.kind() == ErrorKind::NotFound => {}
        Err(e) => return Err(e),
    }
    // Resolve even a single-component destination against the current
    // directory before testing whether it would recurse into the source.
    let absolute = std::path::absolute(dst)?;
    if let Some(parent) = absolute.parent() {
        if meta.is_dir() {
            let root = src.canonicalize()?;
            let existing = parent
                .ancestors()
                .find(|p| p.exists())
                .unwrap_or(Path::new("."));
            if existing.canonicalize()?.starts_with(&root)
                || parent
                    .components()
                    .any(|part| part == std::path::Component::ParentDir)
            {
                return Err(io::Error::new(
                    ErrorKind::InvalidInput,
                    "destination inside source",
                ));
            }
        }
        fs::create_dir_all(parent)?;
    }
    #[cfg(target_os = "macos")]
    if meta.is_file() || meta.is_dir() {
        if apfs_clone(src, dst)? {
            return Ok(Backend::ApfsClonefile);
        }
        if meta.is_dir() {
            clear_partial_directory(dst)?;
            // clonefile already ruled out CoW. Check the entire fallback before
            // allocating a partial copy of a large build directory.
            check_copy_space(
                &File::open(parent_dir(dst))?,
                disk_usage(src)?.logical_bytes,
            )?;
        }
    }
    let plan = plan.unwrap_or_else(|| {
        if is_link_or_junction(&meta) {
            CopyPlan::default()
        } else {
            CopyPlan::between(src, parent_dir(&absolute))
        }
    });
    #[cfg(windows)]
    if meta.is_dir() && !is_link_or_junction(&meta) && plan.cluster.is_none() {
        windows::check_space(parent_dir(&absolute), disk_usage(src)?.logical_bytes)?;
    }
    Ok(clone_entry(src, dst, meta, plan)?.unwrap_or(Backend::FallbackCopy))
}

pub(crate) fn combine(first: Option<Backend>, next: Option<Backend>) -> Option<Backend> {
    if first == Some(Backend::FallbackCopy) {
        first
    } else {
        next.or(first)
    }
}

fn clone_entry(
    src: &Path,
    dst: &Path,
    meta: Metadata,
    plan: CopyPlan,
) -> io::Result<Option<Backend>> {
    if is_link_or_junction(&meta) {
        #[cfg(windows)]
        let dir =
            meta.is_dir() || std::os::windows::fs::FileTypeExt::is_symlink_dir(&meta.file_type());
        #[cfg(not(windows))]
        let dir = false;
        link(&fs::read_link(src)?, dst, dir)?;
        return Ok(None);
    }
    if !(meta.is_dir() || meta.is_file()) {
        return Err(io::Error::new(
            ErrorKind::Unsupported,
            "special file in clone source",
        ));
    }
    if meta.is_dir() {
        return copy_directory(src, dst, &meta, plan);
    }
    copy_regular(src, dst, &meta, plan).map(Some)
}

// Once clonefile reports an unsupported volume, copy descendants without
// repeating the failing system call. Linux still tries FICLONE per file.
fn copy_directory(
    src: &Path,
    dst: &Path,
    meta: &Metadata,
    plan: CopyPlan,
) -> io::Result<Option<Backend>> {
    fs::create_dir(dst)?;
    let mut backend = None;
    for item in fs::read_dir(src)? {
        let item = item?;
        let path = item.path();
        let child = clone_entry(
            &path,
            &dst.join(item.file_name()),
            fs::symlink_metadata(&path)?,
            plan,
        )?;
        backend = combine(backend, child);
    }
    // Populate children first, then restore directory times and permissions.
    #[cfg(unix)]
    File::open(dst)?.set_modified(meta.modified()?)?;
    fs::set_permissions(dst, meta.permissions())?;
    Ok(backend)
}

fn copy_regular(src: &Path, dst: &Path, meta: &Metadata, _plan: CopyPlan) -> io::Result<Backend> {
    let mut input = File::open(src)?;
    let mut output = File::create_new(dst)?;
    #[cfg(windows)]
    let copied = windows::copy_file(&mut input, &mut output, parent_dir(dst), _plan.cluster);
    #[cfg(not(windows))]
    let copied = copy_file(&mut input, &mut output);
    let result = copied.and_then(|backend| {
        output.set_modified(meta.modified()?)?;
        output.set_permissions(meta.permissions())?;
        Ok(backend)
    });
    if result.is_err() {
        drop(output);
        let _ = fs::remove_file(dst);
    }
    result
}

fn parent_dir(path: &Path) -> &Path {
    path.parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."))
}

#[cfg(unix)]
fn check_copy_space(destination: &File, needed: u64) -> io::Result<()> {
    use std::os::fd::AsRawFd;
    let mut stats = std::mem::MaybeUninit::<libc::statvfs>::uninit();
    // SAFETY: the descriptor remains open and fstatvfs initializes stats on success.
    let stats = unsafe {
        if libc::fstatvfs(destination.as_raw_fd(), stats.as_mut_ptr()) != 0 {
            return Err(io::Error::last_os_error());
        }
        stats.assume_init()
    };
    let available = (stats.f_bavail as u64).saturating_mul(stats.f_frsize as u64);
    ensure_space(needed, available)
}

fn ensure_space(needed: u64, available: u64) -> io::Result<()> {
    if needed > available {
        return Err(io::Error::new(
            ErrorKind::StorageFull,
            format!(
                "worktree copy needs {needed} bytes, only {available} available; use --no-artifacts"
            ),
        ));
    }
    Ok(())
}

#[cfg(not(windows))]
fn copy_file(input: &mut File, output: &mut File) -> io::Result<Backend> {
    #[cfg(target_os = "linux")]
    {
        use std::os::fd::AsRawFd;
        // SAFETY: FICLONE takes an integer source fd. Both files remain open.
        if unsafe { ioctl(output.as_raw_fd(), 0x40049409, input.as_raw_fd()) } == 0 {
            return Ok(Backend::LinuxReflink);
        }
    }
    #[cfg(unix)]
    check_copy_space(output, input.metadata()?.len())?;
    io::copy(input, output)?;
    Ok(Backend::FallbackCopy)
}

impl WorktreeDiskUsage {
    pub(crate) fn include(&mut self, child: Self) {
        self.logical_bytes = self.logical_bytes.saturating_add(child.logical_bytes);
        self.physical_bytes = self.physical_bytes.saturating_add(child.physical_bytes);
        // Sparse savings are computed on totals, never summed across children.
        self.estimated_saved_bytes = self.logical_bytes.saturating_sub(self.physical_bytes);
    }
}

#[cfg(test)]
thread_local! {
    pub(crate) static MEASURED_DIRS: std::cell::RefCell<Vec<std::path::PathBuf>> = const {
        std::cell::RefCell::new(Vec::new())
    };
}

/// Measure the tree without descending through links or reading their targets.
pub fn disk_usage(path: &Path) -> io::Result<WorktreeDiskUsage> {
    let meta = fs::symlink_metadata(path)?;
    let mut sum = WorktreeDiskUsage::default();
    if meta.is_dir() && !is_link_or_junction(&meta) {
        #[cfg(test)]
        MEASURED_DIRS.with_borrow_mut(|dirs| dirs.push(path.to_owned()));
        for item in fs::read_dir(path)? {
            sum.include(disk_usage(&item?.path())?);
        }
    } else {
        sum.logical_bytes = meta.len();
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            sum.physical_bytes = meta.blocks().saturating_mul(512);
        }
        #[cfg(not(unix))]
        {
            sum.physical_bytes = meta.len();
        }
        sum.estimated_saved_bytes = sum.logical_bytes.saturating_sub(sum.physical_bytes);
    }
    Ok(sum)
}

#[cfg(all(test, target_os = "macos"))]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;
    use std::time::{Duration, UNIX_EPOCH};

    // Exercise the byte-copy path directly even on an APFS test volume.
    #[test]
    fn fallback_preserves_data_permissions_and_modified_time() {
        let temp = tempfile::tempdir().unwrap();
        let src = temp.path().join("source");
        let dst = temp.path().join("copy");
        fs::write(&src, "payload").unwrap();
        fs::set_permissions(&src, fs::Permissions::from_mode(0o750)).unwrap();
        File::open(&src)
            .unwrap()
            .set_modified(UNIX_EPOCH + Duration::from_secs(1_600_000_000))
            .unwrap();
        let meta = src.metadata().unwrap();
        assert_eq!(
            copy_regular(&src, &dst, &meta, CopyPlan::default()).unwrap(),
            Backend::FallbackCopy
        );
        assert_eq!(fs::read(&dst).unwrap(), b"payload");
        let copied = dst.metadata().unwrap();
        assert_eq!(copied.permissions(), meta.permissions());
        assert_eq!(copied.modified().unwrap(), meta.modified().unwrap());
        assert!(copy_regular(&src, &dst, &meta, CopyPlan::default()).is_err());
    }

    #[test]
    fn only_unsupported_clonefile_errors_fall_back() {
        for errno in [18, 45, 102, 22, 78] {
            assert!(should_fallback_clonefile(Some(errno)), "{errno}");
        }
        for errno in [13, 2, 28, 17] {
            assert!(!should_fallback_clonefile(Some(errno)), "{errno}");
        }
        assert!(!should_fallback_clonefile(None));
        let temp = tempfile::tempdir().unwrap();
        let file = temp.path().join("file");
        fs::write(&file, "original").unwrap();
        let existing = temp.path().join("existing");
        fs::write(&existing, "keep").unwrap();
        assert_eq!(
            apfs_clone(&file, &existing).unwrap_err().kind(),
            ErrorKind::AlreadyExists
        );
        assert_eq!(
            apfs_clone(&temp.path().join("missing"), &temp.path().join("out"))
                .unwrap_err()
                .kind(),
            ErrorKind::NotFound
        );
    }

    #[test]
    fn partial_directory_is_cleared_before_fallback_without_following_links() {
        let temp = tempfile::tempdir().unwrap();
        let src = temp.path().join("source");
        let dst = temp.path().join("partial");
        fs::create_dir(&src).unwrap();
        fs::write(src.join("data"), "complete").unwrap();
        fs::create_dir_all(dst.join("stale")).unwrap();
        link(&src, &dst.join("stale/source"), true).unwrap();
        clear_partial_directory(&dst).unwrap();
        copy_directory(&src, &dst, &src.metadata().unwrap(), CopyPlan::default()).unwrap();
        assert_eq!(fs::read(dst.join("data")).unwrap(), b"complete");
        assert!(!dst.join("stale").exists());
    }

    #[test]
    fn byte_copy_tree_preserves_links_and_nested_metadata() {
        use std::os::unix::fs::symlink;
        let temp = tempfile::tempdir().unwrap();
        let src = temp.path().join("src");
        let dst = temp.path().join("dst");
        fs::create_dir_all(src.join("sub")).unwrap();
        fs::write(src.join("sub/file"), "value").unwrap();
        symlink("..", src.join("sub/loop")).unwrap();
        symlink("../missing", src.join("dangling")).unwrap();
        for rel in ["sub/file", "sub", ""] {
            let path = src.join(rel);
            fs::set_permissions(&path, fs::Permissions::from_mode(0o750)).unwrap();
            File::open(path)
                .unwrap()
                .set_modified(UNIX_EPOCH + Duration::from_secs(1_600_000_000))
                .unwrap();
        }
        assert_eq!(
            copy_directory(&src, &dst, &src.metadata().unwrap(), CopyPlan::default()).unwrap(),
            Some(Backend::FallbackCopy)
        );
        assert_eq!(fs::read(dst.join("sub/file")).unwrap(), b"value");
        assert_eq!(
            fs::read_link(dst.join("sub/loop")).unwrap(),
            Path::new("..")
        );
        assert_eq!(
            fs::read_link(dst.join("dangling")).unwrap(),
            Path::new("../missing")
        );
        for rel in ["sub/file", "sub", ""] {
            let orig = src.join(rel).metadata().unwrap();
            let copy = dst.join(rel).metadata().unwrap();
            assert_eq!(orig.modified().unwrap(), copy.modified().unwrap());
            assert_eq!(orig.permissions(), copy.permissions());
        }
    }
}

#[cfg(all(test, unix))]
#[test]
fn oversized_byte_copy_is_rejected_before_writing() {
    let file = tempfile::tempfile().unwrap();
    let err = check_copy_space(&file, u64::MAX).unwrap_err();
    assert_eq!(err.kind(), io::ErrorKind::StorageFull);
    assert_eq!(file.metadata().unwrap().len(), 0);
}

#[cfg(test)]
mod copy_space_tests {
    use super::*;

    #[test]
    fn preflight_uses_available_quota_without_truncating_large_values() {
        let available = (1u64 << 34) + 7;
        ensure_space(0, 0).unwrap();
        ensure_space(available, available).unwrap();
        let err = ensure_space(available + 1, available).unwrap_err();
        assert_eq!(err.kind(), ErrorKind::StorageFull);
        assert!(err.to_string().contains("--no-artifacts"));
    }
}
