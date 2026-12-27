//! Copy a stable database/WAL pair before giving SQLite a filename.

use super::{normalize_epoch_ms, parse_epoch_str, real_epoch_ms};
use rusqlite::{Connection, ErrorCode, OpenFlags, ffi};
use std::ffi::c_void;
use std::fs::{self, File};
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, SystemTime};
use tempfile::TempDir;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ZCodeDbError {
    Missing,
    Io(String),
    Busy(String),
    Corrupt(String),
    Schema(String),
    Query(String),
}

impl std::fmt::Display for ZCodeDbError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Missing => f.write_str("ZCode database missing"),
            Self::Io(e) => write!(f, "ZCode database I/O: {e}"),
            Self::Busy(e) => write!(f, "ZCode database busy/locked: {e}"),
            Self::Corrupt(e) => write!(f, "ZCode database corrupt: {e}"),
            Self::Schema(e) => write!(f, "ZCode database schema: {e}"),
            Self::Query(e) => write!(f, "ZCode database query: {e}"),
        }
    }
}

impl std::error::Error for ZCodeDbError {}

impl From<io::Error> for ZCodeDbError {
    fn from(e: io::Error) -> Self {
        #[cfg(windows)]
        if matches!(e.raw_os_error(), Some(32 | 33)) {
            return Self::Busy(e.to_string());
        }
        Self::Io(e.to_string())
    }
}

impl From<rusqlite::Error> for ZCodeDbError {
    fn from(e: rusqlite::Error) -> Self {
        match e.sqlite_error_code() {
            Some(ErrorCode::DatabaseBusy | ErrorCode::DatabaseLocked) => Self::Busy(e.to_string()),
            Some(ErrorCode::DatabaseCorrupt | ErrorCode::NotADatabase) => {
                Self::Corrupt(e.to_string())
            }
            Some(ErrorCode::SchemaChanged) => Self::Schema(e.to_string()),
            Some(
                ErrorCode::CannotOpen
                | ErrorCode::SystemIoFailure
                | ErrorCode::PermissionDenied
                | ErrorCode::ReadOnly
                | ErrorCode::DiskFull,
            ) => Self::Io(e.to_string()),
            _ => Self::Query(e.to_string()),
        }
    }
}

pub(super) fn retry_busy<T>(
    mut read: impl FnMut() -> Result<T, ZCodeDbError>,
) -> Result<T, ZCodeDbError> {
    for delay in [20, 60] {
        match read() {
            Err(ZCodeDbError::Busy(_)) => std::thread::sleep(Duration::from_millis(delay)),
            result => return result,
        }
    }
    read()
}

