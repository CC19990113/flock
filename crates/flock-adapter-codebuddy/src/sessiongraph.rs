//! [`CodeBuddySessionScanner`] implementing [`flock_sessiongraph::SessionSourceScanner`].
//!
//! Provides ONE unified scanner (`source_id = "codebuddy"`) shared across both CodeBuddy peers
//! so `~/.codebuddy/codebuddy.db` + `~/.codebuddy/projects/**/*.jsonl` are never indexed multiple
//! times:
//! 1. **Primary (Tencent JSONL)**: `<codebuddy_home>/projects/<slug>/<session_id>.jsonl`
//! 2. **Secondary (strictly read-only `SQLITE_OPEN_READ_ONLY`)**: `<codebuddy_home>/codebuddy.db`
//!    (`conversations` & `conversation_runtime_sources`), enriching JSONL metadata and emitting
//!    DB-only conversations while deduplicating against JSONL session IDs and `runtime_session_id`s.

use crate::layout::{
    CODEBUDDY_SESSIONGRAPH_DISPLAY_NAME, CODEBUDDY_SESSIONGRAPH_SOURCE_ID, CodeBuddyLayout,
    normalize_cmp_path, validate_session_id,
};
use crate::session_log::scan::{codebuddy_scan_issue, read_codebuddy_db_snapshot};
use crate::session_log::{
    BoundedJsonlLines, CodeBuddyDbSnapshot, codebuddy_fallback_id, decode_workspace_slug,
    extract_work_record_from_codebuddy_log, header_session_id, parse_codebuddy_log_file,
    read_codebuddy_db_raw_event, time_field, to_parsed_session,
};
use flock_sessiongraph::{
    DiscoveredPayload, DiscoveredSession, DiscoveredWorkspace, ParseLimits, ParsedEntry,
    ParsedSession, ScanIssue, ScanOutcome, SessionGraphConfig, SessionGraphError,
    SessionSourceScanner, WorkRecordRequest, WorkRecordResult,
};
use serde_json::{Value, json};
use std::collections::HashSet;
use std::fs;
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};

const MAX_PROJECT_WALK_DEPTH: u32 = 6;

/// Unified CodeBuddy scanner for Flock SessionGraph (`source_id = "codebuddy"`).
#[derive(Debug, Default)]
pub struct CodeBuddySessionScanner {
    /// Optional explicit layout (used in hermetic tests or custom `$CODEBUDDY_HOME`).
    layout: Option<CodeBuddyLayout>,
}

#[cfg(test)]
mod scan_health_tests {
    use super::*;
    use flock_sessiongraph::ScanHealth;
    use tempfile::TempDir;

    #[test]
    fn scan_issue_preserves_io_classification() {
        let issue = |error| codebuddy_scan_issue(Path::new("source"), error);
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

    #[cfg(unix)]
    #[test]
    fn deepest_scanned_directory_reports_broken_entries() {
        let tmp = TempDir::new().unwrap();
        let layout = CodeBuddyLayout::from_codebuddy_home(tmp.path());
        let mut dir = layout.projects_dir().join("repo");
        for _ in 0..MAX_PROJECT_WALK_DEPTH {
            dir.push("nested");
        }
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("session.jsonl"), b"{}\n").unwrap();
        let broken = dir.join("lost.jsonl");
        std::os::unix::fs::symlink(tmp.path().join("missing"), &broken).unwrap();
        let outcome = scan_codebuddy_sessions_with_layout_health(&layout);
        assert_eq!(outcome.health, ScanHealth::Partial);
        assert_eq!(outcome.issues[0].path, broken);
    }

    #[test]
    fn missing_db_is_optional_but_snapshot_and_row_errors_block_pruning() {
        let tmp = TempDir::new().unwrap();
        let layout = CodeBuddyLayout::from_codebuddy_home(tmp.path());
        fs::create_dir_all(layout.projects_dir()).unwrap();
        let db = layout.db_path();
        assert!(scan_codebuddy_sessions_with_layout_health(&layout).is_complete());

        let check_failure = || {
            let issue = read_codebuddy_db_snapshot(&db).unwrap_err();
            assert_eq!(issue.path, db);
            let outcome = scan_codebuddy_sessions_with_layout_health(&layout);
            assert_eq!(outcome.health, ScanHealth::IoError);
            assert_eq!(outcome.issues, [issue]);
            assert!(!outcome.is_complete());
        };
        // An empty file cannot supply the header needed by the snapshot reader.
        fs::write(&db, b"").unwrap();
        check_failure();
        rusqlite::Connection::open(&db)
            .unwrap()
            .execute_batch(
                "CREATE TABLE conversations(id, workspace, title, created_at, last_message_at);
                 INSERT INTO conversations VALUES (NULL, '/repo', 'title', 1, 2);",
            )
            .unwrap();
        check_failure();
    }

