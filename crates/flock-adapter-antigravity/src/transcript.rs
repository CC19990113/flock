//! Unified Antigravity `transcript.jsonl` (+ `transcript_full.jsonl`) parser shared by
//! SessionGraph indexing, WorkRecord extraction, and live streaming tailing.

use crate::layout::AntigravityLayout;
use chrono::DateTime;
use flock_core::{StreamDeltaKind, StreamDeltaPayload};
use flock_sessiongraph::antigravity::transcript_metadata;
use flock_sessiongraph::{
    DEFAULT_MAX_FILE_BYTES, WorkRecordRequest, WorkRecordResult, WorkRecordStep, WorkStepKind,
};
use serde_json::Value;
use std::collections::HashMap;
use std::fs;
use std::io::{self, BufRead, BufReader, Read};
use std::path::Path;

const INJECTED_USER_BLOCKS: [(&str, &str); 3] = [
    ("<ADDITIONAL_METADATA>", "</ADDITIONAL_METADATA>"),
    ("<USER_SETTINGS_CHANGE>", "</USER_SETTINGS_CHANGE>"),
    ("<EXTRAS>", "</EXTRAS>"),
];

pub(crate) const MAX_LINE_BYTES: usize = 4 * 1024 * 1024;
const MAX_RECORDS: usize = 100_000;
const MAX_WORK_STEP_CHARS: usize = 8_000;
const DEFAULT_MAX_WORK_STEPS: usize = 100;
const TIME_MATCH_WINDOW_MS: u64 = 10 * 60 * 1_000;

/// One tool call recorded inside a `PLANNER_RESPONSE` transcript line.
#[derive(Debug, Clone, PartialEq)]
pub struct TranscriptToolCall {
    pub call_id: Option<String>,
    pub name: String,
    pub args_raw: Option<Value>,
    pub args_text: String,
}

/// Normalized event kind parsed from one `transcript.jsonl` line.
#[derive(Debug, Clone, PartialEq)]
pub enum TranscriptEventKind {
    UserInput {
        text: String,
    },
    PlannerResponse {
        thinking: Option<String>,
        tool_calls: Vec<TranscriptToolCall>,
        content: Option<String>,
    },
    ToolResult {
        call_id: Option<String>,
        tool_name: Option<String>,
        output: String,
        is_error: Option<bool>,
    },
    Ignored,
}

/// One parsed line from `transcript.jsonl` (hydrated from `transcript_full.jsonl` when truncated).
#[derive(Debug, Clone, PartialEq)]
pub struct TranscriptEvent {
    pub step_index: i64,
    pub truncated: bool,
    pub time_ms: Option<i64>,
    pub cwd: Option<String>,
    pub title: Option<String>,
    pub kind: TranscriptEventKind,
}

/// One grouped conversational turn used consistently by SessionGraph and WorkRecord.
#[derive(Debug, Clone, Default)]
pub struct TranscriptTurn {
    pub turn_index: i64,
    pub start_time: i64,
    pub end_time: i64,
    pub user_text: Option<String>,
    pub assistant_texts: Vec<String>,
    pub flock_send_contents: Vec<String>,
    pub steps: Vec<WorkRecordStep>,
}