pub(crate) fn wal_path(db: &Path) -> PathBuf {
    let mut path = db.as_os_str().to_owned();
    path.push("-wal");
    path.into()
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct Stamp {
    len: u64,
    modified: SystemTime,
}

fn stamp(path: &Path) -> Result<Option<Stamp>, ZCodeDbError> {
    match fs::metadata(path) {
        Ok(m) if m.is_file() => Ok(Some(Stamp {
            len: m.len(),
            modified: m.modified()?,
        })),
        Ok(_) => Err(ZCodeDbError::Io("expected a regular file".into())),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e.into()),
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct SourceFiles {
    db: Stamp,
    wal: Option<Stamp>,
}

impl SourceFiles {
    fn read(db: &Path) -> Result<Self, ZCodeDbError> {
        Ok(Self {
            db: stamp(db)?.ok_or(ZCodeDbError::Missing)?,
            wal: stamp(&wal_path(db))?,
        })
    }

    fn verify(self, db: &Path) -> Result<(), ZCodeDbError> {
        match Self::read(db) {
            Ok(after) if after == self => Ok(()),
            Ok(_) | Err(ZCodeDbError::Missing) => Err(changed()),
            Err(e) => Err(e),
        }
    }

    pub(super) fn watermark(self) -> (i64, i64) {
        let size = self.db.len.saturating_add(self.wal.map_or(0, |w| w.len));
        let time = self
            .wal
            .map_or(self.db.modified, |w| w.modified.max(self.db.modified));
        let ms = time
            .duration_since(SystemTime::UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis();
        (
            size.min(i64::MAX as u64) as i64,
            ms.min(i64::MAX as u128) as i64,
        )
    }
}

fn changed() -> ZCodeDbError {
    ZCodeDbError::Busy("database or WAL changed during copy".into())
}

fn copy_file(source: &Path, dest: &Path, len: u64) -> Result<(), ZCodeDbError> {
    let input = File::open(source).map_err(|e| {
        if e.kind() == io::ErrorKind::NotFound {
            changed()
        } else {
            e.into()
        }
    })?;
    // Bound the copy even if a writer is continuously appending to the WAL.
    let mut output = File::create_new(dest)?;
    if io::copy(&mut input.take(len), &mut output)? != len {
        return Err(changed());
    }
    Ok(())
}

pub(super) fn open_copy(db: &Path) -> Result<(Connection, SourceFiles), ZCodeDbError> {
    let before = SourceFiles::read(db)?;
    let mut temp = tempfile::Builder::new();
    temp.prefix("flock-zcode-");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        temp.permissions(fs::Permissions::from_mode(0o700));
    }
    let dir = Arc::new(temp.tempdir_in(std::env::temp_dir())?);
    let copy = dir.path().join("db.sqlite");
    copy_file(db, &copy, before.db.len)?;
    if let Some(wal) = before.wal {
        copy_file(&wal_path(db), &wal_path(&copy), wal.len)?;
    }
    before.verify(db)?;

    let conn = Connection::open_with_flags(
        copy,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )?;
    conn.busy_timeout(Duration::from_millis(3000))?;
    conn.pragma_update(None, "query_only", true)?;
    register_epoch_function(&conn, dir.clone())?;
    conn.query_row("PRAGMA schema_version", [], |_| Ok(()))?;
    Ok((conn, before))
}

// The public opener returns a bare Connection, so a wrapper cannot own the TempDir.
// Give the connection-local timestamp function a directory guard. Bundled SQLite
// destroys functions after closing its files, including on Windows. rusqlite's
// optional functions feature isn't enabled in this workspace.
fn register_epoch_function(conn: &Connection, dir: Arc<TempDir>) -> Result<(), ZCodeDbError> {
    unsafe extern "C" fn release(ptr: *mut c_void) {
        // SAFETY: SQLite calls xDestroy exactly once for the Arc transferred below.
        unsafe { drop(Arc::from_raw(ptr.cast::<TempDir>())) };
    }

    unsafe extern "C" fn epoch(
        ctx: *mut ffi::sqlite3_context,
        _: i32,
        args: *mut *mut ffi::sqlite3_value,
    ) {
        // SAFETY: the registration requires exactly one argument. SQLite owns the
        // argument and its UTF-8 buffer for the duration of this callback.
        unsafe {
            let arg = *args;
            let ms = match ffi::sqlite3_value_type(arg) {
                ffi::SQLITE_INTEGER => normalize_epoch_ms(ffi::sqlite3_value_int64(arg)),
                ffi::SQLITE_FLOAT => real_epoch_ms(ffi::sqlite3_value_double(arg)),
                ffi::SQLITE_TEXT => {
                    let text = ffi::sqlite3_value_text(arg);
                    if text.is_null() {
                        return ffi::sqlite3_result_error_nomem(ctx);
                    }
                    let bytes =
                        std::slice::from_raw_parts(text, ffi::sqlite3_value_bytes(arg) as usize);
                    std::str::from_utf8(bytes)
                        .ok()
                        .and_then(parse_epoch_str)
                        .unwrap_or_default()
                }
                _ => 0,
            };
            ffi::sqlite3_result_int64(ctx, ms);
        }
    }

    // SAFETY: conn is live and unshared. SQLite takes ownership of one Arc,
    // including on registration failure. The caller still holds its own guard.
    let rc = unsafe {
        ffi::sqlite3_create_function_v2(
            conn.handle(),
            c"zcode_epoch_ms".as_ptr(),
            1,
            ffi::SQLITE_UTF8 | ffi::SQLITE_DETERMINISTIC | ffi::SQLITE_DIRECTONLY,
            Arc::into_raw(dir).cast_mut().cast(),
            Some(epoch),
            None,
            None,
            Some(release),
        )
    };
    if rc != ffi::SQLITE_OK {
        return Err(rusqlite::Error::SqliteFailure(ffi::Error::new(rc), None).into());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unstable_pair_is_rejected_on_change_of_presence_length_or_mtime() {
        let tmp = TempDir::new().unwrap();
        let db = tmp.path().join("db.sqlite");
        let wal = wal_path(&db);
        fs::write(&db, b"db").unwrap();
        let db_only = SourceFiles::read(&db).unwrap();
        db_only.verify(&db).unwrap();
        fs::write(&wal, b"wal").unwrap();
        assert!(matches!(db_only.verify(&db), Err(ZCodeDbError::Busy(_))));
        let pair = SourceFiles::read(&db).unwrap();
        File::options()
            .write(true)
            .open(&wal)
            .unwrap()
            .set_modified(SystemTime::UNIX_EPOCH + Duration::from_secs(1000))
            .unwrap();
        assert!(matches!(pair.verify(&db), Err(ZCodeDbError::Busy(_))));
        let older_wal = SourceFiles::read(&db).unwrap();
        let (size, mtime) = older_wal.watermark();
        assert_eq!(size, 5);
        assert_eq!(mtime, db_only.watermark().1);
        fs::remove_file(&wal).unwrap();
        assert!(matches!(older_wal.verify(&db), Err(ZCodeDbError::Busy(_))));
        fs::write(&db, b"changed length").unwrap();
        assert!(matches!(db_only.verify(&db), Err(ZCodeDbError::Busy(_))));
    }

    #[test]
    fn sqlite_busy_and_locked_retry_but_other_errors_stop_immediately() {
        let mut calls = 0;
        let result = retry_busy(|| {
            calls += 1;
            let code = match calls {
                1 => ffi::SQLITE_BUSY,
                2 => ffi::SQLITE_LOCKED,
                _ => return Ok(42),
            };
            Err(rusqlite::Error::SqliteFailure(ffi::Error::new(code), None).into())
        });
        assert_eq!(result, Ok(42));
        assert_eq!(calls, 3);
        calls = 0;
        let result: Result<(), _> = retry_busy(|| {
            calls += 1;
            Err(changed())
        });
        assert!(matches!(result, Err(ZCodeDbError::Busy(_))));
        assert_eq!(calls, 3);
        calls = 0;
        let result: Result<(), _> = retry_busy(|| {
            calls += 1;
            Err(ZCodeDbError::Missing)
        });
        assert_eq!(result, Err(ZCodeDbError::Missing));
        assert_eq!(calls, 1);
    }
}
