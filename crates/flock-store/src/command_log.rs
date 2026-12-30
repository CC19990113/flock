use flock_core::{
    command_log_db_path, now_unix_ms, redact_secrets, sanitize_argv, truncate_utf8_bytes,
    CommandLogEntry, CommandLogsResponse, FlockError, Result, COMMAND_LOG_HOOK_RETENTION_HOURS,
    COMMAND_LOG_MAX_CLI_ENTRIES, COMMAND_LOG_MAX_COMMAND_LINE_BYTES,
    COMMAND_LOG_MAX_HOOK_ENTRIES, COMMAND_LOG_MAX_META_BYTES, COMMAND_LOG_MAX_OUTPUT_BYTES,
    COMMAND_LOG_RETENTION_DAYS,
};
use rusqlite::types::Value as SqlValue;
use rusqlite::{params, params_from_iter, Connection};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

#[derive(Debug, Clone)]
pub struct CommandLogFilter {
    pub limit: usize,
    pub before_seq: Option<i64>,
    pub query: Option<String>,
    pub command: Option<String>,
    pub source: Option<String>,
    pub ok: Option<bool>,
}

impl Default for CommandLogFilter {
    fn default() -> Self {
        Self {
            limit: 200,
            before_seq: None,
            query: None,
            command: None,
            source: None,
            ok: None,
        }
    }
}

/// Dedicated SQLite store at `$FLOCK_HOME/logs/logs.db` for all `flock` CLI and MCP
/// invocations. Physically isolated from `flock.db` to prevent write-lock contention.
#[derive(Debug, Clone)]
pub struct CommandLogStore {
    path: PathBuf,
    schema_ready: Arc<AtomicBool>,
}

impl CommandLogStore {
    /// Creates a lazy handle without opening a SQLite connection upfront.
    /// Useful for latency-sensitive paths (such as `flock agy hook`) so a strict
    /// per-call `busy_timeout_ms` applies to the very first open + schema + write.
    pub fn open_at_lazy(path: PathBuf) -> Self {
        Self {
            path,
            schema_ready: Arc::new(AtomicBool::new(false)),
        }
    }

    pub fn open_at_with_timeout(path: PathBuf, busy_timeout_ms: u64) -> Result<Self> {
        let store = Self::open_at_lazy(path);
        let conn = store.open_connection(busy_timeout_ms)?;
        store.ensure_schema(&conn)?;
        tighten_log_permissions(&store.path);
        Ok(store)
    }

    pub fn open_at(path: PathBuf) -> Result<Self> {
        Self::open_at_with_timeout(path, 3000)
    }

    pub fn open_default() -> Result<Self> {
        Self::open_at(command_log_db_path())
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    fn ensure_parent_dir(&self) -> Result<()> {
        if let Some(parent) = self.path.parent() {
            std::fs::create_dir_all(parent)?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let _ = std::fs::set_permissions(parent, std::fs::Permissions::from_mode(0o700));
            }
        }
        Ok(())
    }

    pub(crate) fn open_connection(&self, busy_timeout_ms: u64) -> Result<Connection> {
        self.ensure_parent_dir()?;
        let conn = Connection::open(&self.path).map_err(sql_err)?;
        conn.busy_timeout(Duration::from_millis(busy_timeout_ms))
            .map_err(sql_err)?;
        // Set incremental auto_vacuum before table creation on fresh databases; no-op afterwards.
        conn.execute_batch(
            "PRAGMA auto_vacuum = INCREMENTAL;
             PRAGMA journal_mode = WAL;
             PRAGMA synchronous = NORMAL;",
        )
        .map_err(sql_err)?;
        Ok(conn)
    }

    pub(crate) fn ensure_schema(&self, conn: &Connection) -> Result<()> {
        if self.schema_ready.load(Ordering::Acquire) {
            return Ok(());
        }
        init_schema(conn)?;
        self.schema_ready.store(true, Ordering::Release);
        Ok(())
    }

