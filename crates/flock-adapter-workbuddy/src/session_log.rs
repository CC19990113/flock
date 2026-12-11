//! Unified WorkBuddy / WorkBuddy AI session log parser shared by
//! [`crate::sessiongraph::WorkBuddySessionScanner`], on-demand [`WorkRecordResult`] extraction,
//! and [`crate::runtime::WorkBuddyRuntimeAdapter`].
//!
//! Supports:
//! - Tencent JSONL transcripts (`<workbuddy_home>/projects/<slug>/<session_id>.jsonl`):
//!   `session-meta`, `message` (`role: user|assistant`, `content: [{type: input_text|output_text, text}]`),
//!   `function_call` (`name, arguments, callId`), `function_call_result` (`name, output, callId, status`),
//!   `reasoning`, and `ai-title` (plus Claude-compatible `user`/`assistant` fallback).
//! - Strictly read-only `workbuddy.db` (`SQLITE_OPEN_READ_ONLY`, `sessions` table:
//!   `id, cwd, title, custom_title, created_at, updated_at`).

use chrono::DateTime;
use flock_sessiongraph::{
    ParseLimits, ParsedEntry, ParsedSession, WorkRecordRequest, WorkRecordResult, WorkRecordStep,
    WorkStepKind,
};
use rusqlite::{Connection, OpenFlags, types::ValueRef};
use serde_json::Value;
use std::collections::HashMap;
use std::fs;
use std::path::Path;
use std::time::Duration;

const MAX_WORK_STEP_CHARS: usize = 8_000;
const DEFAULT_MAX_WORK_STEPS: usize = 100;
const TIME_MATCH_WINDOW_MS: i64 = 10 * 60 * 1_000;

const WORKBUDDY_INJECTED_BLOCKS: [(&str, &str); 4] = [
    ("<system-reminder>", "</system-reminder>"),
    ("<system_instruction>", "</system_instruction>"),
    ("<ide_opened_file>", "</ide_opened_file>"),
    ("<ide_selection>", "</ide_selection>"),
];

/// Derives a fallback session ID from a WorkBuddy JSONL filename (`<session_id>.jsonl` -> `<session_id>`).
pub fn workbuddy_fallback_id(file_path: &Path) -> String {
    file_path
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default()
}

/// Decodes a WorkBuddy project directory slug (`Users-admin-www-flock`) back into a path,
/// probing existing filesystem directories greedily so hyphenated directory names stay intact.
pub fn decode_workspace_slug(slug: &str) -> String {
    let trimmed = slug.trim().trim_matches('-');
    if trimmed.is_empty() {
        return String::new();
    }

    let parts: Vec<&str> = trimmed.split('-').filter(|s| !s.is_empty()).collect();
    if parts.is_empty() {
        return String::new();
    }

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

/// Metadata row read strictly read-only from `workbuddy.db` (`sessions` table).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct WorkBuddyDbSessionMeta {
    pub id: String,
    pub cwd: String,
    pub title: Option<String>,
    pub custom_title: Option<String>,
    pub created_at: i64,
    pub updated_at: i64,
}

