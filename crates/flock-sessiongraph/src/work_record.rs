//! On-demand extraction of per-turn model work records (thinking, tool calls, tool results)
//! directly from source harness session logs (`dsh`, `antigravity`).

use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};

use rusqlite::{OptionalExtension, params};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::decode::{
    DEFAULT_MAX_DECOMPRESSED_BYTES, decompress_session_log_bounded, strip_utf8_bom,
};
use crate::parse::{
    argument_text, clip_text, number_field, parse_iso_millis, parse_record, string_field,
};
use crate::query::open_index;
use crate::redact::{redact_json_value, redact_text};
use crate::scan::{SessionSourceScanner, log_version};
use crate::{SessionGraphConfig, SessionGraphEngine, write};

const MAX_WORK_STEP_CHARS: usize = 8_000;
const MAX_TOOL_FIELD_CHARS: usize = 256;
const DEFAULT_MAX_WORK_STEPS: usize = 100;
const TIME_MATCH_WINDOW_MS: i64 = 10 * 60 * 1_000;

#[derive(Debug, Clone, Default, serde::Serialize, serde::Deserialize)]
pub struct WorkRecordRequest {
    pub source: Option<String>,
    pub session_id: String,
    pub target_time_ms: Option<i64>,
    pub message_content: Option<String>,
    pub max_steps: Option<usize>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WorkStepKind {
    Thinking,
    ToolCall,
    ToolResult,
    Text,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkRecordStep {
    pub seq: i64,
    pub time: i64,
    pub kind: WorkStepKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub call_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_input: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_output: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub is_error: Option<bool>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkRecordResult {
    pub available: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub turn: Option<i64>,
    #[serde(default)]
    pub steps: Vec<WorkRecordStep>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

#[derive(Debug, Default)]
struct ParsedTurn {
    turn_index: i64,
    start_time: i64,
    end_time: i64,
    steps: Vec<WorkRecordStep>,
    assistant_texts: Vec<String>,
    flock_send_contents: Vec<String>,
}

impl ParsedTurn {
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

impl SessionGraphEngine {
    /// Reads the matching turn's thinking/tool-call work steps directly from the source harness log,
    /// consulting registered [`SessionSourceScanner`] implementations first.
    pub fn read_work_record(&self, req: &WorkRecordRequest) -> WorkRecordResult {
        read_work_record_with_scanners(&self.config, &self.scanners, req)
    }
}

/// Validates that `session_id` is safe to join onto a filesystem path (no path separators or `..`).
pub(crate) fn is_safe_session_id(session_id: &str) -> bool {
    // DSH encodes colon-separated IDs on disk. Never treat a drive prefix
    // as an ID, and do not pass encoded-only IDs to a raw Path::join.
    session_id.trim() == session_id
        && !session_id.contains("..")
        && !matches!(session_id.as_bytes(), [drive, b':', ..] if drive.is_ascii_alphabetic())
        && crate::scan::is_safe_source_segment(&session_id.replace(':', "_"))
}

pub fn read_work_record_with_config(
    config: &SessionGraphConfig,
    req: &WorkRecordRequest,
) -> WorkRecordResult {
    read_work_record_with_scanners(config, &[], req)
}

pub fn read_work_record_with_scanners(
    config: &SessionGraphConfig,
    scanners: &[Box<dyn SessionSourceScanner>],
    req: &WorkRecordRequest,
) -> WorkRecordResult {
    let record = extract_work_record(config, scanners, req);
    sanitize_work_record(
        record,
        req.max_steps.unwrap_or(DEFAULT_MAX_WORK_STEPS).max(1),
    )
}

fn extract_work_record(
    config: &SessionGraphConfig,
    scanners: &[Box<dyn SessionSourceScanner>],
    req: &WorkRecordRequest,
) -> WorkRecordResult {
    let session_id = req.session_id.trim();
    let unavailable = |source, reason| WorkRecordResult {
        available: false,
        source,
        session_id: (!session_id.is_empty()).then(|| session_id.to_owned()),
        turn: None,
        steps: Vec::new(),
        note: Some(reason),
    };
    if session_id.is_empty() {
        return unavailable(req.source.clone(), "session_id is required".to_owned());
    }

    if !is_safe_session_id(&req.session_id) {
        return unavailable(
            req.source.clone(),
            "invalid session_id: path traversal segments are not allowed".to_owned(),
        );
    }

    let hint = req
        .source
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());

    let Some((source, path)) = locate_source_log_with_scanners(config, scanners, hint, session_id)
    else {
        return unavailable(
            req.source.clone(),
            "Source session log not found on disk".to_owned(),
        );
    };
    if let Some(scanner) = scanners.iter().find(|s| s.source_id() == source) {
        match scanner.extract_work_record(&path, req) {
            Ok(Some(res)) => return res,
            Err(err) => return unavailable(Some(source), err.to_string()),
            Ok(None) => {}
        }
    }

    let turns = match parse_session_log_with_limit(&path, &source, config.max_file_bytes.max(1)) {
        Ok(turns) => turns,
        Err(reason) => return unavailable(Some(source), reason),
    };

    if turns.is_empty() {
        return unavailable(
            Some(source),
            "No model work steps recorded in source log".to_owned(),
        );
    }

    let target_ms = req.target_time_ms.map(normalize_epoch_ms);
    let selected = select_matching_turn(turns, target_ms, req.message_content.as_deref());

    let Some(turn) = selected else {
        return unavailable(
            Some(source),
            "No matching turn with thinking or tool steps found".to_owned(),
        );
    };

    WorkRecordResult {
        available: true,
        source: Some(source),
        session_id: Some(session_id.to_owned()),
        turn: Some(turn.turn_index),
        steps: turn.steps,
        note: None,
    }
}

fn locate_source_log_with_scanners(
    config: &SessionGraphConfig,
    scanners: &[Box<dyn SessionSourceScanner>],
    source_hint: Option<&str>,
    session_id: &str,
) -> Option<(String, PathBuf)> {
    if !is_safe_session_id(session_id) {
        return None;
    }

    // 1. Check SessionGraph SQLite index first (any file-backed source, respecting source_hint).
    if let Ok(conn) = open_index(&config.index_path) {
        let row: Option<(String, String)> = if let Some(hint) = source_hint {
            conn.query_row(
                "SELECT source, source_path FROM session
                 WHERE id = ?1 AND source = ?2
                 LIMIT 1",
                params![session_id, hint],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()
            .ok()
            .flatten()
        } else {
            conn.query_row(
                "SELECT source, source_path FROM session
                 WHERE id = ?1 AND source != 'flock_rooms'
                 LIMIT 1",
                params![session_id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()
            .ok()
            .flatten()
        };
        if let Some((source, source_path)) = row
            && !source_path.starts_with(write::LIVE_SOURCE_PREFIX)
        {
            let p = PathBuf::from(&source_path);
            if crate::scan::source_log_is_file(&source, &p) {
                return Some((source, p));
            }
        }
    }

    // 2. Ask registered pluggable scanners next (respecting source_hint if provided).
    for scanner in scanners {
        let sid = scanner.source_id();
        if source_hint.is_some_and(|hint| sid != hint) {
            continue;
        }
        if let Some(path) = scanner.locate_session_log(config, session_id)
            && crate::scan::source_log_is_file(sid, &path)
        {
            return Some((sid.to_owned(), path));
        }
    }

    // 3. Direct filesystem fallback for freshly created / unindexed sessions.
    let order: Vec<&str> = match source_hint.map(str::trim).filter(|s| !s.is_empty()) {
        Some(hint) => vec![hint],
        None => vec!["dsh", "antigravity"],
    };

    for src in order {
        match src {
            "antigravity" => {
                if crate::scan::is_safe_source_segment(session_id)
                    && let Some(root) = config.antigravity_root.as_deref()
                {
                    let p = root
                        .join(session_id)
                        .join(".system_generated")
                        .join("logs")
                        .join("transcript.jsonl");
                    if crate::scan::source_log_is_file("antigravity", &p) {
                        return Some(("antigravity".to_owned(), p));
                    }
                }
            }
            "dsh" => {
                // A raw colon must never reach Path::join, even without an adapter.
                let name = session_id.replace(':', "~003A");
                if crate::scan::is_safe_source_segment(&name)
                    && let Some(root) = config.dsh_sessions_root.as_deref()
                    && let Some(p) = find_dsh_session_file(root, &name)
                {
                    return Some(("dsh".to_owned(), p));
                }
            }
            _ => {}
        }
    }

    None
}

fn find_dsh_session_file(sessions_root: &Path, session_id: &str) -> Option<PathBuf> {
    crate::scan::source_metadata(sessions_root, 0).ok()?;
    let workspaces = fs::read_dir(sessions_root).ok()?;
    for ws in workspaces.flatten() {
        if !ws.file_type().map(|t| t.is_dir()).unwrap_or(false) {
            continue;
        }
        let session_dir = ws.path().join(session_id);
        if !crate::scan::source_metadata(&session_dir, 2).is_ok_and(|m| m.is_dir()) {
            continue;
        }
        let entries = fs::read_dir(&session_dir).ok()?;
        let mut best: Option<(PathBuf, u32)> = None;
        for entry in entries.flatten() {
            if !crate::scan::source_log_is_file("dsh", &entry.path()) {
                continue;
            }
            let name = entry.file_name().to_string_lossy().into_owned();
            let Some(ver) = log_version(&name) else {
                continue;
            };
            if best.as_ref().is_none_or(|(_, b)| ver > *b) {
                best = Some((entry.path(), ver));
            }
        }
        if let Some((p, _)) = best {
            return Some(p);
        }
    }
    None
}

fn parse_session_log_with_limit(
    path: &Path,
    source: &str,
    max_file_bytes: u64,
) -> Result<Vec<ParsedTurn>, String> {
    let parse = match source {
        "dsh" => parse_dsh_turns,
        "antigravity" => parse_antigravity_turns,
        _ => return Ok(Vec::new()),
    };
    // Bound the read itself, including a log growing concurrently. A higher
    // input cap must not raise the default decoded byte budget.
    let compressed = matches!(
        path.extension().and_then(|s| s.to_str()),
        Some("zst" | "zstd")
    );
    let output_limit = max_file_bytes.min(DEFAULT_MAX_DECOMPRESSED_BYTES as u64);
    let read_limit = if compressed {
        max_file_bytes
    } else {
        output_limit
    };
    let mut buffer = Vec::new();
    if !crate::scan::source_log_is_file(source, path) {
        return Err("source log unavailable".to_owned());
    }
    fs::File::open(path)
        .and_then(|file| {
            file.take(read_limit.saturating_add(1))
                .read_to_end(&mut buffer)
        })
        .map_err(|e| format!("read {}: {e}", path.display()))?;
    if buffer.len() as u64 > read_limit {
        return Err(format!("session log exceeds {read_limit} byte limit"));
    }
    let bytes = if compressed {
        buffer = decompress_session_log_bounded(&buffer, output_limit as usize)?;
        buffer.as_slice()
    } else {
        strip_utf8_bom(&buffer)
    };
    Ok(parse(&String::from_utf8_lossy(bytes)))
}

fn ensure_turn(turns: &mut Vec<ParsedTurn>, default_time: i64) -> &mut ParsedTurn {
    if turns.is_empty() {
        turns.push(ParsedTurn::new(1, default_time));
    }
    turns.last_mut().expect("non-empty turns")
}

fn parse_dsh_turns(text: &str) -> Vec<ParsedTurn> {
    let mut turns: Vec<ParsedTurn> = Vec::new();
    let mut last_time = 0i64;

    for (idx, raw_line) in text.split('\n').enumerate() {
        let line = raw_line.trim();
        if line.is_empty() {
            continue;
        }
        let Some(record) = parse_record(line) else {
            continue;
        };
        let event_type = string_field(&record, "type").unwrap_or("");
        if idx == 0 && event_type == "session" {
            continue;
        }
        let seq = number_field(&record, "seq").unwrap_or((idx + 1) as i64);
        let time = number_field(&record, "time")
            .map(normalize_epoch_ms)
            .unwrap_or(last_time);
        if time > last_time {
            last_time = time;
        }

        let data = record.get("data");
        match event_type {
            "turn/start" => {
                let turn_idx = data
                    .and_then(|d| number_field(d, "turn"))
                    .unwrap_or((turns.len() + 1) as i64);
                turns.push(ParsedTurn::new(turn_idx, time));
            }
            "assistant/message" => {
                let turn = ensure_turn(&mut turns, time);
                turn.touch_time(time);
                let Some(blocks) = data
                    .and_then(|d| d.get("message"))
                    .and_then(|m| m.get("content"))
                    .and_then(Value::as_array)
                else {
                    continue;
                };
                for block in blocks {
                    let Some(text) = nonblank(block, "text") else {
                        continue;
                    };
                    match string_field(block, "type").unwrap_or("") {
                        "reasoning" => turn.steps.push(WorkRecordStep {
                            seq,
                            time,
                            kind: WorkStepKind::Thinking,
                            text: Some(text.to_owned()),
                            call_id: None,
                            tool_name: None,
                            tool_input: None,
                            tool_output: None,
                            is_error: None,
                        }),
                        "text" => turn.assistant_texts.push(text.to_owned()),
                        _ => {}
                    }
                }
            }
            "tool/call" => {
                let turn = ensure_turn(&mut turns, time);
                turn.touch_time(time);
                let Some(d) = data else {
                    continue;
                };
                let name = nonblank(d, "name")
                    .or_else(|| nonblank(d, "toolName"))
                    .unwrap_or("tool");
                let call_id = nonblank(d, "callId")
                    .or_else(|| nonblank(d, "call_id"))
                    .or_else(|| nonblank(d, "id"))
                    .map(str::to_owned);
                let args_val = d.get("arguments").or_else(|| d.get("args"));
                let input = argument_text(args_val);
                if name.ends_with("flock_send")
                    && let Some(content) = extract_flock_send_content(args_val)
                {
                    turn.flock_send_contents.push(content);
                }
                turn.steps.push(WorkRecordStep {
                    seq,
                    time,
                    kind: WorkStepKind::ToolCall,
                    text: None,
                    call_id,
                    tool_name: Some(name.to_owned()),
                    tool_input: (!input.trim().is_empty()).then_some(input),
                    tool_output: None,
                    is_error: None,
                });
            }
            "tool/result" => {
                let turn = ensure_turn(&mut turns, time);
                turn.touch_time(time);
                let Some(d) = data else {
                    continue;
                };
                // Some DSH versions flatten message fields directly into data.
                let mut sources = d.get("message").into_iter().chain(std::iter::once(d));
                let call_id = sources.clone().find_map(|v| {
                    nonblank(v, "toolCallId")
                        .or_else(|| v.get("source").and_then(|s| nonblank(s, "callId")))
                        .or_else(|| nonblank(v, "callId"))
                        .or_else(|| nonblank(v, "call_id"))
                });
                let name = sources
                    .clone()
                    .find_map(|v| nonblank(v, "toolName").or_else(|| nonblank(v, "name")));
                let output = sources
                    .clone()
                    .flat_map(|v| {
                        ["content", "output", "result"]
                            .into_iter()
                            .filter_map(|k| v.get(k))
                    })
                    .map(extract_text_from_value)
                    .find(|s| !s.trim().is_empty());
                let is_error = sources
                    .clone()
                    .find_map(|v| {
                        v.get("isError")
                            .and_then(Value::as_bool)
                            .or_else(|| v.get("is_error").and_then(Value::as_bool))
                    })
                    .or_else(|| {
                        sources
                            .find_map(|v| nonblank(v, "status"))
                            .map(|s| s.trim().eq_ignore_ascii_case("error"))
                    });
                turn.steps.push(WorkRecordStep {
                    seq,
                    time,
                    kind: WorkStepKind::ToolResult,
                    text: None,
                    call_id: call_id.map(str::to_owned),
                    tool_name: name.map(str::to_owned),
                    tool_input: None,
                    tool_output: output,
                    is_error,
                });
            }
            _ => {}
        }
    }

    turns
}

fn nonblank<'a>(value: &'a Value, key: &str) -> Option<&'a str> {
    string_field(value, key).filter(|s| !s.trim().is_empty())
}

fn parse_antigravity_turns(text: &str) -> Vec<ParsedTurn> {
    let mut turns: Vec<ParsedTurn> = Vec::new();
    let mut last_time = 0i64;

    for (idx, raw_line) in text.split('\n').enumerate() {
        let line = raw_line.trim();
        if line.is_empty() {
            continue;
        }
        let Some(record) = parse_record(line) else {
            continue;
        };
        let seq = number_field(&record, "step_index").unwrap_or(idx as i64);
        let time = string_field(&record, "created_at")
            .and_then(parse_iso_millis)
            .or_else(|| number_field(&record, "time").map(normalize_epoch_ms))
            .unwrap_or(last_time);
        if time > last_time {
            last_time = time;
        }

        let kind = string_field(&record, "type").unwrap_or("");
        let source = string_field(&record, "source").unwrap_or("");

        if kind == "USER_INPUT" || source == "USER_EXPLICIT" {
            let turn_idx = (turns.len() + 1) as i64;
            turns.push(ParsedTurn::new(turn_idx, time));
            continue;
        }

        match kind {
            "PLANNER_RESPONSE" => {
                let turn = ensure_turn(&mut turns, time);
                turn.touch_time(time);
                if let Some(thinking) = nonblank(&record, "thinking") {
                    turn.steps.push(WorkRecordStep {
                        seq,
                        time,
                        kind: WorkStepKind::Thinking,
                        text: Some(thinking.to_owned()),
                        call_id: None,
                        tool_name: None,
                        tool_input: None,
                        tool_output: None,
                        is_error: None,
                    });
                }
                if let Some(calls) = record.get("tool_calls").and_then(Value::as_array) {
                    for call in calls {
                        let name = string_field(call, "name").unwrap_or("tool").to_owned();
                        let call_id = string_field(call, "id")
                            .or_else(|| string_field(call, "call_id"))
                            .map(str::to_owned);
                        let args_val = call.get("args").or_else(|| call.get("arguments"));
                        let input = argument_text(args_val);
                        if name.contains("flock_send")
                            && let Some(content) = extract_flock_send_content(args_val)
                        {
                            turn.flock_send_contents.push(content);
                        }
                        turn.steps.push(WorkRecordStep {
                            seq,
                            time,
                            kind: WorkStepKind::ToolCall,
                            text: None,
                            call_id,
                            tool_name: Some(name),
                            tool_input: (!input.trim().is_empty()).then_some(input),
                            tool_output: None,
                            is_error: None,
                        });
                    }
                }
                if let Some(content) = nonblank(&record, "content") {
                    turn.assistant_texts.push(content.to_owned());
                }
            }
            "TOOL_RESULT" | "tool_response" => {
                let turn = ensure_turn(&mut turns, time);
                turn.touch_time(time);
                let output = record
                    .get("output")
                    .or_else(|| record.get("content"))
                    .or_else(|| record.get("result"))
                    .map(extract_text_from_value)
                    .unwrap_or_default();
                let call_id = string_field(&record, "call_id")
                    .or_else(|| string_field(&record, "id"))
                    .map(str::to_owned);
                let tool_name = string_field(&record, "name").map(str::to_owned);
                let is_error = record.get("is_error").and_then(Value::as_bool);
                if !output.trim().is_empty() {
                    turn.steps.push(WorkRecordStep {
                        seq,
                        time,
                        kind: WorkStepKind::ToolResult,
                        text: None,
                        call_id,
                        tool_name,
                        tool_input: None,
                        tool_output: Some(output),
                        is_error,
                    });
                }
            }
            _ => {}
        }
    }

    turns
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
                    Value::String(s) => Some(s.as_str()),
                    Value::Object(_) => {
                        let btype = string_field(item, "type").unwrap_or("text");
                        if matches!(
                            btype,
                            "text" | "input_text" | "output_text" | "summary_text"
                        ) {
                            nonblank(item, "text").or_else(|| nonblank(item, "content"))
                        } else {
                            None
                        }
                    }
                    _ => None,
                })
                .filter(|s| !s.trim().is_empty())
                // Each block can contain a separate JSON document. Once
                // joined with plain text, it would no longer parse as JSON.
                .map(|s| redact_embedded_json(s).unwrap_or_else(|| s.to_owned()))
                .collect();
            parts.join("\n")
        }
        Value::Object(_) => serde_json::to_string(value).unwrap_or_default(),
        Value::Null => String::new(),
        other => other.to_string(),
    }
}

fn normalize_for_match(raw: &str) -> String {
    raw.split_whitespace()
        .enumerate()
        .flat_map(|(i, word)| (i != 0).then_some(' ').into_iter().chain(word.chars()))
        .collect()
}

// Numeric epoch seconds have at most ten digits. Do this once on input,
// never on an ISO timestamp or a previously normalized fallback.
fn normalize_epoch_ms(ts: i64) -> i64 {
    if (1..10_000_000_000).contains(&ts) {
        ts.saturating_mul(1_000)
    } else {
        ts
    }
}

fn select_matching_turn(
    turns: Vec<ParsedTurn>,
    target_time_ms: Option<i64>,
    message_content: Option<&str>,
) -> Option<ParsedTurn> {
    let needle = message_content
        .map(normalize_for_match)
        .filter(|s| !s.is_empty());
    let mut candidates = turns.into_iter().filter(|turn| {
        !turn.steps.is_empty()
            && needle.as_ref().is_none_or(|snippet| {
                turn.flock_send_contents
                    .iter()
                    .chain(&turn.assistant_texts)
                    // The request can be an excerpt. A shorter reply found
                    // inside the request is not evidence for this turn.
                    .any(|text| normalize_for_match(text).contains(snippet))
            })
    });

    // Both explicit constraints must hold. Without a timestamp, choose the
    // latest content match, or the last usable turn if no content was given.
    let Some(target) = target_time_ms else {
        return candidates.next_back();
    };
    if target <= 0 {
        return None;
    }
    candidates
        .filter_map(|turn| {
            let distance = (i128::from(turn.end_time) - i128::from(target)).abs();
            (turn.end_time > 0 && distance <= i128::from(TIME_MATCH_WINDOW_MS))
                .then_some((turn, distance))
        })
        .min_by_key(|(turn, distance)| {
            let late = needle.is_none() && turn.start_time > target.saturating_add(15_000);
            (late, *distance)
        })
        .map(|(turn, _)| turn)
}

// Tool arguments and room message bodies can be JSON encoded as a string.
// Parse before clipping so field names and nested objects remain available.
pub(crate) fn redact_embedded_json(text: &str) -> Option<String> {
    // Treat encoded documents as part of the same nesting budget. Parsing
    // each string independently would otherwise reset serde_json's depth cap.
    fn visit(value: &mut Value, remaining: u8) {
        if remaining == 0 {
            *value = Value::Null;
            return;
        }
        match value {
            Value::Object(fields) => {
                for child in fields.values_mut() {
                    visit(child, remaining - 1);
                }
            }
            Value::Array(items) => {
                for child in items {
                    visit(child, remaining - 1);
                }
            }
            Value::String(s) => {
                if let Some(clean) = document(s, remaining - 1) {
                    *s = clean;
                }
            }
            _ => {}
        }
    }

    fn document(text: &str, remaining: u8) -> Option<String> {
        if !text.trim_start().starts_with(['{', '[', '"']) {
            return None;
        }
        let mut json = serde_json::from_str::<Value>(text).ok()?;
        // Sanitize inner documents first. An unclosed private block inside
        // a string must not consume its surrounding JSON syntax.
        visit(&mut json, remaining);
        redact_json_value(&mut json);
        Some(json.to_string())
    }

    document(text, 128)
}

fn sanitize_field(field: &mut Option<String>, limit: usize) {
    let Some(text) = field else { return };
    if let Some(clean) = redact_embedded_json(text) {
        *text = clean;
    } else if let std::borrow::Cow::Owned(clean) = redact_text(text) {
        *text = clean;
    }
    if text.len() > limit {
        *text = clip_text(text, limit).0;
    }
}

// The single egress for built-in parsers, scanner results and all errors.
fn sanitize_work_record(mut record: WorkRecordResult, max_steps: usize) -> WorkRecordResult {
    // SessionGraphError's Display prefixes scanner errors with their code.
    if let Some(note) = &mut record.note
        && let Some((code, detail)) = note.split_once(": ")
        && code.starts_with("SESSIONGRAPH_")
        && let Some(clean) = redact_embedded_json(detail)
    {
        *note = format!("{code}: {clean}");
    }
    for field in [&mut record.source, &mut record.session_id, &mut record.note] {
        sanitize_field(field, MAX_WORK_STEP_CHARS);
    }
    let count = record.steps.len();
    let mut next_seq = i64::MIN;
    for (idx, step) in record.steps.iter_mut().take(max_steps).enumerate() {
        // Multiple blocks can share an event index. Preserve source indices
        // where possible, reserving space even when the source reaches i64::MAX.
        let last_possible = i64::MAX - (count - idx - 1) as i64;
        step.seq = step.seq.clamp(next_seq, last_possible);
        next_seq = step.seq.saturating_add(1);
        for field in [&mut step.text, &mut step.tool_input, &mut step.tool_output] {
            sanitize_field(field, MAX_WORK_STEP_CHARS);
        }
        for field in [&mut step.call_id, &mut step.tool_name] {
            sanitize_field(field, MAX_TOOL_FIELD_CHARS);
        }
    }
    record.steps.truncate(max_steps);
    record
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use tempfile::TempDir;

    fn dsh_log(dir: &TempDir, log: &str) -> (SessionGraphConfig, WorkRecordRequest) {
        let root = dir.path().join("sessions");
        let session = root.join("project").join("demo");
        fs::create_dir_all(&session).unwrap();
        let bytes = zstd::encode_all(log.as_bytes(), 3).unwrap();
        fs::write(session.join("session.v4.jsonl.zstd"), bytes).unwrap();
        let mut config = SessionGraphConfig::isolated(dir.path().join("index.db"));
        config.dsh_sessions_root = Some(root);
        let req = WorkRecordRequest {
            source: Some("dsh".into()),
            session_id: "demo".into(),
            ..Default::default()
        };
        (config, req)
    }

    #[test]
    fn redacts_builtin_json_and_private_blocks_before_clipping() {
        let dir = TempDir::new().unwrap();
        let call = serde_json::json!({
            "type": "tool/call", "seq": 8,
            "data": {
                "callId": format!("<private>hidden_note</private>{}", "🦀".repeat(160)),
                "name": format!("name<PRIVATE>hidden_note</PRIVATE>{}", "名".repeat(300)),
                "arguments": {"items": [{"password": "placeholder_value"}],
                              "trailing": "x".repeat(MAX_WORK_STEP_CHARS)}
            }
        });
        let log = [
            r#"{"type":"assistant/message","seq":7,"data":{"message":{"content":[{"type":"reasoning","text":"one<Private>hidden_note</pRivate>"},{"type":"reasoning","text":"two"}]}}}"#,
            &call.to_string(),
            r#"{"type":"tool/result","seq":9,"data":{"output":{"nested":[{"password":"placeholder_value","text":"<private>hidden_note</private>ok"}]}}}"#,
            r#"{"type":"tool/result","seq":10,"data":{"content":["demo_field_text",{"type":"text","text":"{\"password\":\"placeholder_value\"}"}]}}"#,
        ].join("\n");
        let (config, req) = dsh_log(&dir, &log);
        let result = read_work_record_with_config(&config, &req);
        assert!(result.available);
        let steps = &result.steps;
        assert_eq!(
            steps.iter().map(|s| s.seq).collect::<Vec<_>>(),
            [7, 8, 9, 10, 11]
        );
        assert_eq!(steps[0].text.as_deref(), Some("one[REDACTED:private]"));
        let input = steps[2].tool_input.as_deref().unwrap();
        assert_eq!(input.len(), MAX_WORK_STEP_CHARS);
        assert!(input.contains("[REDACTED:json_secret]"));
        for field in [&steps[2].call_id, &steps[2].tool_name] {
            let value = field.as_deref().unwrap();
            assert!((255..=256).contains(&value.encode_utf16().count()));
            assert!(value.contains("[REDACTED:private]"));
        }
        let output: Value = serde_json::from_str(steps[3].tool_output.as_deref().unwrap()).unwrap();
        assert_eq!(output["nested"][0]["password"], "[REDACTED:json_secret]");
        assert_eq!(output["nested"][0]["text"], "[REDACTED:private]ok");
        let combined = steps[4].tool_output.as_deref().unwrap();
        assert!(combined.starts_with("demo_field_text\n"));
        assert!(combined.contains("[REDACTED:json_secret]"));
        let rendered = serde_json::to_string(&result).unwrap();
        assert!(!rendered.contains("hidden_note") && !rendered.contains("placeholder_value"));
    }

    #[test]
    fn nested_json_strings_in_tool_fields_remain_parseable_and_redacted() {
        let dir = TempDir::new().unwrap();
        let inner = serde_json::json!({"password":"placeholder_value","label":"demo_field_text"});
        let payload = serde_json::json!({"items":[inner.to_string()]});
        let call = serde_json::json!({"type":"tool/call","data":{"arguments":payload}});
        let result =
            serde_json::json!({"type":"tool/result","data":{"output":payload.to_string()}});
        let (config, req) = dsh_log(&dir, &format!("{call}\n{result}"));
        let record = read_work_record_with_config(&config, &req);
        for field in [&record.steps[0].tool_input, &record.steps[1].tool_output] {
            let outer: Value = serde_json::from_str(field.as_deref().unwrap()).unwrap();
            let nested: Value = serde_json::from_str(outer["items"][0].as_str().unwrap()).unwrap();
            assert_eq!(nested["password"], "[REDACTED:json_secret]");
            assert_eq!(nested["label"], "demo_field_text");
        }
    }

    #[test]
    fn encoded_documents_share_one_depth_budget() {
        let wrap = |text: &str| format!("{}{text}{}", "[".repeat(70), "]".repeat(70));
        let inner = wrap(r#""hidden_note""#);
        let outer = wrap(&serde_json::to_string(&inner).unwrap());
        let clean = redact_embedded_json(&outer).unwrap();
        assert!(!clean.contains("hidden_note"));
        assert!(clean.contains("null"));
        assert!(serde_json::from_str::<Value>(&clean).is_ok());
    }

    #[test]
    fn dsh_tool_results_prefer_message_then_nonempty_flat_fields() {
        let log = [
            r#"{"type":"tool/result","data":{"content":"first","toolName":"read","is_error":true,"call_id":"call-a"}}"#,
            r#"{"type":"tool/result","data":{"message":{"content":[],"name":" "},"content":null,"name":"write","status":"ERROR","output":[{"type":"text","text":"second"}]}}"#,
            r#"{"type":"tool/result","data":{"output":"  ","result":"third","isError":false,"status":"error"}}"#,
            r#"{"type":"tool/result","data":{"message":{"toolName":"inner","source":{"callId":"call-b"},"output":"fourth","is_error":false},"name":"outer","isError":true,"result":"ignored"}}"#,
        ].join("\n");
        let turns = parse_dsh_turns(&log);
        let steps = &turns[0].steps;
        assert_eq!(steps.len(), 4);
        for (s, (output, name, error)) in steps.iter().zip([
            ("first", Some("read"), true),
            ("second", Some("write"), true),
            ("third", None, false),
            ("fourth", Some("inner"), false),
        ]) {
            assert_eq!(s.tool_output.as_deref(), Some(output));
            assert_eq!(s.tool_name.as_deref(), name);
            assert_eq!(s.is_error, Some(error));
        }
        assert_eq!(steps[0].call_id.as_deref(), Some("call-a"));
        assert_eq!(steps[3].call_id.as_deref(), Some("call-b"));
    }

    #[test]
    fn explicit_targets_never_fall_back_to_an_unrelated_turn() {
        let dir = TempDir::new().unwrap();
        let log = [
            r#"{"type":"turn/start","time":1700000000,"data":{"turn":1}}"#,
            r#"{"type":"tool/call","data":{"name":"flock_send","arguments":{"content":"first answer"}}}"#,
            r#"{"type":"turn/start","time":1700003600000,"data":{"turn":2}}"#,
            r#"{"type":"tool/call","data":{"name":"flock_send","arguments":{"content":"second answer"}}}"#,
        ].join("\n");
        let (config, mut req) = dsh_log(&dir, &log);
        let t = 1_700_000_000_000;
        for (time, content, expected) in [
            (None, None, Some(2)),
            (None, Some("first  answer"), Some(1)),
            (Some(t / 1000), None, Some(1)),
            (
                Some(t + TIME_MATCH_WINDOW_MS),
                Some("first answer"),
                Some(1),
            ),
            (Some(t + TIME_MATCH_WINDOW_MS + 1), None, None),
            (Some(t), Some("second answer"), None),
            (Some(t), Some("no match"), None),
            (None, Some("no match"), None),
            (Some(i64::MIN), None, None),
            (Some(i64::MAX), Some("first answer"), None),
        ] {
            req.target_time_ms = time;
            req.message_content = content.map(str::to_owned);
            let result = read_work_record_with_config(&config, &req);
            assert_eq!(result.turn, expected, "{time:?} {content:?}");
            assert_eq!(result.available, expected.is_some());
            assert_eq!(result.steps.is_empty(), expected.is_none());
        }
    }

    #[test]
    fn content_target_is_not_satisfied_by_a_shorter_unrelated_reply_or_shared_prefix() {
        let dir = TempDir::new().unwrap();
        let prefix = "shared context ".repeat(6);
        let mut lines = Vec::new();
        for text in [
            format!("{prefix}first"),
            format!("{prefix}second"),
            "ok".into(),
        ] {
            lines.push(serde_json::json!({"type":"turn/start"}).to_string());
            lines.push(
                serde_json::json!({
                    "type":"tool/call", "data":{"name":"flock_send","arguments":{"content":text}}
                })
                .to_string(),
            );
        }
        let (config, mut req) = dsh_log(&dir, &lines.join("\n"));
        for (message, expected) in [
            ("book review".to_owned(), None),
            (format!("{prefix}first"), Some(1)),
            ("context second".to_owned(), Some(2)),
        ] {
            req.message_content = Some(message);
            assert_eq!(read_work_record_with_config(&config, &req).turn, expected);
        }
    }

    #[test]
    fn timestamps_and_block_sequences_handle_extreme_values() {
        assert_eq!(normalize_epoch_ms(9_999_999_999), 9_999_999_999_000);
        assert_eq!(normalize_epoch_ms(10_000_000_000), 10_000_000_000);
        assert_eq!(normalize_epoch_ms(i64::MIN), i64::MIN);
        let dir = TempDir::new().unwrap();
        let logs = dir.path().join("demo/.system_generated/logs");
        fs::create_dir_all(&logs).unwrap();
        let event = serde_json::json!({
            "type":"PLANNER_RESPONSE", "time": i64::MAX, "step_index": i64::MAX,
            "thinking":"demo_field_text", "tool_calls":[{"name":"one"},{"name":"two"}]
        });
        fs::write(logs.join("transcript.jsonl"), format!("\u{feff}{event}")).unwrap();
        let mut config = SessionGraphConfig::isolated(dir.path().join("index.db"));
        config.antigravity_root = Some(dir.path().to_owned());
        let req = WorkRecordRequest {
            session_id: "demo".into(),
            target_time_ms: Some(i64::MAX),
            ..Default::default()
        };
        let result = read_work_record_with_config(&config, &req);
        assert_eq!(result.steps.len(), 3);
        assert!(result.steps.windows(2).all(|s| s[0].seq < s[1].seq));
        assert_eq!(result.steps[2].seq, i64::MAX);
    }

    #[test]
    fn work_record_enforces_both_file_and_decoded_limits() {
        let dir = TempDir::new().unwrap();
        let log = format!(
            r#"{{"type":"tool/result","data":{{"result":"{}"}}}}"#,
            "a".repeat(4096)
        );
        let (mut config, req) = dsh_log(&dir, &log);
        config.max_file_bytes = 256;
        let result = read_work_record_with_config(&config, &req);
        assert!(!result.available);
        assert!(
            result
                .note
                .unwrap()
                .contains("decompressed output exceeds 256")
        );
        config.max_file_bytes = log.len() as u64;
        assert!(read_work_record_with_config(&config, &req).available);
        let plain = dir.path().join("plain.jsonl");
        fs::write(&plain, &log).unwrap();
        assert!(
            parse_session_log_with_limit(&plain, "dsh", 256)
                .unwrap_err()
                .contains("limit")
        );
    }

    #[test]
    fn extracts_dsh_thinking_tools_and_matches_flock_send_turn() {
        let tmp = TempDir::new().unwrap();
        let dsh_root = tmp.path().join("dsh_sessions");
        let session_dir = dsh_root.join("proj").join("session-dsh-1");
        fs::create_dir_all(&session_dir).unwrap();

        let log = [
            r#"{"type":"session","version":4,"id":"session-dsh-1","createdAt":1000,"cwd":"/tmp/proj"}"#,
            r#"{"type":"turn/start","seq":1,"time":1000,"data":{"turn":1}}"#,
            r#"{"type":"assistant/message","seq":2,"time":1100,"data":{"turn":1,"message":{"content":[{"type":"reasoning","text":"old reasoning"},{"type":"text","text":"old answer"}]}}}"#,
            r#"{"type":"turn/start","seq":3,"time":2000,"data":{"turn":2}}"#,
            r#"{"type":"assistant/message","seq":4,"time":2100,"data":{"turn":2,"message":{"content":[{"type":"reasoning","text":"checking Cargo.toml first"}]}}}"#,
            r#"{"type":"tool/call","seq":5,"time":2200,"data":{"turn":2,"callId":"c1","name":"read_file","arguments":{"path":"Cargo.toml"}}}"#,
            r#"{"type":"tool/result","seq":6,"time":2300,"data":{"turn":2,"message":{"toolCallId":"c1","content":[{"type":"text","text":"version = \"0.1.1\""}]}}}"#,
            r#"{"type":"tool/call","seq":7,"time":2400,"data":{"turn":2,"callId":"c2","name":"flock_send","arguments":"{\"targets\":[{\"peer_id\":\"human\"}],\"content\":\"Here is the audit result.\"}"}}"#,
        ]
        .join("\n");

        let compressed = zstd::encode_all(log.as_bytes(), 3).unwrap();
        let mut f = fs::File::create(session_dir.join("session.v4.jsonl.zstd")).unwrap();
        f.write_all(&compressed).unwrap();

        let mut cfg = SessionGraphConfig::isolated(tmp.path().join("sg.db"));
        cfg.dsh_sessions_root = Some(dsh_root);

        let res = read_work_record_with_config(
            &cfg,
            &WorkRecordRequest {
                source: Some("dsh".to_owned()),
                session_id: "session-dsh-1".to_owned(),
                target_time_ms: Some(2500),
                message_content: Some("Here is the audit result.".to_owned()),
                max_steps: None,
            },
        );

        assert!(res.available);
        assert_eq!(res.source.as_deref(), Some("dsh"));
        assert_eq!(res.turn, Some(2));
        assert_eq!(res.steps.len(), 4);
        assert_eq!(res.steps[0].kind, WorkStepKind::Thinking);
        assert_eq!(
            res.steps[0].text.as_deref(),
            Some("checking Cargo.toml first")
        );
        assert_eq!(res.steps[1].kind, WorkStepKind::ToolCall);
        assert_eq!(res.steps[1].tool_name.as_deref(), Some("read_file"));
        assert_eq!(res.steps[2].kind, WorkStepKind::ToolResult);
        assert_eq!(
            res.steps[2].tool_output.as_deref(),
            Some("version = \"0.1.1\"")
        );
        assert_eq!(res.steps[3].tool_name.as_deref(), Some("flock_send"));
    }

    #[test]
    fn extracts_antigravity_work_records() {
        let tmp = TempDir::new().unwrap();

        let ag_root = tmp.path().join("brain");
        let ag_logs = ag_root
            .join("conv-agy-1")
            .join(".system_generated")
            .join("logs");
        fs::create_dir_all(&ag_logs).unwrap();
        let ag_log = [
            r#"{"step_index":0,"type":"USER_INPUT","created_at":"2026-12-04T10:00:00Z","content":"check status"}"#,
            r#"{"step_index":1,"type":"PLANNER_RESPONSE","created_at":"2026-12-04T10:00:02Z","thinking":"let me inspect git log","tool_calls":[{"name":"run_command","args":{"CommandLine":"git status"}}],"content":""}"#,
            r#"{"step_index":2,"type":"PLANNER_RESPONSE","created_at":"2026-12-04T10:00:05Z","thinking":"done checking","tool_calls":[{"name":"flock_send","args":{"content":"All clean on master"}}],"content":"Sent reply"}"#,
        ]
        .join("\n");
        fs::write(ag_logs.join("transcript.jsonl"), ag_log).unwrap();

        let mut cfg = SessionGraphConfig::isolated(tmp.path().join("sg.db"));
        cfg.antigravity_root = Some(ag_root);

        let ag_res = read_work_record_with_config(
            &cfg,
            &WorkRecordRequest {
                source: Some("antigravity".to_owned()),
                session_id: "conv-agy-1".to_owned(),
                target_time_ms: None,
                message_content: Some("All clean on master".to_owned()),
                max_steps: None,
            },
        );
        assert!(ag_res.available);
        assert_eq!(ag_res.steps.len(), 4);
        assert_eq!(ag_res.steps[0].kind, WorkStepKind::Thinking);
        assert_eq!(ag_res.steps[1].tool_name.as_deref(), Some("run_command"));
    }

    #[test]
    fn validation_errors_sanitize_request_fields() {
        let dir = TempDir::new().unwrap();
        let config = SessionGraphConfig::isolated(dir.path().join("index.db"));
        for session_id in ["", "../demo<private>hidden_note"] {
            let req = WorkRecordRequest {
                session_id: session_id.into(),
                source: Some("<PRIVATE>hidden_note</PRIVATE>demo".into()),
                ..Default::default()
            };
            let result = read_work_record_with_config(&config, &req);
            assert!(!result.available);
            assert_eq!(result.source.as_deref(), Some("[REDACTED:private]demo"));
            assert!(
                !serde_json::to_string(&result)
                    .unwrap()
                    .contains("hidden_note")
            );
        }
    }

    #[test]
    fn rejects_path_traversal_session_ids_and_delegates_to_pluggable_scanner() {
        let tmp = TempDir::new().unwrap();
        let cfg = SessionGraphConfig::isolated(tmp.path().join("sg.db"));

        // Path traversal attempts must be rejected cleanly
        for bad_id in ["../secret", "a/b", r"a\b", "..", "."] {
            let res = read_work_record_with_config(
                &cfg,
                &WorkRecordRequest {
                    source: Some("antigravity".to_owned()),
                    session_id: bad_id.to_owned(),
                    target_time_ms: None,
                    message_content: None,
                    max_steps: None,
                },
            );
            assert!(!res.available, "bad_id `{bad_id}` must not succeed");
            assert!(
                res.note
                    .as_deref()
                    .is_some_and(|n| n.contains("path traversal")),
                "expected path traversal error for `{bad_id}`, got {:?}",
                res.note
            );
        }

        // Pluggable scanner overrides locate_session_log + extract_work_record
        let custom_log = tmp.path().join("custom-conv-42.log");
        fs::write(&custom_log, "custom payload").unwrap();

        struct CustomScanner {
            log_path: PathBuf,
        }

        impl SessionSourceScanner for CustomScanner {
            fn source_id(&self) -> &'static str {
                "antigravity"
            }

            fn scan(&self, _config: &SessionGraphConfig) -> Vec<crate::DiscoveredSession> {
                Vec::new()
            }

            fn parse(
                &self,
                _discovered: &crate::DiscoveredSession,
                _limits: &crate::ParseLimits,
            ) -> Result<crate::ParsedSession, String> {
                Err("unused".to_owned())
            }

            fn locate_session_log(
                &self,
                _config: &SessionGraphConfig,
                session_id: &str,
            ) -> Option<PathBuf> {
                matches!(session_id, "conv-42" | "conv-error" | "conv-json-error")
                    .then(|| self.log_path.clone())
            }

            fn extract_work_record(
                &self,
                source_path: &Path,
                req: &WorkRecordRequest,
            ) -> crate::Result<Option<WorkRecordResult>> {
                assert_eq!(source_path, self.log_path);
                if req.session_id == "conv-error" {
                    return Err(crate::SessionGraphError::Io(
                        "failed<PRIVATE>hidden_note".into(),
                    ));
                }
                if req.session_id == "conv-json-error" {
                    return Err(crate::SessionGraphError::Io(
                        r#"{"items":[{"password":"placeholder_value"}]}"#.into(),
                    ));
                }
                Ok(Some(WorkRecordResult {
                    available: true,
                    source: Some("antigravity<private>hidden_note</private>".into()),
                    session_id: Some(format!("{}<private>hidden_note", req.session_id)),
                    turn: Some(7),
                    steps: vec![
                        WorkRecordStep {
                            seq: 1,
                            time: 9999,
                            kind: WorkStepKind::Thinking,
                            text: Some(
                                "from custom antigravity scanner<PRIVATE>hidden_note".into()
                            ),
                            call_id: Some("x".repeat(300)),
                            tool_name: Some("name<private>hidden_note".into()),
                            tool_input: Some(
                                r#"{"nested":[{"password":"placeholder_value"}]}"#.into()
                            ),
                            tool_output: Some(
                                "demo_field_text<private>hidden_note</private>".into()
                            ),
                            is_error: None,
                        };
                        2
                    ],
                    note: Some("note<private>hidden_note".into()),
                }))
            }
        }

        let scanners = crate::default_scanners_with_override(Box::new(CustomScanner {
            log_path: custom_log,
        }));
        let engine = SessionGraphEngine::with_scanners(cfg, scanners);
        let res = engine.read_work_record(&WorkRecordRequest {
            source: Some("antigravity".to_owned()),
            session_id: "conv-42".to_owned(),
            target_time_ms: None,
            message_content: None,
            max_steps: Some(1),
        });
        assert!(res.available);
        assert_eq!(res.turn, Some(7));
        assert_eq!(res.steps.len(), 1);
        assert_eq!(
            res.steps[0].text.as_deref(),
            Some("from custom antigravity scanner[REDACTED:private]")
        );
        assert_eq!(res.steps[0].call_id.as_deref().unwrap().len(), 256);
        let rendered = serde_json::to_string(&res).unwrap();
        assert!(!rendered.contains("hidden_note") && !rendered.contains("placeholder_value"));
        assert!(rendered.contains("[REDACTED:json_secret]"));
        let failure = engine.read_work_record(&WorkRecordRequest {
            session_id: "conv-error".into(),
            source: Some("antigravity".into()),
            ..Default::default()
        });
        assert!(!failure.available);
        let note = failure.note.unwrap();
        assert!(note.contains("failed[REDACTED:private]") && !note.contains("hidden_note"));
        let failure = engine.read_work_record(&WorkRecordRequest {
            session_id: "conv-json-error".into(),
            source: Some("antigravity".into()),
            ..Default::default()
        });
        let note = failure.note.unwrap();
        assert!(note.starts_with("SESSIONGRAPH_IO: "));
        assert!(note.contains("[REDACTED:json_secret]") && !note.contains("placeholder_value"));

        // Also verify indexed non-builtin pluggable source (e.g. "chatgpt") resolves via SQLite index
        let chatgpt_log = tmp.path().join("codex-rollout.jsonl");
        fs::write(&chatgpt_log, "codex payload").unwrap();

        struct IndexedChatGptScanner {
            log_path: PathBuf,
        }

        impl SessionSourceScanner for IndexedChatGptScanner {
            fn source_id(&self) -> &'static str {
                "chatgpt"
            }

            fn scan(&self, _config: &SessionGraphConfig) -> Vec<crate::DiscoveredSession> {
                vec![crate::DiscoveredSession {
                    source: "chatgpt",
                    source_path: self.log_path.display().to_string(),
                    session_dir: self.log_path.parent().unwrap().to_path_buf(),
                    file_path: self.log_path.clone(),
                    workspace_fallback: "/tmp/ws".to_owned(),
                    id_fallback: "chatgpt-sess-1".to_owned(),
                    mtime: 100,
                    size: 13,
                    payload: crate::DiscoveredPayload::Preparsed(crate::ParsedSession {
                        id: "chatgpt-sess-1".to_owned(),
                        cwd: "/tmp/ws".to_owned(),
                        title: Some("ChatGPT session".to_owned()),
                        created_at: 100,
                        last_at: 100,
                        parent_session: None,
                        origin: Some("chatgpt".to_owned()),
                        agent_preset: None,
                        turns: 1,
                        entries: Vec::new(),
                    }),
                }]
            }

            fn parse(
                &self,
                _discovered: &crate::DiscoveredSession,
                _limits: &crate::ParseLimits,
            ) -> Result<crate::ParsedSession, String> {
                Err("unused".to_owned())
            }

            fn extract_work_record(
                &self,
                source_path: &Path,
                req: &WorkRecordRequest,
            ) -> crate::Result<Option<WorkRecordResult>> {
                assert_eq!(source_path, self.log_path);
                Ok(Some(WorkRecordResult {
                    available: true,
                    source: Some("chatgpt".to_owned()),
                    session_id: Some(req.session_id.clone()),
                    turn: Some(1),
                    steps: vec![WorkRecordStep {
                        seq: 1,
                        time: 100,
                        kind: WorkStepKind::Thinking,
                        text: Some("from indexed chatgpt scanner".to_owned()),
                        call_id: None,
                        tool_name: None,
                        tool_input: None,
                        tool_output: None,
                        is_error: None,
                    }],
                    note: None,
                }))
            }
        }

        let chatgpt_cfg = SessionGraphConfig::isolated(tmp.path().join("sg-chatgpt.db"));
        let chatgpt_engine = SessionGraphEngine::with_scanners(
            chatgpt_cfg,
            vec![Box::new(IndexedChatGptScanner {
                log_path: chatgpt_log,
            })],
        );
        chatgpt_engine
            .index(crate::IndexRequest::default())
            .unwrap();
        let chatgpt_res = chatgpt_engine.read_work_record(&WorkRecordRequest {
            source: None,
            session_id: "chatgpt-sess-1".to_owned(),
            target_time_ms: None,
            message_content: None,
            max_steps: None,
        });
        assert!(chatgpt_res.available);
        assert_eq!(chatgpt_res.source.as_deref(), Some("chatgpt"));
        assert_eq!(
            chatgpt_res.steps[0].text.as_deref(),
            Some("from indexed chatgpt scanner")
        );

        // Also verify pluggable "claude" scanner resolves both via SQLite index and unindexed locate_session_log
        let claude_indexed_log = tmp.path().join("claude-indexed.jsonl");
        let claude_live_log = tmp.path().join("claude-live.jsonl");
        fs::write(&claude_indexed_log, "claude indexed payload").unwrap();
        fs::write(&claude_live_log, "claude live payload").unwrap();

        struct PluggableClaudeScanner {
            indexed_log: PathBuf,
            live_log: PathBuf,
        }

        impl SessionSourceScanner for PluggableClaudeScanner {
            fn source_id(&self) -> &'static str {
                "claude"
            }

            fn scan(&self, _config: &SessionGraphConfig) -> Vec<crate::DiscoveredSession> {
                vec![crate::DiscoveredSession {
                    source: "claude",
                    source_path: self.indexed_log.display().to_string(),
                    session_dir: self.indexed_log.parent().unwrap().to_path_buf(),
                    file_path: self.indexed_log.clone(),
                    workspace_fallback: "/tmp/ws-claude".to_owned(),
                    id_fallback: "claude-sess-indexed".to_owned(),
                    mtime: 200,
                    size: 22,
                    payload: crate::DiscoveredPayload::Preparsed(crate::ParsedSession {
                        id: "claude-sess-indexed".to_owned(),
                        cwd: "/tmp/ws-claude".to_owned(),
                        title: Some("Claude session".to_owned()),
                        created_at: 200,
                        last_at: 200,
                        parent_session: None,
                        origin: Some("claude".to_owned()),
                        agent_preset: None,
                        turns: 1,
                        entries: Vec::new(),
                    }),
                }]
            }

            fn parse(
                &self,
                _discovered: &crate::DiscoveredSession,
                _limits: &crate::ParseLimits,
            ) -> Result<crate::ParsedSession, String> {
                Err("unused".to_owned())
            }

            fn locate_session_log(
                &self,
                _config: &SessionGraphConfig,
                session_id: &str,
            ) -> Option<PathBuf> {
                (session_id == "claude-sess-live").then(|| self.live_log.clone())
            }

            fn extract_work_record(
                &self,
                source_path: &Path,
                req: &WorkRecordRequest,
            ) -> crate::Result<Option<WorkRecordResult>> {
                let label = if source_path == self.indexed_log {
                    "from indexed claude scanner"
                } else {
                    assert_eq!(source_path, self.live_log);
                    "from live claude locate_session_log"
                };
                Ok(Some(WorkRecordResult {
                    available: true,
                    source: Some("claude".to_owned()),
                    session_id: Some(req.session_id.clone()),
                    turn: Some(1),
                    steps: vec![WorkRecordStep {
                        seq: 1,
                        time: 200,
                        kind: WorkStepKind::Thinking,
                        text: Some(label.to_owned()),
                        call_id: None,
                        tool_name: None,
                        tool_input: None,
                        tool_output: None,
                        is_error: None,
                    }],
                    note: None,
                }))
            }
        }

