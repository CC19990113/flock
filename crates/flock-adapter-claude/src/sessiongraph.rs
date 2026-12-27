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
use flock_sessiongraph::{
    DiscoveredPayload, DiscoveredSession, DiscoveredWorkspace, ParseLimits, ParsedSession,
    SessionGraphConfig, SessionSourceScanner, WorkRecordRequest, WorkRecordResult,
};
use serde_json::Value;
use std::collections::HashSet;
use std::fs;
use std::io::{BufReader, ErrorKind};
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
        collect_claude_jsonl_files(&project.path(), MAX_PROJECT_WALK_DEPTH, &mut found);
    }

    found.sort_by(|a, b| a.file_path.cmp(&b.file_path));
    found
}

fn collect_claude_jsonl_files(dir: &Path, depth: u32, out: &mut Vec<DiscoveredSession>) {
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
                collect_claude_jsonl_files(&path, depth - 1, out);
            }
            continue;
        }
        if !file_type.is_file() {
            continue;
        }
        if !is_transcript(&path) {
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
            // Claude's lossy project slug is not a path. The engine will
            // unconditionally copy any nonempty fallback into a missing cwd.
            workspace_fallback: String::new(),
            id_fallback,
            mtime: mtime_millis(&metadata),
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
