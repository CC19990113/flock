use crate::command_log::{CommandLogStore, sql_err, tighten_log_permissions};
use flock_core::{Result, now_unix_ms, redact_secrets, truncate_utf8_bytes};
use rusqlite::{Connection, named_params, params};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

pub const DIAGNOSTIC_LIMIT: usize = 8192;
pub const DIAGNOSTIC_DAYS: i64 = 3;

/// Diagnostics never need serialized payloads, headers, environment dumps or
/// query strings. Keep surrounding stack frames when dropping a sensitive line.
pub fn clean_diagnostic(text: &str, limit: usize) -> String {
    let bounded = truncate_utf8_bytes(text, limit);
    let cleaned = bounded
        .lines()
        .map(|line| {
            let lower = line.to_ascii_lowercase();
            if [
                "authorization",
                "password",
                "secret",
                "token",
                "cookie",
                "api_key",
                "api-key",
                "apikey",
                "body=",
                "body:",
                "payload",
                "headers",
                "content=",
                "prompt=",
                "env=",
                "environment=",
                "://",
                "{",
                "-----begin",
            ]
            .iter()
            .any(|field| lower.contains(field))
            {
                "[redacted]"
            } else {
                line
            }
        })
        .collect::<Vec<_>>()
        .join("\n");
    truncate_utf8_bytes(&redact_secrets(&cleaned), limit)
}

#[derive(Clone, Copy, Debug)]
pub enum LogSource {
    Daemon,
    Process,
    Native,
    Frontend,
}

#[derive(Clone, Copy, Debug)]
pub enum LogLevel {
    Error,
    Warn,
    Info,
    Debug,
    Trace,
}

#[derive(Clone, Debug)]
pub struct Diagnostic {
    // Keep the occurrence time separate from the enqueue fence. A late
    // report can legitimately describe an older event.
    created_us: i64,
    pub id: Uuid,
    pub timestamp_ms: i64,
    pub source: LogSource,
    pub level: LogLevel,
    pub component: String,
    pub pid: u32,
    pub message: String,
    pub error: Option<String>,
    pub exit_code: Option<i32>,
    pub correlation: Option<Uuid>,
}

impl Diagnostic {
    pub(crate) fn sanitize(&mut self) {
        self.component = clean_diagnostic(&self.component, 128);
        self.message = clean_diagnostic(&self.message, 2048);
        self.error = self.error.as_deref().map(|s| clean_diagnostic(s, 4096));
    }

    pub fn new(source: LogSource, level: LogLevel, component: &str, message: &str) -> Self {
        Self {
            created_us: chrono::Utc::now().timestamp_micros(),
            id: Uuid::new_v4(),
            timestamp_ms: now_unix_ms(),
            source,
            level,
            component: truncate_utf8_bytes(component, 128),
            pid: std::process::id(),
            message: truncate_utf8_bytes(message, 4096),
            error: None,
            exit_code: None,
            correlation: None,
        }
    }
}

