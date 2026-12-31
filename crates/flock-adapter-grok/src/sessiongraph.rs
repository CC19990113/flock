//! [`GrokSessionScanner`] implementing [`flock_sessiongraph::SessionSourceScanner`].
//!
//! Discovers Grok Build (formerly Cursor) sessions from two tiers:
//! 1. **Primary (CLI JSONL)**: `<cursor_dir>/projects/*/agent-transcripts/<id>/<id>.jsonl`
//!    (plus subagent `.../subagents/<subId>.jsonl` and legacy `agent-transcripts/<id>.jsonl`),
//!    resolving `cwd` via `repo.json`, `acp-sessions/*/meta.json`, or slug decode.
//! 2. **Secondary (strictly read-only `SQLITE_OPEN_READ_ONLY`)**:
//!    `Cursor/User/workspaceStorage/*/workspace.json` + `state.vscdb` (`composer.composerData`)
//!    and `Cursor/User/globalStorage/state.vscdb` (`cursorDiskKV`: `composerData:<id>`,
//!    `bubbleId:<id>:<bubbleId>`), gracefully skipping missing/locked/encrypted DBs and
//!    deduplicating any session ID already seen in JSONL.

use crate::layout::{GROK_DISPLAY_NAME, GROK_PEER_ID, GrokLayout, validate_session_id};
use crate::session_log::{
    AcpSessionMeta, BoundedJsonlLines, extract_record_time, extract_work_record_from_grok_log,
    global_vscdb_has_composer, grok_fallback_id, grok_scan_issue, load_acp_session_metadata,
    parse_grok_log_file, read_global_vscdb_raw_event, read_workspace_vscdb_raw_event,
    resolve_project_cwd, scan_global_vscdb_composers_with_issues,
    scan_workspace_storage_composers_with_issues, subagent_parent, to_parsed_session,
};
use flock_sessiongraph::{
    DiscoveredPayload, DiscoveredSession, DiscoveredWorkspace, ParseLimits, ParsedEntry,
    ParsedSession, ScanIssue, ScanOutcome, SessionGraphConfig, SessionGraphError,
    SessionSourceScanner, WorkRecordRequest, WorkRecordResult,
};
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};
use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

const MAX_TRANSCRIPTS_WALK_DEPTH: u32 = 4;

/// First-class Grok Build (Cursor) scanner for Flock SessionGraph.
#[derive(Debug, Default)]
pub struct GrokSessionScanner {
    /// Optional explicit layout (used in hermetic tests or custom `$CURSOR_CONFIG_DIR`).
    layout: Option<GrokLayout>,
}

#[cfg(test)]
mod scan_health_tests {
    use super::*;
    use flock_sessiongraph::ScanHealth;
    use tempfile::TempDir;

