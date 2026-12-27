//! Unified OpenAI Codex rollout log parser shared by [`crate::sessiongraph::CodexSessionScanner`],
//! on-demand [`WorkRecordResult`] extraction, and [`crate::runtime::CodexRuntimeAdapter`].
//!
//! Supports both plain `.jsonl` and compressed `.jsonl.zst` (including multi-frame zstd via
//! [`flock_sessiongraph::decode::decompress_session_log`]).

use crate::layout::CHATGPT_PEER_ID;
use chrono::DateTime;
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
const ZSTD_MAGIC: [u8; 4] = [0x28, 0xb5, 0x2f, 0xfd];

const INJECTED_BLOCKS: [(&str, &str); 4] = [
    ("<environment_context>", "</environment_context>"),
    ("<user_instructions>", "</user_instructions>"),
    ("<permissions instructions>", "</permissions instructions>"),
    ("<turn_aborted>", "</turn_aborted>"),
];

/// Returns `Some(is_plain_jsonl)` if `file_name` is a Codex rollout log
/// (`rollout-*.jsonl` -> `Some(true)`, `rollout-*.jsonl.zst` -> `Some(false)`).
pub fn is_codex_rollout(file_name: &str) -> Option<bool> {
    if !file_name.starts_with("rollout-") {
        return None;
    }
    if file_name.ends_with(".jsonl.zst") {
        Some(false)
    } else if file_name.ends_with(".jsonl") {
        Some(true)
    } else {
        None
    }
}

/// Derives a fallback session ID from a Codex rollout filename
/// (`rollout-2026-03-27T09-58-12-<uuid>.jsonl.zst` -> `<uuid>`).
pub fn codex_fallback_id(file_path: &Path) -> String {
    let name = file_path
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default();
    let stem = name
        .strip_suffix(".jsonl.zst")
        .or_else(|| name.strip_suffix(".jsonl"))
        .unwrap_or(&name);
    trailing_uuid(stem).unwrap_or(stem).to_owned()
}

fn trailing_uuid(text: &str) -> Option<&str> {
    let tail = text.get(text.len().checked_sub(36)?..)?;
    let mut at = 0usize;
    for (index, width) in [8usize, 4, 4, 4, 12].into_iter().enumerate() {
        if index > 0 {
            if tail.as_bytes().get(at) != Some(&b'-') {
                return None;
            }
            at += 1;
        }
        let end = at + width;
        if !tail[at..end].bytes().all(|byte| byte.is_ascii_hexdigit()) {
            return None;
        }
        at = end;
    }
    Some(tail)
}

/// Reads `<codex_root>/session_index.jsonl` into a `session_id -> thread_name` map.
pub fn read_codex_titles(codex_root: &Path) -> HashMap<String, String> {
    let mut titles = HashMap::new();
    let Ok(text) = fs::read_to_string(codex_root.join("session_index.jsonl")) else {
        return titles;
    };
    for line in text.split('\n') {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let Ok(record) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        if !record.is_object() {
            continue;
        }
        let Some(id) = record.get("id").and_then(Value::as_str) else {
            continue;
        };
        let Some(title) = record.get("thread_name").and_then(Value::as_str) else {
            continue;
        };
        let trimmed = title.trim();
        if !trimmed.is_empty() {
            titles.insert(id.to_owned(), trimmed.to_owned());
        }
    }
    titles
}

/// One conversational turn aggregated during single-pass parsing (for WorkRecord extraction).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CodexParsedTurn {
    pub turn_index: i64,
    pub start_time: i64,
    pub end_time: i64,
    pub steps: Vec<WorkRecordStep>,
    pub assistant_texts: Vec<String>,
    pub flock_send_contents: Vec<String>,
}