    /// Best-effort WAL truncate checkpoint so sleeping daemons shrink `logs.db-wal` to 0 bytes.
    pub fn checkpoint_wal_truncate(&self) {
        if !self.path.exists() {
            return;
        }
        if let Ok(conn) = Connection::open(&self.path) {
            let _ = conn.busy_timeout(Duration::from_millis(500));
            let _ = conn.execute_batch("PRAGMA wal_checkpoint(TRUNCATE);");
        }
    }

    /// Opens a persistent single-connection handle for the Hub background log watcher.
    pub fn open_watcher_conn(&self, busy_timeout_ms: u64) -> Result<CommandLogWatcherConn> {
        let conn = self.open_connection(busy_timeout_ms)?;
        self.ensure_schema(&conn)?;
        tighten_log_permissions(&self.path);
        Ok(CommandLogWatcherConn { conn })
    }

    /// Appends a sanitized command log entry on a single SQLite connection, returning
    /// its monotonic `seq`. When `allow_prune` is true, runs automatic dual-cap / TTL
    /// pruning every 20th insert.
    pub fn append_with_options(
        &self,
        entry: &CommandLogEntry,
        busy_timeout_ms: u64,
        allow_prune: bool,
    ) -> Result<i64> {
        let conn = self.open_connection(busy_timeout_ms)?;
        self.ensure_schema(&conn)?;

        let clean_command =
            truncate_utf8_bytes(&redact_secrets(&entry.command), COMMAND_LOG_MAX_META_BYTES);
        let clean_source =
            truncate_utf8_bytes(&redact_secrets(&entry.source), COMMAND_LOG_MAX_META_BYTES);
        let clean_cwd = entry
            .cwd
            .as_deref()
            .map(|c| truncate_utf8_bytes(&redact_secrets(c), COMMAND_LOG_MAX_META_BYTES));
        let clean_argv = sanitize_argv(&entry.argv);
        let argv_json = serde_json::to_string(&clean_argv)?;
        let clean_cmd_line = truncate_utf8_bytes(
            &redact_secrets(&entry.command_line),
            COMMAND_LOG_MAX_COMMAND_LINE_BYTES,
        );
        let clean_output = truncate_utf8_bytes(
            &redact_secrets(&entry.output),
            COMMAND_LOG_MAX_OUTPUT_BYTES,
        );
        let clean_error = entry
            .error
            .as_deref()
            .map(|e| truncate_utf8_bytes(&redact_secrets(e), COMMAND_LOG_MAX_OUTPUT_BYTES));

        conn.execute(
            "INSERT INTO command_logs (
                id, timestamp_ms, command, argv_json, command_line, cwd,
                source, pid, exit_code, ok, duration_ms, output, error
            ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13)",
            params![
                entry.id,
                entry.timestamp_ms,
                clean_command,
                argv_json,
                clean_cmd_line,
                clean_cwd,
                clean_source,
                entry.pid as i64,
                entry.exit_code,
                if entry.ok { 1i64 } else { 0i64 },
                entry.duration_ms as i64,
                clean_output,
                clean_error,
            ],
        )
        .map_err(sql_err)?;

