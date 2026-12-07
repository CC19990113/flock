//! Scan, parse, and extract raw events from Gemini CLI session logs:
//! `~/.gemini/tmp/<project_slug>/chats/session-*.json` and `.jsonl`.

use std::collections::HashMap;
use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use serde_json::{Map, Value};

use crate::parse::{
    argument_text, fallback_title_from_text, parse_iso_millis, parse_record, push_entry,
    push_title_entry, string_field, ParseLimits, ParsedEntry, ParsedSession,
};
use crate::scan::{mtime_millis, DiscoveredPayload, DiscoveredSession, SessionSourceScanner};
use crate::SessionGraphConfig;

/// Built-in scanner for Gemini CLI chat logs under `~/.gemini/tmp/*/chats/`.
#[derive(Debug, Default, Clone, Copy)]
pub struct GeminiScanner;

impl SessionSourceScanner for GeminiScanner {
    fn source_id(&self) -> &'static str {
        "gemini"
    }

    fn display_name(&self) -> &'static str {
        "Gemini CLI"
    }

    fn root_path(&self, config: &SessionGraphConfig) -> Option<PathBuf> {
        config.gemini_root.clone()
    }

    fn scan(&self, config: &SessionGraphConfig) -> Vec<DiscoveredSession> {
        let Some(root) = config.gemini_root.as_deref() else {
            return Vec::new();
        };
        scan_gemini_sessions(root)
    }

    fn parse(
        &self,
        discovered: &DiscoveredSession,
        limits: &ParseLimits,
    ) -> Result<ParsedSession, String> {
        let text = fs::read_to_string(&discovered.file_path)
            .map_err(|error| format!("read {}: {error}", discovered.file_path.display()))?;
        Ok(parse_gemini_log(
            &text,
            &discovered.workspace_fallback,
            &discovered.id_fallback,
            discovered.mtime,
            limits,
        ))
    }
}