#[derive(Default, Deserialize)]
pub struct TimelineQuery {
    pub limit: Option<usize>,
    pub before_ms: Option<i64>,
    pub before_seq: Option<i64>,
    pub after_seq: Option<i64>,
    pub source: Option<String>,
    pub level: Option<String>,
    pub pid: Option<u32>,
    pub from_ms: Option<i64>,
    pub to_ms: Option<i64>,
    pub query: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct TimelineEntry {
    pub seq: i64,
    pub id: String,
    pub timestamp_ms: i64,
    pub source: String,
    pub level: String,
    pub component: String,
    pub pid: u32,
    pub message: String,
    pub error: Option<String>,
    pub exit_code: Option<i32>,
    pub correlation: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct TimelinePage {
    pub entries: Vec<TimelineEntry>,
    pub has_more: bool,
    pub cursor: i64,
    pub generation: i64,
    pub oldest_diagnostic: i64,
    pub oldest_command: i64,
}

impl CommandLogStore {
    fn timeline_connection(&self) -> Result<Connection> {
        let conn = self.open_connection(250)?;
        self.ensure_schema(&conn)?;
        tighten_log_permissions(self.path());
        // Install once, in the same transaction as the backfill. Existing CLI
        // binaries keep writing command_logs, including while Desktop is offline.
        let ready: bool = conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='timeline_state')",
            [], |row| row.get(0),
        ).map_err(sql_err)?;
        if ready {
            return Ok(conn);
        }
        conn.execute_batch(
            "BEGIN IMMEDIATE;
            CREATE TABLE IF NOT EXISTS timeline (
                seq INTEGER PRIMARY KEY AUTOINCREMENT,
                id TEXT NOT NULL, timestamp_ms INTEGER NOT NULL,
                source TEXT NOT NULL, level TEXT NOT NULL,
                component TEXT NOT NULL, pid INTEGER NOT NULL, message TEXT NOT NULL,
                error TEXT, exit_code INTEGER, correlation TEXT,
                UNIQUE(source, id)
            );
            CREATE INDEX IF NOT EXISTS timeline_time ON timeline(timestamp_ms DESC,seq DESC);
            CREATE INDEX IF NOT EXISTS timeline_diagnostic_seq ON timeline(seq) WHERE source!='command';
            CREATE INDEX IF NOT EXISTS timeline_command_seq ON timeline(seq) WHERE source='command';
            CREATE TABLE IF NOT EXISTS timeline_state (
                singleton INTEGER PRIMARY KEY CHECK(singleton=1), generation INTEGER NOT NULL,
                cleared_us INTEGER NOT NULL DEFAULT 0
            );
            INSERT OR IGNORE INTO timeline_state(singleton,generation) VALUES(1,abs(random()%1000000000));
            CREATE TRIGGER IF NOT EXISTS timeline_command_insert AFTER INSERT ON command_logs BEGIN
                INSERT INTO timeline(id,timestamp_ms,source,level,component,pid,message,exit_code)
                VALUES(NEW.id,NEW.timestamp_ms,'command',CASE NEW.ok WHEN 1 THEN 'INFO' ELSE 'ERROR' END,
                       NEW.source,NEW.pid,NEW.command,NEW.exit_code);
            END;
            CREATE TRIGGER IF NOT EXISTS timeline_command_delete AFTER DELETE ON command_logs BEGIN
                DELETE FROM timeline WHERE source='command' AND id=OLD.id;
                UPDATE timeline_state SET generation=generation+1 WHERE NOT EXISTS(SELECT 1 FROM command_logs);
            END;
            INSERT OR IGNORE INTO timeline(id,timestamp_ms,source,level,component,pid,message,exit_code)
                SELECT id,timestamp_ms,'command',CASE ok WHEN 1 THEN 'INFO' ELSE 'ERROR' END,
                    source,pid,command,exit_code FROM command_logs ORDER BY seq;
            COMMIT;"
        ).map_err(sql_err)?;
        Ok(conn)
    }

    pub fn append_diagnostics(&self, events: &[Diagnostic]) -> Result<()> {
        // Sanitize before acquiring the SQLite write lock. Never hold a
        // command writer up while looking up local redaction rules.
        let mut batch = events.to_vec();
        for event in &mut batch {
            event.sanitize();
        }
        self.append_clean_diagnostics(&batch)
    }
    pub(crate) fn append_clean_diagnostics(&self, events: &[Diagnostic]) -> Result<()> {
        Self::insert_batch(&mut self.timeline_connection()?, events)
    }