        let seq = conn.last_insert_rowid();
        if seq <= 20 || seq % 20 == 0 {
            tighten_log_permissions(&self.path);
        }
        if allow_prune && seq % 20 == 0 {
            let _ = prune_with_conn(&conn, now_unix_ms());
        }
        Ok(seq)
    }

    /// Appends a sanitized command log entry with automatic pruning every 20th insert.
    pub fn append(&self, entry: &CommandLogEntry, busy_timeout_ms: u64) -> Result<i64> {
        self.append_with_options(entry, busy_timeout_ms, true)
    }

    pub fn prune(&self) -> Result<usize> {
        self.prune_at_now(now_unix_ms())
    }

    pub fn prune_at_now(&self, now_ms: i64) -> Result<usize> {
        let conn = self.open_connection(1500)?;
        self.ensure_schema(&conn)?;
        prune_with_conn(&conn, now_ms)
    }

    pub fn list(&self, filter: &CommandLogFilter) -> Result<CommandLogsResponse> {
        let conn = self.open_connection(1500)?;
        self.ensure_schema(&conn)?;

        let limit = filter.limit.clamp(1, 500);
        let mut base_clauses: Vec<String> = Vec::new();
        let mut base_args: Vec<SqlValue> = Vec::new();

        if let Some(ref src) = filter.source {
            let trimmed = src.trim();
            if !trimmed.is_empty() {
                match trimmed {
                    "cli" => base_clauses.push("(source = 'cli' OR source = 'daemon')".to_string()),
                    "mcp" => {
                        base_clauses.push("(source = 'mcp' OR source LIKE 'mcp:%')".to_string())
                    }
                    "worker" => base_clauses.push("source LIKE 'worker:%'".to_string()),
                    "hook" => base_clauses.push("source = 'hook'".to_string()),
                    other => {
                        base_clauses.push("source = ?".to_string());
                        base_args.push(SqlValue::Text(other.to_string()));
                    }
                }
            }
        }

        if let Some(ok) = filter.ok {
            base_clauses.push("ok = ?".to_string());
            base_args.push(SqlValue::Integer(if ok { 1 } else { 0 }));
        }

        if let Some(ref cmd) = filter.command {
            let trimmed = cmd.trim();
            if !trimmed.is_empty() {
                base_clauses.push(r"command LIKE ? ESCAPE '\'".to_string());
                base_args.push(SqlValue::Text(format!("{}%", escape_like(trimmed))));
            }
        }

        if let Some(ref q) = filter.query {
            let trimmed = q.trim();
            if !trimmed.is_empty() {
                let pat = format!("%{}%", escape_like(&trimmed.to_lowercase()));
                base_clauses.push(
                    r"(LOWER(command_line) LIKE ? ESCAPE '\' OR LOWER(command) LIKE ? ESCAPE '\' OR LOWER(output) LIKE ? ESCAPE '\' OR LOWER(COALESCE(error, '')) LIKE ? ESCAPE '\' OR LOWER(COALESCE(cwd, '')) LIKE ? ESCAPE '\' OR LOWER(source) LIKE ? ESCAPE '\')".to_string(),
                );
                for _ in 0..6 {
                    base_args.push(SqlValue::Text(pat.clone()));
                }
            }
        }

        let base_where = if base_clauses.is_empty() {
            String::new()
        } else {
            format!("WHERE {}", base_clauses.join(" AND "))
        };

        let filtered_sql = format!("SELECT COUNT(*) FROM command_logs {base_where}");
        let filtered_count: i64 = conn
            .query_row(&filtered_sql, params_from_iter(base_args.iter()), |r| {
                r.get(0)
            })
            .map_err(sql_err)?;

        let mut page_clauses = base_clauses;
        let mut page_args = base_args;
        if let Some(before) = filter.before_seq {
            page_clauses.push("seq < ?".to_string());
            page_args.push(SqlValue::Integer(before));
        }

        let page_where = if page_clauses.is_empty() {
            String::new()
        } else {
            format!("WHERE {}", page_clauses.join(" AND "))
        };
        let sql = format!(
            "SELECT seq, id, timestamp_ms, command, argv_json, command_line, cwd, source, pid, exit_code, ok, duration_ms, output, error
             FROM command_logs {page_where}
             ORDER BY seq DESC
             LIMIT ?"
        );
        page_args.push(SqlValue::Integer((limit + 1) as i64));

        let mut stmt = conn.prepare(&sql).map_err(sql_err)?;
        let rows = stmt
            .query_map(params_from_iter(page_args.iter()), row_to_entry)
            .map_err(sql_err)?;
        let mut entries = Vec::new();
        for r in rows {
            entries.push(r.map_err(sql_err)?);
        }
        let has_more = entries.len() > limit;
        if has_more {
            entries.truncate(limit);
        }

        let total_count: i64 = conn
            .query_row("SELECT COUNT(*) FROM command_logs", [], |r| r.get(0))
            .map_err(sql_err)?;

        Ok(CommandLogsResponse {
            db_path: self.path.display().to_string(),
            db_bytes: total_db_bytes(&self.path),
            total_count: total_count.max(0) as usize,
            filtered_count: filtered_count.max(0) as usize,
            has_more,
            retention_days: COMMAND_LOG_RETENTION_DAYS,
            max_cli_entries: COMMAND_LOG_MAX_CLI_ENTRIES,
            max_hook_entries: COMMAND_LOG_MAX_HOOK_ENTRIES,
            entries,
        })
    }

    pub fn list_after_seq(&self, after_seq: i64, limit: usize) -> Result<Vec<CommandLogEntry>> {
        let conn = self.open_connection(1000)?;
        self.ensure_schema(&conn)?;
        query_after_seq(&conn, after_seq, limit)
    }

    pub fn max_seq(&self) -> Result<i64> {
        let conn = self.open_connection(1000)?;
        self.ensure_schema(&conn)?;
        query_max_seq(&conn)
    }

    pub fn clear(&self) -> Result<()> {
        let conn = self.open_connection(3000)?;
        self.ensure_schema(&conn)?;
        conn.execute("DELETE FROM command_logs", [])
            .map_err(sql_err)?;
        // Reclaim freed pages incrementally without taking a full-DB blocking VACUUM lock.
        let _ = conn.execute_batch("PRAGMA incremental_vacuum(256); PRAGMA wal_checkpoint(PASSIVE);");
        Ok(())
    }
}

