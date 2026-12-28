//! [`KimiSessionScanner`] implementing [`flock_sessiongraph::SessionSourceScanner`].
//!
//! Strictly read-only multi-generation Kimi session discovery (`source_id = "kimi"`):
//! 1. **Primary (`MoonshotAI/kimi-code`, `<kimi_home>`)**:
//!    - Reads `<kimi_home>/session_index.jsonl` (`sessionId`, `sessionDir`, `workDir`)
//!    - Walks `<kimi_home>/sessions/<workDirKey>/<sid>/` (`state.json` + `agents/main/wire.jsonl`
//!      or fallback `wire.jsonl`)
//! 2. **Read-only legacy fallback (`MoonshotAI/kimi-cli`, `~/.kimi`)**:
//!    - Walks `<legacy_kimi_home>/sessions/<hash>/<sid>/{wire.jsonl, context.jsonl}`
//!    - Deduplicated against primary `<kimi_home>` session IDs (primary wins).

use crate::layout::{
    KIMI_SESSIONGRAPH_DISPLAY_NAME, KIMI_SESSIONGRAPH_SOURCE_ID, KimiLayout, validate_session_id,
};
use crate::session_io::{JsonlReader, read_json};
use crate::session_log::{
    DEFAULT_PARSE_LIMITS, KimiIndexEntry, KimiSessionState, SessionRoot, clip_utf16, display_text,
    extract_work_record_from_kimi_log, fallback_title_from_text, is_session_file, kimi_fallback_id,
    parse_kimi_log_file, parse_timestamp_ms, push_entry, push_title_entry, read_kimi_session_index,
    read_kimi_session_state, read_state_file, record_time_ms, session_dir_from_log_path,
    to_parsed_session,
};
use crate::workspace::workspace_key;
use flock_sessiongraph::write::{ExistingIndex, normalize_source_key};
use flock_sessiongraph::{
    DiscoveredPayload, DiscoveredSession, DiscoveredWorkspace, ParseLimits, ParsedSession,
    ScanIssue, ScanOutcome, SessionGraphConfig, SessionGraphError, SessionSourceScanner,
    WorkRecordRequest, WorkRecordResult,
};
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};
use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

/// Lightweight local session summary returned by [`list_local_kimi_sessions`] for runtime listing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LocalKimiSessionInfo {
    pub session_id: String,
    pub title: Option<String>,
    pub workspace_path: Option<String>,
    pub updated_at_ms: i64,
    pub summary: Option<String>,
    pub log_path: PathBuf,
}

#[cfg(test)]
mod scan_health_tests {
    use super::*;
    use flock_sessiongraph::ScanHealth;
    use tempfile::TempDir;

    #[test]
    fn scan_issue_preserves_io_classification() {
        let issue = |error| kimi_scan_issue(Path::new("source"), error);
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
    fn health_scan_stays_within_the_session_root() {
        use std::os::unix::fs::symlink;
        let tmp = TempDir::new().unwrap();
        let layout = KimiLayout::from_kimi_home(tmp.path().join("kimi"));
        let outside = tmp.path().join("outside");
        fs::create_dir_all(&outside).unwrap();
        fs::create_dir_all(layout.sessions_dir()).unwrap();
        symlink(tmp.path().join("missing"), outside.join("lost")).unwrap();
        symlink(outside, layout.sessions_dir().join("linked")).unwrap();
        let outcome = scan_kimi_sessions_with_layout_health(&layout);
        assert_eq!(outcome.health, ScanHealth::Empty);
        assert!(outcome.issues.is_empty());
    }

    #[test]
    fn index_scan_protects_only_previously_indexed_missing_roots() {
        use flock_sessiongraph::write::ExistingSession;

        let tmp = TempDir::new().unwrap();
        let layout = KimiLayout::from_kimi_home(tmp.path().join("primary"));
        let sibling = layout.legacy_sessions_dir();
        fs::create_dir_all(layout.sessions_dir()).unwrap();
        let scanner = KimiSessionScanner::with_layout(layout);
        let config = SessionGraphConfig::isolated(tmp.path().join("index.db"));
        let indexed = |source: &str, root: &Path| {
            let path = root
                .join("repo/session/wire.jsonl")
                .to_string_lossy()
                .into_owned();
            let key = normalize_source_key(&path);
            let row = ExistingSession {
                id: "session".into(),
                source: source.into(),
                workspace: String::new(),
                source_key: key.clone(),
                source_path: path,
                mtime: 0,
                size: 0,
            };
            ExistingIndex::from([(key, row)])
        };
        let scan = |rows: &ExistingIndex| scanner.scan_for_index(&config, Some(rows));
        assert!(scan(&indexed("other", &sibling)).is_complete());
        assert!(
            scan(&indexed(
                scanner.source_id(),
                &sibling.with_extension("old")
            ))
            .is_complete()
        );
        let previous = indexed(scanner.source_id(), &sibling);
        let partial = scan(&previous);
        assert_eq!(partial.health, ScanHealth::Partial);
        assert_eq!(partial.issues[0].path, sibling);
        fs::create_dir_all(&sibling).unwrap();
        assert_eq!(scan(&previous).health, ScanHealth::Empty);

        // Discovery canonicalizes session directories, including symlinked home prefixes.
        let previous = indexed(scanner.source_id(), &sibling.canonicalize().unwrap());
        fs::remove_dir(&sibling).unwrap();
        assert_eq!(scan(&previous).health, ScanHealth::Partial);
    }

    #[test]
    fn scan_health_distinguishes_missing_empty_complete_and_partial() {
        let tmp = TempDir::new().unwrap();
        let home = tmp.path().join("kimi");
        let scanner = KimiSessionScanner::with_layout(KimiLayout::from_kimi_home(&home));
        let config = SessionGraphConfig::isolated(tmp.path().join("index.db"));
        assert_eq!(
            scanner.scan_with_health(&config).health,
            ScanHealth::RootMissing
        );

        let session_root = home.join("sessions");
        fs::create_dir_all(&session_root).unwrap();
        assert_eq!(scanner.scan_with_health(&config).health, ScanHealth::Empty);
        let session_dir = session_root
            .join("workspace")
            .join("00000000-0000-4000-8000-000000000001");
        fs::create_dir_all(&session_dir).unwrap();
        fs::write(session_dir.join("wire.jsonl"), b"{}\n").unwrap();
        let complete = scanner.scan_with_health(&config);
        assert_eq!(complete.health, ScanHealth::Ok);
        assert_eq!(complete.items.len(), 1);

        #[cfg(unix)]
        {
            use std::os::unix::fs::symlink;
            let broken = session_root.join("broken-bucket");
            symlink(tmp.path().join("missing-target"), &broken).unwrap();
            let partial = scanner.scan_with_health(&config);
            assert_eq!(partial.health, ScanHealth::Partial);
            assert_eq!(partial.items.len(), 1);
            assert!(partial.issues.iter().any(|issue| issue.path == broken));
        }
    }
}

/// SessionGraph scanner for Kimi Code (`source_id = "kimi"`).
#[derive(Debug, Default)]
pub struct KimiSessionScanner {
    /// Optional explicit layout (used in hermetic tests or custom `$KIMI_CODE_HOME`).
    layout: Option<KimiLayout>,
}

impl KimiSessionScanner {
    /// Creates a scanner resolving `$KIMI_CODE_HOME` / `$KIMI_HOME` / `~/.kimi-code` from env.
    pub fn new() -> Self {
        Self::default()
    }