    #[test]
    fn learning_excludes_grok_subagent_transcripts() {
        let tmp = TempDir::new().unwrap();
        let layout = GrokLayout::from_roots(tmp.path(), tmp.path().join("cursor"));
        let root = layout.projects_dir().join("repo/agent-transcripts/main");
        fs::create_dir_all(root.join("subagents")).unwrap();
        for (path, text) in [
            ("main.jsonl", "Always use yarn"),
            ("subagents/child.jsonl", "Always use pnpm"),
        ] {
            fs::write(
                root.join(path),
                json!({"role":"user", "cwd":"/repo", "message":{"content":text}}).to_string(),
            )
            .unwrap();
        }
        let db = tmp.path().join("index.db");
        let engine = flock_sessiongraph::SessionGraphEngine::with_scanners(
            SessionGraphConfig::isolated(&db),
            vec![Box::new(GrokSessionScanner::with_layout(layout))],
        );
        assert_eq!(engine.index(Default::default()).unwrap().sessions, 2);
        let inputs = flock_sessiongraph::query::recent_learning_inputs(&db, "/repo").unwrap();
        assert_eq!(inputs.len(), 1);
        assert_eq!(inputs[0].text, "Always use yarn");
        let conn = rusqlite::Connection::open(&db).unwrap();
        let row = conn
            .query_row(
                "SELECT parent_session, origin FROM session WHERE id='child'",
                [],
                |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)),
            )
            .unwrap();
        assert_eq!(row, ("main".into(), "subagent".into()));
        // Older indexes lack both flags until the next full scan.
        conn.execute_batch("UPDATE session SET parent_session=NULL, origin='grok'")
            .unwrap();
        assert_eq!(
            flock_sessiongraph::query::recent_learning_inputs(&db, "/repo")
                .unwrap()
                .len(),
            1
        );
    }

    #[test]
    fn scan_issue_preserves_io_classification() {
        let issue = |error| grok_scan_issue(Path::new("source"), error);
        assert_eq!(
            issue(std::io::ErrorKind::PermissionDenied.into()).health,
            ScanHealth::PermissionDenied
        );
        assert_eq!(issue(std::io::Error::other("read failed")).health, ScanHealth::IoError);
        #[cfg(windows)]
        assert_eq!(
            issue(std::io::Error::from_raw_os_error(32)).health,
            ScanHealth::SharingViolation
        );
    }

    #[test]
    fn failed_snapshot_and_unreadable_sqlite_schema_are_reported() {
        let tmp = TempDir::new().unwrap();
        let layout = GrokLayout::from_roots(tmp.path(), tmp.path().join("cursor"));
        fs::create_dir_all(layout.projects_dir()).unwrap();
        let db = layout.global_state_db_path();
        fs::create_dir_all(db.parent().unwrap()).unwrap();
        // SQLite accepts an empty file as an empty DB, but snapshotting its header fails.
        for contents in [b"".as_slice(), b"invalid database contents"] {
            fs::write(&db, contents).unwrap();
            let outcome = scan_grok_sessions_with_layout_health(&layout);
            assert_eq!(outcome.health, ScanHealth::IoError);
            assert_eq!(outcome.issues[0].path, db);
        }
    }

    #[test]
    fn failed_composer_queries_keep_jsonl_and_block_pruning() {
        let tmp = TempDir::new().unwrap();
        let layout = GrokLayout::from_roots(tmp.path(), tmp.path().join("cursor"));
        let transcripts = layout.projects_dir().join("repo/agent-transcripts");
        fs::create_dir_all(&transcripts).unwrap();
        fs::write(transcripts.join("session.jsonl"), b"{}\n").unwrap();
        let global = layout.global_state_db_path();
        let workspace = layout.workspace_storage_dir().join("repo/state.vscdb");
        for (db, table) in [(&global, "cursorDiskKV"), (&workspace, "ItemTable")] {
            fs::create_dir_all(db.parent().unwrap()).unwrap();
            // The schema is readable, but both composer queries need a value column.
            rusqlite::Connection::open(db)
                .unwrap()
                .execute_batch(&format!("CREATE TABLE {table}(key TEXT)"))
                .unwrap();
        }
        let outcome = scan_grok_sessions_with_layout_health(&layout);
        assert_eq!(outcome.health, ScanHealth::Partial);
        assert!(!outcome.is_complete());
        assert_eq!(outcome.items.len(), 1);
        for db in [global, workspace] {
            assert!(outcome.issues.iter().any(|issue| issue.path == db));
        }
    }

    #[test]
    fn unreadable_workspace_preserves_previously_indexed_composer() {
        let tmp = TempDir::new().unwrap();
        let layout = GrokLayout::from_roots(tmp.path(), tmp.path().join("cursor"));
        fs::create_dir_all(layout.projects_dir()).unwrap();
        let db = layout.workspace_storage_dir().join("repo/state.vscdb");
        fs::create_dir_all(db.parent().unwrap()).unwrap();
        rusqlite::Connection::open(&db)
            .unwrap()
            .execute_batch(
                r#"CREATE TABLE ItemTable(key TEXT, value TEXT);
                   INSERT INTO ItemTable VALUES ('composer.composerData',
                   '{"allComposers":[{"composerId":"saved","name":"Saved"}]}');"#,
            )
            .unwrap();
        let engine = flock_sessiongraph::SessionGraphEngine::with_scanners(
            SessionGraphConfig::isolated(tmp.path().join("index.db")),
            vec![Box::new(GrokSessionScanner::with_layout(layout))],
        );
        let index = || engine.index(Default::default()).unwrap();
        assert_eq!(index().added, 1);
        // Schema inspection still works, but the composer query fails.
        let writer = rusqlite::Connection::open(&db).unwrap();
        writer
            .execute_batch("ALTER TABLE ItemTable RENAME COLUMN value TO data")
            .unwrap();
        let failed = index();
        assert_eq!((failed.sessions, failed.removed), (1, 0));
        assert_eq!(failed.failed[0].path, db.to_string_lossy());
        writer
            .execute_batch(
                "ALTER TABLE ItemTable RENAME COLUMN data TO value;
                 DELETE FROM ItemTable",
            )
            .unwrap();
        assert_eq!(index().removed, 1);
    }

    #[test]
    fn bad_composer_row_does_not_hide_later_sessions() {
        let tmp = TempDir::new().unwrap();
        let layout = GrokLayout::from_roots(tmp.path(), tmp.path().join("cursor"));
        fs::create_dir_all(layout.projects_dir()).unwrap();
        fs::create_dir_all(layout.global_storage_dir()).unwrap();
        let db = layout.global_state_db_path();
        rusqlite::Connection::open(&db)
            .unwrap()
            .execute_batch(
                "CREATE TABLE cursorDiskKV(key TEXT, value TEXT);
                 INSERT INTO cursorDiskKV VALUES ('composerData:bad', X'FF'), ('composerData:ok', '{}');",
            )
            .unwrap();
        let outcome = scan_grok_sessions_with_layout_health(&layout);
        assert_eq!(outcome.health, ScanHealth::Partial);
        assert_eq!(outcome.issues[0].path, db);
        assert_eq!(outcome.items[0].id_fallback, "ok");
    }

    #[test]
    fn null_composer_tombstone_row_is_skipped_cleanly() {
        let tmp = TempDir::new().unwrap();
        let layout = GrokLayout::from_roots(tmp.path(), tmp.path().join("cursor"));
        fs::create_dir_all(layout.projects_dir()).unwrap();
        fs::create_dir_all(layout.global_storage_dir()).unwrap();
        let db = layout.global_state_db_path();
        rusqlite::Connection::open(&db)
            .unwrap()
            .execute_batch(
                "CREATE TABLE cursorDiskKV(key TEXT, value TEXT);
                 INSERT INTO cursorDiskKV VALUES ('composerData:tombstone', NULL), ('composerData:ok', '{}');",
            )
            .unwrap();
        let outcome = scan_grok_sessions_with_layout_health(&layout);
        assert_eq!(outcome.health, ScanHealth::Ok);
        assert!(outcome.issues.is_empty());
        assert_eq!(outcome.items.len(), 1);
        assert_eq!(outcome.items[0].id_fallback, "ok");
    }

    #[test]
    fn health_scan_leaves_wal_source_without_sidecars() {
        let tmp = TempDir::new().unwrap();
        let layout = GrokLayout::from_roots(tmp.path(), tmp.path().join("cursor"));
        fs::create_dir_all(layout.projects_dir()).unwrap();
        fs::create_dir_all(layout.global_storage_dir()).unwrap();
        let db = layout.global_state_db_path();
        let writer = rusqlite::Connection::open(tmp.path().join("live.db")).unwrap();
        writer
            .execute_batch(
                "PRAGMA journal_mode=WAL;
                 CREATE TABLE cursorDiskKV(key TEXT, value TEXT);
                 INSERT INTO cursorDiskKV VALUES ('composerData:alpha', '{}');",
            )
            .unwrap();
        fs::copy(tmp.path().join("live.db"), &db).unwrap();
        fs::copy(tmp.path().join("live.db-wal"), db.with_extension("vscdb-wal")).unwrap();
        let outcome = scan_grok_sessions_with_layout_health(&layout);
        assert!(outcome.is_complete(), "{:?}", outcome.issues);
        assert_eq!(outcome.items.len(), 1);
        assert_eq!(outcome.items[0].id_fallback, "alpha");
        assert!(!db.with_extension("vscdb-shm").exists());
        assert!(!db.with_extension("vscdb-journal").exists());
    }

    #[test]
    fn scan_health_distinguishes_missing_empty_complete_and_partial() {
        let tmp = TempDir::new().unwrap();
        let cursor = tmp.path().join("cursor");
        let layout = GrokLayout::from_roots(tmp.path(), &cursor);
        let scanner = GrokSessionScanner::with_layout(layout);
        let config = SessionGraphConfig::isolated(tmp.path().join("index.db"));
        assert_eq!(
            scanner.scan_with_health(&config).health,
            ScanHealth::RootMissing
        );

        let transcripts = cursor.join("projects/repo/agent-transcripts");
        fs::create_dir_all(&transcripts).unwrap();
        assert_eq!(scanner.scan_with_health(&config).health, ScanHealth::Empty);
        let log = transcripts.join("session.jsonl");
        fs::write(&log, b"{}\n").unwrap();
        let complete = scanner.scan_with_health(&config);
        assert_eq!(complete.health, ScanHealth::Ok);
        assert_eq!(complete.items.len(), 1);

        #[cfg(unix)]
        {
            use std::os::unix::fs::symlink;
            let broken = transcripts.join("broken.jsonl");
            symlink(tmp.path().join("missing-target"), &broken).unwrap();
            let partial = scanner.scan_with_health(&config);
            assert_eq!(partial.health, ScanHealth::Partial);
            assert_eq!(partial.items.len(), 1);
            assert!(partial.issues.iter().any(|issue| issue.path == broken));
        }
    }
}

