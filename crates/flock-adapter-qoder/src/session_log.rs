//! Unified read-only Qoder JSONL log parser shared by [`crate::sessiongraph::QoderSessionScanner`],
//! on-demand [`WorkRecordResult`] extraction, and [`crate::runtime::QoderRuntimeAdapter`].
//!
//! Tolerantly parses `<qoder_home>/projects/*/*.jsonl` (and `~/.qoder-cn/projects/*/*.jsonl`)
//! logs in a single pass, handling `user`, `assistant`, `system`, `result`, `tool_use`, and
//! `tool_result` shapes as well as both string and content-block array `message.content`.

use crate::layout::QODER_PEER_ID;
use chrono::DateTime;
use flock_sessiongraph::parse::format_tool_result_text;
use flock_sessiongraph::{
    ParseLimits, ParsedEntry, ParsedSession, WorkRecordRequest, WorkRecordResult, WorkRecordStep,
    WorkStepKind,
};
use serde_json::Value;
use std::collections::HashMap;
use std::fs::File;
use std::io::{self, BufRead, BufReader, Read};
use std::path::Path;

/// Maximum bytes before LF. Read one extra byte to distinguish LF from overflow.
const MAX_LOG_LINE_BYTES: usize = 1024 * 1024;
const MAX_WORK_STEP_CHARS: usize = 8_000;
const DEFAULT_MAX_WORK_STEPS: usize = 100;
const TIME_MATCH_WINDOW_MS: u64 = 10 * 60 * 1_000;

/// Derives a fallback session ID from a Qoder JSONL filename (`<session_id>.jsonl` -> `<session_id>`).
pub fn qoder_fallback_id(file_path: &Path) -> String {
    file_path
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default()
}

/// One conversational turn aggregated during single-pass parsing (for `WorkRecord` extraction).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct QoderParsedTurn {
    pub turn_index: i64,
    pub start_time: i64,
    pub end_time: i64,
    pub steps: Vec<WorkRecordStep>,
    pub assistant_texts: Vec<String>,
    pub flock_send_contents: Vec<String>,
}

