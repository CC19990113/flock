//! Atomic SQLite index writer (force rebuild via `.tmp` + rename, or incremental transaction).

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};

use rusqlite::{params, Connection, OpenFlags, OptionalExtension};
use serde_json::json;

use crate::parse::ParsedSession;
use crate::scan::DiscoveredWorkspace;
use crate::tokenize;

/// Current on-disk schema version.
pub const SCHEMA_VERSION: i64 = 4;

/// Prefix of synthetic live session markers (preserved across file scans).
pub const LIVE_SOURCE_PREFIX: &str = "live://";

/// Whether a recorded source path is the synthetic marker of a live session.
pub fn is_live_source(source_path: &str) -> bool {
    source_path.starts_with(LIVE_SOURCE_PREFIX)
}

pub(crate) const META_SCHEMA_VERSION: &str = "schema_version";
pub(crate) const META_INDEXED_AT: &str = "indexed_at";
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
     clipped INTEGER NOT NULL DEFAULT 0
   )",
    "CREATE INDEX IF NOT EXISTS idx_entry_session ON entry (session_id, seq)",
    "CREATE INDEX IF NOT EXISTS idx_session_last ON session (last_at DESC)",
    "CREATE INDEX IF NOT EXISTS idx_session_workspace ON session (workspace, last_at DESC)",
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
    pub sessions: i64,
    pub workspaces: i64,
    pub bytes: i64,
}

/// Read existing state from `index_path` if readable and matching [`SCHEMA_VERSION`].
pub fn read_index_state(index_path: &Path) -> Option<ExistingIndex> {
    let connection = Connection::open_with_flags(index_path, OpenFlags::SQLITE_OPEN_READ_ONLY).ok()?;
    let version: Option<String> = connection
        .query_row(
            "SELECT value FROM meta WHERE key = ?1",
            params![META_SCHEMA_VERSION],
            |row| row.get(0),
        )
        .optional()
        .ok()?;
    if version.and_then(|value| value.parse::<i64>().ok()) != Some(SCHEMA_VERSION) {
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
    let mut existing = ExistingIndex::new();
    for row in rows {
        let row = row.ok()?;
        existing.insert(row.source_path.clone(), row);
    }
    Some(existing)
}

/// Execute `write_index` and shrink SQLite heap memory afterward.
pub fn write_index(plan: &WritePlan<'_>) -> Result<WriteSummary, String> {
    write_index_with_progress(plan, |_, _, _, _| {})
}

/// Execute `write_index` with per-session write progress callbacks and shrink SQLite heap memory afterward.
pub fn write_index_with_progress<F>(
    plan: &WritePlan<'_>,
    mut on_progress: F,
) -> Result<WriteSummary, String>
where
    F: FnMut(usize, usize, usize, &IndexedSession),
{
    crate::ensure_safe_index_path(plan.index_path, None).map_err(|error| error.to_string())?;

    if let Some(parent) = plan.index_path.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent)
                .map_err(|error| format!("create {}: {error}", parent.display()))?;
        }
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
    let written = create_schema(&connection)
        .and_then(|()| write_all(&connection, plan, preserve, &mut on_progress));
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

fn create_schema(connection: &Connection) -> Result<(), String> {
    for statement in SCHEMA_STATEMENTS {
        connection
            .execute_batch(statement)
            .map_err(|error| format!("schema: {error}"))?;
    }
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
    preserve: bool,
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

    let outcome = apply_plan(connection, plan, preserve, on_progress);
    if outcome.is_err() {
        let _ = connection.execute_batch("ROLLBACK;");
    }
    if preserve {
        let _ = connection.execute_batch("DETACH DATABASE existing;");
    }
    outcome
}

fn apply_plan<F>(
    connection: &Connection,
    plan: &WritePlan<'_>,
    preserve: bool,
    on_progress: &mut F,
) -> Result<(), String>
where
    F: FnMut(usize, usize, usize, &IndexedSession),
{
    connection
        .execute_batch("BEGIN IMMEDIATE;")
        .map_err(|error| format!("begin: {error}"))?;

    if preserve {
        copy_existing(connection)?;
    }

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
        remove_fts.execute(params![id]).map_err(database_error)?;
        remove_entries.execute(params![id]).map_err(database_error)?;
        remove_session.execute(params![id]).map_err(database_error)?;
    }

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
            "INSERT INTO entry (session_id, seq, time, turn, kind, text, clipped)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
        )
        .map_err(database_error)?;
    let mut insert_fts = connection
        .prepare("INSERT INTO entry_fts (rowid, tokens) VALUES (?1, ?2)")
        .map_err(database_error)?;

    let total_sessions = plan.sessions.len();
    let mut entries_written = 0usize;
    for (idx, item) in plan.sessions.iter().enumerate() {
        let source_path = &item.source_path;
        remove_fts_for_source
            .execute(params![item.session.id, source_path])
            .map_err(database_error)?;
        remove_entries_for_source
            .execute(params![item.session.id, source_path])
            .map_err(database_error)?;
        remove_session_for_source
            .execute(params![item.session.id, source_path])
            .map_err(database_error)?;

        insert_session
            .execute(params![
                item.session.id,
                item.source,
                item.session.cwd,
                item.session.title,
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

        for entry in &item.session.entries {
            insert_entry
                .execute(params![
                    item.session.id,
                    entry.seq,
                    entry.time,
                    entry.turn,
                    entry.kind,
                    entry.text,
                    if entry.clipped { 1 } else { 0 },
                ])
                .map_err(database_error)?;
            insert_fts
                .execute(params![
                    connection.last_insert_rowid(),
                    tokenize::joined(&entry.text),
                ])
                .map_err(database_error)?;
        }
        entries_written += item.session.entries.len();
        on_progress(idx + 1, total_sessions, entries_written, item);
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
    ] {
        upsert_meta
            .execute(params![key, value])
            .map_err(database_error)?;
    }

    connection
        .execute_batch("COMMIT;")
        .map_err(|error| format!("commit: {error}"))
}

fn copy_existing(connection: &Connection) -> Result<(), String> {
    connection
        .execute_batch(
            "INSERT INTO session SELECT * FROM existing.session;
             INSERT INTO entry SELECT * FROM existing.entry;
             INSERT INTO entry_fts (rowid, tokens) SELECT rowid, tokens FROM existing.entry_fts;",
        )
        .map_err(|error| format!("copy previous index: {error}"))?;
    let has_ws_table: bool = connection
        .query_row(
            "SELECT 1 FROM existing.sqlite_master WHERE type = 'table' AND name = 'workspace_registry' LIMIT 1",
            [],
            |_| Ok(true),
        )
        .optional()
        .unwrap_or(None)
        .unwrap_or(false);
    if has_ws_table {
        let _ = connection.execute_batch(
            "INSERT OR REPLACE INTO workspace_registry (source, workspace, name, updated_at)
             SELECT source, workspace, name, updated_at FROM existing.workspace_registry;",
        );
    }
    Ok(())
}

fn summarize(connection: &Connection, path: &Path) -> Result<WriteSummary, String> {
    let sessions = count(connection, "SELECT COUNT(*) FROM session")?;
    let entries = count(connection, "SELECT COUNT(*) FROM entry")?;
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
