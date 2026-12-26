//! Unified DSH zstd JSONL session log parser shared by [`crate::sessiongraph::DshSessionScanner`]
//! and on-demand [`WorkRecordResult`] extraction (zero duplication).

use crate::layout::DSH_PEER_ID;
use flock_sessiongraph::decode::decompress_session_log;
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

/// Returns the DSH log format version for a filename inside a session directory:
/// - `session.v<N>.jsonl.zstd` -> `Some(N)` (e.g. `session.v4.jsonl.zstd` -> `Some(4)`)
/// - `session.jsonl.zstd` -> `Some(0)` (legacy v0–v2 format)
/// - Any other filename -> `None`
pub fn log_version(file_name: &str) -> Option<u32> {
    if file_name == "session.jsonl.zstd" {
        return Some(0);
    }
    let rest = file_name.strip_prefix("session.v")?;
    let digits = rest.strip_suffix(".jsonl.zstd")?;
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    digits.parse().ok()
}

/// Parsed line-0 `{"type": "session", ...}` header from a DSH log.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DshSessionHeader {
    pub id: Option<String>,
    pub version: Option<u32>,
    pub cwd: Option<String>,
    pub created_at: Option<i64>,
    pub parent_session: Option<String>,
    pub origin: Option<String>,
    pub agent_preset: Option<String>,
    pub delegation_depth: Option<i64>,
}

/// Semantic event kinds decoded in a single pass over a DSH JSONL log.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DshLogEventKind {
    TurnStart {
        turn: i64,
    },
    SessionTitle {
        title: String,
    },
    UserMessage {
        text: String,
        is_human: bool,
    },
    AssistantMessage {
        reasoning_blocks: Vec<String>,
        text_blocks: Vec<String>,
    },
    ToolCall {
        call_id: Option<String>,
        name: String,
        arguments_text: String,
        flock_send_content: Option<String>,
    },
    ToolResult {
        call_id: Option<String>,
        tool_name: Option<String>,
        status: Option<String>,
        output: String,
        is_error: Option<bool>,
    },
}

/// One parsed event from a DSH session log.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DshLogEvent {
    pub seq: i64,
    pub time: i64,
    pub turn: Option<i64>,
    pub kind: DshLogEventKind,
}

/// One conversational turn aggregated during the single-pass parse (for WorkRecord extraction).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DshParsedTurn {
    pub turn_index: i64,
    pub start_time: i64,
    pub end_time: i64,
    pub steps: Vec<WorkRecordStep>,
    pub assistant_texts: Vec<String>,
    pub flock_send_contents: Vec<String>,
}

