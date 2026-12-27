//! Read an offline WAL database without creating sidecars beside the source.
//! This module is also compiled by the Codex and Grok adapters.
use rusqlite::{Connection, OpenFlags, ffi};
use std::fs::{self, File};
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::SystemTime;

// A redirected Windows TEMP may grant all local users access to descendants.
// Create the directory with a protected DACL, without a permissive interval
// between creation and tightening permissions. Files inherit the owner-only ACE.
#[cfg(windows)]
fn create_private_dir(path: &Path) -> io::Result<()> {
    use std::ffi::{c_char, c_void};
    use std::os::windows::ffi::OsStrExt;
    use std::ptr;

    #[repr(C)]
    struct SecurityAttributes {
        length: u32,
        descriptor: *mut c_void,
        inherit_handle: i32,
    }

    #[link(name = "advapi32")]
    unsafe extern "system" {
        fn ConvertStringSecurityDescriptorToSecurityDescriptorA(
            sddl: *const c_char,
            revision: u32,
            descriptor: *mut *mut c_void,
            size: *mut u32,
        ) -> i32;
    }

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn CreateDirectoryW(name: *const u16, attributes: *const SecurityAttributes) -> i32;
        fn LocalFree(memory: *mut c_void) -> *mut c_void;
    }

    let name: Vec<_> = path.as_os_str().encode_wide().chain([0]).collect();
    let mut attributes = SecurityAttributes {
        length: size_of::<SecurityAttributes>() as u32,
        descriptor: ptr::null_mut(),
        inherit_handle: 0,
    };
    // SAFETY: both strings are NUL-terminated and the attributes live through
    // CreateDirectoryW. Free the descriptor exactly once after a successful
    // conversion, including when the directory name already exists.
    unsafe {
        if ConvertStringSecurityDescriptorToSecurityDescriptorA(
            c"D:P(A;OICI;FA;;;OW)".as_ptr(),
            1,
            &mut attributes.descriptor,
            ptr::null_mut(),
        ) == 0
        {
            return Err(io::Error::last_os_error());
        }
        let ok = CreateDirectoryW(name.as_ptr(), &attributes);
        let error = (ok == 0).then(io::Error::last_os_error);
        LocalFree(attributes.descriptor);
        error.map_or(Ok(()), Err)
    }
}

struct SnapshotDir(PathBuf);

impl SnapshotDir {
    fn new() -> io::Result<Self> {
        let path = std::env::temp_dir().join(format!("flock-scan-{}", uuid::Uuid::new_v4()));
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            fs::DirBuilder::new().mode(0o700).create(&path)?;
        }
        #[cfg(windows)]
        create_private_dir(&path)?;
        #[cfg(not(any(unix, windows)))]
        fs::create_dir(&path)?;
        Ok(Self(path))
    }

    // The public openers return a bare Connection. Tie cleanup to that
    // connection so its files remain available until SQLite closes them.
    fn retain(self: &Arc<Self>, conn: &Connection) -> bool {
        unsafe extern "C" fn release(ptr: *mut std::ffi::c_void) {
            // SAFETY: the only pointer registered below comes from Arc::into_raw.
            unsafe { drop(Arc::from_raw(ptr.cast::<SnapshotDir>())) };
        }
        // As in ZCode, use a function destructor. Client data is released
        // before SQLite closes its Windows file handles, too early for cleanup.
        unsafe extern "C" fn is_snapshot(
            context: *mut ffi::sqlite3_context,
            _: i32,
            _: *mut *mut ffi::sqlite3_value,
        ) {
            // SAFETY: SQLite supplies this context for the current call.
            unsafe { ffi::sqlite3_result_int(context, 1) };
        }
        // SAFETY: the connection is live and unshared. SQLite calls release
        // exactly once, including when registration fails.
        unsafe {
            ffi::sqlite3_create_function_v2(
                conn.handle(),
                c"flock_is_snapshot".as_ptr(),
                0,
                ffi::SQLITE_UTF8 | ffi::SQLITE_DIRECTONLY,
                Arc::into_raw(Arc::clone(self)).cast_mut().cast(),
                Some(is_snapshot),
                None,
                None,
                Some(release),
            ) == ffi::SQLITE_OK
        }
    }
}

impl Drop for SnapshotDir {
    fn drop(&mut self) {
        for file in ["db-shm", "db-wal", "db-journal", "db"] {
            let _ = fs::remove_file(self.0.join(file));
        }
        if let Err(e) = fs::remove_dir(&self.0) {
            tracing::warn!(kind = ?e.kind(), "SQLite snapshot cleanup failed");
        }
    }
}

type Stamp = (u64, SystemTime);