impl CodexParsedTurn {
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

/// Raw parsed event emitted during the single-pass Codex rollout parse.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CodexLogEntryKind {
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
pub struct CodexLogEntry {
    pub seq: i64,
    pub time: i64,
    pub turn: i64,
    pub kind: CodexLogEntryKind,
}

/// Complete single-pass parse of a Codex rollout log.
#[derive(Debug, Clone, Default)]
pub struct ParsedCodexLog {
    pub session_id: Option<String>,
    pub cwd: String,
    pub originator: Option<String>,
    pub created_at: i64,
    pub last_at: i64,
    pub turn_count: i64,
    pub first_user_text: Option<String>,
    pub last_assistant_text: Option<String>,
    pub entries: Vec<CodexLogEntry>,
    pub turns: Vec<CodexParsedTurn>,
}

/// Reads and parses a Codex rollout log file (`.jsonl` or `.jsonl.zst`).
pub fn parse_codex_log_file(path: &Path) -> Result<ParsedCodexLog, String> {
    let buffer = fs::read(path).map_err(|e| format!("read {}: {e}", path.display()))?;
    let is_zst = path.to_string_lossy().ends_with(".zst")
        || path.to_string_lossy().ends_with(".zstd")
        || buffer.starts_with(&ZSTD_MAGIC);
    parse_codex_log_bytes(&buffer, !is_zst)
}

/// Parses raw bytes (plain JSONL or zstd-compressed JSONL) into [`ParsedCodexLog`].
pub fn parse_codex_log_bytes(buffer: &[u8], is_plain_jsonl: bool) -> Result<ParsedCodexLog, String> {
    if is_plain_jsonl {
        Ok(parse_codex_jsonl(&String::from_utf8_lossy(buffer)))
    } else {
        let raw = decompress_session_log(buffer)?;
        Ok(parse_codex_jsonl(&String::from_utf8_lossy(&raw)))
    }
}

/// Parses decompressed Codex rollout JSONL text in a single pass.
pub fn parse_codex_jsonl(text: &str) -> ParsedCodexLog {
    let mut meta: Option<Value> = None;
    let mut turn_seq = 0i64;
    let mut last_turn_id: Option<String> = None;
    let mut last_at = 0i64;
    let mut first_at: Option<i64> = None;
    let mut entries: Vec<CodexLogEntry> = Vec::new();
    let mut turns: Vec<CodexParsedTurn> = Vec::new();
    let mut tool_names: HashMap<String, String> = HashMap::new();
    let mut first_user_text: Option<String> = None;
    let mut last_assistant_text: Option<String> = None;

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

        let time = time_field(&record);
        if let Some(t) = time {
            if first_at.is_none_or(|first| t < first) {
                first_at = Some(t);
            }
            if t > last_at {
                last_at = t;
            }
        }
        let event_time = time.unwrap_or(last_at);
        let seq = number_field(&record, "ordinal").unwrap_or((idx + 1) as i64);
        let payload = record.get("payload").filter(|value| value.is_object());

        match string_field(&record, "type").unwrap_or("") {
            "session_meta" => {
                meta = payload.cloned();
            }
            "turn_context" => {
                if let Some(p) = payload
                    && let Some(turn_id) = string_field(p, "turn_id")
                    && last_turn_id.as_deref() != Some(turn_id)
                {
                    turn_seq += 1;
                    last_turn_id = Some(turn_id.to_owned());
                    turns.push(CodexParsedTurn::new(turn_seq, event_time));
                }
            }
            "response_item" => {
                let Some(p) = payload else {
                    continue;
                };
                if turns.is_empty() {
                    turn_seq = 1;
                    turns.push(CodexParsedTurn::new(1, event_time));
                }
                let turn = turns.last_mut().expect("turns non-empty");
                turn.touch_time(event_time);
                let current_turn_idx = turn.turn_index;

                match string_field(p, "type").unwrap_or("") {
                    "message" => {
                        let role = string_field(p, "role").unwrap_or("");
                        if role == "developer" {
                            continue;
                        }
                        let raw_msg = message_text(p.get("content"));
                        if role == "user" {
                            let cleaned = strip_tag_blocks(&raw_msg, &INJECTED_BLOCKS);
                            if !cleaned.trim().is_empty() {
                                if first_user_text.is_none() {
                                    first_user_text = Some(cleaned.clone());
                                }
                                entries.push(CodexLogEntry {
                                    seq,
                                    time: event_time,
                                    turn: current_turn_idx,
                                    kind: CodexLogEntryKind::User { text: cleaned },
                                });
                            }
                        } else if role == "assistant" && !raw_msg.trim().is_empty() {
                            last_assistant_text = Some(raw_msg.clone());
                            turn.assistant_texts.push(raw_msg.clone());
                            turn.steps.push(WorkRecordStep {
                                seq,
                                time: event_time,
                                kind: WorkStepKind::Text,
                                text: Some(raw_msg.clone()),
                                call_id: None,
                                tool_name: None,
                                tool_input: None,
                                tool_output: None,
                                is_error: None,
                            });
                            entries.push(CodexLogEntry {
                                seq,
                                time: event_time,
                                turn: current_turn_idx,
                                kind: CodexLogEntryKind::Assistant { text: raw_msg },
                            });
                        }
                    }
                    "reasoning" => {
                        let thinking = extract_codex_reasoning(p);
                        if !thinking.trim().is_empty() {
                            turn.steps.push(WorkRecordStep {
                                seq,
                                time: event_time,
                                kind: WorkStepKind::Thinking,
                                text: Some(thinking),
                                call_id: None,
                                tool_name: None,
                                tool_input: None,
                                tool_output: None,
                                is_error: None,
                            });
                        }
                    }
                    "function_call" => {
                        let name = string_field(p, "name").unwrap_or("tool").to_owned();
                        let call_id = string_field(p, "call_id").map(str::to_owned);
                        if let Some(ref cid) = call_id {
                            tool_names.insert(cid.clone(), name.clone());
                        }
                        let args_val = p.get("arguments");
                        let input = argument_text(args_val);
                        if name.contains("flock_send")
                            && let Some(content) = extract_flock_send_content(args_val)
                        {
                            turn.flock_send_contents.push(content);
                        }
                        let tool_entry = call_text(&name, (!input.trim().is_empty()).then_some(input.as_str()));
                        entries.push(CodexLogEntry {
                            seq,
                            time: event_time,
                            turn: current_turn_idx,
                            kind: CodexLogEntryKind::Tool { text: tool_entry },
                        });
                        turn.steps.push(WorkRecordStep {
                            seq,
                            time: event_time,
                            kind: WorkStepKind::ToolCall,
                            text: None,
                            call_id,
                            tool_name: Some(name),
                            tool_input: (!input.trim().is_empty()).then_some(input),
                            tool_output: None,
                            is_error: None,
                        });
                    }
                    "function_call_output" | "custom_tool_call_output" => {
                        let call_id = string_field(p, "call_id").map(str::to_owned);
                        let tool_name = string_field(p, "name")
                            .map(str::to_owned)
                            .or_else(|| {
                                call_id
                                    .as_ref()
                                    .and_then(|cid| tool_names.get(cid).cloned())
                            });
                        let output = argument_text(p.get("output"));
                        let is_err = p.get("is_error").and_then(Value::as_bool);
                        if !output.trim().is_empty() {
                            entries.push(CodexLogEntry {
                                seq,
                                time: event_time,
                                turn: current_turn_idx,
                                kind: CodexLogEntryKind::ToolResult {
                                    tool_name: tool_name.clone(),
                                    output: output.clone(),
                                    is_error: is_err,
                                },
                            });
                            turn.steps.push(WorkRecordStep {
                                seq,
                                time: event_time,
                                kind: WorkStepKind::ToolResult,
                                text: None,
                                call_id,
                                tool_name,
                                tool_input: None,
                                tool_output: Some(output),
                                is_error: is_err,
                            });
                        }
                    }
                    "custom_tool_call" => {
                        let name = string_field(p, "name").unwrap_or("tool").to_owned();
                        let call_id = string_field(p, "call_id").map(str::to_owned);
                        if let Some(ref cid) = call_id {
                            tool_names.insert(cid.clone(), name.clone());
                        }
                        let input = argument_text(p.get("input"));
                        let tool_entry = call_text(&name, (!input.trim().is_empty()).then_some(input.as_str()));
                        entries.push(CodexLogEntry {
                            seq,
                            time: event_time,
                            turn: current_turn_idx,
                            kind: CodexLogEntryKind::Tool { text: tool_entry },
                        });
                        turn.steps.push(WorkRecordStep {
                            seq,
                            time: event_time,
                            kind: WorkStepKind::ToolCall,
                            text: None,
                            call_id,
                            tool_name: Some(name),
                            tool_input: (!input.trim().is_empty()).then_some(input),
                            tool_output: None,
                            is_error: None,
                        });
                    }
                    "web_search_call" => {
                        let action = p.get("action").filter(|v| v.is_object());
                        let query = action
                            .and_then(|a| string_field(a, "query"))
                            .map(str::to_owned)
                            .unwrap_or_else(|| {
                                string_list(action.and_then(|a| a.get("queries"))).join(" ")
                            });
                        let trimmed_q = query.trim();
                        if !trimmed_q.is_empty() {
                            entries.push(CodexLogEntry {
                                seq,
                                time: event_time,
                                turn: current_turn_idx,
                                kind: CodexLogEntryKind::Tool {
                                    text: format!("web_search {trimmed_q}"),
                                },
                            });
                        }
                        turn.steps.push(WorkRecordStep {
                            seq,
                            time: event_time,
                            kind: WorkStepKind::ToolCall,
                            text: None,
                            call_id: None,
                            tool_name: Some("web_search".to_owned()),
                            tool_input: (!trimmed_q.is_empty()).then(|| trimmed_q.to_owned()),
                            tool_output: None,
                            is_error: None,
                        });
                    }
                    _ => {}
                }
            }
            _ => {}
        }
    }

