//! [`PiSessionScanner`] implementing [`flock_sessiongraph::SessionSourceScanner`].
//!
//! Strictly read-only Pi Coding Agent session discovery (`source_id = "pi"`):
//! - Walks `<sessions_dir>/--<encoded-cwd>--/<iso-timestamp>_<uuid>.jsonl`
//!   (plus flat `<sessions_dir>/<iso-timestamp>_<uuid>.jsonl` fallback)
//! - Deduplicates by `session_id` (most recently modified file wins).

use crate::layout::{
    PI_SESSIONGRAPH_DISPLAY_NAME, PI_SESSIONGRAPH_SOURCE_ID, PiLayout, validate_session_id,
};
use crate::session_io::JsonlReader;
use crate::session_log::{
    SessionRoot, decode_cwd_dir, display_text, extract_work_record_from_pi_log,
    fallback_title_from_text, is_session_file, parse_pi_log_file, pi_fallback_id,
    read_pi_session_header, record_time_ms, to_parsed_session,
};
use flock_sessiongraph::{
    DiscoveredPayload, DiscoveredSession, ParseLimits, ParsedSession, ScanIssue, ScanOutcome,
    SessionGraphConfig, SessionGraphError, SessionSourceScanner, WorkRecordRequest,
    WorkRecordResult,
};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

/// Lightweight local session summary returned by [`list_local_pi_sessions`] for runtime listing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LocalPiSessionInfo {
    pub session_id: String,
    pub title: Option<String>,
    pub workspace_path: Option<String>,
    pub updated_at_ms: i64,
    pub summary: Option<String>,
    pub log_path: PathBuf,
}

/// SessionGraph scanner for Pi Coding Agent (`source_id = "pi"`).
#[derive(Debug, Default)]
pub struct PiSessionScanner {
    /// Optional explicit layout (used in hermetic tests or custom `$PI_CODING_AGENT_DIR`).
    layout: Option<PiLayout>,
}

impl PiSessionScanner {
    /// Creates a scanner resolving `$PI_CODING_AGENT_DIR` / `$PI_CODING_AGENT_SESSION_DIR` /
    /// `~/.pi/agent` from env.
    pub fn new() -> Self {
        Self::default()
    }

    /// Creates a scanner pinned to an explicit [`PiLayout`].
    pub fn with_layout(layout: PiLayout) -> Self {
        Self {
            layout: Some(layout),
        }
    }

    fn resolve_layout(&self) -> PiLayout {
        self.layout.clone().unwrap_or_else(PiLayout::from_env)
    }
}

