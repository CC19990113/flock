//! Atomic SQLite index writer (force rebuild via `.tmp` + rename, or incremental transaction).

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};

use rusqlite::{params, Connection, OpenFlags, OptionalExtension};
use serde_json::json;

use crate::digest::{
    build_entry_fts_text, build_fts_source_text, extract_digests_from_entries_with_workspace,
    extract_session_digests_with_workspace, extract_touched_paths, is_virtual_device_path,
    DigestInputEntry, SessionDigestChunk,
};
use crate::embed::{quantize_i8, HashedCharNgramEmbedder, LocalEmbedder};
use crate::parse::{ParsedEntry, ParsedSession};
use crate::redact;
use crate::scan::DiscoveredWorkspace;
use crate::tokenize;

/// Current on-disk schema version.
pub const SCHEMA_VERSION: i64 = 6;
/// Oldest schema version supported for read-only queries and in-place migration.
pub const MIN_READABLE_SCHEMA_VERSION: i64 = 4;

pub(crate) fn is_supported_schema_version(version: i64) -> bool {
    matches!(version, MIN_READABLE_SCHEMA_VERSION..=SCHEMA_VERSION)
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
const META_DISCOVERED: &str = "discovered";
const META_FAILED: &str = "failed";

/// SQLite DDL statements in dependency order.
pub const SCHEMA_STATEMENTS: &[&str] = &[
    "CREATE TABLE IF NOT EXISTS meta (
     key TEXT PRIMARY KEY,
     value TEXT NOT NULL
   )",
    "CREATE TABLE IF NOT EXISTS session (
     id TEXT PRIMARY KEY,
     source TEXT NOT NULL,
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
    "CREATE INDEX IF NOT EXISTS idx_entry_session ON entry (session_id, seq)",
    "CREATE INDEX IF NOT EXISTS idx_session_last ON session (last_at DESC)",
    "CREATE INDEX IF NOT EXISTS idx_session_workspace ON session (workspace, last_at DESC)",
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
    "CREATE VIRTUAL TABLE IF NOT EXISTS digest_fts USING fts5(
     tokens,
     content = '',
     contentless_delete = 1,
     tokenize = 'unicode61 remove_diacritics 0'
   )",
];

/// What a previous index already holds for one source path.
#[derive(Debug, Clone)]
pub struct ExistingSession {
    pub id: String,
    pub source: String,
    pub workspace: String,
    pub source_path: String,
    pub mtime: i64,
    pub size: i64,
}

/// Previous index rows keyed by `source_path`.
pub type ExistingIndex = HashMap<String, ExistingSession>;

