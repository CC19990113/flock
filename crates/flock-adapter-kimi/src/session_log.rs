//! Read-only Kimi Code session log parser shared by [`crate::sessiongraph::KimiSessionScanner`],
//! on-demand [`WorkRecordResult`] extraction, and [`crate::runtime::KimiRuntimeAdapter`].
//!
//! Strictly read-only support for:
//! - Primary `MoonshotAI/kimi-code` (`~/.kimi-code/`):
//!   - `session_index.jsonl`: `{"sessionId", "sessionDir", "workDir"}`
//!   - `sessions/<workDirKey>/<sid>/state.json`: `id`, `title`, `cwd`, `createdAt`, `updatedAt`, `lastPrompt`
//!   - `sessions/<workDirKey>/<sid>/agents/main/wire.jsonl`:
//!     `metadata`, `turn.prompt`, `context.append_message`, `context.append_loop_event`
//!     (`content.part` text/thinking, tool calls/results), and `usage.record`
//! - Archived legacy `MoonshotAI/kimi-cli` read-only fallback (`~/.kimi/`):
//!   - `sessions/<hash>/<sid>/{wire.jsonl, context.jsonl}`

use crate::layout::KIMI_SESSIONGRAPH_SOURCE_ID;
use chrono::DateTime;
use flock_sessiongraph::parse::format_tool_result_text;
use flock_sessiongraph::{
    ParseLimits, ParsedEntry, ParsedSession, WorkRecordRequest, WorkRecordResult, WorkRecordStep,
    WorkStepKind,
};
use serde_json::Value;
use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};

const MAX_WORK_STEP_CHARS: usize = 8_000;
const DEFAULT_MAX_WORK_STEPS: usize = 100;
const TIME_MATCH_WINDOW_MS: i64 = 10 * 60 * 1_000;

/// Entry parsed from `<kimi_home>/session_index.jsonl`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct KimiIndexEntry {
    pub session_id: String,
    pub session_dir: PathBuf,
    pub work_dir: String,
}

/// Metadata parsed from `<session_dir>/state.json`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct KimiSessionState {
    pub id: Option<String>,
    pub title: Option<String>,
    pub cwd: Option<String>,
    pub created_at: i64,
    pub updated_at: i64,
    pub last_prompt: Option<String>,
    pub archived: bool,
}

/// One conversational turn aggregated during single-pass parsing (for WorkRecord extraction).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct KimiParsedTurn {
    pub turn_index: i64,
    pub start_time: i64,
    pub end_time: i64,
    pub steps: Vec<WorkRecordStep>,
    pub assistant_texts: Vec<String>,
    pub flock_send_contents: Vec<String>,
}