    #[test]
    fn failed_db_queries_keep_jsonl_and_block_pruning() {
        let tmp = TempDir::new().unwrap();
        let layout = CodeBuddyLayout::from_codebuddy_home(tmp.path());
        let project = layout.projects_dir().join("repo");
        fs::create_dir_all(&project).unwrap();
        fs::write(project.join("session.jsonl"), b"{}\n").unwrap();
        let db = layout.db_path();
        let writer = rusqlite::Connection::open(&db).unwrap();
        for schema in [
            "CREATE TABLE conversations(id)",
            "DROP TABLE conversations;
             CREATE TABLE conversations(id, workspace, title, created_at, last_message_at);
             CREATE TABLE conversation_runtime_sources(conversation_id)",
            // The schema and statement are valid. Stepping the second row fails.
            "DROP TABLE conversation_runtime_sources;
             DROP TABLE conversations;
             CREATE VIEW conversations(id, workspace, title, created_at, last_message_at) AS
             SELECT 'first', '/repo', 'title', 1, 2 UNION ALL
             SELECT 'second', '/repo', 'title', 1, abs(-9223372036854775808)",
        ] {
            writer.execute_batch(schema).unwrap();
            let outcome = scan_codebuddy_sessions_with_layout_health(&layout);
            assert_eq!(outcome.health, ScanHealth::Partial);
            assert!(!outcome.is_complete());
            assert_eq!(outcome.items.len(), 1);
            assert_eq!(outcome.issues[0].path, db);
        }
    }

    #[test]
    fn unreadable_db_preserves_previously_indexed_conversation() {
        let tmp = TempDir::new().unwrap();
        let layout = CodeBuddyLayout::from_codebuddy_home(tmp.path());
        fs::create_dir_all(layout.projects_dir()).unwrap();
        let db = layout.db_path();
        let writer = rusqlite::Connection::open(&db).unwrap();
        writer
            .execute_batch(
                "CREATE TABLE conversations(id, workspace, title, created_at, last_message_at);
                 INSERT INTO conversations VALUES ('saved', '/repo', 'Saved', 1, 2);",
            )
            .unwrap();
        let engine = flock_sessiongraph::SessionGraphEngine::with_scanners(
            SessionGraphConfig::isolated(tmp.path().join("index.db")),
            vec![Box::new(CodeBuddySessionScanner::with_layout(layout))],
        );
        let index = || engine.index(Default::default()).unwrap();
        assert_eq!(index().added, 1);
        writer
            .execute_batch("ALTER TABLE conversations RENAME COLUMN title TO name")
            .unwrap();
        let failed = index();
        assert_eq!((failed.sessions, failed.removed), (1, 0));
        assert_eq!(failed.failed[0].path, db.to_string_lossy());
        writer
            .execute_batch(
                "ALTER TABLE conversations RENAME COLUMN name TO title;
                 DELETE FROM conversations",
            )
            .unwrap();
        assert_eq!(index().removed, 1);
    }

    #[test]
    fn scan_health_distinguishes_missing_empty_complete_and_partial() {
        let tmp = TempDir::new().unwrap();
        let home = tmp.path().join("codebuddy");
        let scanner =
            CodeBuddySessionScanner::with_layout(CodeBuddyLayout::from_codebuddy_home(&home));
        let config = SessionGraphConfig::isolated(tmp.path().join("index.db"));
        assert_eq!(
            scanner.scan_with_health(&config).health,
            ScanHealth::RootMissing
        );

        let project = home.join("projects/repo");
        fs::create_dir_all(&project).unwrap();
        assert_eq!(scanner.scan_with_health(&config).health, ScanHealth::Empty);
        let log = project.join("session.jsonl");
        fs::write(&log, b"{}\n").unwrap();
        let complete = scanner.scan_with_health(&config);
        assert_eq!(complete.health, ScanHealth::Ok);
        assert_eq!(complete.items.len(), 1);

        #[cfg(unix)]
        {
            use std::os::unix::fs::symlink;
            let broken = project.join("broken.jsonl");
            symlink(tmp.path().join("missing-target"), &broken).unwrap();
            let partial = scanner.scan_with_health(&config);
            assert_eq!(partial.health, ScanHealth::Partial);
            assert_eq!(partial.items.len(), 1);
            assert!(partial.issues.iter().any(|issue| issue.path == broken));
        }
    }
}

impl CodeBuddySessionScanner {
    /// Creates a scanner resolving `$CODEBUDDY_HOME` / `~/.codebuddy` from environment variables.
    pub fn new() -> Self {
        Self::default()
    }

    /// Creates a scanner pinned to an explicit [`CodeBuddyLayout`].
    pub fn with_layout(layout: CodeBuddyLayout) -> Self {
        Self {
            layout: Some(layout),
        }
    }

