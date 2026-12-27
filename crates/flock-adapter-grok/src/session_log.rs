//! Unified Grok Build (formerly Cursor) session log parser shared by
//! [`crate::sessiongraph::GrokSessionScanner`], on-demand [`WorkRecordResult`] extraction,
//! and [`crate::runtime::GrokRuntimeAdapter`].
//!
//! Supports:
//! - Primary: CLI JSONL transcripts (`<cursor_dir>/projects/*/agent-transcripts/**/<id>.jsonl`)
//! - Secondary: strictly read-only GUI `state.vscdb` (`composerData:<id>` & `bubbleId:<id>:<bubbleId>`)
//! - `cwd` resolution via `repo.json`, `acp-sessions/*/meta.json`, and filesystem-aware slug decode.

use crate::layout::GROK_PEER_ID;
use chrono::DateTime;
use flock_sessiongraph::parse::format_tool_result_text;
use flock_sessiongraph::{
    ParseLimits, ParsedEntry, ParsedSession, WorkRecordRequest, WorkRecordResult, WorkRecordStep,
    WorkStepKind,
};
use rusqlite::{Connection, OpenFlags, types::ValueRef};
use serde_json::Value;
use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::Path;
use std::time::Duration;

const MAX_WORK_STEP_CHARS: usize = 8_000;
const DEFAULT_MAX_WORK_STEPS: usize = 100;
const TIME_MATCH_WINDOW_MS: i64 = 10 * 60 * 1_000;

const GROK_INJECTED_BLOCKS: [(&str, &str); 4] = [
    ("<system-reminder>", "</system-reminder>"),
    ("<system_instruction>", "</system_instruction>"),
    ("<ide_opened_file>", "</ide_opened_file>"),
    ("<ide_selection>", "</ide_selection>"),
];

/// Derives a fallback session ID from a Grok Build JSONL filename (`<session_id>.jsonl` -> `<session_id>`).
pub fn grok_fallback_id(file_path: &Path) -> String {
    file_path
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default()
}

/// Metadata loaded from `<cursor_dir>/acp-sessions/<id>/meta.json`.
#[derive(Debug, Clone, Default)]
pub struct AcpSessionMeta {
    pub cwd: Option<String>,
    pub title: Option<String>,
}

/// Converts a filesystem path into Cursor's project directory slug
/// (`cwd.replace(/[^a-zA-Z0-9]/g, "-")` collapsed & trimmed).
pub fn to_cursor_workspace_slug(cwd: &str) -> String {
    let mut out = String::with_capacity(cwd.len());
    let mut prev_dash = false;
    for ch in cwd.chars() {
        if ch.is_ascii_alphanumeric() {
            out.push(ch);
            prev_dash = false;
        } else if !prev_dash && !out.is_empty() {
            out.push('-');
            prev_dash = true;
        }
    }
    while out.ends_with('-') {
        out.pop();
    }
    out
}

/// Loads all `<cursor_dir>/acp-sessions/*/meta.json` entries into:
/// - `by_session_id`: `session_id -> AcpSessionMeta`
/// - `by_slug`: `workspace_slug -> cwd`
pub fn load_acp_session_metadata(
    cursor_dir: &Path,
) -> (HashMap<String, AcpSessionMeta>, HashMap<String, String>) {
    let mut by_session_id = HashMap::new();
    let mut by_slug = HashMap::new();

    let acp_dir = cursor_dir.join("acp-sessions");
    let Ok(entries) = fs::read_dir(&acp_dir) else {
        return (by_session_id, by_slug);
    };

    for entry in entries.flatten() {
        let is_dir = entry.file_type().map(|t| t.is_dir()).unwrap_or(false);
        if !is_dir {
            continue;
        }
        let sid = entry.file_name().to_string_lossy().into_owned();
        let meta_path = entry.path().join("meta.json");
        let Ok(raw) = fs::read_to_string(&meta_path) else {
            continue;
        };
        let Ok(val) = serde_json::from_str::<Value>(&raw) else {
            continue;
        };
        let cwd = val
            .get("cwd")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        let title = val
            .get("title")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);

        if let Some(ref c) = cwd {
            by_slug
                .entry(to_cursor_workspace_slug(c))
                .or_insert_with(|| c.clone());
            if let Ok(canon) = fs::canonicalize(c) {
                let canon_str = canon.to_string_lossy().into_owned();
                by_slug
                    .entry(to_cursor_workspace_slug(&canon_str))
                    .or_insert_with(|| c.clone());
            }
        }
        if cwd.is_some() || title.is_some() {
            by_session_id.insert(sid, AcpSessionMeta { cwd, title });
        }
    }

    (by_session_id, by_slug)
}

/// Extracts a workspace path from `<project_dir>/repo.json`, if present.
pub fn read_repo_json_cwd(project_dir: &Path) -> Option<String> {
    let raw = fs::read_to_string(project_dir.join("repo.json")).ok()?;
    let val = serde_json::from_str::<Value>(&raw).ok()?;
    for key in ["cwd", "path", "rootPath", "workspace", "workspacePath", "repoPath"] {
        if let Some(s) = val
            .get(key)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            return Some(s.to_owned());
        }
    }
    None
}

/// Decodes a Cursor workspace slug (`Users-admin-www-a2a-bridge`) back into a path,
/// probing existing filesystem directories greedily before falling back to `/` separation.
pub fn decode_workspace_slug(slug: &str) -> String {
    let trimmed = slug.trim().trim_matches('-');
    if trimmed.is_empty() {
        return String::new();
    }

    let parts: Vec<&str> = trimmed.split('-').filter(|s| !s.is_empty()).collect();
    if parts.is_empty() {
        return String::new();
    }

    // Windows drive slug (e.g. `C-Users-alice-repo`)
    if parts[0].len() == 1
        && parts[0].chars().all(|c| c.is_ascii_alphabetic())
        && parts.get(1).is_some_and(|s| s.eq_ignore_ascii_case("users"))
    {
        return format!("{}:\\{}", parts[0], parts[1..].join("\\"));
    }

    // Greedy filesystem-guided decode so hyphenated directory names like `a2a-bridge` stay intact
    // when they exist on disk.
    let mut cur = std::path::PathBuf::from("/");
    let mut i = 0usize;
    let mut matched_any = false;
    while i < parts.len() {
        let mut chosen: Option<(usize, std::path::PathBuf)> = None;
        for end in (i + 1..=parts.len()).rev() {
            let segment = parts[i..end].join("-");
            let candidate = cur.join(&segment);
            if candidate.exists() {
                chosen = Some((end, candidate));
                break;
            }
        }
        if let Some((next_i, next_path)) = chosen {
            cur = next_path;
            i = next_i;
            matched_any = true;
        } else {
            break;
        }
    }

    if matched_any && i == parts.len() {
        return cur.to_string_lossy().into_owned();
    }
    if matched_any {
        for rem in &parts[i..] {
            cur.push(rem);
        }
        return cur.to_string_lossy().into_owned();
    }

    format!("/{}", parts.join("/"))
}

/// Resolves a project directory's `cwd` via `repo.json`, `acp-sessions/*/meta.json`, or slug decode.
pub fn resolve_project_cwd(
    project_dir: &Path,
    project_slug: &str,
    acp_by_slug: &HashMap<String, String>,
) -> String {
    if let Some(cwd) = read_repo_json_cwd(project_dir) {
        return cwd;
    }
    if let Some(cwd) = acp_by_slug.get(project_slug) {
        return cwd.clone();
    }
    decode_workspace_slug(project_slug)
}