impl TranscriptTurn {
    fn new(turn_index: i64, time: i64) -> Self {
        Self {
            turn_index,
            start_time: time,
            end_time: time,
            user_text: None,
            assistant_texts: Vec::new(),
            flock_send_contents: Vec::new(),
            steps: Vec::new(),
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

/// Complete normalized representation of an Antigravity `transcript.jsonl` file.
#[derive(Debug, Clone, Default)]
pub struct ParsedTranscript {
    pub events: Vec<TranscriptEvent>,
    pub turns: Vec<TranscriptTurn>,
    pub created_at: i64,
    pub last_at: i64,
    pub explicit_cwd: Option<String>,
    pub explicit_title: Option<String>,
    pub first_user_text: Option<String>,
    pub inferred_paths: Vec<String>,
}

/// Strips Antigravity injected metadata blocks (`<ADDITIONAL_METADATA>`,
/// `<USER_SETTINGS_CHANGE>`, `<EXTRAS>`) and unwraps `<USER_REQUEST>...</USER_REQUEST>`.
pub fn clean_user_input(raw: &str) -> String {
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

pub use flock_sessiongraph::antigravity::has_truncated_fields;

// A full record may omit source. Never let that turn a known synthetic
// USER_INPUT into a legacy human turn during hydration.
fn can_hydrate(record: &Value) -> bool {
    has_truncated_fields(record)
        && (string_field(record, "type") != Some("USER_INPUT")
            || record.get("source").is_none()
            || string_field(record, "source") == Some("USER_EXPLICIT"))
}

/// Parses a single `transcript.jsonl` line, optionally using the corresponding untruncated
/// line from `transcript_full.jsonl` when `truncated_fields` is non-empty.
pub fn parse_transcript_line(
    line: &str,
    line_seq: usize,
    full_line: Option<&str>,
) -> Option<TranscriptEvent> {
    parse_line_with(line, line_seq, |_| full_line)
}

fn parse_line_with<'a>(
    line: &str,
    line_seq: usize,
    full_line: impl FnOnce(Option<i64>) -> Option<&'a str>,
) -> Option<TranscriptEvent> {
    let compact: Value = serde_json::from_str(line.trim()).ok()?;
    if !compact.is_object() {
        return None;
    }

    let step = number_field(&compact, "step_index");
    let record = if can_hydrate(&compact) {
        full_line(step)
            .and_then(|fl| serde_json::from_str::<Value>(fl.trim()).ok())
            .filter(Value::is_object)
            .filter(|full| {
                step.zip(number_field(full, "step_index"))
                    .is_none_or(|(a, b)| a == b)
            })
            .unwrap_or(compact)
    } else {
        compact
    };

    Some(record_to_event(step.unwrap_or(line_seq as i64), &record))
}

fn record_to_event(step_index: i64, record: &Value) -> TranscriptEvent {
    let time_ms = string_field(record, "created_at")
        .and_then(parse_iso_millis)
        .or_else(|| number_field(record, "time").map(normalize_epoch_ms));

    let cwd = string_field(record, "cwd")
        .or_else(|| string_field(record, "workspace"))
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);

    let title = string_field(record, "title")
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);

    let source = string_field(record, "source").unwrap_or("");
    let ev_type = string_field(record, "type").unwrap_or("");

    let kind = if source == "SYSTEM" && ev_type == "SYSTEM_MESSAGE" {
        TranscriptEventKind::Ignored
    } else if source == "USER_EXPLICIT"
        || (ev_type == "USER_INPUT" && record.get("source").is_none())
    {
        let text = string_field(record, "content")
            .map(clean_user_input)
            .unwrap_or_default();
        if text.is_empty() {
            TranscriptEventKind::Ignored
        } else {
            TranscriptEventKind::UserInput { text }
        }
    } else if ev_type == "PLANNER_RESPONSE" {
        let thinking = string_field(record, "thinking")
            .filter(|s| !s.trim().is_empty())
            .map(str::to_owned);
        let content = string_field(record, "content")
            .filter(|s| !s.trim().is_empty())
            .map(str::to_owned);
        let mut tool_calls = Vec::new();
        if let Some(calls) = record.get("tool_calls").and_then(Value::as_array) {
            for call in calls {
                let name = string_field(call, "name").unwrap_or("tool").to_owned();
                let call_id = string_field(call, "id")
                    .or_else(|| string_field(call, "call_id"))
                    .map(str::to_owned);
                let args_raw = call.get("args").or_else(|| call.get("arguments")).cloned();
                let args_text = argument_text(args_raw.as_ref());
                tool_calls.push(TranscriptToolCall {
                    call_id,
                    name,
                    args_raw,
                    args_text,
                });
            }
        }
        TranscriptEventKind::PlannerResponse {
            thinking,
            tool_calls,
            content,
        }
    } else if (source == "MODEL" && ev_type == "GENERIC")
        || matches!(ev_type, "TOOL_RESULT" | "tool_response")
    {
        let output = record
            .get("output")
            .or_else(|| record.get("content"))
            .or_else(|| record.get("result"))
            .map(extract_text_from_value)
            .unwrap_or_default();
        if output.trim().is_empty() {
            TranscriptEventKind::Ignored
        } else {
            let call_id = string_field(record, "call_id")
                .or_else(|| string_field(record, "tool_call_id"))
                .or_else(|| string_field(record, "id"))
                .map(str::to_owned);
            let tool_name = string_field(record, "name")
                .or_else(|| string_field(record, "tool_name"))
                .map(str::to_owned);
            let is_error = record.get("is_error").and_then(Value::as_bool).or_else(|| {
                string_field(record, "status").map(|s| {
                    s.eq_ignore_ascii_case("ERROR")
                        || s.eq_ignore_ascii_case("FAILED")
                        || s.eq_ignore_ascii_case("CANCELED")
                })
            });
            TranscriptEventKind::ToolResult {
                call_id,
                tool_name,
                output,
                is_error,
            }
        }
    } else {
        TranscriptEventKind::Ignored
    };

    TranscriptEvent {
        step_index,
        truncated: has_truncated_fields(record),
        time_ms,
        cwd,
        title,
        kind,
    }
}

/// Parses an entire `transcript.jsonl` string, optionally hydrating truncated lines from
/// `full_text` (`transcript_full.jsonl`).
pub fn parse_transcript(text: &str, full_text: Option<&str>) -> ParsedTranscript {
    parse_transcript_bytes_inner(text.as_bytes(), full_text.map(str::as_bytes), true)
}

/// Parses complete physical UTF-8 lines from transcript bytes. Invalid UTF-8 is isolated to
/// its physical line and an unterminated tail is ignored.
pub fn parse_transcript_bytes(bytes: &[u8], full_bytes: Option<&[u8]>) -> ParsedTranscript {
    parse_transcript_bytes_inner(bytes, full_bytes, false)
}

fn parse_transcript_bytes_inner(
    bytes: &[u8],
    full_bytes: Option<&[u8]>,
    include_unterminated_tail: bool,
) -> ParsedTranscript {
    let mut full_lookup = None;
    let events = complete_utf8_lines(bytes, include_unterminated_tail)
        .filter_map(|(line_seq, line)| {
            parse_line_with(line, line_seq, |step| {
                let full = full_bytes?;
                full_lookup
                    .get_or_insert_with(|| index_full_lines(full, include_unterminated_tail))
                    .lookup(step, line_seq)
            })
        })
        .collect();
    assemble_transcript(events)
}

fn assemble_transcript(events: Vec<TranscriptEvent>) -> ParsedTranscript {
    let mut turns: Vec<TranscriptTurn> = Vec::new();
    let mut first_at: Option<i64> = None;
    let mut last_at = 0i64;
    let mut explicit_cwd: Option<String> = None;
    let mut explicit_title: Option<String> = None;
    let mut first_user_text: Option<String> = None;
    let mut inferred_paths: Vec<String> = Vec::new();

    for event in &events {
        if explicit_cwd.is_none()
            && let Some(ref cwd) = event.cwd
        {
            explicit_cwd = Some(cwd.clone());
        }
        if explicit_title.is_none()
            && let Some(ref title) = event.title
        {
            explicit_title = Some(title.clone());
        }
        if let Some(ts) = event.time_ms {
            if first_at.is_none_or(|first| ts < first) {
                first_at = Some(ts);
            }
            if ts > last_at {
                last_at = ts;
            }
        }
        let event_time = event.time_ms.unwrap_or(last_at);

        match &event.kind {
            TranscriptEventKind::UserInput { text: user_text } => {
                if first_user_text.is_none() {
                    first_user_text = Some(user_text.clone());
                }
                let turn_idx = (turns.len() + 1) as i64;
                let mut turn = TranscriptTurn::new(turn_idx, event_time);
                turn.user_text = Some(user_text.clone());
                turns.push(turn);
            }
            TranscriptEventKind::PlannerResponse {
                thinking,
                tool_calls,
                content,
            } => {
                let turn = ensure_turn(&mut turns, event_time);
                turn.touch_time(event_time);
                if let Some(th) = thinking {
                    turn.steps.push(WorkRecordStep {
                        seq: event.step_index,
                        time: event_time,
                        kind: WorkStepKind::Thinking,
                        text: Some(th.clone()),
                        call_id: None,
                        tool_name: None,
                        tool_input: None,
                        tool_output: None,
                        is_error: None,
                    });
                }
                for call in tool_calls {
                    if explicit_cwd.is_none() {
                        collect_candidate_paths(call.args_raw.as_ref(), &mut inferred_paths);
                    }
                    if call.name.contains("flock_send")
                        && let Some(send_content) =
                            extract_flock_send_content(call.args_raw.as_ref())
                    {
                        turn.flock_send_contents.push(send_content);
                    }
                    turn.steps.push(WorkRecordStep {
                        seq: event.step_index,
                        time: event_time,
                        kind: WorkStepKind::ToolCall,
                        text: None,
                        call_id: call.call_id.clone(),
                        tool_name: Some(call.name.clone()),
                        tool_input: (!call.args_text.trim().is_empty())
                            .then_some(call.args_text.clone()),
                        tool_output: None,
                        is_error: None,
                    });
                }
                if let Some(c) = content {
                    turn.assistant_texts.push(c.clone());
                }
            }
            TranscriptEventKind::ToolResult {
                call_id,
                tool_name,
                output,
                is_error,
            } => {
                let turn = ensure_turn(&mut turns, event_time);
                turn.touch_time(event_time);
                turn.steps.push(WorkRecordStep {
                    seq: event.step_index,
                    time: event_time,
                    kind: WorkStepKind::ToolResult,
                    text: None,
                    call_id: call_id.clone(),
                    tool_name: tool_name.clone(),
                    tool_input: None,
                    tool_output: Some(output.clone()),
                    is_error: *is_error,
                });
            }
            TranscriptEventKind::Ignored => {}
        }
    }

    let created_at = first_at.unwrap_or(0);
    let last_at = last_at.max(created_at);

    ParsedTranscript {
        events,
        turns,
        created_at,
        last_at,
        explicit_cwd,
        explicit_title,
        first_user_text,
        inferred_paths,
    }
}

/// One bounded pass over a JSONL file. Count physical lines before filtering
/// invalid UTF-8, malformed JSON and overlong records, just like the live tailer.
struct TranscriptReader {
    input: BufReader<io::Take<fs::File>>,
    line: Vec<u8>,
    seq: usize,
}

impl TranscriptReader {
    fn open(path: &Path) -> io::Result<Self> {
        Ok(Self {
            input: BufReader::new(fs::File::open(path)?.take(DEFAULT_MAX_FILE_BYTES)),
            line: Vec::new(),
            seq: 0,
        })
    }

