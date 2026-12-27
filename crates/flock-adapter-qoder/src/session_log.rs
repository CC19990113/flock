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
use std::fs;
use std::path::Path;

const MAX_WORK_STEP_CHARS: usize = 8_000;
const DEFAULT_MAX_WORK_STEPS: usize = 100;
const TIME_MATCH_WINDOW_MS: i64 = 10 * 60 * 1_000;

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

/// Reads and parses a Qoder JSONL transcript file (strictly read-only).
pub fn parse_qoder_log_file(path: &Path) -> Result<ParsedQoderLog, String> {
    let text = fs::read_to_string(path).map_err(|e| format!("read {}: {e}", path.display()))?;
    Ok(parse_qoder_jsonl(&text))
}

/// Parses Qoder JSONL text in a single pass.
pub fn parse_qoder_jsonl(text: &str) -> ParsedQoderLog {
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
            && let Some(sid) = string_field(&record, "session_id")
                .or_else(|| string_field(&record, "sessionId"))
                .or_else(|| string_field(&record, "conversation_id"))
                .or_else(|| string_field(&record, "conversationId"))
                .map(str::trim)
                .filter(|s| !s.is_empty())
        {
            session_id = Some(sid.to_owned());
        }
        if cwd.is_none()
            && let Some(dir) = string_field(&record, "cwd")
                .or_else(|| string_field(&record, "workspace"))
                .or_else(|| string_field(&record, "working_dir"))
                .or_else(|| string_field(&record, "workingDir"))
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

                // Record embedded tool_result blocks into the active turn's WorkRecord steps.
                if let Some(blocks) = content.as_array() {
                    for block in blocks {
                        if string_field(block, "type") == Some("tool_result") {
                            push_tool_result_step(
                                &mut turns,
                                &mut turn_seq,
                                &mut entries,
                                &tool_names,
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
                                    &mut tool_names,
                                    block,
                                    seq,
                                    event_time,
                                    current_turn_idx,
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
                let current_turn_idx = turn.turn_index;
                push_tool_use_step(
                    turn,
                    &mut entries,
                    &mut tool_names,
                    &record,
                    seq,
                    event_time,
                    current_turn_idx,
                );
            }
            "tool_result" => {
                push_tool_result_step(
                    &mut turns,
                    &mut turn_seq,
                    &mut entries,
                    &tool_names,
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

    ParsedQoderLog {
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
    }
}

#[allow(clippy::too_many_arguments)]
fn push_tool_use_step(
    turn: &mut QoderParsedTurn,
    entries: &mut Vec<QoderLogEntry>,
    tool_names: &mut HashMap<String, String>,
    block: &Value,
    seq: i64,
    event_time: i64,
    current_turn_idx: i64,
) {
    let name = string_field(block, "name")
        .or_else(|| string_field(block, "tool_name"))
        .unwrap_or("tool")
        .to_owned();
    let call_id = string_field(block, "id")
        .or_else(|| string_field(block, "tool_use_id"))
        .or_else(|| string_field(block, "call_id"))
        .map(str::to_owned);
    if let Some(ref cid) = call_id {
        tool_names.insert(cid.clone(), name.clone());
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
            turn: current_turn_idx,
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

#[allow(clippy::too_many_arguments)]
fn push_tool_result_step(
    turns: &mut Vec<QoderParsedTurn>,
    turn_seq: &mut i64,
    entries: &mut Vec<QoderLogEntry>,
    tool_names: &HashMap<String, String>,
    block: &Value,
    seq: i64,
    event_time: i64,
) {
    if turns.is_empty() {
        *turn_seq = 1;
        turns.push(QoderParsedTurn::new(1, event_time));
    }
    let turn = turns.last_mut().expect("turns non-empty");
    turn.touch_time(event_time);
    let call_id = string_field(block, "tool_use_id")
        .or_else(|| string_field(block, "call_id"))
        .or_else(|| string_field(block, "id"))
        .map(str::to_owned);
    let tool_name = string_field(block, "name")
        .or_else(|| string_field(block, "tool_name"))
        .map(str::to_owned)
        .or_else(|| {
            call_id
                .as_ref()
                .and_then(|cid| tool_names.get(cid).cloned())
        });
    let output = argument_text(
        block
            .get("content")
            .or_else(|| block.get("result"))
            .or_else(|| block.get("output")),
    );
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
                let text = format_tool_result_text(
                    tool_name.as_deref(),
                    None,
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

    let mut best: Option<(&QoderParsedTurn, i64, i64)> = None;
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

/// Decodes a dash-encoded project folder slug fallback when `cwd` is absent from the JSONL.
pub fn decode_workspace_slug(slug: &str) -> String {
    let trimmed = slug.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    if trimmed.starts_with('/') || trimmed.contains('\\') || trimmed.contains(':') {
        return trimmed.to_owned();
    }
    trimmed.to_owned()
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
