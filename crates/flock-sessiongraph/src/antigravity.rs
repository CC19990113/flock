//! Scan and parse Antigravity transcript logs:
//! `$GEMINI_HOME/antigravity/brain/<conversation_id>/.system_generated/logs/transcript.jsonl`.

use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use serde_json::Value;

use crate::parse::{
    argument_text, fallback_title_from_text, number_field, parse_iso_millis, parse_record,
    push_entry, push_title_entry, string_field, strip_tag_blocks, ParseLimits, ParsedSession,
};
use crate::scan::{mtime_millis, DiscoveredPayload, DiscoveredSession, SessionSourceScanner};
use crate::SessionGraphConfig;

const INJECTED_USER_BLOCKS: [(&str, &str); 3] = [
    ("<ADDITIONAL_METADATA>", "</ADDITIONAL_METADATA>"),
    ("<USER_SETTINGS_CHANGE>", "</USER_SETTINGS_CHANGE>"),
    ("<EXTRAS>", "</EXTRAS>"),
];

/// Built-in scanner for Antigravity conversation transcripts.
#[derive(Debug, Default, Clone, Copy)]
pub struct AntigravityScanner;

impl SessionSourceScanner for AntigravityScanner {
    fn source_id(&self) -> &'static str {
        "antigravity"
    }

    fn display_name(&self) -> &'static str {
        "Antigravity IDE"
    }

    fn root_path(&self, config: &SessionGraphConfig) -> Option<PathBuf> {
        config.antigravity_root.clone()
    }

    fn scan(&self, config: &SessionGraphConfig) -> Vec<DiscoveredSession> {
        let Some(root) = config.antigravity_root.as_deref() else {
            return Vec::new();
        };
        scan_antigravity_sessions(root)
    }

    fn parse(
        &self,
        discovered: &DiscoveredSession,
        limits: &ParseLimits,
    ) -> Result<ParsedSession, String> {
        let text = fs::read_to_string(&discovered.file_path)
            .map_err(|error| format!("read {}: {error}", discovered.file_path.display()))?;
        let brain_dir = discovered.session_dir.as_path();
        Ok(parse_antigravity_lines(
            &text,
            &discovered.id_fallback,
            Some(brain_dir),
            limits,
        ))
    }
}

/// Discover `<brain_root>/<conversation_id>/.system_generated/logs/transcript.jsonl`.
pub fn scan_antigravity_sessions(brain_root: &Path) -> Vec<DiscoveredSession> {
    let entries = match fs::read_dir(brain_root) {
        Ok(entries) => entries,
        Err(error) if error.kind() == ErrorKind::NotFound => return Vec::new(),
        Err(_) => return Vec::new(),
    };

    let mut found = Vec::new();
    for entry in entries.flatten() {
        let is_dir = entry.file_type().map(|t| t.is_dir()).unwrap_or(false);
        if !is_dir {
            continue;
        }
        let brain_dir = entry.path();
        let conversation_id = entry.file_name().to_string_lossy().into_owned();
        let transcript = brain_dir
            .join(".system_generated")
            .join("logs")
            .join("transcript.jsonl");
        let metadata = match fs::metadata(&transcript) {
            Ok(meta) if meta.is_file() => meta,
            _ => continue,
        };
        found.push(DiscoveredSession {
            source: "antigravity",
            source_path: transcript.to_string_lossy().into_owned(),
            session_dir: brain_dir,
            file_path: transcript.clone(),
            workspace_fallback: "antigravity".to_owned(),
            id_fallback: conversation_id,
            mtime: mtime_millis(&metadata),
            size: metadata.len() as i64,
            payload: DiscoveredPayload::File(transcript),
        });
    }
    found.sort_by(|a, b| a.id_fallback.cmp(&b.id_fallback));
    found
}