/// Converts a `file://` URI (e.g. `file:///Users/admin/My%20Repo`) into a local path string.
pub fn parse_file_uri(uri: &str) -> Option<String> {
    let trimmed = uri.trim();
    let rest = trimmed.strip_prefix("file://")?;
    let path_part = rest.strip_prefix("localhost").unwrap_or(rest);
    let decoded = percent_decode(path_part);
    // On Windows, `file:///C:/foo` -> `/C:/foo` -> `C:/foo`
    let bytes = decoded.as_bytes();
    if bytes.len() >= 3
        && bytes[0] == b'/'
        && bytes[1].is_ascii_alphabetic()
        && bytes[2] == b':'
    {
        return Some(decoded[1..].to_string());
    }
    if decoded.trim().is_empty() {
        None
    } else {
        Some(decoded)
    }
}

fn percent_decode(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let (Some(hi), Some(lo)) = (hex_nibble(bytes[i + 1]), hex_nibble(bytes[i + 2]))
        {
            out.push((hi << 4) | lo);
            i += 3;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn hex_nibble(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

/// One conversational turn aggregated during single-pass parsing (for WorkRecord extraction).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct GrokParsedTurn {
    pub turn_index: i64,
    pub start_time: i64,
    pub end_time: i64,
    pub steps: Vec<WorkRecordStep>,
    pub assistant_texts: Vec<String>,
    pub flock_send_contents: Vec<String>,
}

impl GrokParsedTurn {
    fn new(turn_index: i64, time: i64) -> Self {
        Self {
            turn_index,
            start_time: time,
            end_time: time,
            steps: Vec::new(),
            assistant_texts: Vec::new(),
            flock_send_contents: Vec::new(),
        }
    }

    fn touch_time(&mut self, time: i64) {
        if time <= 0 {
            return;
        }
        if self.start_time == 0 || time < self.start_time {
            self.start_time = time;
        }
        if time > self.end_time {
            self.end_time = time;
        }
    }
}

/// Raw parsed event emitted during single-pass Grok Build JSONL parsing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GrokLogEntryKind {
    User {
        text: String,
    },
    Assistant {
        text: String,
    },
    Tool {
        text: String,
    },
    ToolResult {
        tool_name: Option<String>,
        status: Option<String>,
        output: String,
        is_error: Option<bool>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GrokLogEntry {
    pub seq: i64,
    pub time: i64,
    pub turn: i64,
    pub kind: GrokLogEntryKind,
}

/// Complete single-pass parse of a Grok Build / Cursor JSONL transcript.
#[derive(Debug, Clone, Default)]
pub struct ParsedGrokLog {
    pub session_id: Option<String>,
    pub cwd: String,
    pub title: Option<String>,
    pub created_at: i64,
    pub last_at: i64,
    pub turn_count: i64,
    pub first_user_text: Option<String>,
    pub last_assistant_text: Option<String>,
    pub entries: Vec<GrokLogEntry>,
    pub turns: Vec<GrokParsedTurn>,
}

/// Reads and parses a Grok Build JSONL transcript file.
pub fn parse_grok_log_file(path: &Path) -> Result<ParsedGrokLog, String> {
    let text = fs::read_to_string(path).map_err(|e| format!("read {}: {e}", path.display()))?;
    Ok(parse_grok_jsonl(&text))
}

/// Parses Grok Build / Cursor JSONL transcript text in a single pass.
pub fn parse_grok_jsonl(text: &str) -> ParsedGrokLog {
    let mut session_id: Option<String> = None;
    let mut cwd: Option<String> = None;
    let mut title: Option<String> = None;
    let mut first_at: Option<i64> = None;
    let mut last_at = 0i64;
    let mut turn_seq = 0i64;
    let mut first_user_text: Option<String> = None;
    let mut last_assistant_text: Option<String> = None;
    let mut entries: Vec<GrokLogEntry> = Vec::new();
    let mut turns: Vec<GrokParsedTurn> = Vec::new();
    let mut tool_names: HashMap<String, String> = HashMap::new();

    for (idx, raw_line) in text.split('\n').enumerate() {
        let line = raw_line.trim();
        if line.is_empty() {
            continue;
        }
        let Ok(record) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        if !record.is_object() {
            continue;
        }

        if session_id.is_none()
            && let Some(sid) = string_field(&record, "sessionId")
                .or_else(|| string_field(&record, "session_id"))
                .or_else(|| string_field(&record, "conversationId"))
                .or_else(|| string_field(&record, "conversation_id"))
                .map(str::trim)
                .filter(|s| !s.is_empty())
        {
            session_id = Some(sid.to_owned());
        }
        if cwd.is_none()
            && let Some(dir) = string_field(&record, "cwd")
                .map(str::trim)
                .filter(|s| !s.is_empty())
        {
            cwd = Some(dir.to_owned());
        }
        if title.is_none()
            && let Some(t) = string_field(&record, "title")
                .or_else(|| string_field(&record, "name"))
                .or_else(|| string_field(&record, "summary"))
                .map(str::trim)
                .filter(|s| !s.is_empty())
        {
            title = Some(t.to_owned());
        }

        let time = extract_record_time(&record);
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

        let role_or_type = string_field(&record, "role")
            .or_else(|| string_field(&record, "type"))
            .unwrap_or("");

        match role_or_type {
            "turn_ended" => {
                if let Some(turn) = turns.last_mut() {
                    turn.touch_time(event_time);
                }
            }
            "user" => {
                if record.get("isMeta").and_then(Value::as_bool) == Some(true) {
                    continue;
                }
                let Some(content) = record
                    .get("message")
                    .and_then(|m| m.get("content"))
                    .or_else(|| record.get("content"))
                else {
                    continue;
                };

                if let Some(blocks) = content.as_array() {
                    for block in blocks {
                        if string_field(block, "type") == Some("tool_result") {
                            if turns.is_empty() {
                                turn_seq = 1;
                                turns.push(GrokParsedTurn::new(1, event_time));
                            }
                            let turn = turns.last_mut().expect("turns non-empty");
                            turn.touch_time(event_time);
                            let call_id = string_field(block, "tool_use_id")
                                .or_else(|| string_field(block, "call_id"))
                                .map(str::to_owned);
                            let tool_name = string_field(block, "name")
                                .or_else(|| string_field(block, "toolName"))
                                .map(str::to_owned)
                                .or_else(|| {
                                    call_id
                                        .as_ref()
                                        .and_then(|cid| tool_names.get(cid).cloned())
                                });
                            let output = argument_text(block.get("content").or_else(|| block.get("result")));
                            let is_err = block.get("is_error").and_then(Value::as_bool);
                            if !output.trim().is_empty() || is_err == Some(true) {
                                turn.steps.push(WorkRecordStep {
                                    seq,
                                    time: event_time,
                                    kind: WorkStepKind::ToolResult,
                                    text: None,
                                    call_id,
                                    tool_name: tool_name.clone(),
                                    tool_input: None,
                                    tool_output: Some(output.clone()),
                                    is_error: is_err,
                                });
                            }
                            if !output.trim().is_empty() {
                                entries.push(GrokLogEntry {
                                    seq,
                                    time: event_time,
                                    turn: turn.turn_index,
                                    kind: GrokLogEntryKind::ToolResult {
                                        tool_name,
                                        status: None,
                                        output,
                                        is_error: is_err,
                                    },
                                });
                            }
                        }
                    }
                }

                let user_text = extract_user_text(content);
                let clean = clean_user_text(&user_text);
                if !clean.is_empty() {
                    turn_seq += 1;
                    turns.push(GrokParsedTurn::new(turn_seq, event_time));
                    if first_user_text.is_none() {
                        first_user_text = Some(clean.clone());
                    }
                    entries.push(GrokLogEntry {
                        seq,
                        time: event_time,
                        turn: turn_seq,
                        kind: GrokLogEntryKind::User { text: clean },
                    });
                }
            }
            "assistant" => {
                let Some(content) = record
                    .get("message")
                    .and_then(|m| m.get("content"))
                    .or_else(|| record.get("content"))
                else {
                    continue;
                };

                if turns.is_empty() {
                    turn_seq = 1;
                    turns.push(GrokParsedTurn::new(1, event_time));
                }
                let turn = turns.last_mut().expect("turns non-empty");
                turn.touch_time(event_time);
                let current_turn_idx = turn.turn_index;

                if let Some(plain) = content.as_str() {
                    let trimmed = plain.trim();
                    if !trimmed.is_empty() {
                        last_assistant_text = Some(trimmed.to_owned());
                        turn.assistant_texts.push(trimmed.to_owned());
                        turn.steps.push(WorkRecordStep {
                            seq,
                            time: event_time,
                            kind: WorkStepKind::Text,
                            text: Some(trimmed.to_owned()),
                            call_id: None,
                            tool_name: None,
                            tool_input: None,
                            tool_output: None,
                            is_error: None,
                        });
                        entries.push(GrokLogEntry {
                            seq,
                            time: event_time,
                            turn: current_turn_idx,
                            kind: GrokLogEntryKind::Assistant {
                                text: trimmed.to_owned(),
                            },
                        });
                    }
                    continue;
                }

                let Some(blocks) = content.as_array() else {
                    continue;
                };

                for block in blocks {
                    match string_field(block, "type").unwrap_or("") {
                        "thinking" => {
                            if let Some(t) = string_field(block, "thinking")
                                .or_else(|| string_field(block, "text"))
                                && !t.trim().is_empty()
                            {
                                turn.steps.push(WorkRecordStep {
                                    seq,
                                    time: event_time,
                                    kind: WorkStepKind::Thinking,
                                    text: Some(t.to_owned()),
                                    call_id: None,
                                    tool_name: None,
                                    tool_input: None,
                                    tool_output: None,
                                    is_error: None,
                                });
                            }
                        }
                        "text" => {
                            if let Some(t) = string_field(block, "text")
                                && !t.trim().is_empty()
                            {
                                last_assistant_text = Some(t.to_owned());
                                turn.assistant_texts.push(t.to_owned());
                                turn.steps.push(WorkRecordStep {
                                    seq,
                                    time: event_time,
                                    kind: WorkStepKind::Text,
                                    text: Some(t.to_owned()),
                                    call_id: None,
                                    tool_name: None,
                                    tool_input: None,
                                    tool_output: None,
                                    is_error: None,
                                });
                                entries.push(GrokLogEntry {
                                    seq,
                                    time: event_time,
                                    turn: current_turn_idx,
                                    kind: GrokLogEntryKind::Assistant { text: t.to_owned() },
                                });
                            }
                        }
                        "tool_use" => {
                            let name = string_field(block, "name")
                                .or_else(|| string_field(block, "toolName"))
                                .unwrap_or("tool")
                                .to_owned();
                            let call_id = string_field(block, "id")
                                .or_else(|| string_field(block, "call_id"))
                                .map(str::to_owned);
                            if let Some(ref cid) = call_id {
                                tool_names.insert(cid.clone(), name.clone());
                            }
                            let input_val = block.get("input").or_else(|| block.get("args"));
                            let args = argument_text(input_val);
                            if name.contains("flock_send")
                                && let Some(content) = extract_flock_send_content(input_val)
                            {
                                turn.flock_send_contents.push(content);
                            }
                            let tool_text = if args.is_empty() {
                                name.clone()
                            } else {
                                format!("{name} {args}")
                            };
                            if !tool_text.trim().is_empty() {
                                entries.push(GrokLogEntry {
                                    seq,
                                    time: event_time,
                                    turn: current_turn_idx,
                                    kind: GrokLogEntryKind::Tool { text: tool_text },
                                });
                            }
                            turn.steps.push(WorkRecordStep {
                                seq,
                                time: event_time,
                                kind: WorkStepKind::ToolCall,
                                text: None,
                                call_id,
                                tool_name: Some(name),
                                tool_input: (!args.trim().is_empty()).then_some(args),
                                tool_output: None,
                                is_error: None,
                            });
                        }
                        "tool_result" => {
                            let call_id = string_field(block, "tool_use_id")
                                .or_else(|| string_field(block, "call_id"))
                                .map(str::to_owned);
                            let tool_name = string_field(block, "name")
                                .or_else(|| string_field(block, "toolName"))
                                .map(str::to_owned)
                                .or_else(|| {
                                    call_id
                                        .as_ref()
                                        .and_then(|cid| tool_names.get(cid).cloned())
                                });
                            let output =
                                argument_text(block.get("content").or_else(|| block.get("result")));
                            let is_err = block.get("is_error").and_then(Value::as_bool);
                            if !output.trim().is_empty() || is_err == Some(true) {
                                turn.steps.push(WorkRecordStep {
                                    seq,
                                    time: event_time,
                                    kind: WorkStepKind::ToolResult,
                                    text: None,
                                    call_id,
                                    tool_name: tool_name.clone(),
                                    tool_input: None,
                                    tool_output: Some(output.clone()),
                                    is_error: is_err,
                                });
                            }
                            if !output.trim().is_empty() {
                                entries.push(GrokLogEntry {
                                    seq,
                                    time: event_time,
                                    turn: current_turn_idx,
                                    kind: GrokLogEntryKind::ToolResult {
                                        tool_name,
                                        status: None,
                                        output,
                                        is_error: is_err,
                                    },
                                });
                            }
                        }
                        _ => {}
                    }
                }
            }
            "thinking" => {
                if let Some(t) = string_field(&record, "text")
                    .or_else(|| string_field(&record, "thinking"))
                    && !t.trim().is_empty()
                {
                    if turns.is_empty() {
                        turn_seq = 1;
                        turns.push(GrokParsedTurn::new(1, event_time));
                    }
                    let turn = turns.last_mut().expect("turns non-empty");
                    turn.touch_time(event_time);
                    turn.steps.push(WorkRecordStep {
                        seq,
                        time: event_time,
                        kind: WorkStepKind::Thinking,
                        text: Some(t.to_owned()),
                        call_id: None,
                        tool_name: None,
                        tool_input: None,
                        tool_output: None,
                        is_error: None,
                    });
                }
            }
            _ => {}
        }
    }

    let created_at = first_at.unwrap_or(0);
    let final_last_at = last_at.max(created_at);

    ParsedGrokLog {
        session_id,
        cwd: cwd.unwrap_or_default(),
        title,
        created_at,
        last_at: final_last_at,
        turn_count: turn_seq,
        first_user_text,
        last_assistant_text,
        entries,
        turns,
    }
}

/// Converts [`ParsedGrokLog`] into a normalized SessionGraph [`ParsedSession`].
pub fn to_parsed_session(
    parsed: &ParsedGrokLog,
    fallback_id: &str,
    workspace_fallback: &str,
    title_fallback: Option<&str>,
    mtime_ms: i64,
    limits: &ParseLimits,
) -> ParsedSession {
    let id = parsed
        .session_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(fallback_id)
        .to_owned();

    let created_at = if parsed.created_at > 0 {
        parsed.created_at
    } else {
        mtime_ms.max(0)
    };
    let last_at = parsed.last_at.max(created_at).max(mtime_ms.max(0));

    let cwd = if !parsed.cwd.trim().is_empty() {
        parsed.cwd.clone()
    } else {
        workspace_fallback.to_owned()
    };

    let title = parsed
        .title
        .as_deref()
        .map(str::trim)
        .filter(|t| !t.is_empty())
        .map(str::to_owned)
        .or_else(|| {
            title_fallback
                .map(str::trim)
                .filter(|t| !t.is_empty())
                .map(str::to_owned)
        })
        .or_else(|| {
            parsed
                .first_user_text
                .as_deref()
                .and_then(fallback_title_from_text)
        });

    let mut entries = Vec::with_capacity(parsed.entries.len() + 1);
    for e in &parsed.entries {
        match &e.kind {
            GrokLogEntryKind::User { text } => {
                push_entry(
                    &mut entries,
                    "user",
                    text,
                    e.seq,
                    e.time,
                    Some(e.turn),
                    limits.max_entry_chars,
                );
            }
            GrokLogEntryKind::Assistant { text } => {
                push_entry(
                    &mut entries,
                    "assistant",
                    text,
                    e.seq,
                    e.time,
                    Some(e.turn),
                    limits.max_entry_chars,
                );
            }
            GrokLogEntryKind::Tool { text } => {
                push_entry(
                    &mut entries,
                    "tool",
                    text,
                    e.seq,
                    e.time,
                    Some(e.turn),
                    limits.tool_call_chars,
                );
            }
            GrokLogEntryKind::ToolResult {
                tool_name,
                status,
                output,
                is_error,
            } => {
                let text = format_tool_result_text(
                    tool_name.as_deref(),
                    status.as_deref(),
                    *is_error,
                    output,
                );
                if !text.is_empty() {
                    push_entry(
                        &mut entries,
                        "tool_result",
                        &text,
                        e.seq,
                        e.time,
                        Some(e.turn),
                        limits.tool_call_chars,
                    );
                }
            }
        }
    }

    if let Some(ref t) = title
        && !t.trim().is_empty()
    {
        push_entry(
            &mut entries,
            "title",
            t,
            0,
            last_at,
            None,
            limits.max_entry_chars,
        );
    }

    ParsedSession {
        id,
        cwd,
        created_at,
        last_at,
        title,
        parent_session: None,
        origin: Some(GROK_PEER_ID.to_owned()),
        agent_preset: None,
        turns: parsed.turn_count,
        entries,
    }
}

// ============================================================================
// Secondary Read-Only GUI `state.vscdb` Extraction
// ============================================================================

/// Composer metadata extracted from `workspaceStorage/*/workspace.json` + `state.vscdb`.
#[derive(Debug, Clone, Default)]
pub struct WorkspaceComposerMeta {
    pub composer_id: String,
    pub cwd: String,
    pub workspace_dir_name: String,
    pub db_path: std::path::PathBuf,
    pub title: Option<String>,
    pub created_at: i64,
    pub last_updated_at: i64,
}

/// Opens a SQLite DB strictly read-only (`SQLITE_OPEN_READ_ONLY`), returning `None` if
/// missing, locked, encrypted, or corrupt.
pub fn open_sqlite_read_only(db_path: &Path) -> Option<Connection> {
    if !db_path.is_file() {
        return None;
    }
    let conn = Connection::open_with_flags(
        db_path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .ok()?;
    let _ = conn.busy_timeout(Duration::from_millis(50));
    // Probe schema readability so encrypted/corrupt DBs fail fast and get skipped.
    let ok = conn
        .query_row(
            "SELECT count(*) FROM sqlite_master WHERE type='table'",
            [],
            |row| row.get::<_, i64>(0),
        )
        .is_ok();
    ok.then_some(conn)
}

fn sqlite_table_exists(conn: &Connection, table_name: &str) -> bool {
    conn.query_row(
        "SELECT 1 FROM sqlite_master WHERE type='table' AND name=?1 LIMIT 1",
        [table_name],
        |_| Ok(()),
    )
    .is_ok()
}

fn value_ref_to_string(v: ValueRef<'_>) -> Option<String> {
    match v {
        ValueRef::Text(b) => Some(String::from_utf8_lossy(b).into_owned()),
        ValueRef::Blob(b) => std::str::from_utf8(b).ok().map(str::to_owned),
        _ => None,
    }
}

/// Scans `Cursor/User/workspaceStorage/*/workspace.json` + `state.vscdb` (`ItemTable` key
/// `composer.composerData`) strictly read-only, skipping any missing/locked/encrypted DBs.
pub fn scan_workspace_storage_composers(
    user_data_dir: &Path,
) -> HashMap<String, WorkspaceComposerMeta> {
    let mut map = HashMap::new();
    let ws_root = user_data_dir.join("User").join("workspaceStorage");
    let Ok(entries) = fs::read_dir(&ws_root) else {
        return map;
    };

    for entry in entries.flatten() {
        if !entry.file_type().map(|t| t.is_dir()).unwrap_or(false) {
            continue;
        }
        let ws_dir = entry.path();
        let ws_name = entry.file_name().to_string_lossy().into_owned();
        let ws_json_path = ws_dir.join("workspace.json");
        let cwd = fs::read_to_string(&ws_json_path)
            .ok()
            .and_then(|raw| serde_json::from_str::<Value>(&raw).ok())
            .and_then(|val| {
                val.get("folder")
                    .or_else(|| val.get("workspace"))
                    .and_then(Value::as_str)
                    .and_then(parse_file_uri)
            })
            .unwrap_or_default();

        let db_path = ws_dir.join("state.vscdb");
        let Some(conn) = open_sqlite_read_only(&db_path) else {
            continue;
        };
        if !sqlite_table_exists(&conn, "ItemTable") {
            continue;
        }
        let Ok(raw_composer_data) = conn.query_row(
            "SELECT value FROM ItemTable WHERE key = 'composer.composerData' LIMIT 1",
            [],
            |row| value_ref_to_string(row.get_ref(0)?).ok_or(rusqlite::Error::InvalidQuery),
        ) else {
            continue;
        };
        let Ok(val) = serde_json::from_str::<Value>(&raw_composer_data) else {
            continue;
        };
        let Some(composers) = val.get("allComposers").and_then(Value::as_array) else {
            continue;
        };

        for comp in composers {
            let Some(cid) = comp
                .get("composerId")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
            else {
                continue;
            };
            let title = comp
                .get("name")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned);
            let created_at = comp
                .get("createdAt")
                .and_then(parse_any_timestamp_ms)
                .unwrap_or(0);
            let last_updated_at = comp
                .get("lastUpdatedAt")
                .and_then(parse_any_timestamp_ms)
                .unwrap_or(created_at);

            map.entry(cid.to_owned())
                .and_modify(|existing: &mut WorkspaceComposerMeta| {
                    if last_updated_at >= existing.last_updated_at {
                        if !cwd.is_empty() {
                            existing.cwd = cwd.clone();
                        }
                        if title.is_some() {
                            existing.title = title.clone();
                        }
                        existing.last_updated_at = last_updated_at;
                    }
                })
                .or_insert_with(|| WorkspaceComposerMeta {
                    composer_id: cid.to_owned(),
                    cwd: cwd.clone(),
                    workspace_dir_name: ws_name.clone(),
                    db_path: db_path.clone(),
                    title,
                    created_at,
                    last_updated_at,
                });
        }
    }

    map
}

/// Extracted GUI composer record from `globalStorage/state.vscdb` (`cursorDiskKV`).
pub struct GlobalComposerSession {
    pub parsed_log: ParsedGrokLog,
    pub parsed_session: ParsedSession,
    pub payload_bytes: usize,
}

/// Checks strictly read-only whether `globalStorage/state.vscdb` contains `composerData:<session_id>`.
pub fn global_vscdb_has_composer(db_path: &Path, session_id: &str) -> bool {
    let Some(conn) = open_sqlite_read_only(db_path) else {
        return false;
    };
    if !sqlite_table_exists(&conn, "cursorDiskKV") {
        return false;
    }
    let key = format!("composerData:{session_id}");
    conn.query_row(
        "SELECT 1 FROM cursorDiskKV WHERE key = ?1 LIMIT 1",
        [&key],
        |_| Ok(()),
    )
    .is_ok()
}

/// Reads all non-deduplicated composers from `globalStorage/state.vscdb` (`cursorDiskKV`)
/// strictly read-only, skipping missing/locked/encrypted DBs and any IDs in `skip_ids`.
pub fn scan_global_vscdb_composers(
    db_path: &Path,
    ws_meta: &HashMap<String, WorkspaceComposerMeta>,
    skip_ids: &HashSet<String>,
    limits: &ParseLimits,
) -> Vec<GlobalComposerSession> {
    let Some(conn) = open_sqlite_read_only(db_path) else {
        return Vec::new();
    };
    if !sqlite_table_exists(&conn, "cursorDiskKV") {
        return Vec::new();
    }

    let Ok(mut stmt) =
        conn.prepare("SELECT key, value FROM cursorDiskKV WHERE key LIKE 'composerData:%'")
    else {
        return Vec::new();
    };
    let Ok(rows) = stmt.query_map([], |row| {
        let key: String = row.get(0)?;
        let val = value_ref_to_string(row.get_ref(1)?).unwrap_or_default();
        Ok((key, val))
    }) else {
        return Vec::new();
    };

    let mut out = Vec::new();
    for (key, raw_val) in rows.flatten() {
        let Some(cid_from_key) = key.strip_prefix("composerData:") else {
            continue;
        };
        let Ok(comp_val) = serde_json::from_str::<Value>(&raw_val) else {
            continue;
        };
        let cid = comp_val
            .get("composerId")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(cid_from_key)
            .to_owned();

        if skip_ids.contains(&cid) {
            continue;
        }

        if let Some(session) = build_global_composer_session(
            &conn,
            &cid,
            &comp_val,
            raw_val.len(),
            ws_meta.get(&cid),
            limits,
        ) {
            out.push(session);
        }
    }

    out
}

/// Reads one raw event from `globalStorage/state.vscdb` (`cursorDiskKV`) strictly read-only.
/// `seq == 0` returns `composerData:<composer_id>`; `seq >= 1` returns the 1-based ordered bubble.
pub fn read_global_vscdb_raw_event(
    db_path: &Path,
    composer_id: &str,
    seq: i64,
) -> Result<Option<Value>, String> {
    if seq < 0 {
        return Ok(None);
    }
    let Some(conn) = open_sqlite_read_only(db_path) else {
        return Ok(None);
    };
    if !sqlite_table_exists(&conn, "cursorDiskKV") {
        return Ok(None);
    }
    let key = format!("composerData:{composer_id}");
    let Ok(raw_val) = conn.query_row(
        "SELECT value FROM cursorDiskKV WHERE key = ?1 LIMIT 1",
        [&key],
        |row| value_ref_to_string(row.get_ref(0)?).ok_or(rusqlite::Error::InvalidQuery),
    ) else {
        return Ok(None);
    };
    let Ok(comp_val) = serde_json::from_str::<Value>(&raw_val) else {
        return Ok(None);
    };
    let last_at = comp_val
        .get("lastUpdatedAt")
        .or_else(|| comp_val.get("createdAt"))
        .and_then(parse_any_timestamp_ms)
        .unwrap_or(0);
    if seq == 0 {
        return Ok(Some(serde_json::json!({
            "seq": 0,
            "time": last_at,
            "type": "composer_data",
            "data": comp_val,
        })));
    }

    let prefix_pattern = format!("bubbleId:{composer_id}:%");
    let mut bubble_by_id: HashMap<String, Value> = HashMap::new();
    let bubble_prefix = format!("bubbleId:{composer_id}:");
    if let Ok(mut bstmt) = conn.prepare("SELECT key, value FROM cursorDiskKV WHERE key LIKE ?1")
        && let Ok(brows) = bstmt.query_map([&prefix_pattern], |row| {
            let k: String = row.get(0)?;
            let v = value_ref_to_string(row.get_ref(1)?).unwrap_or_default();
            Ok((k, v))
        })
    {
        for (k, raw_b) in brows.flatten() {
            let Some(bid) = k.strip_prefix(&bubble_prefix) else {
                continue;
            };
            if let Ok(bval) = serde_json::from_str::<Value>(&raw_b) {
                bubble_by_id.insert(bid.to_owned(), bval);
            }
        }
    }

    let mut ordered_bubbles: Vec<Value> = Vec::new();
    if let Some(headers) = comp_val
        .get("fullConversationHeadersOnly")
        .and_then(Value::as_array)
    {
        for h in headers {
            if let Some(bid) = h.get("bubbleId").and_then(Value::as_str)
                && let Some(item) = bubble_by_id.remove(bid)
            {
                ordered_bubbles.push(item);
            }
        }
    }
    if !bubble_by_id.is_empty() {
        let mut rest: Vec<(String, Value)> = bubble_by_id.into_iter().collect();
        rest.sort_by(|(ka, va), (kb, vb)| {
            let ta = va
                .get("createdAt")
                .and_then(parse_any_timestamp_ms)
                .unwrap_or(0);
            let tb = vb
                .get("createdAt")
                .and_then(parse_any_timestamp_ms)
                .unwrap_or(0);
            ta.cmp(&tb).then_with(|| ka.cmp(kb))
        });
        for (_, item) in rest {
            ordered_bubbles.push(item);
        }
    }

    let idx = (seq - 1) as usize;
    let Some(bval) = ordered_bubbles.into_iter().nth(idx) else {
        return Ok(None);
    };
    let btime = bval
        .get("createdAt")
        .and_then(parse_any_timestamp_ms)
        .unwrap_or(last_at);
    let btype = match bval.get("type").and_then(Value::as_i64).unwrap_or(0) {
        1 => "user",
        2 => "assistant",
        _ => "bubble",
    };
    Ok(Some(serde_json::json!({
        "seq": seq,
        "time": btime,
        "type": btype,
        "data": bval,
    })))
}

/// Reads composer metadata from `workspaceStorage/<ws>/state.vscdb` (`ItemTable`) strictly read-only.
pub fn read_workspace_vscdb_raw_event(
    db_path: &Path,
    composer_id: &str,
    seq: i64,
) -> Result<Option<Value>, String> {
    if seq != 0 {
        return Ok(None);
    }
    let Some(conn) = open_sqlite_read_only(db_path) else {
        return Ok(None);
    };
    if !sqlite_table_exists(&conn, "ItemTable") {
        return Ok(None);
    }
    let Ok(raw_composer_data) = conn.query_row(
        "SELECT value FROM ItemTable WHERE key = 'composer.composerData' LIMIT 1",
        [],
        |row| value_ref_to_string(row.get_ref(0)?).ok_or(rusqlite::Error::InvalidQuery),
    ) else {
        return Ok(None);
    };
    let Ok(val) = serde_json::from_str::<Value>(&raw_composer_data) else {
        return Ok(None);
    };
    let Some(composers) = val.get("allComposers").and_then(Value::as_array) else {
        return Ok(None);
    };
    let Some(comp) = composers.iter().find(|c| {
        c.get("composerId")
            .and_then(Value::as_str)
            .is_some_and(|s| s.trim() == composer_id)
    }) else {
        return Ok(None);
    };
    let ts = comp
        .get("lastUpdatedAt")
        .or_else(|| comp.get("createdAt"))
        .and_then(parse_any_timestamp_ms)
        .unwrap_or(0);
    Ok(Some(serde_json::json!({
        "seq": 0,
        "time": ts,
        "type": "composer_meta",
        "data": comp,
    })))
}

/// Reads a single composer from `globalStorage/state.vscdb` strictly read-only (for WorkRecord).
pub fn read_global_vscdb_composer_log(db_path: &Path, session_id: &str) -> Result<ParsedGrokLog, String> {
    let conn = open_sqlite_read_only(db_path)
        .ok_or_else(|| format!("unable to open {} read-only", db_path.display()))?;
    if !sqlite_table_exists(&conn, "cursorDiskKV") {
        return Err(format!("cursorDiskKV table missing in {}", db_path.display()));
    }
    let key = format!("composerData:{session_id}");
    let raw_val: String = conn
        .query_row(
            "SELECT value FROM cursorDiskKV WHERE key = ?1 LIMIT 1",
            [&key],
            |row| value_ref_to_string(row.get_ref(0)?).ok_or(rusqlite::Error::InvalidQuery),
        )
        .map_err(|e| format!("composerData:{session_id} not found: {e}"))?;
    let comp_val: Value =
        serde_json::from_str(&raw_val).map_err(|e| format!("invalid composerData JSON: {e}"))?;
    let limits = ParseLimits {
        max_entry_chars: flock_sessiongraph::DEFAULT_MAX_ENTRY_CHARS,
        tool_call_chars: flock_sessiongraph::DEFAULT_TOOL_CALL_CHARS,
    };
    let session = build_global_composer_session(
        &conn,
        session_id,
        &comp_val,
        raw_val.len(),
        None,
        &limits,
    )
    .ok_or_else(|| format!("failed to parse composerData:{session_id}"))?;
    Ok(session.parsed_log)
}

fn build_global_composer_session(
    conn: &Connection,
    composer_id: &str,
    comp_val: &Value,
    composer_bytes: usize,
    ws_meta: Option<&WorkspaceComposerMeta>,
    limits: &ParseLimits,
) -> Option<GlobalComposerSession> {
    let title = comp_val
        .get("name")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .or_else(|| ws_meta.and_then(|m| m.title.clone()));

    let mut created_at = comp_val
        .get("createdAt")
        .and_then(parse_any_timestamp_ms)
        .or_else(|| ws_meta.map(|m| m.created_at))
        .unwrap_or(0);
    let mut last_at = comp_val
        .get("lastUpdatedAt")
        .and_then(parse_any_timestamp_ms)
        .or_else(|| ws_meta.map(|m| m.last_updated_at))
        .unwrap_or(created_at);

    let cwd = ws_meta
        .map(|m| m.cwd.clone())
        .filter(|c| !c.trim().is_empty())
        .unwrap_or_default();

    // Load all bubbles for this composer (`bubbleId:<composer_id>:<bubbleId>`).
    let prefix_pattern = format!("bubbleId:{composer_id}:%");
    let mut bubble_by_id: HashMap<String, (Value, usize)> = HashMap::new();
    let mut ordered_keys: Vec<String> = Vec::new();
    if let Ok(mut bstmt) = conn.prepare("SELECT key, value FROM cursorDiskKV WHERE key LIKE ?1")
        && let Ok(brows) = bstmt.query_map([&prefix_pattern], |row| {
            let k: String = row.get(0)?;
            let v = value_ref_to_string(row.get_ref(1)?).unwrap_or_default();
            Ok((k, v))
        })
    {
        for (k, raw_b) in brows.flatten() {
            let Some(bid) = k.strip_prefix(&format!("bubbleId:{composer_id}:")) else {
                continue;
            };
            if let Ok(bval) = serde_json::from_str::<Value>(&raw_b) {
                ordered_keys.push(bid.to_owned());
                bubble_by_id.insert(bid.to_owned(), (bval, raw_b.len()));
            }
        }
    }

    // Order bubbles by `fullConversationHeadersOnly` when present, otherwise by createdAt/key.
    let mut ordered_bubbles: Vec<(Value, usize)> = Vec::new();
    if let Some(headers) = comp_val
        .get("fullConversationHeadersOnly")
        .and_then(Value::as_array)
    {
        for h in headers {
            if let Some(bid) = h.get("bubbleId").and_then(Value::as_str)
                && let Some(item) = bubble_by_id.remove(bid)
            {
                ordered_bubbles.push(item);
            }
        }
    }
    if !bubble_by_id.is_empty() {
        let mut rest: Vec<(String, (Value, usize))> = bubble_by_id.into_iter().collect();
        rest.sort_by(|(ka, (va, _)), (kb, (vb, _))| {
            let ta = va.get("createdAt").and_then(parse_any_timestamp_ms).unwrap_or(0);
            let tb = vb.get("createdAt").and_then(parse_any_timestamp_ms).unwrap_or(0);
            ta.cmp(&tb).then_with(|| ka.cmp(kb))
        });
        for (_, item) in rest {
            ordered_bubbles.push(item);
        }
    }

    let mut payload_bytes = composer_bytes;
    let mut entries: Vec<GrokLogEntry> = Vec::new();
    let mut turns: Vec<GrokParsedTurn> = Vec::new();
    let mut turn_seq = 0i64;
    let mut first_user_text: Option<String> = None;
    let mut last_assistant_text: Option<String> = None;

    for (idx, (bval, blen)) in ordered_bubbles.iter().enumerate() {
        payload_bytes = payload_bytes.saturating_add(*blen);
        let seq = (idx + 1) as i64;
        let btime = bval
            .get("createdAt")
            .and_then(parse_any_timestamp_ms)
            .unwrap_or(last_at);
        if btime > 0 {
            if created_at == 0 || btime < created_at {
                created_at = btime;
            }
            if btime > last_at {
                last_at = btime;
            }
        }

        let btype = bval.get("type").and_then(Value::as_i64).unwrap_or(0);
        if btype == 1 {
            // User bubble
            if let Some(raw_text) = bval.get("text").and_then(Value::as_str) {
                let clean = clean_user_text(raw_text);
                if !clean.is_empty() {
                    turn_seq += 1;
                    turns.push(GrokParsedTurn::new(turn_seq, btime));
                    if first_user_text.is_none() {
                        first_user_text = Some(clean.clone());
                    }
                    entries.push(GrokLogEntry {
                        seq,
                        time: btime,
                        turn: turn_seq,
                        kind: GrokLogEntryKind::User { text: clean },
                    });
                }
            }
        } else if btype == 2 {
            // Assistant bubble
            if turns.is_empty() {
                turn_seq = 1;
                turns.push(GrokParsedTurn::new(1, btime));
            }
            let turn = turns.last_mut().expect("turns non-empty");
            turn.touch_time(btime);
            let current_turn = turn.turn_index;

            if let Some(think_text) = bval
                .get("thinking")
                .and_then(|t| t.as_str().or_else(|| t.get("text").and_then(Value::as_str)))
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                turn.steps.push(WorkRecordStep {
                    seq,
                    time: btime,
                    kind: WorkStepKind::Thinking,
                    text: Some(think_text.to_owned()),
                    call_id: None,
                    tool_name: None,
                    tool_input: None,
                    tool_output: None,
                    is_error: None,
                });
            }

            if let Some(tfd) = bval.get("toolFormerData").filter(|v| v.is_object()) {
                let name = tfd
                    .get("name")
                    .or_else(|| tfd.get("toolName"))
                    .and_then(Value::as_str)
                    .unwrap_or("tool")
                    .to_owned();
                let call_id = tfd
                    .get("toolCallId")
                    .or_else(|| tfd.get("id"))
                    .and_then(Value::as_str)
                    .map(str::to_owned);
                let input_val = tfd.get("rawArgs").or_else(|| tfd.get("params"));
                let args = argument_text(input_val);
                if name.contains("flock_send")
                    && let Some(content) = extract_flock_send_content(input_val)
                {
                    turn.flock_send_contents.push(content);
                }
                let tool_text = if args.is_empty() {
                    name.clone()
                } else {
                    format!("{name} {args}")
                };
                if !tool_text.trim().is_empty() {
                    entries.push(GrokLogEntry {
                        seq,
                        time: btime,
                        turn: current_turn,
                        kind: GrokLogEntryKind::Tool { text: tool_text },
                    });
                }
                turn.steps.push(WorkRecordStep {
                    seq,
                    time: btime,
                    kind: WorkStepKind::ToolCall,
                    text: None,
                    call_id: call_id.clone(),
                    tool_name: Some(name.clone()),
                    tool_input: (!args.trim().is_empty()).then_some(args),
                    tool_output: None,
                    is_error: None,
                });
                if let Some(res_val) = tfd.get("result") {
                    let output = argument_text(Some(res_val));
                    let status = tfd
                        .get("status")
                        .and_then(Value::as_str)
                        .map(str::to_owned);
                    let is_err = status
                        .as_deref()
                        .map(|s| s.eq_ignore_ascii_case("error") || s.eq_ignore_ascii_case("failed"));
                    if !output.trim().is_empty() || is_err == Some(true) {
                        turn.steps.push(WorkRecordStep {
                            seq,
                            time: btime,
                            kind: WorkStepKind::ToolResult,
                            text: None,
                            call_id,
                            tool_name: Some(name.clone()),
                            tool_input: None,
                            tool_output: Some(output.clone()),
                            is_error: is_err,
                        });
                    }
                    if !output.trim().is_empty() {
                        entries.push(GrokLogEntry {
                            seq,
                            time: btime,
                            turn: current_turn,
                            kind: GrokLogEntryKind::ToolResult {
                                tool_name: Some(name),
                                status,
                                output,
                                is_error: is_err,
                            },
                        });
                    }
                }
            }

            if let Some(text) = bval
                .get("text")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                last_assistant_text = Some(text.to_owned());
                turn.assistant_texts.push(text.to_owned());
                turn.steps.push(WorkRecordStep {
                    seq,
                    time: btime,
                    kind: WorkStepKind::Text,
                    text: Some(text.to_owned()),
                    call_id: None,
                    tool_name: None,
                    tool_input: None,
                    tool_output: None,
                    is_error: None,
                });
                entries.push(GrokLogEntry {
                    seq,
                    time: btime,
                    turn: current_turn,
                    kind: GrokLogEntryKind::Assistant {
                        text: text.to_owned(),
                    },
                });
            }
        }
    }

    let parsed_log = ParsedGrokLog {
        session_id: Some(composer_id.to_owned()),
        cwd: cwd.clone(),
        title: title.clone(),
        created_at,
        last_at: last_at.max(created_at),
        turn_count: turn_seq,
        first_user_text,
        last_assistant_text,
        entries,
        turns,
    };

    let parsed_session = to_parsed_session(
        &parsed_log,
        composer_id,
        &cwd,
        title.as_deref(),
        last_at.max(created_at),
        limits,
    );

    Some(GlobalComposerSession {
        parsed_log,
        parsed_session,
        payload_bytes,
    })
}

// ============================================================================
// WorkRecord Extraction
// ============================================================================

/// Extracts a per-turn [`WorkRecordResult`] directly from a Grok Build JSONL transcript
/// or read-only `state.vscdb`.
pub fn extract_work_record_from_grok_log(
    source_path: &Path,
    req: &WorkRecordRequest,
) -> flock_sessiongraph::Result<Option<WorkRecordResult>> {
    let parsed_res = if source_path
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("vscdb"))
    {
        read_global_vscdb_composer_log(source_path, req.session_id.trim())
    } else {
        parse_grok_log_file(source_path)
    };

    let parsed = match parsed_res {
        Ok(p) => p,
        Err(reason) => {
            return Ok(Some(WorkRecordResult {
                available: false,
                source: Some(GROK_PEER_ID.to_owned()),
                session_id: Some(req.session_id.clone()),
                turn: None,
                steps: Vec::new(),
                note: Some(reason),
            }));
        }
    };

    if parsed.turns.is_empty() {
        return Ok(Some(WorkRecordResult {
            available: false,
            source: Some(GROK_PEER_ID.to_owned()),
            session_id: Some(req.session_id.clone()),
            turn: None,
            steps: Vec::new(),
            note: Some("No model work steps recorded in Grok Build log".to_owned()),
        }));
    }

    let target_ms = req.target_time_ms.map(normalize_epoch_ms);
    let max_steps = req.max_steps.unwrap_or(DEFAULT_MAX_WORK_STEPS).max(1);
    let selected = select_matching_turn(&parsed.turns, target_ms, req.message_content.as_deref());

    let Some(turn) = selected else {
        return Ok(Some(WorkRecordResult {
            available: false,
            source: Some(GROK_PEER_ID.to_owned()),
            session_id: Some(req.session_id.clone()),
            turn: None,
            steps: Vec::new(),
            note: Some("No matching turn with thinking or tool steps found".to_owned()),
        }));
    };

    let steps: Vec<WorkRecordStep> = turn
        .steps
        .iter()
        .take(max_steps)
        .cloned()
        .map(clip_step)
        .collect();
    let available = !steps.is_empty();

    Ok(Some(WorkRecordResult {
        available,
        source: Some(GROK_PEER_ID.to_owned()),
        session_id: Some(req.session_id.clone()),
        turn: Some(turn.turn_index),
        steps,
        note: if available {
            None
        } else {
            Some("Matched turn had no thinking or tool steps".to_owned())
        },
    }))
}

