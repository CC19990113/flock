//! [`ZCodeSessionScanner`] implementing [`flock_sessiongraph::SessionSourceScanner`].
//!
//! Reads sessions strictly read-only from `<zcode_home>/cli/db/db.sqlite` under
//! unified `source_id = "zcode"`. Uses `DiscoveredPayload::Preparsed(ParsedSession)`
//! with synthetic `source_path = "<db_path>#<session_id>"` so multi-session SQLite
//! updates increment cleanly and `extract_work_record` can load per-turn steps directly
//! by `req.session_id`.

use crate::layout::{
    ZCODE_SESSIONGRAPH_DISPLAY_NAME, ZCODE_SESSIONGRAPH_SOURCE_ID, ZCodeLayout,
    normalize_workspace_path, validate_session_id,
};
use crate::session_log::{
    ZCodeDbError, clip_entry, extract_work_record_from_zcode_db, read_zcode_raw_event,
    read_zcode_session_data, split_zcode_source_path, to_parsed_session, with_snapshot,
    zcode_db_has_session,
};
use flock_sessiongraph::{
    DiscoveredPayload, DiscoveredSession, ParseLimits, ParsedSession, SessionGraphConfig,
    SessionGraphError, SessionSourceScanner, WorkRecordRequest, WorkRecordResult,
};
use serde_json::Value;
use std::path::{Path, PathBuf};

/// A database-wide failure or a problem confined to one session.
#[derive(Debug, Clone)]
pub struct ZCodeScanDiagnostic {
    pub session_id: Option<String>,
    pub error: ZCodeDbError,
}

#[derive(Debug, Default)]
pub struct ZCodeScanReport {
    pub sessions: Vec<DiscoveredSession>,
    pub user_version: Option<i64>,
    pub diagnostics: Vec<ZCodeScanDiagnostic>,
    pub clipped_rows: usize,
}

impl ZCodeScanReport {
    pub fn is_healthy(&self) -> bool {
        self.diagnostics.is_empty() && self.clipped_rows == 0
    }

    fn record(&mut self, id: Option<&str>, error: ZCodeDbError) {
        self.diagnostics.push(ZCodeScanDiagnostic {
            session_id: id.map(str::to_owned),
            error,
        });
    }
}

/// SessionGraph scanner for ZCode (`source_id = "zcode"`).
#[derive(Debug, Default)]
pub struct ZCodeSessionScanner {
    /// Optional explicit layout (used in hermetic tests or custom `$ZCODE_HOME`).
    layout: Option<ZCodeLayout>,
}

impl ZCodeSessionScanner {
    /// Creates a scanner resolving `$ZCODE_HOME` / `~/.zcode` from environment variables.
    pub fn new() -> Self {
        Self::default()
    }

    /// Creates a scanner pinned to an explicit [`ZCodeLayout`].
    pub fn with_layout(layout: ZCodeLayout) -> Self {
        Self {
            layout: Some(layout),
        }
    }

    /// Scan on one private snapshot, preserving database and per-session errors.
    pub fn scan_with_health(&self, config: &SessionGraphConfig) -> ZCodeScanReport {
        scan_with_limits(
            &self.resolve_layout(),
            ParseLimits {
                max_entry_chars: config.max_entry_chars.max(16_384),
                tool_call_chars: config.tool_call_chars.max(1_024),
            },
        )
    }

    fn resolve_layout(&self) -> ZCodeLayout {
        self.layout.clone().unwrap_or_else(ZCodeLayout::from_env)
    }
}

impl SessionSourceScanner for ZCodeSessionScanner {
    fn source_id(&self) -> &'static str {
        ZCODE_SESSIONGRAPH_SOURCE_ID
    }

    fn display_name(&self) -> &'static str {
        ZCODE_SESSIONGRAPH_DISPLAY_NAME
    }

    fn read_raw_event(
        &self,
        source_path: &Path,
        seq: i64,
    ) -> flock_sessiongraph::Result<Option<serde_json::Value>> {
        read_raw_event_from_source(source_path, seq)
    }

    fn root_path(&self, _config: &SessionGraphConfig) -> Option<PathBuf> {
        Some(self.resolve_layout().cli_db_path())
    }

    fn scan_with_health(
        &self,
        config: &SessionGraphConfig,
    ) -> flock_sessiongraph::ScanOutcome<DiscoveredSession> {
        use flock_sessiongraph::{ScanHealth, ScanIssue, ScanOutcome};
        let report = ZCodeSessionScanner::scan_with_health(self, config);
        let root = self.resolve_layout().cli_db_path();
        let mut issues: Vec<_> = report
            .diagnostics
            .into_iter()
            .map(|issue| ScanIssue {
                path: root.clone(),
                health: ScanHealth::IoError,
                message: issue.error.to_string(),
            })
            .collect();
        if report.clipped_rows > 0 {
            issues.push(ScanIssue {
                path: root.clone(),
                health: ScanHealth::Partial,
                message: format!("{} clipped rows", report.clipped_rows),
            });
        }
        ScanOutcome::from_parts(report.sessions, issues, Some(root))
    }

    fn scan(&self, config: &SessionGraphConfig) -> Vec<DiscoveredSession> {
        self.scan_with_health(config).sessions
    }

    fn parse(
        &self,
        discovered: &DiscoveredSession,
        limits: &ParseLimits,
    ) -> Result<ParsedSession, String> {
        if let DiscoveredPayload::Preparsed(ref session) = discovered.payload {
            // Keep events and watermarks on the very same revision, even if the
            // writer has checkpointed or removed the database since discovery.
            let mut parsed = session.clone();
            for entry in &mut parsed.entries {
                clip_entry(entry, limits);
            }
            return Ok(parsed);
        }

        let layout = self.resolve_layout();
        let parsed = read_zcode_session_data(&layout.cli_db_path(), &discovered.id_fallback)?;
        Ok(to_parsed_session(&parsed, limits))
    }

    fn locate_session_log(
        &self,
        _config: &SessionGraphConfig,
        session_id: &str,
    ) -> Option<PathBuf> {
        if !validate_session_id(session_id) {
            return None;
        }
        let layout = self.resolve_layout();
        locate_zcode_session_db(&layout, session_id)
    }

    fn extract_work_record(
        &self,
        source_path: &Path,
        req: &WorkRecordRequest,
    ) -> flock_sessiongraph::Result<Option<WorkRecordResult>> {
        extract_work_record_from_zcode_db(source_path, req)
    }
}