    fn next_record(&mut self) -> io::Result<Option<(usize, Value)>> {
        loop {
            self.line.clear();
            let n = self
                .input
                .by_ref()
                .take(MAX_LINE_BYTES as u64 + 1)
                .read_until(b'\n', &mut self.line)?;
            if n == 0 {
                return Ok(None);
            }
            self.seq += 1;
            if self.line.last() != Some(&b'\n') {
                // Either an unterminated tail or the first chunk of an oversized
                // record. Never treat the remainder as a separate JSON object.
                self.input.skip_until(b'\n')?;
                continue;
            }
            let Ok(line) = std::str::from_utf8(&self.line) else {
                continue;
            };
            let line = if self.seq == 1 {
                line.strip_prefix('\u{feff}').unwrap_or(line)
            } else {
                line
            };
            if let Ok(record) = serde_json::from_str::<Value>(line.trim())
                && record.is_object()
            {
                return Ok(Some((self.seq, record)));
            }
        }
    }
}

/// Normalize compact records immediately. Keep only the positions needing
/// hydration, never a copy or index of all lines in the full transcript.
fn read_records<T>(
    path: &Path,
    target: Option<i64>,
    convert: impl Fn(i64, &Value) -> T,
) -> io::Result<Vec<T>> {
    let mut compact = TranscriptReader::open(path)?;
    let mut records = Vec::new();
    let mut by_line = HashMap::new();
    let mut by_step: HashMap<i64, Vec<(usize, usize)>> = HashMap::new();
    // Each nested call also expands into a work step. Bound that fan-out
    // across both passes, including repeated hydration of the same step.
    let mut remaining_calls = MAX_RECORDS;
    let mut reserve_calls = |record: &Value| {
        let count = record
            .get("tool_calls")
            .and_then(Value::as_array)
            .map_or(0, Vec::len);
        let Some(rest) = remaining_calls.checked_sub(count) else {
            return false;
        };
        remaining_calls = rest;
        true
    };
    while let Some((line, record)) = compact.next_record()? {
        let step = number_field(&record, "step_index");
        let seq = step.unwrap_or(line as i64);
        if target.is_some_and(|id| id != seq) {
            continue;
        }
        // Even a file of tiny "{}" records must not expand into millions of events.
        if records.len() >= MAX_RECORDS || !reserve_calls(&record) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "too many transcript records or tool calls",
            ));
        }
        if can_hydrate(&record) {
            by_line.insert(line, (seq, step, records.len()));
            if let Some(step) = step {
                by_step.entry(step).or_default().push((line, records.len()));
            }
        }
        records.push(convert(seq, &record));
        if target.is_some() {
            break;
        }
    }
    drop(compact);

    if by_line.is_empty() {
        return Ok(records);
    }
    let full_path = AntigravityLayout::transcript_full_path_for(path);
    let Ok(mut full) =
        transcript_metadata(&full_path).and_then(|_| TranscriptReader::open(&full_path))
    else {
        return Ok(records);
    };
    // Charge each substitution, including duplicate compact step IDs that
    // would otherwise expand one large full line many times.
    let mut remaining = DEFAULT_MAX_FILE_BYTES;
    while let Ok(Some((line, record))) = full.next_record() {
        let mut replace = |seq, index: usize| {
            if let Some(rest) = remaining.checked_sub(full.line.len() as u64)
                && reserve_calls(&record)
            {
                remaining = rest;
                records[index] = convert(seq, &record);
            }
        };
        if let Some(step) = number_field(&record, "step_index")
            && let Some(matches) = by_step.remove(&step)
        {
            for (physical, index) in matches {
                by_line.remove(&physical);
                replace(step, index);
            }
        }
        // A later exact step match supersedes this physical-line fallback.
        if let Some((seq, step, index)) = by_line.remove(&line)
            && (step.is_none() || number_field(&record, "step_index").is_none())
        {
            replace(seq, index);
        }
        if by_line.is_empty() && by_step.is_empty() {
            break;
        }
    }
    Ok(records)
}