impl WorkBuddyDbSessionMeta {
    /// Effective display title (`custom_title` takes precedence over `title`).
    pub fn effective_title(&self) -> Option<&str> {
        self.custom_title
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .or_else(|| {
                self.title
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
            })
    }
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

fn sqlite_column_exists(conn: &Connection, table_name: &str, col_name: &str) -> bool {
    let pragma = format!("PRAGMA table_info({table_name})");
    let Ok(mut stmt) = conn.prepare(&pragma) else {
        return false;
    };
    let Ok(rows) = stmt.query_map([], |row| row.get::<_, String>(1)) else {
        return false;
    };
    rows.flatten().any(|c| c == col_name)
}

fn value_ref_to_optional_string(v: ValueRef<'_>) -> Option<String> {
    match v {
        ValueRef::Null => None,
        ValueRef::Text(b) => Some(String::from_utf8_lossy(b).into_owned()),
        ValueRef::Blob(b) => std::str::from_utf8(b).ok().map(str::to_owned),
        _ => None,
    }
}

fn value_ref_to_i64(v: ValueRef<'_>) -> Option<i64> {
    match v {
        ValueRef::Integer(i) => Some(i),
        ValueRef::Real(f) if f.is_finite() => Some(f as i64),
        ValueRef::Text(b) => std::str::from_utf8(b).ok()?.trim().parse::<i64>().ok(),
        _ => None,
    }
}

/// Reads all active rows from `workbuddy.db` `sessions` table strictly read-only.
/// Gracefully skips missing, locked, encrypted, or corrupt DBs.
pub fn scan_workbuddy_db_sessions(db_path: &Path) -> HashMap<String, WorkBuddyDbSessionMeta> {
    let mut map = HashMap::new();
    let Some(conn) = open_sqlite_read_only(db_path) else {
        return map;
    };
    if !sqlite_table_exists(&conn, "sessions") {
        return map;
    }

    let has_deleted_at = sqlite_column_exists(&conn, "sessions", "deleted_at");
    let sql = if has_deleted_at {
        "SELECT id, cwd, title, custom_title, created_at, updated_at, deleted_at FROM sessions"
    } else {
        "SELECT id, cwd, title, custom_title, created_at, updated_at, NULL AS deleted_at FROM sessions"
    };

    let Ok(mut stmt) = conn.prepare(sql) else {
        return map;
    };
    let Ok(rows) = stmt.query_map([], |row| {
        let id = value_ref_to_optional_string(row.get_ref(0)?).unwrap_or_default();
        let cwd = value_ref_to_optional_string(row.get_ref(1)?).unwrap_or_default();
        let title = value_ref_to_optional_string(row.get_ref(2)?);
        let custom_title = value_ref_to_optional_string(row.get_ref(3)?);
        let created_at = value_ref_to_i64(row.get_ref(4)?).unwrap_or(0);
        let updated_at = value_ref_to_i64(row.get_ref(5)?).unwrap_or(created_at);
        let deleted_at = value_ref_to_i64(row.get_ref(6)?);
        Ok((id, cwd, title, custom_title, created_at, updated_at, deleted_at))
    }) else {
        return map;
    };

    for row in rows.flatten() {
        let (id, cwd, title, custom_title, created_at, updated_at, deleted_at) = row;
        let id = id.trim().to_owned();
        if id.is_empty() {
            continue;
        }
        // In WorkBuddy SQLite schema, active sessions have deleted_at NULL or -1.
        if deleted_at.is_some_and(|d| d > 0) {
            continue;
        }
        let clean_title = title
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty());
        let clean_custom = custom_title
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty());
        map.insert(
            id.clone(),
            WorkBuddyDbSessionMeta {
                id,
                cwd: cwd.trim().to_owned(),
                title: clean_title,
                custom_title: clean_custom,
                created_at: normalize_epoch_ms(created_at),
                updated_at: normalize_epoch_ms(updated_at),
            },
        );
    }

    map
}

/// One conversational turn aggregated during single-pass parsing (for WorkRecord extraction).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct WorkBuddyParsedTurn {
    pub turn_index: i64,
    pub start_time: i64,
    pub end_time: i64,
    pub steps: Vec<WorkRecordStep>,
    pub assistant_texts: Vec<String>,
    pub flock_send_contents: Vec<String>,
}

