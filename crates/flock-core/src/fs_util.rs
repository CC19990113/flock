use crate::{FlockError, Result};
use std::fs;
use std::io::Write;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};

static TMP_COUNTER: AtomicU64 = AtomicU64::new(1);

/// Atomically writes `bytes` to `dest` via a sibling temporary file, `sync_all()`, and rename.
///
/// - When `secret_0600` is `true` on Unix, the temporary file is created and locked to `0o600`
///   before renaming into place so secret material is never world-readable.
/// - Otherwise, if `preserve_mode_from` (or an existing `dest`) has readable permissions, those
///   permissions are preserved on the replacement file.
pub fn atomic_write_bytes(
    dest: &Path,
    bytes: &[u8],
    preserve_mode_from: Option<&Path>,
    secret_0600: bool,
) -> Result<()> {
    let parent = dest.parent().ok_or_else(|| {
        FlockError::InvalidRequest(format!("destination has no parent: {}", dest.display()))
    })?;
    fs::create_dir_all(parent)?;

    let existing_perms = if secret_0600 {
        None
    } else {
        preserve_mode_from
            .and_then(|p| fs::metadata(p).ok())
            .or_else(|| fs::metadata(dest).ok())
            .map(|m| m.permissions())
    };

    let file_name = dest
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("tmp");
    let pid = std::process::id();
    let seq = TMP_COUNTER.fetch_add(1, Ordering::Relaxed);
    let tmp_path = parent.join(format!(
        ".{file_name}.flock-tmp-{pid}-{}-{seq}",
        crate::paths::now_unix_secs()
    ));

    let write_res = (|| -> Result<()> {
        #[cfg(unix)]
        let mut file = {
            use std::os::unix::fs::OpenOptionsExt;
            let mut opts = fs::OpenOptions::new();
            opts.create_new(true).write(true);
            if secret_0600 {
                opts.mode(0o600);
            }
            opts.open(&tmp_path)?
        };
        #[cfg(not(unix))]
        let mut file = {
            let _ = secret_0600;
            fs::OpenOptions::new()
                .create_new(true)
                .write(true)
                .open(&tmp_path)?
        };

        file.write_all(bytes)?;
        file.sync_all()?;
        Ok(())
    })();

    if let Err(err) = write_res {
        let _ = fs::remove_file(&tmp_path);
        return Err(err);
    }

    #[cfg(unix)]
    if secret_0600 {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(&tmp_path, fs::Permissions::from_mode(0o600));
    }

    if let Some(perms) = existing_perms {
        let _ = fs::set_permissions(&tmp_path, perms);
    }

    if let Err(err) = fs::rename(&tmp_path, dest) {
        #[cfg(windows)]
        if is_windows_file_lock_error(&err) {
            let mut last_err = err;
            let mut renamed = false;
            for delay_ms in [25u64, 75, 150] {
                std::thread::sleep(std::time::Duration::from_millis(delay_ms));
                match fs::rename(&tmp_path, dest) {
                    Ok(()) => {
                        renamed = true;
                        break;
                    }
                    Err(retry_err) => {
                        last_err = retry_err;
                    }
                }
            }
            if renamed {
                return Ok(());
            }
            let _ = fs::remove_file(&tmp_path);
            if is_windows_file_lock_error(&last_err) {
                if !secret_0600 && dest.is_file() && fs::read(dest).ok().as_deref() == Some(bytes) {
                    return Ok(());
                }
                let mut file = fs::OpenOptions::new()
                    .create(true)
                    .write(true)
                    .truncate(true)
                    .open(dest)?;
                file.write_all(bytes)?;
                file.sync_all()?;
                return Ok(());
            }
            return Err(last_err.into());
        }
        let _ = fs::remove_file(&tmp_path);
        return Err(err.into());
    }

    Ok(())
}

/// Returns `true` on Windows when `err` represents an access-denied or file-in-use lock
/// (`PermissionDenied`, `ERROR_ACCESS_DENIED` 5, `ERROR_SHARING_VIOLATION` 32, or
/// `ERROR_LOCK_VIOLATION` 33). Always returns `false` on non-Windows platforms.
pub fn is_windows_file_lock_error(err: &std::io::Error) -> bool {
    #[cfg(windows)]
    {
        err.kind() == std::io::ErrorKind::PermissionDenied
            || matches!(err.raw_os_error(), Some(5 | 32 | 33))
    }
    #[cfg(not(windows))]
    {
        let _ = err;
        false
    }
}

