//! [`DshSessionScanner`] implementing [`flock_sessiongraph::SessionSourceScanner`].
//!
//! Discovers all DSH zstd session logs (`session.v<N>.jsonl.zstd` AND legacy `session.jsonl.zstd`)
//! under `$DSH_HOME/sessions`, decodes `--...--` / `~XXXX` workspace fallbacks, locates encoded
//! session IDs (including `:` -> `~003A`), and delegates both indexing and WorkRecord extraction
//! to the unified [`crate::session_log`] parser.

use crate::layout::{
    DSH_PEER_ID, DshLayout, decode_dsh_escapes, decode_dsh_workspace_dir,
    encode_dsh_session_dir_name, validate_session_id,
};
use crate::session_log::{
    extract_work_record_from_dsh_log, log_version, parse_dsh_log_file, to_parsed_session,
};
use flock_sessiongraph::scan::{dsh_log_metadata, is_safe_source_segment, source_metadata};
use flock_sessiongraph::{
    DiscoveredPayload, DiscoveredSession, DiscoveredWorkspace, ParseLimits, ParsedSession,
    SessionGraphConfig, SessionSourceScanner, WorkRecordRequest, WorkRecordResult,
};
use std::fs;
use std::io::{self, ErrorKind};
use std::path::{Path, PathBuf};