    fn insert_batch(conn: &mut Connection, events: &[Diagnostic]) -> Result<()> {
        let tx = conn
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
            .map_err(sql_err)?;
        let cleared_us: i64 = tx
            .query_row("SELECT cleared_us FROM timeline_state", [], |r| r.get(0))
            .map_err(sql_err)?;
        {
            let mut stmt = tx.prepare(
                "INSERT INTO timeline(id,timestamp_ms,source,level,component,pid,message,error,exit_code,correlation)
                 VALUES(?,?,?,?,?,?,?,?,?,?) ON CONFLICT(source,id) DO NOTHING"
            ).map_err(sql_err)?;
            for event in events.iter().filter(|e| e.created_us >= cleared_us) {
                stmt.execute(params![
                    event.id.to_string(),
                    event.timestamp_ms,
                    format!("{:?}", event.source).to_lowercase(),
                    format!("{:?}", event.level).to_uppercase(),
                    event.component,
                    event.pid,
                    event.message,
                    event.error,
                    event.exit_code,
                    event.correlation.map(|id| id.to_string()),
                ])
                .map_err(sql_err)?;
            }
        }
        tx.execute(
            "DELETE FROM timeline WHERE source!='command' AND timestamp_ms < ?",
            [now_unix_ms() - DIAGNOSTIC_DAYS * 86_400_000],
        )
        .map_err(sql_err)?;
        tx.execute(
            "DELETE FROM timeline WHERE source!='command' AND seq <= (
                SELECT seq FROM timeline WHERE source!='command' ORDER BY seq DESC LIMIT 1 OFFSET ?
             )",
            [DIAGNOSTIC_LIMIT as i64],
        )
        .map_err(sql_err)?;
        tx.commit().map_err(sql_err)
    }

    pub fn timeline(&self, query: &TimelineQuery) -> Result<TimelinePage> {
        let mut conn = self.timeline_connection()?;
        // Capture the sequence watermark and the page in one WAL read snapshot.
        // History follows event time. Live replay follows commit order, so late
        // arrivals (including long-running commands) cannot fall through a gap.
        let tx = conn.transaction().map_err(sql_err)?;
        let (generation, high, diagnostic, command): (i64, i64, Option<i64>, Option<i64>) = tx
            .query_row(
                "SELECT generation,COALESCE((SELECT seq FROM sqlite_sequence WHERE name='timeline'),0),
                    (SELECT MIN(seq) FROM timeline WHERE source!='command'),
                    (SELECT MIN(seq) FROM timeline WHERE source='command')
                 FROM timeline_state", [],
                |r| Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?)),
            ).map_err(sql_err)?;
        let limit = query.limit.unwrap_or(100).clamp(1, 250);
        let order = if query.after_seq.is_some() {
            "seq ASC"
        } else {
            "timestamp_ms DESC,seq DESC"
        };
        let mut stmt = tx.prepare(&format!(
            "SELECT seq,id,timestamp_ms,source,level,component,pid,message,error,exit_code,correlation
             FROM timeline
             WHERE seq > :after AND (timestamp_ms,seq) < (:before_ms,:before_seq)
               AND timestamp_ms BETWEEN :start AND :end
               AND (:source IS NULL OR source=:source)
               AND (:level IS NULL OR level=:level)
               AND (:pid IS NULL OR pid=:pid)
               AND (:q IS NULL OR instr(lower(message),lower(:q)) OR instr(lower(component),lower(:q))
                    OR instr(lower(error),lower(:q)) OR instr(lower(correlation),lower(:q))
                    OR instr(lower(id),lower(:q)))
             ORDER BY {order} LIMIT :limit"
        )).map_err(sql_err)?;
        let needle = query
            .query
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|s| truncate_utf8_bytes(s, 256));
        let mut entries = stmt
            .query_map(
                named_params! {
                    ":after": query.after_seq.unwrap_or(0),
                    ":before_ms": query.before_ms.unwrap_or(i64::MAX),
                    ":before_seq": query.before_seq.unwrap_or(i64::MAX),
                    ":start": query.from_ms.unwrap_or(i64::MIN),
                    ":end": query.to_ms.unwrap_or(i64::MAX),
                    ":source": query.source, ":level": query.level,
                    ":pid": query.pid, ":q": needle, ":limit": (limit+1) as i64,
                },
                |r| {
                    Ok(TimelineEntry {
                        seq: r.get(0)?,
                        id: r.get(1)?,
                        timestamp_ms: r.get(2)?,
                        source: r.get(3)?,
                        level: r.get(4)?,
                        component: r.get(5)?,
                        pid: r.get(6)?,
                        message: r.get(7)?,
                        error: r.get(8)?,
                        exit_code: r.get(9)?,
                        correlation: r.get(10)?,
                    })
                },
            )
            .map_err(sql_err)?
            .collect::<rusqlite::Result<Vec<_>>>()
            .map_err(sql_err)?;
        let has_more = entries.len() > limit;
        entries.truncate(limit);
        let cursor = if has_more && query.after_seq.is_some() {
            entries[limit - 1].seq
        } else {
            high
        };
        Ok(TimelinePage {
            entries,
            has_more,
            cursor,
            generation,
            oldest_diagnostic: diagnostic.unwrap_or(high + 1),
            oldest_command: command.unwrap_or(high + 1),
        })
    }

    pub fn clear_diagnostics(&self) -> Result<()> {
        let mut conn = self.timeline_connection()?;
        let tx = conn
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
            .map_err(sql_err)?;
        tx.execute("DELETE FROM timeline WHERE source != 'command'", [])
            .map_err(sql_err)?;
        tx.execute(
            "UPDATE timeline_state SET generation=generation+1,cleared_us=?",
            [chrono::Utc::now().timestamp_micros()],
        )
        .map_err(sql_err)?;
        tx.commit().map_err(sql_err)?;
        let _ =
            conn.execute_batch("PRAGMA incremental_vacuum(256); PRAGMA wal_checkpoint(PASSIVE);");
        Ok(())
    }
}

