//! Atomic SQLite index writer (force rebuild via `.tmp` + rename, or incremental transaction).

use std::collections::{HashMap, HashSet};
use std::fs::{self, File, OpenOptions, TryLockError};
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use rusqlite::{Connection, OpenFlags, OptionalExtension, params, params_from_iter};
use serde_json::json;

use crate::digest::{
    DigestInputEntry, SessionDigestChunk, build_entry_fts_text, build_fts_source_text,
    extract_digests_from_entries_with_workspace, extract_session_digests_with_workspace,
    extract_touched_paths, is_virtual_device_path, observation_from_chunk,
};
use crate::embed::{HashedCharNgramEmbedder, LocalEmbedder, quantize_i8};
use crate::parse::{ParsedEntry, ParsedSession};
use crate::redact;
use crate::scan::DiscoveredWorkspace;
use crate::tokenize;
use crate::vault::{MemoryNote, MemoryVault, sha256_hex};

/// Current on-disk schema version.
pub const SCHEMA_VERSION: i64 = 7;
/// Oldest schema version supported for read-only queries. All writes require v7.
pub const MIN_READABLE_SCHEMA_VERSION: i64 = 4;
/// v3 has the session metadata needed for migration, but cannot serve queries.
pub(crate) const REBUILD_ONLY_SCHEMA_VERSION: i64 = 3;

pub(crate) fn is_supported_schema_version(version: i64) -> bool {
    matches!(version, MIN_READABLE_SCHEMA_VERSION..=SCHEMA_VERSION)
}

/// Result of inspecting an index. Only absence or a known older version permits
/// an automatic rebuild. A busy, unrecognized or newer database is left alone.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum IndexState {
    #[error("SESSIONGRAPH_NOT_FOUND: no session index")]
    NotFound,
    #[error("valid session index")]
    Valid,
    #[error("SESSIONGRAPH_UNSUPPORTED_NEWER: schema {found} exceeds supported version {supported}")]
    UnsupportedNewer { found: i64, supported: i64 },
    #[error("SESSIONGRAPH_CORRUPT: {0}")]
    Corrupt(String),
    #[error("SESSIONGRAPH_BUSY: {0}")]
    Busy(String),
    #[error("{0}")]
    Io(String),
}

/// Prefix of synthetic live session markers (preserved across file scans).
pub const LIVE_SOURCE_PREFIX: &str = "live://";

/// Whether a recorded source path is the synthetic marker of a live session.
pub fn is_live_source(source_path: &str) -> bool {
    source_path.starts_with(LIVE_SOURCE_PREFIX)
}

pub(crate) const META_SCHEMA_VERSION: &str = "schema_version";
pub(crate) const META_INDEXED_AT: &str = "indexed_at";
pub(crate) const META_EMBEDDER_MODEL_ID: &str = "embedder_model_id";
pub(crate) const META_EMBEDDER_DIM: &str = "embedder_dim";
const META_OBSERVATIONS_BACKFILLED: &str = "observations_backfilled_v1";
const META_DISCOVERED: &str = "discovered";
const META_FAILED: &str = "failed";

/// SQLite DDL statements in dependency order.
pub const SCHEMA_STATEMENTS: &[&str] = &[
    "CREATE TABLE IF NOT EXISTS meta (
     key TEXT PRIMARY KEY,
     value TEXT NOT NULL
   )",
    "CREATE TABLE IF NOT EXISTS session (
     id TEXT PRIMARY KEY NOT NULL,
     source TEXT NOT NULL,
     source_key TEXT NOT NULL UNIQUE DEFAULT '',
     workspace TEXT NOT NULL,
     title TEXT,
     created_at INTEGER NOT NULL,
     last_at INTEGER NOT NULL,
     parent_session TEXT,
     origin TEXT,
     agent_preset TEXT,
     turns INTEGER NOT NULL DEFAULT 0,
     entries INTEGER NOT NULL DEFAULT 0,
     source_path TEXT NOT NULL,
     source_mtime INTEGER NOT NULL,
     source_size INTEGER NOT NULL
   )",
    "CREATE TABLE IF NOT EXISTS entry (
     id INTEGER PRIMARY KEY,
     session_id TEXT NOT NULL,
     seq INTEGER NOT NULL,
     time INTEGER NOT NULL,
     turn INTEGER,
     kind TEXT NOT NULL,
     text TEXT NOT NULL,
     clipped INTEGER NOT NULL DEFAULT 0,
     raw_seq INTEGER
   )",
    // Older SQL clients omit source_key. Keep their display path and derive a
    // non-empty key for ordinary paths. The Rust writer always supplies the key.
    "CREATE TRIGGER IF NOT EXISTS session_source_key_ai AFTER INSERT ON session
       WHEN new.source_key = '' BEGIN
         UPDATE session SET source_key = (
           WITH raw(p) AS (SELECT replace(new.source_path, char(92), '/')),
           path(p) AS (SELECT CASE
             WHEN substr(p,1,8) = '//?/UNC/' THEN '//' || substr(p,9)
             WHEN substr(p,1,4) = '//?/' THEN substr(p,5)
             ELSE p END FROM raw)
           SELECT CASE WHEN p GLOB '[A-Za-z]:/*'
             THEN lower(substr(p,1,1)) || ':/' || rtrim(substr(p,4), '/')
             WHEN p = '/' THEN p ELSE rtrim(p, '/') END FROM path
         ) WHERE rowid = new.rowid;
       END",
    "CREATE UNIQUE INDEX IF NOT EXISTS idx_entry_session ON entry (session_id, seq)",
    "CREATE INDEX IF NOT EXISTS idx_session_parent ON session (parent_session, created_at, id)",
    "CREATE INDEX IF NOT EXISTS idx_session_timeline ON session (last_at DESC, id)",
    "CREATE INDEX IF NOT EXISTS idx_session_workspace ON session (workspace, last_at DESC, id)",
    "CREATE INDEX IF NOT EXISTS idx_session_workspaces ON session (workspace, source, entries, created_at, last_at)",
    "CREATE INDEX IF NOT EXISTS idx_session_status ON session (source, last_at DESC, id, entries)",
    "CREATE TABLE IF NOT EXISTS session_file (
     path TEXT NOT NULL,
     session_id TEXT NOT NULL,
     source TEXT NOT NULL,
     workspace TEXT NOT NULL,
     tool_name TEXT NOT NULL,
     count INTEGER NOT NULL DEFAULT 1,
     last_at INTEGER NOT NULL DEFAULT 0,
     PRIMARY KEY (path, session_id, tool_name)
   )",
    "CREATE INDEX IF NOT EXISTS idx_session_file_path ON session_file (path)",
    "CREATE INDEX IF NOT EXISTS idx_session_file_session ON session_file (session_id)",
    "CREATE INDEX IF NOT EXISTS idx_session_file_ws_last ON session_file (workspace, last_at DESC)",
    "CREATE TABLE IF NOT EXISTS workspace_registry (
     source TEXT NOT NULL,
     workspace TEXT NOT NULL,
     name TEXT,
     updated_at INTEGER NOT NULL DEFAULT 0,
     PRIMARY KEY (source, workspace)
   )",
    "CREATE INDEX IF NOT EXISTS idx_workspace_registry_ws ON workspace_registry (workspace)",
    "CREATE VIRTUAL TABLE IF NOT EXISTS entry_fts USING fts5(
     tokens,
     content = '',
     contentless_delete = 1,
     tokenize = 'unicode61 remove_diacritics 0'
   )",
    "CREATE TABLE IF NOT EXISTS session_digest (
     id INTEGER PRIMARY KEY,
     source TEXT NOT NULL,
     session_id TEXT NOT NULL,
     chunk_idx INTEGER NOT NULL,
     workspace TEXT NOT NULL,
     title TEXT,
     start_seq INTEGER NOT NULL,
     end_seq INTEGER NOT NULL,
     start_turn INTEGER,
     end_turn INTEGER,
     start_time INTEGER NOT NULL,
     end_time INTEGER NOT NULL,
     intent TEXT NOT NULL DEFAULT '',
     conclusion TEXT NOT NULL DEFAULT '',
     errors TEXT NOT NULL DEFAULT '',
     files_json TEXT NOT NULL DEFAULT '[]',
     digest_text TEXT NOT NULL,
     vec_blob BLOB NOT NULL,
     vec_norm REAL NOT NULL DEFAULT 0.0,
     UNIQUE(source, session_id, chunk_idx)
   )",
    "CREATE INDEX IF NOT EXISTS idx_digest_session ON session_digest (session_id, chunk_idx)",
    "CREATE INDEX IF NOT EXISTS idx_digest_source_ws ON session_digest (source, workspace, end_time DESC)",
    "CREATE INDEX IF NOT EXISTS idx_digest_end_time ON session_digest (end_time DESC)",
    "CREATE INDEX IF NOT EXISTS idx_vec_cache ON session_digest (end_time DESC, chunk_idx, id)
       WHERE length(vec_blob) > 0 AND vec_norm > 0.0",
    "CREATE VIRTUAL TABLE IF NOT EXISTS digest_fts USING fts5(
     tokens,
     content = '',
     contentless_delete = 1,
     tokenize = 'unicode61 remove_diacritics 0'
   )",
    "CREATE TABLE IF NOT EXISTS observations (
     id TEXT PRIMARY KEY NOT NULL,
     session_id TEXT NOT NULL,
     source TEXT NOT NULL,
     workspace TEXT NOT NULL,
     obs_type TEXT NOT NULL CHECK (obs_type IN ('decision','bugfix','feature','refactor','discovery','change')),
     title TEXT NOT NULL DEFAULT '',
     subtitle TEXT NOT NULL DEFAULT '',
     narrative TEXT NOT NULL DEFAULT '',
     facts_json TEXT NOT NULL DEFAULT '[]',
     concepts_json TEXT NOT NULL DEFAULT '[]',
     files_read_json TEXT NOT NULL DEFAULT '[]',
     files_modified_json TEXT NOT NULL DEFAULT '[]',
     evidence_seq_start INTEGER,
     evidence_seq_end INTEGER,
     embedder_model_id TEXT,
     embedding_dim INTEGER NOT NULL DEFAULT 0,
     embedding_i8 BLOB,
     created_at_ms INTEGER NOT NULL
   )",
    "CREATE INDEX IF NOT EXISTS idx_observations_session ON observations (session_id, created_at_ms DESC)",
    "CREATE INDEX IF NOT EXISTS idx_observations_created ON observations (created_at_ms)",
    "CREATE INDEX IF NOT EXISTS idx_observations_workspace ON observations (workspace, created_at_ms DESC)",
    "CREATE VIRTUAL TABLE IF NOT EXISTS observations_fts USING fts5(
     id UNINDEXED,
     session_id UNINDEXED,
     source,
     workspace,
     obs_type,
     title,
     subtitle,
     narrative,
     facts_json,
     concepts_json,
     files_read_json,
     files_modified_json,
     content = '',
     contentless_delete = 1,
     tokenize = 'unicode61 remove_diacritics 0'
   )",
    "CREATE TRIGGER IF NOT EXISTS observations_ai AFTER INSERT ON observations BEGIN
       INSERT INTO observations_fts(rowid, id, session_id, source, workspace, obs_type, title, subtitle, narrative,
         facts_json, concepts_json, files_read_json, files_modified_json)
       VALUES (new.rowid, new.id, new.session_id, new.source, new.workspace, new.obs_type, new.title, new.subtitle,
         new.narrative, new.facts_json, new.concepts_json, new.files_read_json, new.files_modified_json);
     END",
    "CREATE TRIGGER IF NOT EXISTS observations_au AFTER UPDATE ON observations BEGIN
       DELETE FROM observations_fts WHERE rowid = old.rowid;
       INSERT INTO observations_fts(rowid, id, session_id, source, workspace, obs_type, title, subtitle, narrative,
         facts_json, concepts_json, files_read_json, files_modified_json)
       VALUES (new.rowid, new.id, new.session_id, new.source, new.workspace, new.obs_type, new.title, new.subtitle,
         new.narrative, new.facts_json, new.concepts_json, new.files_read_json, new.files_modified_json);
     END",
    "CREATE TRIGGER IF NOT EXISTS observations_ad AFTER DELETE ON observations BEGIN
       DELETE FROM observations_fts WHERE rowid = old.rowid;
     END",
    "CREATE TABLE IF NOT EXISTS memory_notes (
     id TEXT PRIMARY KEY NOT NULL,
     scope TEXT NOT NULL CHECK (scope IN ('global','workspace','agent','shared')),
     scope_key TEXT NOT NULL,
     note_type TEXT NOT NULL CHECK (note_type IN ('user','feedback','project','reference')),
     name TEXT NOT NULL DEFAULT '',
     description TEXT NOT NULL DEFAULT '',
     body TEXT NOT NULL DEFAULT '',
     source_sessions_json TEXT NOT NULL DEFAULT '[]',
     rel_path TEXT,
     etag_sha256 TEXT,
     updated_at_ms INTEGER NOT NULL,
     archived INTEGER NOT NULL DEFAULT 0 CHECK (archived IN (0,1))
   )",
    "CREATE INDEX IF NOT EXISTS idx_memory_notes_scope ON memory_notes (scope, scope_key, archived, updated_at_ms DESC)",
    "CREATE VIRTUAL TABLE IF NOT EXISTS memory_notes_fts USING fts5(
     id UNINDEXED,
     scope UNINDEXED,
     scope_key UNINDEXED,
     note_type,
     name,
     description,
     body,
     source_sessions_json,
     rel_path,
     content = '',
     contentless_delete = 1,
     tokenize = 'unicode61 remove_diacritics 0'
   )",
    "CREATE TRIGGER IF NOT EXISTS memory_notes_active_ai AFTER INSERT ON memory_notes
       WHEN new.archived = 0 BEGIN
       INSERT INTO memory_notes_fts(rowid, id, scope, scope_key, note_type, name, description, body,
         source_sessions_json, rel_path)
       VALUES (new.rowid, new.id, new.scope, new.scope_key, new.note_type, new.name, new.description, new.body,
         new.source_sessions_json, new.rel_path);
     END",
    "CREATE TRIGGER IF NOT EXISTS memory_notes_active_au AFTER UPDATE ON memory_notes BEGIN
       DELETE FROM memory_notes_fts WHERE rowid = old.rowid;
       INSERT INTO memory_notes_fts(rowid, id, scope, scope_key, note_type, name, description, body,
         source_sessions_json, rel_path)
       SELECT new.rowid, new.id, new.scope, new.scope_key, new.note_type, new.name, new.description, new.body,
         new.source_sessions_json, new.rel_path WHERE new.archived = 0;
     END",
    "CREATE TRIGGER IF NOT EXISTS memory_notes_ad AFTER DELETE ON memory_notes BEGIN
       DELETE FROM memory_notes_fts WHERE rowid = old.rowid;
     END",
];

/// Metadata for one source, keyed by its normalized identity.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct ExistingSession {
    pub id: String,
    pub source: String,
    pub workspace: String,
    pub source_key: String,
    pub source_path: String,
    pub mtime: i64,
    pub size: i64,
}

/// Previous index rows keyed by normalized source identity.
pub type ExistingIndex = HashMap<String, ExistingSession>;

/// Snapshot of an existing index's schema version and indexed sessions.
#[derive(Debug, Clone)]
pub struct IndexSnapshot {
    pub schema_version: i64,
    pub sessions: ExistingIndex,
}

/// One parsed session paired with its source metadata.
pub struct IndexedSession {
    pub session: ParsedSession,
    pub source: &'static str,
    pub source_path: String,
    pub mtime: i64,
    pub size: i64,
}