impl DshParsedTurn {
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

/// Complete single-pass parse of a DSH session log.
#[derive(Debug, Clone, Default)]
pub struct ParsedDshLog {
    pub header: DshSessionHeader,
    pub events: Vec<DshLogEvent>,
    pub turns: Vec<DshParsedTurn>,
    /// Last explicit `session/title` recorded: `(title, seq, time)`.
    pub explicit_title: Option<(String, i64, i64)>,
    /// First non-empty human user message text (for fallback title derivation).
    pub first_user_text: Option<String>,
    pub first_event_time: Option<i64>,
    pub last_event_time: Option<i64>,
    /// Number of explicit `turn/start` events observed.
    pub turn_start_count: i64,
}

/// Parses a DSH session log file on disk (multi-frame `.zstd`/`.zst` or plain JSONL fallback).
pub fn parse_dsh_log_file(path: &Path) -> Result<ParsedDshLog, String> {
    let buffer = fs::read(path).map_err(|e| format!("read {}: {e}", path.display()))?;
    let name = path.to_string_lossy();
    if name.ends_with(".zstd") || name.ends_with(".zst") {
        parse_dsh_zstd_bytes(&buffer)
    } else {
        Ok(parse_dsh_jsonl(&String::from_utf8_lossy(&buffer)))
    }
}

/// Decompresses multi-frame zstd bytes using `flock_sessiongraph::decode::decompress_session_log`
/// and parses the JSONL payload in a single pass.
pub fn parse_dsh_zstd_bytes(bytes: &[u8]) -> Result<ParsedDshLog, String> {
    let raw = decompress_session_log(bytes)?;
    Ok(parse_dsh_jsonl(&String::from_utf8_lossy(&raw)))
}

/// Single-pass parser for decompressed DSH JSONL text.
pub fn parse_dsh_jsonl(text: &str) -> ParsedDshLog {
    let mut parsed = ParsedDshLog::default();

    let first_non_empty = text
        .split('\n')
        .enumerate()
        .find(|(_, line)| !line.trim().is_empty())
        .map(|(index, _)| index);

    let mut start_line = 0usize;
    if let Some(idx) = first_non_empty {
        let record = text.split('\n').nth(idx).and_then(parse_record);
        if record
            .as_ref()
            .and_then(|r| string_field(r, "type"))
            == Some("session")
        {
            if let Some(ref hdr) = record {
                parsed.header = DshSessionHeader {
                    id: non_empty_string_field(hdr, "id").map(str::to_owned),
                    version: number_field(hdr, "version").and_then(|v| u32::try_from(v).ok()),
                    cwd: non_empty_string_field(hdr, "cwd").map(str::to_owned),
                    created_at: number_field(hdr, "createdAt"),
                    parent_session: non_empty_string_field(hdr, "parentSession").map(str::to_owned),
                    origin: non_empty_string_field(hdr, "origin").map(str::to_owned),
                    agent_preset: non_empty_string_field(hdr, "agentPreset").map(str::to_owned),
                    delegation_depth: number_field(hdr, "delegationDepth"),
                };
            }
            start_line = idx + 1;
        } else {
            start_line = idx;
        }
    }

    let mut last_time = parsed.header.created_at.unwrap_or(0);
    let mut tool_names: HashMap<String, String> = HashMap::new();

    for (rel_idx, raw_line) in text.split('\n').skip(start_line).enumerate() {
        let line = raw_line.trim();
        if line.is_empty() {
            continue;
        }
        let Some(record) = parse_record(line) else {
            continue;
        };

        let seq = number_field(&record, "seq").unwrap_or((start_line + rel_idx + 1) as i64);
        let explicit_time = number_field(&record, "time");
        if let Some(t) = explicit_time {
            parsed.first_event_time.get_or_insert(t);
            if t > last_time {
                last_time = t;
            }
            if parsed.last_event_time.is_none_or(|prev| t > prev) {
                parsed.last_event_time = Some(t);
            }
        }
        let event_time = explicit_time.unwrap_or(last_time);
        let data = record.get("data");
        let turn_num = data.and_then(|d| number_field(d, "turn"));

        match string_field(&record, "type").unwrap_or("") {
            "turn/start" => {
                parsed.turn_start_count += 1;
                let turn_idx = turn_num.unwrap_or((parsed.turns.len() + 1) as i64);
                parsed.turns.push(DshParsedTurn::new(turn_idx, event_time));
                parsed.events.push(DshLogEvent {
                    seq,
                    time: event_time,
                    turn: Some(turn_idx),
                    kind: DshLogEventKind::TurnStart { turn: turn_idx },
                });
            }
            "session/title" => {
                if let Some(title_str) = data
                    .and_then(|d| non_empty_string_field(d, "title"))
                    .map(str::to_owned)
                {
                    parsed.explicit_title = Some((title_str.clone(), seq, event_time));
                    parsed.events.push(DshLogEvent {
                        seq,
                        time: event_time,
                        turn: None,
                        kind: DshLogEventKind::SessionTitle { title: title_str },
                    });
                }
            }
            "user/message" => {
                let source_kind = data
                    .and_then(|d| d.get("source"))
                    .and_then(|s| string_field(s, "kind"));
                let is_human = source_kind == Some("user");
                let text = extract_text_blocks(data.and_then(|d| d.get("content")));
                if is_human && !text.trim().is_empty() && parsed.first_user_text.is_none() {
                    parsed.first_user_text = Some(text.clone());
                }
                if !text.is_empty() {
                    parsed.events.push(DshLogEvent {
                        seq,
                        time: event_time,
                        turn: turn_num,
                        kind: DshLogEventKind::UserMessage { text, is_human },
                    });
                }
            }
            "assistant/message" => {
                let Some(blocks) = data
                    .and_then(|d| d.get("message"))
                    .and_then(|m| m.get("content"))
                    .and_then(Value::as_array)
                else {
                    continue;
                };
                let mut reasoning_blocks = Vec::new();
                let mut text_blocks = Vec::new();
                let turn = ensure_turn(&mut parsed.turns, event_time);
                turn.touch_time(event_time);

                for block in blocks {
                    match string_field(block, "type").unwrap_or("") {
                        "reasoning" => {
                            if let Some(t) = string_field(block, "text") {
                                if !t.trim().is_empty() {
                                    reasoning_blocks.push(t.to_owned());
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
                        }
                        "text" => {
                            if let Some(t) = string_field(block, "text") {
                                if !t.trim().is_empty() {
                                    text_blocks.push(t.to_owned());
                                    turn.assistant_texts.push(t.to_owned());
                                }
                            }
                        }
                        _ => {}
                    }
                }

                if !reasoning_blocks.is_empty() || !text_blocks.is_empty() {
                    parsed.events.push(DshLogEvent {
                        seq,
                        time: event_time,
                        turn: turn_num,
                        kind: DshLogEventKind::AssistantMessage {
                            reasoning_blocks,
                            text_blocks,
                        },
                    });
                }
            }
            "tool/call" => {
                let Some(d) = data else {
                    continue;
                };
                let name = string_field(d, "name").unwrap_or("tool").to_owned();
                let call_id = string_field(d, "callId")
                    .or_else(|| string_field(d, "id"))
                    .map(str::to_owned);
                let args_val = d.get("arguments");
                let arguments_text = argument_text(args_val);
                let flock_send_content = if name == "flock_send" || name.ends_with("flock_send") {
                    extract_flock_send_content(args_val)
                } else {
                    None
                };

                let turn = ensure_turn(&mut parsed.turns, event_time);
                turn.touch_time(event_time);
                if let Some(ref content) = flock_send_content {
                    turn.flock_send_contents.push(content.clone());
                }
                turn.steps.push(WorkRecordStep {
                    seq,
                    time: event_time,
                    kind: WorkStepKind::ToolCall,
                    text: None,
                    call_id: call_id.clone(),
                    tool_name: Some(name.clone()),
                    tool_input: (!arguments_text.trim().is_empty()).then_some(arguments_text.clone()),
                    tool_output: None,
                    is_error: None,
                });

                if let Some(ref cid) = call_id {
                    tool_names.insert(cid.clone(), name.clone());
                }

                parsed.events.push(DshLogEvent {
                    seq,
                    time: event_time,
                    turn: turn_num,
                    kind: DshLogEventKind::ToolCall {
                        call_id,
                        name,
                        arguments_text,
                        flock_send_content,
                    },
                });
            }
            "tool/result" => {
                let Some(d) = data else {
                    continue;
                };
                let msg = d.get("message");
                let call_id = msg
                    .and_then(|m| string_field(m, "toolCallId"))
                    .or_else(|| {
                        msg.and_then(|m| m.get("source"))
                            .and_then(|s| string_field(s, "callId"))
                    })
                    .or_else(|| string_field(d, "callId"))
                    .map(str::to_owned);
                let tool_name = msg
                    .and_then(|m| string_field(m, "toolName").or_else(|| string_field(m, "name")))
                    .or_else(|| string_field(d, "toolName"))
                    .or_else(|| string_field(d, "name"))
                    .map(str::to_owned)
                    .or_else(|| call_id.as_ref().and_then(|cid| tool_names.get(cid).cloned()));
                let status = msg
                    .and_then(|m| string_field(m, "status"))
                    .or_else(|| string_field(d, "status"))
                    .map(str::to_owned);
                let output = msg
                    .and_then(|m| m.get("content").or_else(|| m.get("output")))
                    .or_else(|| data.and_then(|d| d.get("content")))
                    .or_else(|| data.and_then(|d| d.get("output")))
                    .or_else(|| data.and_then(|d| d.get("result")))
                    .map(extract_text_from_value)
                    .unwrap_or_default();
                let is_error = msg
                    .and_then(|m| m.get("isError").and_then(Value::as_bool))
                    .or_else(|| d.get("isError").and_then(Value::as_bool))
                    .or_else(|| d.get("is_error").and_then(Value::as_bool));

                let turn = ensure_turn(&mut parsed.turns, event_time);
                turn.touch_time(event_time);
                turn.steps.push(WorkRecordStep {
                    seq,
                    time: event_time,
                    kind: WorkStepKind::ToolResult,
                    text: None,
                    call_id: call_id.clone(),
                    tool_name: tool_name.clone(),
                    tool_input: None,
                    tool_output: (!output.trim().is_empty()).then_some(output.clone()),
                    is_error,
                });

                parsed.events.push(DshLogEvent {
                    seq,
                    time: event_time,
                    turn: turn_num,
                    kind: DshLogEventKind::ToolResult {
                        call_id,
                        tool_name,
                        status,
                        output,
                        is_error,
                    },
                });
            }
            _ => {}
        }
    }

    parsed
}

/// Converts a [`ParsedDshLog`] into a [`ParsedSession`] for Flock SessionGraph indexing.
pub fn to_parsed_session(
    parsed: &ParsedDshLog,
    fallback_id: &str,
    workspace_fallback: &str,
    fallback_mtime_ms: i64,
    limits: &ParseLimits,
) -> ParsedSession {
    let id = parsed
        .header
        .id
        .clone()
        .unwrap_or_else(|| fallback_id.to_owned());
    let cwd = parsed
        .header
        .cwd
        .clone()
        .unwrap_or_else(|| workspace_fallback.to_owned());

    let mut created_at = parsed
        .header
        .created_at
        .filter(|&t| t > 0)
        .or_else(|| parsed.first_event_time.filter(|&t| t > 0))
        .unwrap_or(0);
    let mut last_at = parsed
        .last_event_time
        .filter(|&t| t > 0)
        .unwrap_or(created_at);

    if fallback_mtime_ms > 0 {
        if created_at == 0 {
            created_at = fallback_mtime_ms;
        }
        if last_at == 0 {
            last_at = fallback_mtime_ms;
        }
    }
    if last_at < created_at {
        last_at = created_at;
    }

    let mut entries: Vec<ParsedEntry> = Vec::new();
    for event in &parsed.events {
        match &event.kind {
            DshLogEventKind::UserMessage { text, is_human } if *is_human => {
                push_entry(
                    &mut entries,
                    "user",
                    text,
                    event.seq,
                    event.time,
                    event.turn,
                    limits.max_entry_chars,
                );
            }
            DshLogEventKind::AssistantMessage { text_blocks, .. } => {
                for text in text_blocks {
                    push_entry(
                        &mut entries,
                        "assistant",
                        text,
                        event.seq,
                        event.time,
                        event.turn,
                        limits.max_entry_chars,
                    );
                }
            }
            DshLogEventKind::ToolCall {
                name,
                arguments_text,
                ..
            } => {
                let text = if arguments_text.is_empty() {
                    name.clone()
                } else {
                    format!("{name} {arguments_text}")
                };
                push_entry(
                    &mut entries,
                    "tool",
                    &text,
                    event.seq,
                    event.time,
                    event.turn,
                    limits.tool_call_chars,
                );
            }
            DshLogEventKind::ToolResult {
                tool_name,
                status,
                output,
                is_error,
                ..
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
                        event.seq,
                        event.time,
                        event.turn,
                        limits.tool_call_chars,
                    );
                }
            }
            _ => {}
        }
    }

    let (title, title_seq, title_time) = match &parsed.explicit_title {
        Some((t, seq, time)) => (Some(t.clone()), *seq, *time),
        None => {
            let fallback = parsed
                .first_user_text
                .as_deref()
                .and_then(fallback_title_from_text);
            (fallback, 0, last_at)
        }
    };

    if let Some(ref t) = title {
        push_entry(
            &mut entries,
            "title",
            t.trim(),
            title_seq,
            title_time,
            None,
            limits.max_entry_chars,
        );
    }

    let turns = if parsed.turn_start_count > 0 {
        parsed.turn_start_count
    } else {
        parsed.turns.len() as i64
    };

    ParsedSession {
        id,
        cwd,
        created_at,
        last_at,
        title,
        parent_session: parsed.header.parent_session.clone(),
        origin: parsed.header.origin.clone(),
        agent_preset: parsed.header.agent_preset.clone(),
        turns,
        entries,
    }
}

/// Extracts a per-turn [`WorkRecordResult`] directly from a DSH session log file.
pub fn extract_work_record_from_dsh_log(
    source_path: &Path,
    req: &WorkRecordRequest,
) -> flock_sessiongraph::Result<Option<WorkRecordResult>> {
    let session_id = req.session_id.trim().to_owned();
    let parsed = match parse_dsh_log_file(source_path) {
        Ok(p) => p,
        Err(reason) => {
            return Ok(Some(WorkRecordResult {
                available: false,
                source: Some(DSH_PEER_ID.to_owned()),
                session_id: Some(session_id),
                turn: None,
                steps: Vec::new(),
                note: Some(reason),
            }));
        }
    };

    if parsed.turns.is_empty() {
        return Ok(Some(WorkRecordResult {
            available: false,
            source: Some(DSH_PEER_ID.to_owned()),
            session_id: Some(session_id),
            turn: None,
            steps: Vec::new(),
            note: Some("No model work steps recorded in source log".to_owned()),
        }));
    }

    let target_ms = req.target_time_ms.map(normalize_epoch_ms);
    let max_steps = req.max_steps.unwrap_or(DEFAULT_MAX_WORK_STEPS).max(1);
    let Some(turn) = select_matching_turn(&parsed.turns, target_ms, req.message_content.as_deref())
    else {
        return Ok(Some(WorkRecordResult {
            available: false,
            source: Some(DSH_PEER_ID.to_owned()),
            session_id: Some(session_id),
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
        source: Some(DSH_PEER_ID.to_owned()),
        session_id: Some(session_id),
        turn: Some(turn.turn_index),
        steps,
        note: if available {
            None
        } else {
            Some("Matched turn had no thinking or tool steps".to_owned())
        },
    }))
}

/// Derives a fallback short title from the first non-empty, non-XML-tag line of user text.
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

fn ensure_turn<'a>(turns: &'a mut Vec<DshParsedTurn>, default_time: i64) -> &'a mut DshParsedTurn {
    if turns.is_empty() {
        turns.push(DshParsedTurn::new(1, default_time));
    }
    turns.last_mut().expect("non-empty turns")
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
    if text.trim().is_empty() {
        return;
    }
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
        let width = ch.len_utf16();
        if units + width > max_units {
            return (text[..end].to_owned(), true);
        }
        units += width;
        end = idx + ch.len_utf8();
    }
    (text.to_owned(), false)
}