/// Snapshot of an existing index's schema version and indexed sessions.
#[derive(Debug, Clone)]
pub struct IndexState {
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

/// Optional callback invoked during v4 -> v5 in-place migration with pre-existing
/// session IDs that need digest backfill.
pub type DigestBackfillHook<'a> = &'a mut dyn FnMut(&Connection, &[String]) -> Result<(), String>;

pub(crate) fn read_schema_version(connection: &Connection) -> Option<i64> {
    let version: Option<String> = connection
        .query_row(
            "SELECT value FROM meta WHERE key = ?1",
            params![META_SCHEMA_VERSION],
            |row| row.get(0),
        )
        .optional()
        .ok()?;
    version.and_then(|value| value.parse::<i64>().ok())
}

/// Read existing state from `index_path` if readable and at a supported schema version (v4 or v5).
pub fn read_index_state(index_path: &Path) -> Option<IndexState> {
    let connection = Connection::open_with_flags(index_path, OpenFlags::SQLITE_OPEN_READ_ONLY).ok()?;
    let schema_version = read_schema_version(&connection)?;
    if !is_supported_schema_version(schema_version) {
        return None;
    }

    let mut statement = connection
        .prepare("SELECT id, source, workspace, source_path, source_mtime, source_size FROM session")
        .ok()?;
    let rows = statement
        .query_map([], |row| {
            Ok(ExistingSession {
                id: row.get(0)?,
                source: row.get(1)?,
                workspace: row.get(2)?,
                source_path: row.get(3)?,
                mtime: row.get(4)?,
                size: row.get(5)?,
            })
        })
        .ok()?;
    let mut sessions = ExistingIndex::new();
    for row in rows {
        let row = row.ok()?;
        sessions.insert(row.source_path.clone(), row);
    }
    Some(IndexState {
        schema_version,
        sessions,
    })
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

/// Execute `write_index` with an optional v4 -> v5 backfill hook and per-session progress callbacks.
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

/// Execute `write_index` with an explicit [`LocalEmbedder`], optional v4 -> v5 backfill hook,
/// and per-session progress callbacks.
pub fn write_index_with_embedder<F>(
    plan: &WritePlan<'_>,
    embedder: &dyn LocalEmbedder,
    backfill_hook: Option<DigestBackfillHook<'_>>,
    mut on_progress: F,
) -> Result<WriteSummary, String>
where
    F: FnMut(usize, usize, usize, &IndexedSession),
{
    crate::ensure_safe_index_path(plan.index_path, None).map_err(|error| error.to_string())?;

    if let Some(parent) = plan.index_path.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent)
            .map_err(|error| format!("create {}: {error}", parent.display()))?;
    }

    let target = if plan.force {
        temporary_path(plan.index_path)
    } else {
        plan.index_path.to_path_buf()
    };
    if plan.force {
        remove_database_files(&target);
    }
    let preserve = plan.force && plan.preserve_existing && plan.index_path.exists();

    let connection = open_writer(&target)?;
    let pre_existing_version = if !plan.force && target.exists() {
        read_schema_version(&connection)
    } else {
        None
    };
    let written = write_all(
        &connection,
        plan,
        embedder,
        preserve,
        pre_existing_version,
        backfill_hook,
        &mut on_progress,
    );
    if let Err(error) = written {
        let _ = connection.execute_batch("PRAGMA shrink_memory;");
        drop(connection);
        if plan.force {
            remove_database_files(&target);
        }
        return Err(error);
    }

    checkpoint(&connection)?;
    let summary = summarize(&connection, &target)?;
    shrink_memory(&connection)?;
    drop(connection);

    if plan.force {
        for suffix in ["-wal", "-shm"] {
            let _ = fs::remove_file(with_suffix(&target, suffix));
        }
        fs::rename(&target, plan.index_path).map_err(|error| {
            format!(
                "rename {} -> {}: {error}",
                target.display(),
                plan.index_path.display()
            )
        })?;
    }

    write_status_file(plan.index_path, plan.indexed_at, &summary)?;
    Ok(summary)
}

fn open_writer(path: &Path) -> Result<Connection, String> {
    crate::ensure_safe_index_path(path, None).map_err(|error| error.to_string())?;
    let connection =
        Connection::open(path).map_err(|error| format!("open {}: {error}", path.display()))?;
    connection
        .execute_batch("PRAGMA journal_mode=WAL; PRAGMA synchronous=NORMAL; PRAGMA busy_timeout=5000;")
        .map_err(|error| format!("pragma on {}: {error}", path.display()))?;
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

fn ensure_entry_raw_seq_column(connection: &Connection) -> Result<(), String> {
    if !has_table_column(connection, "entry", "raw_seq") {
        connection
            .execute_batch("ALTER TABLE entry ADD COLUMN raw_seq INTEGER;")
            .map_err(|error| format!("alter entry add raw_seq: {error}"))?;
    }
    Ok(())
}

fn existing_has_column(connection: &Connection, table: &str, column: &str) -> bool {
    let sql = format!("PRAGMA existing.table_info({table})");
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
            .map_err(|error| format!("schema: {error}"))?;
    }
    ensure_entry_raw_seq_column(connection)?;
    Ok(())
}