/// Caller validates the compact source with transcript_metadata before opening.
pub(crate) fn read_raw_record(path: &Path, seq: i64) -> io::Result<Option<Value>> {
    Ok(read_records(path, Some(seq), |_, record| record.clone())?.pop())
}

/// Reads the compact transcript within SessionGraph's byte budget. Reject
/// oversized primary sources rather than indexing a partial session.
pub fn parse_transcript_file(transcript_path: &Path) -> Result<ParsedTranscript, String> {
    let read_error = |e| format!("read {}: {e}", transcript_path.display());
    let meta = transcript_metadata(transcript_path).map_err(read_error)?;
    if meta.len() > DEFAULT_MAX_FILE_BYTES {
        return Err(format!(
            "{} exceeds transcript byte limit",
            transcript_path.display()
        ));
    }
    let events = read_records(transcript_path, None, record_to_event).map_err(read_error)?;
    Ok(assemble_transcript(events))
}

/// Converts a single [`TranscriptEvent`] into zero or more [`StreamDeltaPayload`]s
/// for live UI streaming (`AntigravityTailManager`).
pub fn event_to_stream_deltas(
    event: &TranscriptEvent,
    peer_id: &str,
    session_id: &str,
    room_id: Option<&str>,
    message_id: Option<&str>,
) -> Vec<StreamDeltaPayload> {
    let mut out = Vec::new();
    let make = |kind: StreamDeltaKind,
                delta: String,
                call_id: Option<String>,
                tool_name: Option<String>,
                tool_input: Option<String>,
                tool_output: Option<String>,
                is_error: Option<bool>| StreamDeltaPayload {
        peer_id: peer_id.to_string(),
        session_id: session_id.to_string(),
        room_id: room_id.map(str::to_string),
        message_id: message_id.map(str::to_string),
        kind,
        delta,
        call_id,
        tool_name,
        tool_input,
        tool_output,
        is_error,
    };

    match &event.kind {
        TranscriptEventKind::PlannerResponse {
            thinking,
            tool_calls,
            content,
        } => {
            if let Some(th) = thinking {
                out.push(make(
                    StreamDeltaKind::Thinking,
                    th.clone(),
                    None,
                    None,
                    None,
                    None,
                    None,
                ));
            }
            for call in tool_calls {
                out.push(make(
                    StreamDeltaKind::ToolCall,
                    String::new(),
                    call.call_id.clone(),
                    Some(call.name.clone()),
                    (!call.args_text.trim().is_empty()).then_some(call.args_text.clone()),
                    None,
                    None,
                ));
            }
            if let Some(c) = content {
                out.push(make(
                    StreamDeltaKind::Text,
                    c.clone(),
                    None,
                    None,
                    None,
                    None,
                    None,
                ));
            }
        }
        TranscriptEventKind::ToolResult {
            call_id,
            tool_name,
            output,
            is_error,
        } => {
            out.push(make(
                StreamDeltaKind::ToolResult,
                String::new(),
                call_id.clone(),
                tool_name.clone(),
                None,
                Some(output.clone()),
                *is_error,
            ));
        }
        TranscriptEventKind::UserInput { .. } | TranscriptEventKind::Ignored => {}
    }

    out
}