fn parse_record(line: &str) -> Option<Value> {
    let val: Value = serde_json::from_str(line).ok()?;
    val.is_object().then_some(val)
}

fn string_field<'a>(value: &'a Value, key: &str) -> Option<&'a str> {
    value.get(key).and_then(Value::as_str)
}

fn non_empty_string_field<'a>(value: &'a Value, key: &str) -> Option<&'a str> {
    string_field(value, key).filter(|s| !s.trim().is_empty())
}

fn number_field(value: &Value, key: &str) -> Option<i64> {
    let v = value.get(key)?;
    if let Some(i) = v.as_i64() {
        return Some(i);
    }
    let f = v.as_f64()?;
    f.is_finite().then_some(f as i64)
}

fn extract_text_blocks(content: Option<&Value>) -> String {
    let Some(blocks) = content.and_then(Value::as_array) else {
        return String::new();
    };
    let parts: Vec<&str> = blocks
        .iter()
        .filter(|b| string_field(b, "type") == Some("text"))
        .filter_map(|b| string_field(b, "text"))
        .filter(|t| !t.is_empty())
        .collect();
    parts.join("\n")
}

fn argument_text(value: Option<&Value>) -> String {
    match value {
        Some(Value::String(s)) => s.clone(),
        None | Some(Value::Null) => String::new(),
        Some(v) => serde_json::to_string(v).unwrap_or_default(),
    }
}