    /// Creates a scanner pinned to an explicit [`KimiLayout`].
    pub fn with_layout(layout: KimiLayout) -> Self {
        Self {
            layout: Some(layout),
        }
    }

    fn resolve_layout(&self) -> KimiLayout {
        self.layout.clone().unwrap_or_else(KimiLayout::from_env)
    }
}

impl SessionSourceScanner for KimiSessionScanner {
    fn source_id(&self) -> &'static str {
        KIMI_SESSIONGRAPH_SOURCE_ID
    }

    fn display_name(&self) -> &'static str {
        KIMI_SESSIONGRAPH_DISPLAY_NAME
    }

    fn read_raw_event(
        &self,
        source_path: &Path,
        seq: i64,
    ) -> flock_sessiongraph::Result<Option<serde_json::Value>> {
        read_raw_event_from_source(source_path, seq)
    }

    fn root_path(&self, _config: &SessionGraphConfig) -> Option<PathBuf> {
        Some(self.resolve_layout().sessions_dir())
    }

    fn scan(&self, _config: &SessionGraphConfig) -> Vec<DiscoveredSession> {
        self.scan_with_health(_config).items
    }

    fn scan_with_health(&self, _config: &SessionGraphConfig) -> ScanOutcome<DiscoveredSession> {
        scan_kimi_sessions_with_layout_health(&self.resolve_layout())
    }

    fn scan_for_index(
        &self,
        _config: &SessionGraphConfig,
        previous: Option<&ExistingIndex>,
    ) -> ScanOutcome<DiscoveredSession> {
        scan_kimi_roots(&self.resolve_layout(), previous)
    }

    fn scan_workspaces(&self, _config: &SessionGraphConfig) -> Vec<DiscoveredWorkspace> {
        let layout = self.resolve_layout();
        scan_kimi_registered_workspaces(&layout.kimi_home)
    }

    fn parse(
        &self,
        discovered: &DiscoveredSession,
        limits: &ParseLimits,
    ) -> Result<ParsedSession, String> {
        if let DiscoveredPayload::Preparsed(ref session) = discovered.payload {
            // Discovery only knows the default budget. Recover longer text when
            // the caller supplies a larger limit and the original state still exists.
            if limits.max_entry_chars > DEFAULT_PARSE_LIMITS.max_entry_chars
                && session.entries.iter().any(|e| e.clipped)
                && discovered
                    .file_path
                    .file_name()
                    .is_some_and(|n| n == "state.json")
                && let Some(state) = read_state_file(&discovered.session_dir)
            {
                return Ok(state_only_parsed_session(
                    &session.id,
                    &session.cwd,
                    &state,
                    session.last_at,
                    limits,
                ));
            }
            let mut session = session.clone();
            apply_parse_limits(&mut session, limits);
            return Ok(session);
        }
        let session_dir = session_dir_from_log_path(&discovered.file_path)
            .unwrap_or_else(|| discovered.session_dir.clone());
        let state = read_state_file(&session_dir);
        if discovered
            .file_path
            .file_name()
            .is_some_and(|n| n == "state.json")
        {
            let state = state.ok_or("invalid or oversized Kimi state.json")?;
            return Ok(state_only_parsed_session(
                state.id.as_deref().unwrap_or(&discovered.id_fallback),
                state
                    .cwd
                    .as_deref()
                    .unwrap_or(&discovered.workspace_fallback),
                &state,
                discovered.mtime.max(state.updated_at).max(state.created_at),
                limits,
            ));
        }
        let layout = self.resolve_layout();
        let index = read_kimi_session_index(&layout.kimi_home);
        let parsed = parse_kimi_log_file(&discovered.file_path)?;

        let sid = state
            .as_ref()
            .and_then(|s| s.id.as_deref())
            .or(parsed.session_id.as_deref())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(&discovered.id_fallback);

        let index_cwd = index
            .get(sid)
            .map(|e| e.work_dir.as_str())
            .filter(|s| !s.trim().is_empty());
        let ws_fallback = state
            .as_ref()
            .and_then(|s| s.cwd.as_deref())
            .or(index_cwd)
            .unwrap_or(&discovered.workspace_fallback);
        let title_fallback = state
            .as_ref()
            .and_then(|s| s.title.as_deref())
            .or_else(|| state.as_ref().and_then(|s| s.last_prompt.as_deref()));

        let mut session = to_parsed_session(
            &parsed,
            sid,
            ws_fallback,
            title_fallback,
            discovered.mtime,
            limits,
        );
        if let Some(ref st) = state {
            if st.created_at > 0 && (session.created_at == 0 || st.created_at < session.created_at)
            {
                session.created_at = st.created_at;
            }
            if st.updated_at > session.last_at {
                session.last_at = st.updated_at;
            }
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
        locate_kimi_session_log(&layout, session_id)
    }

    fn extract_work_record(
        &self,
        source_path: &Path,
        req: &WorkRecordRequest,
    ) -> flock_sessiongraph::Result<Option<WorkRecordResult>> {
        extract_work_record_from_kimi_log(source_path, req)
    }
}