/// One index write plan, already scoped by the caller.
pub struct WritePlan<'a> {
    pub index_path: &'a Path,
    pub force: bool,
    pub preserve_existing: bool,
    pub sessions: &'a [IndexedSession],
    pub removed: &'a [String],
    pub workspaces: &'a [DiscoveredWorkspace],
    pub workspace_sources: &'a [&'static str],
    pub discovered: usize,
    pub failed: usize,
    pub indexed_at: i64,
}

/// Summary metrics after writing the index.
#[derive(Debug, Clone, Copy)]
pub struct WriteSummary {
    pub entries: i64,
    pub digests: i64,
    pub sessions: i64,
    pub workspaces: i64,
    pub bytes: i64,
}

/// Optional callback for current-schema sessions that need digest backfill.
pub type DigestBackfillHook<'a> = &'a mut dyn FnMut(&Connection, &[String]) -> Result<(), String>;

/// Prefer lexical identity so ordinary paths survive file removal and rescans.
/// Preserve scanner URI schemes, including live session markers.
pub fn normalize_source_key(raw: &str) -> String {
    if raw.contains("://") && !raw.to_ascii_lowercase().starts_with("file://") {
        return raw.trim_end_matches('/').to_owned();
    }
    crate::path_identity::PathIdentity::parse(raw)
        .map(|p| p.canonical_key().to_owned())
        .unwrap_or_else(|| raw.replace('\\', "/").trim_end_matches('/').to_owned())
}

pub(crate) fn session_key(source: &str, path: &str) -> String {
    crate::scan::source_key(source, path)
        .map(|(_, key)| key)
        .unwrap_or_else(|| normalize_source_key(path))
}

type Fingerprints = HashMap<String, String>;

const BUSY_TIMEOUT: Duration = Duration::from_secs(5);

fn sqlite_state(error: rusqlite::Error) -> IndexState {
    use rusqlite::ErrorCode::*;
    match error.sqlite_error_code() {
        Some(DatabaseBusy | DatabaseLocked) => IndexState::Busy(error.to_string()),
        Some(CannotOpen | SystemIoFailure | ReadOnly | DiskFull | PermissionDenied) => {
            IndexState::Io(error.to_string())
        }
        _ => IndexState::Corrupt(error.to_string()),
    }
}

// All index connections install the busy handler before the first pragma or read.
fn open_connection(path: &Path, flags: OpenFlags) -> Result<Connection, IndexState> {
    let connection = Connection::open_with_flags(path, flags).map_err(sqlite_state)?;
    connection
        .busy_timeout(BUSY_TIMEOUT)
        .map_err(sqlite_state)?;
    Ok(connection)
}

fn checked_version(connection: &Connection) -> Result<i64, IndexState> {
    let version: Option<String> = connection
        .query_row(
            "SELECT CAST(value AS TEXT) FROM meta WHERE key = ?1",
            [META_SCHEMA_VERSION],
            |row| row.get(0),
        )
        .optional()
        .map_err(sqlite_state)?;
    let found = version
        .and_then(|v| v.trim().parse::<i64>().ok())
        .ok_or_else(|| IndexState::Corrupt("missing or invalid schema version".to_owned()))?;
    if found > SCHEMA_VERSION {
        return Err(IndexState::UnsupportedNewer {
            found,
            supported: SCHEMA_VERSION,
        });
    }
    Ok(found)
}

#[cfg(any(windows, test))]
pub(crate) fn read_schema_version(connection: &Connection) -> Option<i64> {
    checked_version(connection).ok()
}

pub(crate) fn open_existing(path: &Path) -> Result<(Connection, i64), IndexState> {
    crate::ensure_safe_index_path(path, None).map_err(|e| IndexState::Io(e.to_string()))?;
    match fs::metadata(path) {
        Err(e) if e.kind() == ErrorKind::NotFound => return Err(IndexState::NotFound),
        Err(e) => return Err(IndexState::Io(e.to_string())),
        Ok(_) => {}
    }
    let connection = open_connection(path, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    let version = checked_version(&connection)?;
    Ok((connection, version))
}

fn load_snapshot(
    connection: &Connection,
    schema_version: i64,
) -> Result<IndexSnapshot, IndexState> {
    if schema_version != REBUILD_ONLY_SCHEMA_VERSION && !is_supported_schema_version(schema_version) {
        return Err(IndexState::Corrupt(format!(
            "unsupported schema version {schema_version}"
        )));
    }
    let key_column = if schema_version == SCHEMA_VERSION {
        "source_key"
    } else {
        "source_path"
    };
    let mut statement = connection.prepare(&format!(
        "SELECT id, source, workspace, {key_column}, source_path, source_mtime, source_size FROM session"
    )).map_err(sqlite_state)?;
    let rows = statement
        .query_map([], |row| {
            Ok(ExistingSession {
                id: row.get(0)?,
                source: row.get(1)?,
                workspace: row.get(2)?,
                source_key: session_key(&row.get::<_, String>(1)?, &row.get::<_, String>(3)?),
                source_path: row.get(4)?,
                mtime: row.get(5)?,
                size: row.get(6)?,
            })
        })
        .map_err(sqlite_state)?;
    let mut sessions = ExistingIndex::new();
    for row in rows {
        let row = row.map_err(sqlite_state)?;
        sessions.insert(row.source_key.clone(), row);
    }
    Ok(IndexSnapshot {
        schema_version,
        sessions,
    })
}

fn lock_error(error: TryLockError) -> IndexState {
    match error {
        TryLockError::WouldBlock => IndexState::Busy("index lock in use".to_owned()),
        TryLockError::Error(e) => IndexState::Io(e.to_string()),
    }
}

/// Readers never create a file in a legacy or read-only index directory.
pub(crate) fn reader_lock(path: &Path) -> Result<Option<File>, IndexState> {
    const RETRY: Duration = Duration::from_millis(25);
    const TIMEOUT: Duration = Duration::from_millis(500);
    let file = match File::open(with_suffix(path, ".lock")) {
        Ok(file) => file,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(IndexState::Io(e.to_string())),
    };
    let start = Instant::now();
    loop {
        match file.try_lock_shared() {
            Ok(()) => return Ok(Some(file)),
            Err(TryLockError::WouldBlock) => {
                let remaining = TIMEOUT.saturating_sub(start.elapsed());
                if remaining.is_zero() {
                    return Err(lock_error(TryLockError::WouldBlock));
                }
                std::thread::sleep(RETRY.min(remaining));
            }
            Err(error) => return Err(lock_error(error)),
        }
    }
}

/// Read the snapshot without collapsing a lock or version failure into absence.
pub fn read_index_state_result(index_path: &Path) -> Result<IndexSnapshot, IndexState> {
    let _reader = reader_lock(index_path)?;
    let (connection, version) = open_existing(index_path)?;
    load_snapshot(&connection, version)
}

/// Inspect a readable snapshot without exposing any session contents.
pub fn index_state(index_path: &Path) -> IndexState {
    match read_index_state_result(index_path) {
        Ok(_) => IndexState::Valid,
        Err(state) => state,
    }
}

/// Compatibility helper for read-only callers. Never use absence here to decide to rebuild.
pub fn read_index_state(index_path: &Path) -> Option<IndexSnapshot> {
    read_index_state_result(index_path).ok()
}

fn lock_file(path: &Path, suffix: &str) -> Result<File, IndexState> {
    OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(with_suffix(path, suffix))
        .map_err(|e| IndexState::Io(e.to_string()))
}

/// Serialize writers from planning through publication. Both lock files stay
/// in place across renames so competing processes always lock the same files.
pub(crate) struct WriterLock<'a> {
    path: &'a Path,
    _file: File,
    version: Option<i64>,
}

impl<'a> WriterLock<'a> {
    pub(crate) fn acquire(path: &'a Path) -> Result<Self, IndexState> {
        crate::ensure_safe_index_path(path, None).map_err(|e| IndexState::Io(e.to_string()))?;
        if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
            fs::create_dir_all(parent).map_err(|e| IndexState::Io(e.to_string()))?;
        }
        let file = lock_file(path, ".write.lock")?;
        file.try_lock().map_err(lock_error)?;
        let reader = lock_file(path, ".lock")?;
        reader.try_lock_shared().map_err(lock_error)?;
        let version = match open_existing(path) {
            Ok((_, version)) => Some(version),
            Err(IndexState::NotFound) => None,
            Err(error) => return Err(error),
        };
        Ok(Self {
            path,
            _file: file,
            version,
        })
    }

    /// Only exclude readers while modifying or replacing the index.
    fn publish_lock(&self) -> Result<File, String> {
        let file = lock_file(self.path, ".lock").map_err(|e| e.to_string())?;
        file.try_lock().map_err(|e| lock_error(e).to_string())?;
        Ok(file)
    }

    pub(crate) fn fingerprints(&self) -> Result<Fingerprints, IndexState> {
        if self.version != Some(SCHEMA_VERSION) {
            return Ok(HashMap::new());
        }
        let _reader = reader_lock(self.path)?;
        let (connection, _) = open_existing(self.path)?;
        let mut stmt = connection
            .prepare("SELECT substr(key, 9), value FROM meta WHERE key GLOB 'fileset:*'")
            .map_err(sqlite_state)?;
        stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
            .map_err(sqlite_state)?
            .collect::<rusqlite::Result<_>>()
            .map_err(sqlite_state)
    }

    pub(crate) fn previous(&self) -> Result<Option<IndexSnapshot>, IndexState> {
        if self.version.is_none() {
            return Ok(None);
        }
        read_index_state_result(self.path).map(Some)
    }
}

/// Query IDs of indexed sessions that do not yet have any rows in `session_digest`.
pub fn sessions_missing_digests(connection: &Connection) -> Result<Vec<String>, String> {
    let mut stmt = connection
        .prepare(
            "SELECT s.id FROM session s
              WHERE NOT EXISTS (SELECT 1 FROM session_digest d WHERE d.session_id = s.id)
              ORDER BY s.last_at DESC",
        )
        .map_err(database_error)?;
    let rows = stmt
        .query_map([], |row| row.get(0))
        .map_err(database_error)?;
    let mut ids = Vec::new();
    for row in rows {
        ids.push(row.map_err(database_error)?);
    }
    Ok(ids)
}

fn sessions_missing_digests_with_entries(connection: &Connection) -> Result<Vec<String>, String> {
    let mut stmt = connection
        .prepare(
            "SELECT s.id FROM session s
              WHERE EXISTS (SELECT 1 FROM entry e WHERE e.session_id = s.id)
                AND NOT EXISTS (SELECT 1 FROM session_digest d WHERE d.session_id = s.id)
              ORDER BY s.last_at DESC",
        )
        .map_err(database_error)?;
    let rows = stmt
        .query_map([], |row| row.get(0))
        .map_err(database_error)?;
    let mut ids = Vec::new();
    for row in rows {
        ids.push(row.map_err(database_error)?);
    }
    Ok(ids)
}

// Both incremental writes and rebuilds require an exact owner and a
// well-formed Vault ETag. Two equally damaged values cannot grant ownership.
const OWNED_VAULT_NOTE: &str = "m.key=n.id AND m.key GLOB ?1 AND m.value=n.etag_sha256
    AND length(m.value)=71 AND m.value GLOB 'sha256:*'
    AND substr(m.value,8) NOT GLOB '*[^0-9a-f]*'";

/// Both entry points acquire the index writer before the vault reader.
/// Never hold a vault lock across arbitrary session progress callbacks.
pub(crate) struct VaultSnapshot {
    vault: MemoryVault,
    prefix: String,
    notes: HashMap<String, MemoryNote>,
    skipped_notes: Vec<MemoryNote>,
}

impl VaultSnapshot {
    pub(crate) fn read(root: &Path) -> Result<Option<Self>, String> {
        let Some(vault) = MemoryVault::open_existing(root).map_err(|e| e.to_string())? else {
            return Ok(None);
        };
        let guard = vault.lock_for_index().map_err(|e| e.to_string())?;
        let scanned = vault.scan_for_index().map_err(|e| e.to_string())?;
        if guard.is_none() && vault.lock_for_index().map_err(|e| e.to_string())?.is_some() {
            return Err("vault writer appeared during scan".into());
        }
        Self::from_notes(vault, scanned).map(Some)
    }

    fn from_notes(vault: MemoryVault, scanned: Vec<MemoryNote>) -> Result<Self, String> {
        use std::collections::hash_map::Entry;

        // Hash the canonical root without lossy path conversion. Vault path
        // components forbid '/', and Hub identities are case-insensitive.
        let source = sha256_hex(vault.root().as_os_str().as_encoded_bytes());
        let prefix = format!("vault:v1:{source}/");
        let mut notes = HashMap::new();
        let mut skipped_notes = Vec::new();
        // scan_for_index uses a BTreeSet of original paths, so the first spelling is stable.
        for note in scanned {
            let m = &note.metadata;
            let id = format!(
                "{prefix}{}/{}/{}",
                m.scope.as_str(),
                m.scope_key.as_deref().unwrap_or_default(),
                m.id
            )
            .to_lowercase();
            match notes.entry(id) {
                Entry::Vacant(slot) => {
                    slot.insert(note);
                }
                Entry::Occupied(slot) => {
                    let first = slot.get();
                    let kept = &first.metadata;
                    // Validated paths encode these exact components. Only key/id
                    // spelling may differ within the same folded identity and type.
                    if kept.scope != m.scope
                        || kept.memory_type != m.memory_type
                        || (kept.scope_key == m.scope_key && kept.id == m.id)
                    {
                        return Err("duplicate scoped vault note id".into());
                    }
                    tracing::warn!(
                        kept_path = %first.path.strip_prefix(vault.root()).expect("validated vault path").display(),
                        skipped_path = %note.path.strip_prefix(vault.root()).expect("validated vault path").display(),
                        reason = "vault path case collision",
                        "Skipping duplicate vault note"
                    );
                    skipped_notes.push(note);
                }
            }
        }
        Ok(Self {
            vault,
            prefix,
            notes,
            skipped_notes,
        })
    }

    /// Revalidate inside the transaction and keep cooperating writers out
    /// through COMMIT and staged publication. A busy vault fails closed.
    fn verify(&self) -> Result<Option<File>, String> {
        let guard = self.vault.lock_for_index().map_err(|e| e.to_string())?;
        if !self
            .vault
            .matches_index(self.notes.values().chain(self.skipped_notes.iter()))
            .map_err(|e| e.to_string())?
            || (guard.is_none()
                && self
                    .vault
                    .lock_for_index()
                    .map_err(|e| e.to_string())?
                    .is_some())
        {
            return Err("vault changed during indexing, retry sync".into());
        }
        Ok(guard)
    }

    fn owner_pattern(&self) -> String {
        format!("{}*", self.prefix)
    }

    /// v7 meta records the last ETag we published for each owned id. Neither
    /// an id prefix nor a Markdown-looking rel_path alone proves ownership.
    fn apply(&self, db: &Connection) -> Result<(), String> {
        let mut owned = db
            .prepare(&format!(
                "SELECT n.id, n.etag_sha256 FROM meta m JOIN memory_notes n
                 ON {OWNED_VAULT_NOTE}"
            ))
            .map_err(database_error)?
            .query_map([self.owner_pattern()], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
            })
            .map_err(database_error)?
            .collect::<rusqlite::Result<HashMap<_, _>>>()
            .map_err(database_error)?;