impl QoderParsedTurn {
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

/// Raw parsed event emitted during the single-pass Qoder JSONL parse.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum QoderLogEntryKind {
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
        output: String,
        is_error: Option<bool>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QoderLogEntry {
    pub seq: i64,
    pub time: i64,
    pub turn: i64,
    pub kind: QoderLogEntryKind,
}

/// Complete single-pass parse of a Qoder project JSONL log.
#[derive(Debug, Clone, Default)]
pub struct ParsedQoderLog {
    pub session_id: Option<String>,
    pub cwd: String,
    pub title: Option<String>,
    pub created_at: i64,
    pub last_at: i64,
    pub turn_count: i64,
    pub first_user_text: Option<String>,
    pub last_assistant_text: Option<String>,
    pub entries: Vec<QoderLogEntry>,
    pub turns: Vec<QoderParsedTurn>,
}

struct ToolCallOrigin {
    turn_index: i64,
    name: String,
}

/// Reads and parses a Qoder JSONL transcript file (strictly read-only).
pub fn parse_qoder_log_file(path: &Path) -> Result<ParsedQoderLog, String> {
    File::open(path)
        .and_then(|file| parse_qoder_reader(BufReader::new(file)))
        .map_err(|e| format!("read {}: {e}", path.display()))
}

/// Parses Qoder JSONL text in a single pass.
pub fn parse_qoder_jsonl(text: &str) -> ParsedQoderLog {
    parse_qoder_reader(text.as_bytes()).expect("reading a byte slice cannot fail")
}

fn parse_qoder_reader(mut reader: impl BufRead) -> io::Result<ParsedQoderLog> {
    let mut session_id: Option<String> = None;
    let mut cwd: Option<String> = None;
    let mut title: Option<String> = None;
    let mut summary_title: Option<String> = None;
    let mut first_at: Option<i64> = None;
    let mut last_at = 0i64;
    let mut turn_seq = 0i64;
    let mut first_user_text: Option<String> = None;
    let mut last_assistant_text: Option<String> = None;
    let mut entries: Vec<QoderLogEntry> = Vec::new();
    let mut turns: Vec<QoderParsedTurn> = Vec::new();
    let mut calls = HashMap::new();

    let mut buf = Vec::new();
    let mut seq = 0;
    loop {
        buf.clear();
        let n = reader
            .by_ref()
            .take((MAX_LOG_LINE_BYTES + 1) as u64)
            .read_until(b'\n', &mut buf)?;
        if n == 0 {
            break;
        }
        // Keep physical line numbers even for discarded or partially written records.
        seq += 1;
        if n > MAX_LOG_LINE_BYTES && !buf.ends_with(b"\n") {
            reader.skip_until(b'\n')?;
            continue;
        }
        let Ok(raw_line) = std::str::from_utf8(&buf) else {
            continue;
        };
        let raw_line = if seq == 1 {
            raw_line.strip_prefix('\u{feff}').unwrap_or(raw_line)
        } else {
            raw_line
        };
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
            && let Some(sid) = string_field(&record, "session_id")
                .or_else(|| string_field(&record, "sessionId"))
                .or_else(|| string_field(&record, "conversation_id"))
                .or_else(|| string_field(&record, "conversationId"))
                .map(str::trim)
                .filter(|s| !s.is_empty())
        {
            session_id = Some(sid.to_owned());
        }
        if cwd.is_none() {
            cwd = ["cwd", "working_dir", "workingDir"]
                .into_iter()
                .filter_map(|key| string_field(&record, key))
                .map(normalize_workspace_path)
                .find(|path| !path.is_empty())
                .or_else(|| {
                    string_field(&record, "workspace")
                        .map(decode_workspace_slug)
                        .filter(|path| !path.is_empty())
                });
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

        let rec_type = string_field(&record, "type")
            .or_else(|| string_field(&record, "role"))
            .or_else(|| record.get("message").and_then(|m| string_field(m, "role")))
            .unwrap_or("");

        match rec_type {
            "ai-title" | "title" => {
                if let Some(t) = string_field(&record, "aiTitle")
                    .or_else(|| string_field(&record, "title"))
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    title = Some(t.to_owned());
                }
            }
            "custom-title" => {
                if let Some(t) = string_field(&record, "customTitle")
                    .or_else(|| string_field(&record, "title"))
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    title = Some(t.to_owned());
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
            "system" => {
                if let Some(t) = string_field(&record, "title")
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    && title.is_none()
                {
                    title = Some(t.to_owned());
                }
            }
            "user" => {
                if record.get("isMeta").and_then(Value::as_bool) == Some(true) {
                    continue;
                }
                let content = record
                    .get("message")
                    .and_then(|m| m.get("content"))
                    .or_else(|| record.get("content"))
                    .or_else(|| record.get("text"));
                let Some(content) = content else {
                    continue;
                };

                // Resolve embedded results before starting a turn for any new user text.
                if let Some(blocks) = content.as_array() {
                    for block in blocks {
                        if string_field(block, "type") == Some("tool_result") {
                            push_tool_result_step(
                                &mut turns,
                                &mut turn_seq,
                                &mut entries,
                                &calls,
                                block,
                                seq,
                                event_time,
                            );
                        }
                    }
                }

                let user_text = extract_message_text(content);
                let clean = user_text.trim().to_owned();
                if !clean.is_empty() {
                    turn_seq += 1;
                    turns.push(QoderParsedTurn::new(turn_seq, event_time));
                    if first_user_text.is_none() {
                        first_user_text = Some(clean.clone());
                    }
                    entries.push(QoderLogEntry {
                        seq,
                        time: event_time,
                        turn: turn_seq,
                        kind: QoderLogEntryKind::User { text: clean },
                    });
                }
            }
            "assistant" => {
                let content = record
                    .get("message")
                    .and_then(|m| m.get("content"))
                    .or_else(|| record.get("content"))
                    .or_else(|| record.get("text"));
                let Some(content) = content else {
                    continue;
                };
                if turns.is_empty() {
                    turn_seq = 1;
                    turns.push(QoderParsedTurn::new(1, event_time));
                }
                let turn = turns.last_mut().expect("turns non-empty");
                turn.touch_time(event_time);
                let current_turn_idx = turn.turn_index;

                if let Some(blocks) = content.as_array() {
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
                                    entries.push(QoderLogEntry {
                                        seq,
                                        time: event_time,
                                        turn: current_turn_idx,
                                        kind: QoderLogEntryKind::Assistant { text: t.to_owned() },
                                    });
                                }
                            }
                            "tool_use" | "tool_call" => {
                                push_tool_use_step(
                                    turn,
                                    &mut entries,
                                    &mut calls,
                                    block,
                                    seq,
                                    event_time,
                                );
                            }
                            _ => {}
                        }
                    }
                } else if let Some(t) = content.as_str()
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
                    entries.push(QoderLogEntry {
                        seq,
                        time: event_time,
                        turn: current_turn_idx,
                        kind: QoderLogEntryKind::Assistant { text: t.to_owned() },
                    });
                }
            }
            "tool_use" | "tool_call" => {
                if turns.is_empty() {
                    turn_seq = 1;
                    turns.push(QoderParsedTurn::new(1, event_time));
                }
                let turn = turns.last_mut().expect("turns non-empty");
                turn.touch_time(event_time);
                push_tool_use_step(turn, &mut entries, &mut calls, &record, seq, event_time);
            }
            "tool_result" => {
                push_tool_result_step(
                    &mut turns,
                    &mut turn_seq,
                    &mut entries,
                    &calls,
                    &record,
                    seq,
                    event_time,
                );
            }
            "result" => {
                let res_text = string_field(&record, "result")
                    .or_else(|| string_field(&record, "response"))
                    .or_else(|| string_field(&record, "text"))
                    .map(str::trim)
                    .filter(|s| !s.is_empty());
                if let Some(t) = res_text {
                    if turns.is_empty() {
                        turn_seq = 1;
                        turns.push(QoderParsedTurn::new(1, event_time));
                    }
                    let turn = turns.last_mut().expect("turns non-empty");
                    turn.touch_time(event_time);
                    let current_turn_idx = turn.turn_index;
                    if turn.assistant_texts.is_empty() {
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
                        entries.push(QoderLogEntry {
                            seq,
                            time: event_time,
                            turn: current_turn_idx,
                            kind: QoderLogEntryKind::Assistant { text: t.to_owned() },
                        });
                    }
                }
            }
            _ => {}
        }
    }

    let created_at = first_at.unwrap_or(0);
    let final_last_at = last_at.max(created_at);

    Ok(ParsedQoderLog {
        session_id,
        cwd: cwd.unwrap_or_default(),
        title: title.or(summary_title),
        created_at,
        last_at: final_last_at,
        turn_count: turn_seq,
        first_user_text,
        last_assistant_text,
        entries,
        turns,
    })
}

