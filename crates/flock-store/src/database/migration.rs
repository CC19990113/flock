use super::{existing, save};
use flock_core::{
    DatabaseLocation, FlockError, Result, is_link_or_junction, validate_database_path,
};
use rusqlite::{
    Connection, OpenFlags, TransactionBehavior,
    backup::{Backup, StepResult},
};
use std::path::Path;

#[cfg(unix)]
fn available_space(dir: &Path) -> std::io::Result<u64> {
    use std::os::unix::ffi::OsStrExt;
    let name = std::ffi::CString::new(dir.as_os_str().as_bytes())?;
    let mut stats = std::mem::MaybeUninit::<libc::statvfs>::uninit();
    // SAFETY: name is NUL terminated and statvfs fills stats on success.
    let stats = unsafe {
        if libc::statvfs(name.as_ptr(), stats.as_mut_ptr()) != 0 {
            return Err(std::io::Error::last_os_error());
        }
        stats.assume_init()
    };
    #[allow(clippy::unnecessary_cast)]
    Ok((stats.f_bavail as u64).saturating_mul(stats.f_frsize as u64))
}

#[cfg(windows)]
fn available_space(dir: &Path) -> std::io::Result<u64> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;
    let name: Vec<u16> = dir.as_os_str().encode_wide().chain([0]).collect();
    let mut bytes = 0;
    // SAFETY: name is NUL terminated, bytes is writable, other outputs are optional.
    if unsafe {
        GetDiskFreeSpaceExW(
            name.as_ptr(),
            &mut bytes,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
        )
    } == 0
    {
        return Err(std::io::Error::last_os_error());
    }
    Ok(bytes)
}

fn sqlite(e: rusqlite::Error) -> FlockError {
    FlockError::Storage(e.to_string())
}

fn unused_target(path: &Path) -> Result<()> {
    for suffix in ["", "-wal", "-shm", "-journal"] {
        let candidate = path.with_file_name(format!("flock.db{suffix}"));
        match candidate.symlink_metadata() {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(e.into()),
            Ok(_) => {
                return Err(FlockError::InvalidRequest(format!(
                    "{} already exists. Keep the backup safe and choose an empty directory.",
                    candidate.display()
                )));
            }
        }
    }
    Ok(())
}

pub(super) fn preflight(source: &Connection, target: &Path) -> Result<tempfile::NamedTempFile> {
    validate_database_path(target)?;
    let dir = target.parent().unwrap();
    let meta = dir.symlink_metadata()?;
    if !meta.is_dir() || is_link_or_junction(&meta) || meta.permissions().readonly() {
        return Err(FlockError::InvalidRequest(format!(
            "Choose a writable local directory: {}",
            dir.display()
        )));
    }
    unused_target(target)?;
    let bytes: u64 = source
        .query_row(
            "SELECT page_count * page_size FROM pragma_page_count(), pragma_page_size()",
            [],
            |r| r.get(0),
        )
        .map_err(sqlite)?;
    let free = available_space(dir)?;
    if free < bytes {
        return Err(FlockError::Storage(format!(
            "Insufficient space in {} ({free} bytes available, {bytes} required)",
            dir.display()
        )));
    }
    Ok(tempfile::Builder::new()
        .prefix(".flock-move-")
        .tempfile_in(dir)?)
}

fn copy_snapshot(source: &Connection, temp: &Path) -> Result<()> {
    let mut dest =
        Connection::open_with_flags(temp, OpenFlags::SQLITE_OPEN_READ_WRITE).map_err(sqlite)?;
    {
        let backup = Backup::new(source, &mut dest).map_err(sqlite)?;
        if !matches!(backup.step(-1).map_err(sqlite)?, StepResult::Done) {
            return Err(FlockError::Storage(
                "Database busy. Stop other writers and retry.".into(),
            ));
        }
    }
    // Exercise WAL on the destination volume before publishing the route.
    // Close the temporary database in rollback mode so it has no sidecars.
    let mode: String = dest
        .query_row("PRAGMA journal_mode=WAL", [], |row| row.get(0))
        .map_err(sqlite)?;
    if mode != "wal" {
        return Err(FlockError::Storage(
            "Destination does not support WAL".into(),
        ));
    }
    dest.execute_batch("BEGIN IMMEDIATE; ROLLBACK; PRAGMA journal_mode=DELETE;")
        .map_err(sqlite)?;
    let ok: String = dest
        .query_row("PRAGMA integrity_check", [], |row| row.get(0))
        .map_err(sqlite)?;
    if ok != "ok" {
        return Err(FlockError::Storage(format!(
            "Database integrity check failed: {ok}"
        )));
    }
    for query in [
        "PRAGMA page_count",
        "SELECT count(*) FROM rooms",
        "SELECT count(*) FROM messages",
    ] {
        let count = |db: &Connection| {
            db.query_row(query, [], |r| r.get::<_, i64>(0))
                .map_err(sqlite)
        };
        if count(source)? != count(&dest)? {
            return Err(FlockError::Storage(
                "Database copy did not match the source".into(),
            ));
        }
    }
    dest.close().map_err(|(_, e)| sqlite(e))?;
    Ok(())
}

pub(super) fn apply(home: &Path, state: &mut DatabaseLocation) -> Result<()> {
    let target = state.pending_path.as_ref().unwrap();
    // The store lease fences other Flock processes. Reserve the SQLite writer
    // slot too, holding it through publication. The backup needs its own reader.
    let mut writer = existing(&state.path)?;
    writer
        .busy_timeout(std::time::Duration::ZERO)
        .map_err(sqlite)?;
    let _reserved = writer
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(sqlite)?;
    let reader = Connection::open_with_flags(&state.path, OpenFlags::SQLITE_OPEN_READ_ONLY)
        .map_err(sqlite)?;
    let temp = preflight(&reader, target)?;
    copy_snapshot(&reader, temp.path())?;
    temp.as_file().sync_all()?;
    unused_target(target)?;
    temp.persist_noclobber(target).map_err(|e| e.error)?;
    #[cfg(unix)]
    std::fs::File::open(target.parent().unwrap())?.sync_all()?;
    // A crash before this atomic write leaves the original authoritative.
    // A subsequent attempt refuses to replace an already-published file.
    let mut updated = state.clone();
    updated.path = updated.pending_path.take().unwrap();
    save(home, &updated)?;
    *state = updated;
    Ok(())
}