    let created_at = match &meta {
        None => first_at.unwrap_or(0),
        Some(m) => time_field(m).or(first_at).unwrap_or(0),
    };
    let final_last_at = last_at.max(created_at);

    ParsedCodexLog {
        session_id: meta
            .as_ref()
            .and_then(|m| string_field(m, "session_id"))
            .map(str::to_owned),
        cwd: meta
            .as_ref()
            .and_then(|m| string_field(m, "cwd"))
            .unwrap_or_default()
            .to_owned(),
        originator: meta
            .as_ref()
            .and_then(|m| string_field(m, "originator"))
            .map(str::to_owned),
        created_at,
        last_at: final_last_at,
        turn_count: turn_seq,
        first_user_text,
        last_assistant_text,
        entries,
        turns,
    }
}

/// Converts [`ParsedCodexLog`] into a normalized SessionGraph [`ParsedSession`].
pub fn to_parsed_session(
    parsed: &ParsedCodexLog,
    fallback_id: &str,
    workspace_fallback: &str,
    mtime_ms: i64,
    titles: &HashMap<String, String>,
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

    let title = titles
        .get(&id)
        .map(|t| t.trim())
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
            CodexLogEntryKind::User { text } => {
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
            CodexLogEntryKind::Assistant { text } => {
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
            CodexLogEntryKind::Tool { text } => {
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
            CodexLogEntryKind::ToolResult {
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
        origin: parsed
            .originator
            .clone()
            .or_else(|| Some(CHATGPT_PEER_ID.to_owned())),
        agent_preset: None,
        turns: parsed.turn_count,
        entries,
    }
}

/// Extracts a per-turn [`WorkRecordResult`] directly from a Codex rollout log file.
pub fn extract_work_record_from_codex_log(
    source_path: &Path,
    req: &WorkRecordRequest,
) -> flock_sessiongraph::Result<Option<WorkRecordResult>> {
    let parsed = match parse_codex_log_file(source_path) {
        Ok(p) => p,
        Err(reason) => {
            return Ok(Some(WorkRecordResult {
                available: false,
                source: Some(CHATGPT_PEER_ID.to_owned()),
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
            source: Some(CHATGPT_PEER_ID.to_owned()),
            session_id: Some(req.session_id.clone()),
            turn: None,
            steps: Vec::new(),
            note: Some("No model work steps recorded in Codex log".to_owned()),
        }));
    }

    let target_ms = req.target_time_ms.map(normalize_epoch_ms);
    let max_steps = req.max_steps.unwrap_or(DEFAULT_MAX_WORK_STEPS).max(1);
    let selected = select_matching_turn(&parsed.turns, target_ms, req.message_content.as_deref());

    let Some(turn) = selected else {
        return Ok(Some(WorkRecordResult {
            available: false,
            source: Some(CHATGPT_PEER_ID.to_owned()),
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
        source: Some(CHATGPT_PEER_ID.to_owned()),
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
    turns: &'a [CodexParsedTurn],
    target_ms: Option<i64>,
    message_content: Option<&str>,
) -> Option<&'a CodexParsedTurn> {
    let content_needle = message_content
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(normalize_match_text);

    let mut best: Option<(&CodexParsedTurn, i64, i64)> = None;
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

fn extract_codex_reasoning(payload: &Value) -> String {
    let mut parts = Vec::new();
    if let Some(summary) = payload.get("summary").and_then(Value::as_array) {
        for item in summary {
            if let Some(t) = string_field(item, "text")
                && !t.trim().is_empty()
            {
                parts.push(t.trim().to_owned());
            }
        }
    }
    if parts.is_empty()
        && let Some(content) = payload.get("content").and_then(Value::as_array)
    {
        for item in content {
            if let Some(t) = string_field(item, "text")
                && !t.trim().is_empty()
            {
                parts.push(t.trim().to_owned());
            }
        }
    }
    if parts.is_empty()
        && let Some(t) = string_field(payload, "text")
        && !t.trim().is_empty()
    {
        parts.push(t.trim().to_owned());
    }
    parts.join("\n")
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

fn message_text(content: Option<&Value>) -> String {
    let Some(blocks) = content.and_then(Value::as_array) else {
        return String::new();
    };
    let parts: Vec<&str> = blocks
        .iter()
        .filter_map(|block| {
            let kind = string_field(block, "type")?;
            if kind != "input_text" && kind != "output_text" {
                return None;
            }
            let text = string_field(block, "text")?;
            (!text.is_empty()).then_some(text)
        })
        .collect();
    parts.join("\n")
}

fn argument_text(value: Option<&Value>) -> String {
    match value {
        None | Some(Value::Null) => String::new(),
        Some(Value::String(s)) => s.clone(),
        Some(other) => serde_json::to_string(other).unwrap_or_default(),
    }
}

fn call_text(name: &str, argument: Option<&str>) -> String {
    match argument {
        Some(arg) if !arg.is_empty() => format!("{name} {arg}"),
        _ => name.to_owned(),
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

fn number_field(value: &Value, key: &str) -> Option<i64> {
    value.get(key).and_then(Value::as_i64)
}

fn string_list(value: Option<&Value>) -> Vec<&str> {
    match value.and_then(Value::as_array) {
        Some(items) => items.iter().filter_map(Value::as_str).collect(),
        None => Vec::new(),
    }
}

fn time_field(record: &Value) -> Option<i64> {
    let ts = string_field(record, "timestamp")?;
    DateTime::parse_from_rfc3339(ts)
        .ok()
        .map(|dt| dt.timestamp_millis())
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
    // Prefer explicit `title: ...` from `[Flock Goal Task]` dispatches so Codex sessions
    // display the human task title instead of the `[Flock room=...]` transport envelope.
    if text.contains("[Flock Goal Task]")
        && let Some(task_title) = text
            .lines()
            .map(str::trim)
            .find_map(|l| l.strip_prefix("title:").map(str::trim))
            .filter(|s| !s.is_empty())
    {
        let label = format!("[Goal] {task_title}");
        let (clipped, was_clipped) = clip_utf16(&label, 80);
        return Some(if was_clipped {
            format!("{clipped}…")
        } else {
            clipped
        });
    }
    let first_line = text
        .lines()
        .map(str::trim)
        .find(|line| {
            !line.is_empty()
                && !line.starts_with('<')
                && !line.starts_with("[Flock room")
                && !line.starts_with("From flock-goal")
        })
        .or_else(|| {
            text.lines()
                .map(str::trim)
                .find(|line| !line.is_empty() && !line.starts_with('<'))
        })?;
    let (clipped, was_clipped) = clip_utf16(first_line, 80);
    if was_clipped {
        Some(format!("{clipped}…"))
    } else {
        Some(clipped)
    }
}