/// Parse an Antigravity `transcript.jsonl` document into a normalized session.
pub fn parse_antigravity_lines(
    text: &str,
    conversation_id: &str,
    brain_dir: Option<&Path>,
    limits: &ParseLimits,
) -> ParsedSession {
    let mut entries = Vec::new();
    let mut created_at = 0i64;
    let mut first_at: Option<i64> = None;
    let mut last_at = 0i64;
    let mut turns = 0i64;
    let mut explicit_cwd: Option<String> = None;
    let mut explicit_title: Option<String> = None;
    let mut first_user_text: Option<String> = None;
    let mut inferred_paths: Vec<String> = Vec::new();

    for (line_idx, raw_line) in text.split('\n').enumerate() {
        let line = raw_line.trim();
        if line.is_empty() {
            continue;
        }
        let Some(record) = parse_record(line) else {
            continue;
        };

        if explicit_cwd.is_none() {
            if let Some(cwd) = string_field(&record, "cwd")
                .or_else(|| string_field(&record, "workspace"))
                .filter(|s| !s.trim().is_empty())
            {
                explicit_cwd = Some(cwd.trim().to_owned());
            }
        }
        if explicit_title.is_none() {
            if let Some(t) = string_field(&record, "title").filter(|s| !s.trim().is_empty()) {
                explicit_title = Some(t.trim().to_owned());
            }
        }

        let seq = number_field(&record, "step_index").unwrap_or(line_idx as i64);
        let time = string_field(&record, "created_at")
            .and_then(parse_iso_millis)
            .or_else(|| number_field(&record, "time"));
        if let Some(ts) = time {
            if first_at.is_none_or(|first| ts < first) {
                first_at = Some(ts);
            }
            if ts > last_at {
                last_at = ts;
            }
        }
        let event_time = time.unwrap_or(last_at);

        let kind = string_field(&record, "type").unwrap_or("");
        let source = string_field(&record, "source").unwrap_or("");

        match kind {
            "USER_INPUT" => {
                if let Some(content) = string_field(&record, "content") {
                    let clean = clean_user_input(content);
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
            }
            "PLANNER_RESPONSE" => {
                if let Some(content) = string_field(&record, "content") {
                    if !content.trim().is_empty() {
                        push_entry(
                            &mut entries,
                            "assistant",
                            content.to_owned(),
                            seq,
                            event_time,
                            Some(turns),
                            limits.max_entry_chars,
                        );
                    }
                }
                if let Some(calls) = record.get("tool_calls").and_then(Value::as_array) {
                    for call in calls {
                        let name = string_field(call, "name").unwrap_or_default();
                        let args_val = call.get("args").or_else(|| call.get("arguments"));
                        if explicit_cwd.is_none() {
                            collect_candidate_paths(args_val, &mut inferred_paths);
                        }
                        let args = argument_text(args_val);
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
                }
            }
            _ if source == "USER_EXPLICIT" => {
                if let Some(content) = string_field(&record, "content") {
                    let clean = clean_user_input(content);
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
            }
            _ => {}
        }
    }

    if let Some(first) = first_at {
        created_at = first;
    }
    if last_at < created_at {
        last_at = created_at;
    }

    let cwd = explicit_cwd
        .or_else(|| infer_workspace_from_paths(&inferred_paths))
        .unwrap_or_else(|| "antigravity".to_owned());

    let title = explicit_title
        .or_else(|| brain_dir.and_then(read_brain_title))
        .or_else(|| first_user_text.as_deref().and_then(fallback_title_from_text));

    push_title_entry(&mut entries, &title, 0, last_at, limits.max_entry_chars);

    ParsedSession {
        id: conversation_id.to_owned(),
        cwd,
        created_at,
        last_at,
        title,
        parent_session: None,
        origin: Some("antigravity".to_owned()),
        agent_preset: None,
        turns,
        entries,
    }
}

fn clean_user_input(raw: &str) -> String {
    let stripped = strip_tag_blocks(raw, &INJECTED_USER_BLOCKS);
    let trimmed = stripped.trim();
    if let Some(rest) = trimmed.strip_prefix("<USER_REQUEST>") {
        if let Some(inner) = rest.strip_suffix("</USER_REQUEST>") {
            return inner.trim().to_owned();
        }
        if let Some(pos) = rest.find("</USER_REQUEST>") {
            return rest[..pos].trim().to_owned();
        }
        return rest.trim().to_owned();
    }
    trimmed.to_owned()
}

fn read_brain_title(brain_dir: &Path) -> Option<String> {
    for candidate in ["task.md", "implementation_plan.md"] {
        let path = brain_dir.join(candidate);
        let Ok(content) = fs::read_to_string(path) else {
            continue;
        };
        for line in content.lines() {
            let trimmed = line.trim();
            if let Some(heading) = trimmed.strip_prefix("# ") {
                let heading = heading.trim();
                if !heading.is_empty() && !heading.eq_ignore_ascii_case("task") {
                    return Some(heading.to_owned());
                }
            }
        }
    }
    None
}

fn is_abs_fs_path(s: &str) -> bool {
    if s.starts_with('/') {
        return true;
    }
    let bytes = s.as_bytes();
    bytes.len() >= 3
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && (bytes[2] == b'\\' || bytes[2] == b'/')
}

fn contains_gemini_dir(s: &str) -> bool {
    let lower = s.to_ascii_lowercase();
    lower.contains("/.gemini/") || lower.contains("\\.gemini\\")
}

fn collect_candidate_paths(args: Option<&Value>, out: &mut Vec<String>) {
    let Some(obj) = args.and_then(Value::as_object) else {
        return;
    };
    for key in ["Path", "Directory", "SearchDirectory", "Cwd", "TargetFile", "cwd", "path"] {
        if let Some(raw) = obj.get(key).and_then(Value::as_str) {
            let unquoted = raw.trim().trim_matches('"').trim();
            if is_abs_fs_path(unquoted) && !contains_gemini_dir(unquoted) {
                out.push(unquoted.to_owned());
            }
        }
    }
}

fn infer_workspace_from_paths(paths: &[String]) -> Option<String> {
    for raw in paths {
        let p = PathBuf::from(raw);
        let mut cur = if p.is_file() { p.parent() } else { Some(p.as_path()) };
        while let Some(dir) = cur {
            if dir.join(".git").exists() {
                return Some(dir.to_string_lossy().into_owned());
            }
            cur = dir.parent();
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    const LIMITS: ParseLimits = ParseLimits {
        max_entry_chars: 4_000,
        tool_call_chars: 2_000,
    };

    #[test]
    fn extracts_user_assistant_tools_and_title() {
        let log = [
            r#"{"step_index":0,"source":"SYSTEM","type":"SYSTEM_MESSAGE","created_at":"2026-12-03T08:00:00Z","content":"ignored system"}"#,
            r#"{"step_index":1,"source":"USER_EXPLICIT","type":"USER_INPUT","created_at":"2026-12-03T08:00:01Z","cwd":"/Users/dev/flock","content":"<USER_REQUEST>\n实现会话检索\n</USER_REQUEST>\n<ADDITIONAL_METADATA>\nnow\n</ADDITIONAL_METADATA>"}"#,
            r#"{"step_index":2,"source":"MODEL","type":"PLANNER_RESPONSE","created_at":"2026-12-03T08:00:02Z","thinking":"hidden","content":"好的，我来检查代码。","tool_calls":[{"name":"read_file","args":{"Path":"\"/Users/dev/flock/Cargo.toml\""}}]}"#,
        ]
        .join("\n");

        let parsed = parse_antigravity_lines(&log, "conv-123", None, &LIMITS);
        assert_eq!(parsed.id, "conv-123");
        assert_eq!(parsed.cwd, "/Users/dev/flock");
        assert_eq!(parsed.title.as_deref(), Some("实现会话检索"));
        assert_eq!(parsed.turns, 1);
        let kinds: Vec<(&str, &str)> = parsed
            .entries
            .iter()
            .map(|e| (e.kind, e.text.as_str()))
            .collect();
        assert_eq!(
            kinds,
            vec![
                ("user", "实现会话检索"),
                ("assistant", "好的，我来检查代码。"),
                ("tool", r#"read_file {"Path":"\"/Users/dev/flock/Cargo.toml\""}"#),
                ("title", "实现会话检索"),
            ]
        );
    }

    #[test]
    fn collects_windows_drive_paths_and_skips_gemini_dir() {
        let mut out = Vec::new();
        let args = serde_json::json!({
            "Path": r"C:\Users\dev\.gemini\antigravity\brain\abc\task.md",
            "TargetFile": r"C:\Users\dev\flock\Cargo.toml",
            "cwd": r"D:/work/repo",
        });
        collect_candidate_paths(Some(&args), &mut out);
        assert_eq!(out, vec![r"C:\Users\dev\flock\Cargo.toml".to_owned(), r"D:/work/repo".to_owned()]);
    }
}