impl SessionSourceScanner for PiSessionScanner {
    fn source_id(&self) -> &'static str {
        PI_SESSIONGRAPH_SOURCE_ID
    }

    fn display_name(&self) -> &'static str {
        PI_SESSIONGRAPH_DISPLAY_NAME
    }

    fn read_raw_event(
        &self,
        source_path: &Path,
        seq: i64,
    ) -> flock_sessiongraph::Result<Option<Value>> {
        read_raw_event_from_source(source_path, seq)
    }

    fn root_path(&self, _config: &SessionGraphConfig) -> Option<PathBuf> {
        Some(self.resolve_layout().sessions_dir())
    }

    fn scan(&self, config: &SessionGraphConfig) -> Vec<DiscoveredSession> {
        self.scan_with_health(config).items
    }

    fn scan_with_health(&self, _config: &SessionGraphConfig) -> ScanOutcome<DiscoveredSession> {
        scan_pi_sessions_with_layout_health(&self.resolve_layout())
    }

    fn parse(
        &self,
        discovered: &DiscoveredSession,
        limits: &ParseLimits,
    ) -> Result<ParsedSession, String> {
        let parsed = parse_pi_log_file(&discovered.file_path)?;
        let sid = parsed
            .session_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(&discovered.id_fallback);
        let ws_fallback = if !parsed.cwd.trim().is_empty() {
            parsed.cwd.as_str()
        } else {
            &discovered.workspace_fallback
        };
        Ok(to_parsed_session(
            &parsed,
            sid,
            ws_fallback,
            None,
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
        locate_pi_session_log(&self.resolve_layout(), session_id)
    }

    fn extract_work_record(
        &self,
        source_path: &Path,
        req: &WorkRecordRequest,
    ) -> flock_sessiongraph::Result<Option<WorkRecordResult>> {
        extract_work_record_from_pi_log(source_path, req)
    }
}

/// Reads one raw event from a Pi JSONL v3 session log by 1-based physical line number.
pub fn read_raw_event_from_source(
    source_path: &Path,
    seq: i64,
) -> flock_sessiongraph::Result<Option<Value>> {
    if seq <= 0 || !source_path.is_file() {
        return Ok(None);
    }
    let ext = source_path
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase());
    if ext.as_deref() != Some("jsonl") {
        return Ok(None);
    }
    let io_error = |e| SessionGraphError::Io(format!("read {}: {e}", source_path.display()));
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

/// Scans `<pi_home>/sessions` strictly read-only.
pub fn scan_pi_sessions(pi_home: &Path) -> Vec<DiscoveredSession> {
    let layout = PiLayout::from_pi_home(pi_home);
    scan_pi_sessions_with_layout(&layout)
}

/// Scans `<layout.sessions_dir()>` strictly read-only, deduplicating by `session_id`
/// (most recently modified log wins).
pub fn scan_pi_sessions_with_layout(layout: &PiLayout) -> Vec<DiscoveredSession> {
    let sessions_root = layout.sessions_dir();
    let files = collect_session_files(&sessions_root);
    let mut by_id: HashMap<String, DiscoveredSession> = HashMap::new();

    for log_path in files {
        let Some(disc) = discover_session_file(&sessions_root, &log_path) else {
            continue;
        };
        match by_id.get(&disc.id_fallback) {
            Some(prev)
                if prev.mtime > disc.mtime
                    || (prev.mtime == disc.mtime && prev.source_path <= disc.source_path) =>
            {
                continue;
            }
            _ => {
                by_id.insert(disc.id_fallback.clone(), disc);
            }
        }
    }

    let mut found: Vec<DiscoveredSession> = by_id.into_values().collect();
    found.sort_by(|a, b| a.source_path.cmp(&b.source_path));
    found
}

/// Scans Pi sessions and retains directory / metadata failures for completeness tracking.
pub fn scan_pi_sessions_with_layout_health(layout: &PiLayout) -> ScanOutcome<DiscoveredSession> {
    let root = layout.sessions_dir();
    let items = scan_pi_sessions_with_layout(layout);
    let mut issues = Vec::new();
    audit_pi_sessions_root(&root, &mut issues);
    ScanOutcome::from_parts(items, issues, Some(root))
}

fn audit_pi_sessions_root(root: &Path, issues: &mut Vec<ScanIssue>) {
    let metadata = match fs::metadata(root) {
        Ok(metadata) => metadata,
        Err(error) => {
            issues.push(pi_scan_issue(root, error));
            return;
        }
    };
    if !metadata.is_dir() {
        issues.push(ScanIssue {
            path: root.to_owned(),
            health: flock_sessiongraph::ScanHealth::IoError,
            message: "expected a directory".to_owned(),
        });
        return;
    }
    let Some(boundary) = SessionRoot::new(root) else {
        issues.push(ScanIssue {
            path: root.to_owned(),
            health: flock_sessiongraph::ScanHealth::IoError,
            message: "cannot resolve session root".to_owned(),
        });
        return;
    };
    let entries = match fs::read_dir(root) {
        Ok(entries) => entries,
        Err(error) => {
            issues.push(pi_scan_issue(root, error));
            return;
        }
    };
    for entry in entries {
        let entry = match entry {
            Ok(entry) => entry,
            Err(error) => {
                issues.push(pi_scan_issue(root, error));
                continue;
            }
        };
        if entry.file_name().to_string_lossy().starts_with('.') {
            continue;
        }
        let path = entry.path();
        let meta = match fs::metadata(&path) {
            Ok(meta) => meta,
            Err(error) => {
                issues.push(pi_scan_issue(&path, error));
                continue;
            }
        };
        if !meta.is_dir() {
            continue;
        }
        let Some(bucket_path) = boundary.resolve_dir(&path) else {
            continue;
        };
        let children = match fs::read_dir(&bucket_path) {
            Ok(children) => children,
            Err(error) => {
                issues.push(pi_scan_issue(&bucket_path, error));
                continue;
            }
        };
        for child in children {
            let child = match child {
                Ok(child) => child,
                Err(error) => {
                    issues.push(pi_scan_issue(&bucket_path, error));
                    continue;
                }
            };
            if child.file_name().to_string_lossy().starts_with('.') {
                continue;
            }
            let cpath = child.path();
            if is_jsonl_path(&cpath)
                && let Err(error) = fs::metadata(&cpath)
            {
                issues.push(pi_scan_issue(&cpath, error));
            }
        }
    }
}

fn pi_scan_issue(path: &Path, error: std::io::Error) -> ScanIssue {
    ScanIssue {
        path: path.to_owned(),
        health: flock_sessiongraph::scan::classify_scan_error(&error),
        message: error.to_string(),
    }
}

/// Lists local Pi sessions with titles, workspaces, and summaries for
/// [`crate::runtime::PiRuntimeAdapter`].
pub fn list_local_pi_sessions(layout: &PiLayout) -> Vec<LocalPiSessionInfo> {
    let discovered = scan_pi_sessions_with_layout(layout);
    let mut out = Vec::with_capacity(discovered.len());

    for d in discovered {
        let parsed = parse_pi_log_file(&d.file_path).ok();
        let workspace = parsed
            .as_ref()
            .map(|p| p.cwd.clone())
            .filter(|s| !s.trim().is_empty())
            .or_else(|| {
                (!d.workspace_fallback.trim().is_empty()).then(|| d.workspace_fallback.clone())
            });
        let title = parsed
            .as_ref()
            .and_then(|p| p.title.as_deref())
            .map(display_text)
            .or_else(|| {
                parsed
                    .as_ref()
                    .and_then(|p| p.first_user_text.as_deref())
                    .and_then(fallback_title_from_text)
            });
        let summary = parsed
            .as_ref()
            .and_then(|p| p.last_assistant_text.as_deref())
            .map(display_text);
        let explicit_ts = parsed.as_ref().map(|p| p.last_at).unwrap_or(0);
        let updated_at_ms = if explicit_ts > 0 {
            explicit_ts
        } else {
            d.mtime
        };
        out.push(LocalPiSessionInfo {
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

/// Locates a Pi JSONL v3 session log matching `session_id` under `<layout.sessions_dir()>`.
pub fn locate_pi_session_log(layout: &PiLayout, session_id: &str) -> Option<PathBuf> {
    if !validate_session_id(session_id) {
        return None;
    }
    let trimmed = session_id.trim();
    let files = collect_session_files(&layout.sessions_dir());
    let mut best: Option<(i64, PathBuf)> = None;

    for path in files {
        let name_matches = pi_fallback_id(&path) == trimmed
            || path
                .file_stem()
                .and_then(|s| s.to_str())
                .is_some_and(|stem| stem == trimmed || stem.ends_with(&format!("_{trimmed}")));
        let matches = if name_matches {
            true
        } else {
            read_pi_session_header(&path).is_some_and(|h| h.id == trimmed)
        };
        if !matches {
            continue;
        }
        let mtime = fs::metadata(&path).ok().map(|m| mtime_millis(&m)).unwrap_or(0);
        if best
            .as_ref()
            .is_none_or(|(best_m, best_p)| mtime > *best_m || (mtime == *best_m && path < *best_p))
        {
            best = Some((mtime, path));
        }
    }

    best.map(|(_, p)| p)
}

/// Returns the most recently modified `.jsonl` session file directly inside `session_dir`.
pub fn pick_session_log_file(session_dir: &Path) -> Option<PathBuf> {
    let entries = fs::read_dir(session_dir).ok()?;
    let mut best: Option<(i64, PathBuf)> = None;
    for entry in entries.flatten() {
        let path = entry.path();
        if !is_jsonl_path(&path) || !is_session_file(session_dir, &path) {
            continue;
        }
        let mtime = fs::metadata(&path).ok().map(|m| mtime_millis(&m)).unwrap_or(0);
        if best
            .as_ref()
            .is_none_or(|(best_m, best_p)| mtime > *best_m || (mtime == *best_m && path < *best_p))
        {
            best = Some((mtime, path));
        }
    }
    best.map(|(_, p)| p)
}

fn discover_session_file(sessions_root: &Path, log_path: &Path) -> Option<DiscoveredSession> {
    if !is_session_file(sessions_root, log_path) {
        return None;
    }
    let meta = fs::metadata(log_path).ok()?;
    let header = read_pi_session_header(log_path);
    let fallback_from_name = pi_fallback_id(log_path);
    let sid = header
        .as_ref()
        .map(|h| h.id.as_str())
        .filter(|s| validate_session_id(s))
        .or_else(|| validate_session_id(&fallback_from_name).then_some(fallback_from_name.as_str()))?
        .to_owned();

    let session_dir = log_path
        .parent()
        .map(Path::to_path_buf)
        .unwrap_or_else(|| sessions_root.to_path_buf());

    let workspace_fallback = header
        .as_ref()
        .map(|h| h.cwd.as_str())
        .filter(|s| !s.trim().is_empty())
        .map(str::to_owned)
        .or_else(|| {
            // A custom sessions root can itself look like a --cwd-- bucket.
            let bucket = SessionRoot::new(sessions_root)?.resolve_dir(&session_dir)?;
            decode_cwd_dir(bucket.file_name()?.to_str()?)
        })
        .unwrap_or_default();

    let mtime = mtime_millis(&meta).max(header.as_ref().map(|h| h.timestamp).unwrap_or(0));

    Some(DiscoveredSession {
        source: PI_SESSIONGRAPH_SOURCE_ID,
        source_path: log_path.to_string_lossy().into_owned(),
        session_dir,
        file_path: log_path.to_path_buf(),
        workspace_fallback,
        id_fallback: sid,
        mtime,
        size: meta.len() as i64,
        payload: DiscoveredPayload::File(log_path.to_path_buf()),
    })
}

fn collect_session_files(sessions_root: &Path) -> Vec<PathBuf> {
    let Some(root) = SessionRoot::new(sessions_root) else {
        return Vec::new();
    };
    let entries = match fs::read_dir(sessions_root) {
        Ok(e) => e,
        Err(e) if e.kind() == ErrorKind::NotFound => return Vec::new(),
        Err(_) => return Vec::new(),
    };

    let mut out = Vec::new();
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if name.starts_with('.') {
            continue;
        }
        let path = entry.path();
        let Ok(ft) = entry.file_type() else {
            continue;
        };
        if ft.is_file() {
            if is_jsonl_path(&path)
                && let Some(resolved) = root.resolve_file(&path)
            {
                out.push(resolved);
            }
            continue;
        }
        if !ft.is_dir() {
            continue;
        }
        let Some(bucket_path) = root.resolve_dir(&path) else {
            continue;
        };
        let Ok(children) = fs::read_dir(&bucket_path) else {
            continue;
        };
        for child in children.flatten() {
            let cname = child.file_name().to_string_lossy().into_owned();
            if cname.starts_with('.') {
                continue;
            }
            let cpath = child.path();
            if child.file_type().is_ok_and(|t| t.is_file())
                && is_jsonl_path(&cpath)
                && let Some(resolved) = root.resolve_file(&cpath)
            {
                out.push(resolved);
            }
        }
    }
    out.sort();
    out
}

fn is_jsonl_path(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("jsonl"))
}

fn mtime_millis(metadata: &fs::Metadata) -> i64 {
    metadata
        .modified()
        .ok()
        .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|duration| duration.as_millis() as i64)
        .unwrap_or(0)
}