/// Discover `<gemini_tmp_root>/*/chats/session-*.{json,jsonl}`.
pub fn scan_gemini_sessions(gemini_tmp_root: &Path) -> Vec<DiscoveredSession> {
    let project_dirs = match fs::read_dir(gemini_tmp_root) {
        Ok(entries) => entries,
        Err(error) if error.kind() == ErrorKind::NotFound => return Vec::new(),
        Err(_) => return Vec::new(),
    };

    let slug_to_path = load_projects_slug_map(gemini_tmp_root);
    let mut found = Vec::new();

    for project in project_dirs.flatten() {
        let is_dir = project.file_type().map(|t| t.is_dir()).unwrap_or(false);
        if !is_dir {
            continue;
        }
        let project_dir = project.path();
        let slug = project.file_name().to_string_lossy().into_owned();
        let workspace_fallback = resolve_project_workspace(&project_dir, &slug, &slug_to_path);

        let chats_dir = project_dir.join("chats");
        let Ok(files) = fs::read_dir(&chats_dir) else {
            continue;
        };
        for file in files.flatten() {
            let is_file = file.file_type().map(|t| t.is_file()).unwrap_or(false);
            if !is_file {
                continue;
            }
            let file_path = file.path();
            let file_name = file.file_name().to_string_lossy().into_owned();
            if !is_gemini_session_filename(&file_name) {
                continue;
            }
            let id_fallback = file_path
                .file_stem()
                .map(|s| s.to_string_lossy().into_owned())
                .unwrap_or_default();
            let Ok(metadata) = fs::metadata(&file_path) else {
                continue;
            };
            found.push(DiscoveredSession {
                source: "gemini",
                source_path: file_path.to_string_lossy().into_owned(),
                session_dir: chats_dir.clone(),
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

pub(crate) fn is_gemini_session_filename(file_name: &str) -> bool {
    file_name.starts_with("session-")
        && (file_name.ends_with(".json") || file_name.ends_with(".jsonl"))
}

fn load_projects_slug_map(gemini_tmp_root: &Path) -> HashMap<String, String> {
    let mut map = HashMap::new();
    let Some(gemini_home) = gemini_tmp_root.parent() else {
        return map;
    };
    let projects_json = gemini_home.join("projects.json");
    let Ok(text) = fs::read_to_string(projects_json) else {
        return map;
    };
    let Ok(val) = serde_json::from_str::<Value>(&text) else {
        return map;
    };
    let Some(projects) = val.get("projects").and_then(Value::as_object) else {
        return map;
    };
    for (abs_path, slug_val) in projects {
        if let Some(slug) = slug_val.as_str().map(str::trim).filter(|s| !s.is_empty()) {
            let path_trimmed = abs_path.trim();
            if !path_trimmed.is_empty() {
                map.insert(slug.to_owned(), path_trimmed.to_owned());
            }
        }
    }
    map
}

fn resolve_project_workspace(
    project_dir: &Path,
    slug: &str,
    slug_to_path: &HashMap<String, String>,
) -> String {
    let marker = project_dir.join(".project_root");
    if let Ok(raw) = fs::read_to_string(marker) {
        if let Some(first) = raw.lines().map(str::trim).find(|l| !l.is_empty()) {
            return first.to_owned();
        }
    }
    if let Some(mapped) = slug_to_path.get(slug) {
        return mapped.clone();
    }
    slug.to_owned()
}

#[derive(Debug, Default)]
pub(crate) struct GeminiConversation {
    pub session_id: Option<String>,
    pub start_time: Option<i64>,
    pub last_updated: Option<i64>,
    pub summary: Option<String>,
    pub directories: Vec<String>,
    pub kind: Option<String>,
    pub messages: Vec<Value>,
}

pub(crate) fn load_gemini_conversation(text: &str) -> GeminiConversation {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return GeminiConversation::default();
    }

    // Legacy single-object `.json` file: parses cleanly as one JSON object containing `messages` or `sessionId`.
    if trimmed.starts_with('{') {
        if let Ok(Value::Object(obj)) = serde_json::from_str::<Value>(trimmed) {
            if obj.contains_key("messages") || obj.contains_key("sessionId") {
                let mut conv = GeminiConversation::default();
                apply_metadata_map(&mut conv, &obj);
                if let Some(Value::Array(msgs)) = obj.get("messages") {
                    conv.messages = msgs.clone();
                }
                return conv;
            }
        }
    }

    // Modern `.jsonl` log: metadata line(s), message records, and `$set` metadata patches.
    let mut conv = GeminiConversation::default();
    let mut msg_index_by_id: HashMap<String, usize> = HashMap::new();

    for raw_line in text.split('\n') {
        let line = raw_line.trim();
        if line.is_empty() {
            continue;
        }
        let Some(Value::Object(obj)) = parse_record(line) else {
            continue;
        };

        if let Some(Value::Object(set_obj)) = obj.get("$set") {
            apply_metadata_map(&mut conv, set_obj);
            continue;
        }

        if is_gemini_message_object(&obj) {
            let msg_val = Value::Object(obj);
            if let Some(msg_id) = string_field(&msg_val, "id")
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                if let Some(&idx) = msg_index_by_id.get(msg_id) {
                    conv.messages[idx] = msg_val;
                } else {
                    let idx = conv.messages.len();
                    msg_index_by_id.insert(msg_id.to_owned(), idx);
                    conv.messages.push(msg_val);
                }
            } else {
                conv.messages.push(msg_val);
            }
            continue;
        }

        // Metadata / partial metadata line (optionally carrying `messages`).
        apply_metadata_map(&mut conv, &obj);
        if let Some(Value::Array(msgs)) = obj.get("messages") {
            for msg in msgs {
                if let Some(msg_id) = string_field(msg, "id")
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    if let Some(&idx) = msg_index_by_id.get(msg_id) {
                        conv.messages[idx] = msg.clone();
                    } else {
                        let idx = conv.messages.len();
                        msg_index_by_id.insert(msg_id.to_owned(), idx);
                        conv.messages.push(msg.clone());
                    }
                } else {
                    conv.messages.push(msg.clone());
                }
            }
        }
    }

    conv
}

fn is_gemini_message_object(obj: &Map<String, Value>) -> bool {
    let has_msg_type = obj
        .get("type")
        .and_then(Value::as_str)
        .is_some_and(|t| matches!(t, "user" | "gemini" | "assistant" | "model" | "info" | "error"));
    has_msg_type && (obj.contains_key("content") || obj.contains_key("toolCalls") || obj.contains_key("thoughts"))
}

fn apply_metadata_map(conv: &mut GeminiConversation, obj: &Map<String, Value>) {
    if let Some(sid) = obj
        .get("sessionId")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        conv.session_id = Some(sid.to_owned());
    }
    if let Some(ts) = obj
        .get("startTime")
        .and_then(Value::as_str)
        .and_then(parse_iso_millis)
    {
        conv.start_time = Some(ts);
    }
    if let Some(ts) = obj
        .get("lastUpdated")
        .and_then(Value::as_str)
        .and_then(parse_iso_millis)
    {
        conv.last_updated = Some(ts);
    }
    if let Some(sum) = obj
        .get("summary")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        conv.summary = Some(sum.to_owned());
    }
    if let Some(kind) = obj
        .get("kind")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        conv.kind = Some(kind.to_owned());
    }
    if let Some(Value::Array(dirs)) = obj.get("directories") {
        let collected: Vec<String> = dirs
            .iter()
            .filter_map(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .collect();
        if !collected.is_empty() {
            conv.directories = collected;
        }
    }
}