        let mut upsert = db.prepare(
            "INSERT INTO memory_notes
             (id,scope,scope_key,note_type,name,description,body,source_sessions_json,rel_path,etag_sha256,updated_at_ms)
             VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11)
             ON CONFLICT(id) DO UPDATE SET
               scope=excluded.scope, scope_key=excluded.scope_key, note_type=excluded.note_type,
               name=excluded.name, description=excluded.description, body=excluded.body,
               source_sessions_json=excluded.source_sessions_json, rel_path=excluded.rel_path,
               etag_sha256=excluded.etag_sha256, updated_at_ms=excluded.updated_at_ms, archived=0
             WHERE ?12",
        ).map_err(database_error)?;
        let mut mark = db
            .prepare(
                "INSERT INTO meta(key,value) VALUES (?1,?2)
             ON CONFLICT(key) DO UPDATE SET value=excluded.value",
            )
            .map_err(database_error)?;
        for (id, note) in &self.notes {
            let previous = owned.remove(id);
            if previous.as_ref() == Some(&note.etag) {
                continue;
            }
            let m = &note.metadata;
            let relative = note
                .path
                .strip_prefix(self.vault.root())
                .expect("validated vault path");
            let changed = upsert
                .execute(params![
                    id,
                    m.scope.as_str(),
                    m.scope_key.as_deref().unwrap_or_default(),
                    m.memory_type.as_str(),
                    m.title,
                    m.tags.join(" "),
                    note.body,
                    json!(m.source_refs).to_string(),
                    relative.to_string_lossy().replace('\\', "/"),
                    note.etag,
                    i64::try_from(m.updated_at_ms).unwrap_or(i64::MAX),
                    previous.is_some(),
                ])
                .map_err(database_error)?;
            if changed == 0 {
                return Err("vault note id occupied by an unowned row".into());
            }
            mark.execute(params![id, note.etag])
                .map_err(database_error)?;
        }
        for (id, etag) in owned {
            db.execute(
                "DELETE FROM memory_notes WHERE id=?1 AND etag_sha256=?2",
                params![id, etag],
            )
            .map_err(database_error)?;
            db.execute(
                "DELETE FROM meta WHERE key=?1 AND value=?2",
                params![id, etag],
            )
            .map_err(database_error)?;
        }
        Ok(())
    }
}

/// Synchronize a published Markdown vault without reindexing session sources.
/// Call after releasing the vault write lock. Never upgrade a legacy database
/// on a note mutation. The next ordinary index can safely rebuild it.
pub fn sync_vault(index_path: &Path, root: &Path) -> Result<(), String> {
    let writer = WriterLock::acquire(index_path).map_err(|e| e.to_string())?;
    let snapshot = VaultSnapshot::read(root)?.ok_or("vault root is missing")?;
    if writer.version.is_none() {
        let plan = WritePlan {
            index_path,
            force: false,
            preserve_existing: false,
            sessions: &[],
            removed: &[],
            workspaces: &[],
            workspace_sources: &[],
            discovered: 0,
            failed: 0,
            indexed_at: crate::now_millis(),
        };
        writer.write(
            &plan,
            &HashMap::new(),
            &HashedCharNgramEmbedder::default(),
            Some(&snapshot),
            None,
            |_, _, _, _| {},
        )?;
    } else {
        let _publish = writer.publish_lock()?;
        let mut db = open_writer(index_path, false)?;
        let tx = db
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
            .map_err(database_error)?;
        snapshot.apply(&tx)?;
        let _guard = snapshot.verify()?;
        tx.commit().map_err(database_error)?;
    }
    Ok(())
}

/// Execute `write_index` and shrink SQLite heap memory afterward.
pub fn write_index(plan: &WritePlan<'_>) -> Result<WriteSummary, String> {
    write_index_with_progress(plan, |_, _, _, _| {})
}

/// Execute `write_index` with per-session write progress callbacks and shrink SQLite heap memory afterward.
pub fn write_index_with_progress<F>(
    plan: &WritePlan<'_>,
    on_progress: F,
) -> Result<WriteSummary, String>
where
    F: FnMut(usize, usize, usize, &IndexedSession),
{
    let embedder = HashedCharNgramEmbedder::default();
    write_index_with_embedder(plan, &embedder, None, on_progress)
}

/// Execute `write_index` with an optional digest backfill hook and per-session progress callbacks.
pub fn write_index_with_hooks<F>(
    plan: &WritePlan<'_>,
    backfill_hook: Option<DigestBackfillHook<'_>>,
    on_progress: F,
) -> Result<WriteSummary, String>
where
    F: FnMut(usize, usize, usize, &IndexedSession),
{
    let embedder = HashedCharNgramEmbedder::default();
    write_index_with_embedder(plan, &embedder, backfill_hook, on_progress)
}

/// Execute `write_index` with an explicit [`LocalEmbedder`], optional digest backfill hook,
/// and per-session progress callbacks.
pub fn write_index_with_embedder<F>(
    plan: &WritePlan<'_>,
    embedder: &dyn LocalEmbedder,
    backfill_hook: Option<DigestBackfillHook<'_>>,
    on_progress: F,
) -> Result<WriteSummary, String>
where
    F: FnMut(usize, usize, usize, &IndexedSession),
{
    let lock = WriterLock::acquire(plan.index_path).map_err(|e| e.to_string())?;
    lock.write(
        plan,
        &HashMap::new(),
        embedder,
        None,
        backfill_hook,
        on_progress,
    )
    .map(|(summary, _)| summary)
}

impl WriterLock<'_> {
    pub(crate) fn write<F>(
        &self,
        plan: &WritePlan<'_>,
        fingerprints: &Fingerprints,
        embedder: &dyn LocalEmbedder,
        vault: Option<&VaultSnapshot>,
        backfill_hook: Option<DigestBackfillHook<'_>>,
        mut on_progress: F,
    ) -> Result<(WriteSummary, bool), String>
    where
        F: FnMut(usize, usize, usize, &IndexedSession),
    {
        if self.path != plan.index_path {
            return Err("write plan does not match the locked index".to_owned());
        }
        let _publish = self.publish_lock()?;
        let rebuild = plan.force || self.version != Some(SCHEMA_VERSION);
        let notes = NotePlan {
            copy_v7: rebuild && self.version == Some(SCHEMA_VERSION),
            vault,
        };
        let staged = if rebuild {
            Some(StagedIndex::new(self.path)?)
        } else {
            None
        };
        let target = staged.as_ref().map_or(self.path, |tmp| tmp.0.as_path());
        let connection = open_writer(target, rebuild)?;
        let applied = write_all(
            &connection,
            plan,
            fingerprints,
            embedder,
            notes,
            backfill_hook,
            &mut on_progress,
        )?;
        // A TRUNCATE checkpoint can advance other readers' data_version even
        // when the transaction made no changes.
        if applied.changed {
            checkpoint(&connection)?;
        }
        let summary = summarize(&connection, target)?;
        shrink_memory(&connection)?;
        connection.close().map_err(|(_, e)| database_error(e))?;

        if let Some(staged) = staged {
            remove_sidecars(&staged.0)?;
            self.prepare_destination()?;
            fs::rename(&staged.0, self.path)
                .map_err(|e| format!("publish {}: {e}", self.path.display()))?;
        }
        write_status_file(self.path, applied.indexed_at, &summary)?;
        Ok((summary, applied.changed))
    }

    fn prepare_destination(&self) -> Result<(), String> {
        if let Some(version) = self.version {
            // Do not create or switch an unverified target into WAL mode.
            let old = open_connection(self.path, OpenFlags::SQLITE_OPEN_READ_WRITE)
                .map_err(|e| e.to_string())?;
            old.execute_batch("PRAGMA locking_mode=EXCLUSIVE;")
                .map_err(database_error)?;
            if checked_version(&old).map_err(|e| e.to_string())? != version {
                return Err("SESSIONGRAPH_BUSY: index changed during rebuild".to_owned());
            }
            checkpoint(&old)?;
            // Leaving WAL requires SQLite's exclusive database lock, including
            // against readers that do not participate in the advisory lock.
            let mode: String = old
                .query_row("PRAGMA journal_mode=DELETE", [], |r| r.get(0))
                .map_err(database_error)?;
            if !mode.eq_ignore_ascii_case("delete") {
                return Err(format!(
                    "SESSIONGRAPH_BUSY: cannot leave journal mode {mode}"
                ));
            }
            old.execute_batch("BEGIN EXCLUSIVE; COMMIT;")
                .map_err(database_error)?;
            old.close().map_err(|(_, e)| database_error(e))?;
        } else if self.path.try_exists().map_err(|e| e.to_string())? {
            return Err("SESSIONGRAPH_BUSY: index appeared during rebuild".to_owned());
        }
        remove_sidecars(self.path)?;
        // The advisory lock serializes cooperating writers. Fail closed if an
        // external connection has already recreated a sidecar after close.
        for suffix in SIDECARS {
            if with_suffix(self.path, suffix)
                .try_exists()
                .map_err(|e| e.to_string())?
            {
                return Err(format!(
                    "SESSIONGRAPH_BUSY: {suffix} reappeared before publish"
                ));
            }
        }
        Ok(())
    }
}

fn open_writer(path: &Path, create: bool) -> Result<Connection, String> {
    crate::ensure_safe_index_path(path, None).map_err(|error| error.to_string())?;
    let mut flags = OpenFlags::SQLITE_OPEN_READ_WRITE;
    if create {
        flags |= OpenFlags::SQLITE_OPEN_CREATE;
    }
    let connection = open_connection(path, flags).map_err(|e| e.to_string())?;
    if !create && checked_version(&connection).map_err(|e| e.to_string())? != SCHEMA_VERSION {
        return Err("index requires a rebuild before maintenance".to_owned());
    }
    let mode: String = connection
        .query_row("PRAGMA journal_mode=WAL", [], |r| r.get(0))
        .map_err(database_error)?;
    if !mode.eq_ignore_ascii_case("wal") {
        return Err(format!("cannot enable WAL (journal mode {mode})"));
    }
    connection
        .execute_batch("PRAGMA synchronous=NORMAL;")
        .map_err(database_error)?;
    Ok(connection)
}

pub(crate) fn read_meta_value(connection: &Connection, key: &str) -> Option<String> {
    connection
        .query_row(
            "SELECT value FROM meta WHERE key = ?1",
            params![key],
            |row| row.get(0),
        )
        .optional()
        .ok()?
}

pub(crate) fn has_table_column(connection: &Connection, table: &str, column: &str) -> bool {
    let sql = format!("PRAGMA table_info({table})");
    let Ok(mut stmt) = connection.prepare(&sql) else {
        return false;
    };
    let Ok(rows) = stmt.query_map([], |row| row.get::<_, String>(1)) else {
        return false;
    };
    for row in rows.flatten() {
        if row == column {
            return true;
        }
    }
    false
}

fn read_existing_meta_value(connection: &Connection, key: &str) -> Option<String> {
    connection
        .query_row(
            "SELECT value FROM existing.meta WHERE key = ?1",
            params![key],
            |row| row.get(0),
        )
        .optional()
        .ok()?
}

fn create_schema(connection: &Connection) -> Result<(), String> {
    for statement in SCHEMA_STATEMENTS {
        connection
            .execute_batch(statement)
            .map_err(database_error)?;
    }
    // Early v7 triggers indexed archived notes. Replace them and remove stale
    // postings once, inside the same transaction as the incremental index.
    let old_triggers: bool = connection
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type='trigger'
             AND tbl_name='memory_notes' AND name IN ('memory_notes_ai','memory_notes_au'))",
            [],
            |row| row.get(0),
        )
        .map_err(database_error)?;
    if old_triggers {
        connection
            .execute_batch(
                "DROP TRIGGER IF EXISTS memory_notes_ai;
                 DROP TRIGGER IF EXISTS memory_notes_au;
                 DELETE FROM memory_notes_fts WHERE rowid IN
                   (SELECT rowid FROM memory_notes WHERE archived=1);",
            )
            .map_err(database_error)?;
    }
    Ok(())
}

fn checkpoint(connection: &Connection) -> Result<(), String> {
    // The pragma can succeed as a SQL statement while reporting SQLITE_BUSY
    // in its first result column. Never discard that row.
    let (busy, frames, copied): (i64, i64, i64) = connection
        .query_row("PRAGMA main.wal_checkpoint(TRUNCATE)", [], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?))
        })
        .map_err(database_error)?;
    if busy != 0 || frames != copied {
        return Err(format!(
            "SESSIONGRAPH_BUSY: WAL checkpoint ({copied}/{frames} frames)"
        ));
    }
    Ok(())
}

/// SQLite quick-check diagnostics. A healthy index returns just "ok".
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QuickCheckResult {
    pub ok: bool,
    pub messages: Vec<String>,
}

pub fn db_quick_check(index_path: &Path) -> Result<QuickCheckResult, String> {
    let _reader = reader_lock(index_path).map_err(|e| e.to_string())?;
    // Check the version read-only before opening a non-creating handle. SQLite
    // 3.46 skips CHECK constraints on read-only handles. query_only prevents
    // writes while still letting the checker inspect those constraints.
    let _probe = open_existing(index_path).map_err(|e| e.to_string())?;
    let connection = open_connection(index_path, OpenFlags::SQLITE_OPEN_READ_WRITE)
        .map_err(|e| e.to_string())?;
    if connection
        .is_readonly(rusqlite::DatabaseName::Main)
        .map_err(database_error)?
    {
        return Err("full quick_check requires write access to the index".to_owned());
    }
    connection
        .execute_batch("PRAGMA query_only=ON")
        .map_err(database_error)?;
    let mut stmt = connection
        .prepare("PRAGMA quick_check")
        .map_err(database_error)?;
    let messages = stmt
        .query_map([], |r| r.get::<_, String>(0))
        .map_err(database_error)?
        .collect::<rusqlite::Result<Vec<_>>>()
        .map_err(database_error)?;
    Ok(QuickCheckResult {
        ok: messages == ["ok"],
        messages,
    })
}

fn compact(connection: &Connection) -> Result<(), String> {
    checkpoint(connection)?;
    connection.execute_batch("VACUUM").map_err(database_error)?;
    checkpoint(connection)
}

/// Compact an existing v7 index. A busy checkpoint is always an error.
pub fn vacuum_and_checkpoint(index_path: &Path) -> Result<(), String> {
    let writer = WriterLock::acquire(index_path).map_err(|e| e.to_string())?;
    let _publish = writer.publish_lock()?;
    let connection = open_writer(index_path, false)?;
    compact(&connection)
}

/// Remove sessions last active strictly before cutoff_ms, their dependent rows,
/// and independently expired observations. Keep notes and registered workspaces.
/// Deletions commit before VACUUM, which SQLite requires outside a transaction.
pub fn prune_older_than(index_path: &Path, cutoff_ms: i64) -> Result<PruneStats, String> {
    let writer = WriterLock::acquire(index_path).map_err(|e| e.to_string())?;
    let _publish = writer.publish_lock()?;
    let mut connection = open_writer(index_path, false)?;
    checkpoint(&connection)?;
    let tx = connection
        .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
        .map_err(database_error)?;
    let ids = tx
        .prepare("SELECT id FROM session WHERE last_at < ?1")
        .map_err(database_error)?
        .query_map([cutoff_ms], |row| row.get::<_, String>(0))
        .map_err(database_error)?
        .collect::<rusqlite::Result<Vec<_>>>()
        .map_err(database_error)?;
    let mut stats = delete_sessions(&tx, &ids)?;
    stats.observations += tx
        .execute(
            "DELETE FROM observations WHERE created_at_ms < ?1",
            [cutoff_ms],
        )
        .map_err(database_error)?;
    // Cache keys include indexed_at, even for engines in other processes.
    let previous = read_meta_value(&tx, META_INDEXED_AT)
        .and_then(|s| s.parse::<i64>().ok())
        .unwrap_or(0);
    let indexed_at = crate::now_millis().max(previous.saturating_add(1));
    tx.execute(
        "INSERT OR REPLACE INTO meta(key, value) VALUES (?1, ?2)",
        params![META_INDEXED_AT, indexed_at.to_string()],
    )
    .map_err(database_error)?;
    tx.commit().map_err(database_error)?;
    compact(&connection).map_err(|e| format!("{e} (prune committed before compaction)"))?;
    let summary = summarize(&connection, index_path)?;
    write_status_file(index_path, indexed_at, &summary)?;
    Ok(stats)
}