fn extract_flock_send_content(raw: Option<&Value>) -> Option<String> {
    let val = raw?;
    match val {
        Value::Object(map) => map
            .get("content")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned),
        Value::String(s) => {
            let parsed: Value = serde_json::from_str(s).ok()?;
            parsed
                .get("content")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|c| !c.is_empty())
                .map(str::to_owned)
        }
        _ => None,
    }
}

fn extract_text_from_value(value: &Value) -> String {
    match value {
        Value::String(s) => s.clone(),
        Value::Array(items) => {
            let parts: Vec<String> = items
                .iter()
                .filter_map(|item| match item {
                    Value::String(s) if !s.trim().is_empty() => Some(s.clone()),
                    Value::Object(_) => {
                        let btype = string_field(item, "type").unwrap_or("text");
                        if matches!(
                            btype,
                            "text" | "input_text" | "output_text" | "summary_text"
                        ) {
                            string_field(item, "text")
                                .filter(|s| !s.trim().is_empty())
                                .map(str::to_owned)
                        } else {
                            None
                        }
                    }
                    _ => None,
                })
                .collect();
            parts.join("\n")
        }
        Value::Object(_) => serde_json::to_string(value).unwrap_or_default(),
        Value::Null => String::new(),
        other => other.to_string(),
    }
}