fn checkpoint(connection: &Connection) -> Result<(), String> {
    connection
        .execute_batch("PRAGMA wal_checkpoint(TRUNCATE);")
        .map_err(|error| format!("checkpoint: {error}"))
}

/// Release SQLite's page/lookaside caches to keep steady-state RSS low.
pub fn shrink_memory(connection: &Connection) -> Result<(), String> {
    connection
        .execute_batch("PRAGMA shrink_memory;")
        .map_err(|error| format!("shrink_memory: {error}"))
}

fn write_all<F>(
    connection: &Connection,
    plan: &WritePlan<'_>,
    embedder: &dyn LocalEmbedder,
    preserve: bool,
    pre_existing_version: Option<i64>,
    backfill_hook: Option<DigestBackfillHook<'_>>,
    on_progress: &mut F,
) -> Result<(), String>
where
    F: FnMut(usize, usize, usize, &IndexedSession),
{
    if preserve {
        let existing = plan.index_path.to_string_lossy().into_owned();
        connection
            .execute("ATTACH DATABASE ?1 AS existing", params![existing])
            .map_err(|error| format!("attach previous index: {error}"))?;
    }

    let outcome = apply_plan(
        connection,
        plan,
        embedder,
        preserve,
        pre_existing_version,
        backfill_hook,
        on_progress,
    );
    if outcome.is_err() {
        let _ = connection.execute_batch("ROLLBACK;");
    }
    if preserve {
        let _ = connection.execute_batch("DETACH DATABASE existing;");
    }
    outcome
}

fn migrate_to_v6_in_place(
    connection: &Connection,
    pre_existing_version: Option<i64>,
    backfill_hook: Option<DigestBackfillHook<'_>>,
) -> Result<(), String> {
    ensure_entry_raw_seq_column(connection)?;
    if pre_existing_version == Some(4) {
        let pending_ids = sessions_missing_digests(connection)?;
        if let Some(callback) = backfill_hook
            && !pending_ids.is_empty()
        {
            callback(connection, &pending_ids)?;
        }
    }
    Ok(())
}

fn backfill_session_files(connection: &Connection) -> Result<(), String> {
    let has_rows: bool = connection
        .query_row("SELECT 1 FROM session_file LIMIT 1", [], |_| Ok(true))
        .optional()
        .map_err(database_error)?
        .unwrap_or(false);
    if has_rows {
        return Ok(());
    }

    let mut stmt = connection
        .prepare(
            "SELECT e.session_id, s.source, s.workspace, e.time, e.text
               FROM entry e
               JOIN session s ON s.id = e.session_id
              WHERE e.kind = 'tool'",
        )
        .map_err(database_error)?;
    let rows = stmt
        .query_map([], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, i64>(3)?,
                row.get::<_, String>(4)?,
            ))
        })
        .map_err(database_error)?;

    struct SessionFileKey {
        path: String,
        session_id: String,
        tool_name: String,
    }
    struct SessionFileVal {
        source: String,
        workspace: String,
        count: i64,
        last_at: i64,
    }
    let mut agg: HashMap<(String, String, String), SessionFileVal> = HashMap::new();
    for row in rows {
        let (session_id, source, workspace, time, text) = row.map_err(database_error)?;
        let (tool_name, paths) = extract_touched_paths(&text);
        let tool_key = tool_name.trim().to_owned();
        for raw_path in paths {
            if is_virtual_device_path(&raw_path) {
                continue;
            }
            let key = SessionFileKey {
                path: raw_path,
                session_id: session_id.clone(),
                tool_name: tool_key.clone(),
            };
            agg.entry((key.path, key.session_id, key.tool_name))
                .and_modify(|val| {
                    val.count += 1;
                    if time > val.last_at {
                        val.last_at = time;
                    }
                })
                .or_insert(SessionFileVal {
                    source: source.clone(),
                    workspace: workspace.clone(),
                    count: 1,
                    last_at: time,
                });
        }
    }
    drop(stmt);

    let mut insert = connection
        .prepare(
            "INSERT INTO session_file (path, session_id, source, workspace, tool_name, count, last_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
             ON CONFLICT(path, session_id, tool_name) DO UPDATE SET
               count = session_file.count + excluded.count,
               last_at = MAX(session_file.last_at, excluded.last_at)",
        )
        .map_err(database_error)?;
    for ((path, session_id, tool_name), val) in agg {
        insert
            .execute(params![
                path,
                session_id,
                val.source,
                val.workspace,
                tool_name,
                val.count,
                val.last_at
            ])
            .map_err(database_error)?;
    }
    Ok(())
}

