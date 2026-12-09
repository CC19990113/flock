//! [`ClaudeSessionScanner`] implementing [`flock_sessiongraph::SessionSourceScanner`].
//!
//! Discovers Claude Code JSONL transcripts (`*.jsonl`) recursively under:
//! - `<claude_home>/projects/**/*.jsonl`
//! - Running WSL distributions' `<wsl_home>/.claude/projects/**/*.jsonl` on Windows (when
//!   `should_probe_wsl` holds)
//!
//! Supports safe `locate_session_log` (with path-traversal rejection) and delegates both FTS
//! indexing and on-demand `WorkRecordResult` extraction to [`crate::session_log`].

use crate::layout::{
    CLAUDE_PEER_ID, ClaudeLayout, running_wsl_claude_homes, should_probe_wsl, validate_session_id,
};
use crate::session_log::{
    claude_fallback_id, extract_work_record_from_claude_log, parse_claude_log_file,
    to_parsed_session,
};
use flock_sessiongraph::{
    DiscoveredPayload, DiscoveredSession, ParseLimits, ParsedSession, SessionGraphConfig,
    SessionSourceScanner, WorkRecordRequest, WorkRecordResult,
};
use std::collections::HashSet;
use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

const MAX_PROJECT_WALK_DEPTH: u32 = 6;

/// First-class Claude Code scanner for Flock SessionGraph.
#[derive(Debug, Default)]
pub struct ClaudeSessionScanner {
    /// Optional explicit layout (used in hermetic tests or custom `$CLAUDE_CONFIG_DIR`).
    layout: Option<ClaudeLayout>,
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
        let roots = self.resolve_claude_roots();
        let mut seen = HashSet::new();
        let mut found = Vec::new();

        for claude_home in &roots {
            for item in scan_claude_sessions(claude_home) {
                if seen.insert(item.source_path.clone()) {
                    found.push(item);
                }
            }
        }

        found.sort_by(|a, b| a.file_path.cmp(&b.file_path));
        found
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

    fn locate_session_log(&self, _config: &SessionGraphConfig, session_id: &str) -> Option<PathBuf> {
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
}

/// Scans `<claude_home>/projects/**/*.jsonl` for Claude Code transcript logs.
pub fn scan_claude_sessions(claude_home: &Path) -> Vec<DiscoveredSession> {
    let projects_root = claude_home.join("projects");
    let projects = match fs::read_dir(&projects_root) {
        Ok(entries) => entries,
        Err(error) if error.kind() == ErrorKind::NotFound => return Vec::new(),
        Err(_) => return Vec::new(),
    };

    let mut found = Vec::new();
    for project in projects.flatten() {
        let is_dir = project.file_type().map(|t| t.is_dir()).unwrap_or(false);
        if !is_dir {
            continue;
        }
        let project_name = project.file_name().to_string_lossy().into_owned();
        if project_name.starts_with('.') {
            continue;
        }
        let project_dir = project.path();
        collect_claude_jsonl_files(
            &project_dir,
            &project_name,
            MAX_PROJECT_WALK_DEPTH,
            &mut found,
        );
    }

    found.sort_by(|a, b| a.file_path.cmp(&b.file_path));
    found
}

fn collect_claude_jsonl_files(
    dir: &Path,
    workspace_fallback: &str,
    depth: u32,
    out: &mut Vec<DiscoveredSession>,
) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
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
            if depth > 0 {
                collect_claude_jsonl_files(&path, workspace_fallback, depth - 1, out);
            }
            continue;
        }
        if !file_type.is_file() {
            continue;
        }
        if path.extension().and_then(|e| e.to_str()) != Some("jsonl") {
            continue;
        }
        let Ok(metadata) = fs::metadata(&path) else {
            continue;
        };
        let id_fallback = claude_fallback_id(&path);
        out.push(DiscoveredSession {
            source: CLAUDE_PEER_ID,
            source_path: path.to_string_lossy().into_owned(),
            session_dir: dir.to_path_buf(),
            file_path: path.clone(),
            workspace_fallback: workspace_fallback.to_owned(),
            id_fallback,
            mtime: mtime_millis(&metadata),
            size: metadata.len() as i64,
            payload: DiscoveredPayload::File(path),
        });
    }
}

/// Locates a Claude Code `.jsonl` transcript for `session_id` under `<claude_home>/projects/`.
pub fn locate_claude_session_log(claude_home: &Path, session_id: &str) -> Option<PathBuf> {
    if !validate_session_id(session_id) {
        return None;
    }
    let trimmed = session_id.trim();
    let projects_root = claude_home.join("projects");
    walk_claude_for_session(&projects_root, MAX_PROJECT_WALK_DEPTH, trimmed)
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
        if path.extension().and_then(|e| e.to_str()) != Some("jsonl") {
            continue;
        }
        if claude_fallback_id(&path) == session_id {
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