impl GrokSessionScanner {
    /// Creates a scanner resolving `$CURSOR_CONFIG_DIR` / `~/.cursor` and `Cursor` user-data
    /// directory from environment variables.
    pub fn new() -> Self {
        Self::default()
    }

    /// Creates a scanner pinned to an explicit [`GrokLayout`].
    pub fn with_layout(layout: GrokLayout) -> Self {
        Self {
            layout: Some(layout),
        }
    }

    fn resolve_layout(&self) -> GrokLayout {
        self.layout.clone().unwrap_or_else(GrokLayout::from_env)
    }
}

impl SessionSourceScanner for GrokSessionScanner {
    fn source_id(&self) -> &'static str {
        GROK_PEER_ID
    }

    fn display_name(&self) -> &'static str {
        GROK_DISPLAY_NAME
    }

    fn read_raw_event(
        &self,
        source_path: &Path,
        seq: i64,
    ) -> flock_sessiongraph::Result<Option<serde_json::Value>> {
        read_raw_event_with_layout(&self.resolve_layout(), source_path, seq)
    }

    fn root_path(&self, _config: &SessionGraphConfig) -> Option<PathBuf> {
        Some(self.resolve_layout().projects_dir())
    }

    fn scan(&self, _config: &SessionGraphConfig) -> Vec<DiscoveredSession> {
        self.scan_with_health(_config).items
    }

    fn scan_with_health(&self, _config: &SessionGraphConfig) -> ScanOutcome<DiscoveredSession> {
        scan_grok_sessions_with_layout_health(&self.resolve_layout())
    }

    fn scan_workspaces(&self, _config: &SessionGraphConfig) -> Vec<DiscoveredWorkspace> {
        let layout = self.resolve_layout();
        scan_grok_registered_workspaces(&layout)
    }

    fn parse(
        &self,
        discovered: &DiscoveredSession,
        limits: &ParseLimits,
    ) -> Result<ParsedSession, String> {
        if let DiscoveredPayload::Preparsed(ref session) = discovered.payload {
            return Ok(session.clone());
        }
        let layout = self.resolve_layout();
        let (acp_by_id, _) = load_acp_session_metadata(&layout.cursor_dir);
        let parsed = parse_grok_log_file(&discovered.file_path)?;
        let acp_meta = parsed
            .session_id
            .as_deref()
            .and_then(|sid| acp_by_id.get(sid))
            .or_else(|| acp_by_id.get(&discovered.id_fallback));
        let ws_fallback = acp_meta
            .and_then(|m| m.cwd.as_deref())
            .filter(|s| !s.trim().is_empty())
            .unwrap_or(&discovered.workspace_fallback);
        let title_fallback = acp_meta.and_then(|m| m.title.as_deref());
        let mut session = to_parsed_session(
            &parsed,
            &discovered.id_fallback,
            ws_fallback,
            title_fallback,
            discovered.mtime,
            limits,
        );
        if let Some(parent) = subagent_parent(&discovered.file_path) {
            session.parent_session = Some(parent);
            session.origin = Some("subagent".into());
        }
        Ok(session)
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
        if let Some(jsonl) = locate_grok_session_log(&layout.cursor_dir, session_id) {
            return Some(jsonl);
        }
        let global_db = layout.global_state_db_path();
        if global_vscdb_has_composer(&global_db, session_id.trim()) {
            return Some(global_db);
        }
        None
    }

    fn extract_work_record(
        &self,
        source_path: &Path,
        req: &WorkRecordRequest,
    ) -> flock_sessiongraph::Result<Option<WorkRecordResult>> {
        extract_work_record_from_grok_log(source_path, req)
    }
}

