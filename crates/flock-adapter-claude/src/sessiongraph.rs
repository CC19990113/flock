//! [`ClaudeSessionScanner`] implementing [`flock_sessiongraph::SessionSourceScanner`].
//!
//! Discovers Claude Code JSONL transcripts (`*.jsonl`) recursively under:
//! - `<claude_home>/projects/**/*.jsonl`
//! - Running WSL distributions' `<wsl_home>/.claude/projects/**/*.jsonl` on Windows (when
//!   `should_probe_wsl` holds)
//!
//! Supports safe `locate_session_log` (with path-traversal rejection) and delegates both FTS
//! indexing and on-demand `WorkRecordResult` extraction to [`crate::session_log`].

use crate::jsonl::LineBuffer;
use crate::layout::{
    CLAUDE_PEER_ID, ClaudeLayout, running_wsl_claude_homes, should_probe_wsl, validate_session_id,
};
use crate::message::is_noise_event;
use crate::session_log::{
    claude_fallback_id, extract_work_record_from_claude_log, parse_claude_log_file, subagent_path,
    time_field, to_parsed_session,
};
use crate::tool_result::tool_result_text;
use crate::workspace::{normalize_workspace, workspace_key};
use flock_sessiongraph::write::{ExistingIndex, normalize_source_key};
use flock_sessiongraph::{
    DiscoveredPayload, DiscoveredSession, DiscoveredWorkspace, ParseLimits, ParsedSession,
    ScanIssue, ScanOutcome, SessionGraphConfig, SessionSourceScanner, WorkRecordRequest,
    WorkRecordResult,
};
use serde_json::Value;
use std::collections::HashSet;
use std::fs;
use std::io::BufReader;
use std::path::{Path, PathBuf};

const MAX_PROJECT_WALK_DEPTH: u32 = 6;

/// First-class Claude Code scanner for Flock SessionGraph.
#[derive(Debug, Default)]
pub struct ClaudeSessionScanner {
    /// Optional explicit layout (used in hermetic tests or custom `$CLAUDE_CONFIG_DIR`).
    layout: Option<ClaudeLayout>,
}

#[cfg(test)]
mod scan_health_tests {
    use super::*;
    use flock_sessiongraph::ScanHealth;
    use tempfile::TempDir;