impl WorkBuddyParsedTurn {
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

/// Raw parsed event emitted during single-pass WorkBuddy JSONL parsing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WorkBuddyLogEntryKind {
    User { text: String },
    Assistant { text: String },
    Tool { text: String },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkBuddyLogEntry {
    pub seq: i64,
    pub time: i64,
    pub turn: i64,
    pub kind: WorkBuddyLogEntryKind,
}

/// Complete single-pass parse of a WorkBuddy / WorkBuddy AI JSONL transcript.
#[derive(Debug, Clone, Default)]
pub struct ParsedWorkBuddyLog {
    pub session_id: Option<String>,
    pub cwd: String,
    pub title: Option<String>,
    pub created_at: i64,
    pub last_at: i64,
    pub turn_count: i64,
    pub first_user_text: Option<String>,
    pub last_assistant_text: Option<String>,
    pub entries: Vec<WorkBuddyLogEntry>,
    pub turns: Vec<WorkBuddyParsedTurn>,
}

/// Reads and parses a WorkBuddy JSONL transcript file.
pub fn parse_workbuddy_log_file(path: &Path) -> Result<ParsedWorkBuddyLog, String> {
    let text = fs::read_to_string(path).map_err(|e| format!("read {}: {e}", path.display()))?;
    Ok(parse_workbuddy_jsonl(&text))
}

/// Parses WorkBuddy / Tencent JSONL transcript text in a single pass.
pub fn parse_workbuddy_jsonl(text: &str) -> ParsedWorkBuddyLog {
    let mut session_id: Option<String> = None;
    let mut cwd: Option<String> = None;
    let mut title: Option<String> = None;
    let mut first_at: Option<i64> = None;
    let mut last_at = 0i64;
    let mut turn_seq = 0i64;
    let mut first_user_text: Option<String> = None;
    let mut last_assistant_text: Option<String> = None;
    let mut entries: Vec<WorkBuddyLogEntry> = Vec::new();
    let mut turns: Vec<WorkBuddyParsedTurn> = Vec::new();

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
        let rec_type = string_field(&record, "type").unwrap_or("");

        match rec_type {
            "session-meta" => {
                if let Some(meta) = record.get("meta").and_then(Value::as_object) {
                    if cwd.is_none()
                        && let Some(dir) = meta
                            .get("cwd")
                            .and_then(Value::as_str)
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                    {
                        cwd = Some(dir.to_owned());
                    }
                    if title.is_none()
                        && let Some(t) = meta
                            .get("title")
                            .or_else(|| meta.get("customTitle"))
                            .and_then(Value::as_str)
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                    {
                        title = Some(t.to_owned());
                    }
                }
            }
            "ai-title" => {
                if let Some(t) = string_field(&record, "aiTitle")
                    .or_else(|| string_field(&record, "customTitle"))
                    .or_else(|| string_field(&record, "title"))
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    title = Some(t.to_owned());
                }
            }
            "message" => {
                let role = string_field(&record, "role").unwrap_or("");
                if role == "user" {
                    if record.get("isMeta").and_then(Value::as_bool) == Some(true) {
                        continue;
                    }
                    let Some(content) = record
                        .get("content")
                        .or_else(|| record.get("message").and_then(|m| m.get("content")))
                    else {
                        continue;
                    };
                    let raw_text = extract_message_text(content, &["input_text", "text"]);
                    let clean = strip_tag_blocks(&raw_text, &WORKBUDDY_INJECTED_BLOCKS);
                    if !clean.is_empty() {
                        turn_seq += 1;
                        turns.push(WorkBuddyParsedTurn::new(turn_seq, event_time));
                        if first_user_text.is_none() {
                            first_user_text = Some(clean.clone());
                        }
                        entries.push(WorkBuddyLogEntry {
                            seq,
                            time: event_time,
                            turn: turn_seq,
                            kind: WorkBuddyLogEntryKind::User { text: clean },
                        });
                    }
                } else if role == "assistant" {
                    let Some(content) = record
                        .get("content")
                        .or_else(|| record.get("message").and_then(|m| m.get("content")))
                    else {
                        continue;
                    };
                    ensure_active_turn(&mut turns, &mut turn_seq, event_time);
                    let turn = turns.last_mut().expect("turns non-empty");
                    turn.touch_time(event_time);
                    let current_turn = turn.turn_index;

                    if let Some(blocks) = content.as_array() {
                        for block in blocks {
                            match string_field(block, "type").unwrap_or("") {
                                "reasoning" | "thinking" => {
                                    let t = string_field(block, "text")
                                        .or_else(|| string_field(block, "thinking"))
                                        .unwrap_or("")
                                        .trim();
                                    if !t.is_empty() {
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
                                    let t = string_field(block, "text").unwrap_or("").trim();
                                    if !t.is_empty() {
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
                                        entries.push(WorkBuddyLogEntry {
                                            seq,
                                            time: event_time,
                                            turn: current_turn,
                                            kind: WorkBuddyLogEntryKind::Assistant {
                                                text: t.to_owned(),
                                            },
                                        });
                                    }
                                }
                                _ => {}
                            }
                        }
                    } else if let Some(t) = content.as_str().map(str::trim).filter(|s| !s.is_empty())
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
                        entries.push(WorkBuddyLogEntry {
                            seq,
                            time: event_time,
                            turn: current_turn,
                            kind: WorkBuddyLogEntryKind::Assistant { text: t.to_owned() },
                        });
                    }
                }
            }
            "reasoning" => {
                let text_val = extract_reasoning_text(&record);
                if !text_val.is_empty() {
                    ensure_active_turn(&mut turns, &mut turn_seq, event_time);
                    let turn = turns.last_mut().expect("turns non-empty");
                    turn.touch_time(event_time);
                    turn.steps.push(WorkRecordStep {
                        seq,
                        time: event_time,
                        kind: WorkStepKind::Thinking,
                        text: Some(text_val),
                        call_id: None,
                        tool_name: None,
                        tool_input: None,
                        tool_output: None,
                        is_error: None,
                    });
                }
            }
            "function_call" => {
                ensure_active_turn(&mut turns, &mut turn_seq, event_time);
                let turn = turns.last_mut().expect("turns non-empty");
                turn.touch_time(event_time);
                let current_turn = turn.turn_index;

                let name = string_field(&record, "name").unwrap_or("tool");
                let call_id = string_field(&record, "callId")
                    .or_else(|| string_field(&record, "call_id"))
                    .or_else(|| string_field(&record, "id"))
                    .map(str::to_owned);
                let args_val = record.get("arguments").or_else(|| record.get("input"));
                let args_text = argument_text(args_val);
                if is_flock_send_tool(name)
                    && let Some(sent) = extract_flock_send_content(args_val)
                {
                    turn.flock_send_contents.push(sent);
                }

                let tool_summary = if args_text.is_empty() {
                    format!("[tool] {name}")
                } else {
                    format!("[tool] {name} {args_text}")
                };
                entries.push(WorkBuddyLogEntry {
                    seq,
                    time: event_time,
                    turn: current_turn,
                    kind: WorkBuddyLogEntryKind::Tool { text: tool_summary },
                });
                turn.steps.push(WorkRecordStep {
                    seq,
                    time: event_time,
                    kind: WorkStepKind::ToolCall,
                    text: None,
                    call_id,
                    tool_name: Some(name.to_owned()),
                    tool_input: (!args_text.is_empty()).then_some(args_text),
                    tool_output: None,
                    is_error: None,
                });
            }
            "function_call_result" => {
                ensure_active_turn(&mut turns, &mut turn_seq, event_time);
                let turn = turns.last_mut().expect("turns non-empty");
                turn.touch_time(event_time);

                let name = string_field(&record, "name").map(str::to_owned);
                let call_id = string_field(&record, "callId")
                    .or_else(|| string_field(&record, "call_id"))
                    .or_else(|| string_field(&record, "tool_use_id"))
                    .map(str::to_owned);
                let output = extract_tool_output_text(record.get("output").or_else(|| record.get("result")));
                let status = string_field(&record, "status").unwrap_or("");
                let is_err = record.get("isError").and_then(Value::as_bool) == Some(true)
                    || record.get("is_error").and_then(Value::as_bool) == Some(true)
                    || matches!(status.to_ascii_lowercase().as_str(), "error" | "failed");

                if !output.trim().is_empty() || is_err {
                    turn.steps.push(WorkRecordStep {
                        seq,
                        time: event_time,
                        kind: WorkStepKind::ToolResult,
                        text: None,
                        call_id,
                        tool_name: name,
                        tool_input: None,
                        tool_output: Some(output),
                        is_error: Some(is_err),
                    });
                }
            }
            // Claude-compatible fallback if emitted by headless CLI transcripts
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
                            ensure_active_turn(&mut turns, &mut turn_seq, event_time);
                            let turn = turns.last_mut().expect("turns non-empty");
                            turn.touch_time(event_time);
                            let call_id = string_field(block, "tool_use_id")
                                .or_else(|| string_field(block, "callId"))
                                .map(str::to_owned);
                            let output = extract_tool_output_text(
                                block.get("content").or_else(|| block.get("result")),
                            );
                            let is_err = block.get("is_error").and_then(Value::as_bool);
                            if !output.trim().is_empty() || is_err == Some(true) {
                                turn.steps.push(WorkRecordStep {
                                    seq,
                                    time: event_time,
                                    kind: WorkStepKind::ToolResult,
                                    text: None,
                                    call_id,
                                    tool_name: None,
                                    tool_input: None,
                                    tool_output: Some(output),
                                    is_error: is_err,
                                });
                            }
                        }
                    }
                }
                let raw_text = extract_message_text(content, &["text", "input_text"]);
                let clean = strip_tag_blocks(&raw_text, &WORKBUDDY_INJECTED_BLOCKS);
                if !clean.is_empty() {
                    turn_seq += 1;
                    turns.push(WorkBuddyParsedTurn::new(turn_seq, event_time));
                    if first_user_text.is_none() {
                        first_user_text = Some(clean.clone());
                    }
                    entries.push(WorkBuddyLogEntry {
                        seq,
                        time: event_time,
                        turn: turn_seq,
                        kind: WorkBuddyLogEntryKind::User { text: clean },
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
                ensure_active_turn(&mut turns, &mut turn_seq, event_time);
                let turn = turns.last_mut().expect("turns non-empty");
                turn.touch_time(event_time);
                let current_turn = turn.turn_index;
                if let Some(blocks) = content.as_array() {
                    for block in blocks {
                        match string_field(block, "type").unwrap_or("") {
                            "thinking" | "reasoning" => {
                                let t = string_field(block, "thinking")
                                    .or_else(|| string_field(block, "text"))
                                    .unwrap_or("")
                                    .trim();
                                if !t.is_empty() {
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
                            "tool_use" => {
                                let name = string_field(block, "name").unwrap_or("tool");
                                let call_id = string_field(block, "id").map(str::to_owned);
                                let input_val = block.get("input");
                                let input_text = argument_text(input_val);
                                if is_flock_send_tool(name)
                                    && let Some(sent) = extract_flock_send_content(input_val)
                                {
                                    turn.flock_send_contents.push(sent);
                                }
                                let tool_summary = if input_text.is_empty() {
                                    format!("[tool] {name}")
                                } else {
                                    format!("[tool] {name} {input_text}")
                                };
                                entries.push(WorkBuddyLogEntry {
                                    seq,
                                    time: event_time,
                                    turn: current_turn,
                                    kind: WorkBuddyLogEntryKind::Tool { text: tool_summary },
                                });
                                turn.steps.push(WorkRecordStep {
                                    seq,
                                    time: event_time,
                                    kind: WorkStepKind::ToolCall,
                                    text: None,
                                    call_id,
                                    tool_name: Some(name.to_owned()),
                                    tool_input: (!input_text.is_empty()).then_some(input_text),
                                    tool_output: None,
                                    is_error: None,
                                });
                            }
                            "text" | "output_text" => {
                                let t = string_field(block, "text").unwrap_or("").trim();
                                if !t.is_empty() {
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
                                    entries.push(WorkBuddyLogEntry {
                                        seq,
                                        time: event_time,
                                        turn: current_turn,
                                        kind: WorkBuddyLogEntryKind::Assistant { text: t.to_owned() },
                                    });
                                }
                            }
                            _ => {}
                        }
                    }
                }
            }
            _ => {}
        }
    }

    ParsedWorkBuddyLog {
        session_id,
        cwd: cwd.unwrap_or_default(),
        title,
        created_at: first_at.unwrap_or(0),
        last_at,
        turn_count: turn_seq,
        first_user_text,
        last_assistant_text,
        entries,
        turns,
    }
}

/// Converts a [`ParsedWorkBuddyLog`] (plus optional DB metadata) into a normalized [`ParsedSession`].
pub fn to_parsed_session(
    source_id: &'static str,
    parsed: &ParsedWorkBuddyLog,
    db_meta: Option<&WorkBuddyDbSessionMeta>,
    id_fallback: &str,
    workspace_fallback: &str,
    mtime_fallback: i64,
    limits: &ParseLimits,
) -> ParsedSession {
    let id = parsed
        .session_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or_else(|| db_meta.map(|m| m.id.as_str()).filter(|s| !s.is_empty()))
        .unwrap_or(id_fallback)
        .to_owned();

    let cwd = if !parsed.cwd.trim().is_empty() {
        parsed.cwd.trim().to_owned()
    } else if let Some(db_cwd) = db_meta.map(|m| m.cwd.trim()).filter(|s| !s.is_empty()) {
        db_cwd.to_owned()
    } else {
        workspace_fallback.to_owned()
    };

    let created_at = [
        parsed.created_at,
        db_meta.map(|m| m.created_at).unwrap_or(0),
        mtime_fallback,
    ]
    .into_iter()
    .find(|&t| t > 0)
    .unwrap_or(0);

    let last_at = parsed
        .last_at
        .max(db_meta.map(|m| m.updated_at).unwrap_or(0))
        .max(created_at)
        .max(mtime_fallback);

    let title = db_meta
        .and_then(|m| m.custom_title.as_deref())
        .map(str::trim)
        .filter(|t| !t.is_empty())
        .map(str::to_owned)
        .or_else(|| {
            parsed
                .title
                .as_deref()
                .map(str::trim)
                .filter(|t| !t.is_empty())
                .map(str::to_owned)
        })
        .or_else(|| {
            db_meta
                .and_then(|m| m.title.as_deref())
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
        let (kind, text, max_units) = match &e.kind {
            WorkBuddyLogEntryKind::User { text } => ("user", text.as_str(), limits.max_entry_chars),
            WorkBuddyLogEntryKind::Assistant { text } => {
                ("assistant", text.as_str(), limits.max_entry_chars)
            }
            WorkBuddyLogEntryKind::Tool { text } => ("tool", text.as_str(), limits.tool_call_chars),
        };
        push_entry(
            &mut entries,
            kind,
            text,
            e.seq,
            e.time,
            Some(e.turn),
            max_units,
        );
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
        origin: Some(source_id.to_owned()),
        agent_preset: None,
        turns: parsed.turn_count,
        entries,
    }
}

/// Converts a DB-only `workbuddy.db` row (without a `.jsonl` file) into a [`ParsedSession`].
pub fn db_meta_to_parsed_session(
    source_id: &'static str,
    meta: &WorkBuddyDbSessionMeta,
) -> ParsedSession {
    let title = meta.effective_title().map(str::to_owned);
    let last_at = meta.updated_at.max(meta.created_at);
    let mut entries = Vec::new();
    if let Some(ref t) = title {
        entries.push(ParsedEntry {
            seq: 0,
            time: last_at,
            turn: None,
            kind: "title",
            text: t.clone(),
            clipped: false,
        });
    }
    ParsedSession {
        id: meta.id.clone(),
        cwd: meta.cwd.clone(),
        created_at: meta.created_at,
        last_at,
        title,
        parent_session: None,
        origin: Some(source_id.to_owned()),
        agent_preset: None,
        turns: 0,
        entries,
    }
}

/// Extracts a per-turn [`WorkRecordResult`] directly from a WorkBuddy JSONL log file.
pub fn extract_work_record_from_workbuddy_log(
    source_id: &'static str,
    source_path: &Path,
    req: &WorkRecordRequest,
) -> flock_sessiongraph::Result<Option<WorkRecordResult>> {
    if source_path
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("db"))
    {
        return Ok(Some(WorkRecordResult {
            available: false,
            source: Some(source_id.to_owned()),
            session_id: Some(req.session_id.clone()),
            turn: None,
            steps: Vec::new(),
            note: Some("Session has metadata in workbuddy.db without JSONL transcript".to_owned()),
        }));
    }

    let parsed = match parse_workbuddy_log_file(source_path) {
        Ok(p) => p,
        Err(reason) => {
            return Ok(Some(WorkRecordResult {
                available: false,
                source: Some(source_id.to_owned()),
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
            source: Some(source_id.to_owned()),
            session_id: Some(req.session_id.clone()),
            turn: None,
            steps: Vec::new(),
            note: Some("No model work steps recorded in WorkBuddy log".to_owned()),
        }));
    }

    let target_ms = req.target_time_ms.map(normalize_epoch_ms);
    let max_steps = req.max_steps.unwrap_or(DEFAULT_MAX_WORK_STEPS).max(1);
    let selected = select_matching_turn(&parsed.turns, target_ms, req.message_content.as_deref());

    let Some(turn) = selected else {
        return Ok(Some(WorkRecordResult {
            available: false,
            source: Some(source_id.to_owned()),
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
        source: Some(source_id.to_owned()),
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

fn ensure_active_turn(
    turns: &mut Vec<WorkBuddyParsedTurn>,
    turn_seq: &mut i64,
    event_time: i64,
) {
    if turns.is_empty() {
        *turn_seq = 1;
        turns.push(WorkBuddyParsedTurn::new(1, event_time));
    }
}

fn select_matching_turn<'a>(
    turns: &'a [WorkBuddyParsedTurn],
    target_ms: Option<i64>,
    message_content: Option<&str>,
) -> Option<&'a WorkBuddyParsedTurn> {
    let content_needle = message_content
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(normalize_match_text);

    let mut best: Option<(&WorkBuddyParsedTurn, i64, i64)> = None;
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

fn extract_message_text(content: &Value, allowed_types: &[&str]) -> String {
    match content {
        Value::String(s) => s.clone(),
        Value::Array(blocks) => {
            let mut parts = Vec::new();
            for block in blocks {
                if let Some(s) = block.as_str() {
                    if !s.trim().is_empty() {
                        parts.push(s.to_string());
                    }
                    continue;
                }
                let ty = string_field(block, "type").unwrap_or("");
                if (allowed_types.is_empty() || allowed_types.contains(&ty))
                    && let Some(t) = string_field(block, "text")
                    && !t.is_empty()
                {
                    parts.push(t.to_string());
                }
            }
            parts.join("\n")
        }
        _ => String::new(),
    }
}

fn extract_reasoning_text(record: &Value) -> String {
    let mut parts = Vec::new();
    for field in ["content", "rawContent"] {
        if let Some(val) = record.get(field) {
            match val {
                Value::String(s) if !s.trim().is_empty() => parts.push(s.trim().to_string()),
                Value::Array(items) => {
                    for item in items {
                        if let Some(s) = item.as_str().map(str::trim).filter(|s| !s.is_empty()) {
                            parts.push(s.to_string());
                        } else if let Some(t) = item
                            .get("text")
                            .or_else(|| item.get("thinking"))
                            .and_then(Value::as_str)
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                        {
                            parts.push(t.to_string());
                        }
                    }
                }
                _ => {}
            }
        }
        if !parts.is_empty() {
            break;
        }
    }
    if parts.is_empty()
        && let Some(t) = string_field(record, "thinking")
            .or_else(|| string_field(record, "text"))
            .map(str::trim)
            .filter(|s| !s.is_empty())
    {
        parts.push(t.to_string());
    }
    parts.join("\n")
}

fn extract_tool_output_text(value: Option<&Value>) -> String {
    match value {
        None | Some(Value::Null) => String::new(),
        Some(Value::String(s)) => s.clone(),
        Some(Value::Object(obj)) => {
            if let Some(t) = obj.get("text").and_then(Value::as_str) {
                return t.to_string();
            }
            serde_json::to_string(obj).unwrap_or_default()
        }
        Some(other) => serde_json::to_string(other).unwrap_or_default(),
    }
}

fn is_flock_send_tool(name: &str) -> bool {
    name == "flock_send" || name.ends_with("__flock_send")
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
    let ts_val = record
        .get("timestamp")
        .or_else(|| record.get("createdAt"))
        .or_else(|| record.get("created_at"))?;
    parse_any_timestamp_ms(ts_val)
}

pub fn parse_any_timestamp_ms(val: &Value) -> Option<i64> {
    if let Some(i) = val.as_i64() {
        return Some(normalize_epoch_ms(i));
    }
    if let Some(f) = val.as_f64()
        && f.is_finite()
    {
        return Some(normalize_epoch_ms(f as i64));
    }
    if let Some(s) = val.as_str() {
        let trimmed = s.trim();
        if let Ok(i) = trimmed.parse::<i64>() {
            return Some(normalize_epoch_ms(i));
        }
        if let Ok(dt) = DateTime::parse_from_rfc3339(trimmed) {
            return Some(dt.timestamp_millis());
        }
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

/// Derives a short fallback title from the first non-tag line of user text.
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