/// Reads one raw event from a Grok Build source (`cursor-vscdb://global/<id>`,
/// `cursor-vscdb://workspace/<ws>/<id>`, or CLI `.jsonl` transcript) strictly read-only.
pub fn read_raw_event_from_source(
    source_path: &Path,
    seq: i64,
) -> flock_sessiongraph::Result<Option<Value>> {
    read_raw_event_with_layout(&GrokLayout::from_env(), source_path, seq)
}

/// Layout-explicit variant of [`read_raw_event_from_source`] (ideal for hermetic tests and
/// `GrokSessionScanner::read_raw_event`).
pub fn read_raw_event_with_layout(
    layout: &GrokLayout,
    source_path: &Path,
    seq: i64,
) -> flock_sessiongraph::Result<Option<Value>> {
    if seq < 0 {
        return Ok(None);
    }
    let raw_str = source_path.to_string_lossy();
    if let Some(composer_id) = raw_str.strip_prefix("cursor-vscdb://global/") {
        let cid = composer_id.trim();
        if !validate_session_id(cid) {
            return Ok(None);
        }
        return read_global_vscdb_raw_event(&layout.global_state_db_path(), cid, seq)
            .map_err(SessionGraphError::Io);
    }
    if let Some(rest) = raw_str.strip_prefix("cursor-vscdb://workspace/") {
        let Some((ws_dir, composer_id)) = rest.split_once('/') else {
            return Ok(None);
        };
        let ws_dir = ws_dir.trim();
        let cid = composer_id.trim();
        if ws_dir.is_empty()
            || ws_dir == "."
            || ws_dir == ".."
            || ws_dir.contains('/')
            || ws_dir.contains('\\')
            || !validate_session_id(cid)
        {
            return Ok(None);
        }
        let db_path = layout
            .workspace_storage_dir()
            .join(ws_dir)
            .join("state.vscdb");
        return read_workspace_vscdb_raw_event(&db_path, cid, seq).map_err(SessionGraphError::Io);
    }
    if !source_path.is_file() {
        return Ok(None);
    }
    if source_path.extension().and_then(|e| e.to_str()) != Some("jsonl") || seq == 0 {
        return Ok(None);
    }
    read_jsonl_line_event(source_path, seq)
}

fn read_jsonl_line_event(
    path: &Path,
    target_seq: i64,
) -> flock_sessiongraph::Result<Option<Value>> {
    let read_error = |e| SessionGraphError::Io(format!("read {}: {e}", path.display()));
    let mut lines = BoundedJsonlLines::open(path).map_err(read_error)?;
    while let Some(line) = lines.next_line().map_err(read_error)? {
        let seq = line.seq;
        if seq != target_seq {
            continue;
        }
        let Some(record) = line.record() else {
            return Ok(None);
        };
        let event_type = record
            .get("role")
            .or_else(|| record.get("type"))
            .and_then(Value::as_str)
            .unwrap_or("event")
            .to_owned();
        let event_time = extract_record_time(&record).unwrap_or(0);
        return Ok(Some(json!({
            "seq": seq,
            "time": event_time,
            "type": event_type,
            "record": record,
        })));
    }
    Ok(None)
}

/// Scans only `<cursor_dir>/projects/*/agent-transcripts/**/*.jsonl` (primary CLI transcripts).
pub fn scan_grok_sessions(cursor_dir: &Path) -> Vec<DiscoveredSession> {
    let (acp_by_id, acp_by_slug) = load_acp_session_metadata(cursor_dir);
    scan_grok_jsonl_projects(cursor_dir, &acp_by_id, &acp_by_slug, &mut Vec::new())
}

/// Scans both primary CLI JSONL transcripts and secondary read-only GUI `state.vscdb` stores.
pub fn scan_grok_sessions_with_layout(layout: &GrokLayout) -> Vec<DiscoveredSession> {
    scan_grok_sessions_with_layout_health(layout).items
}

