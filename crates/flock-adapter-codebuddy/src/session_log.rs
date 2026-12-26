//! Unified CodeBuddy session log parser shared by [`crate::sessiongraph::CodeBuddySessionScanner`],
//! on-demand [`WorkRecordResult`] extraction, and [`crate::runtime::CodeBuddyRuntimeAdapter`].
//!
//! Supports:
//! - Tencent JSONL transcripts (`~/.codebuddy/projects/<slug>/<session_id>.jsonl`):
//!   `session-meta`, `message`, `function_call`, `function_call_result` (`function_call_output`),
//!   `reasoning`, `ai-title`, `custom-title`, `summary`, plus Claude-style `user`/`assistant` fallback.
//! - Strictly read-only `SQLITE_OPEN_READ_ONLY` `codebuddy.db` (`conversations` &
//!   `conversation_runtime_sources` tables), gracefully skipping missing/locked/encrypted/corrupt DBs.

use crate::layout::CODEBUDDY_SESSIONGRAPH_SOURCE_ID;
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

const CODEBUDDY_INJECTED_BLOCKS: [(&str, &str); 4] = [
    ("<system-reminder>", "</system-reminder>"),
    ("<system_instruction>", "</system_instruction>"),
    ("<ide_opened_file>", "</ide_opened_file>"),
    ("<ide_selection>", "</ide_selection>"),
];

/// Derives a fallback session ID from a CodeBuddy JSONL filename (`<session_id>.jsonl` -> `<session_id>`).
pub fn codebuddy_fallback_id(file_path: &Path) -> String {
    file_path
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default()
}

/// Decodes a CodeBuddy project directory slug (e.g. `Users-admin-www-flock`) back into a path,
/// probing existing filesystem directories greedily so hyphenated repo names stay intact.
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