/// Returns `true` if `meta` is a symbolic link or a Windows NTFS reparse point / directory junction.
pub fn is_link_or_junction(meta: &fs::Metadata) -> bool {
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

/// Convenience helper returning `true` if `path` exists as a symlink or Windows junction.
pub fn is_link_path(path: &Path) -> bool {
    fs::symlink_metadata(path)
        .ok()
        .is_some_and(|meta| is_link_or_junction(&meta))
}

/// Creates a directory symlink at `link` pointing to `target`.
///
/// - On Unix: uses `std::os::unix::fs::symlink`.
/// - On Windows: tries `std::os::windows::fs::symlink_dir` first, then falls back to
///   `cmd /C mklink /J <link> <target>` (directory junction, no elevation required).
pub fn create_dir_link(target: &Path, link: &Path) -> Result<()> {
    if let Some(parent) = link.parent() {
        fs::create_dir_all(parent)?;
    }
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(target, link)?;
        Ok(())
    }
    #[cfg(windows)]
    {
        if std::os::windows::fs::symlink_dir(target, link).is_ok() {
            return Ok(());
        }
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        let output = std::process::Command::new("cmd")
            .args(["/C", "mklink", "/J"])
            .arg(link)
            .arg(target)
            .creation_flags(CREATE_NO_WINDOW)
            .output()?;
        if output.status.success() {
            Ok(())
        } else {
            let stdout = String::from_utf8_lossy(&output.stdout);
            let stderr = String::from_utf8_lossy(&output.stderr);
            Err(FlockError::Internal(format!(
                "failed to create Windows directory junction {} -> {}: {} {}",
                link.display(),
                target.display(),
                stdout.trim(),
                stderr.trim()
            )))
        }
    }
    #[cfg(not(any(unix, windows)))]
    {
        let _ = (target, link);
        Err(FlockError::Internal(
            "directory links are not supported on this platform".to_string(),
        ))
    }
}

/// Removes a symbolic link or Windows directory junction without recursing into its target.
pub fn remove_dir_link(link: &Path) -> std::io::Result<()> {
    #[cfg(windows)]
    {
        fs::remove_dir(link).or_else(|_| fs::remove_file(link))
    }
    #[cfg(not(windows))]
    {
        fs::remove_file(link)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn atomic_write_creates_parents_overwrites_and_sets_0600_for_secrets() {
        let tmp = TempDir::new().unwrap();
        let target = tmp.path().join("nested").join("secret.json");

        atomic_write_bytes(&target, br#"{"token":"abc"}"#, None, true).unwrap();
        assert_eq!(fs::read(&target).unwrap(), br#"{"token":"abc"}"#);

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(&target).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600);
        }

        // Overwrite preserves content atomically and leaves no stray temp files
        atomic_write_bytes(&target, br#"{"token":"xyz"}"#, None, false).unwrap();
        assert_eq!(fs::read(&target).unwrap(), br#"{"token":"xyz"}"#);

        let entries: Vec<_> = fs::read_dir(target.parent().unwrap())
            .unwrap()
            .flatten()
            .collect();
        assert_eq!(entries.len(), 1);
    }

    #[test]
    fn dir_link_create_detect_and_remove_without_touching_target() {
        let tmp = TempDir::new().unwrap();
        let target_dir = tmp.path().join("real-target");
        fs::create_dir_all(&target_dir).unwrap();
        fs::write(target_dir.join("marker.txt"), b"keep").unwrap();

        let link_path = tmp.path().join("links").join("my-link");
        create_dir_link(&target_dir, &link_path).unwrap();

        let meta = fs::symlink_metadata(&link_path).unwrap();
        assert!(is_link_or_junction(&meta));
        assert!(is_link_path(&link_path));
        assert!(link_path.join("marker.txt").is_file());

        remove_dir_link(&link_path).unwrap();
        assert!(!is_link_path(&link_path));
        assert!(target_dir.join("marker.txt").is_file());
    }
}