/// Parse a Gemini CLI `.json` or `.jsonl` conversation log into a normalized session.
pub fn parse_gemini_log(
    text: &str,
    workspace_fallback: &str,
    id_fallback: &str,
    file_mtime_ms: i64,
    limits: &ParseLimits,
) -> ParsedSession {
    let conv = load_gemini_conversation(text);
    let id = conv
        .session_id
        .unwrap_or_else(|| id_fallback.to_owned());
    let cwd = conv
        .directories
        .into_iter()
        .next()
        .unwrap_or_else(|| workspace_fallback.to_owned());

    let mut first_at = conv.start_time;
    let mut last_at = conv
        .last_updated
        .or(conv.start_time)
        .unwrap_or(file_mtime_ms);
    let mut turns = 0i64;
    let mut entries: Vec<ParsedEntry> = Vec::new();
    let mut first_user_text: Option<String> = None;

    for (idx, msg) in conv.messages.iter().enumerate() {
        let seq = (idx + 1) as i64;
        let msg_time = string_field(msg, "timestamp")
            .and_then(parse_iso_millis)
            .unwrap_or(last_at);
        if msg_time > 0 {
            if first_at.is_none_or(|first| msg_time < first) {
                first_at = Some(msg_time);
            }
            if msg_time > last_at {
                last_at = msg_time;
            }
        }

        let mtype = string_field(msg, "type").unwrap_or("");
        let body = msg
            .get("content")
            .map(extract_gemini_content_text)
            .unwrap_or_default();

        match mtype {
            "user" => {
                turns += 1;
                if !body.trim().is_empty() {
                    if first_user_text.is_none() {
                        first_user_text = Some(body.clone());
                    }
                    push_entry(
                        &mut entries,
                        "user",
                        body,
                        seq,
                        msg_time,
                        Some(turns),
                        limits.max_entry_chars,
                    );
                }
            }
            "gemini" | "assistant" | "model" => {
                let turn_opt = if turns > 0 { Some(turns) } else { None };
                if !body.trim().is_empty() {
                    push_entry(
                        &mut entries,
                        "assistant",
                        body,
                        seq,
                        msg_time,
                        turn_opt,
                        limits.max_entry_chars,
                    );
                }
                if let Some(tool_calls) = msg.get("toolCalls").and_then(Value::as_array) {
                    for tc in tool_calls {
                        let name = string_field(tc, "name")
                            .or_else(|| string_field(tc, "displayName"))
                            .unwrap_or("tool");
                        let args_str = argument_text(tc.get("args"));
                        let combined = if args_str.is_empty() {
                            name.to_owned()
                        } else {
                            format!("{name} {args_str}")
                        };
                        push_entry(
                            &mut entries,
                            "tool",
                            combined,
                            seq,
                            msg_time,
                            turn_opt,
                            limits.tool_call_chars,
                        );
                    }
                }
            }
            _ => {}
        }
    }

    let created_at = first_at.unwrap_or(last_at);
    let title = conv
        .summary
        .or_else(|| first_user_text.as_deref().and_then(fallback_title_from_text));
    let title_seq = (conv.messages.len() + 1) as i64;
    push_title_entry(&mut entries, &title, title_seq, last_at, limits.max_entry_chars);

    ParsedSession {
        id,
        cwd,
        created_at,
        last_at,
        title,
        parent_session: None,
        origin: conv.kind.or_else(|| Some("gemini".to_owned())),
        agent_preset: None,
        turns,
        entries,
    }
}