/// Reads one raw event from a ZCode synthetic source path `<db.sqlite>#<session_id>`
/// strictly read-only (`SQLITE_OPEN_READ_ONLY`).
pub fn read_raw_event_from_source(
    source_path: &Path,
    seq: i64,
) -> flock_sessiongraph::Result<Option<Value>> {
    if seq < 0 {
        return Ok(None);
    }
    let Some((db, sid)) = split_zcode_source_path(source_path) else {
        return Ok(None);
    };
    read_zcode_raw_event(db, sid, seq).map_err(SessionGraphError::Io)
}

/// Scans `<zcode_home>/cli/db/db.sqlite` strictly read-only for SessionGraph indexing.
pub fn scan_zcode_sessions(zcode_home: &Path) -> Vec<DiscoveredSession> {
    let layout = ZCodeLayout::from_roots(zcode_home.parent().unwrap_or(zcode_home), zcode_home);
    scan_zcode_sessions_with_layout(&layout)
}

/// Scans `<layout.zcode_home>/cli/db/db.sqlite` strictly read-only.
pub fn scan_zcode_sessions_with_layout(layout: &ZCodeLayout) -> Vec<DiscoveredSession> {
    scan_with_health(layout).sessions
}

/// Scan with the standalone scanner's default parse limits.
pub fn scan_with_health(layout: &ZCodeLayout) -> ZCodeScanReport {
    scan_with_limits(
        layout,
        ParseLimits {
            max_entry_chars: 16_384,
            tool_call_chars: 1_024,
        },
    )
}

fn scan_with_limits(layout: &ZCodeLayout, limits: ParseLimits) -> ZCodeScanReport {
    let db_path = layout.cli_db_path();
    let db_parent = db_path.parent().unwrap_or(&layout.zcode_home);
    let report = with_snapshot(&db_path, |reader| {
        let snap = reader.snapshot()?;
        reader.check_events()?;
        let mut report = ZCodeScanReport {
            sessions: Vec::with_capacity(snap.sessions.len()),
            user_version: Some(reader.user_version),
            ..Default::default()
        };
        for s in snap.sessions {
            if !validate_session_id(&s.id) {
                report.record(None, ZCodeDbError::Query("invalid session id".into()));
                continue;
            }
            let data = match reader.index_session(&s, limits) {
                Ok(data) => data,
                Err(e) => {
                    report.record(Some(&s.id), e);
                    continue;
                }
            };
            report.clipped_rows += data.clipped_rows;
            if data.malformed_rows > 0 {
                report.record(
                    Some(&s.id),
                    ZCodeDbError::Query(format!(
                        "{} malformed message/part rows",
                        data.malformed_rows
                    )),
                );
            }
            let parsed = to_parsed_session(&data, &limits);
            report.sessions.push(DiscoveredSession {
                source: ZCODE_SESSIONGRAPH_SOURCE_ID,
                source_path: format!("{}#{}", db_path.display(), s.id),
                session_dir: db_parent.to_path_buf(),
                file_path: db_path.clone(),
                workspace_fallback: normalize_workspace_path(&parsed.cwd),
                id_fallback: s.id,
                mtime: parsed.last_at.max(s.time_updated).max(snap.mtime_ms),
                size: snap.size_bytes,
                payload: DiscoveredPayload::Preparsed(parsed),
            });
        }
        Ok(report)
    })
    .unwrap_or_else(|error| {
        let mut report = ZCodeScanReport::default();
        report.record(None, error);
        report
    });
    for issue in &report.diagnostics {
        tracing::warn!(session_id = ?issue.session_id, error = %issue.error, "ZCode scan incomplete");
    }
    if report.clipped_rows > 0 {
        tracing::warn!(
            clipped_rows = report.clipped_rows,
            "ZCode scan skipped oversized JSON rows"
        );
    }
    report
}

