use flock_core::{
    command_log_db_path, now_unix_ms, redact_secrets, truncate_utf8_bytes, CommandLogEntry,
    CommandLogsResponse, FlockError, Result, COMMAND_LOG_HOOK_RETENTION_HOURS,
    COMMAND_LOG_MAX_CLI_ENTRIES, COMMAND_LOG_MAX_HOOK_ENTRIES, COMMAND_LOG_MAX_OUTPUT_BYTES,
    COMMAND_LOG_RETENTION_DAYS,
};
use rusqlite::types::Value as SqlValue;
use rusqlite::{params, params_from_iter, Connection};
use std::path::{Path, PathBuf};
use std::time::Duration;

#[derive(Debug, Clone, Default)]
pub struct CommandLogFilter {
    pub limit: usize,
    pub query: Option<String>,
    pub command: Option<String>,
    pub source: Option<String>,
    pub ok: Option<bool>,
}

/// Dedicated SQLite store at `$FLOCK_HOME/logs/logs.db` for all `flock` CLI invocations.
/// Physically isolated from `flock.db` to prevent write-lock contention.
#[derive(Debug, Clone)]
pub struct CommandLogStore {
    path: PathBuf,
}

impl CommandLogStore {
    pub fn open_at(path: PathBuf) -> Result<Self> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let store = Self { path };
        let conn = store.open_connection(3000)?;
        init_schema(&conn)?;
        Ok(store)
    }

    pub fn open_default() -> Result<Self> {
        Self::open_at(command_log_db_path())
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    fn open_connection(&self, busy_timeout_ms: u64) -> Result<Connection> {
        let conn = Connection::open(&self.path).map_err(sql_err)?;
        conn.busy_timeout(Duration::from_millis(busy_timeout_ms))
            .map_err(sql_err)?;
        // Set incremental auto_vacuum before table creation on fresh databases; no-op afterwards.
        let _ = conn.execute_batch(
            "PRAGMA auto_vacuum = INCREMENTAL;
             PRAGMA journal_mode = WAL;
             PRAGMA synchronous = NORMAL;",
        );
        Ok(conn)
    }

    /// Appends a sanitized command log entry, returning its monotonic `seq`.
    /// Runs automatic dual-cap / TTL pruning every 20th insert.
    pub fn append(&self, entry: &CommandLogEntry, busy_timeout_ms: u64) -> Result<i64> {
        let conn = self.open_connection(busy_timeout_ms)?;
        init_schema(&conn)?;

        let clean_argv: Vec<String> = entry.argv.iter().map(|a| redact_secrets(a)).collect();
        let argv_json = serde_json::to_string(&clean_argv)?;
        let clean_cmd_line = redact_secrets(&entry.command_line);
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
                entry.command,
                argv_json,
                clean_cmd_line,
                entry.cwd,
                entry.source,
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
        if seq % 20 == 0 {
            let _ = prune_with_conn(&conn, now_unix_ms());
        }
        Ok(seq)
    }

    pub fn prune(&self) -> Result<usize> {
        self.prune_at_now(now_unix_ms())
    }

    pub fn prune_at_now(&self, now_ms: i64) -> Result<usize> {
        let conn = self.open_connection(1500)?;
        init_schema(&conn)?;
        prune_with_conn(&conn, now_ms)
    }

    pub fn list(&self, filter: &CommandLogFilter) -> Result<CommandLogsResponse> {
        let conn = self.open_connection(1500)?;
        init_schema(&conn)?;

        let limit = filter.limit.clamp(1, 500);
        let mut clauses: Vec<String> = Vec::new();
        let mut args: Vec<SqlValue> = Vec::new();

        if let Some(ref src) = filter.source {
            let trimmed = src.trim();
            if !trimmed.is_empty() {
                if trimmed == "worker" {
                    clauses.push("source LIKE ?".to_string());
                    args.push(SqlValue::Text("worker:%".to_string()));
                } else {
                    clauses.push("source = ?".to_string());
                    args.push(SqlValue::Text(trimmed.to_string()));
                }
            }
        }

        if let Some(ok) = filter.ok {
            clauses.push("ok = ?".to_string());
            args.push(SqlValue::Integer(if ok { 1 } else { 0 }));
        }

        if let Some(ref cmd) = filter.command {
            let trimmed = cmd.trim();
            if !trimmed.is_empty() {
                clauses.push("command LIKE ?".to_string());
                args.push(SqlValue::Text(format!("{trimmed}%")));
            }
        }

        if let Some(ref q) = filter.query {
            let trimmed = q.trim();
            if !trimmed.is_empty() {
                let pat = format!("%{}%", trimmed.to_ascii_lowercase());
                clauses.push(
                    "(LOWER(command_line) LIKE ? OR LOWER(command) LIKE ? OR LOWER(output) LIKE ? OR LOWER(COALESCE(error, '')) LIKE ? OR LOWER(COALESCE(cwd, '')) LIKE ? OR LOWER(source) LIKE ?)".to_string(),
                );
                for _ in 0..6 {
                    args.push(SqlValue::Text(pat.clone()));
                }
            }
        }

        let where_sql = if clauses.is_empty() {
            String::new()
        } else {
            format!("WHERE {}", clauses.join(" AND "))
        };
        let sql = format!(
            "SELECT seq, id, timestamp_ms, command, argv_json, command_line, cwd, source, pid, exit_code, ok, duration_ms, output, error
             FROM command_logs {where_sql}
             ORDER BY seq DESC
             LIMIT ?"
        );
        args.push(SqlValue::Integer(limit as i64));

        let mut stmt = conn.prepare(&sql).map_err(sql_err)?;
        let rows = stmt
            .query_map(params_from_iter(args.iter()), row_to_entry)
            .map_err(sql_err)?;
        let mut entries = Vec::new();
        for r in rows {
            entries.push(r.map_err(sql_err)?);
        }

        let total_count: i64 = conn
            .query_row("SELECT COUNT(*) FROM command_logs", [], |r| r.get(0))
            .map_err(sql_err)?;

        Ok(CommandLogsResponse {
            db_path: self.path.display().to_string(),
            db_bytes: total_db_bytes(&self.path),
            total_count: total_count.max(0) as usize,
            retention_days: COMMAND_LOG_RETENTION_DAYS,
            max_cli_entries: COMMAND_LOG_MAX_CLI_ENTRIES,
            max_hook_entries: COMMAND_LOG_MAX_HOOK_ENTRIES,
            entries,
        })
    }

    pub fn list_after_seq(&self, after_seq: i64, limit: usize) -> Result<Vec<CommandLogEntry>> {
        let conn = self.open_connection(1000)?;
        init_schema(&conn)?;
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

    pub fn max_seq(&self) -> Result<i64> {
        let conn = self.open_connection(1000)?;
        init_schema(&conn)?;
        let seq: i64 = conn
            .query_row("SELECT COALESCE(MAX(seq), 0) FROM command_logs", [], |r| {
                r.get(0)
            })
            .map_err(sql_err)?;
        Ok(seq)
    }

    pub fn clear(&self) -> Result<()> {
        let conn = self.open_connection(3000)?;
        init_schema(&conn)?;
        conn.execute("DELETE FROM command_logs", [])
            .map_err(sql_err)?;
        let _ = conn.execute_batch("PRAGMA wal_checkpoint(TRUNCATE); VACUUM;");
        Ok(())
    }
}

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
    let shm_path = PathBuf::from(format!("{}-shm", db_path.display()));
    let wal = std::fs::metadata(wal_path).map(|m| m.len()).unwrap_or(0);
    let shm = std::fs::metadata(shm_path).map(|m| m.len()).unwrap_or(0);
    base + wal + shm
}

