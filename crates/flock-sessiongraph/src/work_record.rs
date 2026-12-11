//! On-demand extraction of per-turn model work records (thinking, tool calls, tool results)
//! directly from source harness session logs (`dsh`, `antigravity`).

use std::fs;
use std::path::{Path, PathBuf};

use rusqlite::{params, OptionalExtension};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::decode::decompress_session_log;
use crate::parse::{
    argument_text, clip_text, number_field, parse_iso_millis, parse_record, string_field,
};
use crate::query::open_index;
use crate::scan::{log_version, SessionSourceScanner};
use crate::{write, SessionGraphConfig, SessionGraphEngine};

const MAX_WORK_STEP_CHARS: usize = 8_000;
const DEFAULT_MAX_WORK_STEPS: usize = 100;
const TIME_MATCH_WINDOW_MS: i64 = 10 * 60 * 1_000;

#[derive(Debug, Clone, Default)]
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
    let trimmed = session_id.trim();
    !trimmed.is_empty()
        && trimmed != "."
        && trimmed != ".."
        && !trimmed.contains('/')
        && !trimmed.contains('\\')
        && !trimmed.contains('\0')
        && !trimmed.contains("..")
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
    let session_id = req.session_id.trim();
    if session_id.is_empty() {
        return WorkRecordResult {
            available: false,
            source: req.source.clone(),
            session_id: None,
            turn: None,
            steps: Vec::new(),
            note: Some("session_id is required".to_owned()),
        };
    }

    if !is_safe_session_id(session_id) {
        return WorkRecordResult {
            available: false,
            source: req.source.clone(),
            session_id: Some(session_id.to_owned()),
            turn: None,
            steps: Vec::new(),
            note: Some("invalid session_id: path traversal segments are not allowed".to_owned()),
        };
    }

    let hint = req
        .source
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());

    // Consult registered custom/pluggable scanners first when locating & extracting work records.
    if let Some((source, path)) = locate_source_log_with_scanners(config, scanners, hint, session_id)
    {
        if let Some(scanner) = scanners.iter().find(|s| s.source_id() == source) {
            match scanner.extract_work_record(&path, req) {
                Ok(Some(res)) => return res,
                Err(err) => {
                    return WorkRecordResult {
                        available: false,
                        source: Some(source),
                        session_id: Some(session_id.to_owned()),
                        turn: None,
                        steps: Vec::new(),
                        note: Some(err.to_string()),
                    };
                }
                Ok(None) => {}
            }
        }
    }

    let (source, turns) = match load_turns_for_session(config, scanners, hint, session_id) {
        Ok(res) => res,
        Err((src, reason)) => {
            return WorkRecordResult {
                available: false,
                source: src.or_else(|| req.source.clone()),
                session_id: Some(session_id.to_owned()),
                turn: None,
                steps: Vec::new(),
                note: Some(reason),
            };
        }
    };

    if turns.is_empty() {
        return WorkRecordResult {
            available: false,
            source: Some(source),
            session_id: Some(session_id.to_owned()),
            turn: None,
            steps: Vec::new(),
            note: Some("No model work steps recorded in source log".to_owned()),
        };
    }

    let target_ms = req.target_time_ms.map(normalize_epoch_ms);
    let max_steps = req.max_steps.unwrap_or(DEFAULT_MAX_WORK_STEPS).max(1);
    let selected = select_matching_turn(&turns, target_ms, req.message_content.as_deref());

    let Some(turn) = selected else {
        return WorkRecordResult {
            available: false,
            source: Some(source),
            session_id: Some(session_id.to_owned()),
            turn: None,
            steps: Vec::new(),
            note: Some("No matching turn with thinking or tool steps found".to_owned()),
        };
    };

    let steps: Vec<WorkRecordStep> = turn
        .steps
        .iter()
        .take(max_steps)
        .cloned()
        .map(clip_step)
        .collect();

    let available = !steps.is_empty();
    WorkRecordResult {
        available,
        source: Some(source),
        session_id: Some(session_id.to_owned()),
        turn: Some(turn.turn_index),
        steps,
        note: if available {
            None
        } else {
            Some("Matched turn had no thinking or tool steps".to_owned())
        },
    }
}