pub(crate) fn tool_call_id(block: &Value) -> Option<String> {
    ["tool_use_id", "call_id", "id"]
        .into_iter()
        .filter_map(|key| string_field(block, key))
        .map(str::trim)
        .find(|id| !id.is_empty())
        .map(str::to_owned)
}

fn tool_error(block: &Value) -> Option<&Value> {
    block.get("error").filter(|value| match value {
        Value::Null => false,
        Value::Bool(flag) => *flag,
        Value::Number(code) => code.as_f64() != Some(0.0),
        Value::String(text) => !text.trim().is_empty(),
        Value::Array(items) => !items.is_empty(),
        Value::Object(fields) => !fields.is_empty(),
    })
}

pub(crate) fn tool_result_payload(block: &Value) -> Option<&Value> {
    ["content", "result", "output"]
        .into_iter()
        .filter_map(|key| block.get(key))
        .find(|value| !value.is_null() && !value.as_str().is_some_and(|s| s.trim().is_empty()))
        .or_else(|| tool_error(block))
}

/// Logs and live deltas must agree, including when a failure contradicts a false flag.
pub(crate) fn tool_result_is_error(block: &Value) -> Option<bool> {
    let flag = block.get("is_error").and_then(Value::as_bool);
    let camel_flag = block.get("isError").and_then(Value::as_bool);
    let failed = string_field(block, "status")
        .map(str::trim)
        .is_some_and(|status| {
            status.eq_ignore_ascii_case("error") || status.eq_ignore_ascii_case("failed")
        });
    let nonzero_exit = ["exit_code", "exitCode"].iter().any(|key| {
        block.get(key).is_some_and(|code| {
            code.as_f64().is_some_and(|n| n != 0.0)
                || code
                    .as_str()
                    .is_some_and(|s| s.trim().parse::<i64>().is_ok_and(|n| n != 0))
        })
    });
    if flag == Some(true)
        || camel_flag == Some(true)
        || failed
        || nonzero_exit
        || tool_error(block).is_some()
    {
        Some(true)
    } else {
        flag.or(camel_flag)
    }
}