impl KimiParsedTurn {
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

/// Raw parsed event emitted during single-pass Kimi JSONL parsing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum KimiLogEntryKind {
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
pub struct KimiLogEntry {
    pub seq: i64,
    pub time: i64,
    pub turn: i64,
    pub kind: KimiLogEntryKind,
}

/// Complete single-pass parse of a Kimi `wire.jsonl` / `context.jsonl` log.
#[derive(Debug, Clone, Default)]
pub struct ParsedKimiLog {
    pub session_id: Option<String>,
    pub cwd: String,
    pub title: Option<String>,
    pub created_at: i64,
    pub last_at: i64,
    pub turn_count: i64,
    pub first_user_text: Option<String>,
    pub last_assistant_text: Option<String>,
    pub entries: Vec<KimiLogEntry>,
    pub turns: Vec<KimiParsedTurn>,
}

/// Reads `<kimi_home>/session_index.jsonl` strictly read-only, returning valid entries.
/// Duplicate `session_id` rows keep the latest entry (append-only index semantics).
pub fn read_kimi_session_index(kimi_home: &Path) -> HashMap<String, KimiIndexEntry> {
    let index_path = kimi_home.join("session_index.jsonl");
    let Ok(text) = fs::read_to_string(&index_path) else {
        return HashMap::new();
    };
    let mut map = HashMap::new();
    for raw_line in text.lines() {
        let line = raw_line.trim();
        if line.is_empty() {
            continue;
        }
        let Ok(val) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        let Some(sid) = string_field(&val, "sessionId")
            .or_else(|| string_field(&val, "session_id"))
            .or_else(|| string_field(&val, "id"))
            .map(str::trim)
            .filter(|s| !s.is_empty())
        else {
            continue;
        };
        let raw_dir = string_field(&val, "sessionDir")
            .or_else(|| string_field(&val, "session_dir"))
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let session_dir = match raw_dir {
            Some(d) => {
                let p = PathBuf::from(d);
                if p.is_absolute() {
                    p
                } else {
                    kimi_home.join(p)
                }
            }
            None => PathBuf::new(),
        };
        let work_dir = string_field(&val, "workDir")
            .or_else(|| string_field(&val, "work_dir"))
            .or_else(|| string_field(&val, "cwd"))
            .map(str::trim)
            .unwrap_or("")
            .to_string();
        map.insert(
            sid.to_string(),
            KimiIndexEntry {
                session_id: sid.to_string(),
                session_dir,
                work_dir,
            },
        );
    }
    map
}

/// Reads `<session_dir>/state.json` strictly read-only, returning `None` if absent or unreadable.
pub fn read_kimi_session_state(session_dir: &Path) -> Option<KimiSessionState> {
    let state_path = session_dir.join("state.json");
    let bytes = fs::read(&state_path).ok()?;
    let val: Value = serde_json::from_slice(&bytes).ok()?;
    if !val.is_object() {
        return None;
    }

    let id = string_field(&val, "id")
        .or_else(|| string_field(&val, "sessionId"))
        .or_else(|| string_field(&val, "session_id"))
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let title = string_field(&val, "title")
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let cwd = string_field(&val, "cwd")
        .or_else(|| string_field(&val, "workDir"))
        .or_else(|| string_field(&val, "work_dir"))
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let created_at = val
        .get("createdAt")
        .or_else(|| val.get("created_at"))
        .and_then(parse_timestamp_ms)
        .unwrap_or(0);
    let updated_at = val
        .get("updatedAt")
        .or_else(|| val.get("updated_at"))
        .and_then(parse_timestamp_ms)
        .unwrap_or(0);
    let last_prompt = string_field(&val, "lastPrompt")
        .or_else(|| string_field(&val, "last_prompt"))
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let archived = val
        .get("archived")
        .and_then(Value::as_bool)
        .unwrap_or(false);

    Some(KimiSessionState {
        id,
        title,
        cwd,
        created_at,
        updated_at,
        last_prompt,
        archived,
    })
}

/// Derives the enclosing session directory from a Kimi log path:
/// - `<session_dir>/agents/main/wire.jsonl` -> `<session_dir>`
/// - `<session_dir>/wire.jsonl` or `<session_dir>/context.jsonl` -> `<session_dir>`
pub fn session_dir_from_log_path(log_path: &Path) -> Option<PathBuf> {
    let parent = log_path.parent()?;
    if parent.file_name().and_then(|n| n.to_str()) == Some("main")
        && let Some(agents_dir) = parent.parent()
        && agents_dir.file_name().and_then(|n| n.to_str()) == Some("agents")
        && let Some(session_dir) = agents_dir.parent()
    {
        return Some(session_dir.to_path_buf());
    }
    Some(parent.to_path_buf())
}

/// Derives a fallback session ID from a Kimi session directory or log file path.
pub fn kimi_fallback_id(log_path: &Path) -> String {
    if let Some(sdir) = session_dir_from_log_path(log_path)
        && let Some(name) = sdir.file_name().and_then(|n| n.to_str())
        && !name.trim().is_empty()
        && name != "sessions"
    {
        return name.trim().to_string();
    }
    log_path
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default()
}

/// Reads and parses a Kimi `wire.jsonl` or legacy `context.jsonl` file.
pub fn parse_kimi_log_file(path: &Path) -> Result<ParsedKimiLog, String> {
    let text = fs::read_to_string(path).map_err(|e| format!("read {}: {e}", path.display()))?;
    Ok(parse_kimi_jsonl(&text))
}

/// Parses Kimi `wire.jsonl` (modern `kimi-code` & legacy `kimi-cli`) or `context.jsonl` text
/// in a single pass.
pub fn parse_kimi_jsonl(text: &str) -> ParsedKimiLog {
    let mut session_id: Option<String> = None;
    let mut cwd: Option<String> = None;
    let mut title: Option<String> = None;
    let mut first_at: Option<i64> = None;
    let mut last_at = 0i64;
    let mut turn_seq = 0i64;
    let mut first_user_text: Option<String> = None;
    let mut last_assistant_text: Option<String> = None;
    let mut entries: Vec<KimiLogEntry> = Vec::new();
    let mut turns: Vec<KimiParsedTurn> = Vec::new();
    let mut tool_names: HashMap<String, String> = HashMap::new();
    let mut seen_tool_calls: HashSet<String> = HashSet::new();

    // Streaming loop-event accumulators for the active turn, flushed when a message/turn closes.
    let mut loop_text_buf = String::new();
    let mut loop_text_seq = 0i64;
    let mut loop_text_time = 0i64;
    let mut loop_think_buf = String::new();
    let mut loop_think_seq = 0i64;
    let mut loop_think_time = 0i64;
    let mut last_turn_prompt_text: Option<String> = None;

    let flush_loop_buffers = |turns: &mut Vec<KimiParsedTurn>,
                              entries: &mut Vec<KimiLogEntry>,
                              last_assistant_text: &mut Option<String>,
                              turn_seq: i64,
                              loop_text_buf: &mut String,
                              loop_text_seq: &mut i64,
                              loop_text_time: &mut i64,
                              loop_think_buf: &mut String,
                              loop_think_seq: &mut i64,
                              loop_think_time: &mut i64| {
        if !loop_think_buf.trim().is_empty() {
            let think = std::mem::take(loop_think_buf);
            let t = ensure_active_turn(turns, turn_seq, *loop_think_time);
            t.touch_time(*loop_think_time);
            t.steps.push(WorkRecordStep {
                seq: *loop_think_seq,
                time: *loop_think_time,
                kind: WorkStepKind::Thinking,
                text: Some(think),
                call_id: None,
                tool_name: None,
                tool_input: None,
                tool_output: None,
                is_error: None,
            });
            *loop_think_seq = 0;
            *loop_think_time = 0;
        } else {
            loop_think_buf.clear();
        }
        if !loop_text_buf.trim().is_empty() {
            let text_out = std::mem::take(loop_text_buf);
            let t = ensure_active_turn(turns, turn_seq, *loop_text_time);
            t.touch_time(*loop_text_time);
            *last_assistant_text = Some(text_out.clone());
            t.assistant_texts.push(text_out.clone());
            t.steps.push(WorkRecordStep {
                seq: *loop_text_seq,
                time: *loop_text_time,
                kind: WorkStepKind::Text,
                text: Some(text_out.clone()),
                call_id: None,
                tool_name: None,
                tool_input: None,
                tool_output: None,
                is_error: None,
            });
            entries.push(KimiLogEntry {
                seq: *loop_text_seq,
                time: *loop_text_time,
                turn: t.turn_index,
                kind: KimiLogEntryKind::Assistant { text: text_out },
            });
            *loop_text_seq = 0;
            *loop_text_time = 0;
        } else {
            loop_text_buf.clear();
        }
    };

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
                .map(str::trim)
                .filter(|s| !s.is_empty())
        {
            session_id = Some(sid.to_owned());
        }
        if cwd.is_none()
            && let Some(dir) = string_field(&record, "cwd")
                .or_else(|| string_field(&record, "workDir"))
                .or_else(|| string_field(&record, "work_dir"))
                .map(str::trim)
                .filter(|s| !s.is_empty())
        {
            cwd = Some(dir.to_owned());
        }
        if title.is_none()
            && let Some(t) = string_field(&record, "title")
                .map(str::trim)
                .filter(|s| !s.is_empty())
        {
            title = Some(t.to_owned());
        }

        let time = record_time_ms(&record);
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
            "metadata" => {
                // Metadata line sets created_at/session_id/cwd (already extracted above).
            }
            "usage.record" => {
                // Token usage telemetry: timestamps already tracked; no transcript noise.
            }
            "turn.prompt" => {
                flush_loop_buffers(
                    &mut turns,
                    &mut entries,
                    &mut last_assistant_text,
                    turn_seq,
                    &mut loop_text_buf,
                    &mut loop_text_seq,
                    &mut loop_text_time,
                    &mut loop_think_buf,
                    &mut loop_think_seq,
                    &mut loop_think_time,
                );
                let user_text = record
                    .get("input")
                    .or_else(|| record.get("prompt"))
                    .or_else(|| record.get("content"))
                    .map(extract_content_text)
                    .unwrap_or_default();
                let trimmed = user_text.trim();
                if !trimmed.is_empty() {
                    turn_seq += 1;
                    turns.push(KimiParsedTurn::new(turn_seq, event_time));
                    if first_user_text.is_none() {
                        first_user_text = Some(trimmed.to_owned());
                    }
                    last_turn_prompt_text = Some(trimmed.to_owned());
                    entries.push(KimiLogEntry {
                        seq,
                        time: event_time,
                        turn: turn_seq,
                        kind: KimiLogEntryKind::User {
                            text: trimmed.to_owned(),
                        },
                    });
                }
            }
            "context.append_loop_event" => {
                if let Some(event) = record.get("event").filter(|v| v.is_object()) {
                    let ev_type = string_field(event, "type").unwrap_or("");
                    match ev_type {
                        "content.part" | "ContentPart" => {
                            let part = event.get("part").unwrap_or(event);
                            let ptype = string_field(part, "type").unwrap_or("text");
                            match ptype {
                                "think" | "thinking" | "reasoning" => {
                                    if let Some(t) = string_field(part, "think")
                                        .or_else(|| string_field(part, "thinking"))
                                        .or_else(|| string_field(part, "text"))
                                        .or_else(|| string_field(part, "reasoning"))
                                        && !t.is_empty()
                                    {
                                        if loop_think_seq == 0 {
                                            loop_think_seq = seq;
                                            loop_think_time = event_time;
                                        }
                                        loop_think_buf.push_str(t);
                                    }
                                }
                                _ => {
                                    if let Some(t) = string_field(part, "text")
                                        && !t.is_empty()
                                    {
                                        if loop_text_seq == 0 {
                                            loop_text_seq = seq;
                                            loop_text_time = event_time;
                                        }
                                        loop_text_buf.push_str(t);
                                    }
                                }
                            }
                        }
                        "tool.call" | "tool_call" | "ToolCall" => {
                            flush_loop_buffers(
                                &mut turns,
                                &mut entries,
                                &mut last_assistant_text,
                                turn_seq,
                                &mut loop_text_buf,
                                &mut loop_text_seq,
                                &mut loop_text_time,
                                &mut loop_think_buf,
                                &mut loop_think_seq,
                                &mut loop_think_time,
                            );
                            let tc = event.get("tool_call").or_else(|| event.get("call")).unwrap_or(event);
                            let t = ensure_active_turn(&mut turns, turn_seq, event_time);
                            turn_seq = t.turn_index;
                            record_tool_call(
                                tc,
                                seq,
                                event_time,
                                t,
                                &mut entries,
                                &mut tool_names,
                                &mut seen_tool_calls,
                            );
                        }
                        "tool.result" | "tool_result" | "ToolResult" => {
                            flush_loop_buffers(
                                &mut turns,
                                &mut entries,
                                &mut last_assistant_text,
                                turn_seq,
                                &mut loop_text_buf,
                                &mut loop_text_seq,
                                &mut loop_text_time,
                                &mut loop_think_buf,
                                &mut loop_think_seq,
                                &mut loop_think_time,
                            );
                            let tr = event.get("result").filter(|v| v.is_object()).unwrap_or(event);
                            let t = ensure_active_turn(&mut turns, turn_seq, event_time);
                            turn_seq = t.turn_index;
                            record_tool_result(
                                tr,
                                seq,
                                event_time,
                                t,
                                &mut entries,
                                &tool_names,
                            );
                        }
                        _ => {}
                    }
                }
            }
            "context.append_message" => {
                flush_loop_buffers(
                    &mut turns,
                    &mut entries,
                    &mut last_assistant_text,
                    turn_seq,
                    &mut loop_text_buf,
                    &mut loop_text_seq,
                    &mut loop_text_time,
                    &mut loop_think_buf,
                    &mut loop_think_seq,
                    &mut loop_think_time,
                );
                let msg = record
                    .get("message")
                    .filter(|v| v.is_object())
                    .unwrap_or(&record);
                process_chat_message(
                    msg,
                    seq,
                    event_time,
                    &mut turn_seq,
                    &mut first_user_text,
                    &mut last_assistant_text,
                    &mut last_turn_prompt_text,
                    &mut entries,
                    &mut turns,
                    &mut tool_names,
                    &mut seen_tool_calls,
                );
            }
            // Legacy kimi-cli wire.jsonl envelope: `{"timestamp":..., "message":{"type":"TurnBegin"|"ContentPart"|"ToolCall"|"ToolResult","payload":{...}}}`
            "" if record
                .get("message")
                .and_then(|m| m.get("type"))
                .and_then(Value::as_str)
                .is_some() =>
            {
                let msg = &record["message"];
                let mtype = string_field(msg, "type").unwrap_or("");
                let payload = msg.get("payload").unwrap_or(msg);
                handle_legacy_wire_event(
                    mtype,
                    payload,
                    seq,
                    event_time,
                    &mut turn_seq,
                    &mut first_user_text,
                    &mut last_assistant_text,
                    &mut last_turn_prompt_text,
                    &mut entries,
                    &mut turns,
                    &mut tool_names,
                    &mut seen_tool_calls,
                    &mut loop_text_buf,
                    &mut loop_text_seq,
                    &mut loop_text_time,
                    &mut loop_think_buf,
                    &mut loop_think_seq,
                    &mut loop_think_time,
                    &flush_loop_buffers,
                );
            }
            "TurnBegin" | "ContentPart" | "ToolCall" | "ToolResult" => {
                let payload = record.get("payload").unwrap_or(&record);
                handle_legacy_wire_event(
                    rec_type,
                    payload,
                    seq,
                    event_time,
                    &mut turn_seq,
                    &mut first_user_text,
                    &mut last_assistant_text,
                    &mut last_turn_prompt_text,
                    &mut entries,
                    &mut turns,
                    &mut tool_names,
                    &mut seen_tool_calls,
                    &mut loop_text_buf,
                    &mut loop_text_seq,
                    &mut loop_text_time,
                    &mut loop_think_buf,
                    &mut loop_think_seq,
                    &mut loop_think_time,
                    &flush_loop_buffers,
                );
            }
            _ => {
                // Legacy `context.jsonl` / flat role-based JSONL (`{"role":"user"|"assistant"|"tool", ...}`)
                if record.get("role").and_then(Value::as_str).is_some() {
                    flush_loop_buffers(
                        &mut turns,
                        &mut entries,
                        &mut last_assistant_text,
                        turn_seq,
                        &mut loop_text_buf,
                        &mut loop_text_seq,
                        &mut loop_text_time,
                        &mut loop_think_buf,
                        &mut loop_think_seq,
                        &mut loop_think_time,
                    );
                    process_chat_message(
                        &record,
                        seq,
                        event_time,
                        &mut turn_seq,
                        &mut first_user_text,
                        &mut last_assistant_text,
                        &mut last_turn_prompt_text,
                        &mut entries,
                        &mut turns,
                        &mut tool_names,
                        &mut seen_tool_calls,
                    );
                }
            }
        }
    }

    flush_loop_buffers(
        &mut turns,
        &mut entries,
        &mut last_assistant_text,
        turn_seq,
        &mut loop_text_buf,
        &mut loop_text_seq,
        &mut loop_text_time,
        &mut loop_think_buf,
        &mut loop_think_seq,
        &mut loop_think_time,
    );

    let created_at = first_at.unwrap_or(0);
    let last_at = last_at.max(created_at);

    ParsedKimiLog {
        session_id,
        cwd: cwd.unwrap_or_default(),
        title,
        created_at,
        last_at,
        turn_count: turn_seq,
        first_user_text,
        last_assistant_text,
        entries,
        turns,
    }
}

