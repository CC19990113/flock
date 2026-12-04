//! Scan and parse Claude Code JSONL transcripts:
//! `~/.claude/projects/<project_slug>/<session_id>.jsonl`.

use std::collections::HashSet;
use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use serde_json::Value;

use crate::parse::{
    argument_text, fallback_title_from_text, parse_iso_millis, parse_record, push_entry,
    push_title_entry, string_field, strip_tag_blocks, ParseLimits, ParsedEntry, ParsedSession,
};
use crate::scan::{mtime_millis, DiscoveredPayload, DiscoveredSession, SessionSourceScanner};
use crate::SessionGraphConfig;

const CLAUDE_INJECTED_BLOCKS: [(&str, &str); 3] = [
    ("<system-reminder>", "</system-reminder>"),
    ("<ide_opened_file>", "</ide_opened_file>"),
    ("<ide_selection>", "</ide_selection>"),
];

/// Built-in scanner for Claude Code project JSONL logs.
#[derive(Debug, Default, Clone, Copy)]
pub struct ClaudeScanner;

impl SessionSourceScanner for ClaudeScanner {
    fn source_id(&self) -> &'static str {
        "claude"
    }

    fn display_name(&self) -> &'static str {
        "Claude Code"
    }

    fn root_path(&self, config: &SessionGraphConfig) -> Option<PathBuf> {
        config.claude_root.clone()
    }

    fn scan(&self, config: &SessionGraphConfig) -> Vec<DiscoveredSession> {
        let Some(root) = config.claude_root.as_deref() else {
            return Vec::new();
        };
        let mut found = scan_claude_sessions(root);
        if crate::scan::should_probe_wsl(root) {
            let mut seen: HashSet<String> = found.iter().map(|s| s.source_path.clone()).collect();
            for wsl_home in crate::scan::running_wsl_home_dirs() {
                let wsl_claude = wsl_home.join(".claude").join("projects");
                for item in scan_claude_sessions(&wsl_claude) {
                    if seen.insert(item.source_path.clone()) {
                        found.push(item);
                    }
                }
            }
        }
        found
    }

    fn parse(
        &self,
        discovered: &DiscoveredSession,
        limits: &ParseLimits,
    ) -> Result<ParsedSession, String> {
        let text = fs::read_to_string(&discovered.file_path)
            .map_err(|error| format!("read {}: {error}", discovered.file_path.display()))?;
        Ok(parse_claude_lines(
            &text,
            &discovered.id_fallback,
            &discovered.workspace_fallback,
            limits,
        ))
    }
}

/// Discover `<claude_root>/*/*.jsonl`.
pub fn scan_claude_sessions(claude_root: &Path) -> Vec<DiscoveredSession> {
    let projects = match fs::read_dir(claude_root) {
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
        let project_dir = project.path();
        let workspace_fallback = project.file_name().to_string_lossy().into_owned();
        let Ok(files) = fs::read_dir(&project_dir) else {
            continue;
        };
        for file in files.flatten() {
            let is_file = file.file_type().map(|t| t.is_file()).unwrap_or(false);
            if !is_file {
                continue;
            }
            let file_path = file.path();
            if file_path.extension().and_then(|e| e.to_str()) != Some("jsonl") {
                continue;
            }
            let id_fallback = file_path
                .file_stem()
                .map(|s| s.to_string_lossy().into_owned())
                .unwrap_or_default();
            let metadata = match fs::metadata(&file_path) {
                Ok(m) => m,
                Err(_) => continue,
            };
            found.push(DiscoveredSession {
                source: "claude",
                source_path: file_path.to_string_lossy().into_owned(),
                session_dir: project_dir.clone(),
                file_path: file_path.clone(),
                workspace_fallback: workspace_fallback.clone(),
                id_fallback,
                mtime: mtime_millis(&metadata),
                size: metadata.len() as i64,
                payload: DiscoveredPayload::File(file_path),
            });
        }
    }
    found.sort_by(|a, b| a.file_path.cmp(&b.file_path));
    found
}