fn push_tool_use_step(
    turn: &mut QoderParsedTurn,
    entries: &mut Vec<QoderLogEntry>,
    calls: &mut HashMap<String, ToolCallOrigin>,
    block: &Value,
    seq: i64,
    event_time: i64,
) {
    let name = string_field(block, "name")
        .or_else(|| string_field(block, "tool_name"))
        .unwrap_or("tool")
        .to_owned();
    let call_id = tool_call_id(block);
    if let Some(ref cid) = call_id {
        calls.insert(
            cid.clone(),
            ToolCallOrigin {
                turn_index: turn.turn_index,
                name: name.clone(),
            },
        );
    }
    let input_val = block.get("input").or_else(|| block.get("arguments"));
    let args = argument_text(input_val);
    if name.to_ascii_lowercase().contains("flock_send")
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
        entries.push(QoderLogEntry {
            seq,
            time: event_time,
            turn: turn.turn_index,
            kind: QoderLogEntryKind::Tool { text: tool_text },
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

fn push_tool_result_step(
    turns: &mut Vec<QoderParsedTurn>,
    turn_seq: &mut i64,
    entries: &mut Vec<QoderLogEntry>,
    calls: &HashMap<String, ToolCallOrigin>,
    block: &Value,
    seq: i64,
    event_time: i64,
) {
    if turns.is_empty() {
        *turn_seq = 1;
        turns.push(QoderParsedTurn::new(1, event_time));
    }
    let call_id = tool_call_id(block);
    let origin = call_id.as_ref().and_then(|id| calls.get(id));
    // Turns are append-only and numbered from one. A late result must not change
    // the active turn or consume the mapping for subsequent output fragments.
    let turn_index = origin.map_or(*turn_seq, |call| call.turn_index);
    let turn = &mut turns[(turn_index - 1) as usize];
    turn.touch_time(event_time);
    let tool_name = string_field(block, "name")
        .or_else(|| string_field(block, "tool_name"))
        .map(str::to_owned)
        .or_else(|| origin.map(|call| call.name.clone()));
    let is_err = tool_result_is_error(block);
    let output = argument_text(tool_result_payload(block));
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
        entries.push(QoderLogEntry {
            seq,
            time: event_time,
            turn: turn.turn_index,
            kind: QoderLogEntryKind::ToolResult {
                tool_name,
                output,
                is_error: is_err,
            },
        });
    }
}

/// Converts [`ParsedQoderLog`] into a normalized SessionGraph [`ParsedSession`].
pub fn to_parsed_session(
    parsed: &ParsedQoderLog,
    fallback_id: &str,
    workspace_fallback: &str,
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
        decode_workspace_slug(workspace_fallback)
    };

    let title = parsed
        .title
        .as_deref()
        .map(str::trim)
        .filter(|t| !t.is_empty())
        .map(str::to_owned)
        .or_else(|| {
            parsed
                .first_user_text
                .as_deref()
                .and_then(fallback_title_from_text)
        });

    let mut entries = Vec::with_capacity(parsed.entries.len() + 1);
    for e in &parsed.entries {
        match &e.kind {
            QoderLogEntryKind::User { text } => {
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
            QoderLogEntryKind::Assistant { text } => {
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
            QoderLogEntryKind::Tool { text } => {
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
            QoderLogEntryKind::ToolResult {
                tool_name,
                output,
                is_error,
            } => {
                let text = format_tool_result_text(tool_name.as_deref(), None, *is_error, output);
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
        origin: Some(QODER_PEER_ID.to_owned()),
        agent_preset: None,
        turns: parsed.turn_count,
        entries,
    }
}

/// Extracts a per-turn [`WorkRecordResult`] directly from a Qoder JSONL log file.
pub fn extract_work_record_from_qoder_log(
    source_path: &Path,
    req: &WorkRecordRequest,
) -> flock_sessiongraph::Result<Option<WorkRecordResult>> {
    let parsed = match parse_qoder_log_file(source_path) {
        Ok(p) => p,
        Err(reason) => {
            return Ok(Some(WorkRecordResult {
                available: false,
                source: Some(QODER_PEER_ID.to_owned()),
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
            source: Some(QODER_PEER_ID.to_owned()),
            session_id: Some(req.session_id.clone()),
            turn: None,
            steps: Vec::new(),
            note: Some("No model work steps recorded in Qoder log".to_owned()),
        }));
    }

    let target_ms = req.target_time_ms.map(normalize_epoch_ms);
    let max_steps = req.max_steps.unwrap_or(DEFAULT_MAX_WORK_STEPS).max(1);
    let selected = select_matching_turn(&parsed.turns, target_ms, req.message_content.as_deref());

    let Some(turn) = selected else {
        return Ok(Some(WorkRecordResult {
            available: false,
            source: Some(QODER_PEER_ID.to_owned()),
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
        source: Some(QODER_PEER_ID.to_owned()),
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
    turns: &'a [QoderParsedTurn],
    target_ms: Option<i64>,
    message_content: Option<&str>,
) -> Option<&'a QoderParsedTurn> {
    let content_needle = message_content
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(normalize_match_text);

    let mut best: Option<(&QoderParsedTurn, i64, u64)> = None;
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
                    u64::MAX / 4
                } else if target >= turn.start_time && target <= turn.end_time {
                    0
                } else {
                    target
                        .abs_diff(turn.start_time)
                        .min(target.abs_diff(turn.end_time))
                }
            }
            None => 0,
        };

        if content_score == 0 && target_ms.is_some() && time_distance > TIME_MATCH_WINDOW_MS {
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

fn extract_message_text(content: &Value) -> String {
    match content {
        Value::String(text) => text.clone(),
        Value::Array(blocks) => {
            let parts: Vec<&str> = blocks
                .iter()
                .filter(|b| {
                    matches!(
                        string_field(b, "type"),
                        Some("text") | Some("input_text") | None
                    )
                })
                .filter_map(|b| string_field(b, "text").or_else(|| b.as_str()))
                .filter(|t| !t.is_empty())
                .collect();
            parts.join("\n")
        }
        _ => String::new(),
    }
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

fn has_drive_root(path: &str) -> bool {
    matches!(path.as_bytes(), [letter, b':', b'/' | b'\\', ..] if letter.is_ascii_alphabetic())
}

/// Normalize log paths lexically, even when the host uses a different path syntax.
/// Keep parent components intact since resolving them can depend on symlinks.
pub fn normalize_workspace_path(path: &str) -> String {
    let slashes = path.trim().replace('\\', "/");
    let device = slashes
        .strip_prefix("//?/")
        .or_else(|| slashes.strip_prefix("//./"));
    let path = device.unwrap_or(&slashes);
    let unc_device = device.is_some()
        && path
            .get(..4)
            .is_some_and(|s| s.eq_ignore_ascii_case("UNC/"));
    let unc = unc_device || (path.starts_with("//") && !path.starts_with("///") && path.len() > 2);
    let (root, rest) = if unc_device {
        ("//", &path[4..])
    } else if unc {
        ("//", &path[2..])
    } else if has_drive_root(path) {
        path.split_at(3)
    } else if path.starts_with('/') {
        ("/", path)
    } else {
        ("", path)
    };

    let mut normalized = String::with_capacity(path.len());
    normalized.push_str(root);
    let mut count = 0;
    for part in rest.split('/').filter(|p| !p.is_empty() && *p != ".") {
        if count != 0 {
            normalized.push('/');
        }
        normalized.push_str(part);
        count += 1;
    }
    if unc && count == 2 {
        normalized.push('/');
    }
    normalized
}

/// Build a comparison key without changing the display spelling of a logged workspace.
pub fn workspace_path_key(path: &str) -> String {
    let mut key = normalize_workspace_path(path);
    if has_drive_root(&key) || key.starts_with("//") {
        key.make_ascii_lowercase();
    }
    key
}

/// A project folder name cannot be decoded reliably. Only trust absolute fallbacks.
pub fn decode_workspace_slug(slug: &str) -> String {
    let raw = slug.trim();
    if !raw.starts_with('/') && !raw.starts_with(r"\\") && !has_drive_root(raw) {
        return String::new();
    }
    let path = normalize_workspace_path(raw);
    let absolute = if let Some(unc) = path.strip_prefix("//") {
        unc.split('/').filter(|p| !p.is_empty()).take(2).count() == 2
    } else {
        path.starts_with('/') || has_drive_root(&path)
    };
    if absolute { path } else { String::new() }
}

fn string_field<'a>(value: &'a Value, key: &str) -> Option<&'a str> {
    value.get(key).and_then(Value::as_str)
}

fn time_field(record: &Value) -> Option<i64> {
    for key in ["timestamp", "created_at", "createdAt", "time", "ts"] {
        let Some(v) = record.get(key) else {
            continue;
        };
        if let Some(s) = v.as_str()
            && let Ok(dt) = DateTime::parse_from_rfc3339(s)
        {
            return Some(dt.timestamp_millis());
        }
        if let Some(n) = v.as_i64()
            && n > 0
        {
            return Some(normalize_epoch_ms(n));
        }
    }
    None
}

/// Normalizes Unix seconds or milliseconds into milliseconds.
pub fn normalize_epoch_ms(ts: i64) -> i64 {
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

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use tempfile::TempDir;

    fn parse_bytes(bytes: &[u8]) -> ParsedQoderLog {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("log.jsonl");
        fs::write(&path, bytes).unwrap();
        parse_qoder_log_file(&path).unwrap()
    }

    #[test]
    fn bad_utf8_record_does_not_hide_later_records() {
        let log = parse_bytes(
            b"{\"type\":\"user\",\"content\":\"\xff\"}\n{\"type\":\"user\",\"content\":\"ok\"}\n",
        );
        assert_eq!(log.turn_count, 1);
        assert_eq!(log.entries[0].seq, 2);
        assert_eq!(log.first_user_text.as_deref(), Some("ok"));
    }

    #[test]
    fn truncated_multibyte_tail_keeps_complete_records() {
        for ch in ["星", "🌏"] {
            for cut in 1..ch.len() {
                let mut bytes =
                    b"{\"type\":\"user\",\"text\":\"ok\"}\n{\"type\":\"assistant\",\"text\":\""
                        .to_vec();
                bytes.extend_from_slice(&ch.as_bytes()[..cut]);
                let log = parse_bytes(&bytes);
                assert_eq!(log.entries.len(), 1);
                assert_eq!(log.first_user_text.as_deref(), Some("ok"));
                assert!(log.last_assistant_text.is_none());
            }
        }
    }

    #[test]
    fn crlf_and_unterminated_utf8_records_are_valid() {
        let text = concat!(
            "{\"type\":\"user\",\"content\":\"你好🌏\"}\r\n",
            "{\"type\":\"assistant\",\"text\":\"收到📌\"}"
        );
        let log = parse_bytes(text.as_bytes());
        assert_eq!(log.first_user_text.as_deref(), Some("你好🌏"));
        assert_eq!(log.last_assistant_text.as_deref(), Some("收到📌"));
        assert_eq!(log.entries, parse_qoder_jsonl(text).entries);
    }

    #[test]
    fn line_limit_is_inclusive_with_or_without_lf() {
        let row = r#"{"type":"user","text":"ok"}"#;
        let exact = row.to_owned() + &" ".repeat(MAX_LOG_LINE_BYTES - row.len());
        let log = parse_qoder_jsonl(&format!("{exact}\n{exact} \n{exact}"));
        assert_eq!(log.entries.len(), 2);
        assert_eq!(log.entries[0].seq, 1);
        assert_eq!(log.entries[1].seq, 3);
    }

    #[test]
    fn oversized_line_is_drained_once_even_with_a_valid_json_suffix() {
        // Generate the padding on demand so neither the fixture nor the parser
        // needs a buffer the size of the discarded line.
        let stream = io::repeat(b' ')
            .take((MAX_LOG_LINE_BYTES * 8) as u64)
            .chain(&b"{\"type\":\"user\",\"text\":\"drop\"}\n{\"type\":\"user\",\"text\":\"keep\"}"[..]);
        let log = parse_qoder_reader(BufReader::with_capacity(509, stream)).unwrap();
        assert_eq!(log.turn_count, 1);
        assert_eq!(log.entries[0].seq, 2);
        assert_eq!(log.first_user_text.as_deref(), Some("keep"));
    }

    #[test]
    fn workspace_roots_and_separators_are_host_independent() {
        for (raw, expected) in [
            ("///a//./b/", "/a/b"),
            ("/Repos//Alpha/./", "/Repos/Alpha"),
            ("////", "/"),
            (r"\\server\share\dir", "//server/share/dir"),
            (r"\\server\share\", "//server/share/"),
            (r"\\?\UNC\server\share\.\dir\", "//server/share/dir"),
            (r"\\?\C:\Repo\.\sub\", "C:/Repo/sub"),
            (r"\\.\D:\Repo\\thing\", "D:/Repo/thing"),
            ("C:////./", "C:/"),
            ("/repo/../other/", "/repo/../other"),
        ] {
            assert_eq!(normalize_workspace_path(raw), expected, "{raw}");
            assert_eq!(normalize_workspace_path(expected), expected);
            assert_eq!(decode_workspace_slug(raw), expected, "{raw}");
        }
        assert_eq!(workspace_path_key(r"\\?\C:\Repo\.\Sub\"), "c:/repo/sub");
        assert_ne!(workspace_path_key("/Repo"), workspace_path_key("/repo"));
        assert_ne!(workspace_path_key("C:/"), workspace_path_key("C:"));
    }

    #[test]
    fn only_absolute_paths_can_replace_a_missing_workspace() {
        for slug in [
            "",
            "repo-alpha",
            "-work-repo-alpha",
            "plain/name",
            r"plain\name",
            "C:relative",
            "1:/name",
            r"\rooted",
            "//server",
            "./C:/fake",
        ] {
            assert_eq!(decode_workspace_slug(slug), "", "{slug}");
        }
        let limits = ParseLimits {
            max_entry_chars: 100,
            tool_call_chars: 100,
        };
        let log = parse_qoder_jsonl(r#"{"type":"user","text":"hello","workspace":"repo-alpha"}"#);
        assert!(log.cwd.is_empty());
        let working_dir = parse_qoder_jsonl(
            r#"{"cwd":"","workspace":"repo-alpha","workingDir":"/work//Alpha/."}"#,
        );
        assert_eq!(working_dir.cwd, "/work/Alpha");
        assert!(
            to_parsed_session(&log, "id", "repo-alpha", 0, &limits)
                .cwd
                .is_empty()
        );
        assert_eq!(
            to_parsed_session(&log, "id", r"\\?\C:\Repo\.\sub\", 0, &limits).cwd,
            "C:/Repo/sub"
        );
    }

    #[test]
    fn late_results_stay_with_the_call_without_switching_the_active_turn() {
        let rows = [
            r#"{"type":"user","text":"first","time":1}"#,
            r#"{"type":"assistant","content":[{"type":"tool_use","id":"a","name":"Read"}]}"#,
            r#"{"type":"user","text":"second","time":2}"#,
            r#"{"type":"tool_call","call_id":"b","name":"Write"}"#,
            r#"{"type":"tool_result","call_id":"b","output":"early","time":3}"#,
            r#"{"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"a","content":"late"}]},"time":5}"#,
            r#"{"type":"tool_result","call_id":"unknown","output":"orphan","time":6}"#,
            r#"{"type":"tool_result","call_id":"a","result":"more","time":7}"#,
            r#"{"type":"tool_result","output":"no ID","time":8}"#,
            r#"{"type":"assistant","text":"done","time":9}"#,
        ].join("\n");
        let log = parse_qoder_jsonl(&rows);
        assert_eq!(log.turn_count, 2);
        let first = &log.turns[0];
        let second = &log.turns[1];
        assert_eq!((first.end_time, second.end_time), (7000, 9000));
        assert_eq!(first.steps.len(), 3);
        for step in &first.steps[1..] {
            assert_eq!(step.call_id.as_deref(), Some("a"));
            assert_eq!(step.tool_name.as_deref(), Some("Read"));
        }
        assert_eq!(second.steps[1].tool_name.as_deref(), Some("Write"));
        assert_eq!(second.steps[2].call_id.as_deref(), Some("unknown"));
        assert_eq!(second.steps[3].call_id, None);
        assert_eq!(second.assistant_texts, ["done"]);

        let dir = TempDir::new().unwrap();
        let path = dir.path().join("turns.jsonl");
        fs::write(&path, rows).unwrap();
        let record = extract_work_record_from_qoder_log(
            &path,
            &WorkRecordRequest {
                source: Some("qoder".into()),
                session_id: "turns".into(),
                message_content: None,
                target_time_ms: Some(1),
                max_steps: None,
            },
        )
        .unwrap()
        .unwrap();
        assert_eq!(record.turn, Some(1));
        assert_eq!(record.steps, first.steps);

        let parsed = to_parsed_session(
            &log,
            "id",
            "",
            0,
            &ParseLimits {
                max_entry_chars: 200,
                tool_call_chars: 200,
            },
        );
        let turns: Vec<_> = parsed
            .entries
            .iter()
            .filter(|entry| entry.kind == "tool_result")
            .map(|entry| (entry.seq, entry.turn))
            .collect();
        assert_eq!(
            turns,
            [
                (5, Some(2)),
                (6, Some(1)),
                (7, Some(2)),
                (8, Some(1)),
                (9, Some(2))
            ]
        );
    }

    #[test]
    fn tool_error_signals_agree_in_logs_and_streams() {
        use crate::QoderStreamParser;
        use serde_json::json;

        for mut result in [
            json!({"is_error":true}),
            json!({"isError":true}),
            json!({"status":"ErRoR"}),
            json!({"status":"FAILED"}),
            json!({"exit_code":-1}),
            json!({"exitCode":2}),
            json!({"exitCode":"3","is_error":false}),
            json!({"error":"unavailable","content":null}),
            json!({"error":{"message":"unavailable"}}),
            json!({"is_error":false,"isError":true}),
        ] {
            result["type"] = json!("tool_result");
            result["name"] = json!("flock_send");
            let line = result.to_string();
            let log = parse_qoder_jsonl(&line);
            let step = &log.turns[0].steps[0];
            assert_eq!(step.is_error, Some(true), "{line}");
            if let Some(error) = result["error"].as_str() {
                assert_eq!(step.tool_output.as_deref(), Some(error));
            }
            assert!(matches!(
                log.entries[0].kind,
                QoderLogEntryKind::ToolResult {
                    is_error: Some(true),
                    ..
                }
            ));
            let mut stream = QoderStreamParser::new("qoder", "session", None, None);
            let deltas = stream.parse_line(&line);
            assert_eq!(deltas[0].is_error, step.is_error, "{line}");
            assert!(!stream.sent_via_flock_send(), "{line}");
            stream.parse_line(r#"{"type":"result","result":"recovered"}"#);
            let summary = stream.finish();
            assert!(!summary.is_error, "{line}");
            assert_eq!(summary.final_response.as_deref(), Some("recovered"));
        }
    }

    #[test]
    fn embedded_tool_failure_and_final_run_failure_are_distinct() {
        let mut stream = crate::QoderStreamParser::new("qoder", "session", None, None);
        let deltas = stream.parse_line(
            r#"{"type":"user","message":{"content":[{"type":"tool_result","name":"flock_send","status":"FAILED"}]}}"#,
        );
        assert_eq!(deltas[0].is_error, Some(true));
        assert!(!stream.sent_via_flock_send());
        stream.parse_line(r#"{"type":"result","is_error":true,"result":"stopped"}"#);
        let summary = stream.finish();
        assert!(summary.is_error);
        assert_eq!(summary.error_message.as_deref(), Some("stopped"));
    }

    #[test]
    fn empty_errors_and_zero_exits_do_not_indicate_failure() {
        use serde_json::json;

        for empty in [
            json!(null),
            json!(" "),
            json!({}),
            json!([]),
            json!(false),
            json!(0),
        ] {
            let block = json!({"exitCode":0,"exit_code":"0","status":"ok","error":empty});
            assert_eq!(tool_result_is_error(&block), None);
        }
        assert_eq!(tool_result_is_error(&json!({"isError":false})), Some(false));
        assert_eq!(
            tool_result_is_error(&json!({"is_error":false})),
            Some(false)
        );
    }
}