/// Persistent single-connection handle used by `spawn_command_log_watcher` to avoid
/// reopening SQLite and running `CREATE TABLE/INDEX IF NOT EXISTS` on every poll tick.
pub struct CommandLogWatcherConn {
    conn: Connection,
}

impl CommandLogWatcherConn {
    pub fn max_seq(&self) -> Result<i64> {
        query_max_seq(&self.conn)
    }

    pub fn list_after_seq(&self, after_seq: i64, limit: usize) -> Result<Vec<CommandLogEntry>> {
        query_after_seq(&self.conn, after_seq, limit)
    }

    pub fn prune(&self) -> Result<usize> {
        prune_with_conn(&self.conn, now_unix_ms())
    }
}

fn query_max_seq(conn: &Connection) -> Result<i64> {
    let seq: i64 = conn
        .query_row("SELECT COALESCE(MAX(seq), 0) FROM command_logs", [], |r| {
            r.get(0)
        })
        .map_err(sql_err)?;
    Ok(seq)
}

fn query_after_seq(
    conn: &Connection,
    after_seq: i64,
    limit: usize,
) -> Result<Vec<CommandLogEntry>> {
    let mut stmt = conn
        .prepare(
            "SELECT seq, id, timestamp_ms, command, argv_json, command_line, cwd, source, pid, exit_code, ok, duration_ms, output, error
             FROM command_logs
             WHERE seq > ?1
             ORDER BY seq ASC
             LIMIT ?2",
        )
        .map_err(sql_err)?;
    let rows = stmt
        .query_map(params![after_seq, limit.clamp(1, 500) as i64], row_to_entry)
        .map_err(sql_err)?;
    let mut out = Vec::new();
    for r in rows {
        out.push(r.map_err(sql_err)?);
    }
    Ok(out)
}

fn escape_like(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for ch in input.chars() {
        match ch {
            '\\' | '%' | '_' => {
                out.push('\\');
                out.push(ch);
            }
            _ => out.push(ch),
        }
    }
    out
}