fn load_turns_for_session(
    config: &SessionGraphConfig,
    scanners: &[Box<dyn SessionSourceScanner>],
    source_hint: Option<&str>,
    session_id: &str,
) -> Result<(String, Vec<ParsedTurn>), (Option<String>, String)> {
    let hint = source_hint.map(str::trim).filter(|s| !s.is_empty());

    if let Some((source, path)) = locate_source_log_with_scanners(config, scanners, hint, session_id) {
        let text = read_log_text(&path).map_err(|reason| (Some(source.clone()), reason))?;
        let turns = match source.as_str() {
            "dsh" => parse_dsh_turns(&text),
            "antigravity" => parse_antigravity_turns(&text),
            _ => Vec::new(),
        };
        return Ok((source, turns));
    }

    Err((None, "Source session log not found on disk".to_owned()))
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
        if let Some((source, source_path)) = row {
            if !source_path.starts_with(write::LIVE_SOURCE_PREFIX) {
                let p = PathBuf::from(&source_path);
                if p.is_file() {
                    return Some((source, p));
                }
            }
        }
    }

    // 2. Ask registered pluggable scanners next (respecting source_hint if provided).
    for scanner in scanners {
        let sid = scanner.source_id();
        if let Some(hint) = source_hint {
            if sid != hint {
                continue;
            }
        }
        if let Some(path) = scanner.locate_session_log(config, session_id) {
            if path.is_file() {
                return Some((sid.to_owned(), path));
            }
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
                if let Some(root) = config.antigravity_root.as_deref() {
                    let p = root
                        .join(session_id)
                        .join(".system_generated")
                        .join("logs")
                        .join("transcript.jsonl");
                    if p.is_file() {
                        return Some(("antigravity".to_owned(), p));
                    }
                }
            }
            "dsh" => {
                if let Some(root) = config.dsh_sessions_root.as_deref() {
                    if let Some(p) = find_dsh_session_file(root, session_id) {
                        return Some(("dsh".to_owned(), p));
                    }
                }
            }
            _ => {}
        }
    }

    None
}