/// Extracts a per-turn [`WorkRecordResult`] from an Antigravity `transcript.jsonl` file
/// using the unified transcript parser (including `transcript_full.jsonl` hydration and
/// `("MODEL", "GENERIC")` tool results).
pub fn extract_work_record_from_transcript(
    transcript_path: &Path,
    req: &WorkRecordRequest,
) -> flock_sessiongraph::Result<Option<WorkRecordResult>> {
    let parsed = parse_transcript_file(transcript_path)
        .map_err(flock_sessiongraph::SessionGraphError::Io)?;

    if parsed.turns.is_empty() {
        return Ok(Some(WorkRecordResult {
            available: false,
            source: Some("antigravity".to_owned()),
            session_id: Some(req.session_id.clone()),
            turn: None,
            steps: Vec::new(),
            note: Some("No model work steps recorded in Antigravity transcript".to_owned()),
        }));
    }

    let target_ms = req.target_time_ms.map(normalize_epoch_ms);
    let max_steps = req.max_steps.unwrap_or(DEFAULT_MAX_WORK_STEPS).max(1);
    let selected = select_matching_turn(&parsed.turns, target_ms, req.message_content.as_deref());

    let Some(turn) = selected else {
        return Ok(Some(WorkRecordResult {
            available: false,
            source: Some("antigravity".to_owned()),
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
        source: Some("antigravity".to_owned()),
        session_id: Some(req.session_id.clone()),
        turn: Some(turn.turn_index),
        steps,
        note: if available {
            None
        } else {
            Some("Turn contained no thinking or tool steps".to_owned())
        },
    }))
}

/// Infers a workspace root directory by walking ancestors of tool-argument paths for `.git`.
pub fn infer_workspace_from_paths(paths: &[String]) -> Option<String> {
    flock_sessiongraph::antigravity::infer_workspace_from_paths(paths)
}

struct FullLineIndex<'a> {
    by_line: HashMap<usize, &'a str>,
    by_step: HashMap<i64, &'a str>,
}