/// Shared by the admin HTTP route and main-window IPC. No free-form JavaScript
/// strings, URL, error body or renderer state can cross this boundary.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FrontendReport {
    kind: FrontendKind,
    category: ErrorCategory,
    #[serde(default)]
    frames: Vec<[u32; 2]>,
    status: Option<u16>,
}

#[derive(Deserialize, Debug)]
#[serde(rename_all = "lowercase")]
enum FrontendKind {
    Render,
    Window,
    Rejection,
    Request,
    Invoke,
    Startup,
}

#[derive(Deserialize, Debug)]
enum ErrorCategory {
    Error,
    TypeError,
    RangeError,
    SyntaxError,
    ReferenceError,
    Network,
    Http,
}

impl FrontendReport {
    pub fn into_diagnostic(self) -> Diagnostic {
        let mut message = format!("{:?}", self.category);
        if let Some(status @ 100..=599) = self.status {
            message.push_str(&format!(" {status}"));
        }
        let mut event = Diagnostic::new(
            LogSource::Frontend,
            LogLevel::Error,
            &format!("{:?}", self.kind).to_ascii_lowercase(),
            &message,
        );
        if !self.frames.is_empty() {
            event.error = Some(
                self.frames
                    .into_iter()
                    .take(8)
                    .map(|[line, col]| format!("at {line}:{col}"))
                    .collect::<Vec<_>>()
                    .join("\n"),
            );
        }
        event
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sqlite_full_rolls_back_the_whole_batch() {
        let dir = tempfile::tempdir().unwrap();
        let store = CommandLogStore::open_at(dir.path().join("logs.db")).unwrap();
        let mut conn = store.timeline_connection().unwrap();
        let pages: i64 = conn
            .query_row("PRAGMA page_count", [], |r| r.get(0))
            .unwrap();
        conn.pragma_update(None, "max_page_count", pages).unwrap();
        let batch = (0..20)
            .map(|_| {
                Diagnostic::new(
                    LogSource::Native,
                    LogLevel::Info,
                    "desktop",
                    &"x".repeat(2048),
                )
            })
            .collect::<Vec<_>>();
        let err = CommandLogStore::insert_batch(&mut conn, &batch).unwrap_err();
        assert!(err.to_string().contains("full"));
        drop(conn);
        assert!(
            store
                .timeline(&TimelineQuery::default())
                .unwrap()
                .entries
                .is_empty()
        );
        store.append_diagnostics(&batch[..1]).unwrap();
        assert_eq!(
            store
                .timeline(&TimelineQuery::default())
                .unwrap()
                .entries
                .len(),
            1
        );
    }
}