fn apply_plan<F>(
    connection: &Connection,
    plan: &WritePlan<'_>,
    embedder: &dyn LocalEmbedder,
    preserve: bool,
    pre_existing_version: Option<i64>,
    backfill_hook: Option<DigestBackfillHook<'_>>,
    on_progress: &mut F,
) -> Result<(), String>
where
    F: FnMut(usize, usize, usize, &IndexedSession),
{
    connection
        .execute_batch("BEGIN IMMEDIATE;")
        .map_err(|error| format!("begin: {error}"))?;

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
        read_meta_value(connection, META_EMBEDDER_DIM)
            .and_then(|s| s.parse::<usize>().ok())
    } else {
        None
    };

    create_schema(connection)?;

    if !plan.force && pre_existing_version.is_some_and(|v| v < SCHEMA_VERSION) {
        migrate_to_v6_in_place(connection, pre_existing_version, backfill_hook)?;
    }

    if preserve {
        copy_existing(connection)?;
    }

    if (!plan.force && pre_existing_version.is_some_and(|v| v < SCHEMA_VERSION)) || preserve {
        backfill_session_files(connection)?;
    }

    let mut remove_digest_fts = connection
        .prepare(
            "DELETE FROM digest_fts WHERE rowid IN (SELECT id FROM session_digest WHERE session_id = ?1)",
        )
        .map_err(database_error)?;
    let mut remove_digests = connection
        .prepare("DELETE FROM session_digest WHERE session_id = ?1")
        .map_err(database_error)?;
    let mut remove_session_files = connection
        .prepare("DELETE FROM session_file WHERE session_id = ?1")
        .map_err(database_error)?;
    let mut remove_fts = connection
        .prepare("DELETE FROM entry_fts WHERE rowid IN (SELECT id FROM entry WHERE session_id = ?1)")
        .map_err(database_error)?;
    let mut remove_entries = connection
        .prepare("DELETE FROM entry WHERE session_id = ?1")
        .map_err(database_error)?;
    let mut remove_session = connection
        .prepare("DELETE FROM session WHERE id = ?1")
        .map_err(database_error)?;
    for id in plan.removed {
        remove_digest_fts.execute(params![id]).map_err(database_error)?;
        remove_digests.execute(params![id]).map_err(database_error)?;
        remove_session_files.execute(params![id]).map_err(database_error)?;
        remove_fts.execute(params![id]).map_err(database_error)?;
        remove_entries.execute(params![id]).map_err(database_error)?;
        remove_session.execute(params![id]).map_err(database_error)?;
    }

    let mut remove_digest_fts_for_source = connection
        .prepare(
            "DELETE FROM digest_fts WHERE rowid IN (SELECT id FROM session_digest
              WHERE session_id IN (SELECT id FROM session WHERE id = ?1 OR source_path = ?2))",
        )
        .map_err(database_error)?;
    let mut remove_digests_for_source = connection
        .prepare(
            "DELETE FROM session_digest
              WHERE session_id IN (SELECT id FROM session WHERE id = ?1 OR source_path = ?2)",
        )
        .map_err(database_error)?;
    let mut remove_session_files_for_source = connection
        .prepare(
            "DELETE FROM session_file
              WHERE session_id IN (SELECT id FROM session WHERE id = ?1 OR source_path = ?2)",
        )
        .map_err(database_error)?;
    let mut remove_fts_for_source = connection
        .prepare(
            "DELETE FROM entry_fts WHERE rowid IN (SELECT id FROM entry
              WHERE session_id IN (SELECT id FROM session WHERE id = ?1 OR source_path = ?2))",
        )
        .map_err(database_error)?;
    let mut remove_entries_for_source = connection
        .prepare(
            "DELETE FROM entry
              WHERE session_id IN (SELECT id FROM session WHERE id = ?1 OR source_path = ?2)",
        )
        .map_err(database_error)?;
    let mut remove_session_for_source = connection
        .prepare("DELETE FROM session WHERE id = ?1 OR source_path = ?2")
        .map_err(database_error)?;
    let mut insert_session = connection
        .prepare(
            "INSERT INTO session
              (id, source, workspace, title, created_at, last_at, parent_session, origin, agent_preset,
               turns, entries, source_path, source_mtime, source_size)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14)",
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
    let mut insert_digest = connection
        .prepare(
            "INSERT INTO session_digest (
                source, session_id, chunk_idx, workspace, title,
                start_seq, end_seq, start_turn, end_turn, start_time, end_time,
                intent, conclusion, errors, files_json, digest_text, vec_blob, vec_norm
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18)",
        )
        .map_err(database_error)?;
    let mut insert_digest_fts = connection
        .prepare("INSERT INTO digest_fts (rowid, tokens) VALUES (?1, ?2)")
        .map_err(database_error)?;

    let total_sessions = plan.sessions.len();
    let mut entries_written = 0usize;
    for (idx, item) in plan.sessions.iter().enumerate() {
        let source_path = &item.source_path;
        remove_digest_fts_for_source
            .execute(params![item.session.id, source_path])
            .map_err(database_error)?;
        remove_digests_for_source
            .execute(params![item.session.id, source_path])
            .map_err(database_error)?;
        remove_session_files_for_source
            .execute(params![item.session.id, source_path])
            .map_err(database_error)?;
        remove_fts_for_source
            .execute(params![item.session.id, source_path])
            .map_err(database_error)?;
        remove_entries_for_source
            .execute(params![item.session.id, source_path])
            .map_err(database_error)?;
        remove_session_for_source
            .execute(params![item.session.id, source_path])
            .map_err(database_error)?;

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
                source_path,
                item.mtime,
                item.size,
            ])
            .map_err(database_error)?;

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
            &mut insert_digest,
            &mut insert_digest_fts,
            embedder,
            DigestInsertMeta {
                source: item.source,
                session_id: &item.session.id,
                workspace: &item.session.cwd,
                title: redacted_title.as_deref(),
            },
            &chunks,
        )?;

        entries_written += item.session.entries.len();
        on_progress(idx + 1, total_sessions, entries_written, item);
    }

    drop(insert_session_file);
    drop(insert_digest);
    drop(insert_digest_fts);

    let pending_backfill = sessions_missing_digests_with_entries(connection)?;
    if !pending_backfill.is_empty() {
        backfill_missing_digests(connection, embedder, &pending_backfill)?;
    }

    // Detect embedder model_id / dim drift and batch re-embed all digests to avoid mixed vectors.
    let active_model_id = embedder.model_id();
    let active_dim = embedder.dim();
    let need_full_reembed = stored_model_id.as_deref() != Some(active_model_id)
        || stored_dim != Some(active_dim);
    if need_full_reembed && (!plan.force || preserve) {
        reembed_all_digest_vectors(connection, embedder)?;
    } else {
        backfill_missing_digest_vectors(connection, embedder)?;
    }

    if !plan.workspace_sources.is_empty() {
        let mut del_ws = connection
            .prepare("DELETE FROM workspace_registry WHERE source = ?1")
            .map_err(database_error)?;
        for src in plan.workspace_sources {
            del_ws.execute(params![src]).map_err(database_error)?;
        }
    }
    if !plan.workspaces.is_empty() {
        let mut upsert_ws = connection
            .prepare(
                "INSERT INTO workspace_registry (source, workspace, name, updated_at)
                 VALUES (?1, ?2, ?3, ?4)
                 ON CONFLICT(source, workspace) DO UPDATE SET
                   name = COALESCE(excluded.name, workspace_registry.name),
                   updated_at = MAX(workspace_registry.updated_at, excluded.updated_at)",
            )
            .map_err(database_error)?;
        for ws in plan.workspaces {
            let trimmed = ws.workspace.trim();
            if trimmed.is_empty() {
                continue;
            }
            upsert_ws
                .execute(params![ws.source, trimmed, ws.name, ws.updated_at])
                .map_err(database_error)?;
        }
    }

    let mut upsert_meta = connection
        .prepare(
            "INSERT INTO meta (key, value) VALUES (?1, ?2)
             ON CONFLICT(key) DO UPDATE SET value = excluded.value",
        )
        .map_err(database_error)?;
    for (key, value) in [
        (META_SCHEMA_VERSION, SCHEMA_VERSION.to_string()),
        (META_INDEXED_AT, plan.indexed_at.to_string()),
        (META_DISCOVERED, plan.discovered.to_string()),
        (META_FAILED, plan.failed.to_string()),
        (META_EMBEDDER_MODEL_ID, active_model_id.to_owned()),
        (META_EMBEDDER_DIM, active_dim.to_string()),
    ] {
        upsert_meta
            .execute(params![key, value])
            .map_err(database_error)?;
    }

    connection
        .execute_batch("COMMIT;")
        .map_err(|error| format!("commit: {error}"))
}