/// Reports errors from the same directory walks and SQLite snapshots that supply the sessions.
pub fn scan_grok_sessions_with_layout_health(
    layout: &GrokLayout,
) -> ScanOutcome<DiscoveredSession> {
    let mut issues = Vec::new();
    let (acp_by_id, acp_by_slug) = load_acp_session_metadata(&layout.cursor_dir);
    let mut found =
        scan_grok_jsonl_projects(&layout.cursor_dir, &acp_by_id, &acp_by_slug, &mut issues);

    let mut seen_ids: HashSet<String> = found.iter().map(|d| d.id_fallback.clone()).collect();

    // Secondary: strictly read-only GUI `workspaceStorage` + `globalStorage/state.vscdb`.
    let ws_meta = scan_workspace_storage_composers_with_issues(&layout.user_data_dir, &mut issues);
    let global_db_path = layout.global_state_db_path();
    let global_db_dir = layout.global_storage_dir();
    let limits = ParseLimits {
        max_entry_chars: flock_sessiongraph::DEFAULT_MAX_ENTRY_CHARS,
        tool_call_chars: flock_sessiongraph::DEFAULT_TOOL_CALL_CHARS,
    };

    let global_sessions = scan_global_vscdb_composers_with_issues(
        &global_db_path,
        &ws_meta,
        &seen_ids,
        &limits,
        &mut issues,
    );
    for gs in global_sessions {
        let sid = gs.parsed_session.id.clone();
        if !seen_ids.insert(sid.clone()) {
            continue;
        }
        let workspace_fallback = gs.parsed_session.cwd.clone();
        let mtime = gs.parsed_session.last_at.max(gs.parsed_session.created_at);
        let size = gs.payload_bytes as i64;
        found.push(DiscoveredSession {
            source: GROK_PEER_ID,
            source_path: format!("cursor-vscdb://global/{sid}"),
            session_dir: global_db_dir.clone(),
            file_path: global_db_path.clone(),
            workspace_fallback,
            id_fallback: sid,
            mtime,
            size,
            payload: DiscoveredPayload::Preparsed(gs.parsed_session),
        });
    }

    // Also include workspace-only composer metadata when globalStorage lacked `composerData:<id>`.
    for (cid, meta) in ws_meta {
        if !seen_ids.insert(cid.clone()) {
            continue;
        }
        let mtime = meta.last_updated_at.max(meta.created_at);
        let mut entries = Vec::new();
        if let Some(ref t) = meta.title {
            entries.push(ParsedEntry {
                seq: 0,
                time: mtime,
                turn: None,
                kind: "title",
                text: t.clone(),
                clipped: false,
            });
        }
        let parsed_session = ParsedSession {
            id: cid.clone(),
            cwd: meta.cwd.clone(),
            created_at: meta.created_at.max(0),
            last_at: mtime.max(0),
            title: meta.title.clone(),
            parent_session: None,
            origin: Some(GROK_PEER_ID.to_owned()),
            agent_preset: None,
            turns: 0,
            entries,
        };
        let ws_dir = meta
            .db_path
            .parent()
            .unwrap_or_else(|| Path::new("."))
            .to_path_buf();
        let size = meta.title.as_deref().map_or(0, str::len) as i64 + meta.cwd.len() as i64;
        found.push(DiscoveredSession {
            source: GROK_PEER_ID,
            source_path: format!(
                "cursor-vscdb://workspace/{}/{}",
                meta.workspace_dir_name, cid
            ),
            session_dir: ws_dir,
            file_path: meta.db_path,
            workspace_fallback: meta.cwd,
            id_fallback: cid,
            mtime,
            size,
            payload: DiscoveredPayload::Preparsed(parsed_session),
        });
    }

    found.sort_by(|a, b| a.source_path.cmp(&b.source_path));
    ScanOutcome::from_parts(found, issues, Some(layout.projects_dir()))
}

fn scan_grok_jsonl_projects(
    cursor_dir: &Path,
    acp_by_id: &HashMap<String, AcpSessionMeta>,
    acp_by_slug: &HashMap<String, String>,
    issues: &mut Vec<ScanIssue>,
) -> Vec<DiscoveredSession> {
    let mut found = Vec::new();
    let root = &cursor_dir.join("projects");
    let projects = match fs::read_dir(root) {
        Ok(projects) => projects,
        Err(error) => {
            issues.push(grok_scan_issue(root, error));
            return found;
        }
    };
    for project in projects {
        let project = match project {
            Ok(project) => project,
            Err(error) => {
                issues.push(grok_scan_issue(root, error));
                continue;
            }
        };
        let project_path = project.path();
        let file_type = match project.file_type() {
            Ok(file_type) => file_type,
            Err(error) => {
                issues.push(grok_scan_issue(&project_path, error));
                continue;
            }
        };
        if !file_type.is_dir() || project.file_name().to_string_lossy().starts_with('.') {
            continue;
        }
        let transcripts = project_path.join("agent-transcripts");
        let metadata = match fs::metadata(&transcripts) {
            Ok(metadata) => metadata,
            // Projects can exist before the optional transcript directory is created.
            Err(error) if error.kind() == ErrorKind::NotFound => continue,
            Err(error) => {
                issues.push(grok_scan_issue(&transcripts, error));
                continue;
            }
        };
        if metadata.is_dir() {
            let slug = project.file_name().to_string_lossy().into_owned();
            let cwd = resolve_project_cwd(&project_path, &slug, acp_by_slug);
            collect_grok_jsonl_files(
                &transcripts,
                &cwd,
                acp_by_id,
                MAX_TRANSCRIPTS_WALK_DEPTH,
                &mut found,
                issues,
            );
        }
    }
    found.sort_by(|a, b| a.file_path.cmp(&b.file_path));
    found
}

fn collect_grok_jsonl_files(
    dir: &Path,
    project_cwd: &str,
    acp_by_id: &HashMap<String, AcpSessionMeta>,
    depth: u32,
    out: &mut Vec<DiscoveredSession>,
    issues: &mut Vec<ScanIssue>,
) {
    let entries = match fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(error) => {
            issues.push(grok_scan_issue(dir, error));
            return;
        }
    };
    for entry in entries {
        let entry = match entry {
            Ok(entry) => entry,
            Err(error) => {
                issues.push(grok_scan_issue(dir, error));
                continue;
            }
        };
        let path = entry.path();
        let file_type = match entry.file_type() {
            Ok(file_type) => file_type,
            Err(error) => {
                issues.push(grok_scan_issue(&path, error));
                continue;
            }
        };
        if entry.file_name().to_string_lossy().starts_with('.') {
            continue;
        }
        if file_type.is_dir() {
            if depth > 0 {
                collect_grok_jsonl_files(&path, project_cwd, acp_by_id, depth - 1, out, issues);
            }
            continue;
        }
        if file_type.is_symlink() {
            if let Err(error) = fs::metadata(&path) {
                issues.push(grok_scan_issue(&path, error));
            }
            continue;
        }
        if !file_type.is_file() || path.extension().and_then(|e| e.to_str()) != Some("jsonl") {
            continue;
        }
        let metadata = match fs::metadata(&path) {
            Ok(metadata) => metadata,
            Err(error) => {
                issues.push(grok_scan_issue(&path, error));
                continue;
            }
        };
        let id_fallback = grok_fallback_id(&path);
        let workspace_fallback = acp_by_id
            .get(&id_fallback)
            .and_then(|m| m.cwd.as_deref())
            .filter(|s| !s.trim().is_empty())
            .unwrap_or(project_cwd)
            .to_owned();

        out.push(DiscoveredSession {
            source: GROK_PEER_ID,
            source_path: path.to_string_lossy().into_owned(),
            session_dir: dir.to_path_buf(),
            file_path: path.clone(),
            workspace_fallback,
            id_fallback,
            mtime: mtime_millis(&metadata),
            size: metadata.len() as i64,
            payload: DiscoveredPayload::File(path),
        });
    }
}