fn select_matching_turn<'a>(
    turns: &'a [GrokParsedTurn],
    target_ms: Option<i64>,
    message_content: Option<&str>,
) -> Option<&'a GrokParsedTurn> {
    let content_needle = message_content
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(normalize_match_text);

    let mut best: Option<(&GrokParsedTurn, i64, i64)> = None;
    for turn in turns {
        if turn.steps.is_empty() {
            continue;
        }
        let mut content_score = 0i64;
        if let Some(ref needle) = content_needle {
            if turn
                .flock_send_contents
                .iter()
                .any(|c| text_similarity_matches(&normalize_match_text(c), needle))
            {
                content_score = 3;
            } else if turn
                .assistant_texts
                .iter()
                .any(|t| text_similarity_matches(&normalize_match_text(t), needle))
            {
                content_score = 2;
            }
        }

        let time_distance = match target_ms {
            Some(target) => {
                if turn.start_time <= 0 && turn.end_time <= 0 {
                    i64::MAX / 4
                } else if target >= turn.start_time && target <= turn.end_time {
                    0
                } else {
                    (target - turn.start_time)
                        .abs()
                        .min((target - turn.end_time).abs())
                }
            }
            None => 0,
        };

        if content_score == 0
            && target_ms.is_some()
            && time_distance > TIME_MATCH_WINDOW_MS
        {
            continue;
        }

        let is_better = match best {
            None => true,
            Some((_, best_score, best_dist)) => {
                content_score > best_score
                    || (content_score == best_score && time_distance < best_dist)
            }
        };
        if is_better {
            best = Some((turn, content_score, time_distance));
        }
    }

    best.map(|(t, _, _)| t)
        .or_else(|| turns.iter().rev().find(|t| !t.steps.is_empty()))
}