    fn resolve_layout(&self) -> CodeBuddyLayout {
        self.layout
            .clone()
            .unwrap_or_else(CodeBuddyLayout::from_env)
    }
}

impl SessionSourceScanner for CodeBuddySessionScanner {
    fn source_id(&self) -> &'static str {
        CODEBUDDY_SESSIONGRAPH_SOURCE_ID
    }

    fn display_name(&self) -> &'static str {
        CODEBUDDY_SESSIONGRAPH_DISPLAY_NAME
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
        let layout = self.resolve_layout();
        scan_codebuddy_sessions_with_layout_health(&layout)
    }

    fn scan_workspaces(&self, _config: &SessionGraphConfig) -> Vec<DiscoveredWorkspace> {
        let projects_dir = self.resolve_layout().projects_dir();
        let Ok(entries) = fs::read_dir(&projects_dir) else {
            return Vec::new();
        };
        let mut out = Vec::new();
        let mut seen = HashSet::new();
        for entry in entries.flatten() {
            if !entry.file_type().map(|t| t.is_dir()).unwrap_or(false) {
                continue;
            }
            let slug = entry.file_name().to_string_lossy().into_owned();
            if slug.starts_with('.') {
                continue;
            }
            let decoded = decode_workspace_slug(&slug);
            let trimmed = decoded.trim();
            if trimmed.is_empty() || !Path::new(trimmed).is_dir() {
                continue;
            }
            let norm = trimmed.replace('\\', "/").trim_end_matches('/').to_owned();
            if !seen.insert(norm) {
                continue;
            }
            let updated_at = fs::metadata(entry.path())
                .ok()
                .and_then(|m| m.modified().ok())
                .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                .map(|d| d.as_millis() as i64)
                .unwrap_or(0);
            out.push(DiscoveredWorkspace {
                source: CODEBUDDY_SESSIONGRAPH_SOURCE_ID,
                workspace: trimmed.to_owned(),
                name: Path::new(trimmed)
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned()),
                updated_at,
            });
        }
        out.sort_by(|a, b| a.workspace.cmp(&b.workspace));
        out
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
        let db_snap = read_codebuddy_db_snapshot(&layout.db_path()).unwrap_or_default();
        let parsed = parse_codebuddy_log_file(&discovered.file_path)?;

        let sid = parsed
            .session_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(&discovered.id_fallback);
        let db_conv = lookup_db_conversation(&db_snap, sid);

        let ws_fallback = db_conv
            .map(|c| c.cwd.as_str())
            .filter(|s| !s.trim().is_empty())
            .unwrap_or(&discovered.workspace_fallback);
        let title_fallback = db_conv.and_then(|c| c.title.as_deref());

        Ok(to_parsed_session(
            &parsed,
            &discovered.id_fallback,
            ws_fallback,
            title_fallback,
            discovered.mtime,
            limits,
        ))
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
        locate_codebuddy_session_or_db(&layout, session_id)
    }

    fn extract_work_record(
        &self,
        source_path: &Path,
        req: &WorkRecordRequest,
    ) -> flock_sessiongraph::Result<Option<WorkRecordResult>> {
        extract_work_record_from_codebuddy_log(source_path, req)
    }
}

/// Reads one raw event from a CodeBuddy source (`codebuddy-db://conversations/<id>` or
/// `.jsonl` transcript) strictly read-only.
pub fn read_raw_event_from_source(
    source_path: &Path,
    seq: i64,
) -> flock_sessiongraph::Result<Option<Value>> {
    read_raw_event_with_layout(&CodeBuddyLayout::from_env(), source_path, seq)
}

/// Layout-explicit variant of [`read_raw_event_from_source`] (ideal for hermetic tests and
/// `CodeBuddySessionScanner::read_raw_event`).
pub fn read_raw_event_with_layout(
    layout: &CodeBuddyLayout,
    source_path: &Path,
    seq: i64,
) -> flock_sessiongraph::Result<Option<Value>> {
    if seq < 0 {
        return Ok(None);
    }
    let raw_str = source_path.to_string_lossy();
    if let Some(conv_id) = raw_str.strip_prefix("codebuddy-db://conversations/") {
        let cid = conv_id.trim();
        if !validate_session_id(cid) {
            return Ok(None);
        }
        return read_codebuddy_db_raw_event(&layout.db_path(), cid, seq)
            .map_err(SessionGraphError::Io);
    }
    if !source_path.is_file() {
        return Ok(None);
    }
    if source_path.extension().and_then(|e| e.to_str()) != Some("jsonl") || seq == 0 {
        return Ok(None);
    }
    let read_error = |e| SessionGraphError::Io(format!("read {}: {e}", source_path.display()));
    let mut reader = BufReader::new(fs::File::open(source_path).map_err(read_error)?);
    // Skip earlier physical lines without allocating or decoding their payloads.
    for _ in 1..seq {
        if reader.skip_until(b'\n').map_err(read_error)? == 0 {
            return Ok(None);
        }
    }
    let Some((_, Some(record))) = BoundedJsonlLines::new(reader)
        .next_line()
        .map_err(read_error)?
    else {
        return Ok(None);
    };
    let event_type = record
        .get("type")
        .or_else(|| record.get("role"))
        .and_then(Value::as_str)
        .unwrap_or("event");
    Ok(Some(json!({
        "seq": seq,
        "time": time_field(&record).unwrap_or(0),
        "type": event_type,
        "record": record,
    })))
}