/// Release SQLite's page/lookaside caches to keep steady-state RSS low.
pub fn shrink_memory(connection: &Connection) -> Result<(), String> {
    connection
        .execute_batch("PRAGMA shrink_memory;")
        .map_err(|error| format!("shrink_memory: {error}"))
}

#[derive(Clone, Copy)]
struct NotePlan<'a> {
    copy_v7: bool,
    vault: Option<&'a VaultSnapshot>,
}

fn attach_existing(connection: &Connection, path: &Path) -> Result<(), String> {
    connection
        .execute("ATTACH DATABASE ?1 AS existing", [path.to_string_lossy()])
        .map_err(database_error)?;
    Ok(())
}

struct AppliedPlan {
    _vault_guard: Option<File>,
    indexed_at: i64,
    changed: bool,
}

fn write_all<F>(
    connection: &Connection,
    plan: &WritePlan<'_>,
    fingerprints: &Fingerprints,
    embedder: &dyn LocalEmbedder,
    notes: NotePlan<'_>,
    backfill_hook: Option<DigestBackfillHook<'_>>,
    on_progress: &mut F,
) -> Result<AppliedPlan, String>
where
    F: FnMut(usize, usize, usize, &IndexedSession),
{
    if notes.copy_v7 && plan.preserve_existing {
        attach_existing(connection, plan.index_path)?;
    }

    let outcome = apply_plan(
        connection,
        plan,
        fingerprints,
        embedder,
        notes,
        backfill_hook,
        on_progress,
    );
    if outcome.is_err() {
        let _ = connection.execute_batch("ROLLBACK;");
        let _ = connection.execute_batch("DETACH DATABASE existing;");
    } else if notes.copy_v7 {
        connection
            .execute_batch("DETACH DATABASE existing;")
            .map_err(database_error)?;
    }
    outcome
}

/// Counts for the rows removed by a retention pass, excluding mirrored FTS rows.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct PruneStats {
    pub sessions: usize,
    pub entries: usize,
    pub digests: usize,
    pub session_files: usize,
    pub observations: usize,
}

const DELETE_BATCH_SIZE: usize = 256;

fn delete_sessions(connection: &Connection, ids: &[String]) -> Result<PruneStats, String> {
    let mut stats = PruneStats::default();
    for batch in ids.chunks(DELETE_BATCH_SIZE) {
        let args = std::iter::repeat_n("?", batch.len())
            .collect::<Vec<_>>()
            .join(",");
        let delete = |sql: String| {
            connection
                .execute(&sql, params_from_iter(batch))
                .map_err(database_error)
        };
        // The FTS rowids are the integer primary keys of the content tables.
        for (fts, table) in [("entry_fts", "entry"), ("digest_fts", "session_digest")] {
            delete(format!(
                "DELETE FROM {fts} WHERE rowid IN
                (SELECT id FROM {table} WHERE session_id IN ({args}))"
            ))?;
        }
        stats.entries += delete(format!("DELETE FROM entry WHERE session_id IN ({args})"))?;
        stats.digests += delete(format!(
            "DELETE FROM session_digest WHERE session_id IN ({args})"
        ))?;
        stats.session_files += delete(format!(
            "DELETE FROM session_file WHERE session_id IN ({args})"
        ))?;
        stats.observations += delete(format!(
            "DELETE FROM observations WHERE session_id IN ({args})"
        ))?;
        delete(format!(
            "DELETE FROM meta WHERE key IN
            (SELECT 'fileset:' || id FROM session WHERE id IN ({args}))"
        ))?;
        stats.sessions += delete(format!("DELETE FROM session WHERE id IN ({args})"))?;
    }
    Ok(stats)
}

fn refresh_workspaces(connection: &Connection, plan: &WritePlan<'_>) -> rusqlite::Result<()> {
    if plan.workspace_sources.is_empty() && plan.workspaces.is_empty() {
        return Ok(());
    }
    // Merge duplicate discoveries using the same last-name and max-time rules
    // as the upsert. Complete sources replace old rows, partial scans preserve absent rows.
    let mut incoming = HashMap::new();
    for ws in plan.workspaces {
        let workspace = ws.workspace.trim();
        if !workspace.is_empty() {
            let (name, updated) = incoming
                .entry((ws.source, workspace))
                .or_insert((None, ws.updated_at));
            *name = ws.name.as_deref().or(*name);
            *updated = ws.updated_at.max(*updated);
        }
    }
    let mut existing = connection
        .prepare("SELECT workspace, name, updated_at FROM workspace_registry WHERE source = ?1")?;
    let mut delete = connection
        .prepare("DELETE FROM workspace_registry WHERE source = ?1 AND workspace = ?2")?;
    for &source in plan.workspace_sources {
        let mut stale = Vec::new();
        let mut rows = existing.query([source])?;
        while let Some(row) = rows.next()? {
            let workspace: String = row.get(0)?;
            let name: Option<String> = row.get(1)?;
            let updated: i64 = row.get(2)?;
            if incoming.get(&(source, workspace.as_str())) != Some(&(name.as_deref(), updated)) {
                stale.push(workspace);
            }
        }
        for workspace in stale {
            delete.execute(params![source, workspace])?;
        }
    }
    let mut upsert = connection.prepare(
        "INSERT INTO workspace_registry (source, workspace, name, updated_at)
             VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT(source, workspace) DO UPDATE SET
               name = COALESCE(excluded.name, workspace_registry.name),
               updated_at = MAX(workspace_registry.updated_at, excluded.updated_at)
             WHERE (excluded.name IS NOT NULL AND excluded.name IS NOT workspace_registry.name)
                OR excluded.updated_at > workspace_registry.updated_at",
    )?;
    for ((source, workspace), (name, updated)) in incoming {
        upsert.execute(params![source, workspace, name, updated])?;
    }
    Ok(())
}

fn apply_plan<F>(
    connection: &Connection,
    plan: &WritePlan<'_>,
    fingerprints: &Fingerprints,
    embedder: &dyn LocalEmbedder,
    notes: NotePlan<'_>,
    backfill_hook: Option<DigestBackfillHook<'_>>,
    on_progress: &mut F,
) -> Result<AppliedPlan, String>
where
    F: FnMut(usize, usize, usize, &IndexedSession),
{
    connection
        .execute_batch("BEGIN IMMEDIATE;")
        .map_err(database_error)?;
    let changes_before = connection.total_changes();

    let preserve = notes.copy_v7 && plan.preserve_existing;
    let stored_model_id = if preserve {
        read_existing_meta_value(connection, META_EMBEDDER_MODEL_ID)
    } else if !plan.force {
        read_meta_value(connection, META_EMBEDDER_MODEL_ID)
    } else {
        None
    };
    let stored_dim = if preserve {
        read_existing_meta_value(connection, META_EMBEDDER_DIM)
            .and_then(|s| s.parse::<usize>().ok())
    } else if !plan.force {
        read_meta_value(connection, META_EMBEDDER_DIM).and_then(|s| s.parse::<usize>().ok())
    } else {
        None
    };

    create_schema(connection)?;

    if preserve {
        copy_existing(connection)?;
    }

    // Resolve both identities before deleting anything. This also handles a
    // rename and a change of session id in the same batch without order effects.
    let source_keys: Vec<_> = plan
        .sessions
        .iter()
        .map(|item| session_key(item.source, &item.source_path))
        .collect();
    let mut ids: HashSet<String> = plan.removed.iter().cloned().collect();
    {
        let mut lookup = connection
            .prepare("SELECT id FROM session WHERE id = ?1 OR source_key = ?2")
            .map_err(database_error)?;
        for (item, key) in plan.sessions.iter().zip(&source_keys) {
            if key.is_empty() {
                return Err("session source path is empty".to_owned());
            }
            let rows = lookup
                .query_map(params![item.session.id, key], |row| row.get::<_, String>(0))
                .map_err(database_error)?;
            for row in rows {
                ids.insert(row.map_err(database_error)?);
            }
        }
    }
    delete_sessions(connection, &ids.into_iter().collect::<Vec<_>>())?;

    let mut insert_session = connection
        .prepare(
            "INSERT INTO session
              (id, source, workspace, title, created_at, last_at, parent_session, origin, agent_preset,
               turns, entries, source_path, source_mtime, source_size, source_key)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15)",
        )
        .map_err(database_error)?;
    let mut insert_entry = connection
        .prepare(
            "INSERT INTO entry (session_id, seq, time, turn, kind, text, clipped, raw_seq)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
        )
        .map_err(database_error)?;
    let mut insert_fts = connection
        .prepare("INSERT INTO entry_fts (rowid, tokens) VALUES (?1, ?2)")
        .map_err(database_error)?;
    let mut insert_session_file = connection
        .prepare(
            "INSERT INTO session_file (path, session_id, source, workspace, tool_name, count, last_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
             ON CONFLICT(path, session_id, tool_name) DO UPDATE SET
               count = session_file.count + excluded.count,
               last_at = MAX(session_file.last_at, excluded.last_at)",
        )
        .map_err(database_error)?;
    let mut inserts = ChunkInserts::prepare(connection, INSERT_OBSERVATION)?;

    let total_sessions = plan.sessions.len();
    let mut entries_written = 0usize;
    for (idx, item) in plan.sessions.iter().enumerate() {
        let redacted_title = item.session.title.as_deref().map(redact::redact_owned);
        insert_session
            .execute(params![
                item.session.id,
                item.source,
                item.session.cwd,
                redacted_title,
                item.session.created_at,
                item.session.last_at,
                item.session.parent_session,
                item.session.origin,
                item.session.agent_preset,
                item.session.turns,
                item.session.entries.len() as i64,
                item.source_path,
                item.mtime,
                item.size,
                source_keys[idx],
            ])
            .map_err(database_error)?;

        // Keep the complete file-set digest in the same transaction as the parsed rows.
        if let Some(digest) = fingerprints.get(&source_keys[idx]) {
            connection
                .execute(
                    "INSERT OR REPLACE INTO meta(key, value) VALUES ('fileset:' || ?1, ?2)",
                    params![item.session.id, digest],
                )
                .map_err(database_error)?;
        }

        let mut prev_db_seq: Option<i64> = None;
        let mut session_files: HashMap<(String, String), (i64, i64)> = HashMap::new();
        let mut digest_entries: Vec<ParsedEntry> = Vec::with_capacity(item.session.entries.len());

        // Stable-sort entries by original seq so appended title entries (seq=0) keep seq=0
        // instead of being bumped to max_seq+1 at the end of the session.
        let mut ordered_entries: Vec<&ParsedEntry> = item.session.entries.iter().collect();
        ordered_entries.sort_by_key(|e| e.seq);

        for entry in ordered_entries {
            let raw_seq = entry.seq;
            let db_seq = match prev_db_seq {
                Some(prev) if raw_seq <= prev => prev + 1,
                _ => raw_seq,
            };
            prev_db_seq = Some(db_seq);

            let redacted_text = redact::redact_text(&entry.text);
            insert_entry
                .execute(params![
                    item.session.id,
                    db_seq,
                    entry.time,
                    entry.turn,
                    entry.kind,
                    redacted_text.as_ref(),
                    if entry.clipped { 1 } else { 0 },
                    raw_seq,
                ])
                .map_err(database_error)?;
            let fts_text = build_entry_fts_text(entry.kind, redacted_text.as_ref());
            insert_fts
                .execute(params![
                    connection.last_insert_rowid(),
                    tokenize::joined(&fts_text),
                ])
                .map_err(database_error)?;

            if entry.kind == "tool" {
                let (tool_name, paths) = extract_touched_paths(&entry.text);
                let tool_key = tool_name.trim().to_owned();
                for raw_path in paths {
                    if is_virtual_device_path(&raw_path) {
                        continue;
                    }
                    session_files
                        .entry((raw_path, tool_key.clone()))
                        .and_modify(|(cnt, last_at)| {
                            *cnt += 1;
                            if entry.time > *last_at {
                                *last_at = entry.time;
                            }
                        })
                        .or_insert((1, entry.time));
                }
            }

            digest_entries.push(ParsedEntry {
                seq: db_seq,
                time: entry.time,
                turn: entry.turn,
                kind: entry.kind,
                text: redacted_text.into_owned(),
                clipped: entry.clipped,
            });
        }

        for ((path, tool_name), (count, last_at)) in session_files {
            insert_session_file
                .execute(params![
                    path,
                    item.session.id,
                    item.source,
                    item.session.cwd,
                    tool_name,
                    count,
                    last_at,
                ])
                .map_err(database_error)?;
        }

        let chunks = extract_session_digests_with_workspace(
            redacted_title.as_deref(),
            &item.session.cwd,
            &digest_entries,
        );
        insert_digest_chunks(
            connection,
            &mut inserts,
            embedder,
            DigestInsertMeta {
                source: item.source,
                session_id: &item.session.id,
                workspace: &item.session.cwd,
                title: redacted_title.as_deref(),
            },
            chunks,
        )?;

        entries_written += item.session.entries.len();
        on_progress(idx + 1, total_sessions, entries_written, item);
    }

    drop(insert_session_file);
    // Defer upgrading an old v7 until an unscoped write. A full rebuild already
    // produced all observations. Never repopulate independently pruned rows.
    if !plan.preserve_existing
        && read_meta_value(connection, META_OBSERVATIONS_BACKFILLED).is_none()
    {
        if !plan.force {
            backfill_observations(connection, &mut inserts.observation)?;
        }
        connection
            .execute(
                "INSERT INTO meta (key, value) VALUES (?1, '1')",
                [META_OBSERVATIONS_BACKFILLED],
            )
            .map_err(database_error)?;
    }
    drop(inserts);

    let pending_backfill = sessions_missing_digests_with_entries(connection)?;
    if !pending_backfill.is_empty() {
        if let Some(hook) = backfill_hook {
            hook(connection, &pending_backfill)?;
        }
        backfill_missing_digests(connection, embedder, &pending_backfill)?;
    }

    // Detect embedder model_id / dim drift and batch re-embed all digests to avoid mixed vectors.
    let active_model_id = embedder.model_id();
    let active_dim = embedder.dim();
    let need_full_reembed =
        stored_model_id.as_deref() != Some(active_model_id) || stored_dim != Some(active_dim);
    if need_full_reembed && (!plan.force || preserve) {
        reembed_all_digest_vectors(connection, embedder)?;
    } else {
        backfill_missing_digest_vectors(connection, embedder)?;
    }

    refresh_workspaces(connection, plan).map_err(database_error)?;

    // Even a full session rebuild must retain other vaults and unmanaged
    // notes. Attach late on a full rebuild so progress callbacks run without
    // holding a SQLite write lock on the live database.
    if notes.copy_v7 {
        if !preserve {
            attach_existing(connection, plan.index_path)?;
            if plan.force {
                copy_live_sessions(connection)?;
            }
        }
        // A NULL pattern matches no vault. With a complete snapshot, let
        // Markdown populate its own rows directly, rebuilding FTS only once.
        let pattern = notes.vault.map(VaultSnapshot::owner_pattern);
        connection
            .execute(
                &format!(
                    "INSERT INTO memory_notes SELECT n.* FROM existing.memory_notes n
                 WHERE NOT EXISTS (SELECT 1 FROM existing.meta m WHERE {OWNED_VAULT_NOTE})"
                ),
                [&pattern],
            )
            .map_err(database_error)?;
        connection
            .execute(
                "INSERT INTO meta SELECT * FROM existing.meta
             WHERE key GLOB 'vault:v1:*' AND (?1 IS NULL OR key NOT GLOB ?1)",
                [&pattern],
            )
            .map_err(database_error)?;
    }
    if let Some(snapshot) = notes.vault {
        snapshot.apply(connection)?;
    }

    let mut upsert_meta = connection
        .prepare(
            "INSERT INTO meta (key, value) VALUES (?1, ?2)
             ON CONFLICT(key) DO UPDATE SET value = excluded.value
             WHERE meta.value IS NOT excluded.value",
        )
        .map_err(database_error)?;
    for (key, value) in [
        (META_SCHEMA_VERSION, SCHEMA_VERSION.to_string()),
        (META_DISCOVERED, plan.discovered.to_string()),
        (META_FAILED, plan.failed.to_string()),
        (META_EMBEDDER_MODEL_ID, active_model_id.to_owned()),
        (META_EMBEDDER_DIM, active_dim.to_string()),
    ] {
        upsert_meta
            .execute(params![key, value])
            .map_err(database_error)?;
    }

    // Even an empty session plan can repair missing vectors or reconcile vault
    // notes. Count actual writes before touching the generation itself.
    let previous = if notes.copy_v7 {
        read_existing_meta_value(connection, META_INDEXED_AT)
    } else {
        read_meta_value(connection, META_INDEXED_AT)
    }
    .and_then(|value| value.parse::<i64>().ok());
    let changed = plan.force
        || !plan.sessions.is_empty()
        || !plan.removed.is_empty()
        || connection.total_changes() != changes_before
        || previous.is_none();
    let indexed_at = match previous {
        Some(stamp) if !changed => stamp,
        Some(stamp) => plan.indexed_at.max(stamp.saturating_add(1)),
        None => plan.indexed_at,
    };
    if changed {
        upsert_meta
            .execute(params![META_INDEXED_AT, indexed_at.to_string()])
            .map_err(database_error)?;
    }
    let guard = match notes.vault {
        Some(snapshot) => snapshot.verify()?,
        None => None,
    };
    connection
        .execute_batch("COMMIT;")
        .map_err(database_error)?;
    Ok(AppliedPlan {
        _vault_guard: guard,
        indexed_at,
        changed,
    })
}