        let claude_cfg = SessionGraphConfig::isolated(tmp.path().join("sg-claude.db"));
        let claude_engine = SessionGraphEngine::with_scanners(
            claude_cfg,
            vec![Box::new(PluggableClaudeScanner {
                indexed_log: claude_indexed_log,
                live_log: claude_live_log,
            })],
        );
        claude_engine.index(crate::IndexRequest::default()).unwrap();

        let claude_indexed_res = claude_engine.read_work_record(&WorkRecordRequest {
            source: None,
            session_id: "claude-sess-indexed".to_owned(),
            target_time_ms: None,
            message_content: None,
            max_steps: None,
        });
        assert!(claude_indexed_res.available);
        assert_eq!(claude_indexed_res.source.as_deref(), Some("claude"));
        assert_eq!(
            claude_indexed_res.steps[0].text.as_deref(),
            Some("from indexed claude scanner")
        );

        let claude_live_res = claude_engine.read_work_record(&WorkRecordRequest {
            source: Some("claude".to_owned()),
            session_id: "claude-sess-live".to_owned(),
            target_time_ms: None,
            message_content: None,
            max_steps: None,
        });
        assert!(claude_live_res.available);
        assert_eq!(claude_live_res.source.as_deref(), Some("claude"));
        assert_eq!(
            claude_live_res.steps[0].text.as_deref(),
            Some("from live claude locate_session_log")
        );
    }

    #[test]
    fn pluggable_grok_scanner_resolves_indexed_and_live_work_records() {
        let tmp = tempfile::tempdir().unwrap();
        let indexed_log = tmp.path().join("grok-indexed.jsonl");
        let live_log = tmp.path().join("grok-live.jsonl");
        fs::write(&indexed_log, "grok indexed payload").unwrap();
        fs::write(&live_log, "grok live payload").unwrap();

        struct PluggableGrokScanner {
            indexed_log: PathBuf,
            live_log: PathBuf,
        }

        impl SessionSourceScanner for PluggableGrokScanner {
            fn source_id(&self) -> &'static str {
                "grok"
            }

            fn scan(&self, _config: &SessionGraphConfig) -> Vec<crate::DiscoveredSession> {
                vec![crate::DiscoveredSession {
                    source: "grok",
                    source_path: self.indexed_log.display().to_string(),
                    session_dir: self.indexed_log.parent().unwrap().to_path_buf(),
                    file_path: self.indexed_log.clone(),
                    workspace_fallback: "/tmp/ws-grok".to_owned(),
                    id_fallback: "grok-sess-indexed".to_owned(),
                    mtime: 300,
                    size: 20,
                    payload: crate::DiscoveredPayload::Preparsed(crate::ParsedSession {
                        id: "grok-sess-indexed".to_owned(),
                        cwd: "/tmp/ws-grok".to_owned(),
                        title: Some("Grok Build session".to_owned()),
                        created_at: 300,
                        last_at: 300,
                        parent_session: None,
                        origin: Some("grok".to_owned()),
                        agent_preset: None,
                        turns: 1,
                        entries: Vec::new(),
                    }),
                }]
            }

            fn parse(
                &self,
                _discovered: &crate::DiscoveredSession,
                _limits: &crate::ParseLimits,
            ) -> Result<crate::ParsedSession, String> {
                Err("unused".to_owned())
            }

            fn locate_session_log(
                &self,
                _config: &SessionGraphConfig,
                session_id: &str,
            ) -> Option<PathBuf> {
                (session_id == "grok-sess-live").then(|| self.live_log.clone())
            }

            fn extract_work_record(
                &self,
                source_path: &Path,
                req: &WorkRecordRequest,
            ) -> crate::Result<Option<WorkRecordResult>> {
                let label = if source_path == self.indexed_log {
                    "from indexed grok scanner"
                } else {
                    assert_eq!(source_path, self.live_log);
                    "from live grok locate_session_log"
                };
                Ok(Some(WorkRecordResult {
                    available: true,
                    source: Some("grok".to_owned()),
                    session_id: Some(req.session_id.clone()),
                    turn: Some(1),
                    steps: vec![WorkRecordStep {
                        seq: 1,
                        time: 300,
                        kind: WorkStepKind::Thinking,
                        text: Some(label.to_owned()),
                        call_id: None,
                        tool_name: None,
                        tool_input: None,
                        tool_output: None,
                        is_error: None,
                    }],
                    note: None,
                }))
            }
        }

        let cfg = SessionGraphConfig::isolated(tmp.path().join("sg-grok.db"));
        let engine = SessionGraphEngine::with_scanners(
            cfg,
            vec![Box::new(PluggableGrokScanner {
                indexed_log,
                live_log,
            })],
        );
        engine.index(crate::IndexRequest::default()).unwrap();

        let indexed_res = engine.read_work_record(&WorkRecordRequest {
            source: None,
            session_id: "grok-sess-indexed".to_owned(),
            target_time_ms: None,
            message_content: None,
            max_steps: None,
        });
        assert!(indexed_res.available);
        assert_eq!(indexed_res.source.as_deref(), Some("grok"));
        assert_eq!(
            indexed_res.steps[0].text.as_deref(),
            Some("from indexed grok scanner")
        );

        let live_res = engine.read_work_record(&WorkRecordRequest {
            source: Some("grok".to_owned()),
            session_id: "grok-sess-live".to_owned(),
            target_time_ms: None,
            message_content: None,
            max_steps: None,
        });
        assert!(live_res.available);
        assert_eq!(live_res.source.as_deref(), Some("grok"));
        assert_eq!(
            live_res.steps[0].text.as_deref(),
            Some("from live grok locate_session_log")
        );
    }

    #[test]
    fn pluggable_buddy_scanners_dispatch_cleanly_for_codebuddy() {
        struct PluggableBuddyScanner {
            source_id: &'static str,
            indexed_log: PathBuf,
            live_log: PathBuf,
            indexed_sid: String,
            live_sid: String,
        }

        impl SessionSourceScanner for PluggableBuddyScanner {
            fn source_id(&self) -> &'static str {
                self.source_id
            }

            fn scan(&self, _config: &SessionGraphConfig) -> Vec<crate::DiscoveredSession> {
                vec![crate::DiscoveredSession {
                    source: self.source_id,
                    source_path: self.indexed_log.display().to_string(),
                    session_dir: self.indexed_log.parent().unwrap().to_path_buf(),
                    file_path: self.indexed_log.clone(),
                    workspace_fallback: format!("/tmp/ws-{}", self.source_id),
                    id_fallback: self.indexed_sid.clone(),
                    mtime: 400,
                    size: 24,
                    payload: crate::DiscoveredPayload::Preparsed(crate::ParsedSession {
                        id: self.indexed_sid.clone(),
                        cwd: format!("/tmp/ws-{}", self.source_id),
                        title: Some(format!("{} session", self.source_id)),
                        created_at: 400,
                        last_at: 400,
                        parent_session: None,
                        origin: Some(self.source_id.to_owned()),
                        agent_preset: None,
                        turns: 1,
                        entries: vec![crate::ParsedEntry {
                            seq: 1,
                            time: 400,
                            turn: Some(1),
                            kind: "user",
                            text: format!("dispatch token {}", self.source_id),
                            clipped: false,
                        }],
                    }),
                }]
            }

            fn parse(
                &self,
                _discovered: &crate::DiscoveredSession,
                _limits: &crate::ParseLimits,
            ) -> Result<crate::ParsedSession, String> {
                Err("unused".to_owned())
            }

            fn locate_session_log(
                &self,
                _config: &SessionGraphConfig,
                session_id: &str,
            ) -> Option<PathBuf> {
                (session_id == self.live_sid).then(|| self.live_log.clone())
            }

            fn extract_work_record(
                &self,
                source_path: &Path,
                req: &WorkRecordRequest,
            ) -> crate::Result<Option<WorkRecordResult>> {
                let label = if source_path == self.indexed_log {
                    format!("indexed {}", self.source_id)
                } else {
                    assert_eq!(source_path, self.live_log);
                    format!("live {}", self.source_id)
                };
                Ok(Some(WorkRecordResult {
                    available: true,
                    source: Some(self.source_id.to_owned()),
                    session_id: Some(req.session_id.clone()),
                    turn: Some(1),
                    steps: vec![WorkRecordStep {
                        seq: 1,
                        time: 400,
                        kind: WorkStepKind::Thinking,
                        text: Some(label),
                        call_id: None,
                        tool_name: None,
                        tool_input: None,
                        tool_output: None,
                        is_error: None,
                    }],
                    note: None,
                }))
            }
        }

        let tmp = tempfile::tempdir().unwrap();
        let sources: [&'static str; 5] = ["codebuddy", "zcode", "qoder", "kimi", "pi"];
        let mut scanners: Vec<Box<dyn SessionSourceScanner>> = Vec::new();
        for src in sources {
            let indexed_log = tmp.path().join(format!("{src}-indexed.jsonl"));
            let live_log = tmp.path().join(format!("{src}-live.jsonl"));
            fs::write(&indexed_log, "indexed").unwrap();
            fs::write(&live_log, "live").unwrap();
            scanners.push(Box::new(PluggableBuddyScanner {
                source_id: src,
                indexed_log,
                live_log,
                indexed_sid: format!("{src}-sess-indexed"),
                live_sid: format!("{src}-sess-live"),
            }));
        }

        let cfg = SessionGraphConfig::isolated(tmp.path().join("sg-buddy.db"));
        let engine = SessionGraphEngine::with_scanners(cfg, scanners);
        let report = engine.index(crate::IndexRequest::default()).unwrap();
        assert_eq!(report.sessions, sources.len() as u32);

        for src in sources {
            let indexed_res = engine.read_work_record(&WorkRecordRequest {
                source: None,
                session_id: format!("{src}-sess-indexed"),
                target_time_ms: None,
                message_content: None,
                max_steps: None,
            });
            assert!(indexed_res.available, "{src} indexed available");
            assert_eq!(indexed_res.source.as_deref(), Some(src));
            assert_eq!(
                indexed_res.steps[0].text.as_deref(),
                Some(format!("indexed {src}").as_str())
            );

            let live_res = engine.read_work_record(&WorkRecordRequest {
                source: Some(src.to_owned()),
                session_id: format!("{src}-sess-live"),
                target_time_ms: None,
                message_content: None,
                max_steps: None,
            });
            assert!(live_res.available, "{src} live available");
            assert_eq!(live_res.source.as_deref(), Some(src));
            assert_eq!(
                live_res.steps[0].text.as_deref(),
                Some(format!("live {src}").as_str())
            );

            let search_res = engine
                .query(crate::SessionGraphQuery {
                    operation: Some("search".to_owned()),
                    query: Some("dispatch".to_owned()),
                    source: Some(src.to_owned()),
                    ..Default::default()
                })
                .unwrap();
            assert_eq!(search_res["total"], 1);
            assert_eq!(search_res["hits"][0]["source"], src);
            assert_eq!(
                search_res["hits"][0]["sessionId"],
                format!("{src}-sess-indexed")
            );

            let tl_res = engine
                .query(crate::SessionGraphQuery {
                    operation: Some("timeline".to_owned()),
                    source: Some(src.to_owned()),
                    ..Default::default()
                })
                .unwrap();
            assert_eq!(tl_res["sessions"].as_array().unwrap().len(), 1);
            assert_eq!(tl_res["sessions"][0]["source"], src);
        }
    }
}