#[cfg(unix)]
pub(crate) fn tighten_log_permissions(db_path: &Path) {
    use std::os::unix::fs::PermissionsExt;
    if let Some(parent) = db_path.parent() {
        let _ = std::fs::set_permissions(parent, std::fs::Permissions::from_mode(0o700));
    }
    let wal_path = PathBuf::from(format!("{}-wal", db_path.display()));
    let shm_path = PathBuf::from(format!("{}-shm", db_path.display()));
    for p in [db_path, wal_path.as_path(), shm_path.as_path()] {
        if p.exists() {
            let _ = std::fs::set_permissions(p, std::fs::Permissions::from_mode(0o600));
        }
    }
}

#[cfg(not(unix))]
pub(crate) fn tighten_log_permissions(_db_path: &Path) {}

fn init_schema(conn: &Connection) -> Result<()> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS command_logs (
            seq INTEGER PRIMARY KEY AUTOINCREMENT,
            id TEXT NOT NULL UNIQUE,
            timestamp_ms INTEGER NOT NULL,
            command TEXT NOT NULL,
            argv_json TEXT NOT NULL,
            command_line TEXT NOT NULL,
            cwd TEXT,
            source TEXT NOT NULL,
            pid INTEGER NOT NULL,
            exit_code INTEGER NOT NULL,
            ok INTEGER NOT NULL,
            duration_ms INTEGER NOT NULL,
            output TEXT NOT NULL,
            error TEXT
        );
        CREATE INDEX IF NOT EXISTS idx_command_logs_ts ON command_logs(timestamp_ms DESC);
        CREATE INDEX IF NOT EXISTS idx_command_logs_source_seq ON command_logs(source, seq DESC);
        CREATE INDEX IF NOT EXISTS idx_command_logs_ok_seq ON command_logs(ok, seq DESC);",
    )
    .map_err(sql_err)?;
    Ok(())
}

fn prune_with_conn(conn: &Connection, now_ms: i64) -> Result<usize> {
    let cli_cutoff_ms = now_ms - (COMMAND_LOG_RETENTION_DAYS as i64 * 86_400_000);
    let hook_cutoff_ms = now_ms - (COMMAND_LOG_HOOK_RETENTION_HOURS as i64 * 3_600_000);

    let mut deleted = 0usize;

    // 1. Delete non-hook commands older than 3 days.
    deleted += conn
        .execute(
            "DELETE FROM command_logs WHERE source != 'hook' AND timestamp_ms < ?1",
            params![cli_cutoff_ms],
        )
        .map_err(sql_err)?;

    // 2. Cap non-hook commands to latest COMMAND_LOG_MAX_CLI_ENTRIES rows.
    deleted += conn
        .execute(
            "DELETE FROM command_logs
             WHERE source != 'hook'
               AND seq NOT IN (
                   SELECT seq FROM command_logs
                   WHERE source != 'hook'
                   ORDER BY seq DESC
                   LIMIT ?1
               )",
            params![COMMAND_LOG_MAX_CLI_ENTRIES as i64],
        )
        .map_err(sql_err)?;

    // 3. Delete hook entries older than 24 hours.
    deleted += conn
        .execute(
            "DELETE FROM command_logs WHERE source = 'hook' AND timestamp_ms < ?1",
            params![hook_cutoff_ms],
        )
        .map_err(sql_err)?;

    // 4. Cap hook entries to latest COMMAND_LOG_MAX_HOOK_ENTRIES rows.
    deleted += conn
        .execute(
            "DELETE FROM command_logs
             WHERE source = 'hook'
               AND seq NOT IN (
                   SELECT seq FROM command_logs
                   WHERE source = 'hook'
                   ORDER BY seq DESC
                   LIMIT ?1
               )",
            params![COMMAND_LOG_MAX_HOOK_ENTRIES as i64],
        )
        .map_err(sql_err)?;

    if deleted > 0 {
        let _ = conn.execute_batch("PRAGMA incremental_vacuum(64);");
    }

    Ok(deleted)
}