/// Reads one raw event from either a Kimi JSON state file (`state.json`) or a JSONL session
/// log (`wire.jsonl` / `context.jsonl`).
pub fn read_raw_event_from_source(
    source_path: &Path,
    seq: i64,
) -> flock_sessiongraph::Result<Option<Value>> {
    if seq < 0 || !source_path.is_file() {
        return Ok(None);
    }
    let ext = source_path
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase());
    match ext.as_deref() {
        Some("json") => {
            let Some(val) = read_json(source_path).map_err(|e| {
                SessionGraphError::Io(format!("read {}: {e}", source_path.display()))
            })?
            else {
                return Ok(None);
            };
            if !val.is_object() {
                return Ok(None);
            }
            let ts = ["updatedAt", "updated_at", "createdAt", "created_at"]
                .into_iter()
                .find_map(|k| val.get(k).and_then(parse_timestamp_ms))
                .unwrap_or(0);
            if seq == 0 {
                return Ok(Some(json!({
                    "seq": 0,
                    "time": ts,
                    "type": "state",
                    "data": val,
                })));
            }
            if seq == 1 {
                let has_prompt = val
                    .get("lastPrompt")
                    .or_else(|| val.get("last_prompt"))
                    .and_then(Value::as_str)
                    .is_some_and(|s| !s.trim().is_empty());
                if has_prompt {
                    return Ok(Some(json!({
                        "seq": 1,
                        "time": ts,
                        "type": "last_prompt",
                        "data": val,
                    })));
                }
            }
            Ok(None)
        }
        Some("jsonl") => {
            if seq == 0 {
                return Ok(None);
            }
            let io_error =
                |e| SessionGraphError::Io(format!("read {}: {e}", source_path.display()));
            let mut lines = JsonlReader::new(fs::File::open(source_path).map_err(io_error)?);
            while let Some((line_seq, raw_line)) = lines.next_line().map_err(io_error)? {
                if line_seq > seq {
                    break;
                }
                if line_seq != seq {
                    continue;
                }
                let line = raw_line.trim();
                if line.is_empty() {
                    return Ok(None);
                }
                let Ok(record) = serde_json::from_str::<Value>(line) else {
                    return Ok(None);
                };
                if !record.is_object() {
                    return Ok(None);
                }
                let event_type = record
                    .get("type")
                    .and_then(Value::as_str)
                    .or_else(|| {
                        record
                            .get("message")
                            .and_then(|m| m.get("type"))
                            .and_then(Value::as_str)
                    })
                    .or_else(|| record.get("role").and_then(Value::as_str))
                    .unwrap_or("event")
                    .to_owned();
                let event_time = record_time_ms(&record).unwrap_or(0);
                return Ok(Some(json!({
                    "seq": line_seq,
                    "time": event_time,
                    "type": event_type,
                    "record": record,
                })));
            }
            Ok(None)
        }
        _ => Ok(None),
    }
}

/// Scans `<kimi_home>` (and sibling `~/.kimi` legacy fallback) strictly read-only.
pub fn scan_kimi_sessions(kimi_home: &Path) -> Vec<DiscoveredSession> {
    let layout = KimiLayout::from_kimi_home(kimi_home);
    scan_kimi_sessions_with_layout(&layout)
}