impl<'a> FullLineIndex<'a> {
    fn lookup(&self, step: Option<i64>, line_seq: usize) -> Option<&'a str> {
        step.and_then(|id| self.by_step.get(&id))
            .or_else(|| self.by_line.get(&line_seq))
            .copied()
    }
}

fn index_full_lines(full_bytes: &[u8], include_tail: bool) -> FullLineIndex<'_> {
    let mut by_line = HashMap::new();
    let mut by_step = HashMap::new();
    for (seq, line) in complete_utf8_lines(full_bytes, include_tail) {
        if let Ok(val) = serde_json::from_str::<Value>(line.trim())
            && val.is_object()
        {
            by_line.insert(seq, line);
            if let Some(step) = number_field(&val, "step_index") {
                by_step.entry(step).or_insert(line);
            }
        }
    }
    FullLineIndex { by_line, by_step }
}

/// Enumerate before decoding so a damaged or blank record never shifts later events.
/// Only the in-memory string API accepts a final record without a newline.
pub(crate) fn complete_utf8_lines(
    bytes: &[u8],
    include_tail: bool,
) -> impl Iterator<Item = (usize, &str)> {
    bytes
        .split_inclusive(|&b| b == b'\n')
        .enumerate()
        .filter_map(move |(idx, part)| {
            let line = part
                .strip_suffix(b"\n")
                .or_else(|| include_tail.then_some(part))?;
            let line = if idx == 0 {
                line.strip_prefix(b"\xef\xbb\xbf").unwrap_or(line)
            } else {
                line
            };
            let text = std::str::from_utf8(line).ok()?;
            Some((idx + 1, text.strip_suffix('\r').unwrap_or(text)))
        })
}

fn ensure_turn(turns: &mut Vec<TranscriptTurn>, time: i64) -> &mut TranscriptTurn {
    if turns.is_empty() {
        turns.push(TranscriptTurn::new(1, time));
    }
    turns.last_mut().expect("non-empty turns")
}

