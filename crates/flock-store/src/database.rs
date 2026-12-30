//! Database routing and offline moves. The home directory always owns the
//! settings, locks, peers file, and all other non-database state.
use crate::FlockStore;
use flock_core::{
    DatabaseLocation, FlockError, Result, atomic_write_bytes, is_link_or_junction,
    validate_database_path,
};
use rusqlite::{Connection, OpenFlags};
use std::fs::{self, File};
use std::path::Path;
use std::sync::{Arc, Mutex};

mod installation;
mod migration;
use installation::select_initial;
#[cfg(test)]
mod tests;

#[derive(serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DatabaseStatus {
    #[serde(flatten)]
    pub location: DatabaseLocation,
    pub source: &'static str,
    pub unavailable: Option<String>,
    pub initialized: bool,
}

/// Read-only, including when the daemon cannot start or a disk is offline.
pub fn status(home: &Path) -> Result<DatabaseStatus> {
    let saved = DatabaseLocation::load(home)?;
    let initialized = saved.is_some();
    let location = match saved {
        Some(state) => state,
        None => initial_location(home)?,
    };
    let source = if location.path != location.default_path {
        "custom"
    } else if location.path == std::path::absolute(home)?.join("flock.db") {
        "home"
    } else {
        "install"
    };
    let unavailable = if initialized {
        existing(&location.path).err().map(|e| e.to_string())
    } else {
        None
    };
    Ok(DatabaseStatus {
        location,
        source,
        unavailable,
        initialized,
    })
}

fn initialized_location(home: &Path) -> Result<DatabaseLocation> {
    DatabaseLocation::load(home)?.ok_or_else(|| {
        FlockError::InvalidRequest(
            "Start the Flock daemon once before changing the database location.".into(),
        )
    })
}

/// Queue a move for the next cold start. None means the original default.
pub fn schedule(home: &Path, directory: Option<&Path>) -> Result<()> {
    let _guard = config_lock(home)?;
    let mut state = initialized_location(home)?;
    let target = directory.map_or_else(|| state.default_path.clone(), |d| d.join("flock.db"));
    if target == state.path {
        return Err(FlockError::InvalidRequest(
            "Already using this database directory.".into(),
        ));
    }
    migration::preflight(&existing(&state.path)?, &target)?;
    state.pending_path = Some(target);
    state.migration_error = None;
    save(home, &state)
}

pub fn cancel(home: &Path) -> Result<()> {
    let _guard = config_lock(home)?;
    let mut state = initialized_location(home)?;
    state.pending_path = None;
    state.migration_error = None;
    save(home, &state)
}

fn config_lock(home: &Path) -> Result<File> {
    fs::create_dir_all(home)?;
    let lock = File::options()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(home.join("database-config.lock"))?;
    lock.lock()?;
    Ok(lock)
}

fn save(home: &Path, state: &DatabaseLocation) -> Result<()> {
    validate_database_path(&state.path)?;
    atomic_write_bytes(
        &home.join("database.json"),
        &serde_json::to_vec_pretty(state)?,
        None,
        true,
    )
}

fn initial_location(home: &Path) -> Result<DatabaseLocation> {
    let path = std::path::absolute(home)?.join("flock.db");
    validate_database_path(&path)?;
    Ok(DatabaseLocation {
        default_path: path.clone(),
        path,
        pending_path: None,
        fallback_reason: None,
        migration_error: None,
    })
}

fn existing(path: &Path) -> Result<Connection> {
    let unavailable = |reason: String| {
        FlockError::Storage(format!(
            "Cannot open {} ({reason}). Restore the original database or reconnect its drive and retry.",
            path.display()
        ))
    };
    let meta = path
        .symlink_metadata()
        .map_err(|e| unavailable(e.to_string()))?;
    if !meta.is_file() || is_link_or_junction(&meta) || meta.len() == 0 {
        return Err(unavailable("expected a non-empty regular file".into()));
    }
    let conn = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_WRITE)
        .map_err(|e| unavailable(e.to_string()))?;
    if meta.permissions().readonly()
        || conn
            .is_readonly(rusqlite::DatabaseName::Main)
            .map_err(|e| unavailable(e.to_string()))?
    {
        return Err(unavailable("read-only database".into()));
    }
    conn.prepare("SELECT key FROM meta LIMIT 0")
        .map_err(|e| unavailable(e.to_string()))?;
    Ok(conn)
}

fn database_lease(home: &Path) -> Result<File> {
    Ok(File::options()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(home.join("database-use.lock"))?)
}

impl FlockStore {
    /// Join the active database without migrating it or re-seeding peers.
    pub fn attach_adapter(home: &Path) -> Result<Self> {
        let _guard = config_lock(home)?;
        let state = initialized_location(home)?;
        let lease = database_lease(home)?;
        lease.lock_shared()?;
        let conn = existing(&state.path)?;
        conn.busy_timeout(std::time::Duration::from_secs(5))
            .and_then(|_| conn.execute_batch("PRAGMA foreign_keys = ON;"))
            .map_err(|e| FlockError::Storage(e.to_string()))?;
        Ok(Self {
            conn: Arc::new(Mutex::new(conn)),
            peers_toml_path: None,
            _database_lease: Some(Arc::new(lease)),
        })
    }

    /// Open the active database without moving peers.toml or any other home files.
    pub fn open(home: &Path) -> Result<Self> {
        let _guard = config_lock(home)?;
        let lease = database_lease(home)?;
        let saved = DatabaseLocation::load(home)?;
        let fresh = saved.is_none();
        let mut state = match saved {
            Some(state) => state,
            None => select_initial(
                home,
                installation::explicit_home(home),
                installation::private_directory,
            )?,
        };
        if state.pending_path.is_some() && state.migration_error.is_none() {
            // Never upgrade a shared lock. Other live stores keep using the old
            // database until the last connection closes. The config lock also
            // serializes the exclusive-to-shared transition with all openers.
            match lease.try_lock() {
                Ok(()) => {
                    if let Err(e) = migration::apply(home, &mut state) {
                        state.migration_error = Some(e.to_string());
                        save(home, &state)?;
                    }
                    lease.unlock()?;
                }
                Err(std::fs::TryLockError::WouldBlock) => {}
                Err(std::fs::TryLockError::Error(e)) => return Err(e.into()),
            }
        }
        lease.lock_shared()?;
        let conn = if fresh {
            Connection::open(&state.path).map_err(|e| FlockError::Storage(e.to_string()))?
        } else {
            existing(&state.path)?
        };
        let store = Self {
            conn: Arc::new(Mutex::new(conn)),
            peers_toml_path: Some(home.join("peers.toml")),
            _database_lease: Some(Arc::new(lease)),
        };
        store.init_schema()?;
        store.sync_peers_on_boot()?;
        if fresh {
            save(home, &state)?;
        }
        Ok(store)
    }
}