/// Scans both primary `<layout.kimi_home>` and read-only legacy `<layout.legacy_kimi_home>`
/// sessions, deduplicating by `session_id` (primary takes precedence).
pub fn scan_kimi_sessions_with_layout(layout: &KimiLayout) -> Vec<DiscoveredSession> {
    let index = read_kimi_session_index(&layout.kimi_home);
    let mut found: Vec<DiscoveredSession> = Vec::new();
    let mut seen_ids: HashSet<String> = HashSet::new();

    // 1. Primary `<kimi_home>/sessions/<workDirKey>/<sid>/`
    let primary_dirs = collect_session_dirs(&layout.sessions_dir());
    for session_dir in primary_dirs {
        if let Some(disc) = discover_session_dir(&session_dir, &index, &mut seen_ids) {
            found.push(disc);
        }
    }

    // 2. Index-only layouts may be deeper than the normal two-level walk.
    let primary_root = SessionRoot::new(&layout.sessions_dir());
    let mut idx_entries: Vec<&KimiIndexEntry> = index.values().collect();
    idx_entries.sort_by(|a, b| a.session_id.cmp(&b.session_id));
    for entry in idx_entries {
        if !validate_session_id(&entry.session_id) || seen_ids.contains(&entry.session_id) {
            continue;
        }
        if let Some(dir) = primary_root
            .as_ref()
            .and_then(|root| root.resolve_dir(&entry.session_dir))
            && let Some(disc) = discover_session_dir(&dir, &index, &mut seen_ids)
        {
            found.push(disc);
        }
    }

    // 3. Strictly read-only legacy fallback (`~/.kimi/sessions/<hash>/<sid>/`)
    if layout.legacy_kimi_home != layout.kimi_home {
        let legacy_dirs = collect_session_dirs(&layout.legacy_sessions_dir());
        for session_dir in legacy_dirs {
            if let Some(disc) = discover_session_dir(&session_dir, &index, &mut seen_ids) {
                found.push(disc);
            }
        }
    }

    found.sort_by(|a, b| a.source_path.cmp(&b.source_path));
    found
}

/// Scans Kimi sessions and retains failures from the primary and legacy directory trees.
pub fn scan_kimi_sessions_with_layout_health(
    layout: &KimiLayout,
) -> ScanOutcome<DiscoveredSession> {
    scan_kimi_roots(layout, None)
}

fn scan_kimi_roots(
    layout: &KimiLayout,
    previous: Option<&ExistingIndex>,
) -> ScanOutcome<DiscoveredSession> {
    let items = scan_kimi_sessions_with_layout(layout);
    let roots = [layout.sessions_dir(), layout.legacy_sessions_dir()];
    let mut issues = Vec::new();
    let mut any_root_available = false;
    let mut missing_roots = Vec::new();
    let mut unique_roots = HashSet::new();

    for root in roots {
        if !unique_roots.insert(root.clone()) {
            continue;
        }
        match audit_kimi_sessions_root(&root, &mut issues) {
            KimiRootAudit::Available => any_root_available = true,
            KimiRootAudit::Missing(issue) => missing_roots.push(issue),
            KimiRootAudit::Failed => any_root_available = true,
        }
    }
    if !any_root_available {
        issues.extend(missing_roots.into_iter().take(1));
    } else if let Some(rows) = previous {
        // A missing sibling is optional only if it owns no indexed sessions.
        for mut issue in missing_roots {
            let root = normalize_source_key(&issue.path.to_string_lossy());
            // Kimi discovery resolves real paths. The missing directory itself
            // cannot be canonicalized, but its surviving ancestors can.
            let resolved = issue.path.ancestors().skip(1).find_map(|ancestor| {
                let parent = ancestor.canonicalize().ok()?;
                let path = parent.join(issue.path.strip_prefix(ancestor).ok()?);
                Some(normalize_source_key(&path.to_string_lossy()))
            });
            if rows.values().any(|row| {
                let path = Path::new(&row.source_key);
                row.source == KIMI_SESSIONGRAPH_SOURCE_ID
                    && (path.starts_with(&root)
                        || resolved.as_ref().is_some_and(|dir| path.starts_with(dir)))
            }) {
                issue.health = flock_sessiongraph::ScanHealth::Partial;
                issues.push(issue);
            }
        }
    }
    ScanOutcome::from_parts(items, issues, Some(layout.sessions_dir()))
}

enum KimiRootAudit {
    Available,
    Missing(ScanIssue),
    Failed,
}