fn copy_live_sessions(connection: &Connection) -> Result<(), String> {
    let like_pattern = format!("{LIVE_SOURCE_PREFIX}%");
    let live_ids: Vec<String> = {
        let mut stmt = connection
            .prepare(
                "SELECT s.id FROM existing.session s
                 WHERE s.source_path LIKE ?1
                   AND s.id NOT IN (SELECT id FROM session)
                   AND s.source_key NOT IN (SELECT source_key FROM session)",
            )
            .map_err(database_error)?;
        let rows = stmt
            .query_map([&like_pattern], |row| row.get::<_, String>(0))
            .map_err(database_error)?;
        rows.collect::<Result<Vec<_>, _>>()
            .map_err(database_error)?
    };
    if live_ids.is_empty() {
        return Ok(());
    }

    let mut insert_session = connection
        .prepare(
            "INSERT INTO session
               (id, source, source_key, workspace, title, created_at, last_at,
                parent_session, origin, agent_preset, turns, entries,
                source_path, source_mtime, source_size)
             SELECT id, source, source_key, workspace, title, created_at, last_at,
                    parent_session, origin, agent_preset, turns, entries,
                    source_path, source_mtime, source_size
             FROM existing.session WHERE id = ?1",
        )
        .map_err(database_error)?;
    let mut select_entries = connection
        .prepare(
            "SELECT seq, time, turn, kind, text, clipped, raw_seq
             FROM existing.entry WHERE session_id = ?1 ORDER BY id ASC",
        )
        .map_err(database_error)?;
    let mut insert_entry = connection
        .prepare(
            "INSERT INTO entry (session_id, seq, time, turn, kind, text, clipped, raw_seq)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
        )
        .map_err(database_error)?;
    let mut insert_entry_fts = connection
        .prepare("INSERT INTO entry_fts (rowid, tokens) VALUES (?1, ?2)")
        .map_err(database_error)?;
    let mut insert_session_file = connection
        .prepare(
            "INSERT OR IGNORE INTO session_file
               (path, session_id, source, workspace, tool_name, count, last_at)
             SELECT path, session_id, source, workspace, tool_name, count, last_at
             FROM existing.session_file WHERE session_id = ?1",
        )
        .map_err(database_error)?;
    let mut select_digests = connection
        .prepare(
            "SELECT source, session_id, chunk_idx, workspace, title,
                    start_seq, end_seq, start_turn, end_turn, start_time, end_time,
                    intent, conclusion, errors, files_json, digest_text, vec_blob
             FROM existing.session_digest WHERE session_id = ?1 ORDER BY id ASC",
        )
        .map_err(database_error)?;
    let mut insert_digest = connection
        .prepare(
            "INSERT INTO session_digest
               (source, session_id, chunk_idx, workspace, title,
                start_seq, end_seq, start_turn, end_turn, start_time, end_time,
                intent, conclusion, errors, files_json, digest_text, vec_blob)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17)",
        )
        .map_err(database_error)?;
    let mut insert_digest_fts = connection
        .prepare("INSERT INTO digest_fts (rowid, tokens) VALUES (?1, ?2)")
        .map_err(database_error)?;
    let mut insert_observations = connection
        .prepare(
            "INSERT OR IGNORE INTO observations
               (id, session_id, source, workspace, obs_type, title, subtitle, narrative,
                facts_json, concepts_json, files_read_json, files_modified_json,
                evidence_seq_start, evidence_seq_end, embedder_model_id,
                embedding_dim, embedding_i8, created_at_ms)
             SELECT id, session_id, source, workspace, obs_type, title, subtitle, narrative,
                    facts_json, concepts_json, files_read_json, files_modified_json,
                    evidence_seq_start, evidence_seq_end, embedder_model_id,
                    embedding_dim, embedding_i8, created_at_ms
             FROM existing.observations WHERE session_id = ?1",
        )
        .map_err(database_error)?;

    for sid in &live_ids {
        insert_session.execute([sid]).map_err(database_error)?;
        let entries = select_entries
            .query_map([sid], |row| {
                Ok((
                    row.get::<_, i64>(0)?,
                    row.get::<_, i64>(1)?,
                    row.get::<_, Option<i64>>(2)?,
                    row.get::<_, String>(3)?,
                    row.get::<_, String>(4)?,
                    row.get::<_, i64>(5)?,
                    row.get::<_, Option<i64>>(6)?,
                ))
            })
            .map_err(database_error)?
            .collect::<Result<Vec<_>, _>>()
            .map_err(database_error)?;
        for (seq, time, turn, kind, text, clipped, raw_seq) in entries {
            insert_entry
                .execute(params![sid, seq, time, turn, kind, text, clipped, raw_seq])
                .map_err(database_error)?;
            let rowid = connection.last_insert_rowid();
            let fts_text = build_entry_fts_text(&kind, &text);
            insert_entry_fts
                .execute(params![rowid, tokenize::joined(&fts_text)])
                .map_err(database_error)?;
        }
        insert_session_file.execute([sid]).map_err(database_error)?;

        let digests = select_digests
            .query_map([sid], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, i64>(2)?,
                    row.get::<_, String>(3)?,
                    row.get::<_, Option<String>>(4)?,
                    row.get::<_, i64>(5)?,
                    row.get::<_, i64>(6)?,
                    row.get::<_, Option<i64>>(7)?,
                    row.get::<_, Option<i64>>(8)?,
                    row.get::<_, i64>(9)?,
                    row.get::<_, i64>(10)?,
                    row.get::<_, String>(11)?,
                    row.get::<_, String>(12)?,
                    row.get::<_, String>(13)?,
                    row.get::<_, String>(14)?,
                    row.get::<_, String>(15)?,
                    row.get::<_, Vec<u8>>(16)?,
                ))
            })
            .map_err(database_error)?
            .collect::<Result<Vec<_>, _>>()
            .map_err(database_error)?;
        for (
            source,
            session_id,
            chunk_idx,
            workspace,
            title,
            start_seq,
            end_seq,
            start_turn,
            end_turn,
            start_time,
            end_time,
            intent,
            conclusion,
            errors,
            files_json,
            digest_text,
            vec_blob,
        ) in digests
        {
            insert_digest
                .execute(params![
                    source,
                    session_id,
                    chunk_idx,
                    workspace,
                    title,
                    start_seq,
                    end_seq,
                    start_turn,
                    end_turn,
                    start_time,
                    end_time,
                    intent,
                    conclusion,
                    errors,
                    files_json,
                    digest_text,
                    vec_blob
                ])
                .map_err(database_error)?;
            let rowid = connection.last_insert_rowid();
            let files: Vec<String> = serde_json::from_str(&files_json).unwrap_or_default();
            let fts_source = build_fts_source_text(
                title.as_deref(),
                &intent,
                &conclusion,
                &errors,
                &files,
                &digest_text,
            );
            insert_digest_fts
                .execute(params![rowid, tokenize::joined(&fts_source)])
                .map_err(database_error)?;
        }
        insert_observations.execute([sid]).map_err(database_error)?;
    }
    Ok(())
}

fn copy_existing(connection: &Connection) -> Result<(), String> {
    // Only a scoped force rebuild of another v7 database reaches here.
    // The triggers recreate observation FTS rows with their new rowids.
    connection
        .execute(
            "INSERT INTO meta SELECT * FROM existing.meta WHERE key=?1",
            [META_OBSERVATIONS_BACKFILLED],
        )
        .map_err(database_error)?;
    connection
        .execute_batch(
            "INSERT INTO session SELECT * FROM existing.session;
         INSERT INTO meta SELECT * FROM existing.meta WHERE key GLOB 'fileset:*';
         INSERT INTO entry SELECT * FROM existing.entry;
         INSERT INTO session_file SELECT * FROM existing.session_file;
         INSERT INTO workspace_registry SELECT * FROM existing.workspace_registry;
         INSERT INTO session_digest SELECT * FROM existing.session_digest;
         INSERT INTO observations SELECT * FROM existing.observations;",
        )
        .map_err(database_error)?;
    {
        // SQLite FTS5 contentless tables (`content = ''`) return NULL for `tokens`,
        // so rebuild `entry_fts` from `entry` rather than selecting from `existing.entry_fts`.
        let mut entry_stmt = connection
            .prepare("SELECT id, kind, text FROM entry ORDER BY id ASC")
            .map_err(database_error)?;
        let mut insert_entry_fts = connection
            .prepare("INSERT INTO entry_fts (rowid, tokens) VALUES (?1, ?2)")
            .map_err(database_error)?;
        let entry_rows = entry_stmt
            .query_map([], |row| {
                Ok((
                    row.get::<_, i64>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                ))
            })
            .map_err(database_error)?;
        for row in entry_rows {
            let (id, kind, text) = row.map_err(database_error)?;
            let fts_text = build_entry_fts_text(&kind, &text);
            insert_entry_fts
                .execute(params![id, tokenize::joined(&fts_text)])
                .map_err(database_error)?;
        }
    }
    {
        let mut stmt = connection
            .prepare(
                "SELECT id, title, intent, conclusion, errors, files_json, digest_text
                       FROM session_digest",
            )
            .map_err(database_error)?;
        let mut insert_digest_fts = connection
            .prepare("INSERT INTO digest_fts (rowid, tokens) VALUES (?1, ?2)")
            .map_err(database_error)?;
        let rows = stmt
            .query_map([], |row| {
                Ok((
                    row.get::<_, i64>(0)?,
                    row.get::<_, Option<String>>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, String>(3)?,
                    row.get::<_, String>(4)?,
                    row.get::<_, String>(5)?,
                    row.get::<_, String>(6)?,
                ))
            })
            .map_err(database_error)?;
        for row in rows {
            let (id, title, intent, conclusion, errors, files_json, digest_text) =
                row.map_err(database_error)?;
            let files: Vec<String> = serde_json::from_str(&files_json).unwrap_or_default();
            let fts_source = build_fts_source_text(
                title.as_deref(),
                &intent,
                &conclusion,
                &errors,
                &files,
                &digest_text,
            );
            insert_digest_fts
                .execute(params![id, tokenize::joined(&fts_source)])
                .map_err(database_error)?;
        }
    }
    Ok(())
}

struct DigestInsertMeta<'a> {
    source: &'a str,
    session_id: &'a str,
    workspace: &'a str,
    title: Option<&'a str>,
}

struct ChunkInserts<'a> {
    digest: rusqlite::Statement<'a>,
    digest_fts: rusqlite::Statement<'a>,
    observation: rusqlite::Statement<'a>,
}

impl<'a> ChunkInserts<'a> {
    fn prepare(connection: &'a Connection, observation_sql: &str) -> Result<Self, String> {
        let insert_digest = connection
            .prepare(
                "INSERT INTO session_digest (
                    source, session_id, chunk_idx, workspace, title,
                    start_seq, end_seq, start_turn, end_turn, start_time, end_time,
                    intent, conclusion, errors, files_json, digest_text, vec_blob, vec_norm
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18)",
            )
            .map_err(database_error)?;
        let insert_digest_fts = connection
            .prepare("INSERT INTO digest_fts (rowid, tokens) VALUES (?1, ?2)")
            .map_err(database_error)?;

        Ok(Self {
            digest: insert_digest,
            digest_fts: insert_digest_fts,
            observation: connection
                .prepare(observation_sql)
                .map_err(database_error)?,
        })
    }
}

const INSERT_OBSERVATION: &str = "INSERT INTO observations (
    id, session_id, source, workspace, obs_type, title, subtitle, narrative,
    facts_json, files_read_json, evidence_seq_start, evidence_seq_end, created_at_ms
) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13)";

fn insert_observation(
    statement: &mut rusqlite::Statement<'_>,
    meta: &DigestInsertMeta<'_>,
    mut chunk: SessionDigestChunk,
) -> Result<(), String> {
    // Session IDs are globally unique. Keep the final numeric chunk index unambiguous.
    let id = format!("sg:v1:{}:{}", meta.session_id, chunk.chunk_idx);
    // The extractor knows referenced paths, but cannot establish which were modified.
    let files = std::mem::take(&mut chunk.files_json);
    let obs = observation_from_chunk(chunk);
    let facts = if obs.errors.is_empty() {
        None
    } else {
        Some(json!([obs.errors]).to_string())
    };
    statement
        .execute(params![
            id,
            meta.session_id,
            meta.source,
            meta.workspace,
            obs.obs_type.as_str(),
            obs.title,
            obs.summary,
            obs.detail,
            facts.as_deref().unwrap_or("[]"),
            files,
            obs.start_seq,
            obs.end_seq,
            obs.end_time,
        ])
        .map_err(database_error)?;
    Ok(())
}