fn find_dsh_session_file(sessions_root: &Path, session_id: &str) -> Option<PathBuf> {
    let workspaces = fs::read_dir(sessions_root).ok()?;
    for ws in workspaces.flatten() {
        if !ws.file_type().map(|t| t.is_dir()).unwrap_or(false) {
            continue;
        }
        let session_dir = ws.path().join(session_id);
        if !session_dir.is_dir() {
            continue;
        }
        let entries = fs::read_dir(&session_dir).ok()?;
        let mut best: Option<(PathBuf, u32)> = None;
        for entry in entries.flatten() {
            if !entry.file_type().map(|t| t.is_file()).unwrap_or(false) {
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

fn read_log_text(path: &Path) -> Result<String, String> {
    let buffer = fs::read(path).map_err(|e| format!("read {}: {e}", path.display()))?;
    let name = path.to_string_lossy();
    if name.ends_with(".zst") || name.ends_with(".zstd") {
        let raw = decompress_session_log(&buffer)?;
        Ok(String::from_utf8_lossy(&raw).into_owned())
    } else {
        Ok(String::from_utf8_lossy(&buffer).into_owned())
    }
}

fn ensure_turn<'a>(turns: &'a mut Vec<ParsedTurn>, default_time: i64) -> &'a mut ParsedTurn {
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
        let time = number_field(&record, "time").unwrap_or(last_time);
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
                    match string_field(block, "type").unwrap_or("") {
                        "reasoning" => {
                            if let Some(t) = string_field(block, "text") {
                                if !t.trim().is_empty() {
                                    turn.steps.push(WorkRecordStep {
                                        seq,
                                        time,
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
                                    turn.assistant_texts.push(t.to_owned());
                                }
                            }
                        }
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
                let name = string_field(d, "name").unwrap_or("tool").to_owned();
                let call_id = string_field(d, "callId")
                    .or_else(|| string_field(d, "id"))
                    .map(str::to_owned);
                let args_val = d.get("arguments");
                let input = argument_text(args_val);
                if name == "flock_send" || name.ends_with("flock_send") {
                    if let Some(content) = extract_flock_send_content(args_val) {
                        turn.flock_send_contents.push(content);
                    }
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
            "tool/result" => {
                let turn = ensure_turn(&mut turns, time);
                turn.touch_time(time);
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
                let output = msg
                    .and_then(|m| m.get("content"))
                    .map(extract_text_from_value)
                    .unwrap_or_default();
                let is_error = msg
                    .and_then(|m| m.get("isError").and_then(Value::as_bool))
                    .or_else(|| d.get("isError").and_then(Value::as_bool));
                turn.steps.push(WorkRecordStep {
                    seq,
                    time,
                    kind: WorkStepKind::ToolResult,
                    text: None,
                    call_id,
                    tool_name: None,
                    tool_input: None,
                    tool_output: (!output.trim().is_empty()).then_some(output),
                    is_error,
                });
            }
            _ => {}
        }
    }

    turns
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
            .or_else(|| number_field(&record, "time"))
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
                if let Some(thinking) = string_field(&record, "thinking") {
                    if !thinking.trim().is_empty() {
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
                }
                if let Some(calls) = record.get("tool_calls").and_then(Value::as_array) {
                    for call in calls {
                        let name = string_field(call, "name").unwrap_or("tool").to_owned();
                        let call_id = string_field(call, "id")
                            .or_else(|| string_field(call, "call_id"))
                            .map(str::to_owned);
                        let args_val = call.get("args").or_else(|| call.get("arguments"));
                        let input = argument_text(args_val);
                        if name.contains("flock_send") {
                            if let Some(content) = extract_flock_send_content(args_val) {
                                turn.flock_send_contents.push(content);
                            }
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
                if let Some(content) = string_field(&record, "content") {
                    if !content.trim().is_empty() {
                        turn.assistant_texts.push(content.to_owned());
                    }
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
                    Value::String(s) if !s.trim().is_empty() => Some(s.clone()),
                    Value::Object(_) => {
                        let btype = string_field(item, "type").unwrap_or("text");
                        if matches!(btype, "text" | "input_text" | "output_text" | "summary_text") {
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
    turns: &'a [ParsedTurn],
    target_time_ms: Option<i64>,
    message_content: Option<&str>,
) -> Option<&'a ParsedTurn> {
    let needle = message_content
        .map(normalize_for_match)
        .filter(|s| !s.is_empty());

    // Priority 1: match message text against flock_send args or assistant text.
    if let Some(ref snippet) = needle {
        let mut text_matches: Vec<&ParsedTurn> = turns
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

    // Priority 2: closest turn by timestamp within window.
    if let Some(target) = target_time_ms {
        let mut timed: Vec<(&ParsedTurn, i64)> = turns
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

fn clip_opt(opt: Option<String>) -> Option<String> {
    opt.map(|s| clip_text(&s, MAX_WORK_STEP_CHARS).0)
}

fn clip_step(mut step: WorkRecordStep) -> WorkRecordStep {
    step.text = clip_opt(step.text);
    step.tool_input = clip_opt(step.tool_input);
    step.tool_output = clip_opt(step.tool_output);
    step
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use tempfile::TempDir;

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
        assert_eq!(res.steps[0].text.as_deref(), Some("checking Cargo.toml first"));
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
                (session_id == "conv-42").then(|| self.log_path.clone())
            }

            fn extract_work_record(
                &self,
                source_path: &Path,
                req: &WorkRecordRequest,
            ) -> crate::Result<Option<WorkRecordResult>> {
                assert_eq!(source_path, self.log_path);
                Ok(Some(WorkRecordResult {
                    available: true,
                    source: Some("antigravity".to_owned()),
                    session_id: Some(req.session_id.clone()),
                    turn: Some(7),
                    steps: vec![WorkRecordStep {
                        seq: 1,
                        time: 9999,
                        kind: WorkStepKind::Thinking,
                        text: Some("from custom antigravity scanner".to_owned()),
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

        let scanners = crate::default_scanners_with_override(Box::new(CustomScanner {
            log_path: custom_log,
        }));
        let engine = SessionGraphEngine::with_scanners(cfg, scanners);
        let res = engine.read_work_record(&WorkRecordRequest {
            source: Some("antigravity".to_owned()),
            session_id: "conv-42".to_owned(),
            target_time_ms: None,
            message_content: None,
            max_steps: None,
        });
        assert!(res.available);
        assert_eq!(res.turn, Some(7));
        assert_eq!(
            res.steps[0].text.as_deref(),
            Some("from custom antigravity scanner")
        );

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
        chatgpt_engine.index(crate::IndexRequest::default()).unwrap();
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
    fn pluggable_buddy_scanners_dispatch_cleanly_for_workbuddy_workbuddy_ai_and_codebuddy() {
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
        let sources: [&'static str; 3] = ["workbuddy", "workbuddy_ai", "codebuddy"];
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
        assert_eq!(report.sessions, 3);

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