fn audit_kimi_sessions_root(root: &Path, issues: &mut Vec<ScanIssue>) -> KimiRootAudit {
    let metadata = match fs::metadata(root) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == ErrorKind::NotFound => {
            return KimiRootAudit::Missing(kimi_scan_issue(root, error));
        }
        Err(error) => {
            issues.push(kimi_scan_issue(root, error));
            return KimiRootAudit::Failed;
        }
    };
    if !metadata.is_dir() {
        issues.push(ScanIssue {
            path: root.to_owned(),
            health: flock_sessiongraph::ScanHealth::IoError,
            message: "expected a directory".to_owned(),
        });
        return KimiRootAudit::Failed;
    }
    let Some(boundary) = SessionRoot::new(root) else {
        issues.push(ScanIssue {
            path: root.to_owned(),
            health: flock_sessiongraph::ScanHealth::IoError,
            message: "cannot resolve session root".to_owned(),
        });
        return KimiRootAudit::Failed;
    };
    let buckets = match fs::read_dir(root) {
        Ok(buckets) => buckets,
        Err(error) => {
            issues.push(kimi_scan_issue(root, error));
            return KimiRootAudit::Available;
        }
    };
    for bucket in buckets {
        let bucket = match bucket {
            Ok(bucket) => bucket,
            Err(error) => {
                issues.push(kimi_scan_issue(root, error));
                continue;
            }
        };
        if bucket.file_name().to_string_lossy().starts_with('.') {
            continue;
        }
        let bucket_path = bucket.path();
        let bucket_meta = match fs::metadata(&bucket_path) {
            Ok(metadata) => metadata,
            Err(error) => {
                issues.push(kimi_scan_issue(&bucket_path, error));
                continue;
            }
        };
        if !bucket_meta.is_dir() {
            continue;
        }
        let Some(bucket_path) = boundary.resolve_dir(&bucket_path) else {
            continue;
        };
        if is_kimi_session_dir(&bucket_path) {
            audit_kimi_session_files(&bucket_path, issues);
            continue;
        }
        let children = match fs::read_dir(&bucket_path) {
            Ok(children) => children,
            Err(error) => {
                issues.push(kimi_scan_issue(&bucket_path, error));
                continue;
            }
        };
        for child in children {
            let child = match child {
                Ok(child) => child,
                Err(error) => {
                    issues.push(kimi_scan_issue(&bucket_path, error));
                    continue;
                }
            };
            if child.file_name().to_string_lossy().starts_with('.') {
                continue;
            }
            let child_path = child.path();
            let child_meta = match fs::metadata(&child_path) {
                Ok(metadata) => metadata,
                Err(error) => {
                    issues.push(kimi_scan_issue(&child_path, error));
                    continue;
                }
            };
            if child_meta.is_dir()
                && let Some(child_path) = boundary.resolve_dir(&child_path)
                && is_kimi_session_dir(&child_path)
            {
                audit_kimi_session_files(&child_path, issues);
            }
        }
    }
    KimiRootAudit::Available
}

fn audit_kimi_session_files(session_dir: &Path, issues: &mut Vec<ScanIssue>) {
    for path in [
        session_dir.join("agents").join("main").join("wire.jsonl"),
        session_dir.join("wire.jsonl"),
        session_dir.join("context.jsonl"),
        session_dir.join("state.json"),
    ] {
        match fs::metadata(&path) {
            Ok(_) => {}
            Err(error) if error.kind() == ErrorKind::NotFound => {}
            Err(error) => issues.push(kimi_scan_issue(&path, error)),
        }
    }
}

fn kimi_scan_issue(path: &Path, error: std::io::Error) -> ScanIssue {
    ScanIssue {
        path: path.to_owned(),
        health: flock_sessiongraph::scan::classify_scan_error(&error),
        message: error.to_string(),
    }
}

/// Lists local Kimi sessions (primary + legacy fallback) with titles, workspaces, and summaries
/// for [`crate::runtime::KimiRuntimeAdapter`].
pub fn list_local_kimi_sessions(layout: &KimiLayout) -> Vec<LocalKimiSessionInfo> {
    let index = read_kimi_session_index(&layout.kimi_home);
    let discovered = scan_kimi_sessions_with_layout(layout);
    let mut out = Vec::with_capacity(discovered.len());

    for d in discovered {
        let state = read_kimi_session_state(&d.session_dir);
        let (title, workspace, updated_at_ms, summary) = match &d.payload {
            DiscoveredPayload::Preparsed(p) => (
                p.title.clone(),
                (!p.cwd.trim().is_empty()).then(|| p.cwd.clone()),
                if p.last_at > 0 { p.last_at } else { d.mtime },
                state
                    .as_ref()
                    .and_then(|s| s.last_prompt.clone())
                    .or_else(|| p.title.clone()),
            ),
            DiscoveredPayload::File(path) => {
                let parsed = parse_kimi_log_file(path).ok();
                let ws = state
                    .as_ref()
                    .and_then(|s| s.cwd.clone())
                    .or_else(|| {
                        index
                            .get(&d.id_fallback)
                            .map(|e| e.work_dir.clone())
                            .filter(|s| !s.trim().is_empty())
                    })
                    .or_else(|| {
                        parsed
                            .as_ref()
                            .map(|p| p.cwd.clone())
                            .filter(|s| !s.trim().is_empty())
                    })
                    .or_else(|| {
                        (!d.workspace_fallback.trim().is_empty())
                            .then(|| d.workspace_fallback.clone())
                    });
                let title = state
                    .as_ref()
                    .and_then(|s| s.title.clone())
                    .or_else(|| parsed.as_ref()?.title.as_deref().map(display_text))
                    .or_else(|| {
                        parsed
                            .as_ref()
                            .and_then(|p| p.first_user_text.as_deref())
                            .and_then(fallback_title_from_text)
                    })
                    .or_else(|| {
                        state
                            .as_ref()
                            .and_then(|s| s.last_prompt.as_deref())
                            .and_then(fallback_title_from_text)
                    });
                let summary = parsed
                    .as_ref()
                    .and_then(|p| p.last_assistant_text.as_deref())
                    .map(display_text)
                    .or_else(|| state.as_ref().and_then(|s| s.last_prompt.clone()));
                let explicit_ts = state
                    .as_ref()
                    .map(|s| s.updated_at.max(s.created_at))
                    .unwrap_or(0)
                    .max(parsed.as_ref().map(|p| p.last_at).unwrap_or(0));
                let ts = if explicit_ts > 0 {
                    explicit_ts
                } else {
                    d.mtime
                };
                (title, ws, ts, summary)
            }
            DiscoveredPayload::FlockRoom { .. } => continue,
        };

        out.push(LocalKimiSessionInfo {
            session_id: d.id_fallback,
            title,
            workspace_path: workspace,
            updated_at_ms,
            summary,
            log_path: d.file_path,
        });
    }

    out
}