/// Scans `<codebuddy_home>/projects/**/*.jsonl` (primary CLI & IDE transcripts).
pub fn scan_codebuddy_sessions(codebuddy_home: &Path) -> Vec<DiscoveredSession> {
    let layout = CodeBuddyLayout::from_codebuddy_home(codebuddy_home);
    let db_snap = read_codebuddy_db_snapshot(&layout.db_path()).unwrap_or_default();
    scan_codebuddy_jsonl_projects(codebuddy_home, &db_snap, &mut Vec::new())
}

/// Scans both `<codebuddy_home>/projects/**/*.jsonl` and strictly read-only `<codebuddy_home>/codebuddy.db`,
/// deduplicating any conversation ID / `runtime_session_id` already backed by JSONL.
pub fn scan_codebuddy_sessions_with_layout(layout: &CodeBuddyLayout) -> Vec<DiscoveredSession> {
    scan_codebuddy_sessions_with_layout_health(layout).items
}

/// Reports errors from the same directory walk and SQLite snapshot that supply the sessions.
pub fn scan_codebuddy_sessions_with_layout_health(
    layout: &CodeBuddyLayout,
) -> ScanOutcome<DiscoveredSession> {
    scan_codebuddy_sessions_and_snapshot(layout).0
}

pub(crate) fn scan_codebuddy_sessions_and_snapshot(
    layout: &CodeBuddyLayout,
) -> (ScanOutcome<DiscoveredSession>, CodeBuddyDbSnapshot) {
    let mut issues = Vec::new();
    let db_path = layout.db_path();
    let db_snap = read_codebuddy_db_snapshot(&db_path).unwrap_or_else(|issue| {
        issues.push(issue);
        CodeBuddyDbSnapshot::default()
    });
    let mut found = scan_codebuddy_jsonl_projects(&layout.codebuddy_home, &db_snap, &mut issues);

    let mut seen_ids: HashSet<String> = HashSet::new();
    for d in &found {
        seen_ids.insert(session_identity(&d.id_fallback));
        if let Some(conv_id) = db_snap.runtime_to_conv_id.get(&d.id_fallback) {
            seen_ids.insert(session_identity(conv_id));
        }
        if let Some(rt_id) = db_snap.conv_to_runtime_id.get(&d.id_fallback) {
            seen_ids.insert(session_identity(rt_id));
        }
    }

    for conv in &db_snap.conversations {
        if seen_ids.contains(&session_identity(&conv.id))
            || conv
                .runtime_session_id
                .as_deref()
                .is_some_and(|rt| seen_ids.contains(&session_identity(rt)))
        {
            continue;
        }
        seen_ids.insert(session_identity(&conv.id));

        let mtime = conv.last_message_at.max(conv.created_at);
        let mut entries = Vec::new();
        if let Some(ref title) = conv.title
            && !title.trim().is_empty()
        {
            entries.push(ParsedEntry {
                seq: 0,
                time: mtime,
                turn: None,
                kind: "title",
                text: title.clone(),
                clipped: false,
            });
        }
        let parsed_session = ParsedSession {
            id: conv.id.clone(),
            cwd: conv.cwd.clone(),
            created_at: conv.created_at.max(0),
            last_at: mtime.max(0),
            title: conv.title.clone(),
            parent_session: None,
            origin: Some(CODEBUDDY_SESSIONGRAPH_SOURCE_ID.to_owned()),
            agent_preset: None,
            turns: 0,
            entries,
        };
        let size = conv.title.as_deref().map_or(0, str::len) as i64 + conv.cwd.len() as i64;
        found.push(DiscoveredSession {
            source: CODEBUDDY_SESSIONGRAPH_SOURCE_ID,
            source_path: format!("codebuddy-db://conversations/{}", conv.id),
            session_dir: layout.codebuddy_home.clone(),
            file_path: db_path.clone(),
            workspace_fallback: conv.cwd.clone(),
            id_fallback: conv.id.clone(),
            mtime,
            size,
            payload: DiscoveredPayload::Preparsed(parsed_session),
        });
    }

    found.sort_by(|a, b| a.source_path.cmp(&b.source_path));
    (
        ScanOutcome::from_parts(found, issues, Some(layout.projects_dir())),
        db_snap,
    )
}