/// Locates `<zcode_home>/cli/db/db.sqlite` if it contains an active session matching `session_id`.
pub fn locate_zcode_session_db(layout: &ZCodeLayout, session_id: &str) -> Option<PathBuf> {
    if !validate_session_id(session_id) {
        return None;
    }
    let db_path = layout.cli_db_path();
    zcode_db_has_session(&db_path, session_id).then_some(db_path)
}

#[cfg(test)]
mod tests {
    use super::*;
    use rusqlite::Connection;
    use tempfile::TempDir;

    #[test]
    fn parse_captures_zcode_tool_result_and_reads_sqlite_raw_event() {
        let tmp = TempDir::new().unwrap();
        let zhome = tmp.path().join(".zcode");
        let db_dir = zhome.join("cli").join("db");
        std::fs::create_dir_all(&db_dir).unwrap();
        let db_path = db_dir.join("db.sqlite");

        let conn = Connection::open(&db_path).unwrap();
        conn.execute_batch(
            "CREATE TABLE session (
                id TEXT PRIMARY KEY,
                directory TEXT,
                path TEXT,
                owner_project_path TEXT,
                title TEXT,
                time_created INTEGER,
                time_updated INTEGER,
                task_type TEXT,
                time_deleted INTEGER
            );
            CREATE TABLE message (
                id TEXT PRIMARY KEY,
                session_id TEXT,
                sequence INTEGER,
                time_created INTEGER,
                data TEXT
            );
            CREATE TABLE part (
                id TEXT PRIMARY KEY,
                session_id TEXT,
                message_id TEXT,
                sequence INTEGER,
                time_created INTEGER,
                data TEXT
            );",
        )
        .unwrap();
        conn.execute(
            "INSERT INTO session VALUES ('ses-1', '/repo', '', '', 'ZCode TR', 1000, 2000, NULL, NULL)",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO message VALUES ('m1', 'ses-1', 1, 1001, ?1)",
            [serde_json::json!({"role":"user","time":{"created":1001}}).to_string()],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO part VALUES ('p1', 'ses-1', 'm1', 1, 1001, ?1)",
            [serde_json::json!({"type":"text","text":"run tests"}).to_string()],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO message VALUES ('m2', 'ses-1', 2, 1002, ?1)",
            [serde_json::json!({"role":"assistant","time":{"created":1002}}).to_string()],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO part VALUES ('p2', 'ses-1', 'm2', 1, 1002, ?1)",
            [serde_json::json!({"type":"reasoning","text":"thinking"}).to_string()],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO part VALUES ('p3', 'ses-1', 'm2', 2, 1003, ?1)",
            [serde_json::json!({
                "type": "tool",
                "callId": "c1",
                "tool": "bash",
                "state": {"status": "error", "input": {"cmd": "cargo test"}, "output": "exit code 101"}
            })
            .to_string()],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO part VALUES ('p4', 'ses-1', 'm2', 3, 1004, ?1)",
            [serde_json::json!({"type":"text","text":"done checking"}).to_string()],
        )
        .unwrap();
        drop(conn);

        let layout = ZCodeLayout::from_roots(tmp.path(), &zhome);
        let sessions = scan_zcode_sessions_with_layout(&layout);
        assert_eq!(sessions.len(), 1);
        if let DiscoveredPayload::Preparsed(ref ps) = sessions[0].payload {
            let tr = ps.entries.iter().find(|e| e.kind == "tool_result").unwrap();
            assert_eq!(tr.seq, 4);
            assert_eq!(tr.text, "[bash error] exit code 101");
        } else {
            panic!("expected preparsed session");
        }

        let synthetic = PathBuf::from(format!("{}#ses-1", db_path.display()));
        let ev0 = read_raw_event_from_source(&synthetic, 0).unwrap().unwrap();
        assert_eq!(ev0["type"], "session");
        assert_eq!(ev0["data"]["id"], "ses-1");
        let ev1 = read_raw_event_from_source(&synthetic, 1).unwrap().unwrap();
        assert_eq!(ev1["type"], "user_message");
        let ev2 = read_raw_event_from_source(&synthetic, 2).unwrap().unwrap();
        assert_eq!(ev2["type"], "reasoning");
        let ev3 = read_raw_event_from_source(&synthetic, 3).unwrap().unwrap();
        assert_eq!(ev3["type"], "tool_call");
        let ev4 = read_raw_event_from_source(&synthetic, 4).unwrap().unwrap();
        assert_eq!(ev4["type"], "tool_result");
        assert_eq!(ev4["data"]["state"]["output"], "exit code 101");
        let ev5 = read_raw_event_from_source(&synthetic, 5).unwrap().unwrap();
        assert_eq!(ev5["type"], "assistant_message");

        assert!(
            read_raw_event_from_source(&synthetic, 99)
                .unwrap()
                .is_none()
        );
        assert!(
            read_raw_event_from_source(&synthetic, -1)
                .unwrap()
                .is_none()
        );
        assert!(read_raw_event_from_source(&db_path, 1).unwrap().is_none());
    }
}