fn row_to_entry(row: &rusqlite::Row<'_>) -> rusqlite::Result<CommandLogEntry> {
    let argv_json: String = row.get(4)?;
    let argv: Vec<String> = serde_json::from_str(&argv_json).unwrap_or_default();
    let pid_i64: i64 = row.get(8)?;
    let ok_i64: i64 = row.get(10)?;
    let duration_i64: i64 = row.get(11)?;

    Ok(CommandLogEntry {
        seq: row.get(0)?,
        id: row.get(1)?,
        timestamp_ms: row.get(2)?,
        command: row.get(3)?,
        argv,
        command_line: row.get(5)?,
        cwd: row.get(6)?,
        source: row.get(7)?,
        pid: pid_i64.max(0) as u32,
        exit_code: row.get(9)?,
        ok: ok_i64 != 0,
        duration_ms: duration_i64.max(0) as u64,
        output: row.get(12)?,
        error: row.get(13)?,
    })
}

fn total_db_bytes(db_path: &Path) -> u64 {
    let base = std::fs::metadata(db_path).map(|m| m.len()).unwrap_or(0);
    let wal_path = PathBuf::from(format!("{}-wal", db_path.display()));
    let wal = std::fs::metadata(wal_path).map(|m| m.len()).unwrap_or(0);
    base + wal
}