fn existing_has_table(connection: &Connection, table_name: &str) -> bool {
    connection
        .query_row(
            "SELECT 1 FROM existing.sqlite_master WHERE type = 'table' AND name = ?1 LIMIT 1",
            params![table_name],
            |_| Ok(true),
        )
        .optional()
        .unwrap_or(None)
        .unwrap_or(false)
}

fn copy_existing(connection: &Connection) -> Result<(), String> {
    let has_raw_seq = existing_has_column(connection, "entry", "raw_seq");
    let copy_sql = if has_raw_seq {
        "INSERT INTO session SELECT * FROM existing.session;
         INSERT INTO entry (id, session_id, seq, time, turn, kind, text, clipped, raw_seq)
         SELECT id, session_id, seq, time, turn, kind, text, clipped, raw_seq FROM existing.entry;"
    } else {
        "INSERT INTO session SELECT * FROM existing.session;
         INSERT INTO entry (id, session_id, seq, time, turn, kind, text, clipped, raw_seq)
         SELECT id, session_id, seq, time, turn, kind, text, clipped, seq FROM existing.entry;"
    };
    connection
        .execute_batch(copy_sql)
        .map_err(|error| format!("copy previous index: {error}"))?;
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
    if existing_has_table(connection, "session_file") {
        let _ = connection.execute_batch(
            "INSERT OR REPLACE INTO session_file (path, session_id, source, workspace, tool_name, count, last_at)
             SELECT path, session_id, source, workspace, tool_name, count, last_at FROM existing.session_file;",
        );
    }
    if existing_has_table(connection, "workspace_registry") {
        let _ = connection.execute_batch(
            "INSERT OR REPLACE INTO workspace_registry (source, workspace, name, updated_at)
             SELECT source, workspace, name, updated_at FROM existing.workspace_registry;",
        );
    }
    if existing_has_table(connection, "session_digest") {
        connection
            .execute_batch(
                "INSERT INTO session_digest (
                     id, source, session_id, chunk_idx, workspace, title,
                     start_seq, end_seq, start_turn, end_turn, start_time, end_time,
                     intent, conclusion, errors, files_json, digest_text, vec_blob, vec_norm
                 )
                 SELECT
                     id, source, session_id, chunk_idx, workspace, title,
                     start_seq, end_seq, start_turn, end_turn, start_time, end_time,
                     intent, conclusion, errors, files_json, digest_text, vec_blob, vec_norm
                 FROM existing.session_digest;",
            )
            .map_err(|error| format!("copy previous session_digest: {error}"))?;
        if existing_has_table(connection, "digest_fts") {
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
    }
    Ok(())
}

