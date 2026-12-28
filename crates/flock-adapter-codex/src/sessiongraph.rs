//! [`CodexSessionScanner`] implementing [`flock_sessiongraph::SessionSourceScanner`].
//!
//! Discovers Codex rollout logs (`rollout-*.jsonl` and `rollout-*.jsonl.zst`) from:
//! - `<codex_home>/archived_sessions/` (depth 0)
//! - `<codex_home>/sessions/<yyyy>/<mm>/<dd>/` (depth 3)
//! - Running WSL distributions' `<wsl_home>/.codex/` on Windows (when `should_probe_wsl` holds)
//!
//! Enriches titles from `<codex_home>/session_index.jsonl`, supports safe `locate_session_log`,
//! and delegates both indexing and on-demand `WorkRecordResult` extraction to [`crate::session_log`].

use crate::layout::{
    CHATGPT_PEER_ID, CodexLayout, is_absolute_workspace, normalize_workspace_key,
    running_wsl_codex_homes, should_probe_wsl, validate_session_id,
};
use crate::session_log::{
    codex_fallback_id, extract_work_record_from_codex_log, is_codex_rollout, parse_codex_log_file,
    read_codex_titles, read_identity, rollout_stem, to_parsed_session,
};
use flock_sessiongraph::write::{ExistingIndex, normalize_source_key};
use flock_sessiongraph::{
    DiscoveredPayload, DiscoveredSession, DiscoveredWorkspace, ParseLimits, ParsedSession,
    ScanHealth, ScanIssue, ScanOutcome, SessionGraphConfig, SessionSourceScanner,
    WorkRecordRequest, WorkRecordResult,
};
#[cfg(test)]
use rusqlite::Connection;
use serde_json::Value;
use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::RwLock;

#[path = "../../flock-adapter-codebuddy/src/sqlite_snapshot.rs"]
mod sqlite_snapshot;

/// First-class OpenAI Codex scanner for Flock SessionGraph.
#[derive(Debug, Default)]
pub struct CodexSessionScanner {
    /// Optional explicit layout (used in hermetic tests or custom `$CODEX_HOME`).
    layout: Option<CodexLayout>,
    /// Cached `session_index.jsonl` title entries populated during `scan()` so parallel `parse()`
    /// calls do not re-read `session_index.jsonl` for every rollout file.
    titles_cache: RwLock<HashMap<String, String>>,
}

#[cfg(test)]
mod scan_health_tests {
    use super::*;
    use flock_sessiongraph::ScanHealth;
    use tempfile::TempDir;

    #[test]
    fn scan_issue_preserves_io_classification() {
        let issue = |error| codex_scan_issue(Path::new("source"), error);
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
        let home = tmp.path().join("codex");
        fs::create_dir_all(home.join("sessions")).unwrap();
        let scanner = CodexSessionScanner::with_layout(CodexLayout::from_codex_home(&home));
        let config = SessionGraphConfig::isolated(tmp.path().join("index.db"));
        let scan = |source: &str, path: &Path| {
            scanner.scan_for_index(&config, Some(&indexed(source, path)))
        };
        for host in ["WSL.localhost", "wsl$"] {
            let log = PathBuf::from(format!(
                "//{host}/Ubuntu/home/dev/.codex/sessions/2026/12/28/rollout-session.jsonl"
            ));
            assert_eq!(scan(scanner.source_id(), &log).health, ScanHealth::Partial);
            assert!(scan("other", &log).is_complete());
        }
        let local = home.join("sessions/2026/12/28/rollout-session.jsonl");
        assert_eq!(scan(scanner.source_id(), &local).health, ScanHealth::Empty);
    }