pub(crate) fn sql_err(err: rusqlite::Error) -> FlockError {
    FlockError::Storage(err.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use flock_core::COMMAND_LOG_MAX_ARG_BYTES;
    use tempfile::tempdir;

    fn make_entry(id: &str, ts_ms: i64, source: &str, cmd: &str, ok: bool) -> CommandLogEntry {
        CommandLogEntry {
            seq: 0,
            id: id.to_string(),
            timestamp_ms: ts_ms,
            command: cmd.to_string(),
            argv: vec![cmd.to_string()],
            command_line: format!("flock {cmd}"),
            cwd: Some("/tmp/ws".to_string()),
            source: source.to_string(),
            pid: 1234,
            exit_code: if ok { 0 } else { 1 },
            ok,
            duration_ms: 12,
            output: format!("output for {id}"),
            error: if ok { None } else { Some(format!("err for {id}")) },
        }
    }

    #[test]
    fn append_list_filter_pagination_and_clear_work() {
        let dir = tempdir().unwrap();
        let db_path = dir.path().join("logs.db");
        let store = CommandLogStore::open_at(db_path.clone()).unwrap();

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let db_mode = std::fs::metadata(&db_path).unwrap().permissions().mode() & 0o777;
            let dir_mode = std::fs::metadata(dir.path()).unwrap().permissions().mode() & 0o777;
            assert_eq!(db_mode, 0o600);
            assert_eq!(dir_mode, 0o700);
        }

        let s1 = store
            .append(
                &CommandLogEntry {
                    command_line: "flock status --token Bearer topsecret123".to_string(),
                    output: "Bearer topsecret123 ok".to_string(),
                    ..make_entry("e1", 1000, "cli", "status", true)
                },
                500,
            )
            .unwrap();
        let s2 = store
            .append(&make_entry("e2", 2000, "hook", "agy hook", true), 150)
            .unwrap();
        let _s3 = store
            .append(&make_entry("e3", 3000, "worker:claude", "goal report", false), 500)
            .unwrap();
        let s4 = store
            .append(
                &make_entry("e4", 4000, "mcp:antigravity", "flock_wait_inbox", true),
                500,
            )
            .unwrap();
        let s5 = store
            .append(
                &CommandLogEntry {
                    output: "100% done_marker".to_string(),
                    ..make_entry("e5", 5000, "daemon", "daemon", true)
                },
                500,
            )
            .unwrap();

        assert_eq!(store.max_seq().unwrap(), s5);

        // Pagination with before_seq
        let page1 = store
            .list(&CommandLogFilter {
                limit: 2,
                ..Default::default()
            })
            .unwrap();
        assert_eq!(page1.total_count, 5);
        assert_eq!(page1.filtered_count, 5);
        assert!(page1.has_more);
        assert_eq!(page1.entries.len(), 2);
        assert_eq!(page1.entries[0].id, "e5");
        assert_eq!(page1.entries[1].id, "e4");

        let page2 = store
            .list(&CommandLogFilter {
                limit: 10,
                before_seq: Some(page1.entries[1].seq),
                ..Default::default()
            })
            .unwrap();
        assert!(!page2.has_more);
        assert_eq!(page2.filtered_count, 5);
        assert_eq!(page2.entries.len(), 3);
        assert_eq!(page2.entries[0].id, "e3");
        assert_eq!(page2.entries[2].id, "e1");
        assert!(!page2.entries[2].command_line.contains("topsecret123"));
        assert!(!page2.entries[2].output.contains("topsecret123"));

        // Unified `cli` source filter matches both `cli` and `daemon`
        let cli_rows = store
            .list(&CommandLogFilter {
                limit: 10,
                source: Some("cli".to_string()),
                ..Default::default()
            })
            .unwrap();
        assert_eq!(cli_rows.filtered_count, 2);
        assert_eq!(cli_rows.entries.len(), 2);

        // `mcp` source filter matches `mcp:antigravity`
        let mcp_rows = store
            .list(&CommandLogFilter {
                limit: 10,
                source: Some("mcp".to_string()),
                ..Default::default()
            })
            .unwrap();
        assert_eq!(mcp_rows.filtered_count, 1);
        assert_eq!(mcp_rows.entries[0].id, "e4");

        // `LIKE` escaping for `%` and `_`
        let pct_rows = store
            .list(&CommandLogFilter {
                limit: 10,
                query: Some("100%".to_string()),
                ..Default::default()
            })
            .unwrap();
        assert_eq!(pct_rows.filtered_count, 1);
        assert_eq!(pct_rows.entries[0].id, "e5");

        let hooks = store
            .list(&CommandLogFilter {
                limit: 10,
                source: Some("hook".to_string()),
                ..Default::default()
            })
            .unwrap();
        assert_eq!(hooks.entries.len(), 1);
        assert_eq!(hooks.entries[0].id, "e2");

        let workers = store
            .list(&CommandLogFilter {
                limit: 10,
                source: Some("worker".to_string()),
                ..Default::default()
            })
            .unwrap();
        assert_eq!(workers.entries.len(), 1);
        assert_eq!(workers.entries[0].id, "e3");

        let failed = store
            .list(&CommandLogFilter {
                limit: 10,
                ok: Some(false),
                ..Default::default()
            })
            .unwrap();
        assert_eq!(failed.entries.len(), 1);
        assert_eq!(failed.entries[0].id, "e3");

        let tail = store.list_after_seq(s1, 10).unwrap();
        assert_eq!(tail.len(), 4);
        assert_eq!(tail[0].seq, s2);
        assert_eq!(tail[2].seq, s4);

        store.clear().unwrap();
        let after_clear = store
            .list(&CommandLogFilter {
                limit: 10,
                ..Default::default()
            })
            .unwrap();
        assert_eq!(after_clear.total_count, 0);
        assert_eq!(after_clear.filtered_count, 0);
        assert!(!after_clear.has_more);
        assert!(after_clear.entries.is_empty());
    }

    #[test]
    fn append_caps_command_line_argv_and_metadata_sizes() {
        let dir = tempdir().unwrap();
        let store = CommandLogStore::open_at_lazy(dir.path().join("logs.db"));
        let entry = CommandLogEntry {
            command_line: "flock send ".to_string() + &"a".repeat(12_000),
            argv: vec!["send".to_string(), "b".repeat(8_000), "tail".to_string()],
            command: "x".repeat(2_000),
            cwd: Some("/tmp/".to_string() + &"d".repeat(2_000)),
            ..make_entry("big", 1000, "cli", "send", true)
        };
        store.append_with_options(&entry, 150, false).unwrap();

        let listed = store.list(&CommandLogFilter::default()).unwrap();
        let got = &listed.entries[0];
        assert!(got.command_line.len() <= COMMAND_LOG_MAX_COMMAND_LINE_BYTES);
        assert!(got.command.len() <= COMMAND_LOG_MAX_META_BYTES);
        assert!(got.cwd.as_ref().unwrap().len() <= COMMAND_LOG_MAX_META_BYTES);
        let argv_bytes: usize = got.argv.iter().map(String::len).sum();
        assert!(argv_bytes <= COMMAND_LOG_MAX_ARG_BYTES * 2);
    }

    #[test]
    fn prune_enforces_3day_and_dual_cap_across_cli_and_hook() {
        let dir = tempdir().unwrap();
        let store = CommandLogStore::open_at(dir.path().join("logs.db")).unwrap();

        let now = 1_800_000_000_000i64;
        let four_days_ago = now - 4 * 86_400_000;
        let two_days_ago = now - 2 * 86_400_000;
        let two_days_ago_hook = now - 25 * 3_600_000;

        // Old CLI (>3d) -> pruned; old hook (>24h) -> pruned.
        store
            .append(&make_entry("cli-old", four_days_ago, "cli", "status", true), 500)
            .unwrap();
        store
            .append(&make_entry("hook-old", two_days_ago_hook, "hook", "agy hook", true), 150)
            .unwrap();

        // Insert 2050 fresh non-hook (CLI + MCP) rows; cap must keep latest 2000.
        for i in 0..2050 {
            let src = if i % 2 == 0 { "cli" } else { "mcp:antigravity" };
            store
                .append(
                    &make_entry(&format!("cli-{i}"), two_days_ago + i, src, "doctor", true),
                    500,
                )
                .unwrap();
        }

        // Insert 350 recent hooks; pruning must cap hooks to 300 while keeping CLI intact.
        for i in 0..350 {
            store
                .append(
                    &make_entry(&format!("hook-{i}"), now - 1000 + i, "hook", "agy hook", true),
                    150,
                )
                .unwrap();
        }

        store.prune_at_now(now).unwrap();

        let mut all_cli_count = 0usize;
        let mut before_seq: Option<i64> = None;
        let mut newest_cli_id = String::new();
        let mut oldest_cli_id = String::new();
        loop {
            let page = store
                .list(&CommandLogFilter {
                    limit: 500,
                    before_seq,
                    source: Some("cli".to_string()),
                    ..Default::default()
                })
                .unwrap();
            if newest_cli_id.is_empty() && !page.entries.is_empty() {
                newest_cli_id = page.entries[0].id.clone();
            }
            if let Some(last) = page.entries.last() {
                oldest_cli_id = last.id.clone();
                before_seq = Some(last.seq);
            }
            all_cli_count += page.entries.len();
            if !page.has_more {
                break;
            }
        }
        // Half of 2000 kept non-hook rows are `cli` (even indices), half are `mcp:antigravity`
        let mcp_page = store
            .list(&CommandLogFilter {
                limit: 500,
                source: Some("mcp".to_string()),
                ..Default::default()
            })
            .unwrap();
        assert_eq!(all_cli_count + mcp_page.filtered_count, COMMAND_LOG_MAX_CLI_ENTRIES);
        assert_eq!(newest_cli_id, "cli-2048");
        assert_eq!(oldest_cli_id, "cli-50");

        let hook_rows = store
            .list(&CommandLogFilter {
                limit: 500,
                source: Some("hook".to_string()),
                ..Default::default()
            })
            .unwrap();
        assert_eq!(hook_rows.entries.len(), COMMAND_LOG_MAX_HOOK_ENTRIES);
        assert_eq!(hook_rows.entries[0].id, "hook-349");
        assert_eq!(hook_rows.entries[299].id, "hook-50");
    }
}