// ============================================================================
// Parsing Utilities
// ============================================================================

fn extract_user_text(content: &Value) -> String {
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

fn clean_user_text(raw: &str) -> String {
    let stripped = strip_tag_blocks(raw, &GROK_INJECTED_BLOCKS);
    stripped
        .replace("<user_query>", "")
        .replace("</user_query>", "")
        .trim()
        .to_owned()
}

fn extract_flock_send_content(args_val: Option<&Value>) -> Option<String> {
    let raw = args_val?;
    if let Some(obj) = raw.as_object() {
        return obj
            .get("content")
            .or_else(|| obj.get("message"))
            .and_then(Value::as_str)
            .map(str::to_owned);
    }
    if let Some(s) = raw.as_str()
        && let Ok(parsed) = serde_json::from_str::<Value>(s)
    {
        return parsed
            .get("content")
            .or_else(|| parsed.get("message"))
            .and_then(Value::as_str)
            .map(str::to_owned);
    }
    None
}

fn argument_text(value: Option<&Value>) -> String {
    match value {
        None | Some(Value::Null) => String::new(),
        Some(Value::String(s)) => s.clone(),
        Some(other) => serde_json::to_string(other).unwrap_or_default(),
    }
}

fn strip_tag_blocks(text: &str, blocks: &[(&str, &str)]) -> String {
    let mut current = text.to_owned();
    for (open, close) in blocks {
        loop {
            let Some(start) = current.find(open) else {
                break;
            };
            let after_open = start + open.len();
            if let Some(rel_end) = current[after_open..].find(close) {
                let end = after_open + rel_end + close.len();
                current.replace_range(start..end, "");
            } else {
                current.truncate(start);
                break;
            }
        }
    }
    current.trim().to_owned()
}

fn string_field<'a>(value: &'a Value, key: &str) -> Option<&'a str> {
    value.get(key).and_then(Value::as_str)
}