fn normalize_for_match(raw: &str) -> String {
    let collapsed: String = raw.split_whitespace().collect::<Vec<_>>().join(" ");
    collapsed.chars().take(64).collect()
}

fn normalize_epoch_ms(ts: i64) -> i64 {
    if ts > 0 && ts < 1_000_000_000_000 {
        ts.saturating_mul(1_000)
    } else {
        ts
    }
}

fn select_matching_turn<'a>(
    turns: &'a [DshParsedTurn],
    target_time_ms: Option<i64>,
    message_content: Option<&str>,
) -> Option<&'a DshParsedTurn> {
    let needle = message_content
        .map(normalize_for_match)
        .filter(|s| !s.is_empty());

    // Priority 1: match message text against `flock_send` args or assistant text.
    if let Some(ref snippet) = needle {
        let mut text_matches: Vec<&DshParsedTurn> = turns
            .iter()
            .filter(|t| {
                t.flock_send_contents.iter().any(|c| {
                    let norm = normalize_for_match(c);
                    !norm.is_empty() && (norm.contains(snippet) || snippet.contains(&norm))
                }) || t.assistant_texts.iter().any(|c| {
                    let norm = normalize_for_match(c);
                    !norm.is_empty() && (norm.contains(snippet) || snippet.contains(&norm))
                })
            })
            .collect();

        if !text_matches.is_empty() {
            if let Some(target) = target_time_ms {
                text_matches.sort_by_key(|t| (t.end_time - target).abs());
                return text_matches.into_iter().next();
            }
            return text_matches.into_iter().last();
        }
    }

    // Priority 2: closest turn by timestamp within 10-minute window.
    if let Some(target) = target_time_ms {
        let mut timed: Vec<(&DshParsedTurn, i64)> = turns
            .iter()
            .filter(|t| !t.steps.is_empty() && t.end_time > 0)
            .filter_map(|t| {
                let diff = (t.end_time - target).abs();
                (diff <= TIME_MATCH_WINDOW_MS).then_some((t, diff))
            })
            .collect();
        timed.sort_by(|(a, da), (b, db)| {
            let a_before = a.start_time <= target + 15_000;
            let b_before = b.start_time <= target + 15_000;
            b_before.cmp(&a_before).then_with(|| da.cmp(db))
        });
        if let Some((best, _)) = timed.into_iter().next() {
            return Some(best);
        }
    }

    // Priority 3: last turn with steps.
    turns.iter().rev().find(|t| !t.steps.is_empty())
}

fn clip_step(mut step: WorkRecordStep) -> WorkRecordStep {
    step.text = step.text.map(|s| clip_utf16(&s, MAX_WORK_STEP_CHARS).0);
    step.tool_input = step
        .tool_input
        .map(|s| clip_utf16(&s, MAX_WORK_STEP_CHARS).0);
    step.tool_output = step
        .tool_output
        .map(|s| clip_utf16(&s, MAX_WORK_STEP_CHARS).0);
    step
}