/// Parse a Claude Code JSONL log into a normalized session.
pub fn parse_claude_lines(
    text: &str,
    fallback_id: &str,
    workspace_fallback: &str,
    limits: &ParseLimits,
) -> ParsedSession {
    let mut entries: Vec<ParsedEntry> = Vec::new();
    let mut session_id: Option<String> = None;
    let mut cwd: Option<String> = None;
    let mut title: Option<String> = None;
    let mut first_at: Option<i64> = None;
    let mut last_at = 0i64;
    let mut turns = 0i64;
    let mut first_user_text: Option<String> = None;

    for (idx, raw_line) in text.split('\n').enumerate() {
        let line = raw_line.trim();
        if line.is_empty() {
            continue;
        }
        let Some(record) = parse_record(line) else {
            continue;
        };

        if session_id.is_none() {
            if let Some(sid) = string_field(&record, "sessionId").filter(|s| !s.trim().is_empty()) {
                session_id = Some(sid.trim().to_owned());
            }
        }
        if cwd.is_none() {
            if let Some(dir) = string_field(&record, "cwd").filter(|s| !s.trim().is_empty()) {
                cwd = Some(dir.trim().to_owned());
            }
        }

        let time = string_field(&record, "timestamp").and_then(parse_iso_millis);
        if let Some(ts) = time {
            if first_at.is_none_or(|first| ts < first) {
                first_at = Some(ts);
            }
            if ts > last_at {
                last_at = ts;
            }
        }
        let event_time = time.unwrap_or(last_at);
        let seq = (idx + 1) as i64;

        match string_field(&record, "type").unwrap_or("") {
            "ai-title" => {
                if let Some(t) = string_field(&record, "aiTitle").filter(|s| !s.trim().is_empty()) {
                    title = Some(t.trim().to_owned());
                }
            }
            "custom-title" => {
                if let Some(t) = string_field(&record, "customTitle").filter(|s| !s.trim().is_empty()) {
                    title = Some(t.trim().to_owned());
                }
            }
            "user" => {
                if record.get("isMeta").and_then(Value::as_bool) == Some(true) {
                    continue;
                }
                let Some(content) = record.get("message").and_then(|m| m.get("content")) else {
                    continue;
                };
                let user_text = extract_claude_user_text(content);
                let clean = strip_tag_blocks(&user_text, &CLAUDE_INJECTED_BLOCKS);
                if !clean.is_empty() {
                    turns += 1;
                    if first_user_text.is_none() {
                        first_user_text = Some(clean.clone());
                    }
                    push_entry(
                        &mut entries,
                        "user",
                        clean,
                        seq,
                        event_time,
                        Some(turns),
                        limits.max_entry_chars,
                    );
                }
            }
            "assistant" => {
                let Some(blocks) = record
                    .get("message")
                    .and_then(|m| m.get("content"))
                    .and_then(Value::as_array)
                else {
                    continue;
                };
                for block in blocks {
                    match string_field(block, "type").unwrap_or("") {
                        "text" => {
                            if let Some(t) = string_field(block, "text") {
                                if !t.trim().is_empty() {
                                    push_entry(
                                        &mut entries,
                                        "assistant",
                                        t.to_owned(),
                                        seq,
                                        event_time,
                                        Some(turns),
                                        limits.max_entry_chars,
                                    );
                                }
                            }
                        }
                        "tool_use" => {
                            let name = string_field(block, "name").unwrap_or_default();
                            let args = argument_text(block.get("input"));
                            let tool_text = if args.is_empty() {
                                name.to_owned()
                            } else {
                                format!("{name} {args}")
                            };
                            if !tool_text.trim().is_empty() {
                                push_entry(
                                    &mut entries,
                                    "tool",
                                    tool_text,
                                    seq,
                                    event_time,
                                    Some(turns),
                                    limits.tool_call_chars,
                                );
                            }
                        }
                        _ => {}
                    }
                }
            }
            _ => {}
        }
    }

    let created_at = first_at.unwrap_or(0);
    let last_at = last_at.max(created_at);
    let final_title = title.or_else(|| first_user_text.as_deref().and_then(fallback_title_from_text));
    push_title_entry(&mut entries, &final_title, 0, last_at, limits.max_entry_chars);

    ParsedSession {
        id: session_id.unwrap_or_else(|| fallback_id.to_owned()),
        cwd: cwd.unwrap_or_else(|| workspace_fallback.to_owned()),
        created_at,
        last_at,
        title: final_title,
        parent_session: None,
        origin: Some("claude".to_owned()),
        agent_preset: None,
        turns,
        entries,
    }
}

fn extract_claude_user_text(content: &Value) -> String {
    match content {
        Value::String(text) => text.clone(),
        Value::Array(blocks) => {
            let parts: Vec<&str> = blocks
                .iter()
                .filter(|b| string_field(b, "type") == Some("text"))
                .filter_map(|b| string_field(b, "text"))
                .filter(|t| !t.is_empty())
                .collect();
            parts.join("\n")
        }
        _ => String::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const LIMITS: ParseLimits = ParseLimits {
        max_entry_chars: 4_000,
        tool_call_chars: 2_000,
    };

    #[test]
    fn parses_claude_user_assistant_tools_and_title() {
        let log = [
            r#"{"type":"user","cwd":"/Users/dev/proj","sessionId":"claude-1","timestamp":"2026-09-14T01:20:17.777Z","message":{"role":"user","content":"修复构建错误"}}"#,
            r#"{"type":"assistant","cwd":"/Users/dev/proj","sessionId":"claude-1","timestamp":"2026-09-14T01:20:21.942Z","message":{"role":"assistant","content":[{"type":"thinking","thinking":"secret"},{"type":"text","text":"好的，查看 Cargo.toml"}]}}"#,
            r#"{"type":"assistant","cwd":"/Users/dev/proj","sessionId":"claude-1","timestamp":"2026-09-14T01:20:23.723Z","message":{"role":"assistant","content":[{"type":"tool_use","name":"Read","input":{"file_path":"/Users/dev/proj/Cargo.toml"}}]}}"#,
            r#"{"type":"user","cwd":"/Users/dev/proj","sessionId":"claude-1","timestamp":"2026-09-14T01:20:24.000Z","message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"1","content":"ok"}]}}"#,
            r#"{"type":"ai-title","aiTitle":"Build fix","sessionId":"claude-1"}"#,
        ]
        .join("\n");

        let parsed = parse_claude_lines(&log, "fallback", "proj", &LIMITS);
        assert_eq!(parsed.id, "claude-1");
        assert_eq!(parsed.cwd, "/Users/dev/proj");
        assert_eq!(parsed.title.as_deref(), Some("Build fix"));
        assert_eq!(parsed.turns, 1);
        assert_eq!(parsed.entries.len(), 4);
        assert_eq!(parsed.entries[0].kind, "user");
        assert_eq!(parsed.entries[1].kind, "assistant");
        assert_eq!(parsed.entries[2].kind, "tool");
        assert_eq!(parsed.entries[3].kind, "title");
    }
}