    #[test]
    fn scan_issue_preserves_io_classification() {
        let issue = |error| claude_scan_issue(Path::new("source"), error);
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

    fn indexed(source: &str, path: &Path) -> ExistingIndex {
        use flock_sessiongraph::write::ExistingSession;

        let source_path = path.to_string_lossy().into_owned();
        let key = normalize_source_key(&source_path);
        let row = ExistingSession {
            id: "session".into(),
            source: source.into(),
            workspace: String::new(),
            source_key: key.clone(),
            source_path,
            mtime: 0,
            size: 0,
        };
        ExistingIndex::from([(key, row)])
    }

    #[test]
    fn index_scan_protects_unavailable_wsl_homes() {
        let tmp = TempDir::new().unwrap();
        let home = tmp.path().join("claude");
        fs::create_dir_all(home.join("projects")).unwrap();
        let scanner = ClaudeSessionScanner::with_layout(ClaudeLayout::from_claude_home(&home));
        let config = SessionGraphConfig::isolated(tmp.path().join("index.db"));
        let scan = |source: &str, path: &Path| {
            scanner.scan_for_index(&config, Some(&indexed(source, path)))
        };
        for host in ["WSL.localhost", "wsl$"] {
            let log = PathBuf::from(format!(
                "//{host}/Ubuntu/home/dev/.claude/projects/repo/session.jsonl"
            ));
            assert_eq!(scan(scanner.source_id(), &log).health, ScanHealth::Partial);
            assert!(scan("other", &log).is_complete());
        }
        let local = home.join("projects/repo/session.jsonl");
        assert_eq!(scan(scanner.source_id(), &local).health, ScanHealth::Empty);
    }

    #[test]
    fn another_running_distro_does_not_cover_a_stopped_one() {
        let running = PathBuf::from("//wsl.localhost/Ubuntu/home/dev/.claude");
        let stopped = PathBuf::from("//wsl.localhost/Debian/home/dev/.claude");
        let log = Path::new(r"\\wsl$\Debian\home\dev\.claude\projects\repo\session.jsonl");
        let mut previous = indexed(CLAUDE_PEER_ID, &running.join("projects/repo/other.jsonl"));
        previous.extend(indexed(CLAUDE_PEER_ID, log));
        assert_eq!(
            missing_wsl_session(std::slice::from_ref(&running), &previous).as_deref(),
            Some(log)
        );
        assert!(missing_wsl_session(&[running, stopped], &previous).is_none());
    }

    #[test]
    fn scan_health_distinguishes_missing_empty_complete_and_partial() {
        let tmp = TempDir::new().unwrap();
        let home = tmp.path().join("claude");
        let scanner = ClaudeSessionScanner::with_layout(ClaudeLayout::from_claude_home(&home));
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

impl ClaudeSessionScanner {
    /// Creates a scanner resolving `$CLAUDE_CONFIG_DIR` / `~/.claude` from environment variables.
    pub fn new() -> Self {
        Self::default()
    }

    /// Creates a scanner pinned to an explicit [`ClaudeLayout`].
    pub fn with_layout(layout: ClaudeLayout) -> Self {
        Self {
            layout: Some(layout),
        }
    }

    fn resolve_claude_roots(&self) -> Vec<PathBuf> {
        let primary = self
            .layout
            .as_ref()
            .map(|l| l.claude_home.clone())
            .unwrap_or_else(|| ClaudeLayout::from_env().claude_home);
        let mut roots = vec![primary.clone()];
        if should_probe_wsl(&primary) {
            for wsl_claude in running_wsl_claude_homes() {
                if !roots.contains(&wsl_claude) {
                    roots.push(wsl_claude);
                }
            }
        }
        roots
    }
}

impl SessionSourceScanner for ClaudeSessionScanner {
    fn source_id(&self) -> &'static str {
        CLAUDE_PEER_ID
    }

    fn display_name(&self) -> &'static str {
        "Claude"
    }

    fn root_path(&self, _config: &SessionGraphConfig) -> Option<PathBuf> {
        let claude_home = self
            .layout
            .as_ref()
            .map(|l| l.claude_home.clone())
            .unwrap_or_else(|| ClaudeLayout::from_env().claude_home);
        Some(claude_home.join("projects"))
    }

    fn scan(&self, _config: &SessionGraphConfig) -> Vec<DiscoveredSession> {
        self.scan_with_health(_config).items
    }

    fn scan_with_health(&self, config: &SessionGraphConfig) -> ScanOutcome<DiscoveredSession> {
        self.scan_for_index(config, None)
    }

    fn scan_for_index(
        &self,
        _config: &SessionGraphConfig,
        previous: Option<&ExistingIndex>,
    ) -> ScanOutcome<DiscoveredSession> {
        let roots = self.resolve_claude_roots();
        let mut seen = HashSet::new();
        let mut found = Vec::new();
        let mut issues = Vec::new();

        for claude_home in &roots {
            let outcome = scan_claude_sessions_with_health(claude_home);
            issues.extend(outcome.issues);
            for item in outcome.items {
                if seen.insert(item.source_path.clone()) {
                    found.push(item);
                }
            }
        }

        if let Some(rows) = previous
            && let Some(path) = missing_wsl_session(&roots, rows)
        {
            issues.push(ScanIssue {
                path,
                health: flock_sessiongraph::ScanHealth::Partial,
                message: "previously indexed WSL home was not discovered".into(),
            });
        }
        found.sort_by(|a, b| a.file_path.cmp(&b.file_path));
        ScanOutcome::from_parts(
            found,
            issues,
            roots.first().map(|home| home.join("projects")),
        )
    }

    fn scan_workspaces(&self, _config: &SessionGraphConfig) -> Vec<DiscoveredWorkspace> {
        let mut out = Vec::new();
        let mut seen = HashSet::new();
        for claude_home in &self.resolve_claude_roots() {
            let ide_dir = claude_home.join("ide");
            let Ok(entries) = fs::read_dir(&ide_dir) else {
                continue;
            };
            for entry in entries.flatten() {
                let path = entry.path();
                if path.extension().and_then(|e| e.to_str()) != Some("lock") {
                    continue;
                }
                let updated_at = fs::metadata(&path)
                    .ok()
                    .and_then(|m| m.modified().ok())
                    .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                    .map(|d| d.as_millis() as i64)
                    .unwrap_or(0);
                let Ok(raw) = fs::read_to_string(&path) else {
                    continue;
                };
                let Ok(val) = serde_json::from_str::<Value>(&raw) else {
                    continue;
                };
                let Some(folders) = val.get("workspaceFolders").and_then(Value::as_array) else {
                    continue;
                };
                for folder in folders.iter().filter_map(Value::as_str) {
                    let Some(key) = workspace_key(folder) else {
                        continue;
                    };
                    if seen.insert(key)
                        && let Some(workspace) = normalize_workspace(folder)
                    {
                        out.push(DiscoveredWorkspace {
                            source: CLAUDE_PEER_ID,
                            name: Path::new(&workspace)
                                .file_name()
                                .map(|n| n.to_string_lossy().into_owned()),
                            workspace,
                            updated_at,
                        });
                    }
                }
            }
        }
        out.sort_by(|a, b| a.workspace.cmp(&b.workspace));
        out
    }

    fn parse(
        &self,
        discovered: &DiscoveredSession,
        limits: &ParseLimits,
    ) -> Result<ParsedSession, String> {
        let parsed = parse_claude_log_file(&discovered.file_path)?;
        Ok(to_parsed_session(
            &parsed,
            &discovered.id_fallback,
            &discovered.workspace_fallback,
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
        for root in self.resolve_claude_roots() {
            if let Some(p) = locate_claude_session_log(&root, session_id) {
                return Some(p);
            }
        }
        None
    }

    fn extract_work_record(
        &self,
        source_path: &Path,
        req: &WorkRecordRequest,
    ) -> flock_sessiongraph::Result<Option<WorkRecordResult>> {
        extract_work_record_from_claude_log(source_path, req)
    }

    fn read_raw_event(
        &self,
        source_path: &Path,
        seq: i64,
    ) -> flock_sessiongraph::Result<Option<Value>> {
        if seq < 1 {
            return Ok(None);
        }
        let io_error = |e| {
            flock_sessiongraph::SessionGraphError::Io(format!(
                "read {}: {e}",
                source_path.display()
            ))
        };
        let mut reader = BufReader::new(fs::File::open(source_path).map_err(io_error)?);
        let mut lines = LineBuffer::default();
        for current in 1..=seq {
            let Some(line) = lines.read(&mut reader).map_err(io_error)? else {
                return Ok(None);
            };
            if current == seq {
                // None delegates to a lossy whole-file reader. Explicit null
                // claims a physical line that was discarded by this scanner.
                let event = serde_json::from_str::<Value>(line.trim())
                    .ok()
                    .filter(|v| v.is_object() && !is_noise_event(v))
                    .map(|record| event_json(seq, record))
                    .unwrap_or(Value::Null);
                return Ok(Some(event));
            }
        }
        Ok(None)
    }
}

fn event_json(seq: i64, mut record: Value) -> Value {
    let mut event = serde_json::json!({
        "seq": seq,
        "time": time_field(&record).unwrap_or_default(),
        "type": record.get("type").and_then(Value::as_str).unwrap_or("event"),
    });
    if let Some(blocks) = record
        .pointer_mut("/message/content")
        .and_then(Value::as_array_mut)
    {
        for block in blocks {
            if block.get("type").and_then(Value::as_str) == Some("tool_result") {
                summarize_result_fields(block);
            }
        }
    }
    if record.get("type").and_then(Value::as_str) == Some("tool_result") {
        summarize_result_fields(&mut record);
    }
    if let Some(extra) = record.get_mut("toolUseResult").filter(|v| !v.is_null()) {
        *extra = Value::String(tool_result_text(Some(extra)));
        if let Some(text) = record
            .pointer_mut("/message/content")
            .filter(|v| v.is_string())
        {
            *text = Value::String(tool_result_text(Some(text)));
        }
    }
    event["record"] = record;
    event
}

fn summarize_result_fields(block: &mut Value) {
    for key in ["content", "output"] {
        if let Some(value) = block.get_mut(key) {
            *value = Value::String(tool_result_text(Some(value)));
        }
    }
}

/// Scans `<claude_home>/projects/**/*.jsonl` for Claude Code transcript logs.
pub fn scan_claude_sessions(claude_home: &Path) -> Vec<DiscoveredSession> {
    scan_claude_sessions_with_health(claude_home).items
}

/// Scans Claude transcripts while retaining directory and metadata failures.
pub fn scan_claude_sessions_with_health(claude_home: &Path) -> ScanOutcome<DiscoveredSession> {
    let projects_root = claude_home.join("projects");
    let projects = match fs::read_dir(&projects_root) {
        Ok(entries) => entries,
        Err(error) => {
            return ScanOutcome::from_parts(
                Vec::new(),
                vec![claude_scan_issue(&projects_root, error)],
                Some(projects_root),
            );
        }
    };

    let mut found = Vec::new();
    let mut issues = Vec::new();
    for project in projects {
        let project = match project {
            Ok(project) => project,
            Err(error) => {
                issues.push(claude_scan_issue(&projects_root, error));
                continue;
            }
        };
        let project_path = project.path();
        let file_type = match project.file_type() {
            Ok(file_type) => file_type,
            Err(error) => {
                issues.push(claude_scan_issue(&project_path, error));
                continue;
            }
        };
        if file_type.is_dir() {
            let project_name = project.file_name().to_string_lossy().into_owned();
            if !project_name.starts_with('.') {
                collect_claude_jsonl_files_with_health(
                    &project_path,
                    MAX_PROJECT_WALK_DEPTH,
                    &mut found,
                    &mut issues,
                );
            }
        }
    }

    found.sort_by(|a, b| a.file_path.cmp(&b.file_path));
    ScanOutcome::from_parts(found, issues, Some(projects_root))
}

// Compare the snapshot with this scan's probe without accessing a stopped distro.
fn missing_wsl_session(roots: &[PathBuf], rows: &ExistingIndex) -> Option<PathBuf> {
    fn wsl_path(key: &str) -> Option<&Path> {
        key.strip_prefix("//wsl.localhost/")
            .or_else(|| key.strip_prefix("//wsl$/"))
            .map(Path::new)
    }

    let scanned: Vec<_> = roots
        .iter()
        .filter_map(|root| {
            wsl_path(&normalize_source_key(&root.to_string_lossy())).map(Path::to_owned)
        })
        .collect();
    rows.values().find_map(|row| {
        if row.source != CLAUDE_PEER_ID {
            return None;
        }
        let path = wsl_path(&row.source_key)?;
        (!scanned.iter().any(|root| path.starts_with(root)))
            .then(|| PathBuf::from(&row.source_path))
    })
}

fn claude_scan_issue(path: &Path, error: std::io::Error) -> ScanIssue {
    ScanIssue {
        path: path.to_owned(),
        health: flock_sessiongraph::scan::classify_scan_error(&error),
        message: error.to_string(),
    }
}

fn collect_claude_jsonl_files_with_health(
    dir: &Path,
    depth: u32,
    out: &mut Vec<DiscoveredSession>,
    issues: &mut Vec<ScanIssue>,
) {
    let entries = match fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(error) => {
            issues.push(claude_scan_issue(dir, error));
            return;
        }
    };
    for entry in entries {
        let entry = match entry {
            Ok(entry) => entry,
            Err(error) => {
                issues.push(claude_scan_issue(dir, error));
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
                issues.push(claude_scan_issue(&path, error));
                continue;
            }
        };
        if file_type.is_dir() {
            if depth > 0 {
                collect_claude_jsonl_files_with_health(&path, depth - 1, out, issues);
            }
            continue;
        }
        if file_type.is_symlink() {
            if let Err(error) = fs::metadata(&path) {
                issues.push(claude_scan_issue(&path, error));
            }
            continue;
        }
        if !file_type.is_file() || !is_transcript(&path) {
            continue;
        }
        let metadata = match fs::metadata(&path) {
            Ok(metadata) => metadata,
            Err(error) => {
                issues.push(claude_scan_issue(&path, error));
                continue;
            }
        };
        let mtime = match metadata.modified() {
            Ok(time) => time
                .duration_since(std::time::UNIX_EPOCH)
                .map(|duration| duration.as_millis() as i64)
                .unwrap_or(0),
            Err(error) => {
                issues.push(claude_scan_issue(&path, error));
                0
            }
        };
        out.push(DiscoveredSession {
            source: CLAUDE_PEER_ID,
            source_path: path.to_string_lossy().into_owned(),
            session_dir: dir.to_path_buf(),
            file_path: path.clone(),
            workspace_fallback: String::new(),
            id_fallback: claude_fallback_id(&path),
            mtime,
            size: metadata.len() as i64,
            payload: DiscoveredPayload::File(path),
        });
    }
}

fn is_transcript(path: &Path) -> bool {
    path.extension().is_some_and(|ext| ext == "jsonl")
        && (path
            .parent()
            .and_then(Path::file_name)
            .is_none_or(|d| d != "subagents")
            || subagent_path(path).is_some())
}

/// Locate a transcript using the same identity and walk depth as discovery.
pub fn locate_claude_session_log(claude_home: &Path, session_id: &str) -> Option<PathBuf> {
    if !validate_session_id(session_id) {
        return None;
    }
    let trimmed = session_id.trim();
    let projects_root = claude_home.join("projects");
    walk_claude_for_session(&projects_root, MAX_PROJECT_WALK_DEPTH + 1, trimmed)
}

fn walk_claude_for_session(dir: &Path, depth: u32, session_id: &str) -> Option<PathBuf> {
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
                && let Some(found) = walk_claude_for_session(&path, depth - 1, session_id)
            {
                return Some(found);
            }
            continue;
        }
        if !file_type.is_file() {
            continue;
        }
        if !is_transcript(&path) {
            continue;
        }
        if claude_fallback_id(&path) == session_id {
            return Some(path);
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn parse_captures_claude_tool_result_with_resolved_name_and_cap() {
        let tmp = TempDir::new().unwrap();
        let log_path = tmp.path().join("cl-tr-1.jsonl");
        let lines = [
            r#"{"type":"user","cwd":"/repo","sessionId":"cl-tr-1","timestamp":"2026-12-26T01:00:01Z","message":{"role":"user","content":"check tests"}}"#,
            r#"{"type":"assistant","cwd":"/repo","sessionId":"cl-tr-1","timestamp":"2026-12-26T01:00:02Z","message":{"role":"assistant","content":[{"type":"text","text":"running"},{"type":"tool_use","id":"tu1","name":"Bash","input":{"command":"cargo test"}}]}}"#,
            r#"{"type":"user","cwd":"/repo","sessionId":"cl-tr-1","timestamp":"2026-12-26T01:00:03Z","message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"tu1","is_error":true,"content":"error[E0308]: mismatched types here"}]}}"#,
        ];
        fs::write(&log_path, format!("{}\n", lines.join("\n"))).unwrap();

        let scanner = ClaudeSessionScanner::new();
        let discovered = DiscoveredSession {
            source: CLAUDE_PEER_ID,
            source_path: log_path.to_string_lossy().into_owned(),
            session_dir: tmp.path().to_path_buf(),
            file_path: log_path,
            workspace_fallback: "/repo".to_owned(),
            id_fallback: "cl-tr-1".to_owned(),
            mtime: 1,
            size: 1,
            payload: DiscoveredPayload::File(PathBuf::new()),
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
        assert_eq!(trs[0].turn, Some(1));
        assert_eq!(trs[0].text, "[Bash error] error[E0308]:");
        assert!(trs[0].clipped);
        assert!(parsed.entries.iter().any(|e| e.kind == "tool"));
        assert!(parsed.entries.iter().any(|e| e.kind == "assistant"));
    }
}