fn extract_record_time(record: &Value) -> Option<i64> {
    for key in ["timestamp_ms", "timestamp", "createdAt", "updatedAt"] {
        if let Some(v) = record.get(key)
            && let Some(ts) = parse_any_timestamp_ms(v)
        {
            return Some(ts);
        }
    }
    None
}

fn parse_any_timestamp_ms(v: &Value) -> Option<i64> {
    if let Some(n) = v.as_i64() {
        return Some(normalize_epoch_ms(n));
    }
    if let Some(f) = v.as_f64()
        && f.is_finite()
        && f > 0.0
    {
        return Some(normalize_epoch_ms(f as i64));
    }
    if let Some(s) = v.as_str() {
        let trimmed = s.trim();
        if let Ok(n) = trimmed.parse::<i64>() {
            return Some(normalize_epoch_ms(n));
        }
        return DateTime::parse_from_rfc3339(trimmed)
            .ok()
            .map(|dt| dt.timestamp_millis());
    }
    None
}

fn normalize_epoch_ms(ts: i64) -> i64 {
    if ts > 0 && ts < 1_000_000_000_000 {
        ts * 1_000
    } else {
        ts
    }
}

fn normalize_match_text(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn text_similarity_matches(candidate: &str, needle: &str) -> bool {
    if candidate.is_empty() || needle.is_empty() {
        return false;
    }
    if candidate == needle || candidate.contains(needle) || needle.contains(candidate) {
        return true;
    }
    let prefix_a: String = candidate.chars().take(80).collect();
    let prefix_b: String = needle.chars().take(80).collect();
    prefix_a == prefix_b && prefix_a.chars().count() >= 16
}

fn clip_step(mut step: WorkRecordStep) -> WorkRecordStep {
    if let Some(ref t) = step.text {
        let (clipped, _) = clip_utf16(t, MAX_WORK_STEP_CHARS);
        step.text = Some(clipped);
    }
    if let Some(ref input) = step.tool_input {
        let (clipped, _) = clip_utf16(input, MAX_WORK_STEP_CHARS);
        step.tool_input = Some(clipped);
    }
    if let Some(ref output) = step.tool_output {
        let (clipped, _) = clip_utf16(output, MAX_WORK_STEP_CHARS);
        step.tool_output = Some(clipped);
    }
    step
}

fn push_entry(
    entries: &mut Vec<ParsedEntry>,
    kind: &'static str,
    text: &str,
    seq: i64,
    time: i64,
    turn: Option<i64>,
    max_units: usize,
) {
    let (clipped_text, clipped) = clip_utf16(text, max_units);
    entries.push(ParsedEntry {
        seq,
        time,
        turn,
        kind,
        text: clipped_text,
        clipped,
    });
}

fn clip_utf16(text: &str, max_units: usize) -> (String, bool) {
    if max_units == 0 {
        return (String::new(), !text.is_empty());
    }
    let mut units = 0usize;
    let mut end = 0usize;
    for (idx, ch) in text.char_indices() {
        let ch_units = ch.len_utf16();
        if units + ch_units > max_units {
            return (text[..end].to_owned(), true);
        }
        units += ch_units;
        end = idx + ch.len_utf8();
    }
    (text.to_owned(), false)
}

pub fn fallback_title_from_text(text: &str) -> Option<String> {
    let first_line = text
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty() && !line.starts_with('<'))?;
    let (clipped, was_clipped) = clip_utf16(first_line, 80);
    if was_clipped {
        Some(format!("{clipped}…"))
    } else {
        Some(clipped)
    }
}