/// Locates a Grok Build `.jsonl` transcript for `session_id` under
/// `<cursor_dir>/projects/*/agent-transcripts/`. Rejects path traversal segments.
pub fn locate_grok_session_log(cursor_dir: &Path, session_id: &str) -> Option<PathBuf> {
    if !validate_session_id(session_id) {
        return None;
    }
    let trimmed = session_id.trim();
    let projects_root = cursor_dir.join("projects");
    let projects = fs::read_dir(&projects_root).ok()?;
    for project in projects.flatten() {
        if !project.file_type().map(|t| t.is_dir()).unwrap_or(false) {
            continue;
        }
        let name = project.file_name().to_string_lossy().into_owned();
        if name.starts_with('.') {
            continue;
        }
        let transcripts_dir = project.path().join("agent-transcripts");
        if !transcripts_dir.is_dir() {
            continue;
        }
        // Fast path: `<transcripts_dir>/<id>/<id>.jsonl` or `<transcripts_dir>/<id>.jsonl`
        let nested = transcripts_dir
            .join(trimmed)
            .join(format!("{trimmed}.jsonl"));
        if nested.is_file() {
            return Some(nested);
        }
        let legacy = transcripts_dir.join(format!("{trimmed}.jsonl"));
        if legacy.is_file() {
            return Some(legacy);
        }
        if let Some(found) =
            walk_grok_for_session(&transcripts_dir, MAX_TRANSCRIPTS_WALK_DEPTH, trimmed)
        {
            return Some(found);
        }
    }
    None
}

fn walk_grok_for_session(dir: &Path, depth: u32, session_id: &str) -> Option<PathBuf> {
    let entries = fs::read_dir(dir).ok()?;
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if name.starts_with('.') {
            continue;
        }
        let Ok(file_type) = entry.file_type() else {
            continue;
        };
        let path = entry.path();
        if file_type.is_dir() {
            if depth > 0
                && let Some(found) = walk_grok_for_session(&path, depth - 1, session_id)
            {
                return Some(found);
            }
            continue;
        }
        if !file_type.is_file() {
            continue;
        }
        if path.extension().and_then(|e| e.to_str()) != Some("jsonl") {
            continue;
        }
        if grok_fallback_id(&path) == session_id {
            return Some(path);
        }
    }
    None
}

fn mtime_millis(metadata: &fs::Metadata) -> i64 {
    metadata
        .modified()
        .ok()
        .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|duration| duration.as_millis() as i64)
        .unwrap_or(0)
}

fn decode_cursor_folder_uri(raw: &str) -> Option<String> {
    use crate::session_log::{has_windows_drive, normalize_workspace_path, parse_file_uri};

    let trimmed = raw.trim();
    parse_file_uri(trimmed).or_else(|| {
        (trimmed.starts_with('/') || trimmed.starts_with(r"\\") || has_windows_drive(trimmed))
            .then(|| normalize_workspace_path(trimmed))
    })
}