fn scan_codebuddy_jsonl_projects(
    codebuddy_home: &Path,
    db_snap: &CodeBuddyDbSnapshot,
    issues: &mut Vec<ScanIssue>,
) -> Vec<DiscoveredSession> {
    let mut found = Vec::new();
    collect_codebuddy_jsonl_files(
        &codebuddy_home.join("projects"),
        None,
        MAX_PROJECT_WALK_DEPTH + 1,
        &mut found,
        issues,
    );

    for item in &mut found {
        item.id_fallback = transcript_id(item);
        if let Some(conv) = lookup_db_conversation(db_snap, &item.id_fallback)
            && !conv.cwd.trim().is_empty()
        {
            item.workspace_fallback.clone_from(&conv.cwd);
        }
    }
    if db_snap.runtime_to_conv_id.is_empty() {
        dedupe_codebuddy_jsonl_sessions(found)
    } else {
        dedupe_transcripts(found, |id| conversation_identity(db_snap, id))
    }
}

fn conversation_identity(snapshot: &CodeBuddyDbSnapshot, id: &str) -> String {
    let id = id.trim();
    session_identity(
        snapshot
            .runtime_to_conv_id
            .get(id)
            .map_or(id, String::as_str),
    )
}

fn transcript_id(item: &DiscoveredSession) -> String {
    header_session_id(&item.file_path)
        .filter(|id| validate_session_id(id))
        .unwrap_or_else(|| item.id_fallback.clone())
}

fn normalized_jsonl_path(path: &Path) -> String {
    let raw = path.to_string_lossy().replace('\\', "/");
    let normal = if let Some(share) = raw.strip_prefix("//?/UNC/") {
        format!("//{share}")
    } else {
        raw.strip_prefix("//?/").unwrap_or(&raw).to_owned()
    };
    let windows =
        cfg!(windows) || normal.starts_with("//") || normal.as_bytes().get(1) == Some(&b':');
    normalize_cmp_path(Path::new(&normal), windows)
}

fn session_identity(id: &str) -> String {
    let id = id.trim();
    // Preserve case for opaque IDs while accepting alternate UUID spellings.
    uuid::Uuid::parse_str(id).map_or_else(|_| id.to_owned(), |uuid| uuid.to_string())
}

fn preferred_transcript(a: &DiscoveredSession, b: &DiscoveredSession) -> std::cmp::Ordering {
    b.mtime
        .cmp(&a.mtime)
        .then_with(|| b.size.cmp(&a.size))
        .then_with(|| a.file_path.as_os_str().cmp(b.file_path.as_os_str()))
        .then_with(|| a.source_path.cmp(&b.source_path))
        .then_with(|| a.id_fallback.cmp(&b.id_fallback))
}

/// Keep one transcript per session ID or normalized file path. Prefer the
/// newest file, then the largest, then the lexically first path on ties.
pub fn dedupe_codebuddy_jsonl_sessions(sessions: Vec<DiscoveredSession>) -> Vec<DiscoveredSession> {
    dedupe_transcripts(sessions, session_identity)
}

fn dedupe_transcripts(
    mut sessions: Vec<DiscoveredSession>,
    identity: impl Fn(&str) -> String,
) -> Vec<DiscoveredSession> {
    sessions.sort_by(preferred_transcript);
    let mut paths = HashSet::new();
    let mut ids = HashSet::new();
    sessions.retain(|session| {
        let path = normalized_jsonl_path(&session.file_path);
        let id = identity(&session.id_fallback);
        if paths.contains(&path) || ids.contains(&id) {
            return false;
        }
        if !id.is_empty() {
            ids.insert(id);
        }
        if !path.is_empty() {
            paths.insert(path);
        }
        true
    });
    sessions.sort_by(|a, b| a.file_path.as_os_str().cmp(b.file_path.as_os_str()));
    sessions
}