/// Converts a `file://` URI into a local filesystem path string.
pub fn parse_file_uri(uri: &str) -> Option<String> {
    let trimmed = uri.trim();
    let rest = trimmed.strip_prefix("file://")?;
    let path_part = rest.strip_prefix("localhost").unwrap_or(rest);
    let decoded = percent_decode(path_part);
    let bytes = decoded.as_bytes();
    if bytes.len() >= 3
        && bytes[0] == b'/'
        && bytes[1].is_ascii_alphabetic()
        && bytes[2] == b':'
    {
        return Some(decoded[1..].to_string());
    }
    (!decoded.trim().is_empty()).then_some(decoded)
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
pub struct CodeBuddyParsedTurn {
    pub turn_index: i64,
    pub start_time: i64,
    pub end_time: i64,
    pub steps: Vec<WorkRecordStep>,
    pub assistant_texts: Vec<String>,
    pub flock_send_contents: Vec<String>,
}

impl CodeBuddyParsedTurn {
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

/// Raw parsed event emitted during single-pass CodeBuddy JSONL parsing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CodeBuddyLogEntryKind {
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
pub struct CodeBuddyLogEntry {
    pub seq: i64,
    pub time: i64,
    pub turn: i64,
    pub kind: CodeBuddyLogEntryKind,
}

/// Complete single-pass parse of a CodeBuddy JSONL log.
#[derive(Debug, Clone, Default)]
pub struct ParsedCodeBuddyLog {
    pub session_id: Option<String>,
    pub cwd: String,
    pub title: Option<String>,
    pub created_at: i64,
    pub last_at: i64,
    pub turn_count: i64,
    pub first_user_text: Option<String>,
    pub last_assistant_text: Option<String>,
    pub entries: Vec<CodeBuddyLogEntry>,
    pub turns: Vec<CodeBuddyParsedTurn>,
}

/// Reads and parses a CodeBuddy JSONL transcript file.
pub fn parse_codebuddy_log_file(path: &Path) -> Result<ParsedCodeBuddyLog, String> {
    let text = fs::read_to_string(path).map_err(|e| format!("read {}: {e}", path.display()))?;
    Ok(parse_codebuddy_jsonl(&text))
}

/// Parses CodeBuddy Tencent JSONL text in a single pass.
pub fn parse_codebuddy_jsonl(text: &str) -> ParsedCodeBuddyLog {
    let mut session_id: Option<String> = None;
    let mut cwd: Option<String> = None;
    let mut custom_title: Option<String> = None;
    let mut ai_title: Option<String> = None;
    let mut summary_title: Option<String> = None;
    let mut first_at: Option<i64> = None;
    let mut last_at = 0i64;
    let mut turn_seq = 0i64;
    let mut first_user_text: Option<String> = None;
    let mut last_assistant_text: Option<String> = None;
    let mut entries: Vec<CodeBuddyLogEntry> = Vec::new();
    let mut turns: Vec<CodeBuddyParsedTurn> = Vec::new();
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
                .or_else(|| string_field(&record, "workspace"))
                .or_else(|| string_field(&record, "displayCwd"))
                .map(str::trim)
                .filter(|s| !s.is_empty())
        {
            cwd = Some(dir.to_owned());
        }

        let time = time_field(&record);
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
            "session-meta" | "session_meta" => {
                if let Some(t) = string_field(&record, "title")
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    && ai_title.is_none()
                {
                    ai_title = Some(t.to_owned());
                }
            }
            "ai-title" => {
                if let Some(t) = string_field(&record, "aiTitle")
                    .or_else(|| string_field(&record, "title"))
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    ai_title = Some(t.to_owned());
                }
            }
            "custom-title" => {
                if let Some(t) = string_field(&record, "customTitle")
                    .or_else(|| string_field(&record, "title"))
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    custom_title = Some(t.to_owned());
                }
            }
            "summary" => {
                if let Some(t) = string_field(&record, "summary")
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    summary_title = Some(t.to_owned());
                }
            }
            "reasoning" => {
                let reasoning_text = extract_reasoning_text(&record);
                if !reasoning_text.trim().is_empty() {
                    if turns.is_empty() {
                        turn_seq = 1;
                        turns.push(CodeBuddyParsedTurn::new(1, event_time));
                    }
                    let turn = turns.last_mut().expect("turns non-empty");
                    turn.touch_time(event_time);
                    turn.steps.push(WorkRecordStep {
                        seq,
                        time: event_time,
                        kind: WorkStepKind::Thinking,
                        text: Some(reasoning_text),
                        call_id: None,
                        tool_name: None,
                        tool_input: None,
                        tool_output: None,
                        is_error: None,
                    });
                }
            }
            "function_call" => {
                let name = string_field(&record, "name")
                    .or_else(|| string_field(&record, "tool_name"))
                    .or_else(|| {
                        record
                            .get("function")
                            .and_then(|f| string_field(f, "name"))
                    })
                    .unwrap_or("tool")
                    .to_owned();
                let call_id = string_field(&record, "call_id")
                    .or_else(|| string_field(&record, "callId"))
                    .or_else(|| string_field(&record, "id"))
                    .map(str::to_owned);
                if let Some(ref cid) = call_id {
                    tool_names.insert(cid.clone(), name.clone());
                }
                let args_val = record
                    .get("arguments")
                    .or_else(|| record.get("input"))
                    .or_else(|| record.get("args"))
                    .or_else(|| record.get("function").and_then(|f| f.get("arguments")));
                let args = argument_text(args_val);

                if turns.is_empty() {
                    turn_seq = 1;
                    turns.push(CodeBuddyParsedTurn::new(1, event_time));
                }
                let turn = turns.last_mut().expect("turns non-empty");
                turn.touch_time(event_time);
                let current_turn_idx = turn.turn_index;

                if name.contains("flock_send")
                    && let Some(content) = extract_flock_send_content(args_val)
                {
                    turn.flock_send_contents.push(content);
                }

                let tool_text = if args.is_empty() {
                    name.clone()
                } else {
                    format!("{name} {args}")
                };
                if !tool_text.trim().is_empty() {
                    entries.push(CodeBuddyLogEntry {
                        seq,
                        time: event_time,
                        turn: current_turn_idx,
                        kind: CodeBuddyLogEntryKind::Tool { text: tool_text },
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
            "function_call_result" | "function_call_output" => {
                let call_id = string_field(&record, "call_id")
                    .or_else(|| string_field(&record, "callId"))
                    .or_else(|| string_field(&record, "tool_use_id"))
                    .or_else(|| string_field(&record, "id"))
                    .map(str::to_owned);
                let tool_name = string_field(&record, "name")
                    .or_else(|| string_field(&record, "tool_name"))
                    .map(str::to_owned)
                    .or_else(|| {
                        call_id
                            .as_ref()
                            .and_then(|cid| tool_names.get(cid).cloned())
                    });
                let status = string_field(&record, "status").map(str::to_owned);
                let output_val = record
                    .get("output")
                    .or_else(|| record.get("result"))
                    .or_else(|| record.get("content"))
                    .or_else(|| record.get("error"));
                let output = argument_text(output_val);
                let is_err = record
                    .get("is_error")
                    .or_else(|| record.get("isError"))
                    .and_then(Value::as_bool)
                    .or_else(|| {
                        (status.as_deref() == Some("error")
                            || record.get("error").is_some_and(|v| !v.is_null()))
                        .then_some(true)
                    });

                if !output.trim().is_empty() || is_err == Some(true) {
                    if turns.is_empty() {
                        turn_seq = 1;
                        turns.push(CodeBuddyParsedTurn::new(1, event_time));
                    }
                    let turn = turns.last_mut().expect("turns non-empty");
                    turn.touch_time(event_time);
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
                    if !output.trim().is_empty() {
                        entries.push(CodeBuddyLogEntry {
                            seq,
                            time: event_time,
                            turn: turn.turn_index,
                            kind: CodeBuddyLogEntryKind::ToolResult {
                                tool_name,
                                status,
                                output,
                                is_error: is_err,
                            },
                        });
                    }
                }
            }
            "message" => {
                if record.get("isMeta").and_then(Value::as_bool) == Some(true) {
                    continue;
                }
                let role = string_field(&record, "role")
                    .or_else(|| {
                        record
                            .get("message")
                            .and_then(|m| string_field(m, "role"))
                    })
                    .unwrap_or("");
                let content = record
                    .get("content")
                    .or_else(|| record.get("message").and_then(|m| m.get("content")));
                let Some(content) = content else {
                    continue;
                };
                match role {
                    "user" => {
                        handle_user_content(
                            content,
                            seq,
                            event_time,
                            &mut turn_seq,
                            &mut turns,
                            &mut first_user_text,
                            &mut entries,
                            &tool_names,
                        );
                    }
                    "assistant" => {
                        handle_assistant_content(
                            content,
                            seq,
                            event_time,
                            &mut turn_seq,
                            &mut turns,
                            &mut last_assistant_text,
                            &mut entries,
                            &mut tool_names,
                        );
                    }
                    _ => {}
                }
            }
            "user" => {
                if record.get("isMeta").and_then(Value::as_bool) == Some(true) {
                    continue;
                }
                if let Some(content) = record
                    .get("message")
                    .and_then(|m| m.get("content"))
                    .or_else(|| record.get("content"))
                {
                    handle_user_content(
                        content,
                        seq,
                        event_time,
                        &mut turn_seq,
                        &mut turns,
                        &mut first_user_text,
                        &mut entries,
                        &tool_names,
                    );
                }
            }
            "assistant" => {
                if let Some(content) = record
                    .get("message")
                    .and_then(|m| m.get("content"))
                    .or_else(|| record.get("content"))
                {
                    handle_assistant_content(
                        content,
                        seq,
                        event_time,
                        &mut turn_seq,
                        &mut turns,
                        &mut last_assistant_text,
                        &mut entries,
                        &mut tool_names,
                    );
                }
            }
            _ => {}
        }
    }

    let created_at = first_at.unwrap_or(0);
    let final_last_at = last_at.max(created_at);

    ParsedCodeBuddyLog {
        session_id,
        cwd: cwd.unwrap_or_default(),
        title: custom_title.or(ai_title).or(summary_title),
        created_at,
        last_at: final_last_at,
        turn_count: turn_seq,
        first_user_text,
        last_assistant_text,
        entries,
        turns,
    }
}

#[allow(clippy::too_many_arguments)]
fn handle_user_content(
    content: &Value,
    seq: i64,
    event_time: i64,
    turn_seq: &mut i64,
    turns: &mut Vec<CodeBuddyParsedTurn>,
    first_user_text: &mut Option<String>,
    entries: &mut Vec<CodeBuddyLogEntry>,
    tool_names: &HashMap<String, String>,
) {
    if let Some(blocks) = content.as_array() {
        for block in blocks {
            if string_field(block, "type") == Some("tool_result") {
                if turns.is_empty() {
                    *turn_seq = 1;
                    turns.push(CodeBuddyParsedTurn::new(1, event_time));
                }
                let turn = turns.last_mut().expect("turns non-empty");
                turn.touch_time(event_time);
                let call_id = string_field(block, "tool_use_id")
                    .or_else(|| string_field(block, "call_id"))
                    .map(str::to_owned);
                let tool_name = string_field(block, "name")
                    .or_else(|| string_field(block, "tool_name"))
                    .map(str::to_owned)
                    .or_else(|| {
                        call_id
                            .as_ref()
                            .and_then(|cid| tool_names.get(cid).cloned())
                    });
                let output = argument_text(block.get("content").or_else(|| block.get("output")));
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
                    entries.push(CodeBuddyLogEntry {
                        seq,
                        time: event_time,
                        turn: turn.turn_index,
                        kind: CodeBuddyLogEntryKind::ToolResult {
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

    let user_text = extract_message_text(content, &["input_text", "text"]);
    let clean = strip_tag_blocks(&user_text, &CODEBUDDY_INJECTED_BLOCKS);
    if !clean.is_empty() {
        *turn_seq += 1;
        turns.push(CodeBuddyParsedTurn::new(*turn_seq, event_time));
        if first_user_text.is_none() {
            *first_user_text = Some(clean.clone());
        }
        entries.push(CodeBuddyLogEntry {
            seq,
            time: event_time,
            turn: *turn_seq,
            kind: CodeBuddyLogEntryKind::User { text: clean },
        });
    }
}

#[allow(clippy::too_many_arguments)]
fn handle_assistant_content(
    content: &Value,
    seq: i64,
    event_time: i64,
    turn_seq: &mut i64,
    turns: &mut Vec<CodeBuddyParsedTurn>,
    last_assistant_text: &mut Option<String>,
    entries: &mut Vec<CodeBuddyLogEntry>,
    tool_names: &mut HashMap<String, String>,
) {
    if turns.is_empty() {
        *turn_seq = 1;
        turns.push(CodeBuddyParsedTurn::new(1, event_time));
    }
    let turn = turns.last_mut().expect("turns non-empty");
    turn.touch_time(event_time);
    let current_turn_idx = turn.turn_index;

    if let Some(text) = content.as_str() {
        if !text.trim().is_empty() {
            *last_assistant_text = Some(text.to_owned());
            turn.assistant_texts.push(text.to_owned());
            turn.steps.push(WorkRecordStep {
                seq,
                time: event_time,
                kind: WorkStepKind::Text,
                text: Some(text.to_owned()),
                call_id: None,
                tool_name: None,
                tool_input: None,
                tool_output: None,
                is_error: None,
            });
            entries.push(CodeBuddyLogEntry {
                seq,
                time: event_time,
                turn: current_turn_idx,
                kind: CodeBuddyLogEntryKind::Assistant {
                    text: text.to_owned(),
                },
            });
        }
        return;
    }

    let Some(blocks) = content.as_array() else {
        return;
    };

    for block in blocks {
        match string_field(block, "type").unwrap_or("") {
            "thinking" | "reasoning" | "reasoning_text" => {
                if let Some(t) = string_field(block, "thinking")
                    .or_else(|| string_field(block, "text"))
                    .or_else(|| string_field(block, "reasoning"))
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
            "output_text" | "text" => {
                if let Some(t) = string_field(block, "text")
                    && !t.trim().is_empty()
                {
                    *last_assistant_text = Some(t.to_owned());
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
                    entries.push(CodeBuddyLogEntry {
                        seq,
                        time: event_time,
                        turn: current_turn_idx,
                        kind: CodeBuddyLogEntryKind::Assistant { text: t.to_owned() },
                    });
                }
            }
            "tool_use" | "function_call" => {
                let name = string_field(block, "name").unwrap_or("tool").to_owned();
                let call_id = string_field(block, "id")
                    .or_else(|| string_field(block, "call_id"))
                    .map(str::to_owned);
                if let Some(ref cid) = call_id {
                    tool_names.insert(cid.clone(), name.clone());
                }
                let input_val = block.get("input").or_else(|| block.get("arguments"));
                let args = argument_text(input_val);
                if name.contains("flock_send")
                    && let Some(c) = extract_flock_send_content(input_val)
                {
                    turn.flock_send_contents.push(c);
                }
                let tool_text = if args.is_empty() {
                    name.clone()
                } else {
                    format!("{name} {args}")
                };
                if !tool_text.trim().is_empty() {
                    entries.push(CodeBuddyLogEntry {
                        seq,
                        time: event_time,
                        turn: current_turn_idx,
                        kind: CodeBuddyLogEntryKind::Tool { text: tool_text },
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
            _ => {}
        }
    }
}

fn extract_reasoning_text(record: &Value) -> String {
    if let Some(s) = string_field(record, "text")
        .or_else(|| string_field(record, "thinking"))
        .or_else(|| string_field(record, "reasoning"))
        && !s.trim().is_empty()
    {
        return s.to_owned();
    }
    for key in ["rawContent", "content"] {
        if let Some(val) = record.get(key) {
            if let Some(s) = val.as_str()
                && !s.trim().is_empty()
            {
                return s.to_owned();
            }
            if let Some(arr) = val.as_array() {
                let parts: Vec<&str> = arr
                    .iter()
                    .filter_map(|item| {
                        string_field(item, "text")
                            .or_else(|| string_field(item, "thinking"))
                            .or_else(|| string_field(item, "reasoning"))
                    })
                    .filter(|s| !s.trim().is_empty())
                    .collect();
                if !parts.is_empty() {
                    return parts.join("\n");
                }
            }
        }
    }
    String::new()
}

/// Converts [`ParsedCodeBuddyLog`] into a normalized SessionGraph [`ParsedSession`].
pub fn to_parsed_session(
    parsed: &ParsedCodeBuddyLog,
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
            CodeBuddyLogEntryKind::User { text } => {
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
            CodeBuddyLogEntryKind::Assistant { text } => {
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
            CodeBuddyLogEntryKind::Tool { text } => {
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
            CodeBuddyLogEntryKind::ToolResult {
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
        origin: Some(CODEBUDDY_SESSIONGRAPH_SOURCE_ID.to_owned()),
        agent_preset: None,
        turns: parsed.turn_count,
        entries,
    }
}

/// Extracts a per-turn [`WorkRecordResult`] directly from a CodeBuddy JSONL log file.
pub fn extract_work_record_from_codebuddy_log(
    source_path: &Path,
    req: &WorkRecordRequest,
) -> flock_sessiongraph::Result<Option<WorkRecordResult>> {
    if source_path
        .file_name()
        .and_then(|n| n.to_str())
        .is_some_and(|n| n.starts_with("codebuddy.db"))
    {
        return Ok(Some(WorkRecordResult {
            available: false,
            source: Some(CODEBUDDY_SESSIONGRAPH_SOURCE_ID.to_owned()),
            session_id: Some(req.session_id.clone()),
            turn: None,
            steps: Vec::new(),
            note: Some(
                "Conversation exists only in codebuddy.db without JSONL work steps".to_owned(),
            ),
        }));
    }

    let parsed = match parse_codebuddy_log_file(source_path) {
        Ok(p) => p,
        Err(reason) => {
            return Ok(Some(WorkRecordResult {
                available: false,
                source: Some(CODEBUDDY_SESSIONGRAPH_SOURCE_ID.to_owned()),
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
            source: Some(CODEBUDDY_SESSIONGRAPH_SOURCE_ID.to_owned()),
            session_id: Some(req.session_id.clone()),
            turn: None,
            steps: Vec::new(),
            note: Some("No model work steps recorded in CodeBuddy log".to_owned()),
        }));
    }

    let target_ms = req.target_time_ms.map(normalize_epoch_ms);
    let max_steps = req.max_steps.unwrap_or(DEFAULT_MAX_WORK_STEPS).max(1);
    let selected = select_matching_turn(&parsed.turns, target_ms, req.message_content.as_deref());

    let Some(turn) = selected else {
        return Ok(Some(WorkRecordResult {
            available: false,
            source: Some(CODEBUDDY_SESSIONGRAPH_SOURCE_ID.to_owned()),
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
        source: Some(CODEBUDDY_SESSIONGRAPH_SOURCE_ID.to_owned()),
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
    turns: &'a [CodeBuddyParsedTurn],
    target_ms: Option<i64>,
    message_content: Option<&str>,
) -> Option<&'a CodeBuddyParsedTurn> {
    let content_needle = message_content
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(normalize_match_text);

    let mut best: Option<(&CodeBuddyParsedTurn, i64, i64)> = None;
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
// Strictly Read-Only `codebuddy.db` Extraction (`SQLITE_OPEN_READ_ONLY`)
// ============================================================================

/// Conversation metadata row extracted from `~/.codebuddy/codebuddy.db` (`conversations` table).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CodeBuddyDbConversation {
    pub id: String,
    pub cwd: String,
    pub title: Option<String>,
    pub created_at: i64,
    pub last_message_at: i64,
    pub runtime_provider: Option<String>,
    pub runtime_session_id: Option<String>,
}

/// Aggregated read-only snapshot from `~/.codebuddy/codebuddy.db`.
#[derive(Debug, Clone, Default)]
pub struct CodeBuddyDbSnapshot {
    pub conversations: Vec<CodeBuddyDbConversation>,
    pub by_id: HashMap<String, CodeBuddyDbConversation>,
    /// Maps `runtime_session_id -> conversation_id` (from `conversations` and `conversation_runtime_sources`).
    pub runtime_to_conv_id: HashMap<String, String>,
    /// Maps `conversation_id -> runtime_session_id` (from `conversations` and `conversation_runtime_sources`).
    pub conv_to_runtime_id: HashMap<String, String>,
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

fn sqlite_table_columns(conn: &Connection, table_name: &str) -> HashSet<String> {
    let mut cols = HashSet::new();
    let sql = format!("PRAGMA table_info({table_name})");
    let Ok(mut stmt) = conn.prepare(&sql) else {
        return cols;
    };
    let Ok(rows) = stmt.query_map([], |row| row.get::<_, String>(1)) else {
        return cols;
    };
    for col in rows.flatten() {
        cols.insert(col);
    }
    cols
}

fn value_ref_to_opt_string(v: ValueRef<'_>) -> Option<String> {
    match v {
        ValueRef::Null => None,
        ValueRef::Text(b) => Some(String::from_utf8_lossy(b).into_owned()),
        ValueRef::Blob(b) => std::str::from_utf8(b).ok().map(str::to_owned),
        ValueRef::Integer(i) => Some(i.to_string()),
        ValueRef::Real(f) => Some(f.to_string()),
    }
}

fn value_ref_to_i64(v: ValueRef<'_>) -> Option<i64> {
    match v {
        ValueRef::Integer(i) => Some(i),
        ValueRef::Real(f) => Some(f as i64),
        ValueRef::Text(b) => std::str::from_utf8(b)
            .ok()
            .and_then(|s| s.trim().parse::<i64>().ok()),
        _ => None,
    }
}

/// Reads `conversations` and `conversation_runtime_sources` from `codebuddy.db` strictly read-only.
pub fn read_codebuddy_db_snapshot(db_path: &Path) -> CodeBuddyDbSnapshot {
    let mut snap = CodeBuddyDbSnapshot::default();
    let Some(conn) = open_sqlite_read_only(db_path) else {
        return snap;
    };

    if sqlite_table_exists(&conn, "conversations") {
        let cols = sqlite_table_columns(&conn, "conversations");
        let sel_display_cwd = if cols.contains("display_cwd") {
            "display_cwd"
        } else {
            "NULL"
        };
        let sel_workspace_uri = if cols.contains("workspace_uri") {
            "workspace_uri"
        } else {
            "NULL"
        };
        let sel_custom_title = if cols.contains("custom_title") {
            "custom_title"
        } else {
            "NULL"
        };
        let sel_runtime_provider = if cols.contains("runtime_provider") {
            "runtime_provider"
        } else {
            "NULL"
        };
        let sel_runtime_sid = if cols.contains("runtime_session_id") {
            "runtime_session_id"
        } else {
            "NULL"
        };
        let where_clause = if cols.contains("deleted_at") {
            "WHERE deleted_at IS NULL"
        } else {
            ""
        };
        let query = format!(
            "SELECT id, workspace, {sel_display_cwd}, {sel_workspace_uri}, title, {sel_custom_title}, created_at, last_message_at, {sel_runtime_provider}, {sel_runtime_sid} FROM conversations {where_clause}"
        );
        if let Ok(mut stmt) = conn.prepare(&query)
            && let Ok(rows) = stmt.query_map([], |row| {
                let id = row.get_ref(0).ok().and_then(value_ref_to_opt_string);
                let workspace = row.get_ref(1).ok().and_then(value_ref_to_opt_string);
                let display_cwd = row.get_ref(2).ok().and_then(value_ref_to_opt_string);
                let workspace_uri = row.get_ref(3).ok().and_then(value_ref_to_opt_string);
                let title = row.get_ref(4).ok().and_then(value_ref_to_opt_string);
                let custom_title = row.get_ref(5).ok().and_then(value_ref_to_opt_string);
                let created_at = row
                    .get_ref(6)
                    .ok()
                    .and_then(value_ref_to_i64)
                    .map(normalize_epoch_ms)
                    .unwrap_or(0);
                let last_message_at = row
                    .get_ref(7)
                    .ok()
                    .and_then(value_ref_to_i64)
                    .map(normalize_epoch_ms)
                    .unwrap_or(0);
                let runtime_provider = row.get_ref(8).ok().and_then(value_ref_to_opt_string);
                let runtime_session_id = row.get_ref(9).ok().and_then(value_ref_to_opt_string);
                Ok((
                    id,
                    workspace,
                    display_cwd,
                    workspace_uri,
                    title,
                    custom_title,
                    created_at,
                    last_message_at,
                    runtime_provider,
                    runtime_session_id,
                ))
            })
        {
            for row in rows.flatten() {
                let (
                    Some(raw_id),
                    workspace,
                    display_cwd,
                    workspace_uri,
                    raw_title,
                    raw_custom_title,
                    created_at,
                    last_message_at,
                    runtime_provider,
                    runtime_session_id,
                ) = row
                else {
                    continue;
                };
                let id = raw_id.trim().to_owned();
                if id.is_empty() {
                    continue;
                }
                let cwd = display_cwd
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned)
                    .or_else(|| {
                        workspace
                            .as_deref()
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .map(str::to_owned)
                    })
                    .or_else(|| workspace_uri.as_deref().and_then(parse_file_uri))
                    .unwrap_or_default();

                let title = raw_custom_title
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned)
                    .or_else(|| {
                        raw_title
                            .as_deref()
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .map(str::to_owned)
                    });

                let runtime_provider = runtime_provider
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned);
                let runtime_session_id = runtime_session_id
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned);

                if let Some(ref rsid) = runtime_session_id {
                    snap.runtime_to_conv_id
                        .entry(rsid.clone())
                        .or_insert_with(|| id.clone());
                    snap.conv_to_runtime_id
                        .entry(id.clone())
                        .or_insert_with(|| rsid.clone());
                }

                let conv = CodeBuddyDbConversation {
                    id: id.clone(),
                    cwd,
                    title,
                    created_at,
                    last_message_at: last_message_at.max(created_at),
                    runtime_provider,
                    runtime_session_id,
                };
                snap.by_id.insert(id, conv.clone());
                snap.conversations.push(conv);
            }
        }
    }

    if sqlite_table_exists(&conn, "conversation_runtime_sources")
        && let Ok(mut stmt) = conn.prepare(
            "SELECT conversation_id, runtime_session_id FROM conversation_runtime_sources",
        )
        && let Ok(rows) = stmt.query_map([], |row| {
            let cid = row.get_ref(0).ok().and_then(value_ref_to_opt_string);
            let rsid = row.get_ref(1).ok().and_then(value_ref_to_opt_string);
            Ok((cid, rsid))
        })
    {
        for (cid, rsid) in rows.flatten() {
            let Some(cid) = cid.as_deref().map(str::trim).filter(|s| !s.is_empty()) else {
                continue;
            };
            let Some(rsid) = rsid.as_deref().map(str::trim).filter(|s| !s.is_empty()) else {
                continue;
            };
            snap.runtime_to_conv_id
                .entry(rsid.to_owned())
                .or_insert_with(|| cid.to_owned());
            snap.conv_to_runtime_id
                .entry(cid.to_owned())
                .or_insert_with(|| rsid.to_owned());
        }
    }

    snap
}

/// Reads the raw conversation row for `conv_id` from `codebuddy.db` strictly read-only.
/// DB-only conversations currently emit metadata at `seq == 0` only.
pub fn read_codebuddy_db_raw_event(
    db_path: &Path,
    conv_id: &str,
    seq: i64,
) -> Result<Option<Value>, String> {
    if seq != 0 {
        return Ok(None);
    }
    let Some(conn) = open_sqlite_read_only(db_path) else {
        return Ok(None);
    };
    if !sqlite_table_exists(&conn, "conversations") {
        return Ok(None);
    }
    let mut cols: Vec<String> = Vec::new();
    if let Ok(mut stmt) = conn.prepare("PRAGMA table_info(conversations)")
        && let Ok(rows) = stmt.query_map([], |row| row.get::<_, String>(1))
    {
        for col in rows.flatten() {
            if !col.is_empty()
                && col
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'_')
            {
                cols.push(col);
            }
        }
    }
    if cols.is_empty() {
        return Ok(None);
    }
    let select_list = cols.join(", ");
    let query = format!("SELECT {select_list} FROM conversations WHERE id = ?1 LIMIT 1");
    let Ok(mut stmt) = conn.prepare(&query) else {
        return Ok(None);
    };
    let mut rows = match stmt.query([conv_id]) {
        Ok(r) => r,
        Err(_) => return Ok(None),
    };
    let Some(row) = rows.next().ok().flatten() else {
        return Ok(None);
    };
    let mut map = serde_json::Map::new();
    for (idx, col) in cols.iter().enumerate() {
        let val = match row.get_ref(idx) {
            Ok(ValueRef::Null) => Value::Null,
            Ok(ValueRef::Integer(i)) => Value::from(i),
            Ok(ValueRef::Real(f)) => serde_json::Number::from_f64(f)
                .map(Value::Number)
                .unwrap_or(Value::Null),
            Ok(ValueRef::Text(b)) => Value::String(String::from_utf8_lossy(b).into_owned()),
            Ok(ValueRef::Blob(b)) => std::str::from_utf8(b)
                .map(|s| Value::String(s.to_owned()))
                .unwrap_or(Value::Null),
            Err(_) => Value::Null,
        };
        map.insert(col.clone(), val);
    }
    let created_at = map
        .get("created_at")
        .and_then(parse_any_timestamp_ms)
        .unwrap_or(0);
    let last_at = map
        .get("last_message_at")
        .and_then(parse_any_timestamp_ms)
        .unwrap_or(created_at)
        .max(created_at);
    Ok(Some(serde_json::json!({
        "seq": 0,
        "time": last_at,
        "type": "conversation",
        "data": Value::Object(map),
    })))
}

/// Returns `true` if `session_id` exists in `codebuddy.db` (`conversations` or `conversation_runtime_sources`).
pub fn codebuddy_db_has_conversation(db_path: &Path, session_id: &str) -> bool {
    let trimmed = session_id.trim();
    if trimmed.is_empty() {
        return false;
    }
    let snap = read_codebuddy_db_snapshot(db_path);
    snap.by_id.contains_key(trimmed)
        || snap.runtime_to_conv_id.contains_key(trimmed)
        || snap.conv_to_runtime_id.contains_key(trimmed)
}

// ============================================================================
// Shared Text, Timestamp, and Clipping Helpers
// ============================================================================

fn extract_message_text(content: &Value, block_types: &[&str]) -> String {
    match content {
        Value::String(text) => text.clone(),
        Value::Array(blocks) => {
            let parts: Vec<&str> = blocks
                .iter()
                .filter(|b| {
                    string_field(b, "type").is_some_and(|t| block_types.contains(&t))
                })
                .filter_map(|b| string_field(b, "text"))
                .filter(|t| !t.is_empty())
                .collect();
            parts.join("\n")
        }
        _ => String::new(),
    }
}

fn strip_tag_blocks(input: &str, pairs: &[(&str, &str)]) -> String {
    let mut current = input.to_owned();
    for &(open, close) in pairs {
        while let Some(start) = current.find(open) {
            let after_open = start + open.len();
            if let Some(rel_end) = current[after_open..].find(close) {
                let end = after_open + rel_end + close.len();
                current.replace_range(start..end, "");
            } else {
                break;
            }
        }
    }
    current.trim().to_owned()
}

fn extract_flock_send_content(input: Option<&Value>) -> Option<String> {
    let val = input?;
    if let Some(s) = val.as_str() {
        if let Ok(parsed) = serde_json::from_str::<Value>(s) {
            return extract_flock_send_content(Some(&parsed));
        }
        let trimmed = s.trim();
        return (!trimmed.is_empty()).then(|| trimmed.to_owned());
    }
    for key in ["content", "message", "text"] {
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

fn argument_text(value: Option<&Value>) -> String {
    match value {
        None | Some(Value::Null) => String::new(),
        Some(Value::String(text)) => text.clone(),
        Some(other) => serde_json::to_string(other).unwrap_or_default(),
    }
}

fn string_field<'a>(value: &'a Value, key: &str) -> Option<&'a str> {
    value.get(key).and_then(Value::as_str)
}

fn time_field(value: &Value) -> Option<i64> {
    for key in ["timestamp", "time", "createdAt", "created_at"] {
        if let Some(v) = value.get(key)
            && let Some(ts) = parse_any_timestamp_ms(v)
        {
            return Some(ts);
        }
    }
    None
}

fn parse_any_timestamp_ms(value: &Value) -> Option<i64> {
    if let Some(num) = value.as_i64() {
        return Some(normalize_epoch_ms(num));
    }
    if let Some(num) = value.as_f64() {
        return Some(normalize_epoch_ms(num as i64));
    }
    value
        .as_str()
        .and_then(|s| DateTime::parse_from_rfc3339(s.trim()).ok())
        .map(|dt| dt.timestamp_millis())
}

fn normalize_epoch_ms(ts: i64) -> i64 {
    if ts > 0 && ts < 100_000_000_000 {
        ts.saturating_mul(1_000)
    } else {
        ts
    }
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
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return;
    }
    let (clipped_text, clipped) = clip_text(trimmed, max_units);
    entries.push(ParsedEntry {
        seq,
        time,
        turn,
        kind,
        text: clipped_text,
        clipped,
    });
}

fn clip_text(text: &str, max_units: usize) -> (String, bool) {
    if max_units == 0 {
        return (String::new(), !text.is_empty());
    }
    let mut end_byte = None;
    for (count, (idx, _)) in text.char_indices().enumerate() {
        if count == max_units {
            end_byte = Some(idx);
            break;
        }
    }
    if let Some(idx) = end_byte {
        (text[..idx].to_owned(), true)
    } else {
        (text.to_owned(), false)
    }
}

fn clip_step(mut step: WorkRecordStep) -> WorkRecordStep {
    if let Some(t) = step.text {
        step.text = Some(clip_text(&t, MAX_WORK_STEP_CHARS).0);
    }
    if let Some(i) = step.tool_input {
        step.tool_input = Some(clip_text(&i, MAX_WORK_STEP_CHARS).0);
    }
    if let Some(o) = step.tool_output {
        step.tool_output = Some(clip_text(&o, MAX_WORK_STEP_CHARS).0);
    }
    step
}

fn normalize_match_text(input: &str) -> String {
    input.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn text_similarity_matches(a: &str, b: &str) -> bool {
    if a.is_empty() || b.is_empty() {
        return false;
    }
    if a == b || a.contains(b) || b.contains(a) {
        return true;
    }
    let prefix_a: String = a.chars().take(80).collect();
    let prefix_b: String = b.chars().take(80).collect();
    !prefix_a.is_empty() && (a.contains(&prefix_b) || b.contains(&prefix_a))
}

/// Derives a concise single-line title from the first user prompt.
pub fn fallback_title_from_text(text: &str) -> Option<String> {
    let first_line = text
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())?;
    let collapsed = first_line.split_whitespace().collect::<Vec<_>>().join(" ");
    if collapsed.is_empty() {
        return None;
    }
    let clipped: String = collapsed.chars().take(80).collect();
    if collapsed.chars().count() > 80 {
        Some(format!("{clipped}…"))
    } else {
        Some(clipped)
    }
}
