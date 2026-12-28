//! [`QoderSessionScanner`] implementing [`flock_sessiongraph::SessionSourceScanner`].
//!
//! Strictly read-only JSONL scanner over:
//! - `<qoder_home>/projects/*/*.jsonl` (recursive up to bounded depth)
//! - `<qoder_cn_home>/projects/*/*.jsonl` when distinct from `<qoder_home>/projects`
//!
//! Supports safe `locate_session_log` (with path-traversal rejection via `validate_session_id`)
//! and delegates both FTS indexing and on-demand `WorkRecordResult` extraction to
//! [`crate::session_log`].

use crate::layout::{
    QODER_SESSIONGRAPH_DISPLAY_NAME, QODER_SESSIONGRAPH_SOURCE_ID, QoderLayout, validate_session_id,
};
use crate::session_log::{
    extract_work_record_from_qoder_log, parse_qoder_log_file, qoder_fallback_id, to_parsed_session,
};
use flock_sessiongraph::write::{ExistingIndex, normalize_source_key};
use flock_sessiongraph::{
    DiscoveredPayload, DiscoveredSession, ParseLimits, ParsedSession, ScanIssue, ScanOutcome,
    SessionGraphConfig, SessionSourceScanner, WorkRecordRequest, WorkRecordResult,
};
use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};

const MAX_PROJECT_WALK_DEPTH: u32 = 6;

/// First-class Qoder scanner for Flock SessionGraph.
#[derive(Debug, Default)]
pub struct QoderSessionScanner {
    layout: Option<QoderLayout>,
}

#[cfg(test)]
mod scan_health_tests {
    use super::*;
    use flock_sessiongraph::ScanHealth;
    use tempfile::TempDir;