fn collect_codebuddy_jsonl_files(
    dir: &Path,
    slug_cwd: Option<&str>,
    depth: u32,
    out: &mut Vec<DiscoveredSession>,
    issues: &mut Vec<ScanIssue>,
) {
    let entries = match fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(error) => {
            issues.push(codebuddy_scan_issue(dir, error));
            return;
        }
    };
    for entry in entries {
        let entry = match entry {
            Ok(entry) => entry,
            Err(error) => {
                issues.push(codebuddy_scan_issue(dir, error));
                continue;
            }
        };
        let name = entry.file_name().to_string_lossy().into_owned();
        if name.starts_with('.') {
            continue;
        }
        let path = entry.path();
        let file_type = match entry.file_type() {
            Ok(file_type) => file_type,
            Err(error) => {
                issues.push(codebuddy_scan_issue(&path, error));
                continue;
            }
        };
        if file_type.is_dir() {
            if depth > 0 {
                // Only the first directory below projects encodes a workspace.
                let cwd = match slug_cwd {
                    Some(cwd) => cwd,
                    None => &decode_workspace_slug(&name),
                };
                collect_codebuddy_jsonl_files(&path, Some(cwd), depth - 1, out, issues);
            }
            continue;
        }
        if file_type.is_symlink() {
            if let Err(error) = fs::metadata(&path) {
                issues.push(codebuddy_scan_issue(&path, error));
            }
            continue;
        }
        if !file_type.is_file() || path.extension().and_then(|e| e.to_str()) != Some("jsonl") {
            continue;
        }
        let metadata = match fs::metadata(&path) {
            Ok(metadata) => metadata,
            Err(error) => {
                issues.push(codebuddy_scan_issue(&path, error));
                continue;
            }
        };
        let Some(slug_cwd) = slug_cwd else {
            continue;
        };
        out.push(DiscoveredSession {
            source: CODEBUDDY_SESSIONGRAPH_SOURCE_ID,
            source_path: path.to_string_lossy().into_owned(),
            session_dir: dir.to_path_buf(),
            file_path: path.clone(),
            workspace_fallback: slug_cwd.to_owned(),
            id_fallback: codebuddy_fallback_id(&path),
            mtime: mtime_millis(&metadata),
            size: metadata.len() as i64,
            payload: DiscoveredPayload::File(path),
        });
    }
}

/// Locates a CodeBuddy `.jsonl` transcript for `session_id` under `<codebuddy_home>/projects/`.
/// Rejects path traversal segments.
pub fn locate_codebuddy_session_log(codebuddy_home: &Path, session_id: &str) -> Option<PathBuf> {
    if !validate_session_id(session_id) {
        return None;
    }
    let target = session_identity(session_id);
    locate_transcript(codebuddy_home, |id| session_identity(id) == target)
}

fn locate_transcript(codebuddy_home: &Path, matches: impl Fn(&str) -> bool) -> Option<PathBuf> {
    let mut candidates = Vec::new();
    // Include the projects directory itself, then the same depth as discovery.
    collect_codebuddy_jsonl_files(
        &codebuddy_home.join("projects"),
        Some(""),
        MAX_PROJECT_WALK_DEPTH + 1,
        &mut candidates,
        &mut Vec::new(),
    );
    candidates.sort_by(preferred_transcript);
    candidates
        .into_iter()
        .find(|item| matches(&transcript_id(item)))
        .map(|item| item.file_path)
}

fn locate_codebuddy_session_or_db(layout: &CodeBuddyLayout, session_id: &str) -> Option<PathBuf> {
    let db_path = layout.db_path();
    let db_snap = read_codebuddy_db_snapshot(&db_path).unwrap_or_default();
    let target = conversation_identity(&db_snap, session_id);
    locate_transcript(&layout.codebuddy_home, |id| {
        conversation_identity(&db_snap, id) == target
    })
    .or_else(|| {
        let id = session_id.trim();
        (db_snap.by_id.contains_key(id)
            || db_snap.runtime_to_conv_id.contains_key(id)
            || db_snap.conv_to_runtime_id.contains_key(id))
        .then_some(db_path)
    })
}

fn lookup_db_conversation<'a>(
    db_snap: &'a CodeBuddyDbSnapshot,
    session_id: &str,
) -> Option<&'a crate::session_log::CodeBuddyDbConversation> {
    db_snap.by_id.get(session_id).or_else(|| {
        db_snap
            .runtime_to_conv_id
            .get(session_id)
            .and_then(|cid| db_snap.by_id.get(cid))
    })
}