fn select_matching_turn<'a>(
    turns: &'a [TranscriptTurn],
    target_ms: Option<i64>,
    message_content: Option<&str>,
) -> Option<&'a TranscriptTurn> {
    let needle = message_content
        .map(normalize_for_match)
        .filter(|s| s.len() >= 8);

    if let Some(ref n) = needle {
        let prefix: String = n.chars().take(64).collect();
        let mut content_matches: Vec<&TranscriptTurn> = turns
            .iter()
            .filter(|t| {
                !t.steps.is_empty()
                    && (t.flock_send_contents.iter().any(|c| {
                        let norm = normalize_for_match(c);
                        norm == *n || norm.contains(&prefix) || n.contains(&norm)
                    }) || t.assistant_texts.iter().any(|c| {
                        let norm = normalize_for_match(c);
                        norm == *n || norm.contains(&prefix)
                    }))
            })
            .collect();
        if !content_matches.is_empty() {
            if let Some(target) = target_ms {
                content_matches.sort_by_key(|t| turn_distance_ms(t, target));
            }
            return content_matches.into_iter().next();
        }
    }

    if let Some(target) = target_ms {
        let mut best: Option<(&TranscriptTurn, u64)> = None;
        for t in turns.iter().filter(|t| !t.steps.is_empty()) {
            let dist = turn_distance_ms(t, target);
            if dist <= TIME_MATCH_WINDOW_MS
                && best.as_ref().is_none_or(|(_, best_d)| dist < *best_d)
            {
                best = Some((t, dist));
            }
        }
        if let Some((turn, _)) = best {
            return Some(turn);
        }
    }

    turns.iter().rev().find(|t| !t.steps.is_empty())
}

fn turn_distance_ms(turn: &TranscriptTurn, target_ms: i64) -> u64 {
    if turn.start_time == 0 && turn.end_time == 0 {
        return u64::MAX / 2;
    }
    if target_ms >= turn.start_time && target_ms <= turn.end_time {
        return 0;
    }
    target_ms
        .abs_diff(turn.end_time)
        .min(target_ms.abs_diff(turn.start_time))
}

fn normalize_for_match(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn clip_step(mut step: WorkRecordStep) -> WorkRecordStep {
    if let Some(ref mut t) = step.text {
        *t = clip_chars(t, MAX_WORK_STEP_CHARS);
    }
    if let Some(ref mut i) = step.tool_input {
        *i = clip_chars(i, MAX_WORK_STEP_CHARS);
    }
    if let Some(ref mut o) = step.tool_output {
        *o = clip_chars(o, MAX_WORK_STEP_CHARS);
    }
    step
}

fn clip_chars(text: &str, max_chars: usize) -> String {
    if text.chars().count() <= max_chars {
        return text.to_owned();
    }
    let mut clipped: String = text.chars().take(max_chars).collect();
    clipped.push('…');
    clipped
}

fn strip_tag_blocks(input: &str, tags: &[(&str, &str)]) -> String {
    let mut current = input.to_owned();
    for &(open, close) in tags {
        while let Some(start) = current.find(open) {
            if let Some(rel_end) = current[start + open.len()..].find(close) {
                let end = start + open.len() + rel_end + close.len();
                current.replace_range(start..end, "");
            } else {
                current.truncate(start);
                break;
            }
        }
    }
    current
}

fn string_field<'a>(val: &'a Value, key: &str) -> Option<&'a str> {
    val.get(key).and_then(Value::as_str)
}

fn number_field(val: &Value, key: &str) -> Option<i64> {
    val.get(key).and_then(|v| {
        v.as_i64()
            .or_else(|| v.as_u64().and_then(|u| i64::try_from(u).ok()))
            .or_else(|| v.as_f64().map(|f| f as i64))
    })
}

fn parse_iso_millis(raw: &str) -> Option<i64> {
    DateTime::parse_from_rfc3339(raw.trim())
        .ok()
        .map(|dt| dt.timestamp_millis())
}

fn normalize_epoch_ms(ts: i64) -> i64 {
    if ts <= 0 {
        return 0;
    }
    if ts < 10_000_000_000 { ts * 1_000 } else { ts }
}

fn argument_text(val: Option<&Value>) -> String {
    let Some(v) = val else {
        return String::new();
    };
    if v.is_null() {
        return String::new();
    }
    if let Some(s) = v.as_str() {
        return s.to_owned();
    }
    serde_json::to_string(v).unwrap_or_default()
}