    #[test]
    fn wsl_aliases_cover_the_same_home_and_rollout_directory() {
        let home = PathBuf::from("//wsl.localhost/Ubuntu/home/dev/.codex");
        let log = Path::new(r"\\wsl$\Ubuntu\home\dev\.codex\sessions\rollout-session.jsonl");
        let previous = indexed(CHATGPT_PEER_ID, log);
        let other = PathBuf::from("//wsl.localhost/Debian/home/dev/.codex");
        assert_eq!(
            missing_wsl_session(&[other], &previous).as_deref(),
            Some(log)
        );
        assert!(missing_wsl_session(std::slice::from_ref(&home), &previous).is_none());
        assert!(indexed_rollout_root(&home.join("sessions"), &previous));
        assert!(!indexed_rollout_root(
            &home.join("archived_sessions"),
            &previous
        ));
    }

    #[test]
    fn index_scan_protects_missing_rollout_roots_until_restored() {
        let tmp = TempDir::new().unwrap();
        let home = tmp.path();
        let scanner = CodexSessionScanner::with_layout(CodexLayout::from_codex_home(home));
        let config = SessionGraphConfig::isolated(home.join("index.db"));
        for name in ["sessions", "archived_sessions"] {
            let root = home.join(name);
            let previous = indexed(scanner.source_id(), &root.join("rollout-session.jsonl"));
            let scan = || scanner.scan_for_index(&config, Some(&previous));
            assert_eq!(scan().health, ScanHealth::Partial);
            fs::create_dir_all(&root).unwrap();
            assert_eq!(scan().health, ScanHealth::Empty);
        }
    }

    #[test]
    fn scan_health_distinguishes_missing_empty_complete_and_partial() {
        let tmp = TempDir::new().unwrap();
        let codex_home = tmp.path().join("codex");
        let scanner = CodexSessionScanner::with_layout(CodexLayout::from_codex_home(&codex_home));
        let config = SessionGraphConfig::isolated(tmp.path().join("index.db"));
        assert_eq!(
            scanner.scan_with_health(&config).health,
            ScanHealth::RootMissing
        );

        fs::create_dir_all(&codex_home).unwrap();
        assert_eq!(scanner.scan_with_health(&config).health, ScanHealth::Empty);
        let log = codex_home
            .join("sessions/2025/01/01/rollout-00000000-0000-4000-8000-000000000001.jsonl");
        fs::create_dir_all(log.parent().unwrap()).unwrap();
        fs::write(&log, b"{}\n").unwrap();
        let complete = scanner.scan_with_health(&config);
        assert_eq!(complete.health, ScanHealth::Ok);
        assert_eq!(complete.items.len(), 1);

        #[cfg(unix)]
        {
            use std::os::unix::fs::symlink;
            let broken = log.parent().unwrap().join("rollout-broken.jsonl");
            symlink(tmp.path().join("missing-target"), &broken).unwrap();
            let partial = scanner.scan_with_health(&config);
            assert_eq!(partial.health, ScanHealth::Partial);
            assert_eq!(partial.items.len(), 1);
            assert!(partial.issues.iter().any(|issue| issue.path == broken));
        }
    }
}

impl CodexSessionScanner {
    /// Creates a scanner resolving `$CODEX_HOME` from environment variables.
    pub fn new() -> Self {
        Self::default()
    }

    /// Creates a scanner pinned to an explicit [`CodexLayout`].
    pub fn with_layout(layout: CodexLayout) -> Self {
        Self {
            layout: Some(layout),
            titles_cache: RwLock::new(HashMap::new()),
        }
    }

    fn resolve_codex_roots(&self) -> Vec<PathBuf> {
        let primary = self
            .layout
            .as_ref()
            .map(|l| l.codex_home.clone())
            .unwrap_or_else(|| CodexLayout::from_env().codex_home);
        let mut roots = vec![primary.clone()];
        if should_probe_wsl(&primary) {
            for wsl_codex in running_wsl_codex_homes() {
                if !roots.contains(&wsl_codex) {
                    roots.push(wsl_codex);
                }
            }
        }
        roots
    }