// Early v7 stored the redacted digest but had no observation producer. Stream
// missing chunks, without loading entry bodies or recomputing vector embeddings.
fn backfill_observations(
    connection: &Connection,
    insert: &mut rusqlite::Statement<'_>,
) -> Result<(), String> {
    let mut select = connection
        .prepare(
            "SELECT source, session_id, workspace, chunk_idx, start_seq, end_seq,
                start_turn, end_turn, start_time, end_time, intent, conclusion,
                errors, files_json, digest_text
           FROM session_digest d
          WHERE NOT EXISTS (SELECT 1 FROM observations o
              WHERE o.id = 'sg:v1:' || d.session_id || ':' || d.chunk_idx)",
        )
        .map_err(database_error)?;
    let rows = select
        .query_map([], |row| {
            let files_json: String = row.get(13)?;
            let files = serde_json::from_str(&files_json).map_err(|e| {
                rusqlite::Error::FromSqlConversionFailure(
                    13,
                    rusqlite::types::Type::Text,
                    Box::new(e),
                )
            })?;
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
                SessionDigestChunk {
                    chunk_idx: row.get(3)?,
                    start_seq: row.get(4)?,
                    end_seq: row.get(5)?,
                    start_turn: row.get(6)?,
                    end_turn: row.get(7)?,
                    start_time: row.get(8)?,
                    end_time: row.get(9)?,
                    intent: row.get(10)?,
                    conclusion: row.get(11)?,
                    errors: row.get(12)?,
                    files,
                    files_json,
                    digest_text: row.get(14)?,
                    // Only used to index and embed digests.
                    fts_source_text: String::new(),
                },
            ))
        })
        .map_err(database_error)?;
    for row in rows {
        let (source, session_id, workspace, chunk) = row.map_err(database_error)?;
        insert_observation(
            insert,
            &DigestInsertMeta {
                source: &source,
                session_id: &session_id,
                workspace: &workspace,
                title: None,
            },
            chunk,
        )?;
    }
    Ok(())
}

fn insert_digest_chunks(
    connection: &Connection,
    inserts: &mut ChunkInserts<'_>,
    embedder: &dyn LocalEmbedder,
    meta: DigestInsertMeta<'_>,
    chunks: Vec<SessionDigestChunk>,
) -> Result<(), String> {
    for chunk in chunks {
        let embed_source = if chunk.fts_source_text.trim().is_empty() {
            chunk.digest_text.as_str()
        } else {
            chunk.fts_source_text.as_str()
        };
        let embedding = embedder.embed(embed_source);
        let (vec_blob, vec_norm) = quantize_i8(&embedding);
        inserts
            .digest
            .execute(params![
                meta.source,
                meta.session_id,
                chunk.chunk_idx,
                meta.workspace,
                meta.title,
                chunk.start_seq,
                chunk.end_seq,
                chunk.start_turn,
                chunk.end_turn,
                chunk.start_time,
                chunk.end_time,
                chunk.intent,
                chunk.conclusion,
                chunk.errors,
                chunk.files_json,
                chunk.digest_text,
                &vec_blob[..],
                vec_norm,
            ])
            .map_err(database_error)?;
        inserts
            .digest_fts
            .execute(params![
                connection.last_insert_rowid(),
                tokenize::joined(&chunk.fts_source_text),
            ])
            .map_err(database_error)?;
        // The digest FTS insert must consume last_insert_rowid() first.
        insert_observation(&mut inserts.observation, &meta, chunk)?;
    }
    Ok(())
}

struct StoredEntryRow {
    seq: i64,
    time: i64,
    turn: Option<i64>,
    kind: String,
    text: String,
}

struct StoredSessionMeta {
    source: String,
    workspace: String,
    title: Option<String>,
}

const BACKFILL_BATCH_SIZE: usize = 64;

fn backfill_missing_digests(
    connection: &Connection,
    embedder: &dyn LocalEmbedder,
    session_ids: &[String],
) -> Result<(), String> {
    if session_ids.is_empty() {
        return Ok(());
    }

    // Digest-only damage can leave an intact observation for the same chunk.
    let mut inserts = ChunkInserts::prepare(
        connection,
        &format!("{INSERT_OBSERVATION} ON CONFLICT(id) DO NOTHING"),
    )?;

    for batch in session_ids.chunks(BACKFILL_BATCH_SIZE) {
        let placeholders = (1..=batch.len())
            .map(|i| format!("?{i}"))
            .collect::<Vec<_>>()
            .join(", ");

        let meta_sql = format!(
            "SELECT id, source, workspace, title FROM session WHERE id IN ({placeholders})"
        );
        let mut meta_stmt = connection.prepare(&meta_sql).map_err(database_error)?;
        let meta_rows = meta_stmt
            .query_map(rusqlite::params_from_iter(batch.iter()), |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    StoredSessionMeta {
                        source: row.get(1)?,
                        workspace: row.get(2)?,
                        title: row.get(3)?,
                    },
                ))
            })
            .map_err(database_error)?;
        let mut meta_map: HashMap<String, StoredSessionMeta> = HashMap::with_capacity(batch.len());
        for row in meta_rows {
            let (id, meta) = row.map_err(database_error)?;
            meta_map.insert(id, meta);
        }

        let entries_sql = format!(
            "SELECT session_id, seq, time, turn, kind, text
               FROM entry
              WHERE session_id IN ({placeholders})
              ORDER BY session_id ASC, seq ASC, id ASC"
        );
        let mut entries_stmt = connection.prepare(&entries_sql).map_err(database_error)?;
        let entry_rows = entries_stmt
            .query_map(rusqlite::params_from_iter(batch.iter()), |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    StoredEntryRow {
                        seq: row.get(1)?,
                        time: row.get(2)?,
                        turn: row.get(3)?,
                        kind: row.get(4)?,
                        text: row.get(5)?,
                    },
                ))
            })
            .map_err(database_error)?;

        let mut current_sid: Option<String> = None;
        let mut current_entries: Vec<StoredEntryRow> = Vec::new();

        for row in entry_rows {
            let (sid, entry_row) = row.map_err(database_error)?;
            if current_sid.as_deref() != Some(sid.as_str()) {
                if let Some(prev_sid) = current_sid.take()
                    && let Some(meta) = meta_map.get(&prev_sid)
                {
                    flush_backfill_session(
                        connection,
                        &mut inserts,
                        embedder,
                        &prev_sid,
                        meta,
                        &current_entries,
                    )?;
                }
                current_entries.clear();
                current_sid = Some(sid);
            }
            current_entries.push(entry_row);
        }

        if let Some(last_sid) = current_sid.take()
            && let Some(meta) = meta_map.get(&last_sid)
        {
            flush_backfill_session(
                connection,
                &mut inserts,
                embedder,
                &last_sid,
                meta,
                &current_entries,
            )?;
        }
    }

    Ok(())
}

fn reembed_all_digest_vectors(
    connection: &Connection,
    embedder: &dyn LocalEmbedder,
) -> Result<(), String> {
    if embedder.dim() == 0 {
        return Ok(());
    }
    let mut select_stmt = connection
        .prepare(
            "SELECT id, title, intent, conclusion, errors, files_json, digest_text
               FROM session_digest
              WHERE id > ?1
              ORDER BY id ASC
              LIMIT ?2",
        )
        .map_err(database_error)?;
    let mut update_stmt = connection
        .prepare("UPDATE session_digest SET vec_blob = ?1, vec_norm = ?2 WHERE id = ?3")
        .map_err(database_error)?;

    let mut last_id = 0i64;
    loop {
        let rows = select_stmt
            .query_map(params![last_id, BACKFILL_BATCH_SIZE as i64], |row| {
                Ok((
                    row.get::<_, i64>(0)?,
                    row.get::<_, Option<String>>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, String>(3)?,
                    row.get::<_, String>(4)?,
                    row.get::<_, String>(5)?,
                    row.get::<_, String>(6)?,
                ))
            })
            .map_err(database_error)?;

        let mut batch = Vec::new();
        for row in rows {
            batch.push(row.map_err(database_error)?);
        }
        if batch.is_empty() {
            break;
        }

        for (id, title, intent, conclusion, errors, files_json, digest_text) in batch {
            last_id = id;
            let files: Vec<String> = serde_json::from_str(&files_json).unwrap_or_default();
            let mut source = build_fts_source_text(
                title.as_deref(),
                &intent,
                &conclusion,
                &errors,
                &files,
                &digest_text,
            );
            if source.trim().is_empty() {
                source = digest_text;
            }
            let embedding = embedder.embed(&source);
            let (vec_blob, vec_norm) = quantize_i8(&embedding);
            update_stmt
                .execute(params![&vec_blob[..], vec_norm, id])
                .map_err(database_error)?;
        }
    }

    Ok(())
}

fn backfill_missing_digest_vectors(
    connection: &Connection,
    embedder: &dyn LocalEmbedder,
) -> Result<(), String> {
    if embedder.dim() == 0 {
        return Ok(());
    }
    let mut select_stmt = connection
        .prepare(
            "SELECT id, title, intent, conclusion, errors, files_json, digest_text
               FROM session_digest
              WHERE length(vec_blob) = 0
              ORDER BY id ASC
              LIMIT ?1",
        )
        .map_err(database_error)?;
    let mut update_stmt = connection
        .prepare("UPDATE session_digest SET vec_blob = ?1, vec_norm = ?2 WHERE id = ?3")
        .map_err(database_error)?;

    loop {
        let rows = select_stmt
            .query_map(params![BACKFILL_BATCH_SIZE as i64], |row| {
                Ok((
                    row.get::<_, i64>(0)?,
                    row.get::<_, Option<String>>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, String>(3)?,
                    row.get::<_, String>(4)?,
                    row.get::<_, String>(5)?,
                    row.get::<_, String>(6)?,
                ))
            })
            .map_err(database_error)?;

        let mut batch = Vec::new();
        for row in rows {
            batch.push(row.map_err(database_error)?);
        }
        if batch.is_empty() {
            break;
        }

        for (id, title, intent, conclusion, errors, files_json, digest_text) in batch {
            let files: Vec<String> = serde_json::from_str(&files_json).unwrap_or_default();
            let mut source = build_fts_source_text(
                title.as_deref(),
                &intent,
                &conclusion,
                &errors,
                &files,
                &digest_text,
            );
            if source.trim().is_empty() {
                source = digest_text;
            }
            let embedding = embedder.embed(&source);
            let (vec_blob, vec_norm) = quantize_i8(&embedding);
            update_stmt
                .execute(params![&vec_blob[..], vec_norm, id])
                .map_err(database_error)?;
        }
    }

    Ok(())
}

fn flush_backfill_session(
    connection: &Connection,
    inserts: &mut ChunkInserts<'_>,
    embedder: &dyn LocalEmbedder,
    session_id: &str,
    meta: &StoredSessionMeta,
    rows: &[StoredEntryRow],
) -> Result<(), String> {
    if rows.is_empty() {
        return Ok(());
    }
    let redacted_texts: Vec<String> = rows.iter().map(|r| redact::redact_owned(&r.text)).collect();
    let redacted_title = meta.title.as_deref().map(redact::redact_owned);
    let inputs: Vec<DigestInputEntry<'_>> = rows
        .iter()
        .zip(redacted_texts.iter())
        .map(|(r, text)| DigestInputEntry {
            seq: r.seq,
            time: r.time,
            turn: r.turn,
            kind: &r.kind,
            text: text.as_str(),
        })
        .collect();
    let chunks = extract_digests_from_entries_with_workspace(
        redacted_title.as_deref(),
        &meta.workspace,
        &inputs,
    );
    insert_digest_chunks(
        connection,
        inserts,
        embedder,
        DigestInsertMeta {
            source: &meta.source,
            session_id,
            workspace: &meta.workspace,
            title: redacted_title.as_deref(),
        },
        chunks,
    )
}

fn summarize(connection: &Connection, path: &Path) -> Result<WriteSummary, String> {
    let sessions = count(connection, "SELECT COUNT(*) FROM session")?;
    let entries = count(connection, "SELECT COUNT(*) FROM entry")?;
    let digests = count(connection, "SELECT COUNT(*) FROM session_digest")?;
    let workspaces = count(
        connection,
        "SELECT COUNT(DISTINCT workspace) FROM (
            SELECT workspace FROM session WHERE trim(workspace) != ''
            UNION
            SELECT workspace FROM workspace_registry WHERE trim(workspace) != ''
        )",
    )?;
    let bytes = fs::metadata(path)
        .map_err(|error| format!("stat {}: {error}", path.display()))?
        .len() as i64;
    Ok(WriteSummary {
        entries,
        digests,
        sessions,
        workspaces,
        bytes,
    })
}

fn count(connection: &Connection, sql: &str) -> Result<i64, String> {
    connection
        .query_row(sql, [], |row| row.get(0))
        .map_err(database_error)
}

fn write_status_file(
    index_path: &Path,
    indexed_at: i64,
    summary: &WriteSummary,
) -> Result<(), String> {
    let status_path = with_suffix(index_path, ".status.json");
    let temporary_path = with_suffix(&status_path, ".tmp");
    let document = json!({
        "schemaVersion": SCHEMA_VERSION,
        "indexedAt": indexed_at,
        "sessions": summary.sessions,
        "entries": summary.entries,
        "digests": summary.digests,
        "workspaces": summary.workspaces,
        "bytes": summary.bytes,
    });
    let mut body =
        serde_json::to_string(&document).map_err(|error| format!("status json: {error}"))?;
    body.push('\n');
    fs::write(&temporary_path, body)
        .map_err(|error| format!("write {}: {error}", temporary_path.display()))?;
    fs::rename(&temporary_path, &status_path)
        .map_err(|error| format!("rename {}: {error}", status_path.display()))
}

struct StagedIndex(PathBuf);

impl StagedIndex {
    fn new(path: &Path) -> Result<Self, String> {
        let temp = with_suffix(path, ".tmp");
        remove_sidecars(&temp)?;
        remove_if_present(&temp)?;
        Ok(Self(temp))
    }
}

impl Drop for StagedIndex {
    fn drop(&mut self) {
        let _ = remove_sidecars(&self.0);
        let _ = remove_if_present(&self.0);
    }
}

fn with_suffix(path: &Path, suffix: &str) -> PathBuf {
    let mut owned = path.as_os_str().to_os_string();
    owned.push(suffix);
    PathBuf::from(owned)
}

fn remove_if_present(path: &Path) -> Result<(), String> {
    match fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(()),
        Err(e) => Err(format!("remove {}: {e}", path.display())),
    }
}

const SIDECARS: [&str; 3] = ["-wal", "-shm", "-journal"];

fn remove_sidecars(path: &Path) -> Result<(), String> {
    for suffix in SIDECARS {
        remove_if_present(&with_suffix(path, suffix))?;
    }
    Ok(())
}