/// Locates a Kimi session log (`wire.jsonl` / `context.jsonl` / `state.json`) for `session_id`
/// across `session_index.jsonl`, `<kimi_home>/sessions`, and legacy `<legacy_kimi_home>/sessions`.
pub fn locate_kimi_session_log(layout: &KimiLayout, session_id: &str) -> Option<PathBuf> {
    if !validate_session_id(session_id) {
        return None;
    }
    let trimmed = session_id.trim();

    // 1. Direct lookup via `<kimi_home>/session_index.jsonl`
    let index = read_kimi_session_index(&layout.kimi_home);
    if let Some(entry) = index.get(trimmed)
        && let Some(root) = SessionRoot::new(&layout.sessions_dir())
        && let Some(dir) = root.resolve_dir(&entry.session_dir)
        && let Some(log) = pick_session_log_file(&dir)
    {
        return Some(log);
    }

    // 2. Walk `<kimi_home>/sessions/<workDirKey>/<sid>`
    for sdir in collect_session_dirs(&layout.sessions_dir()) {
        if session_dir_matches_id(&sdir, trimmed)
            && let Some(log) = pick_session_log_file(&sdir)
        {
            return Some(log);
        }
    }

    // 3. Read-only fallback: walk `<legacy_kimi_home>/sessions/<hash>/<sid>`
    if layout.legacy_kimi_home != layout.kimi_home {
        for sdir in collect_session_dirs(&layout.legacy_sessions_dir()) {
            if session_dir_matches_id(&sdir, trimmed)
                && let Some(log) = pick_session_log_file(&sdir)
            {
                return Some(log);
            }
        }
    }

    None
}

/// Resolves the best log file inside a single Kimi session directory:
/// `agents/main/wire.jsonl` -> `wire.jsonl` -> `context.jsonl` -> `state.json`.
pub fn pick_session_log_file(session_dir: &Path) -> Option<PathBuf> {
    let candidates = [
        session_dir.join("agents").join("main").join("wire.jsonl"),
        session_dir.join("wire.jsonl"),
        session_dir.join("context.jsonl"),
        session_dir.join("state.json"),
    ];
    candidates
        .into_iter()
        .find(|p| is_session_file(session_dir, p))
}

fn discover_session_dir(
    session_dir: &Path,
    index: &HashMap<String, KimiIndexEntry>,
    seen_ids: &mut HashSet<String>,
) -> Option<DiscoveredSession> {
    let state = read_state_file(session_dir);
    let dir_name = session_dir
        .file_name()
        .and_then(|n| n.to_str())
        .map(str::trim)
        .unwrap_or("");
    let sid = state
        .as_ref()
        .and_then(|s| s.id.as_deref())
        .filter(|s| validate_session_id(s))
        .or_else(|| validate_session_id(dir_name).then_some(dir_name))?
        .to_string();

    if !seen_ids.insert(sid.clone()) {
        return None;
    }

    let workspace_fallback = state
        .as_ref()
        .and_then(|s| s.cwd.clone())
        .or_else(|| {
            index
                .get(&sid)
                .map(|e| e.work_dir.clone())
                .filter(|s| !s.trim().is_empty())
        })
        .unwrap_or_default();

    // Prefer JSONL transcript files (`agents/main/wire.jsonl`, `wire.jsonl`, `context.jsonl`).
    let jsonl_candidates = [
        session_dir.join("agents").join("main").join("wire.jsonl"),
        session_dir.join("wire.jsonl"),
        session_dir.join("context.jsonl"),
    ];
    if let Some(log_path) = jsonl_candidates
        .into_iter()
        .find(|p| is_session_file(session_dir, p))
    {
        let meta = fs::metadata(&log_path).ok()?;
        let state_mtime = state
            .as_ref()
            .and_then(|_| fs::metadata(session_dir.join("state.json")).ok())
            .map(|m| mtime_millis(&m))
            .unwrap_or(0);
        let mtime = mtime_millis(&meta)
            .max(state_mtime)
            .max(state.as_ref().map(|s| s.updated_at).unwrap_or(0));
        let id_fallback = if validate_session_id(&sid) {
            sid
        } else {
            kimi_fallback_id(&log_path)
        };
        return Some(DiscoveredSession {
            source: KIMI_SESSIONGRAPH_SOURCE_ID,
            source_path: log_path.to_string_lossy().into_owned(),
            session_dir: session_dir.to_path_buf(),
            file_path: log_path.clone(),
            workspace_fallback,
            id_fallback,
            mtime,
            size: meta.len() as i64,
            payload: DiscoveredPayload::File(log_path),
        });
    }

    // Fallback: `state.json` exists without `wire.jsonl` yet -> emit Preparsed metadata session.
    let st = state?;
    let state_path = session_dir.join("state.json");
    let meta = fs::metadata(&state_path).ok()?;
    let file_mtime = mtime_millis(&meta);
    let logical_ts = st.updated_at.max(st.created_at);
    let session_ts = if logical_ts > 0 {
        logical_ts
    } else {
        file_mtime
    };
    let mtime = file_mtime.max(logical_ts);
    let parsed_session = state_only_parsed_session(
        &sid,
        &workspace_fallback,
        &st,
        session_ts,
        &DEFAULT_PARSE_LIMITS,
    );
    Some(DiscoveredSession {
        source: KIMI_SESSIONGRAPH_SOURCE_ID,
        source_path: state_path.to_string_lossy().into_owned(),
        session_dir: session_dir.to_path_buf(),
        file_path: state_path,
        workspace_fallback,
        id_fallback: sid,
        mtime,
        size: meta.len() as i64,
        payload: DiscoveredPayload::Preparsed(parsed_session),
    })
}