fn extract_text_from_value(val: &Value) -> String {
    match val {
        Value::String(s) => s.clone(),
        Value::Array(arr) => arr
            .iter()
            .filter_map(|item| {
                if let Some(s) = item.as_str() {
                    Some(s.to_owned())
                } else {
                    item.get("text")
                        .or_else(|| item.get("content"))
                        .and_then(Value::as_str)
                        .map(str::to_owned)
                }
            })
            .collect::<Vec<_>>()
            .join("\n"),
        Value::Object(map) => {
            if let Some(text) = map.get("text").and_then(Value::as_str) {
                return text.to_owned();
            }
            if let Some(content) = map.get("content") {
                let inner = extract_text_from_value(content);
                if !inner.trim().is_empty() {
                    return inner;
                }
            }
            serde_json::to_string(val).unwrap_or_default()
        }
        Value::Null => String::new(),
        other => other.to_string(),
    }
}

fn extract_flock_send_content(args: Option<&Value>) -> Option<String> {
    let val = args?;
    if let Some(obj) = val.as_object() {
        return obj
            .get("content")
            .and_then(Value::as_str)
            .map(str::to_owned);
    }
    if let Some(raw) = val.as_str()
        && let Ok(parsed) = serde_json::from_str::<Value>(raw)
    {
        return parsed
            .get("content")
            .and_then(Value::as_str)
            .map(str::to_owned);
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
    for key in [
        "Path",
        "Directory",
        "SearchDirectory",
        "Cwd",
        "TargetFile",
        "cwd",
        "path",
    ] {
        if let Some(raw) = obj.get(key).and_then(Value::as_str) {
            let unquoted = raw.trim().trim_matches('"').trim();
            if is_abs_fs_path(unquoted) && !contains_gemini_dir(unquoted) {
                out.push(unquoted.to_owned());
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn byte_line_reader_skips_one_corrupt_line_and_keeps_unicode_crlf_and_tail_safe() {
        let tmp = TempDir::new().unwrap();
        let path = tmp.path().join("transcript.jsonl");
        let mut bytes = "{\"type\":\"USER_INPUT\",\"content\":\"中文 😀\"}\r\n"
            .as_bytes()
            .to_vec();
        // Lossy decoding would turn this into a valid extra event.
        bytes.extend_from_slice(b"{\"type\":\"USER_INPUT\",\"content\":\"\xff\"}\n");
        bytes
            .extend_from_slice("{\"type\":\"PLANNER_RESPONSE\",\"content\":\"正常\"}\n".as_bytes());
        bytes.extend_from_slice(b"{\"type\":\"USER_INPUT\",\"content\":\"pending\"}");
        std::fs::write(&path, bytes).unwrap();

        let parsed = parse_transcript_file(&path).unwrap();
        assert_eq!(parsed.events.len(), 2);
        assert_eq!(parsed.events[1].step_index, 3);
        assert!(matches!(
            parsed.events[0].kind,
            TranscriptEventKind::UserInput { ref text } if text == "中文 😀"
        ));
        assert!(matches!(
            parsed.events[1].kind,
            TranscriptEventKind::PlannerResponse { ref content, .. } if content.as_deref() == Some("正常")
        ));
    }

    #[test]
    fn string_api_accepts_final_record_but_byte_api_waits_for_full_line() {
        let compact =
            r#"{"type":"USER_INPUT","step_index":8,"truncated_fields":true,"content":"short"}"#;
        let full = r#"{"type":"USER_INPUT","content":"complete"}"#;
        let parsed = parse_transcript(compact, Some(full));
        assert_eq!(parsed.events[0].step_index, 8);
        assert_eq!(parsed.first_user_text.as_deref(), Some("complete"));
        let bytes = format!("{compact}\n");
        let parsed = parse_transcript_bytes(bytes.as_bytes(), Some(full.as_bytes()));
        assert_eq!(parsed.first_user_text.as_deref(), Some("short"));
    }

    #[test]
    fn byte_line_reader_preserves_one_based_physical_sequence_for_missing_step_index() {
        let parsed = parse_transcript_bytes(
            b"\n{\"source\":\"USER_EXPLICIT\",\"type\":\"USER_INPUT\",\"content\":\"ok\"}\n",
            None,
        );
        assert_eq!(parsed.events.len(), 1);
        assert_eq!(parsed.events[0].step_index, 2);
    }
}