#[allow(clippy::too_many_arguments)]
fn handle_legacy_wire_event<F>(
    mtype: &str,
    payload: &Value,
    seq: i64,
    event_time: i64,
    turn_seq: &mut i64,
    first_user_text: &mut Option<String>,
    last_assistant_text: &mut Option<String>,
    last_turn_prompt_text: &mut Option<String>,
    entries: &mut Vec<KimiLogEntry>,
    turns: &mut Vec<KimiParsedTurn>,
    tool_names: &mut HashMap<String, String>,
    seen_tool_calls: &mut HashSet<String>,
    loop_text_buf: &mut String,
    loop_text_seq: &mut i64,
    loop_text_time: &mut i64,
    loop_think_buf: &mut String,
    loop_think_seq: &mut i64,
    loop_think_time: &mut i64,
    flush_loop_buffers: &F,
) where
    F: Fn(
        &mut Vec<KimiParsedTurn>,
        &mut Vec<KimiLogEntry>,
        &mut Option<String>,
        i64,
        &mut String,
        &mut i64,
        &mut i64,
        &mut String,
        &mut i64,
        &mut i64,
    ),
{
    match mtype {
        "TurnBegin" => {
            flush_loop_buffers(
                turns,
                entries,
                last_assistant_text,
                *turn_seq,
                loop_text_buf,
                loop_text_seq,
                loop_text_time,
                loop_think_buf,
                loop_think_seq,
                loop_think_time,
            );
            let user_text = payload
                .get("user_input")
                .or_else(|| payload.get("input"))
                .or_else(|| payload.get("prompt"))
                .map(extract_content_text)
                .unwrap_or_default();
            let trimmed = user_text.trim();
            if !trimmed.is_empty() {
                *turn_seq += 1;
                turns.push(KimiParsedTurn::new(*turn_seq, event_time));
                if first_user_text.is_none() {
                    *first_user_text = Some(trimmed.to_owned());
                }
                *last_turn_prompt_text = Some(trimmed.to_owned());
                entries.push(KimiLogEntry {
                    seq,
                    time: event_time,
                    turn: *turn_seq,
                    kind: KimiLogEntryKind::User {
                        text: trimmed.to_owned(),
                    },
                });
            }
        }
        "ContentPart" => {
            let ptype = string_field(payload, "type").unwrap_or("text");
            if matches!(ptype, "think" | "thinking" | "reasoning") {
                if let Some(t) = string_field(payload, "think")
                    .or_else(|| string_field(payload, "thinking"))
                    .or_else(|| string_field(payload, "text"))
                    && !t.is_empty()
                {
                    if *loop_think_seq == 0 {
                        *loop_think_seq = seq;
                        *loop_think_time = event_time;
                    }
                    loop_think_buf.push_str(t);
                }
            } else if let Some(t) = string_field(payload, "text")
                && !t.is_empty()
            {
                if *loop_text_seq == 0 {
                    *loop_text_seq = seq;
                    *loop_text_time = event_time;
                }
                loop_text_buf.push_str(t);
            }
        }
        "ToolCall" => {
            flush_loop_buffers(
                turns,
                entries,
                last_assistant_text,
                *turn_seq,
                loop_text_buf,
                loop_text_seq,
                loop_text_time,
                loop_think_buf,
                loop_think_seq,
                loop_think_time,
            );
            let t = ensure_active_turn(turns, *turn_seq, event_time);
            *turn_seq = t.turn_index;
            record_tool_call(payload, seq, event_time, t, entries, tool_names, seen_tool_calls);
        }
        "ToolResult" => {
            flush_loop_buffers(
                turns,
                entries,
                last_assistant_text,
                *turn_seq,
                loop_text_buf,
                loop_text_seq,
                loop_text_time,
                loop_think_buf,
                loop_think_seq,
                loop_think_time,
            );
            let t = ensure_active_turn(turns, *turn_seq, event_time);
            *turn_seq = t.turn_index;
            record_tool_result(payload, seq, event_time, t, entries, tool_names);
        }
        _ => {}
    }
}