fn state_only_parsed_session(
    sid: &str,
    workspace: &str,
    st: &KimiSessionState,
    mtime: i64,
    limits: &ParseLimits,
) -> ParsedSession {
    let mut entries = Vec::new();
    let prompt = st.last_prompt.as_deref();
    if let Some(text) = prompt {
        push_entry(
            &mut entries,
            "user",
            text,
            1,
            mtime,
            Some(1),
            limits.max_entry_chars,
        );
    }
    let title = push_title_entry(&mut entries, st.title.as_deref(), prompt, mtime, limits);
    ParsedSession {
        id: sid.to_string(),
        cwd: workspace.to_string(),
        created_at: if st.created_at > 0 {
            st.created_at
        } else {
            mtime.max(0)
        },
        last_at: mtime.max(0),
        title,
        parent_session: None,
        origin: Some(KIMI_SESSIONGRAPH_SOURCE_ID.to_owned()),
        agent_preset: None,
        turns: if st.last_prompt.is_some() { 1 } else { 0 },
        entries,
    }
}

fn apply_parse_limits(session: &mut ParsedSession, limits: &ParseLimits) {
    if let Some(title) = &mut session.title {
        *title = clip_utf16(title, limits.max_entry_chars).0;
    }
    for entry in &mut session.entries {
        let max = match entry.kind {
            "tool" | "tool_result" => limits.tool_call_chars,
            _ => limits.max_entry_chars,
        };
        let (text, clipped) = clip_utf16(&entry.text, max);
        entry.text = text;
        entry.clipped |= clipped;
    }
}

fn collect_session_dirs(sessions_root: &Path) -> Vec<PathBuf> {
    let Some(root) = SessionRoot::new(sessions_root) else {
        return Vec::new();
    };
    let entries = match fs::read_dir(sessions_root) {
        Ok(e) => e,
        Err(e) if e.kind() == ErrorKind::NotFound => return Vec::new(),
        Err(_) => return Vec::new(),
    };

    let mut out = Vec::new();
    for bucket in entries.flatten() {
        let name = bucket.file_name().to_string_lossy().into_owned();
        if name.starts_with('.') {
            continue;
        }
        let Ok(ft) = bucket.file_type() else {
            continue;
        };
        if !ft.is_dir() {
            continue;
        }
        let Some(bucket_path) = root.resolve_dir(&bucket.path()) else {
            continue;
        };
        // Handle both 2-level (`sessions/<workDirKey>/<sid>/`) and flat (`sessions/<sid>/`)
        if is_kimi_session_dir(&bucket_path) {
            out.push(bucket_path);
            continue;
        }
        let Ok(children) = fs::read_dir(&bucket_path) else {
            continue;
        };
        for child in children.flatten() {
            let cname = child.file_name().to_string_lossy().into_owned();
            if cname.starts_with('.') {
                continue;
            }
            if child.file_type().is_ok_and(|t| t.is_dir())
                && let Some(cpath) = root.resolve_dir(&child.path())
                && is_kimi_session_dir(&cpath)
            {
                out.push(cpath);
            }
        }
    }
    out.sort();
    out
}

fn is_kimi_session_dir(dir: &Path) -> bool {
    pick_session_log_file(dir).is_some()
}

fn session_dir_matches_id(session_dir: &Path, target_id: &str) -> bool {
    if session_dir
        .file_name()
        .and_then(|n| n.to_str())
        .is_some_and(|n| n == target_id)
    {
        return true;
    }
    read_kimi_session_state(session_dir)
        .and_then(|s| s.id)
        .is_some_and(|id| id == target_id)
}

fn mtime_millis(metadata: &fs::Metadata) -> i64 {
    metadata
        .modified()
        .ok()
        .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|duration| duration.as_millis() as i64)
        .unwrap_or(0)
}

/// Strictly read-only scan of `<kimi_home>/projects.json` (skipping `deleted_project_ids`).
/// Never touches `config.toml`, `tui.toml`, `credentials/`, or `server.token`.
pub fn scan_kimi_registered_workspaces(kimi_home: &Path) -> Vec<DiscoveredWorkspace> {
    let projects_path = kimi_home.join("projects.json");
    if !projects_path.is_file() {
        return Vec::new();
    }
    let fallback_mtime = fs::metadata(&projects_path)
        .map(|m| mtime_millis(&m))
        .unwrap_or(0);
    let Ok(Some(val)) = read_json(&projects_path) else {
        return Vec::new();
    };
    let deleted: HashSet<String> = val
        .get("deleted_project_ids")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default();
    let Some(projects) = val.get("projects").and_then(Value::as_object) else {
        return Vec::new();
    };

    let mut out = Vec::new();
    let mut seen = HashSet::new();
    for (proj_id, proj) in projects {
        if deleted.contains(proj_id) {
            continue;
        }
        let Some(root) = proj
            .get("root")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        else {
            continue;
        };
        let norm = workspace_key(root);
        if norm.is_empty() || !seen.insert(norm) {
            continue;
        }
        let name = proj
            .get("name")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(display_text);
        let updated_at = proj
            .get("last_opened_at")
            .or_else(|| proj.get("created_at"))
            .and_then(Value::as_str)
            .and_then(|s| chrono::DateTime::parse_from_rfc3339(s).ok())
            .map(|dt| dt.timestamp_millis())
            .unwrap_or(fallback_mtime);
        out.push(DiscoveredWorkspace {
            source: KIMI_SESSIONGRAPH_SOURCE_ID,
            workspace: root.to_owned(),
            name,
            updated_at,
        });
    }
    out.sort_by(|a, b| a.workspace.cmp(&b.workspace));
    out
}