/// Health classification for a DSH session scan.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DshScanHealth {
    Empty,
    Ok,
    RootMissing,
    PermissionDenied,
    SharingViolation,
    Partial,
    IoError,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DshScanFailureKind {
    PermissionDenied,
    SharingViolation,
    IoError,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DshScanFailure {
    pub path: PathBuf,
    pub operation: &'static str,
    pub kind: DshScanFailureKind,
    pub message: String,
}

#[derive(Debug, Clone)]
pub struct DshScanOutcome {
    pub sessions: Vec<DiscoveredSession>,
    pub health: DshScanHealth,
    pub failures: Vec<DshScanFailure>,
    /// Total failure count before bounded detail retention.
    pub failure_count: usize,
    pub workspaces_seen: usize,
    pub session_directories_seen: usize,
}

impl DshScanOutcome {
    fn empty() -> Self {
        Self {
            sessions: Vec::new(),
            health: DshScanHealth::Empty,
            failures: Vec::new(),
            failure_count: 0,
            workspaces_seen: 0,
            session_directories_seen: 0,
        }
    }
}

const MAX_SCAN_FAILURES: usize = 32;
const MAX_SCAN_FAILURE_MESSAGE_CHARS: usize = 256;

fn classify_io_error(error: &io::Error) -> DshScanHealth {
    match error.raw_os_error() {
        Some(32 | 33) => DshScanHealth::SharingViolation,
        _ if error.kind() == ErrorKind::PermissionDenied => DshScanHealth::PermissionDenied,
        _ => DshScanHealth::IoError,
    }
}

fn failure_kind(error: &io::Error) -> DshScanFailureKind {
    match classify_io_error(error) {
        DshScanHealth::SharingViolation => DshScanFailureKind::SharingViolation,
        DshScanHealth::PermissionDenied => DshScanFailureKind::PermissionDenied,
        _ => DshScanFailureKind::IoError,
    }
}

fn record_failure(
    outcome: &mut DshScanOutcome,
    path: PathBuf,
    operation: &'static str,
    error: &io::Error,
) {
    outcome.failure_count = outcome.failure_count.saturating_add(1);
    if outcome.failures.len() >= MAX_SCAN_FAILURES {
        return;
    }
    outcome.failures.push(DshScanFailure {
        path,
        operation,
        kind: failure_kind(error),
        message: error
            .to_string()
            .chars()
            .take(MAX_SCAN_FAILURE_MESSAGE_CHARS)
            .collect(),
    });
}

/// First-class DeepSeek Harness Desktop scanner for Flock SessionGraph.
#[derive(Debug, Default, Clone)]
pub struct DshSessionScanner {
    /// Optional explicit layout (ideal for hermetic tests or custom `$DSH_HOME`).
    layout: Option<DshLayout>,
}

impl DshSessionScanner {
    /// Creates a scanner that reads `dsh_sessions_root` from [`SessionGraphConfig`].
    pub fn new() -> Self {
        Self::default()
    }

    /// Creates a scanner pinned to an explicit [`DshLayout`].
    pub fn with_layout(layout: DshLayout) -> Self {
        Self {
            layout: Some(layout),
        }
    }

    fn resolve_sessions_root(&self, config: &SessionGraphConfig) -> Option<PathBuf> {
        if let Some(ref layout) = self.layout {
            return Some(layout.sessions_dir());
        }
        config.dsh_sessions_root.clone()
    }

    /// Scans the configured root while retaining bounded diagnostics.
    pub fn scan_with_health(&self, config: &SessionGraphConfig) -> DshScanOutcome {
        let Some(root) = self.resolve_sessions_root(config) else {
            return DshScanOutcome::empty();
        };
        scan_dsh_sessions_with_health(&root)
    }
}

impl SessionSourceScanner for DshSessionScanner {
    fn source_id(&self) -> &'static str {
        DSH_PEER_ID
    }

    fn display_name(&self) -> &'static str {
        "DSH Desktop"
    }

    fn root_path(&self, config: &SessionGraphConfig) -> Option<PathBuf> {
        self.resolve_sessions_root(config)
    }

    fn scan_with_health(
        &self,
        config: &SessionGraphConfig,
    ) -> flock_sessiongraph::ScanOutcome<DiscoveredSession> {
        use flock_sessiongraph::{ScanHealth, ScanIssue, ScanOutcome};
        let report = DshSessionScanner::scan_with_health(self, config);
        let root = self.root_path(config);
        let health = match report.health {
            DshScanHealth::Empty if root.is_none() => ScanHealth::RootMissing,
            DshScanHealth::Empty => ScanHealth::Empty,
            DshScanHealth::Ok => ScanHealth::Ok,
            DshScanHealth::RootMissing => ScanHealth::RootMissing,
            DshScanHealth::PermissionDenied => ScanHealth::PermissionDenied,
            DshScanHealth::SharingViolation => ScanHealth::SharingViolation,
            DshScanHealth::Partial => ScanHealth::Partial,
            DshScanHealth::IoError => ScanHealth::IoError,
        };
        let issues = report
            .failures
            .into_iter()
            .map(|f| ScanIssue {
                path: f.path,
                health: match f.kind {
                    DshScanFailureKind::PermissionDenied => ScanHealth::PermissionDenied,
                    DshScanFailureKind::SharingViolation => ScanHealth::SharingViolation,
                    DshScanFailureKind::IoError => ScanHealth::IoError,
                },
                message: format!("{}: {}", f.operation, f.message),
            })
            .collect();
        ScanOutcome {
            items: report.sessions,
            health,
            issues,
            root,
        }
    }

    fn scan(&self, config: &SessionGraphConfig) -> Vec<DiscoveredSession> {
        let Some(root) = self.resolve_sessions_root(config) else {
            return Vec::new();
        };
        scan_dsh_sessions(&root)
    }

    fn scan_workspaces(&self, config: &SessionGraphConfig) -> Vec<DiscoveredWorkspace> {
        let Some(root) = self.resolve_sessions_root(config) else {
            return Vec::new();
        };
        let Ok(entries) = source_metadata(&root, 0).and_then(|_| fs::read_dir(&root)) else {
            return Vec::new();
        };
        let mut out = Vec::new();
        let mut seen = std::collections::HashSet::new();
        for entry in entries.flatten() {
            let Ok(metadata) = source_metadata(&entry.path(), 1) else {
                continue;
            };
            if !metadata.is_dir() {
                continue;
            }
            let dir_name = entry.file_name().to_string_lossy().into_owned();
            let Some(decoded) = decode_dsh_workspace_dir(&dir_name) else {
                continue;
            };
            let trimmed = decoded.trim();
            let workspace = Path::new(trimmed);
            if !workspace.is_absolute()
                || !flock_sessiongraph::scan::is_local_workspace_hint(trimmed)
                || !source_metadata(workspace, workspace.components().count()).is_ok_and(|m| m.is_dir())
            {
                continue;
            }
            let norm = trimmed.replace('\\', "/").trim_end_matches('/').to_owned();
            if !seen.insert(norm) {
                continue;
            }
            let updated_at = metadata
                .modified()
                .ok()
                .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                .map(|d| d.as_millis() as i64)
                .unwrap_or(0);
            out.push(DiscoveredWorkspace {
                source: DSH_PEER_ID,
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
        dsh_log_metadata(&discovered.file_path).map_err(|e| e.to_string())?;
        let parsed = parse_dsh_log_file(&discovered.file_path)?;
        Ok(to_parsed_session(
            &parsed,
            &discovered.id_fallback,
            &discovered.workspace_fallback,
            discovered.mtime,
            limits,
        ))
    }

    fn locate_session_log(&self, config: &SessionGraphConfig, session_id: &str) -> Option<PathBuf> {
        if !validate_session_id(session_id) {
            return None;
        }
        let root = self.resolve_sessions_root(config)?;
        locate_dsh_session_log(&root, session_id)
    }

    fn extract_work_record(
        &self,
        source_path: &Path,
        req: &WorkRecordRequest,
    ) -> flock_sessiongraph::Result<Option<WorkRecordResult>> {
        if dsh_log_metadata(source_path).is_err() {
            return Ok(None);
        }
        extract_work_record_from_dsh_log(source_path, req)
    }
}

/// Scans `<sessions_root>/<workspace-dir>/<session-dir>/session[.v<N>].jsonl.zstd`,
/// picking the highest version file (including legacy `v0` `session.jsonl.zstd`) per session dir.
pub fn scan_dsh_sessions(sessions_root: &Path) -> Vec<DiscoveredSession> {
    scan_dsh_sessions_with_health(sessions_root).sessions
}

/// Scans DSH sessions while retaining a bounded diagnostic summary for callers that need to
/// distinguish an unconfigured root, a missing root, access failures, and partial results.
pub fn scan_dsh_sessions_with_health(sessions_root: &Path) -> DshScanOutcome {
    let mut outcome = DshScanOutcome {
        sessions: Vec::new(),
        health: DshScanHealth::Empty,
        failures: Vec::new(),
        failure_count: 0,
        workspaces_seen: 0,
        session_directories_seen: 0,
    };
    let entries = source_metadata(sessions_root, 0).and_then(|_| fs::read_dir(sessions_root));
    let workspaces = match entries {
        Ok(entries) => entries,
        Err(error) => {
            outcome.health = if error.kind() == ErrorKind::NotFound {
                DshScanHealth::RootMissing
            } else {
                classify_io_error(&error)
            };
            if outcome.health != DshScanHealth::RootMissing {
                record_failure(
                    &mut outcome,
                    sessions_root.to_path_buf(),
                    "read_root",
                    &error,
                );
            }
            return outcome;
        }
    };

    for workspace_result in workspaces {
        let workspace = match workspace_result {
            Ok(entry) => entry,
            Err(error) => {
                record_failure(
                    &mut outcome,
                    sessions_root.to_path_buf(),
                    "read_workspace_entry",
                    &error,
                );
                continue;
            }
        };
        let workspace_path = workspace.path();
        let is_dir = match source_metadata(&workspace_path, 1) {
            Ok(file_type) => file_type.is_dir(),
            Err(error) => {
                record_failure(&mut outcome, workspace_path, "workspace_type", &error);
                continue;
            }
        };
        if !is_dir {
            continue;
        }
        outcome.workspaces_seen += 1;
        let workspace_dir_name = workspace.file_name().to_string_lossy().into_owned();
        let workspace_fallback = decode_dsh_workspace_dir(&workspace_dir_name).unwrap_or_default();

        let sessions = match fs::read_dir(&workspace_path) {
            Ok(entries) => entries,
            Err(error) => {
                record_failure(&mut outcome, workspace_path, "read_workspace", &error);
                continue;
            }
        };

        for session_result in sessions {
            let session = match session_result {
                Ok(entry) => entry,
                Err(error) => {
                    record_failure(&mut outcome, workspace.path(), "read_session_entry", &error);
                    continue;
                }
            };
            let session_dir = session.path();
            let is_dir = match source_metadata(&session_dir, 2) {
                Ok(file_type) => file_type.is_dir(),
                Err(error) => {
                    record_failure(&mut outcome, session_dir, "session_type", &error);
                    continue;
                }
            };
            if !is_dir {
                continue;
            }
            outcome.session_directories_seen += 1;
            let Some((file_path, _version)) =
                pick_dsh_log_file_with_diagnostics(&session_dir, &mut outcome)
            else {
                continue;
            };
            let metadata = match dsh_log_metadata(&file_path) {
                Ok(metadata) => metadata,
                Err(error) => {
                    record_failure(&mut outcome, file_path, "log_metadata", &error);
                    continue;
                }
            };
            let raw_dir_name = session_dir
                .file_name()
                .map(|name| name.to_string_lossy().into_owned())
                .unwrap_or_default();
            let id_fallback = decode_dsh_escapes(&raw_dir_name);

            outcome.sessions.push(DiscoveredSession {
                source: DSH_PEER_ID,
                source_path: file_path.to_string_lossy().into_owned(),
                session_dir,
                file_path: file_path.clone(),
                workspace_fallback: workspace_fallback.clone(),
                id_fallback,
                mtime: mtime_millis(&metadata),
                size: i64::try_from(metadata.len()).unwrap_or(i64::MAX),
                payload: DiscoveredPayload::File(file_path),
            });
        }
    }

    outcome.sessions.sort_by(|left, right| {
        left.workspace_fallback
            .cmp(&right.workspace_fallback)
            .then_with(|| left.session_dir.cmp(&right.session_dir))
    });
    outcome.health = if !outcome.failures.is_empty() {
        DshScanHealth::Partial
    } else if outcome.sessions.is_empty() {
        DshScanHealth::Empty
    } else {
        DshScanHealth::Ok
    };
    outcome
}

fn pick_dsh_log_file_with_diagnostics(
    session_dir: &Path,
    outcome: &mut DshScanOutcome,
) -> Option<(PathBuf, u32)> {
    let entries = match source_metadata(session_dir, 2).and_then(|_| fs::read_dir(session_dir)) {
        Ok(entries) => entries,
        Err(error) => {
            record_failure(outcome, session_dir.to_path_buf(), "read_session", &error);
            return None;
        }
    };
    let mut chosen: Option<(PathBuf, u32)> = None;
    for entry_result in entries {
        let entry = match entry_result {
            Ok(entry) => entry,
            Err(error) => {
                record_failure(outcome, session_dir.to_path_buf(), "read_log_entry", &error);
                continue;
            }
        };
        let is_file = match source_metadata(&entry.path(), 3) {
            Ok(file_type) => file_type.is_file(),
            Err(error) => {
                record_failure(outcome, entry.path(), "log_type", &error);
                continue;
            }
        };
        if !is_file {
            continue;
        }
        let name = entry.file_name().to_string_lossy().into_owned();
        let Some(version) = log_version(&name) else {
            continue;
        };
        if chosen.as_ref().is_none_or(|(_, best)| version > *best) {
            chosen = Some((entry.path(), version));
        }
    }
    chosen
}

/// Locates the highest-version DSH session log for `session_id` under `sessions_root`.
///
/// Checks BOTH the raw `session_id` directory name and `encode_dsh_session_dir_name(session_id)`
/// (e.g. `lark-link:dm:oc_1:0` -> `lark-link~003Adm~003Aoc_1~003A0`), skipping unreadable
/// workspace directories with `continue` (never short-circuiting with `?`).
pub fn locate_dsh_session_log(sessions_root: &Path, session_id: &str) -> Option<PathBuf> {
    if !validate_session_id(session_id) {
        return None;
    }
    let trimmed = session_id.trim();
    let encoded = encode_dsh_session_dir_name(trimmed);
    let candidate_names: Vec<&str> = if encoded == trimmed {
        vec![trimmed]
    } else {
        vec![trimmed, encoded.as_str()]
    };

    source_metadata(sessions_root, 0).ok()?;
    let workspaces = fs::read_dir(sessions_root).ok()?;
    let mut best: Option<(PathBuf, u32, i64)> = None;

    for ws_entry in workspaces.flatten() {
        let is_dir = ws_entry.file_type().map(|k| k.is_dir()).unwrap_or(false);
        if !is_dir {
            continue;
        }
        let ws_path = ws_entry.path();
        for name in &candidate_names {
            if !is_safe_source_segment(name) {
                continue;
            }
            let session_dir = ws_path.join(name);
            if !source_metadata(&session_dir, 2).is_ok_and(|m| m.is_dir()) {
                continue;
            }
            let Some((file_path, version)) = pick_dsh_log_file(&session_dir) else {
                continue;
            };
            let Ok(metadata) = dsh_log_metadata(&file_path) else {
                continue;
            };
            let mtime = mtime_millis(&metadata);
            let is_better = match &best {
                None => true,
                Some((_, best_ver, best_mtime)) => {
                    version > *best_ver || (version == *best_ver && mtime > *best_mtime)
                }
            };
            if is_better {
                best = Some((file_path, version, mtime));
            }
        }
    }

    best.map(|(path, _, _)| path)
}

/// Picks the highest-version DSH log file inside `session_dir` (`session.v4.jsonl.zstd` >
/// `session.v3.jsonl.zstd` > `session.jsonl.zstd`).
pub fn pick_dsh_log_file(session_dir: &Path) -> Option<(PathBuf, u32)> {
    source_metadata(session_dir, 2).ok()?;
    let entries = fs::read_dir(session_dir).ok()?;
    let mut chosen: Option<(PathBuf, u32)> = None;
    for entry in entries.flatten() {
        let is_file = source_metadata(&entry.path(), 3).is_ok_and(|m| m.is_file());
        if !is_file {
            continue;
        }
        let name = entry.file_name().to_string_lossy().into_owned();
        let Some(version) = log_version(&name) else {
            continue;
        };
        if chosen.as_ref().is_none_or(|(_, best)| version > *best) {
            chosen = Some((entry.path(), version));
        }
    }
    chosen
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
    use tempfile::TempDir;

    #[test]
    fn scan_health_distinguishes_unconfigured_missing_empty_and_ok_roots() {
        let tmp = TempDir::new().unwrap();
        let missing = tmp.path().join("missing-sessions");
        let missing_outcome = scan_dsh_sessions_with_health(&missing);
        assert_eq!(missing_outcome.health, DshScanHealth::RootMissing);
        assert_eq!(missing_outcome.failure_count, 0);

        let empty = tmp.path().join("empty-sessions");
        fs::create_dir_all(&empty).unwrap();
        let empty_outcome = scan_dsh_sessions_with_health(&empty);
        assert_eq!(empty_outcome.health, DshScanHealth::Empty);

        let workspace = empty.join("--tmp-workspace--");
        let session = workspace.join("session-1");
        fs::create_dir_all(&session).unwrap();
        fs::write(
            session.join("session.jsonl.zstd"),
            zstd::encode_all(
                br#"{"type":"session","id":"session-1"}
"#
                .as_slice(),
                1,
            )
            .unwrap(),
        )
        .unwrap();
        let ok_outcome = scan_dsh_sessions_with_health(&empty);
        assert_eq!(ok_outcome.health, DshScanHealth::Ok);
        assert_eq!(ok_outcome.sessions.len(), 1);
        assert_eq!(ok_outcome.workspaces_seen, 1);
        assert_eq!(ok_outcome.session_directories_seen, 1);
    }

    #[test]
    fn scan_health_classifies_windows_lock_errors() {
        assert_eq!(
            classify_io_error(&io::Error::from_raw_os_error(32)),
            DshScanHealth::SharingViolation
        );
        assert_eq!(
            classify_io_error(&io::Error::from_raw_os_error(33)),
            DshScanHealth::SharingViolation
        );
        assert_eq!(
            classify_io_error(&io::Error::new(ErrorKind::PermissionDenied, "denied")),
            DshScanHealth::PermissionDenied
        );
    }

    #[test]
    fn parse_captures_dsh_tool_result_with_name_status_and_cap() {
        let tmp = TempDir::new().unwrap();
        let log_path = tmp.path().join("session.jsonl");
        let lines = [
            r#"{"type":"session","version":4,"id":"dsh-tr-1","cwd":"/repo","createdAt":1000}"#,
            r#"{"type":"turn/start","seq":1,"time":1001,"data":{"turn":1}}"#,
            r#"{"type":"user/message","seq":2,"time":1002,"data":{"turn":1,"source":{"kind":"user"},"content":[{"type":"text","text":"run tests"}]}}"#,
            r#"{"type":"assistant/message","seq":3,"time":1003,"data":{"turn":1,"message":{"content":[{"type":"text","text":"running now"}]}}}"#,
            r#"{"type":"tool/call","seq":4,"time":1004,"data":{"turn":1,"callId":"c1","name":"Bash","arguments":{"cmd":"cargo test"}}}"#,
            r#"{"type":"tool/result","seq":5,"time":1005,"data":{"turn":1,"message":{"toolCallId":"c1","isError":true,"content":[{"type":"text","text":"exit code 101: compile failed badly"}]}}}"#,
            r#"{"type":"tool/result","seq":6,"time":1006,"data":{"turn":1,"toolName":"read_file","status":"FAILED","output":"permission denied"}}"#,
        ];
        fs::write(&log_path, format!("{}\n", lines.join("\n"))).unwrap();

        let scanner = DshSessionScanner::new();
        let discovered = DiscoveredSession {
            source: DSH_PEER_ID,
            source_path: log_path.to_string_lossy().into_owned(),
            session_dir: tmp.path().to_path_buf(),
            file_path: log_path,
            workspace_fallback: "/repo".to_owned(),
            id_fallback: "dsh-tr-1".to_owned(),
            mtime: 2000,
            size: 100,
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
        assert_eq!(trs[0].seq, 5);
        assert_eq!(trs[0].turn, Some(1));
        assert_eq!(trs[0].text, "[Bash error] exit code 101: ");
        assert!(trs[0].clipped);

        assert_eq!(trs[1].seq, 6);
        assert_eq!(trs[1].text, "[read_file failed] permissio");
        assert!(trs[1].clipped);

        assert!(parsed.entries.iter().any(|e| e.kind == "tool"));
        assert!(parsed.entries.iter().any(|e| e.kind == "assistant"));
    }
}