fn stamp(path: &Path) -> io::Result<Option<Stamp>> {
    match fs::metadata(path) {
        Ok(meta) if meta.is_file() => Ok(Some((meta.len(), meta.modified()?))),
        Ok(_) => Err(io::Error::other("expected a regular file")),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}

fn copy(source: &Path, dest: &Path, len: u64) -> io::Result<()> {
    let mut file = File::open(source)?.take(len);
    if io::copy(&mut file, &mut File::create_new(dest)?)? != len {
        return Err(io::ErrorKind::UnexpectedEof.into());
    }
    Ok(())
}

// Windows can defer mtime changes until the writer closes its handle. A WAL
// restart can also reuse the old length. Compare bytes with bounded scratch
// space rather than relying on metadata alone.
fn matches_copy(source: &Path, dest: &Path, mut remaining: u64) -> io::Result<bool> {
    let mut source = File::open(source)?;
    let mut dest = File::open(dest)?;
    let mut left = [0; 16384];
    let mut right = [0; 16384];
    while remaining > 0 {
        let n = remaining.min(left.len() as u64) as usize;
        source.read_exact(&mut left[..n])?;
        dest.read_exact(&mut right[..n])?;
        if left[..n] != right[..n] {
            return Ok(false);
        }
        remaining -= n as u64;
    }
    Ok(true)
}

pub(crate) fn open(path: &Path) -> Option<Connection> {
    open_with_copy(path, copy)
}

fn open_with_copy(
    path: &Path,
    mut copy_file: impl FnMut(&Path, &Path, u64) -> io::Result<()>,
) -> Option<Connection> {
    let flags = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX;
    let mut name = path.as_os_str().to_owned();
    name.push("-wal");
    let wal = PathBuf::from(name);
    for _ in 0..3 {
        let db_stamp = stamp(path).ok()??;
        let wal_stamp = stamp(&wal).ok()?;
        // Leave rollback-journal locking to SQLite. A checkpointed WAL database
        // retains WAL mode in the header even after both sidecars disappear.
        if wal_stamp.is_none() {
            let mut header = [0; 20];
            File::open(path).ok()?.read_exact(&mut header).ok()?;
            if header[18] != 2 && header[19] != 2 {
                return Connection::open_with_flags(path, flags).ok();
            }
        }

        let dir = Arc::new(SnapshotDir::new().ok()?);
        let db = dir.0.join("db");
        let copied_wal = dir.0.join("db-wal");
        let verified = (|| -> io::Result<bool> {
            copy_file(path, &db, db_stamp.0)?;
            if let Some((len, _)) = wal_stamp {
                copy_file(&wal, &copied_wal, len)?;
                if !matches_copy(&wal, &copied_wal, len)? {
                    return Ok(false);
                }
            }
            matches_copy(path, &db, db_stamp.0)
        })();
        // Check both files after the copy, including WAL creation/removal.
        // On churn discard the entire pair before starting another attempt.
        if stamp(path).ok()? != Some(db_stamp)
            || stamp(&wal).ok()? != wal_stamp
            || matches!(verified, Ok(false))
        {
            continue;
        }
        verified.ok()?;
        let conn = Connection::open_with_flags(db, flags).ok()?;
        // Keep the outer Arc until registration succeeds: on failure SQLite
        // invokes xDestroy before the caller has dropped the connection.
        if !dir.retain(&conn) {
            return None;
        }
        return Some(conn);
    }
    tracing::warn!("SQLite source changed during all snapshot attempts");
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn checkpointed_wal_opens_privately_and_releases_files_on_close() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("source.db");
        let writer = Connection::open(&path).unwrap();
        writer
            .execute_batch("PRAGMA journal_mode=WAL; CREATE TABLE sample(id);")
            .unwrap();
        drop(writer);
        let reader = open(&path).unwrap();
        let copy = PathBuf::from(reader.path().unwrap());
        assert_ne!(copy, path);
        reader
            .query_row("SELECT count(*) FROM sample", [], |_| Ok(()))
            .unwrap();
        assert!(copy.is_file());
        drop(reader);
        assert!(!copy.parent().unwrap().exists());
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1);
    }

    #[test]
    fn commit_between_copies_retries_the_pair_and_discards_the_first_directory() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("source.db");
        let writer = Connection::open(&path).unwrap();
        writer
            .execute_batch(
                "PRAGMA journal_mode=WAL; PRAGMA wal_autocheckpoint=0;
            CREATE TABLE sample(id); INSERT INTO sample VALUES(1);",
            )
            .unwrap();
        let mut attempts: Vec<PathBuf> = Vec::new();
        let reader = open_with_copy(&path, |src, dst, len| {
            copy(src, dst, len)?;
            if src == path {
                if let Some(last) = attempts.last() {
                    assert!(!last.exists());
                } else {
                    writer.execute("INSERT INTO sample VALUES(2)", []).unwrap();
                }
                attempts.push(dst.parent().unwrap().to_owned());
            }
            Ok(())
        })
        .unwrap();
        assert_eq!(attempts.len(), 2);
        assert_eq!(
            reader
                .query_row("SELECT sum(id) FROM sample", [], |r| r.get::<_, i64>(0))
                .unwrap(),
            3
        );
        drop(reader);
        assert!(attempts.iter().all(|p| !p.exists()));
    }

    #[test]
    fn same_stamp_rewrites_and_copy_errors_fail_closed_without_leaking() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("source.db");
        let wal = dir.path().join("source.db-wal");
        fs::write(&path, b"hello").unwrap();
        fs::write(&wal, b"hello").unwrap();
        for changed in [&path, &wal] {
            let mut attempts = Vec::new();
            let result = open_with_copy(&path, |src, dst, len| {
                copy(src, dst, len)?;
                if src == wal {
                    attempts.push(dst.parent().unwrap().to_owned());
                    let before = stamp(changed)?.unwrap();
                    let contents = if fs::read(changed)? == b"hello" {
                        b"world"
                    } else {
                        b"hello"
                    };
                    fs::write(changed, contents)?;
                    File::options()
                        .write(true)
                        .open(changed)?
                        .set_modified(before.1)?;
                    assert_eq!(stamp(changed)?, Some(before));
                }
                Ok(())
            });
            assert!(result.is_none());
            assert_eq!(attempts.len(), 3);
            assert!(attempts.iter().all(|p| !p.exists()));
        }
        let mut failed = None;
        assert!(
            open_with_copy(&path, |src, dst, len| {
                copy(src, dst, len)?;
                failed = Some(dst.parent().unwrap().to_owned());
                Err(io::ErrorKind::PermissionDenied.into())
            })
            .is_none()
        );
        assert!(!failed.unwrap().exists());
    }
}