/// Extract ordered raw events from a Gemini CLI `.json` or `.jsonl` log for `event`/`trace`.
pub(crate) fn parse_gemini_raw_events(text: &str) -> Vec<(i64, i64, String, Value)> {
    let conv = load_gemini_conversation(text);
    let mut last_time = conv.start_time.or(conv.last_updated).unwrap_or(0);
    let mut out = Vec::with_capacity(conv.messages.len());

    for (idx, msg) in conv.messages.into_iter().enumerate() {
        let seq = (idx + 1) as i64;
        let time = string_field(&msg, "timestamp")
            .and_then(parse_iso_millis)
            .unwrap_or(last_time);
        if time > last_time {
            last_time = time;
        }
        let mtype = string_field(&msg, "type").unwrap_or("event").to_owned();
        out.push((seq, time, mtype, msg));
    }

    out
}

pub(crate) fn extract_gemini_content_text(value: &Value) -> String {
    match value {
        Value::String(s) => s.clone(),
        Value::Array(parts) => {
            let mut lines = Vec::new();
            for part in parts {
                match part {
                    Value::String(s) if !s.trim().is_empty() => lines.push(s.clone()),
                    Value::Object(map) => {
                        if let Some(t) = map.get("text").and_then(Value::as_str) {
                            if !t.trim().is_empty() {
                                lines.push(t.to_owned());
                            }
                        }
                    }
                    _ => {}
                }
            }
            lines.join("\n")
        }
        Value::Object(map) => map
            .get("text")
            .and_then(Value::as_str)
            .map(str::to_owned)
            .unwrap_or_default(),
        _ => String::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use tempfile::TempDir;

    const LIMITS: ParseLimits = ParseLimits {
        max_entry_chars: 4_000,
        tool_call_chars: 2_000,
    };

    #[test]
    fn scans_projects_json_and_project_root_and_parses_json_and_jsonl() {
        let tmp = TempDir::new().unwrap();
        let gemini_home = tmp.path().join(".gemini");
        let tmp_root = gemini_home.join("tmp");

        fs::create_dir_all(tmp_root.join("proj-a/chats")).unwrap();
        fs::write(tmp_root.join("proj-a/.project_root"), "/Users/dev/proj-a\n").unwrap();

        fs::create_dir_all(tmp_root.join("proj-b/chats")).unwrap();
        fs::write(
            gemini_home.join("projects.json"),
            serde_json::to_string(&json!({
                "projects": {
                    "/Users/dev/proj-b": "proj-b"
                }
            }))
            .unwrap(),
        )
        .unwrap();

        // Legacy single-object .json session
        let json_log = json!({
            "sessionId": "gem-json-1",
            "projectHash": "proj-a",
            "startTime": "2026-12-05T10:00:00Z",
            "lastUpdated": "2026-12-05T10:01:00Z",
            "summary": "Gemini Legacy Summary",
            "messages": [
                {
                    "id": "u1",
                    "type": "user",
                    "timestamp": "2026-12-05T10:00:01Z",
                    "content": [{"text": "请检查 Gemini CLI 会话"}]
                },
                {
                    "id": "g1",
                    "type": "gemini",
                    "timestamp": "2026-12-05T10:00:05Z",
                    "thoughts": [{"subject": "Plan", "description": "hidden reasoning"}],
                    "content": "已完成检查。",
                    "toolCalls": [
                        {
                            "id": "tc1",
                            "name": "read_file",
                            "args": {"file_path": "/Users/dev/proj-a/README.md"},
                            "status": "success",
                            "resultDisplay": "ok"
                        }
                    ]
                }
            ]
        });
        fs::write(
            tmp_root.join("proj-a/chats/session-2026-12-05T10-00-gemjson1.json"),
            serde_json::to_string_pretty(&json_log).unwrap(),
        )
        .unwrap();

        // Modern .jsonl session with $set patch
        let jsonl_log = [
            json!({
                "sessionId": "gem-jsonl-2",
                "projectHash": "proj-b",
                "startTime": "2026-12-05T11:00:00Z",
                "lastUpdated": "2026-12-05T11:00:00Z",
                "directories": ["/Users/dev/proj-b"],
                "kind": "main"
            }),
            json!({
                "id": "m1",
                "type": "user",
                "timestamp": "2026-12-05T11:00:01Z",
                "content": "JSONL 搜索测试"
            }),
            json!({
                "id": "m2",
                "type": "gemini",
                "timestamp": "2026-12-05T11:00:03Z",
                "content": "初始响应"
            }),
            json!({
                "id": "m2",
                "type": "gemini",
                "timestamp": "2026-12-05T11:00:04Z",
                "content": "更新后的最终响应"
            }),
            json!({
                "$set": {
                    "summary": "Gemini JSONL Title",
                    "lastUpdated": "2026-12-05T11:00:10Z"
                }
            }),
        ]
        .into_iter()
        .map(|v| v.to_string())
        .collect::<Vec<_>>()
        .join("\n");
        fs::write(
            tmp_root.join("proj-b/chats/session-2026-12-05T11-00-gemjsonl.jsonl"),
            &jsonl_log,
        )
        .unwrap();

        let discovered = scan_gemini_sessions(&tmp_root);
        assert_eq!(discovered.len(), 2);
        assert_eq!(discovered[0].workspace_fallback, "/Users/dev/proj-a");
        assert_eq!(discovered[1].workspace_fallback, "/Users/dev/proj-b");

        let parsed_json = parse_gemini_log(
            &serde_json::to_string(&json_log).unwrap(),
            "/Users/dev/proj-a",
            "fallback",
            0,
            &LIMITS,
        );
        assert_eq!(parsed_json.id, "gem-json-1");
        assert_eq!(parsed_json.cwd, "/Users/dev/proj-a");
        assert_eq!(parsed_json.title.as_deref(), Some("Gemini Legacy Summary"));
        assert_eq!(parsed_json.turns, 1);
        assert!(!parsed_json
            .entries
            .iter()
            .any(|e| e.text.contains("hidden reasoning")));
        let kinds: Vec<&str> = parsed_json.entries.iter().map(|e| e.kind).collect();
        assert_eq!(kinds, vec!["user", "assistant", "tool", "title"]);
        assert!(parsed_json.entries[2].text.contains("read_file"));

        let parsed_jsonl = parse_gemini_log(&jsonl_log, "/Users/dev/proj-b", "fallback", 0, &LIMITS);
        assert_eq!(parsed_jsonl.id, "gem-jsonl-2");
        assert_eq!(parsed_jsonl.title.as_deref(), Some("Gemini JSONL Title"));
        assert_eq!(parsed_jsonl.origin.as_deref(), Some("main"));
        // Upserted message m2 should reflect the updated content once.
        let assistant_texts: Vec<&str> = parsed_jsonl
            .entries
            .iter()
            .filter(|e| e.kind == "assistant")
            .map(|e| e.text.as_str())
            .collect();
        assert_eq!(assistant_texts, vec!["更新后的最终响应"]);

        let raw = parse_gemini_raw_events(&jsonl_log);
        assert_eq!(raw.len(), 2);
        assert_eq!(raw[0].0, 1);
        assert_eq!(raw[1].0, 2);
        assert_eq!(raw[1].2, "gemini");
    }
}