fn database_error(error: rusqlite::Error) -> String {
    if matches!(
        error.sqlite_error_code(),
        Some(rusqlite::ErrorCode::DatabaseBusy | rusqlite::ErrorCode::DatabaseLocked)
    ) {
        IndexState::Busy(error.to_string()).to_string()
    } else {
        error.to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{IndexRequest, SessionGraphConfig, SessionGraphEngine, SessionGraphQuery};
    use rusqlite::config::DbConfig;
    use tempfile::TempDir;

    #[derive(Clone, Default)]
    struct Warnings(std::sync::Arc<std::sync::Mutex<Vec<String>>>);

    impl tracing::Subscriber for Warnings {
        fn enabled(&self, meta: &tracing::Metadata<'_>) -> bool {
            *meta.level() == tracing::Level::WARN
        }
        fn event(&self, event: &tracing::Event<'_>) {
            let mut fields = String::new();
            event.record(
                &mut |field: &tracing::field::Field, value: &dyn std::fmt::Debug| {
                    fields.push_str(&format!("{}={value:?} ", field.name()));
                },
            );
            self.0.lock().unwrap().push(fields);
        }
        fn new_span(&self, _: &tracing::span::Attributes<'_>) -> tracing::span::Id {
            tracing::span::Id::from_u64(1)
        }
        fn record(&self, _: &tracing::span::Id, _: &tracing::span::Record<'_>) {}
        fn record_follows_from(&self, _: &tracing::span::Id, _: &tracing::span::Id) {}
        fn enter(&self, _: &tracing::span::Id) {}
        fn exit(&self, _: &tracing::span::Id) {}
    }

    #[test]
    fn vault_case_collision_keeps_first_warns_and_verifies_skipped_files() {
        use crate::vault::{MemoryMetadata, MemoryScope, MemoryType};
        let dir = TempDir::new().unwrap();
        let vault = MemoryVault::new(dir.path()).unwrap();
        let meta = MemoryMetadata::new(
            "Foo",
            "Garden",
            MemoryScope::Global,
            None::<String>,
            MemoryType::Project,
            1,
        );
        let first = vault.save(&meta, "peppermint", None).unwrap();
        // Two real files for verify() even on a case-insensitive volume.
        let mut second_meta = meta;
        second_meta.id = "standby".into();
        let mut second = vault.save(&second_meta, "cinnamon", None).unwrap();
        let actual_path = second.path.clone();
        second.path = first.path.with_file_name("foo.md");
        second.metadata.id = "foo".into();
        let warnings = Warnings::default();
        let mut snapshot = tracing::subscriber::with_default(warnings.clone(), || {
            VaultSnapshot::from_notes(vault.clone(), vec![first.clone(), second.clone()])
        })
        .unwrap();
        assert_eq!(snapshot.notes.len(), 1);
        assert_eq!(snapshot.notes.values().next().unwrap(), &first);
        assert_eq!(snapshot.skipped_notes, [second.clone()]);
        let logs = warnings.0.lock().unwrap();
        assert_eq!(logs.len(), 1);
        for text in ["kept_path", "Foo.md", "skipped_path", "foo.md", "case"] {
            assert!(logs[0].contains(text), "{}", logs[0]);
        }
        assert!(!logs[0].contains("peppermint") && !logs[0].contains("cinnamon"));

        drop(logs);

        // Only the first note is applied, including on repeated sync.
        let db = Connection::open_in_memory().unwrap();
        create_schema(&db).unwrap();
        snapshot.apply(&db).unwrap();
        snapshot.apply(&db).unwrap();
        assert_eq!(count(&db, "SELECT count(*) FROM memory_notes").unwrap(), 1);
        assert_eq!(hits(&db, "memory_notes_fts", "peppermint"), 1);
        assert_eq!(hits(&db, "memory_notes_fts", "cinnamon"), 0);
        let promoted = VaultSnapshot::from_notes(vault.clone(), vec![second.clone()]).unwrap();
        promoted.apply(&db).unwrap();
        assert_eq!(hits(&db, "memory_notes_fts", "peppermint"), 0);
        assert_eq!(hits(&db, "memory_notes_fts", "cinnamon"), 1);

        // Restore the real second path for membership and ETag checks.
        snapshot.skipped_notes[0].path = actual_path.clone();
        drop(snapshot.verify().unwrap());
        fs::write(actual_path, "changed").unwrap();
        assert!(snapshot.verify().unwrap_err().contains("vault changed"));

        let scoped = |key: &str| {
            let mut note = first.clone();
            note.metadata.scope = MemoryScope::Workspace;
            note.metadata.scope_key = Some(key.into());
            note.path = vault
                .root()
                .join("workspaces")
                .join(key)
                .join("project/Foo.md");
            note
        };
        let merged =
            VaultSnapshot::from_notes(vault.clone(), vec![scoped("Repo"), scoped("repo")]).unwrap();
        assert_eq!(merged.skipped_notes, [scoped("repo")]);
        let mut different_type = second;
        different_type.metadata.memory_type = MemoryType::User;
        different_type.path = vault.root().join("global/user/foo.md");
        assert!(VaultSnapshot::from_notes(vault, vec![first, different_type]).is_err());
    }

    fn plan(path: &Path) -> WritePlan<'_> {
        WritePlan {
            index_path: path,
            force: false,
            preserve_existing: false,
            sessions: &[],
            removed: &[],
            workspaces: &[],
            workspace_sources: &[],
            discovered: 0,
            failed: 0,
            indexed_at: 100,
        }
    }

    fn new_index(dir: &TempDir) -> PathBuf {
        let path = dir.path().join("index.db");
        assert_eq!(index_state(&path), IndexState::NotFound);
        write_index(&plan(&path)).unwrap();
        assert_eq!(index_state(&path), IndexState::Valid);
        path
    }

    fn hits(db: &Connection, table: &str, term: &str) -> i64 {
        db.query_row(
            &format!("SELECT count(*) FROM {table} WHERE {table} MATCH ?1"),
            [term],
            |row| row.get(0),
        )
        .unwrap()
    }

    #[test]
    fn incremental_vault_index_only_advances_generation_for_real_changes() {
        use crate::vault::{MemoryMetadata, MemoryScope, MemoryType};
        let dir = TempDir::new().unwrap();
        let path = new_index(&dir);
        let engine = SessionGraphEngine::new(SessionGraphConfig::isolated(&path));
        let vault = MemoryVault::new(dir.path().join("memory")).unwrap();
        let meta = MemoryMetadata::new(
            "one",
            "topic",
            MemoryScope::Global,
            None::<String>,
            MemoryType::Project,
            1,
        );
        let note = vault.save(&meta, "original", None).unwrap();
        let index = || {
            let report = engine
                .index_with_vault(IndexRequest::default(), Some(vault.root()), |_| {})
                .unwrap();
            assert!(report.failed.is_empty());
            let db = open_existing(&path).unwrap().0;
            read_meta_value(&db, META_INDEXED_AT)
                .unwrap()
                .parse::<i64>()
                .unwrap()
        };
        let reader = reader_lock(&path).unwrap().unwrap();
        for result in [
            sync_vault(&path, vault.root()),
            vacuum_and_checkpoint(&path),
            prune_older_than(&path, 0).map(|_| ()),
        ] {
            assert!(result.unwrap_err().starts_with("SESSIONGRAPH_BUSY"));
        }
        drop(reader);
        let added = index();
        assert!(added > 100);
        assert_eq!(index(), added);
        fs::remove_file(note.path).unwrap();
        let removed = index();
        assert!(removed > added);
        assert_eq!(index(), removed);
    }

    #[test]
    fn external_edit_during_session_write_never_publishes_a_stale_snapshot() {
        use crate::vault::{MemoryMetadata, MemoryScope, MemoryType};
        let dir = TempDir::new().unwrap();
        let path = new_index(&dir);
        let vault = MemoryVault::new(dir.path().join("memory")).unwrap();
        let meta = MemoryMetadata::new(
            "one",
            "topic",
            MemoryScope::Global,
            None::<String>,
            MemoryType::Project,
            1,
        );
        let note = vault.save(&meta, "retained", None).unwrap();
        sync_vault(&path, vault.root()).unwrap();
        let bytes = fs::read(&note.path).unwrap();
        for (force, restore_missing) in [(false, true), (true, true), (false, false), (true, false)]
        {
            if restore_missing {
                fs::remove_file(&note.path).unwrap();
            } else {
                fs::write(&note.path, &bytes).unwrap();
            }
            let writer = WriterLock::acquire(&path).unwrap();
            let snapshot = VaultSnapshot::read(vault.root()).unwrap().unwrap();
            let items = [session("s1", "ws/s1", 1)];
            let result = writer.write(
                &WritePlan {
                    force,
                    sessions: &items,
                    ..plan(&path)
                },
                &HashMap::new(),
                &HashedCharNgramEmbedder::default(),
                Some(&snapshot),
                None,
                |_, _, _, _| {
                    // A callback may itself need the vault writer. Check
                    // availability without risking an unbounded test wait.
                    let lock = File::options()
                        .write(true)
                        .open(vault.root().join(".vault.lock"))
                        .unwrap();
                    lock.try_lock().unwrap();
                    drop(lock);
                    // An external editor does not honor the advisory vault lock.
                    let edit = if restore_missing {
                        bytes.clone()
                    } else {
                        // Equal length and unchanged membership require an ETag check.
                        String::from_utf8(bytes.clone())
                            .unwrap()
                            .replace("retained", "modified")
                            .into_bytes()
                    };
                    fs::write(&note.path, edit).unwrap();
                },
            );
            assert!(result.unwrap_err().contains("vault changed"));
            let db = open_writer(&path, false).unwrap();
            assert_eq!(hits(&db, "memory_notes_fts", "retained"), 1);
            assert_eq!(count(&db, "SELECT count(*) FROM session").unwrap(), 0);
        }
    }

    #[test]
    fn v7_triggers_sync_both_full_text_indexes_and_validate_types() {
        let tmp = TempDir::new().unwrap();
        let path = new_index(&tmp);
        let db = open_writer(&path, false).unwrap();
        assert_eq!(read_schema_version(&db), Some(7));
        db.execute_batch(
            "INSERT INTO observations(id, session_id, source, workspace, obs_type, title, created_at_ms)
               VALUES ('o', 's', 'dsh', '/ws', 'decision', 'original', 1);
             INSERT INTO memory_notes(id, scope, scope_key, note_type, body, updated_at_ms)
               VALUES ('n', 'workspace', '/ws', 'project', 'original', 1);"
        ).unwrap();
        for table in ["observations_fts", "memory_notes_fts"] {
            assert_eq!(hits(&db, table, "original"), 1);
        }
        for sql in [
            "UPDATE observations SET obs_type='unknown'",
            "UPDATE memory_notes SET scope='unknown'",
            "UPDATE memory_notes SET note_type='unknown'",
            "UPDATE memory_notes SET archived=2",
        ] {
            assert!(db.execute(sql, []).is_err());
        }
        db.execute_batch(
            "UPDATE observations SET title='revised';
             UPDATE memory_notes SET body='revised';",
        )
        .unwrap();
        for table in ["observations_fts", "memory_notes_fts"] {
            assert_eq!(hits(&db, table, "original"), 0);
            assert_eq!(hits(&db, table, "revised"), 1);
        }
        db.execute_batch("DELETE FROM observations; DELETE FROM memory_notes;")
            .unwrap();
        for table in ["observations_fts", "memory_notes_fts"] {
            assert_eq!(hits(&db, table, "revised"), 0);
        }
    }

    #[test]
    fn normalized_keys_and_entry_sequences_are_unique_and_lookups_use_indexes() {
        assert_eq!(
            normalize_source_key("ws/s1/"),
            normalize_source_key(r"ws\s1")
        );
        assert_eq!(normalize_source_key(r"\\?\C:\ws//s1\"), "c:/ws/s1");
        assert_eq!(
            normalize_source_key(r"\\?\UNC\host\share\a"),
            "//host/share/a"
        );
        assert_eq!(normalize_source_key("live://s1"), "live://s1");
        assert_eq!(normalize_source_key("C:/"), "c:/");
        let tmp = TempDir::new().unwrap();
        let path = new_index(&tmp);
        let db = open_writer(&path, false).unwrap();
        db.execute_batch(
            "INSERT INTO session(id, source, workspace, created_at, last_at, source_path, source_mtime, source_size)
               VALUES ('a','dsh','/ws',1,2,'C:\\ws\\s1',1,1);
             INSERT INTO entry(session_id, seq, time, kind, text) VALUES ('a',1,1,'user','first');"
        ).unwrap();
        assert!(db.execute(
            "INSERT INTO session(id, source, workspace, created_at, last_at, source_path, source_mtime, source_size, source_key)
               VALUES ('b','dsh','/ws',1,2,'c:/ws/s1',1,1,'c:/ws/s1')", []
        ).is_err());
        assert!(db.execute(
            "INSERT INTO entry(session_id, seq, time, kind, text) VALUES ('a',1,2,'user','again')", []
        ).is_err());
        let mut explain = db
            .prepare("EXPLAIN QUERY PLAN SELECT id FROM session WHERE id = ?1 OR source_key = ?2")
            .unwrap();
        let details = explain
            .query_map(["a", "c:/ws/s1"], |r| r.get::<_, String>(3))
            .unwrap()
            .collect::<rusqlite::Result<Vec<_>>>()
            .unwrap();
        assert_eq!(
            details
                .iter()
                .filter(|s| s.contains("SEARCH session"))
                .count(),
            2,
            "{details:?}"
        );
        assert_eq!(count(&db, "SELECT count(*) FROM sqlite_master WHERE type='index' AND name IN (
            'idx_session_parent','idx_session_timeline','idx_session_workspaces','idx_session_status','idx_vec_cache'
        )").unwrap(), 5);
    }

    #[test]
    fn writer_and_reader_set_busy_timeout_and_writer_uses_wal() {
        let tmp = TempDir::new().unwrap();
        let path = new_index(&tmp);
        for db in [
            open_writer(&path, false).unwrap(),
            open_existing(&path).unwrap().0,
        ] {
            assert_eq!(count(&db, "PRAGMA busy_timeout").unwrap(), 5000);
            let mode: String = db
                .query_row("PRAGMA journal_mode", [], |r| r.get(0))
                .unwrap();
            assert_eq!(mode, "wal");
        }
    }

    fn leave_wal(path: &Path, statements: &str) {
        let db = open_writer(path, false).unwrap();
        db.set_db_config(DbConfig::SQLITE_DBCONFIG_NO_CKPT_ON_CLOSE, true)
            .unwrap();
        db.execute_batch("PRAGMA wal_autocheckpoint=0;").unwrap();
        checkpoint(&db).unwrap();
        let before = fs::read(path).unwrap();
        db.execute_batch(statements).unwrap();
        db.close().unwrap();
        assert_eq!(fs::read(path).unwrap(), before, "main database changed");
        assert!(fs::metadata(with_suffix(path, "-wal")).unwrap().len() > 32);
        assert!(with_suffix(path, "-shm").exists());
    }

    #[test]
    fn force_rebuild_discards_real_uncheckpointed_wal_before_publish() {
        let tmp = TempDir::new().unwrap();
        let path = new_index(&tmp);
        leave_wal(
            &path,
            "CREATE TABLE old_only(value TEXT);
            INSERT INTO old_only VALUES ('old');
            UPDATE meta SET value='6' WHERE key='schema_version';",
        );
        assert_eq!(open_existing(&path).unwrap().1, 6);
        let mut rebuild = plan(&path);
        rebuild.force = true;
        write_index(&rebuild).unwrap();
        for suffix in ["-wal", "-shm", "-journal", ".tmp", ".tmp-wal", ".tmp-shm"] {
            assert!(!with_suffix(&path, suffix).exists(), "stale {suffix}");
        }
        let (db, version) = open_existing(&path).unwrap();
        assert_eq!(version, 7);
        assert_eq!(
            count(
                &db,
                "SELECT count(*) FROM sqlite_master WHERE name='old_only'"
            )
            .unwrap(),
            0
        );
        assert_eq!(count(&db, "SELECT count(*) FROM sqlite_master WHERE type='table' AND name IN
            ('meta','session','entry','entry_fts','session_file','workspace_registry','session_digest',
             'digest_fts','observations','observations_fts','memory_notes','memory_notes_fts')").unwrap(), 12);
        assert!(db_quick_check(&path).unwrap().ok);
    }

    #[test]
    fn future_version_in_wal_rejects_all_writes_and_queries_without_downgrade() {
        let tmp = TempDir::new().unwrap();
        let path = new_index(&tmp);
        leave_wal(
            &path,
            "UPDATE meta SET value='8' WHERE key='schema_version';",
        );
        let before = fs::read(&path).unwrap();
        let wal = with_suffix(&path, "-wal");
        let before_wal = fs::read(&wal).unwrap();
        assert_eq!(
            index_state(&path),
            IndexState::UnsupportedNewer {
                found: 8,
                supported: 7
            }
        );
        let engine = SessionGraphEngine::new(SessionGraphConfig::isolated(&path));
        let code = "SESSIONGRAPH_UNSUPPORTED_NEWER";
        for force in [false, true] {
            let err = engine
                .index(IndexRequest {
                    force,
                    ..Default::default()
                })
                .unwrap_err();
            assert_eq!(err.code(), code);
            assert!(err.to_string().starts_with(code));
            assert!(
                write_index(&WritePlan {
                    force,
                    ..plan(&path)
                })
                .unwrap_err()
                .contains(code)
            );
        }
        let req = SessionGraphQuery {
            operation: Some("status".to_owned()),
            ..Default::default()
        };
        assert_eq!(engine.query(req.clone()).unwrap_err().code(), code);
        assert_eq!(engine.hybrid_search(&req).unwrap_err().code(), code);
        assert!(prune_older_than(&path, 100).unwrap_err().contains(code));
        assert!(vacuum_and_checkpoint(&path).unwrap_err().contains(code));
        assert_eq!(fs::read(&path).unwrap(), before);
        assert_eq!(fs::read(&wal).unwrap(), before_wal);
        assert!(!with_suffix(&path, ".tmp").exists());
    }

    #[test]
    fn advisory_lock_allows_readers_during_planning_and_blocks_competing_writers() {
        let tmp = TempDir::new().unwrap();
        let path = new_index(&tmp);
        let lock = WriterLock::acquire(&path).unwrap();
        std::thread::scope(|scope| {
            scope
                .spawn(|| read_index_state_result(&path))
                .join()
                .unwrap()
                .unwrap();
        });
        assert!(with_suffix(&path, ".write.lock").is_file());
        let engine = SessionGraphEngine::new(SessionGraphConfig::isolated(&path));
        let err = engine
            .index(IndexRequest {
                force: true,
                ..Default::default()
            })
            .unwrap_err();
        assert_eq!(err.code(), "SESSIONGRAPH_BUSY");
        assert!(
            prune_older_than(&path, 10)
                .unwrap_err()
                .starts_with("SESSIONGRAPH_BUSY")
        );
        assert!(!with_suffix(&path, ".tmp").exists());
        drop(lock);
        assert_eq!(index_state(&path), IndexState::Valid);
        let reader = reader_lock(&path).unwrap().unwrap();
        let writer = WriterLock::acquire(&path).unwrap();
        assert!(writer.previous().unwrap().is_some());
        writer.fingerprints().unwrap();
        let publish = || {
            writer.write(
                &plan(&path),
                &HashMap::new(),
                &HashedCharNgramEmbedder::default(),
                None,
                None,
                |_, _, _, _| {},
            )
        };
        assert!(publish().unwrap_err().starts_with("SESSIONGRAPH_BUSY"));
        drop(reader);
        publish().unwrap();
        assert_eq!(index_state(&path), IndexState::Valid);
    }

    #[test]
    fn reader_lock_retries_until_brief_publication_finishes() {
        let tmp = TempDir::new().unwrap();
        let path = new_index(&tmp);
        let writer = WriterLock::acquire(&path).unwrap();
        let publish = writer.publish_lock().unwrap();
        std::thread::scope(|scope| {
            scope.spawn(move || {
                std::thread::sleep(Duration::from_millis(100));
                drop(publish);
            });
            read_index_state_result(&path).unwrap();
        });
    }

    #[test]
    fn reader_lock_returns_busy_after_bounded_wait() {
        let tmp = TempDir::new().unwrap();
        let path = new_index(&tmp);
        let writer = WriterLock::acquire(&path).unwrap();
        let _publish = writer.publish_lock().unwrap();
        let start = Instant::now();
        assert_eq!(
            reader_lock(&path).unwrap_err(),
            IndexState::Busy("index lock in use".to_owned())
        );
        assert!(start.elapsed() >= Duration::from_millis(500));
        assert!(start.elapsed() < Duration::from_secs(2));
    }

    #[test]
    fn pinned_wal_reader_prevents_compaction_and_force_publish() {
        let tmp = TempDir::new().unwrap();
        let path = new_index(&tmp);
        let writer = open_writer(&path, false).unwrap();
        writer
            .execute_batch("CREATE TABLE pinned(x INTEGER); INSERT INTO pinned VALUES (1)")
            .unwrap();
        let reader = open_existing(&path).unwrap().0;
        reader.execute_batch("BEGIN").unwrap();
        assert_eq!(count(&reader, "SELECT count(*) FROM pinned").unwrap(), 1);
        writer
            .execute_batch("INSERT INTO pinned VALUES (2)")
            .unwrap();
        writer.busy_timeout(Duration::ZERO).unwrap();
        assert!(
            compact(&writer)
                .unwrap_err()
                .starts_with("SESSIONGRAPH_BUSY")
        );
        let mut rebuild = plan(&path);
        rebuild.force = true;
        let error = write_index(&rebuild).unwrap_err();
        assert!(error.starts_with("SESSIONGRAPH_BUSY"), "{error}");
        assert!(!with_suffix(&path, ".tmp").exists());
        assert_eq!(count(&reader, "SELECT count(*) FROM pinned").unwrap(), 1);
        assert_eq!(count(&writer, "SELECT count(*) FROM pinned").unwrap(), 2);
        drop(reader);
        drop(writer);
        vacuum_and_checkpoint(&path).unwrap();
        assert!(db_quick_check(&path).unwrap().ok);
        write_index(&rebuild).unwrap();
    }

    #[test]
    fn sqlite_exclusive_lock_is_busy_not_absent_or_corrupt() {
        let tmp = TempDir::new().unwrap();
        let path = new_index(&tmp);
        let db = open_writer(&path, false).unwrap();
        db.execute_batch("PRAGMA journal_mode=DELETE; BEGIN EXCLUSIVE;")
            .unwrap();
        assert!(matches!(
            read_index_state_result(&path),
            Err(IndexState::Busy(_))
        ));
        db.execute_batch("ROLLBACK").unwrap();
        drop(db);
        assert_eq!(index_state(&path), IndexState::Valid);
    }

    fn session(id: &str, source_path: &str, last_at: i64) -> IndexedSession {
        IndexedSession {
            session: ParsedSession {
                id: id.to_owned(),
                cwd: "/ws".to_owned(),
                created_at: 1,
                last_at,
                title: None,
                parent_session: None,
                origin: None,
                agent_preset: None,
                turns: 1,
                entries: vec![ParsedEntry {
                    seq: 1,
                    time: last_at,
                    turn: Some(1),
                    kind: "user",
                    text: "stored conversation".to_owned(),
                    clipped: false,
                }],
            },
            source: "dsh",
            source_path: source_path.to_owned(),
            mtime: last_at,
            size: 1,
        }
    }

    #[test]
    fn old_versions_rebuild_atomically_even_for_direct_incremental_plans() {
        let tmp = TempDir::new().unwrap();
        for version in [3, 4, 5, 6] {
            let path = tmp.path().join(format!("old{version}.db"));
            let db = open_connection(
                &path,
                OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_CREATE,
            )
            .unwrap();
            db.execute_batch(
                "CREATE TABLE meta(key TEXT PRIMARY KEY, value TEXT);
                CREATE TABLE legacy(x INTEGER);",
            )
            .unwrap();
            db.execute("INSERT INTO meta VALUES ('schema_version', ?1)", [version])
                .unwrap();
            drop(db);
            let before = fs::read(&path).unwrap();
            let duplicates = [session("a", "ws/s1", 1), session("b", r"ws\s1", 2)];
            let invalid = WritePlan {
                sessions: &duplicates,
                ..plan(&path)
            };
            assert!(write_index(&invalid).is_err());
            assert_eq!(fs::read(&path).unwrap(), before);
            assert!(!with_suffix(&path, ".tmp").exists());
            let valid = WritePlan {
                sessions: &duplicates[..1],
                ..plan(&path)
            };
            write_index(&valid).unwrap();
            let (db, actual) = open_existing(&path).unwrap();
            assert_eq!(actual, SCHEMA_VERSION);
            assert_eq!(
                count(
                    &db,
                    "SELECT count(*) FROM sqlite_master WHERE name='legacy'"
                )
                .unwrap(),
                0
            );
        }
    }

    #[test]
    fn replace_by_key_removes_previous_id_and_its_fts_only() {
        let tmp = TempDir::new().unwrap();
        let path = new_index(&tmp);
        let items = [session("before", "ws/s1", 1), session("other", "ws/s2", 2)];
        write_index(&WritePlan {
            sessions: &items,
            ..plan(&path)
        })
        .unwrap();
        let update = [session("after", r"ws\s1", 3)];
        write_index(&WritePlan {
            sessions: &update,
            ..plan(&path)
        })
        .unwrap();
        let db = open_existing(&path).unwrap().0;
        assert_eq!(
            count(
                &db,
                "SELECT count(*) FROM session WHERE id IN ('after','other')"
            )
            .unwrap(),
            2
        );
        for table in ["entry", "session_digest"] {
            assert_eq!(
                count(
                    &db,
                    &format!("SELECT count(*) FROM {table} WHERE session_id='before'")
                )
                .unwrap(),
                0
            );
        }
        for table in ["entry_fts", "digest_fts"] {
            assert_eq!(hits(&db, table, "stored"), 2);
        }
    }

    #[test]
    fn prune_multiple_batches_cleans_dependencies_refreshes_status_and_keeps_boundary() {
        let tmp = TempDir::new().unwrap();
        let path = new_index(&tmp);
        let expired = DELETE_BATCH_SIZE + 1;
        let mut items: Vec<_> = (0..expired)
            .map(|i| session(&format!("s{i}"), &format!("ws/s{i}"), 9))
            .collect();
        items.push(session("retained", "ws/retained", 10));
        write_index(&WritePlan {
            sessions: &items,
            ..plan(&path)
        })
        .unwrap();
        {
            let db = open_writer(&path, false).unwrap();
            db.execute_batch(
                "INSERT INTO session_file(path, session_id, source, workspace, tool_name)
                    SELECT 'a.rs', id, source, workspace, 'read' FROM session;
                 INSERT INTO observations(id, session_id, source, workspace, obs_type, title, created_at_ms)
                    VALUES ('a','s0','dsh','/ws','feature','expired',11),
                           ('b','retained','dsh','/ws','change','expired',9),
                           ('c','retained','dsh','/ws','discovery','current',10);
                 INSERT INTO memory_notes(id, scope, scope_key, note_type, body, updated_at_ms)
                    VALUES ('n', 'global', '', 'reference', 'retained', 5);"
            ).unwrap();
        }
        let stats = prune_older_than(&path, 10).unwrap();
        assert_eq!(
            stats,
            PruneStats {
                sessions: expired,
                entries: expired,
                digests: expired,
                session_files: expired,
                observations: expired + 2,
            }
        );
        assert_eq!(prune_older_than(&path, 10).unwrap(), PruneStats::default());
        vacuum_and_checkpoint(&path).unwrap();
        let health = db_quick_check(&path).unwrap();
        assert!(health.ok);
        assert_eq!(health.messages, ["ok"]);
        let db = open_existing(&path).unwrap().0;
        for table in [
            "session",
            "entry",
            "session_digest",
            "session_file",
            "memory_notes",
        ] {
            assert_eq!(
                count(&db, &format!("SELECT count(*) FROM {table}")).unwrap(),
                1,
                "{table}"
            );
        }
        for table in ["entry_fts", "digest_fts"] {
            assert_eq!(hits(&db, table, "stored"), 1);
        }
        // One produced observation and one manually inserted at the cutoff.
        assert_eq!(count(&db, "SELECT count(*) FROM observations").unwrap(), 2);
        assert_eq!(hits(&db, "observations_fts", "stored"), 1);
        assert_eq!(hits(&db, "observations_fts", "expired"), 0);
        assert_eq!(hits(&db, "observations_fts", "current"), 1);
        assert_eq!(hits(&db, "memory_notes_fts", "retained"), 1);
        assert_eq!(
            count(
                &db,
                "SELECT count(*) FROM observations o JOIN observations_fts f
            ON o.rowid=f.rowid WHERE observations_fts MATCH 'current'"
            )
            .unwrap(),
            1
        );
        let status: serde_json::Value =
            serde_json::from_slice(&fs::read(with_suffix(&path, ".status.json")).unwrap()).unwrap();
        assert_eq!(status["sessions"], 1);
        assert_ne!(status["indexedAt"], 100);
    }

    #[test]
    fn unreadable_metadata_and_blocked_sidecar_cleanup_never_publish() {
        let tmp = TempDir::new().unwrap();
        let path = tmp.path().join("index.db");
        let journal = with_suffix(&path, "-journal");
        fs::create_dir(&journal).unwrap();
        let rebuild = WritePlan {
            force: true,
            ..plan(&path)
        };
        assert!(write_index(&rebuild).unwrap_err().contains("-journal"));
        assert!(!path.exists());
        assert!(!with_suffix(&path, ".tmp").exists());
        fs::remove_dir(&journal).unwrap();
        fs::write(&path, b"unreadable database").unwrap();
        assert!(matches!(index_state(&path), IndexState::Corrupt(_)));
        assert!(
            write_index(&rebuild)
                .unwrap_err()
                .starts_with("SESSIONGRAPH_CORRUPT")
        );
        assert_eq!(fs::read(&path).unwrap(), b"unreadable database");
    }

    #[test]
    fn quick_check_returns_diagnostics_for_constraint_violations() {
        let tmp = TempDir::new().unwrap();
        let path = new_index(&tmp);
        let db = open_writer(&path, false).unwrap();
        db.execute_batch(
            "PRAGMA ignore_check_constraints=ON;
             INSERT INTO memory_notes(id, scope, scope_key, note_type, updated_at_ms)
               VALUES ('n', 'unknown', '', 'user', 1);
             PRAGMA ignore_check_constraints=OFF;",
        )
        .unwrap();
        drop(db);
        let health = db_quick_check(&path).unwrap();
        assert!(!health.ok, "{health:?}");
        assert!(
            health
                .messages
                .iter()
                .any(|msg| msg.contains("memory_notes"))
        );
    }

    #[test]
    fn publish_rechecks_version_after_staging() {
        let tmp = TempDir::new().unwrap();
        let path = new_index(&tmp);
        let items = [session("s1", "ws/s1", 1)];
        let rebuild = WritePlan {
            force: true,
            sessions: &items,
            ..plan(&path)
        };
        let error = write_index_with_progress(&rebuild, |_, _, _, _| {
            // Simulate a client that does not use the advisory lock.
            let other = open_writer(&path, false).unwrap();
            other
                .execute("UPDATE meta SET value='8' WHERE key='schema_version'", [])
                .unwrap();
        })
        .unwrap_err();
        assert!(
            error.starts_with("SESSIONGRAPH_UNSUPPORTED_NEWER"),
            "{error}"
        );
        assert_eq!(
            index_state(&path),
            IndexState::UnsupportedNewer {
                found: 8,
                supported: 7
            }
        );
        assert!(!with_suffix(&path, ".tmp").exists());
    }
}