#[allow(clippy::too_many_arguments)]
fn process_chat_message(
    msg: &Value,
    seq: i64,
    event_time: i64,
    turn_seq: &mut i64,
    first_user_text: &mut Option<String>,
    last_assistant_text: &mut Option<String>,
    last_turn_prompt_text: &mut Option<String>,
    entries: &mut Vec<KimiLogEntry>,
    turns: &mut Vec<KimiParsedTurn>,
    tool_names: &mut HashMap<String, String>,
    seen_tool_calls: &mut HashSet<String>,
) {
    let role = string_field(msg, "role").unwrap_or("");
    match role {
        "user" => {
            let text = msg
                .get("content")
                .map(extract_content_text)
                .unwrap_or_default();
            let trimmed = text.trim();
            if trimmed.is_empty()
                || (trimmed.starts_with("<system-reminder>")
                    && trimmed.ends_with("</system-reminder>"))
            {
                return;
            }
            // Deduplicate if `turn.prompt` immediately preceded `context.append_message` with the same text.
            if last_turn_prompt_text.as_deref() == Some(trimmed) {
                *last_turn_prompt_text = None;
                return;
            }
            *last_turn_prompt_text = None;
            *turn_seq += 1;
            turns.push(KimiParsedTurn::new(*turn_seq, event_time));
            if first_user_text.is_none() {
                *first_user_text = Some(trimmed.to_owned());
            }
            entries.push(KimiLogEntry {
                seq,
                time: event_time,
                turn: *turn_seq,
                kind: KimiLogEntryKind::User {
                    text: trimmed.to_owned(),
                },
            });
        }
        "assistant" => {
            *last_turn_prompt_text = None;
            let turn = ensure_active_turn(turns, *turn_seq, event_time);
            *turn_seq = turn.turn_index;
            turn.touch_time(event_time);

            // Optional reasoning/thinking fields
            for key in ["reasoning_content", "thinking", "reasoning"] {
                if let Some(think) = string_field(msg, key)
                    && !think.trim().is_empty()
                {
                    let dup = turn
                        .steps
                        .iter()
                        .any(|s| s.kind == WorkStepKind::Thinking && s.text.as_deref() == Some(think));
                    if !dup {
                        turn.steps.push(WorkRecordStep {
                            seq,
                            time: event_time,
                            kind: WorkStepKind::Thinking,
                            text: Some(think.to_owned()),
                            call_id: None,
                            tool_name: None,
                            tool_input: None,
                            tool_output: None,
                            is_error: None,
                        });
                    }
                }
            }

            if let Some(content) = msg.get("content") {
                match content {
                    Value::String(s) => {
                        let trimmed = s.trim();
                        if !trimmed.is_empty() {
                            let already_recorded = turn
                                .assistant_texts
                                .iter()
                                .any(|existing| existing.trim() == trimmed);
                            if !already_recorded {
                                *last_assistant_text = Some(trimmed.to_owned());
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
                                entries.push(KimiLogEntry {
                                    seq,
                                    time: event_time,
                                    turn: turn.turn_index,
                                    kind: KimiLogEntryKind::Assistant {
                                        text: trimmed.to_owned(),
                                    },
                                });
                            }
                        }
                    }
                    Value::Array(parts) => {
                        for part in parts {
                            let ptype = string_field(part, "type").unwrap_or("text");
                            match ptype {
                                "think" | "thinking" | "reasoning" => {
                                    if let Some(t) = string_field(part, "think")
                                        .or_else(|| string_field(part, "thinking"))
                                        .or_else(|| string_field(part, "text"))
                                        .or_else(|| string_field(part, "reasoning"))
                                        && !t.trim().is_empty()
                                    {
                                        let dup = turn.steps.iter().any(|s| {
                                            s.kind == WorkStepKind::Thinking
                                                && s.text.as_deref().map(str::trim)
                                                    == Some(t.trim())
                                        });
                                        if !dup {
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
                                "tool_use" | "tool_call" | "function_call" => {
                                    record_tool_call(
                                        part,
                                        seq,
                                        event_time,
                                        turn,
                                        entries,
                                        tool_names,
                                        seen_tool_calls,
                                    );
                                }
                                _ => {
                                    if let Some(t) = string_field(part, "text")
                                        .or_else(|| part.as_str())
                                        && !t.trim().is_empty()
                                    {
                                        let trimmed = t.trim();
                                        let already_recorded = turn
                                            .assistant_texts
                                            .iter()
                                            .any(|existing| existing.trim() == trimmed);
                                        if !already_recorded {
                                            *last_assistant_text = Some(trimmed.to_owned());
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
                                            entries.push(KimiLogEntry {
                                                seq,
                                                time: event_time,
                                                turn: turn.turn_index,
                                                kind: KimiLogEntryKind::Assistant {
                                                    text: trimmed.to_owned(),
                                                },
                                            });
                                        }
                                    }
                                }
                            }
                        }
                    }
                    _ => {}
                }
            }

            if let Some(tool_calls) = msg.get("tool_calls").and_then(Value::as_array) {
                for tc in tool_calls {
                    record_tool_call(
                        tc,
                        seq,
                        event_time,
                        turn,
                        entries,
                        tool_names,
                        seen_tool_calls,
                    );
                }
            }
        }
        "tool" => {
            *last_turn_prompt_text = None;
            let turn = ensure_active_turn(turns, *turn_seq, event_time);
            *turn_seq = turn.turn_index;
            record_tool_result(msg, seq, event_time, turn, entries, tool_names);
        }
        _ => {}
    }
}

fn ensure_active_turn(
    turns: &mut Vec<KimiParsedTurn>,
    turn_seq: i64,
    event_time: i64,
) -> &mut KimiParsedTurn {
    if turns.is_empty() {
        let next_idx = turn_seq.max(1);
        turns.push(KimiParsedTurn::new(next_idx, event_time));
    }
    turns.last_mut().expect("turns non-empty")
}

fn record_tool_call(
    tc: &Value,
    seq: i64,
    event_time: i64,
    turn: &mut KimiParsedTurn,
    entries: &mut Vec<KimiLogEntry>,
    tool_names: &mut HashMap<String, String>,
    seen_tool_calls: &mut HashSet<String>,
) {
    let call_id = string_field(tc, "id")
        .or_else(|| string_field(tc, "call_id"))
        .or_else(|| string_field(tc, "tool_call_id"))
        .map(str::to_owned);
    if let Some(ref cid) = call_id
        && !seen_tool_calls.insert(cid.clone())
    {
        return;
    }

    let func = tc.get("function").filter(|v| v.is_object());
    let name = func
        .and_then(|f| string_field(f, "name"))
        .or_else(|| string_field(tc, "name"))
        .or_else(|| string_field(tc, "tool_name"))
        .unwrap_or("tool")
        .to_owned();
    let input_val = func
        .and_then(|f| f.get("arguments"))
        .or_else(|| tc.get("input"))
        .or_else(|| tc.get("arguments"));
    let args = argument_text(input_val);

    if let Some(ref cid) = call_id {
        tool_names.insert(cid.clone(), name.clone());
    }
    if name.to_ascii_lowercase().contains("flock_send")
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
        entries.push(KimiLogEntry {
            seq,
            time: event_time,
            turn: turn.turn_index,
            kind: KimiLogEntryKind::Tool { text: tool_text },
        });
    }
    turn.touch_time(event_time);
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

fn record_tool_result(
    tr: &Value,
    seq: i64,
    event_time: i64,
    turn: &mut KimiParsedTurn,
    entries: &mut Vec<KimiLogEntry>,
    tool_names: &HashMap<String, String>,
) {
    let call_id = string_field(tr, "tool_call_id")
        .or_else(|| string_field(tr, "call_id"))
        .or_else(|| string_field(tr, "id"))
        .map(str::to_owned);
    let tool_name = string_field(tr, "name")
        .or_else(|| string_field(tr, "tool_name"))
        .map(str::to_owned)
        .or_else(|| call_id.as_ref().and_then(|cid| tool_names.get(cid).cloned()));
    let output = tr
        .get("content")
        .or_else(|| tr.get("return_value"))
        .or_else(|| tr.get("output"))
        .or_else(|| tr.get("result"))
        .map(extract_content_text)
        .filter(|s| !s.trim().is_empty());
    let is_error = tr
        .get("is_error")
        .or_else(|| tr.get("isError"))
        .and_then(Value::as_bool)
        .or_else(|| {
            tr.get("return_value")
                .and_then(|rv| rv.get("is_error"))
                .and_then(Value::as_bool)
        });
    turn.touch_time(event_time);
    turn.steps.push(WorkRecordStep {
        seq,
        time: event_time,
        kind: WorkStepKind::ToolResult,
        text: None,
        call_id,
        tool_name: tool_name.clone(),
        tool_input: None,
        tool_output: output.clone(),
        is_error,
    });
    if let Some(output_text) = output {
        entries.push(KimiLogEntry {
            seq,
            time: event_time,
            turn: turn.turn_index,
            kind: KimiLogEntryKind::ToolResult {
                tool_name,
                output: output_text,
                is_error,
            },
        });
    }
}

/// Converts [`ParsedKimiLog`] into a normalized SessionGraph [`ParsedSession`].
pub fn to_parsed_session(
    parsed: &ParsedKimiLog,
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
            KimiLogEntryKind::User { text } => {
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
            KimiLogEntryKind::Assistant { text } => {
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
            KimiLogEntryKind::Tool { text } => {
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
            KimiLogEntryKind::ToolResult {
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
        origin: Some(KIMI_SESSIONGRAPH_SOURCE_ID.to_owned()),
        agent_preset: None,
        turns: parsed.turn_count,
        entries,
    }
}

/// Extracts a per-turn [`WorkRecordResult`] directly from a Kimi `wire.jsonl` / `context.jsonl` log.
pub fn extract_work_record_from_kimi_log(
    source_path: &Path,
    req: &WorkRecordRequest,
) -> flock_sessiongraph::Result<Option<WorkRecordResult>> {
    if source_path
        .file_name()
        .and_then(|n| n.to_str())
        .is_some_and(|n| n == "state.json")
    {
        return Ok(Some(WorkRecordResult {
            available: false,
            source: Some(KIMI_SESSIONGRAPH_SOURCE_ID.to_owned()),
            session_id: Some(req.session_id.clone()),
            turn: None,
            steps: Vec::new(),
            note: Some("Session has state.json only without wire.jsonl work steps".to_owned()),
        }));
    }

    let parsed = match parse_kimi_log_file(source_path) {
        Ok(p) => p,
        Err(reason) => {
            return Ok(Some(WorkRecordResult {
                available: false,
                source: Some(KIMI_SESSIONGRAPH_SOURCE_ID.to_owned()),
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
            source: Some(KIMI_SESSIONGRAPH_SOURCE_ID.to_owned()),
            session_id: Some(req.session_id.clone()),
            turn: None,
            steps: Vec::new(),
            note: Some("No model work steps recorded in Kimi log".to_owned()),
        }));
    }

    let target_ms = req.target_time_ms.map(normalize_epoch_ms);
    let max_steps = req.max_steps.unwrap_or(DEFAULT_MAX_WORK_STEPS).max(1);
    let selected = select_matching_turn(&parsed.turns, target_ms, req.message_content.as_deref());

    let Some(turn) = selected else {
        return Ok(Some(WorkRecordResult {
            available: false,
            source: Some(KIMI_SESSIONGRAPH_SOURCE_ID.to_owned()),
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
        source: Some(KIMI_SESSIONGRAPH_SOURCE_ID.to_owned()),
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
    turns: &'a [KimiParsedTurn],
    target_ms: Option<i64>,
    message_content: Option<&str>,
) -> Option<&'a KimiParsedTurn> {
    let content_needle = message_content
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(normalize_match_text);

    let mut best: Option<(&KimiParsedTurn, i64, i64)> = None;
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

/// Derives a concise fallback title from the first user prompt.
pub fn fallback_title_from_text(text: &str) -> Option<String> {
    let first_line = text
        .lines()
        .map(str::trim)
        .find(|l| !l.is_empty())?;
    let collapsed: String = first_line.split_whitespace().collect::<Vec<_>>().join(" ");
    if collapsed.is_empty() {
        return None;
    }
    let clipped: String = collapsed.chars().take(80).collect();
    Some(clipped)
}

/// Normalizes Unix timestamps (seconds or milliseconds) to milliseconds.
pub fn normalize_epoch_ms(ts: i64) -> i64 {
    if ts <= 0 {
        0
    } else if ts < 100_000_000_000 {
        ts.saturating_mul(1_000)
    } else {
        ts
    }
}

pub(crate) fn parse_timestamp_ms(val: &Value) -> Option<i64> {
    match val {
        Value::Number(n) => {
            if let Some(i) = n.as_i64() {
                Some(normalize_epoch_ms(i))
            } else if let Some(f) = n.as_f64() {
                if f <= 0.0 || !f.is_finite() {
                    None
                } else if f < 100_000_000_000.0 {
                    Some((f * 1_000.0) as i64)
                } else {
                    Some(f as i64)
                }
            } else {
                None
            }
        }
        Value::String(s) => {
            let t = s.trim();
            if t.is_empty() {
                return None;
            }
            if let Ok(dt) = DateTime::parse_from_rfc3339(t) {
                return Some(dt.timestamp_millis());
            }
            if let Ok(i) = t.parse::<i64>() {
                return Some(normalize_epoch_ms(i));
            }
            if let Ok(f) = t.parse::<f64>()
                && f > 0.0
                && f.is_finite()
            {
                return Some(if f < 100_000_000_000.0 {
                    (f * 1_000.0) as i64
                } else {
                    f as i64
                });
            }
            None
        }
        _ => None,
    }
}

pub(crate) fn record_time_ms(record: &Value) -> Option<i64> {
    for key in ["timestamp", "time", "created_at", "createdAt", "ts", "at"] {
        if let Some(v) = record.get(key)
            && let Some(ms) = parse_timestamp_ms(v)
        {
            return Some(ms);
        }
    }
    if let Some(ev) = record.get("event")
        && let Some(ms) = record_time_ms(ev)
    {
        return Some(ms);
    }
    None
}

fn string_field<'a>(val: &'a Value, key: &str) -> Option<&'a str> {
    val.get(key).and_then(Value::as_str)
}

fn extract_content_text(val: &Value) -> String {
    match val {
        Value::String(s) => s.clone(),
        Value::Array(arr) => {
            let parts: Vec<String> = arr
                .iter()
                .filter_map(|item| {
                    if let Some(s) = item.as_str() {
                        (!s.trim().is_empty()).then(|| s.to_owned())
                    } else if let Some(t) = string_field(item, "text") {
                        (!t.trim().is_empty()).then(|| t.to_owned())
                    } else if let Some(c) = item.get("content") {
                        let s = extract_content_text(c);
                        (!s.trim().is_empty()).then_some(s)
                    } else {
                        None
                    }
                })
                .collect();
            parts.join("\n")
        }
        Value::Object(map) => {
            for key in ["text", "output", "message", "content"] {
                if let Some(v) = map.get(key) {
                    let s = extract_content_text(v);
                    if !s.trim().is_empty() {
                        return s;
                    }
                }
            }
            serde_json::to_string(val).unwrap_or_default()
        }
        Value::Null => String::new(),
        other => other.to_string(),
    }
}

fn argument_text(val: Option<&Value>) -> String {
    let Some(v) = val else {
        return String::new();
    };
    match v {
        Value::Null => String::new(),
        Value::String(s) => s.trim().to_owned(),
        other => serde_json::to_string(other).unwrap_or_default(),
    }
}

fn extract_flock_send_content(val: Option<&Value>) -> Option<String> {
    let v = val?;
    let parsed_obj: Option<Value> = match v {
        Value::Object(_) => Some(v.clone()),
        Value::String(s) => serde_json::from_str::<Value>(s).ok(),
        _ => None,
    };
    let obj = parsed_obj?.as_object()?.clone();
    obj.get("content")
        .or_else(|| obj.get("message"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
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
    let (clipped_text, clipped) = clip_utf16(trimmed, max_units);
    entries.push(ParsedEntry {
        seq,
        time,
        turn,
        kind,
        text: clipped_text,
        clipped,
    });
}

fn clip_utf16(s: &str, max_units: usize) -> (String, bool) {
    if max_units == 0 {
        return (String::new(), !s.is_empty());
    }
    let mut units = 0usize;
    let mut end_byte = s.len();
    let mut clipped = false;
    for (idx, ch) in s.char_indices() {
        let len = ch.len_utf16();
        if units + len > max_units {
            end_byte = idx;
            clipped = true;
            break;
        }
        units += len;
    }
    (s[..end_byte].to_owned(), clipped)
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

fn clip_chars(s: &str, max_chars: usize) -> String {
    if s.chars().count() <= max_chars {
        return s.to_owned();
    }
    let mut out: String = s.chars().take(max_chars).collect();
    out.push('…');
    out
}

fn normalize_match_text(s: &str) -> String {
    s.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_ascii_lowercase()
}

fn text_similarity_matches(candidate: &str, needle: &str) -> bool {
    if candidate.is_empty() || needle.is_empty() {
        return false;
    }
    if candidate == needle || candidate.contains(needle) || needle.contains(candidate) {
        return true;
    }
    let cand_prefix: String = candidate.chars().take(120).collect();
    let needle_prefix: String = needle.chars().take(120).collect();
    !cand_prefix.is_empty()
        && !needle_prefix.is_empty()
        && (candidate.contains(&needle_prefix) || needle.contains(&cand_prefix))
}