fn sql_err(err: rusqlite::Error) -> FlockError {
    FlockError::Storage(err.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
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
    fn append_list_filter_and_tail_work_newest_first() {
        let dir = tempdir().unwrap();
        let store = CommandLogStore::open_at(dir.path().join("logs.db")).unwrap();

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
        let s3 = store
            .append(&make_entry("e3", 3000, "worker:claude", "goal report", false), 500)
            .unwrap();

        assert_eq!(store.max_seq().unwrap(), s3);

        let all = store
            .list(&CommandLogFilter {
                limit: 10,
                ..Default::default()
            })
            .unwrap();
        assert_eq!(all.total_count, 3);
        assert_eq!(all.entries.len(), 3);
        assert_eq!(all.entries[0].id, "e3");
        assert_eq!(all.entries[2].id, "e1");
        assert!(!all.entries[2].command_line.contains("topsecret123"));
        assert!(!all.entries[2].output.contains("topsecret123"));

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
        assert_eq!(tail.len(), 2);
        assert_eq!(tail[0].seq, s2);
        assert_eq!(tail[1].seq, s3);

        store.clear().unwrap();
        let after_clear = store
            .list(&CommandLogFilter {
                limit: 10,
                ..Default::default()
            })
            .unwrap();
        assert_eq!(after_clear.total_count, 0);
        assert!(after_clear.entries.is_empty());
    }

    #[test]
    fn prune_enforces_3day_and_dual_cap_without_evicting_cli() {
        let dir = tempdir().unwrap();
        let store = CommandLogStore::open_at(dir.path().join("logs.db")).unwrap();

        let now = 1_800_000_000_000i64;
        let four_days_ago = now - 4 * 86_400_000;
        let two_days_ago = now - 2 * 86_400_000;
        let two_days_ago_hook = now - 25 * 3_600_000;

        // Old CLI (>3d) -> pruned; fresh CLI (<3d) -> kept; old hook (>24h) -> pruned.
        store
            .append(&make_entry("cli-old", four_days_ago, "cli", "status", true), 500)
            .unwrap();
        store
            .append(&make_entry("cli-fresh", two_days_ago, "cli", "doctor", true), 500)
            .unwrap();
        store
            .append(&make_entry("hook-old", two_days_ago_hook, "hook", "agy hook", true), 150)
            .unwrap();

        // Insert 350 recent hooks; pruning must cap hooks to 300 while keeping cli-fresh intact.
        for i in 0..350 {
            store
                .append(
                    &make_entry(&format!("hook-{i}"), now - 1000 + i, "hook", "agy hook", true),
                    150,
                )
                .unwrap();
        }

        store.prune_at_now(now).unwrap();

        let cli_rows = store
            .list(&CommandLogFilter {
                limit: 50,
                source: Some("cli".to_string()),
                ..Default::default()
            })
            .unwrap();
        assert_eq!(cli_rows.entries.len(), 1);
        assert_eq!(cli_rows.entries[0].id, "cli-fresh");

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