struct DigestInsertMeta<'a> {
    source: &'a str,
    session_id: &'a str,
    workspace: &'a str,
    title: Option<&'a str>,
}

fn insert_digest_chunks(
    connection: &Connection,
    insert_digest: &mut rusqlite::Statement<'_>,
    insert_digest_fts: &mut rusqlite::Statement<'_>,
    embedder: &dyn LocalEmbedder,
    meta: DigestInsertMeta<'_>,
    chunks: &[SessionDigestChunk],
) -> Result<(), String> {
    for chunk in chunks {
        let embed_source = if chunk.fts_source_text.trim().is_empty() {
            chunk.digest_text.as_str()
        } else {
            chunk.fts_source_text.as_str()
        };
        let embedding = embedder.embed(embed_source);
        let (vec_blob, vec_norm) = quantize_i8(&embedding);
        insert_digest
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
        insert_digest_fts
            .execute(params![
                connection.last_insert_rowid(),
                tokenize::joined(&chunk.fts_source_text),
            ])
            .map_err(database_error)?;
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

    let mut insert_digest = connection
        .prepare(
            "INSERT INTO session_digest (
                source, session_id, chunk_idx, workspace, title,
                start_seq, end_seq, start_turn, end_turn, start_time, end_time,
                intent, conclusion, errors, files_json, digest_text, vec_blob, vec_norm
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18)",
        )
        .map_err(database_error)?;
    let mut insert_digest_fts = connection
        .prepare("INSERT INTO digest_fts (rowid, tokens) VALUES (?1, ?2)")
        .map_err(database_error)?;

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
                        &mut insert_digest,
                        &mut insert_digest_fts,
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
                &mut insert_digest,
                &mut insert_digest_fts,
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
    insert_digest: &mut rusqlite::Statement<'_>,
    insert_digest_fts: &mut rusqlite::Statement<'_>,
    embedder: &dyn LocalEmbedder,
    session_id: &str,
    meta: &StoredSessionMeta,
    rows: &[StoredEntryRow],
) -> Result<(), String> {
    if rows.is_empty() {
        return Ok(());
    }
    let redacted_texts: Vec<String> = rows
        .iter()
        .map(|r| redact::redact_owned(&r.text))
        .collect();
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
        insert_digest,
        insert_digest_fts,
        embedder,
        DigestInsertMeta {
            source: &meta.source,
            session_id,
            workspace: &meta.workspace,
            title: redacted_title.as_deref(),
        },
        &chunks,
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
    let mut body = serde_json::to_string(&document).map_err(|error| format!("status json: {error}"))?;
    body.push('\n');
    fs::write(&temporary_path, body)
        .map_err(|error| format!("write {}: {error}", temporary_path.display()))?;
    fs::rename(&temporary_path, &status_path)
        .map_err(|error| format!("rename {}: {error}", status_path.display()))
}

fn temporary_path(index_path: &Path) -> PathBuf {
    with_suffix(index_path, ".tmp")
}

fn with_suffix(path: &Path, suffix: &str) -> PathBuf {
    let mut owned = path.as_os_str().to_os_string();
    owned.push(suffix);
    PathBuf::from(owned)
}

fn remove_database_files(path: &Path) {
    for suffix in ["", "-journal", "-wal", "-shm"] {
        let _ = fs::remove_file(with_suffix(path, suffix));
    }
}

fn database_error(error: rusqlite::Error) -> String {
    error.to_string()
}