fn mtime_millis(metadata: &fs::Metadata) -> i64 {
    metadata
        .modified()
        .ok()
        .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|duration| duration.as_millis() as i64)
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use rusqlite::Connection;
    use tempfile::TempDir;

    #[test]
    fn parse_captures_codebuddy_tool_result_and_reads_db_raw_event() {
        let tmp = TempDir::new().unwrap();
        let cb_home = tmp.path().join("codebuddy");
        fs::create_dir_all(&cb_home).unwrap();
        let layout = CodeBuddyLayout::from_codebuddy_home(&cb_home);

        // 1. Tencent + Claude-style JSONL tool_result capture
        let log_path = tmp.path().join("cb-tr.jsonl");
        let lines = [
            r#"{"type":"session-meta","sessionId":"cb-1","cwd":"/repo","timestamp":"2026-12-26T01:00:01Z"}"#,
            r#"{"type":"function_call","call_id":"fc1","name":"run_bash","arguments":"cargo check","timestamp":"2026-12-26T01:00:02Z"}"#,
            r#"{"type":"function_call_result","call_id":"fc1","status":"error","output":"compiler exploded with errors","timestamp":"2026-12-26T01:00:03Z"}"#,
            r#"{"type":"user","timestamp":"2026-12-26T01:00:04Z","message":{"content":[{"type":"tool_result","tool_use_id":"fc1","content":"ok retry result"}]}}"#,
        ];
        fs::write(&log_path, format!("{}\n", lines.join("\n"))).unwrap();

        let scanner = CodeBuddySessionScanner::with_layout(layout.clone());
        let discovered = DiscoveredSession {
            source: CODEBUDDY_SESSIONGRAPH_SOURCE_ID,
            source_path: log_path.to_string_lossy().into_owned(),
            session_dir: tmp.path().to_path_buf(),
            file_path: log_path.clone(),
            workspace_fallback: "/repo".to_owned(),
            id_fallback: "cb-1".to_owned(),
            mtime: 1,
            size: 1,
            payload: DiscoveredPayload::File(log_path.clone()),
        };
        let limits = ParseLimits {
            max_entry_chars: 500,
            tool_call_chars: 30,
        };
        let parsed = scanner.parse(&discovered, &limits).unwrap();
        let trs: Vec<_> = parsed
            .entries
            .iter()
            .filter(|e| e.kind == "tool_result")
            .collect();
        assert_eq!(trs.len(), 2);
        assert_eq!(trs[0].text, "[run_bash error] compiler expl");
        assert!(trs[0].clipped);
        assert_eq!(trs[1].text, "[run_bash] ok retry result");

        // JSONL raw event
        let raw_ev = read_raw_event_from_source(&log_path, 3).unwrap().unwrap();
        assert_eq!(raw_ev["seq"], 3);
        assert_eq!(raw_ev["type"], "function_call_result");
        assert!(read_raw_event_from_source(&log_path, 99).unwrap().is_none());

        // 2. codebuddy.db read-only raw event
        let db_path = layout.db_path();
        let conn = Connection::open(&db_path).unwrap();
        conn.execute(
            "CREATE TABLE conversations (id TEXT PRIMARY KEY, workspace TEXT, title TEXT, created_at INTEGER, last_message_at INTEGER)",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO conversations VALUES ('conv-1', '/repo', 'DB Only Title', 1000, 2000)",
            [],
        )
        .unwrap();
        drop(conn);

        let db_ev = read_raw_event_with_layout(
            &layout,
            Path::new("codebuddy-db://conversations/conv-1"),
            0,
        )
        .unwrap()
        .unwrap();
        assert_eq!(db_ev["seq"], 0);
        assert_eq!(db_ev["type"], "conversation");
        assert_eq!(db_ev["data"]["title"], "DB Only Title");
        assert_eq!(db_ev["time"], 2_000_000);

        assert!(
            read_raw_event_with_layout(
                &layout,
                Path::new("codebuddy-db://conversations/conv-1"),
                1
            )
            .unwrap()
            .is_none()
        );
        assert!(
            read_raw_event_with_layout(
                &layout,
                Path::new("codebuddy-db://conversations/missing"),
                0
            )
            .unwrap()
            .is_none()
        );
        assert!(
            read_raw_event_with_layout(
                &layout,
                Path::new("codebuddy-db://conversations/../bad"),
                0
            )
            .unwrap()
            .is_none()
        );
    }

    #[test]
    fn physical_lines_survive_oversize_invalid_utf8_and_partial_writes() {
        use std::io::Write;

        let tmp = TempDir::new().unwrap();
        let layout = CodeBuddyLayout::from_codebuddy_home(tmp.path());
        let path = tmp.path().join("mixed.jsonl");
        let mut file = fs::File::create(&path).unwrap();
        file.write_all(b"\r\n{\"type\":\"user\",\"content\":\"\xff\"}\n")
            .unwrap();
        file.write_all(b"{\"type\":\"user\",\"content\":\"")
            .unwrap();
        std::io::copy(
            &mut std::io::Read::take(std::io::repeat(b'x'), 5 * 1024 * 1024),
            &mut file,
        )
        .unwrap();
        file.write_all(b"\"}\r\n[]\n").unwrap();
        file.write_all(
            concat!(
                r#"{"type":"user","content":"你好🙂","timestamp":"1700000000123999999"}"#,
                "\r\n",
                r#"{"type":"assistant","content":"答复🚀","createdAt":1700000001.25}"#
            )
            .as_bytes(),
        )
        .unwrap();
        file.flush().unwrap();

        let raw = |seq| read_raw_event_with_layout(&layout, &path, seq).unwrap();
        for seq in [-1, 0, 1, 2, 3, 4, 7] {
            assert!(raw(seq).is_none(), "unexpected record on line {seq}");
        }
        for append in [false, true] {
            if append {
                file.write_all(b"\r\n{\"incomplete\":\n{\"text\":\"\xf0\x9f")
                    .unwrap();
                file.flush().unwrap();
            }
            let parsed = parse_codebuddy_log_file(&path).unwrap();
            assert_eq!(parsed.first_user_text.as_deref(), Some("你好🙂"));
            assert_eq!(parsed.last_assistant_text.as_deref(), Some("答复🚀"));
            assert_eq!(parsed.entries.len(), 2);
            for (entry, (seq, time)) in parsed
                .entries
                .iter()
                .zip([(5, 1_700_000_000_123_i64), (6, 1_700_000_001_250)])
            {
                let value = raw(seq).unwrap();
                assert_eq!((entry.seq, entry.time), (seq, time));
                assert_eq!(value["seq"], seq);
                assert_eq!(value["time"], time);
            }
            assert_eq!(raw(5).unwrap()["record"]["content"], "你好🙂");
            assert_eq!(raw(6).unwrap()["record"]["content"], "答复🚀");
            assert!(raw(7).is_none());
            assert!(raw(8).is_none());
        }
    }

    fn discovered_file(path: &str, id: &str, mtime: i64, size: i64) -> DiscoveredSession {
        let file_path = PathBuf::from(path);
        DiscoveredSession {
            source: CODEBUDDY_SESSIONGRAPH_SOURCE_ID,
            source_path: path.to_owned(),
            session_dir: file_path.parent().unwrap().to_owned(),
            file_path: file_path.clone(),
            workspace_fallback: String::new(),
            id_fallback: id.to_owned(),
            mtime,
            size,
            payload: DiscoveredPayload::File(file_path),
        }
    }

    #[test]
    fn dedupe_resolves_id_path_and_ties_independently_of_input_order() {
        for reverse in [false, true] {
            let mut items = vec![
                discovered_file("A/old.jsonl", "same", 10, 999),
                discovered_file("B/small.jsonl", "same", 20, 1),
                discovered_file("C/z.jsonl", "same", 20, 10),
                discovered_file("C/a.jsonl", " same ", 20, 10),
                discovered_file(r"\\?\D:\Repo\file.jsonl", "other", 15, 4),
                discovered_file("d:/repo/folder/.././file.jsonl", "new", 16, 5),
                discovered_file("X/one.jsonl", "", 10, 0),
                discovered_file("X/two.jsonl", "", 10, 0),
            ];
            if reverse {
                items.reverse();
            }
            let result = dedupe_codebuddy_jsonl_sessions(items);
            let paths: Vec<_> = result.iter().map(|d| d.source_path.as_str()).collect();
            assert_eq!(
                paths,
                [
                    "C/a.jsonl",
                    "X/one.jsonl",
                    "X/two.jsonl",
                    "d:/repo/folder/.././file.jsonl"
                ]
            );
        }
    }

    #[test]
    fn scan_and_lookup_prefer_the_same_copy_even_when_renamed() {
        let tmp = TempDir::new().unwrap();
        let layout = CodeBuddyLayout::from_codebuddy_home(tmp.path());
        let a = layout.projects_dir().join("alpha");
        let b = layout.projects_dir().join("beta");
        fs::create_dir_all(&a).unwrap();
        fs::create_dir_all(&b).unwrap();
        let original = a.join("current.jsonl");
        let copy = b.join("renamed.jsonl");
        let alias = a.join("conversation.jsonl");
        fs::write(&alias, "{}").unwrap();
        let record = r#"{"type":"session-meta","session_id":"current"}"#;
        fs::write(&original, record).unwrap();
        fs::write(&copy, format!("\n{record}\n")).unwrap();
        let same_time = std::time::SystemTime::now();
        for path in [&original, &copy, &alias] {
            fs::File::options()
                .write(true)
                .open(path)
                .unwrap()
                .set_modified(same_time)
                .unwrap();
        }
        let db = Connection::open(layout.db_path()).unwrap();
        db.execute_batch(
            "CREATE TABLE conversations (id TEXT, workspace TEXT, title TEXT, created_at REAL, last_message_at TEXT, runtime_session_id TEXT);
             INSERT INTO conversations VALUES ('conversation', '/repo', 'title', 1700000000.125, '2023-11-14T22:13:21Z', 'current');"
        ).unwrap();
        drop(db);
        let snap = read_codebuddy_db_snapshot(&layout.db_path()).unwrap();
        assert_eq!(snap.conversations[0].created_at, 1_700_000_000_125);
        assert_eq!(snap.conversations[0].last_message_at, 1_700_000_001_000);
        for found in [
            scan_codebuddy_sessions(tmp.path()),
            scan_codebuddy_sessions_with_layout(&layout),
        ] {
            assert_eq!(found.len(), 1);
            assert_eq!(found[0].file_path, copy);
            assert_eq!(found[0].workspace_fallback, "/repo");
        }
        assert_eq!(
            locate_codebuddy_session_log(tmp.path(), "current"),
            Some(copy.clone())
        );
        assert_eq!(
            locate_codebuddy_session_or_db(&layout, "conversation"),
            Some(copy)
        );
    }
}