    #[test]
    fn scan_issue_preserves_io_classification() {
        let issue = |error| qoder_scan_issue(Path::new("source"), error);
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
    fn missing_child_is_not_an_absent_optional_home() {
        let tmp = TempDir::new().unwrap();
        let mut layout = QoderLayout::from_roots(tmp.path(), tmp.path().join("primary"));
        layout.qoder_cn_home = tmp.path().join("alternate");
        let project = layout.projects_dir().join("repo");
        fs::create_dir_all(&project).unwrap();
        fs::create_dir_all(layout.qoder_cn_home.join("projects")).unwrap();
        let broken = project.join("lost.jsonl");
        std::os::unix::fs::symlink(tmp.path().join("missing"), &broken).unwrap();
        let outcome = scan_qoder_sessions_with_layout_health(&layout);
        assert!(!outcome.is_complete());
        assert_eq!(outcome.issues[0].path, broken);
    }

    #[test]
    fn index_scan_protects_only_previously_indexed_missing_roots() {
        use flock_sessiongraph::write::ExistingSession;

        let tmp = TempDir::new().unwrap();
        let mut layout = QoderLayout::from_roots(tmp.path(), tmp.path().join("primary"));
        layout.qoder_cn_home = tmp.path().join("alternate");
        let sibling = layout.qoder_cn_home.join("projects");
        fs::create_dir_all(layout.projects_dir()).unwrap();
        let scanner = QoderSessionScanner::with_layout(layout);
        let config = SessionGraphConfig::isolated(tmp.path().join("index.db"));
        let indexed = |source: &str, root: &Path| {
            let path = root
                .join("repo/session.jsonl")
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

        // Resolving the layout again after losing ~/.qoder can collapse both homes to CN.
        let primary = tmp.path().join(".qoder");
        fs::create_dir_all(tmp.path().join(".qoder-cn/projects")).unwrap();
        let fallback =
            QoderSessionScanner::with_layout(QoderLayout::from_roots(tmp.path(), &primary));
        let previous = indexed(fallback.source_id(), &primary.join("projects"));
        assert_eq!(
            fallback.scan_for_index(&config, Some(&previous)).health,
            ScanHealth::Partial
        );
        // Recreating the home alone does not restore its projects directory.
        fs::create_dir(&primary).unwrap();
        assert_eq!(
            fallback.scan_for_index(&config, Some(&previous)).health,
            ScanHealth::Partial
        );
        let repo = primary.join("projects/repo");
        fs::create_dir_all(&repo).unwrap();
        fs::write(repo.join("session.jsonl"), b"{}\n").unwrap();
        let restored = fallback.scan_for_index(&config, Some(&previous));
        assert_eq!(restored.health, ScanHealth::Ok);
        assert_eq!(restored.items.len(), 1);
    }

    #[test]
    fn scan_health_distinguishes_missing_empty_complete_and_partial() {
        let tmp = TempDir::new().unwrap();
        let home = tmp.path().join("qoder");
        let scanner = QoderSessionScanner::with_layout(QoderLayout::from_roots(tmp.path(), &home));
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

impl QoderSessionScanner {
    /// Creates a scanner resolving `$QODER_CONFIG_DIR` / `$QODER_HOME` / `~/.qoder` (and
    /// `~/.qoder-cn`) from environment variables.
    pub fn new() -> Self {
        Self::default()
    }

    /// Creates a scanner pinned to an explicit [`QoderLayout`].
    pub fn with_layout(layout: QoderLayout) -> Self {
        Self {
            layout: Some(layout),
        }
    }

    fn resolved_layout(&self) -> QoderLayout {
        self.layout.clone().unwrap_or_else(QoderLayout::from_env)
    }
}

impl SessionSourceScanner for QoderSessionScanner {
    fn source_id(&self) -> &'static str {
        QODER_SESSIONGRAPH_SOURCE_ID
    }

    fn display_name(&self) -> &'static str {
        QODER_SESSIONGRAPH_DISPLAY_NAME
    }

    fn root_path(&self, _config: &SessionGraphConfig) -> Option<PathBuf> {
        Some(self.resolved_layout().projects_dir())
    }

    fn scan(&self, _config: &SessionGraphConfig) -> Vec<DiscoveredSession> {
        self.scan_with_health(_config).items
    }

    fn scan_with_health(&self, _config: &SessionGraphConfig) -> ScanOutcome<DiscoveredSession> {
        scan_qoder_sessions_with_layout_health(&self.resolved_layout())
    }

    fn scan_for_index(
        &self,
        _config: &SessionGraphConfig,
        previous: Option<&ExistingIndex>,
    ) -> ScanOutcome<DiscoveredSession> {
        scan_qoder_roots(&self.resolved_layout(), previous)
    }

    fn parse(
        &self,
        discovered: &DiscoveredSession,
        limits: &ParseLimits,
    ) -> Result<ParsedSession, String> {
        let parsed = parse_qoder_log_file(&discovered.file_path)?;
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
        locate_qoder_session_log_with_layout(&self.resolved_layout(), session_id)
    }

    fn extract_work_record(
        &self,
        source_path: &Path,
        req: &WorkRecordRequest,
    ) -> flock_sessiongraph::Result<Option<WorkRecordResult>> {
        extract_work_record_from_qoder_log(source_path, req)
    }
}

/// Scans all distinct project roots in `layout` (`<qoder_home>/projects` and
/// `<qoder_cn_home>/projects` when distinct), deduplicating by canonical path.
pub fn scan_qoder_sessions_with_layout(layout: &QoderLayout) -> Vec<DiscoveredSession> {
    scan_qoder_sessions_with_layout_health(layout).items
}

/// Scans every configured Qoder projects root while preserving filesystem failures.
pub fn scan_qoder_sessions_with_layout_health(
    layout: &QoderLayout,
) -> ScanOutcome<DiscoveredSession> {
    scan_qoder_roots(layout, None)
}

fn scan_qoder_roots(
    layout: &QoderLayout,
    previous: Option<&ExistingIndex>,
) -> ScanOutcome<DiscoveredSession> {
    let mut homes = layout.all_qoder_homes();
    // Resolving the layout while ~/.qoder is absent can collapse both homes to CN.
    // Keep the previously indexed default in the scan even if it returns mid-scan.
    if layout.qoder_home == layout.qoder_cn_home {
        let default_home = layout.home_dir.join(".qoder");
        if default_home != layout.qoder_home
            && previous
                .is_some_and(|rows| indexed_projects_root(&default_home.join("projects"), rows))
        {
            homes.push(default_home);
        }
    }
    let mut seen = HashSet::new();
    let mut found = Vec::new();
    let mut issues = Vec::new();
    let mut any_root_available = false;
    let mut missing_roots = Vec::new();
    for home in homes {
        let outcome = scan_qoder_sessions_with_health(&home);
        if outcome.health == flock_sessiongraph::ScanHealth::RootMissing
            && outcome.issues.iter().all(|issue| Some(&issue.path) == outcome.root.as_ref())
        {
            missing_roots.extend(outcome.issues);
            continue;
        }
        any_root_available = true;
        issues.extend(outcome.issues);
        for item in outcome.items {
            let key = fs::canonicalize(&item.file_path).unwrap_or_else(|_| item.file_path.clone());
            if seen.insert(key) {
                found.push(item);
            }
        }
    }
    found.sort_by(|a, b| a.file_path.cmp(&b.file_path));
    if !any_root_available {
        issues.extend(missing_roots.into_iter().take(1));
    } else if let Some(rows) = previous {
        // A missing sibling is optional only if it owns no indexed sessions.
        for mut issue in missing_roots {
            if indexed_projects_root(&issue.path, rows) {
                issue.health = flock_sessiongraph::ScanHealth::Partial;
                issues.push(issue);
            }
        }
    }
    ScanOutcome::from_parts(found, issues, Some(layout.projects_dir()))
}

fn indexed_projects_root(dir: &Path, rows: &ExistingIndex) -> bool {
    let root = normalize_source_key(&dir.to_string_lossy());
    rows.values().any(|row| {
        row.source == QODER_SESSIONGRAPH_SOURCE_ID && Path::new(&row.source_key).starts_with(&root)
    })
}

/// Scans `<qoder_home>/projects/*/*.jsonl` (recursively up to bounded depth) for Qoder logs.
pub fn scan_qoder_sessions(qoder_home: &Path) -> Vec<DiscoveredSession> {
    scan_qoder_sessions_with_health(qoder_home).items
}

fn scan_qoder_sessions_with_health(qoder_home: &Path) -> ScanOutcome<DiscoveredSession> {
    let projects_root = qoder_home.join("projects");
    let projects = match fs::read_dir(&projects_root) {
        Ok(entries) => entries,
        Err(error) => {
            return ScanOutcome::from_parts(
                Vec::new(),
                vec![qoder_scan_issue(&projects_root, error)],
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
                issues.push(qoder_scan_issue(&projects_root, error));
                continue;
            }
        };
        let project_path = project.path();
        let file_type = match project.file_type() {
            Ok(file_type) => file_type,
            Err(error) => {
                issues.push(qoder_scan_issue(&project_path, error));
                continue;
            }
        };
        if file_type.is_dir() {
            let project_name = project.file_name().to_string_lossy().into_owned();
            if !project_name.starts_with('.') {
                collect_qoder_jsonl_files_with_health(
                    &project_path,
                    &project_name,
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

fn qoder_scan_issue(path: &Path, error: std::io::Error) -> ScanIssue {
    ScanIssue {
        path: path.to_owned(),
        health: flock_sessiongraph::scan::classify_scan_error(&error),
        message: error.to_string(),
    }
}

fn collect_qoder_jsonl_files_with_health(
    dir: &Path,
    workspace_fallback: &str,
    depth: u32,
    out: &mut Vec<DiscoveredSession>,
    issues: &mut Vec<ScanIssue>,
) {
    let entries = match fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(error) => {
            issues.push(qoder_scan_issue(dir, error));
            return;
        }
    };
    for entry in entries {
        let entry = match entry {
            Ok(entry) => entry,
            Err(error) => {
                issues.push(qoder_scan_issue(dir, error));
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
                issues.push(qoder_scan_issue(&path, error));
                continue;
            }
        };
        if file_type.is_dir() {
            if depth > 0 {
                collect_qoder_jsonl_files_with_health(
                    &path,
                    workspace_fallback,
                    depth - 1,
                    out,
                    issues,
                );
            }
            continue;
        }
        if file_type.is_symlink() {
            if let Err(error) = fs::metadata(&path) {
                issues.push(qoder_scan_issue(&path, error));
            }
            continue;
        }
        if !file_type.is_file() {
            continue;
        }
        if path.extension().and_then(|e| e.to_str()) != Some("jsonl") {
            continue;
        }
        let metadata = match fs::metadata(&path) {
            Ok(metadata) => metadata,
            Err(error) => {
                issues.push(qoder_scan_issue(&path, error));
                continue;
            }
        };
        let mtime = match metadata.modified() {
            Ok(time) => time
                .duration_since(std::time::UNIX_EPOCH)
                .map(|duration| duration.as_millis() as i64)
                .unwrap_or(0),
            Err(error) => {
                issues.push(qoder_scan_issue(&path, error));
                0
            }
        };
        let id_fallback = qoder_fallback_id(&path);
        out.push(DiscoveredSession {
            source: QODER_SESSIONGRAPH_SOURCE_ID,
            source_path: path.to_string_lossy().into_owned(),
            session_dir: dir.to_path_buf(),
            file_path: path.clone(),
            workspace_fallback: workspace_fallback.to_owned(),
            id_fallback,
            mtime,
            size: metadata.len() as i64,
            payload: DiscoveredPayload::File(path),
        });
    }
}

/// Locates a Qoder `.jsonl` transcript for `session_id` across all roots in `layout`.
pub fn locate_qoder_session_log_with_layout(
    layout: &QoderLayout,
    session_id: &str,
) -> Option<PathBuf> {
    if !validate_session_id(session_id) {
        return None;
    }
    for home in layout.all_qoder_homes() {
        if let Some(found) = locate_qoder_session_log(&home, session_id) {
            return Some(found);
        }
    }
    None
}

/// Locates a Qoder `.jsonl` transcript for `session_id` under `<qoder_home>/projects/`.
pub fn locate_qoder_session_log(qoder_home: &Path, session_id: &str) -> Option<PathBuf> {
    if !validate_session_id(session_id) {
        return None;
    }
    let trimmed = session_id.trim();
    let projects_root = qoder_home.join("projects");
    walk_qoder_for_session(&projects_root, MAX_PROJECT_WALK_DEPTH, trimmed)
}

fn walk_qoder_for_session(dir: &Path, depth: u32, session_id: &str) -> Option<PathBuf> {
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
                && let Some(found) = walk_qoder_for_session(&path, depth - 1, session_id)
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
        if qoder_fallback_id(&path) == session_id {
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
    fn parse_captures_qoder_tool_result_both_shapes_and_caps() {
        let tmp = TempDir::new().unwrap();
        let log_path = tmp.path().join("q-tr.jsonl");
        let lines = [
            r#"{"type":"user","cwd":"/repo","session_id":"q-tr","timestamp":"2026-12-26T01:00:01Z","message":{"content":"run"}}"#,
            r#"{"type":"tool_use","id":"c1","name":"Bash","input":{"cmd":"cargo test"},"timestamp":"2026-12-26T01:00:02Z"}"#,
            r#"{"type":"user","timestamp":"2026-12-26T01:00:03Z","message":{"content":[{"type":"tool_result","tool_use_id":"c1","is_error":true,"content":"failed with exit code 101"}]}}"#,
            r#"{"type":"tool_result","tool_use_id":"c1","content":"second output line","timestamp":"2026-12-26T01:00:04Z"}"#,
        ];
        fs::write(&log_path, format!("{}\n", lines.join("\n"))).unwrap();

        let scanner = QoderSessionScanner::new();
        let discovered = DiscoveredSession {
            source: QODER_SESSIONGRAPH_SOURCE_ID,
            source_path: log_path.to_string_lossy().into_owned(),
            session_dir: tmp.path().to_path_buf(),
            file_path: log_path,
            workspace_fallback: "/repo".to_owned(),
            id_fallback: "q-tr".to_owned(),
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
        assert_eq!(trs.len(), 2);
        assert_eq!(trs[0].text, "[Bash error] failed with e");
        assert!(trs[0].clipped);
        assert_eq!(trs[1].text, "[Bash] second output line");
        assert!(!trs[1].clipped);
    }
}