/// Strictly read-only scan of existing Cursor / Grok Build workspaces from
/// `workspaceStorage/*/workspace.json` and `<cursor_dir>/projects/*`.
pub fn scan_grok_registered_workspaces(layout: &GrokLayout) -> Vec<DiscoveredWorkspace> {
    let mut by_key: HashMap<String, DiscoveredWorkspace> = HashMap::new();
    let mut record = |workspace: &str, updated_at: i64| {
        let trimmed = workspace.trim();
        if trimmed.is_empty() || !Path::new(trimmed).is_dir() {
            return;
        }
        let key = crate::session_log::normalize_workspace_path(trimmed);
        let key = key.trim_end_matches('/').to_owned();
        let entry = by_key.entry(key).or_insert_with(|| DiscoveredWorkspace {
            source: GROK_PEER_ID,
            workspace: trimmed.to_owned(),
            name: Path::new(trimmed)
                .file_name()
                .map(|n| n.to_string_lossy().into_owned()),
            updated_at: 0,
        });
        if updated_at > entry.updated_at {
            entry.updated_at = updated_at;
        }
    };

    let ws_storage = layout.workspace_storage_dir();
    if let Ok(entries) = fs::read_dir(&ws_storage) {
        for entry in entries.flatten() {
            let ws_json = entry.path().join("workspace.json");
            if !ws_json.is_file() {
                continue;
            }
            let mtime = fs::metadata(&ws_json)
                .map(|m| mtime_millis(&m))
                .unwrap_or(0);
            let Some(val) = crate::session_log::read_small_json(&ws_json) else {
                continue;
            };
            if let Some(folder) = val.get("folder").and_then(Value::as_str)
                && let Some(decoded) = decode_cursor_folder_uri(folder)
            {
                record(&decoded, mtime);
            }
        }
    }

    let (_, acp_by_slug) = load_acp_session_metadata(&layout.cursor_dir);
    let projects_dir = layout.projects_dir();
    if let Ok(entries) = fs::read_dir(&projects_dir) {
        for entry in entries.flatten() {
            if !entry.file_type().map(|t| t.is_dir()).unwrap_or(false) {
                continue;
            }
            let project_dir = entry.path();
            let slug = entry.file_name().to_string_lossy().into_owned();
            if slug.starts_with('.') {
                continue;
            }
            let cwd = resolve_project_cwd(&project_dir, &slug, &acp_by_slug);
            if !cwd.trim().is_empty() {
                let mtime = fs::metadata(&project_dir)
                    .map(|m| mtime_millis(&m))
                    .unwrap_or(0);
                record(&cwd, mtime);
            }
        }
    }

    let mut out: Vec<DiscoveredWorkspace> = by_key.into_values().collect();
    out.sort_by(|a, b| a.workspace.cmp(&b.workspace));
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use rusqlite::Connection;
    use tempfile::TempDir;

    #[test]
    fn slugs_use_consistent_separators_and_probe_longest_directory() {
        use crate::session_log::decode_workspace_slug;

        assert_eq!(decode_workspace_slug("D-work-repo"), r"D:\work\repo");
        let unix = decode_workspace_slug("Users-dev-proj-alpha");
        assert_eq!(unix, "/Users/dev/proj/alpha");
        assert!(!unix.contains('\\'));

        let tmp = tempfile::Builder::new().prefix("grok-").tempdir().unwrap();
        let workspace = tmp.path().join("work-tree").join("main-folder");
        fs::create_dir_all(&workspace).unwrap();
        fs::create_dir(tmp.path().join("work")).unwrap();
        fs::write(tmp.path().join("work-tree-main-folder"), b"").unwrap();
        // Keep punctuation in the platform's temporary prefix intact.
        let path = workspace.to_str().unwrap();
        let slug = path.replace([':', '/', '\\'], "-");
        assert_eq!(decode_workspace_slug(&slug), path);
        assert_eq!(
            Path::new(&decode_workspace_slug(&format!("{slug}-missing-child"))),
            workspace.join("missing").join("child")
        );
    }

    #[test]
    fn file_uris_distinguish_local_drives_and_unc_authorities() {
        for (uri, expected) in [
            ("file:///Users/admin/My%20Repo", "/Users/admin/My Repo"),
            ("file:///C:/Work", "C:/Work"),
            ("file://C:/Work", "C:/Work"),
            ("file://d%3A/Work", "d:/Work"),
            ("file:///c%3A/Work", "c:/Work"),
            ("file:///C:/%E5%B7%A5%E4%BD%9C", "C:/工作"),
            ("file://LOCALHOST/c%3A/Work", "c:/Work"),
            ("file://localhost.dev/share", "//localhost.dev/share"),
            ("file://server/share/a%20b", "//server/share/a b"),
            ("file:////server/share", "//server/share"),
            (r"\\?\D:\Repo", "D:/Repo"),
            (r"\\?\UNC\server\share", "//server/share"),
            ("file:////%3F/UNC/server/share", "//server/share"),
            ("file:///%5C%5C%3F%5CC%3A%5CRepo", "C:/Repo"),
        ] {
            assert_eq!(
                crate::session_log::parse_file_uri(uri).as_deref(),
                Some(expected),
                "{uri}"
            );
            assert_eq!(
                decode_cursor_folder_uri(uri).as_deref(),
                Some(expected),
                "{uri}"
            );
        }
        assert!(decode_cursor_folder_uri("file://localhost").is_none());
        assert!(decode_cursor_folder_uri("https://server/share").is_none());
    }

    #[test]
    fn registered_workspace_survives_file_uri_directory_check() {
        let tmp = TempDir::new().unwrap();
        let home = tmp.path();
        let layout = GrokLayout::from_roots_full(
            home,
            home.join(".cursor"),
            home.join(".grok"),
            home.join("Cursor"),
        );
        let storage = layout.workspace_storage_dir().join("registered");
        let workspace = home.join("Actual Repo");
        fs::create_dir_all(&storage).unwrap();
        fs::create_dir(&workspace).unwrap();
        let path = workspace.to_str().unwrap().replace('\\', "/");
        let folder = format!(
            "file:///{}",
            path.trim_start_matches('/').replace(' ', "%20")
        );
        fs::write(
            storage.join("workspace.json"),
            json!({"folder": folder}).to_string(),
        )
        .unwrap();
        let registered = scan_grok_registered_workspaces(&layout);
        assert_eq!(registered.len(), 1);
        assert_eq!(registered[0].workspace, path);
        assert_eq!(registered[0].name.as_deref(), Some("Actual Repo"));

        #[cfg(windows)]
        {
            let other = layout.workspace_storage_dir().join("verbatim");
            fs::create_dir(&other).unwrap();
            fs::write(
                other.join("workspace.json"),
                json!({"folder": workspace.canonicalize().unwrap()}).to_string(),
            )
            .unwrap();
            assert_eq!(scan_grok_registered_workspaces(&layout).len(), 1);
        }
    }

    #[test]
    fn parse_captures_grok_tool_result_jsonl_and_reads_vscdb_raw_events() {
        let tmp = TempDir::new().unwrap();
        let home = tmp.path().join("home");
        let cursor_dir = home.join(".cursor");
        let grok_home = home.join(".grok");
        let user_data = tmp.path().join("Cursor");
        let global_dir = user_data.join("User").join("globalStorage");
        let ws_dir = user_data.join("User").join("workspaceStorage").join("ws-1");
        fs::create_dir_all(&global_dir).unwrap();
        fs::create_dir_all(&ws_dir).unwrap();

        // 1. JSONL tool_result capture with resolved tool name and clipping
        let log_path = tmp.path().join("grok-tr.jsonl");
        let lines = [
            r#"{"role":"user","session_id":"g1","timestamp":"2026-12-26T01:00:01Z","message":{"content":"run"}}"#,
            r#"{"role":"assistant","session_id":"g1","timestamp":"2026-12-26T01:00:02Z","message":{"content":[{"type":"tool_use","id":"c1","name":"Shell","input":{"cmd":"ls"}}]}}"#,
            r#"{"role":"user","session_id":"g1","timestamp":"2026-12-26T01:00:03Z","message":{"content":[{"type":"tool_result","tool_use_id":"c1","is_error":true,"content":"command failed with exit code 2"}]}}"#,
        ];
        fs::write(&log_path, format!("{}\n", lines.join("\n"))).unwrap();

        let layout = GrokLayout::from_roots_full(&home, &cursor_dir, &grok_home, &user_data);
        let scanner = GrokSessionScanner::with_layout(layout.clone());
        let discovered = DiscoveredSession {
            source: GROK_PEER_ID,
            source_path: log_path.to_string_lossy().into_owned(),
            session_dir: tmp.path().to_path_buf(),
            file_path: log_path.clone(),
            workspace_fallback: "/repo".to_owned(),
            id_fallback: "g1".to_owned(),
            mtime: 1,
            size: 1,
            payload: DiscoveredPayload::File(log_path.clone()),
        };
        let limits = ParseLimits {
            max_entry_chars: 500,
            tool_call_chars: 26,
        };
        let parsed = scanner.parse(&discovered, &limits).unwrap();
        let trs: Vec<_> = parsed
            .entries
            .iter()
            .filter(|e| e.kind == "tool_result")
            .collect();
        assert_eq!(trs.len(), 1);
        assert_eq!(trs[0].text, "[Shell error] command fail");
        assert!(trs[0].clipped);

        // JSONL raw event via read_raw_event_from_source
        let raw_line = read_raw_event_from_source(&log_path, 2).unwrap().unwrap();
        assert_eq!(raw_line["seq"], 2);
        assert_eq!(raw_line["type"], "assistant");
        assert!(read_raw_event_from_source(&log_path, 99).unwrap().is_none());
        assert!(read_raw_event_from_source(&log_path, -1).unwrap().is_none());

        // 2. globalStorage state.vscdb read-only raw events + tool_result capture
        let global_db = layout.global_state_db_path();
        let conn = Connection::open(&global_db).unwrap();
        conn.execute(
            "CREATE TABLE cursorDiskKV (key TEXT PRIMARY KEY, value TEXT)",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO cursorDiskKV VALUES ('composerData:comp-1', ?1)",
            [json!({
                "composerId": "comp-1",
                "name": "Debug build",
                "createdAt": 1000,
                "lastUpdatedAt": 2000,
                "fullConversationHeadersOnly": [{"bubbleId": "b1"}, {"bubbleId": "b2"}]
            })
            .to_string()],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO cursorDiskKV VALUES ('bubbleId:comp-1:b1', ?1)",
            [json!({"type": 1, "text": "fix it", "createdAt": 1100}).to_string()],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO cursorDiskKV VALUES ('bubbleId:comp-1:b2', ?1)",
            [json!({
                "type": 2,
                "text": "checked",
                "createdAt": 1200,
                "toolFormerData": {
                    "name": "Shell",
                    "toolCallId": "tc1",
                    "status": "error",
                    "result": "boom"
                }
            })
            .to_string()],
        )
        .unwrap();
        drop(conn);

        let scanned = scan_grok_sessions_with_layout(&layout);
        let global_sess = scanned
            .iter()
            .find(|s| s.source_path == "cursor-vscdb://global/comp-1")
            .unwrap();
        if let DiscoveredPayload::Preparsed(ref ps) = global_sess.payload {
            let tr = ps.entries.iter().find(|e| e.kind == "tool_result").unwrap();
            assert_eq!(tr.text, "[Shell error] boom");
        } else {
            panic!("expected preparsed global session");
        }

        let ev0 = read_raw_event_with_layout(&layout, Path::new("cursor-vscdb://global/comp-1"), 0)
            .unwrap()
            .unwrap();
        assert_eq!(ev0["type"], "composer_data");
        let ev2 = read_raw_event_with_layout(&layout, Path::new("cursor-vscdb://global/comp-1"), 2)
            .unwrap()
            .unwrap();
        assert_eq!(ev2["seq"], 2);
        assert_eq!(ev2["type"], "assistant");
        assert_eq!(ev2["data"]["toolFormerData"]["result"], "boom");
        assert!(
            read_raw_event_with_layout(&layout, Path::new("cursor-vscdb://global/comp-1"), 99)
                .unwrap()
                .is_none()
        );
        assert!(
            read_raw_event_with_layout(&layout, Path::new("cursor-vscdb://global/../bad"), 0)
                .unwrap()
                .is_none()
        );

        // 3. workspaceStorage state.vscdb read-only raw event
        let ws_db = ws_dir.join("state.vscdb");
        let wconn = Connection::open(&ws_db).unwrap();
        wconn
            .execute(
                "CREATE TABLE ItemTable (key TEXT PRIMARY KEY, value TEXT)",
                [],
            )
            .unwrap();
        wconn
            .execute(
                "INSERT INTO ItemTable VALUES ('composer.composerData', ?1)",
                [json!({
                    "allComposers": [{
                        "composerId": "wc-1",
                        "name": "WS meta",
                        "createdAt": 1000,
                        "lastUpdatedAt": 1500
                    }]
                })
                .to_string()],
            )
            .unwrap();
        drop(wconn);

        let w0 =
            read_raw_event_with_layout(&layout, Path::new("cursor-vscdb://workspace/ws-1/wc-1"), 0)
                .unwrap()
                .unwrap();
        assert_eq!(w0["type"], "composer_meta");
        assert_eq!(w0["data"]["name"], "WS meta");
        assert!(
            read_raw_event_with_layout(&layout, Path::new("cursor-vscdb://workspace/ws-1/wc-1"), 1)
                .unwrap()
                .is_none()
        );
        assert!(
            read_raw_event_with_layout(&layout, Path::new("cursor-vscdb://workspace/../wc-1"), 0)
                .unwrap()
                .is_none()
        );
    }
}