#[cfg(test)]
mod workspace_tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn scans_kimi_projects_json_skipping_deleted() {
        let dir = TempDir::new().unwrap();
        fs::write(
            dir.path().join("projects.json"),
            serde_json::json!({
                "schema_version": 2,
                "projects": {
                    "keep": {"root": "/Users/dev/kimi-proj", "name": "kimi-proj", "last_opened_at": "2026-12-18T06:19:23.534Z"},
                    "drop": {"root": "/Users/dev/deleted", "name": "deleted"}
                },
                "deleted_project_ids": ["drop"]
            })
            .to_string(),
        )
        .unwrap();

        let found = scan_kimi_registered_workspaces(dir.path());
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].workspace, "/Users/dev/kimi-proj");
        assert_eq!(found[0].name.as_deref(), Some("kimi-proj"));
        assert!(found[0].updated_at > 0);
    }

    #[test]
    fn parse_captures_kimi_tool_result_and_reads_json_and_jsonl_raw_events() {
        let dir = TempDir::new().unwrap();
        let wire_path = dir.path().join("wire.jsonl");
        let lines = [
            r#"{"type":"metadata","session_id":"k1","cwd":"/repo","timestamp":"2026-12-26T01:00:01Z"}"#,
            r#"{"type":"turn.prompt","input":"run tests","timestamp":"2026-12-26T01:00:02Z"}"#,
            r#"{"type":"context.append_loop_event","timestamp":"2026-12-26T01:00:03Z","event":{"type":"tool.call","tool_call":{"id":"c1","name":"Shell","arguments":"cargo test"}}}"#,
            r#"{"type":"context.append_loop_event","timestamp":"2026-12-26T01:00:04Z","event":{"type":"tool.result","result":{"tool_call_id":"c1","is_error":true,"output":"exit code 101 compilation failed"}}}"#,
            r#"{"role":"tool","tool_call_id":"c1","content":"follow-up tool ok","timestamp":"2026-12-26T01:00:05Z"}"#,
        ];
        fs::write(&wire_path, format!("{}\n", lines.join("\n"))).unwrap();

        let layout = KimiLayout::from_kimi_home(dir.path());
        let scanner = KimiSessionScanner::with_layout(layout);
        let discovered = DiscoveredSession {
            source: KIMI_SESSIONGRAPH_SOURCE_ID,
            source_path: wire_path.to_string_lossy().into_owned(),
            session_dir: dir.path().to_path_buf(),
            file_path: wire_path.clone(),
            workspace_fallback: "/repo".to_owned(),
            id_fallback: "k1".to_owned(),
            mtime: 1,
            size: 1,
            payload: DiscoveredPayload::File(wire_path.clone()),
        };
        let limits = ParseLimits {
            max_entry_chars: 500,
            tool_call_chars: 28,
        };
        let parsed = scanner.parse(&discovered, &limits).unwrap();
        let trs: Vec<_> = parsed
            .entries
            .iter()
            .filter(|e| e.kind == "tool_result")
            .collect();
        assert_eq!(trs.len(), 2);
        assert_eq!(trs[0].text, "[Shell error] exit code 101 ");
        assert!(trs[0].clipped);
        assert_eq!(trs[1].text, "[Shell] follow-up tool ok");

        // JSONL raw events
        let ev2 = read_raw_event_from_source(&wire_path, 2).unwrap().unwrap();
        assert_eq!(ev2["seq"], 2);
        assert_eq!(ev2["type"], "turn.prompt");
        assert!(read_raw_event_from_source(&wire_path, 0).unwrap().is_none());
        assert!(
            read_raw_event_from_source(&wire_path, 99)
                .unwrap()
                .is_none()
        );
        assert!(
            read_raw_event_from_source(&wire_path, -1)
                .unwrap()
                .is_none()
        );

        // state.json raw events
        let state_path = dir.path().join("state.json");
        fs::write(
            &state_path,
            serde_json::json!({
                "id": "k-state",
                "title": "State only",
                "lastPrompt": "hello kimi",
                "updatedAt": "2026-12-26T02:00:00Z"
            })
            .to_string(),
        )
        .unwrap();
        let st0 = read_raw_event_from_source(&state_path, 0).unwrap().unwrap();
        assert_eq!(st0["seq"], 0);
        assert_eq!(st0["type"], "state");
        assert_eq!(st0["data"]["title"], "State only");
        assert!(st0["time"].as_i64().unwrap() > 0);
        let st1 = read_raw_event_from_source(&state_path, 1).unwrap().unwrap();
        assert_eq!(st1["seq"], 1);
        assert_eq!(st1["type"], "last_prompt");
        assert!(
            read_raw_event_from_source(&state_path, 2)
                .unwrap()
                .is_none()
        );
        assert!(
            read_raw_event_from_source(&state_path, -1)
                .unwrap()
                .is_none()
        );
    }
}