    fn lookup_titles(&self, file_path: &Path) -> HashMap<String, String> {
        if let Ok(cache) = self.titles_cache.read()
            && !cache.is_empty()
        {
            return cache.clone();
        }
        // Fallback when `parse()` is invoked directly without a prior `scan()`.
        for ancestor in file_path.ancestors().skip(1).take(5) {
            if ancestor.join("session_index.jsonl").is_file() {
                return read_codex_titles(ancestor);
            }
        }
        HashMap::new()
    }
}

impl SessionSourceScanner for CodexSessionScanner {
    fn source_id(&self) -> &'static str {
        CHATGPT_PEER_ID
    }

    fn display_name(&self) -> &'static str {
        "ChatGPT"
    }

    fn root_path(&self, _config: &SessionGraphConfig) -> Option<PathBuf> {
        Some(
            self.layout
                .as_ref()
                .map(|l| l.codex_home.clone())
                .unwrap_or_else(|| CodexLayout::from_env().codex_home),
        )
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
        let roots = self.resolve_codex_roots();
        let mut all_titles = HashMap::new();
        let mut found = Vec::new();
        let mut issues = Vec::new();

        for root in &roots {
            all_titles.extend(read_codex_titles(root));
            let outcome = scan_codex_root(root, previous);
            found.extend(outcome.items);
            issues.extend(outcome.issues);
        }

        if let Ok(mut cache) = self.titles_cache.write() {
            *cache = all_titles;
        }

        if let Some(rows) = previous
            && let Some(path) = missing_wsl_session(&roots, rows)
        {
            issues.push(ScanIssue {
                path,
                health: ScanHealth::Partial,
                message: "previously indexed WSL home was not discovered".into(),
            });
        }
        found.sort_by(|a, b| a.file_path.cmp(&b.file_path));
        ScanOutcome::from_parts(found, issues, roots.first().cloned())
    }

    fn scan_workspaces(&self, _config: &SessionGraphConfig) -> Vec<DiscoveredWorkspace> {
        let mut out = Vec::new();
        let mut seen: HashSet<String> = HashSet::new();
        for root in &self.resolve_codex_roots() {
            for ws in scan_codex_registered_workspaces(root) {
                let norm = normalize_workspace_key(&ws.workspace);
                if seen.insert(norm) {
                    out.push(ws);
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
        let parsed = parse_codex_log_file(&discovered.file_path)?;
        let titles = self.lookup_titles(&discovered.file_path);
        Ok(to_parsed_session(
            &parsed,
            &discovered.id_fallback,
            &discovered.workspace_fallback,
            discovered.mtime,
            &titles,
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
        for root in self.resolve_codex_roots() {
            if let Some(p) = locate_codex_session_log(&root, session_id) {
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
        extract_work_record_from_codex_log(source_path, req)
    }
}

/// Scans `<codex_root>/archived_sessions/` (depth 0) and `<codex_root>/sessions/` (depth 3)
/// for Codex rollout logs (`rollout-*.jsonl` and `rollout-*.jsonl.zst`).
pub fn scan_codex_sessions(codex_root: &Path) -> Vec<DiscoveredSession> {
    scan_codex_sessions_with_health(codex_root).items
}

/// Scans Codex rollout roots while retaining filesystem failures for migration safety.
pub fn scan_codex_sessions_with_health(codex_root: &Path) -> ScanOutcome<DiscoveredSession> {
    scan_codex_root(codex_root, None)
}

fn scan_codex_root(
    codex_root: &Path,
    previous: Option<&ExistingIndex>,
) -> ScanOutcome<DiscoveredSession> {
    let mut issues = Vec::new();
    match fs::metadata(codex_root) {
        Ok(metadata) if metadata.is_dir() => {}
        Ok(_) => {
            issues.push(ScanIssue {
                path: codex_root.to_owned(),
                health: ScanHealth::IoError,
                message: "expected a directory".to_owned(),
            });
            return ScanOutcome::from_parts(Vec::new(), issues, Some(codex_root.to_owned()));
        }
        Err(error) => {
            issues.push(codex_scan_issue(codex_root, error));
            return ScanOutcome::from_parts(Vec::new(), issues, Some(codex_root.to_owned()));
        }
    }

    let mut paths = Vec::new();
    for (name, depth) in [("sessions", 3), ("archived_sessions", 0)] {
        let dir = codex_root.join(name);
        if let Err(error) = collect_codex_logs_with_health(&dir, depth, &mut paths, &mut issues) {
            let mut issue = codex_scan_issue(&dir, error);
            if issue.health == ScanHealth::RootMissing {
                if !previous.is_some_and(|rows| indexed_rollout_root(&dir, rows)) {
                    continue;
                }
                issue.health = ScanHealth::Partial;
            }
            issues.push(issue);
        }
    }
    let mut found = Vec::new();
    for file_path in paths {
        let metadata = match fs::metadata(&file_path) {
            Ok(metadata) => metadata,
            Err(error) => {
                issues.push(codex_scan_issue(&file_path, error));
                continue;
            }
        };
        let mtime = match metadata.modified() {
            Ok(time) => time
                .duration_since(std::time::UNIX_EPOCH)
                .map(|duration| duration.as_millis() as i64)
                .unwrap_or(0),
            Err(error) => {
                issues.push(codex_scan_issue(&file_path, error));
                0
            }
        };
        let Some(session_dir) = file_path.parent().map(Path::to_owned) else {
            issues.push(ScanIssue {
                path: file_path.clone(),
                health: ScanHealth::IoError,
                message: "rollout path has no parent directory".to_owned(),
            });
            continue;
        };
        found.push(DiscoveredSession {
            source: CHATGPT_PEER_ID,
            source_path: file_path.to_string_lossy().into_owned(),
            session_dir,
            id_fallback: codex_fallback_id(&file_path),
            mtime,
            size: metadata.len() as i64,
            payload: DiscoveredPayload::File(file_path.clone()),
            file_path,
            workspace_fallback: String::new(),
        });
    }

    found.sort_by(|left, right| left.file_path.cmp(&right.file_path));
    ScanOutcome::from_parts(found, issues, Some(codex_root.to_owned()))
}

fn wsl_path(key: &str) -> Option<&Path> {
    key.strip_prefix("//wsl.localhost/")
        .or_else(|| key.strip_prefix("//wsl$/"))
        .map(Path::new)
}

fn indexed_rollout_root(dir: &Path, rows: &ExistingIndex) -> bool {
    let root = normalize_source_key(&dir.to_string_lossy());
    let wsl_root = wsl_path(&root);
    rows.values().any(|row| {
        row.source == CHATGPT_PEER_ID
            && match wsl_root {
                Some(dir) => wsl_path(&row.source_key).is_some_and(|path| path.starts_with(dir)),
                None => Path::new(&row.source_key).starts_with(&root),
            }
    })
}

// Compare the snapshot with this scan's probe without accessing a stopped distro.
fn missing_wsl_session(roots: &[PathBuf], rows: &ExistingIndex) -> Option<PathBuf> {
    let scanned: Vec<_> = roots
        .iter()
        .filter_map(|root| {
            wsl_path(&normalize_source_key(&root.to_string_lossy())).map(Path::to_owned)
        })
        .collect();
    rows.values().find_map(|row| {
        if row.source != CHATGPT_PEER_ID {
            return None;
        }
        let path = wsl_path(&row.source_key)?;
        (!scanned.iter().any(|root| path.starts_with(root)))
            .then(|| PathBuf::from(&row.source_path))
    })
}

fn codex_scan_issue(path: &Path, error: std::io::Error) -> ScanIssue {
    ScanIssue {
        path: path.to_owned(),
        health: flock_sessiongraph::scan::classify_scan_error(&error),
        message: error.to_string(),
    }
}

fn collect_codex_logs_with_health(
    directory: &Path,
    depth: u32,
    out: &mut Vec<PathBuf>,
    issues: &mut Vec<ScanIssue>,
) -> std::io::Result<()> {
    let entries = fs::read_dir(directory)?;
    for entry in entries {
        let entry = match entry {
            Ok(entry) => entry,
            Err(error) => {
                issues.push(codex_scan_issue(directory, error));
                continue;
            }
        };
        let path = entry.path();
        let file_type = match entry.file_type() {
            Ok(file_type) => file_type,
            Err(error) => {
                issues.push(codex_scan_issue(&path, error));
                continue;
            }
        };
        if file_type.is_dir() {
            if depth > 0
                && let Err(error) = collect_codex_logs_with_health(&path, depth - 1, out, issues)
            {
                issues.push(codex_scan_issue(&path, error));
            }
        } else if file_type.is_symlink() {
            if let Err(error) = fs::metadata(&path) {
                issues.push(codex_scan_issue(&path, error));
            }
        } else if file_type.is_file()
            && is_codex_rollout(&entry.file_name().to_string_lossy()).is_some()
        {
            out.push(path);
        }
    }
    Ok(())
}

/// Locates a Codex rollout log file for `session_id` under `codex_root` (`sessions/` & `archived_sessions/`).
pub fn locate_codex_session_log(codex_root: &Path, session_id: &str) -> Option<PathBuf> {
    if !validate_session_id(session_id) {
        return None;
    }
    let id = session_id.trim();
    // Check exact filenames first, without statting or opening unrelated
    // files. Only inspect their headers when looking up a metadata alias.
    let (named, others): (Vec<_>, Vec<_>) =
        rollout_paths(codex_root).into_iter().partition(|path| {
            codex_fallback_id(path) == id
                || path
                    .file_name()
                    .and_then(|name| name.to_str())
                    .is_some_and(|name| rollout_stem(name) == id)
        });
    for path in named {
        // A delegated rollout may repeat the parent's filename suffix.
        if read_identity(&path).is_none_or(|meta| meta.parent_session.as_deref() != Some(id)) {
            return Some(path);
        }
    }
    others.into_iter().find(|path| {
        read_identity(path).is_some_and(|meta| {
            meta.parent_session.as_deref() != Some(id)
                && (meta.session_id.as_deref() == Some(id)
                    || meta.index_id(&codex_fallback_id(path)) == id)
        })
    })
}

fn rollout_paths(codex_root: &Path) -> Vec<PathBuf> {
    let mut paths = Vec::new();
    collect_codex_logs(&codex_root.join("sessions"), 3, &mut paths);
    collect_codex_logs(&codex_root.join("archived_sessions"), 0, &mut paths);
    paths
}

fn collect_codex_logs(directory: &Path, depth: u32, out: &mut Vec<PathBuf>) {
    let entries = match fs::read_dir(directory) {
        Ok(entries) => entries,
        Err(_) => return,
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let Ok(file_type) = entry.file_type() else {
            continue;
        };
        if file_type.is_dir() {
            if depth > 0 {
                collect_codex_logs(&path, depth - 1, out);
            }
            continue;
        }
        if !file_type.is_file() {
            continue;
        }
        if is_codex_rollout(&entry.file_name().to_string_lossy()).is_none() {
            continue;
        }
        out.push(path);
    }
}

fn mtime_millis(metadata: &fs::Metadata) -> i64 {
    metadata
        .modified()
        .ok()
        .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|duration| duration.as_millis() as i64)
        .unwrap_or(0)
}

fn merge_codex_workspace(
    by_key: &mut HashMap<String, DiscoveredWorkspace>,
    workspace: &str,
    name: Option<String>,
    updated_at: i64,
) {
    let trimmed = workspace.trim();
    if !is_absolute_workspace(trimmed) {
        return;
    }
    let key = normalize_workspace_key(trimmed);
    let entry = by_key.entry(key).or_insert_with(|| DiscoveredWorkspace {
        source: CHATGPT_PEER_ID,
        workspace: trimmed.to_owned(),
        name: Path::new(trimmed)
            .file_name()
            .map(|n| n.to_string_lossy().into_owned()),
        updated_at: 0,
    });
    if let Some(n) = name.map(|s| s.trim().to_owned()).filter(|s| !s.is_empty()) {
        entry.name = Some(n);
    }
    if updated_at > entry.updated_at {
        entry.updated_at = updated_at;
    }
}

fn ingest_codex_state_kv(
    by_key: &mut HashMap<String, DiscoveredWorkspace>,
    key: &str,
    val: &Value,
    fallback_mtime: i64,
) {
    if key == "local-projects"
        && let Some(obj) = val.as_object()
    {
        for proj in obj.values() {
            let name = proj.get("name").and_then(Value::as_str).map(str::to_owned);
            let updated_at = proj
                .get("updatedAt")
                .and_then(Value::as_i64)
                .unwrap_or(fallback_mtime);
            if let Some(roots) = proj.get("rootPaths").and_then(Value::as_array) {
                for rp in roots.iter().filter_map(Value::as_str) {
                    merge_codex_workspace(by_key, rp, name.clone(), updated_at);
                }
            }
        }
    } else if (key.starts_with("electron-owner-value:electron-saved-workspace-roots:")
        || key.starts_with("electron-owner-value:active-workspace-roots:"))
        && let Some(arr) = val.as_array()
    {
        for rp in arr.iter().filter_map(Value::as_str) {
            merge_codex_workspace(by_key, rp, None, fallback_mtime);
        }
    }
}

/// Strictly read-only scan of Codex workspace registries in `.codex-global-state.sqlite` and
/// `.codex-global-state.json`. Never touches `auth.json` or `config.toml`.
pub fn scan_codex_registered_workspaces(codex_home: &Path) -> Vec<DiscoveredWorkspace> {
    let mut by_key: HashMap<String, DiscoveredWorkspace> = HashMap::new();

    let db_path = codex_home.join(".codex-global-state.sqlite");
    if db_path.is_file() {
        let fallback_mtime = fs::metadata(&db_path)
            .map(|m| mtime_millis(&m))
            .unwrap_or(0);
        if let Some(conn) = sqlite_snapshot::open(&db_path) {
            let _ = conn.busy_timeout(std::time::Duration::from_millis(250));
            if let Ok(mut stmt) = conn.prepare(
                "SELECT key, value FROM settings
                  WHERE scope = 'global'
                    AND (key = 'local-projects'
                         OR key LIKE 'electron-owner-value:electron-saved-workspace-roots:%'
                         OR key LIKE 'electron-owner-value:active-workspace-roots:%')",
            ) && let Ok(rows) = stmt.query_map([], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
            }) {
                for row in rows.flatten() {
                    if let Ok(val) = serde_json::from_str::<Value>(&row.1) {
                        ingest_codex_state_kv(&mut by_key, &row.0, &val, fallback_mtime);
                    }
                }
            }
        }
    }

    let json_path = codex_home.join(".codex-global-state.json");
    if json_path.is_file() {
        let fallback_mtime = fs::metadata(&json_path)
            .map(|m| mtime_millis(&m))
            .unwrap_or(0);
        if let Ok(raw) = fs::read_to_string(&json_path)
            && let Ok(Value::Object(map)) = serde_json::from_str::<Value>(&raw)
        {
            for (k, v) in &map {
                ingest_codex_state_kv(&mut by_key, k, v, fallback_mtime);
            }
        }
    }

    let mut out: Vec<DiscoveredWorkspace> = by_key.into_values().collect();
    out.sort_by(|a, b| a.workspace.cmp(&b.workspace));
    out
}

#[cfg(test)]
mod workspace_tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn scans_codex_workspaces_from_sqlite_and_json_only() {
        let dir = TempDir::new().unwrap();
        let db = dir.path().join(".codex-global-state.sqlite");
        let conn = Connection::open(&db).unwrap();
        conn.execute(
            "CREATE TABLE settings (scope TEXT, key TEXT, value TEXT)",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO settings VALUES ('global', 'local-projects', ?1)",
            [serde_json::json!({
                "p1": {"name": "alpha", "rootPaths": ["/Users/dev/alpha"], "updatedAt": 12345}
            })
            .to_string()],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO settings VALUES ('global', 'electron-owner-value:active-workspace-roots:signed-out', ?1)",
            [serde_json::json!(["/Users/dev/beta"]).to_string()],
        )
        .unwrap();
        drop(conn);

        fs::write(
            dir.path().join(".codex-global-state.json"),
            serde_json::json!({
                "electron-owner-value:electron-saved-workspace-roots:signed-out": ["/Users/dev/gamma", "relative/skip"]
            })
            .to_string(),
        )
        .unwrap();

        let found = scan_codex_registered_workspaces(dir.path());
        let paths: Vec<&str> = found.iter().map(|w| w.workspace.as_str()).collect();
        assert_eq!(
            paths,
            vec!["/Users/dev/alpha", "/Users/dev/beta", "/Users/dev/gamma"]
        );
        assert_eq!(found[0].name.as_deref(), Some("alpha"));
        assert_eq!(found[0].updated_at, 12345);
    }

    #[test]
    fn parse_captures_codex_tool_result_with_resolved_name_and_cap() {
        let dir = TempDir::new().unwrap();
        let log_path = dir
            .path()
            .join("rollout-2026-12-26T00-00-00-11111111-1111-1111-1111-111111111111.jsonl");
        let lines = [
            r#"{"type":"session_meta","timestamp":"2026-12-26T00:00:01Z","payload":{"session_id":"codex-tr-1","cwd":"/repo"}}"#,
            r#"{"type":"turn_context","timestamp":"2026-12-26T00:00:02Z","payload":{"turn_id":"t1"}}"#,
            r#"{"type":"response_item","ordinal":1,"timestamp":"2026-12-26T00:00:03Z","payload":{"type":"function_call","call_id":"fc1","name":"shell","arguments":"cargo test"}}"#,
            r#"{"type":"response_item","ordinal":2,"timestamp":"2026-12-26T00:00:04Z","payload":{"type":"function_call_output","call_id":"fc1","is_error":true,"output":"exit code 101: build broke badly"}}"#,
            r#"{"type":"response_item","ordinal":3,"timestamp":"2026-12-26T00:00:05Z","payload":{"type":"custom_tool_call","call_id":"cc1","name":"apply_patch","input":"*** Begin Patch"}}"#,
            r#"{"type":"response_item","ordinal":4,"timestamp":"2026-12-26T00:00:06Z","payload":{"type":"custom_tool_call_output","call_id":"cc1","output":"Success. Updated 1 file."}}"#,
        ];
        fs::write(&log_path, format!("{}\n", lines.join("\n"))).unwrap();

        let scanner = CodexSessionScanner::new();
        let discovered = DiscoveredSession {
            source: CHATGPT_PEER_ID,
            source_path: log_path.to_string_lossy().into_owned(),
            session_dir: dir.path().to_path_buf(),
            file_path: log_path,
            workspace_fallback: "/repo".to_owned(),
            id_fallback: "codex-tr-1".to_owned(),
            mtime: 1,
            size: 1,
            payload: DiscoveredPayload::File(PathBuf::new()),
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
        assert_eq!(trs[0].text, "[shell error] exit code 101:");
        assert!(trs[0].clipped);
        assert_eq!(trs[1].text, "[apply_patch] Success. Updat");
        assert!(trs[1].clipped);
    }
}
