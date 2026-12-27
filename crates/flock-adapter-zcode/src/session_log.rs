//! Strictly read-only SQLite parser for ZCode's `~/.zcode/cli/db/db.sqlite`.
//!
//! Only ordinary file reads touch the source. Copy the database and any WAL to a
//! private temporary directory, checking length and modification time before
//! and after the copy. SQLite may rebuild shared memory **only on that copy**.
//! Open it with `SQLITE_OPEN_READ_ONLY | SQLITE_OPEN_NO_MUTEX` and
//! `PRAGMA query_only=ON`, with a 3000 ms busy timeout.
//! A single read transaction covers schema probing and all sessions in a scan.
//! Filters out ZCode internal runtime messages (`metadata.visibility == "model-only"` and
//! `metadata.runtimeMessage`) and synthetic/ignored text parts so only clean user/assistant turns,
//! reasoning steps, and tool calls/results enter SessionGraph and `WorkRecordResult`.

mod reader;
mod snapshot;

use reader::Reader;
pub(crate) use reader::with_snapshot;
pub use snapshot::ZCodeDbError;
pub(crate) use snapshot::wal_path;
use snapshot::{open_copy, retry_busy};

use crate::layout::ZCODE_SESSIONGRAPH_SOURCE_ID;
use flock_sessiongraph::parse::format_tool_result_text;
use flock_sessiongraph::{
    ParseLimits, ParsedEntry, ParsedSession, WorkRecordRequest, WorkRecordResult, WorkRecordStep,
    WorkStepKind,
};
use rusqlite::Connection;
use serde_json::Value;
use std::collections::HashMap;
use std::path::Path;

const MAX_WORK_STEP_CHARS: usize = 8_000;
const DEFAULT_MAX_WORK_STEPS: usize = 100;
const TIME_MATCH_WINDOW_MS: i64 = 10 * 60 * 1_000;

/// Metadata for a single non-deleted ZCode session row from `db.sqlite`.
#[derive(Debug, Clone)]
pub struct ZCodeDbSession {
    pub id: String,
    pub cwd: String,
    pub title: Option<String>,
    pub time_created: i64,
    pub time_updated: i64,
    pub task_type: Option<String>,
    pub model: Option<String>,
}

/// Snapshot of sessions read from ZCode's `db.sqlite`.
#[derive(Debug, Clone, Default)]
pub struct ZCodeDbSnapshot {
    pub sessions: Vec<ZCodeDbSession>,
    pub mtime_ms: i64,
    pub size_bytes: i64,
}

#[derive(Debug, Default)]
struct ZCodeParsedTurn {
    turn_index: i64,
    start_time: i64,
    end_time: i64,
    steps: Vec<WorkRecordStep>,
    assistant_texts: Vec<String>,
}

impl ZCodeParsedTurn {
    fn new(turn_index: i64, time: i64) -> Self {
        Self {
            turn_index,
            start_time: time,
            end_time: time,
            steps: Vec::new(),
            assistant_texts: Vec::new(),
        }
    }

    fn touch_time(&mut self, time: i64) {
        if self.start_time == 0 {
            self.start_time = time;
        } else if time > 0 {
            self.start_time = self.start_time.min(time);
        }
        self.end_time = self.end_time.max(time);
    }
}

/// Fully parsed single ZCode session loaded from `db.sqlite`.
#[derive(Debug, Default)]
pub struct ParsedZCodeSessionData {
    pub session_id: String,
    pub cwd: String,
    pub title: Option<String>,
    pub created_at: i64,
    pub last_at: i64,
    pub turn_count: i64,
    pub first_user_text: Option<String>,
    pub last_assistant_text: Option<String>,
    pub summary_text: Option<String>,
    /// JSON rows omitted at the SQL byte limit.
    pub clipped_rows: usize,
    /// Malformed rows skipped without losing neighboring valid events.
    pub malformed_rows: usize,
    entries: Vec<ParsedEntry>,
    turns: Vec<ZCodeParsedTurn>,
}

/// Return a read-only connection to a private copy. Closing it removes the copy.
pub fn open_sqlite_read_only(db_path: &Path) -> Option<Connection> {
    retry_busy(|| open_copy(db_path))
        .map(|(conn, _)| conn)
        .map_err(warn_db)
        .ok()
}

fn warn_db(error: ZCodeDbError) {
    tracing::warn!(%error, "ZCode database read failed");
}

/// Read active session metadata, distinguishing read errors from an empty database.
pub fn read_zcode_db_snapshot_checked(db_path: &Path) -> Result<ZCodeDbSnapshot, ZCodeDbError> {
    with_snapshot(db_path, |reader| reader.snapshot())
}

/// Compatibility wrapper for callers that only consume session metadata.
pub fn read_zcode_db_snapshot(db_path: &Path) -> ZCodeDbSnapshot {
    read_zcode_db_snapshot_checked(db_path)
        .map_err(warn_db)
        .unwrap_or_default()
}

pub fn zcode_db_has_session(db_path: &Path, session_id: &str) -> bool {
    with_snapshot(db_path, |reader| Ok(reader.session(session_id)?.is_some()))
        .map_err(warn_db)
        .unwrap_or(false)
}

pub(crate) fn session_workspace(db_path: &Path, id: &str) -> Option<String> {
    with_snapshot(db_path, |reader| {
        Ok(reader.session(id)?.map(|row| row.session.cwd))
    })
    .map_err(warn_db)
    .unwrap_or_default()
    .filter(|cwd| !cwd.is_empty())
}

/// Load one active session, including its work record steps.
pub fn read_zcode_session_data(
    db_path: &Path,
    session_id: &str,
) -> Result<ParsedZCodeSessionData, String> {
    with_snapshot(db_path, |reader| {
        reader
            .parse_by_id(session_id)?
            .ok_or_else(|| ZCodeDbError::Query("active session not found".into()))
    })
    .map_err(|e| e.to_string())
}

impl Reader<'_> {
    pub(crate) fn parse_by_id(
        &self,
        id: &str,
    ) -> Result<Option<ParsedZCodeSessionData>, ZCodeDbError> {
        self.session(id)?
            .map(|row| {
                self.parse_events(&row.session, ReadMode::Full)
                    .map(|(parsed, _)| parsed)
            })
            .transpose()
    }

    pub(crate) fn index_session(
        &self,
        session: &ZCodeDbSession,
        limits: ParseLimits,
    ) -> Result<ParsedZCodeSessionData, ZCodeDbError> {
        retry_busy(|| self.parse_events(session, ReadMode::Index(limits))).map(|(parsed, _)| parsed)
    }

    // Raw events share the exact same filters and sequence counter as indexing.
    fn parse_events(
        &self,
        session: &ZCodeDbSession,
        mode: ReadMode,
    ) -> Result<(ParsedZCodeSessionData, Option<Value>), ZCodeDbError> {
        let mut parser = EventParser {
            mode,
            raw: None,
            seq: 0,
            out: ParsedZCodeSessionData {
                session_id: session.id.clone(),
                cwd: session.cwd.clone(),
                title: session.title.clone(),
                created_at: session.time_created,
                last_at: session.time_updated.max(session.time_created),
                ..Default::default()
            },
        };
        self.visit_messages(&session.id, &mut parser)?;
        let mut out = parser.out;
        out.turn_count = out.turns.len() as i64;
        out.summary_text = out
            .last_assistant_text
            .clone()
            .or_else(|| out.first_user_text.clone());
        if out.title.is_none() {
            out.title = out
                .first_user_text
                .as_deref()
                .and_then(fallback_title_from_text);
        }
        Ok((out, parser.raw))
    }
}

#[derive(Clone, Copy)]
enum ReadMode {
    Full,
    Index(ParseLimits),
    Raw(i64),
}

struct EventParser {
    mode: ReadMode,
    out: ParsedZCodeSessionData,
    seq: i64,
    raw: Option<Value>,
}

struct Message {
    user: bool,
    time_ms: i64,
    data: Value,
    text: String,
    raw_text_parts: Vec<Value>,
    clipped: bool,
}

impl Message {
    fn new(data: Value, row_time: i64) -> Option<Self> {
        if is_hidden_runtime_message(&data) {
            return None;
        }
        let user = match data.get("role")?.as_str()?.trim() {
            "user" => true,
            "assistant" => false,
            _ => return None,
        };
        Some(Self {
            user,
            time_ms: data
                .pointer("/time/created")
                .and_then(json_epoch_ms)
                .unwrap_or(row_time),
            data,
            text: String::new(),
            raw_text_parts: Vec::new(),
            clipped: false,
        })
    }
}

impl EventParser {
    fn emit(&mut self, kind: &'static str, time: i64, text: String, clipped: bool) {
        if matches!(self.mode, ReadMode::Raw(_)) || text.is_empty() {
            return;
        }
        let mut entry = ParsedEntry {
            seq: self.seq,
            time,
            turn: Some(self.out.turns.len() as i64),
            kind,
            text,
            clipped,
        };
        if let ReadMode::Index(limits) = self.mode {
            clip_entry(&mut entry, &limits);
        }
        self.out.entries.push(entry);
    }

    fn next_part(&mut self, kind: &str, time: i64, part: &Value) {
        self.seq += 1;
        if matches!(self.mode, ReadMode::Raw(target) if target == self.seq) {
            self.raw = Some(serde_json::json!({
                "seq": self.seq, "time": time, "type": kind, "data": part,
            }));
        }
    }

    fn push_part(&mut self, msg: &mut Message, time: i64, part: Value) {
        let step_ts = time.max(msg.time_ms);
        if !msg.user {
            if self.out.turns.is_empty() {
                self.out.turns.push(ZCodeParsedTurn::new(1, msg.time_ms));
            }
            let turn = self.out.turns.last_mut().expect("assistant turn");
            turn.touch_time(msg.time_ms);
            turn.touch_time(step_ts);
            self.out.last_at = self.out.last_at.max(step_ts);
        }
        if let Some(text) = visible_text(&part) {
            // Cap joined text as it arrives, even for a message with many small
            // parts. Four bytes per character allow a UTF-8-safe prefix.
            let cap = match self.mode {
                ReadMode::Index(limits) => limits.max_entry_chars.saturating_mul(4),
                _ => usize::MAX,
            };
            if msg.text.len() < cap {
                if !msg.text.is_empty() {
                    msg.text.push('\n');
                }
                let end =
                    text.floor_char_boundary(cap.saturating_sub(msg.text.len()).min(text.len()));
                msg.text.push_str(&text[..end]);
                msg.clipped |= end < text.len();
            } else {
                msg.clipped = true;
            }
            if matches!(self.mode, ReadMode::Raw(_)) {
                msg.raw_text_parts.push(part);
            }
        } else if !msg.user {
            match part.get("type").and_then(Value::as_str) {
                Some("reasoning") => {
                    if let Some(text) = part
                        .get("text")
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                    {
                        self.next_part("reasoning", step_ts, &part);
                        if matches!(self.mode, ReadMode::Full) {
                            self.out
                                .turns
                                .last_mut()
                                .expect("assistant turn")
                                .steps
                                .push(WorkRecordStep {
                                    seq: self.seq,
                                    time: step_ts,
                                    kind: WorkStepKind::Thinking,
                                    text: Some(text.to_owned()),
                                    call_id: None,
                                    tool_name: None,
                                    tool_input: None,
                                    tool_output: None,
                                    is_error: None,
                                });
                        }
                    }
                }
                Some("tool") => self.tool(step_ts, &part),
                _ => {}
            }
        }
    }

    fn tool(&mut self, time: i64, part: &Value) {
        let call_id = part
            .get("callId")
            .or_else(|| part.get("callID"))
            .and_then(Value::as_str)
            .map(str::to_owned);
        let name = part
            .get("tool")
            .or_else(|| part.get("toolName"))
            .and_then(Value::as_str)
            .unwrap_or("tool");
        let state = part.get("state").unwrap_or(part);
        let input = summarize_json_opt(state.get("input").or_else(|| part.get("input")));
        self.next_part("tool_call", time, part);
        if matches!(self.mode, ReadMode::Full) {
            self.out
                .turns
                .last_mut()
                .expect("assistant turn")
                .steps
                .push(WorkRecordStep {
                    seq: self.seq,
                    time,
                    kind: WorkStepKind::ToolCall,
                    text: None,
                    call_id: call_id.clone(),
                    tool_name: Some(name.to_owned()),
                    tool_input: (!input.is_empty()).then(|| input.clone()),
                    tool_output: None,
                    is_error: None,
                });
        }
        let text = if input.is_empty() {
            name.to_owned()
        } else {
            format!("{name}: {input}")
        };
        self.emit("tool", time, text, false);
        let status = state.get("status").and_then(Value::as_str);
        let is_err = status == Some("error") || state.get("error").is_some_and(|v| !v.is_null());
        let output = summarize_json_opt(
            state
                .get("output")
                .or_else(|| state.get("result"))
                .or_else(|| state.get("error")),
        );
        if !output.is_empty() || is_err {
            self.next_part("tool_result", time, part);
            if !output.is_empty() {
                let text =
                    format_tool_result_text(Some(name), status, is_err.then_some(true), &output);
                self.emit("tool_result", time, text, false);
            }
            if matches!(self.mode, ReadMode::Full) {
                self.out
                    .turns
                    .last_mut()
                    .expect("assistant turn")
                    .steps
                    .push(WorkRecordStep {
                        seq: self.seq,
                        time,
                        kind: WorkStepKind::ToolResult,
                        text: None,
                        call_id,
                        tool_name: Some(name.to_owned()),
                        tool_input: None,
                        tool_output: (!output.is_empty()).then_some(output),
                        is_error: Some(is_err),
                    });
            }
        }
    }

    fn finish_message(&mut self, msg: Message) {
        if msg.text.is_empty() {
            return;
        }
        let kind = if msg.user {
            let turn = self.out.turns.len() as i64 + 1;
            self.out.turns.push(ZCodeParsedTurn::new(turn, msg.time_ms));
            self.out
                .first_user_text
                .get_or_insert_with(|| msg.text.clone());
            self.out.last_at = self.out.last_at.max(msg.time_ms);
            "user"
        } else {
            if matches!(self.mode, ReadMode::Full) {
                self.out
                    .turns
                    .last_mut()
                    .expect("assistant turn")
                    .assistant_texts
                    .push(msg.text.clone());
            }
            self.out.last_assistant_text = Some(msg.text.clone());
            "assistant"
        };
        self.seq += 1;
        if matches!(self.mode, ReadMode::Raw(target) if target == self.seq) {
            self.raw = Some(serde_json::json!({
                "seq": self.seq, "time": msg.time_ms, "type": format!("{kind}_message"),
                "data": { "message": msg.data, "parts": msg.raw_text_parts },
            }));
        }
        self.emit(kind, msg.time_ms, msg.text, msg.clipped);
    }
}

fn visible_text(part: &Value) -> Option<&str> {
    if part.get("type")?.as_str()? != "text"
        || part.get("synthetic").and_then(Value::as_bool) == Some(true)
        || part.get("ignored").and_then(Value::as_bool) == Some(true)
    {
        return None;
    }
    Some(part.get("text")?.as_str()?.trim()).filter(|text| !text.is_empty())
}

fn is_hidden_runtime_message(val: &Value) -> bool {
    let Some(meta) = val.get("metadata").and_then(Value::as_object) else {
        return false;
    };
    if meta
        .get("visibility")
        .and_then(Value::as_str)
        .is_some_and(|v| v == "model-only")
    {
        return true;
    }
    match meta.get("runtimeMessage") {
        None | Some(Value::Null) => false,
        Some(Value::Bool(b)) => *b,
        Some(Value::Number(n)) => n.as_f64().is_some_and(|n| n != 0.0),
        Some(Value::String(s)) => !matches!(s.trim(), "" | "\""),
        Some(Value::Array(_) | Value::Object(_)) => true,
    }
}

/// Converts [`ParsedZCodeSessionData`] into a normalized SessionGraph [`ParsedSession`].
pub fn to_parsed_session(parsed: &ParsedZCodeSessionData, limits: &ParseLimits) -> ParsedSession {
    let mut entries = parsed.entries.clone();
    for entry in &mut entries {
        clip_entry(entry, limits);
    }

    if let Some(ref t) = parsed.title
        && !t.trim().is_empty()
    {
        push_entry(
            &mut entries,
            "title",
            t,
            0,
            parsed.last_at,
            None,
            limits.max_entry_chars,
        );
    }

    ParsedSession {
        id: parsed.session_id.clone(),
        cwd: parsed.cwd.clone(),
        created_at: parsed.created_at,
        last_at: parsed.last_at,
        title: parsed.title.clone(),
        parent_session: None,
        origin: Some(ZCODE_SESSIONGRAPH_SOURCE_ID.to_owned()),
        agent_preset: None,
        turns: parsed.turn_count,
        entries,
    }
}

/// Reads one raw event from ZCode's `db.sqlite` strictly read-only at `seq`
/// (matching the exact sequence numbering emitted by [`read_zcode_session_data`]).
/// `seq == 0` returns the session row metadata.
pub fn read_zcode_raw_event(
    db_path: &Path,
    session_id: &str,
    target_seq: i64,
) -> Result<Option<Value>, String> {
    if target_seq < 0 {
        return Ok(None);
    }
    let result = with_snapshot(db_path, |reader| {
        let Some(row) = reader.session(session_id)? else {
            return Ok(None);
        };
        let session = row.session;
        if target_seq == 0 {
            return Ok(Some(serde_json::json!({
                "seq": 0, "time": session.time_updated.max(session.time_created), "type": "session",
                "data": {
                    "id": session.id, "directory": row.directory, "path": row.path,
                    "owner_project_path": row.owner, "title": session.title,
                    "time_created": session.time_created, "time_updated": session.time_updated,
                    "task_type": session.task_type,
                }
            })));
        }
        reader
            .parse_events(&session, ReadMode::Raw(target_seq))
            .map(|(_, raw)| raw)
    });
    match result {
        Err(ZCodeDbError::Missing) => Ok(None),
        other => other.map_err(|e| e.to_string()),
    }
}

// A physical database path can contain '#' in any parent directory. Only a
// final, valid session id denotes a synthetic source. Keep the DB path verbatim.
pub(crate) fn split_zcode_source_path(source_path: &Path) -> Option<(&Path, &str)> {
    let (db, id) = source_path.to_str()?.rsplit_once('#')?;
    let id = id.trim();
    (!db.is_empty() && crate::layout::validate_session_id(id)).then_some((Path::new(db), id))
}

/// Strips optional `#<session_id>` suffix from synthetic ZCode DB source paths.
pub fn unwrap_zcode_db_path(source_path: &Path) -> &Path {
    split_zcode_source_path(source_path).map_or(source_path, |(db, _)| db)
}

/// Extracts a per-turn [`WorkRecordResult`] from ZCode's `db.sqlite`.
pub fn extract_work_record_from_zcode_db(
    source_path: &Path,
    req: &WorkRecordRequest,
) -> flock_sessiongraph::Result<Option<WorkRecordResult>> {
    let db_path = unwrap_zcode_db_path(source_path);
    let parsed = match read_zcode_session_data(db_path, &req.session_id) {
        Ok(p) => p,
        Err(reason) => {
            return Ok(Some(WorkRecordResult {
                available: false,
                source: Some(ZCODE_SESSIONGRAPH_SOURCE_ID.to_owned()),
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
            source: Some(ZCODE_SESSIONGRAPH_SOURCE_ID.to_owned()),
            session_id: Some(req.session_id.clone()),
            turn: None,
            steps: Vec::new(),
            note: Some("No turns recorded in ZCode db.sqlite".to_owned()),
        }));
    }

    let target_ms = req.target_time_ms.map(normalize_epoch_ms);
    let max_steps = req.max_steps.unwrap_or(DEFAULT_MAX_WORK_STEPS).max(1);
    let selected = select_matching_turn(&parsed.turns, target_ms, req.message_content.as_deref());

    let Some(turn) = selected else {
        return Ok(Some(WorkRecordResult {
            available: false,
            source: Some(ZCODE_SESSIONGRAPH_SOURCE_ID.to_owned()),
            session_id: Some(req.session_id.clone()),
            turn: None,
            steps: Vec::new(),
            note: Some("No matching ZCode turn with work steps found".to_owned()),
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
        source: Some(ZCODE_SESSIONGRAPH_SOURCE_ID.to_owned()),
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

/// Derives a concise session title from user prompt text.
pub fn fallback_title_from_text(text: &str) -> Option<String> {
    let first_line = text
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .unwrap_or("")
        .trim();
    if first_line.is_empty() {
        return None;
    }
    let clipped: String = first_line.chars().take(60).collect();
    Some(clipped)
}

/// Normalize positive Unix seconds, milliseconds, microseconds or nanoseconds.
pub fn normalize_epoch_ms(ts: i64) -> i64 {
    match ts {
        ..=0 => 0,
        1..10_000_000_000 => ts * 1_000,
        10_000_000_000..100_000_000_000_000 => ts,
        100_000_000_000_000..100_000_000_000_000_000 => ts / 1_000,
        _ => ts / 1_000_000,
    }
}

fn real_epoch_ms(ts: f64) -> i64 {
    if !ts.is_finite() || ts <= 0.0 {
        return 0;
    }
    if ts < 10_000_000_000.0 {
        (ts * 1000.0).round() as i64
    } else {
        normalize_epoch_ms(ts as i64)
    }
}

fn parse_epoch_str(s: &str) -> Option<i64> {
    let s = s.trim();
    if let Ok(ts) = s.parse::<i64>() {
        return Some(normalize_epoch_ms(ts));
    }
    if let Ok(ts) = s.parse::<f64>() {
        return ts.is_finite().then(|| real_epoch_ms(ts));
    }
    chrono::DateTime::parse_from_rfc3339(s)
        .ok()
        .map(|t| t.timestamp_millis().max(0))
}

fn json_epoch_ms(value: &Value) -> Option<i64> {
    match value {
        Value::String(s) => parse_epoch_str(s),
        Value::Number(n) => n
            .as_i64()
            .map(normalize_epoch_ms)
            .or_else(|| n.as_f64().map(real_epoch_ms)),
        _ => None,
    }
}

/// Load the most recent visible assistant text per session.
pub fn load_zcode_session_summaries(db_path: &Path) -> HashMap<String, String> {
    with_snapshot(db_path, |reader| reader.summaries())
        .map_err(warn_db)
        .unwrap_or_default()
}

fn first_non_empty(candidates: &[&str]) -> Option<String> {
    candidates
        .iter()
        .map(|s| s.trim())
        .find(|s| !s.is_empty())
        .map(str::to_owned)
}

fn summarize_json_opt(val: Option<&Value>) -> String {
    let Some(v) = val else {
        return String::new();
    };
    match v {
        Value::Null => String::new(),
        Value::String(s) => s.trim().to_string(),
        other => serde_json::to_string(other).unwrap_or_default(),
    }
}

pub(crate) fn clip_entry(entry: &mut ParsedEntry, limits: &ParseLimits) {
    let limit = match entry.kind {
        "tool" | "tool_result" => limits.tool_call_chars,
        _ => limits.max_entry_chars,
    };
    if let Some((index, _)) = entry.text.char_indices().nth(limit) {
        entry.text.truncate(index);
        entry.text.shrink_to_fit();
        entry.clipped = true;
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
    let (clipped_text, clipped) = clip_text_chars(trimmed, max_units);
    entries.push(ParsedEntry {
        seq,
        time,
        turn,
        kind,
        text: clipped_text,
        clipped,
    });
}

fn clip_text_chars(s: &str, max_chars: usize) -> (String, bool) {
    if max_chars == 0 {
        return (String::new(), !s.is_empty());
    }
    let mut out = String::new();
    for (count, ch) in s.chars().enumerate() {
        if count >= max_chars {
            return (out, true);
        }
        out.push(ch);
    }
    (out, false)
}

fn clip_step(mut step: WorkRecordStep) -> WorkRecordStep {
    if let Some(ref mut t) = step.text {
        let (c, _) = clip_text_chars(t, MAX_WORK_STEP_CHARS);
        *t = c;
    }
    if let Some(ref mut t) = step.tool_input {
        let (c, _) = clip_text_chars(t, MAX_WORK_STEP_CHARS);
        *t = c;
    }
    if let Some(ref mut t) = step.tool_output {
        let (c, _) = clip_text_chars(t, MAX_WORK_STEP_CHARS);
        *t = c;
    }
    step
}

fn select_matching_turn<'a>(
    turns: &'a [ZCodeParsedTurn],
    target_time_ms: Option<i64>,
    message_content: Option<&str>,
) -> Option<&'a ZCodeParsedTurn> {
    let with_steps: Vec<&ZCodeParsedTurn> = turns.iter().filter(|t| !t.steps.is_empty()).collect();
    if with_steps.is_empty() {
        return None;
    }

    if let Some(needle) = message_content.map(str::trim).filter(|s| !s.is_empty()) {
        let short: String = needle.chars().take(80).collect();
        if let Some(matched) = with_steps.iter().rev().find(|t| {
            t.assistant_texts
                .iter()
                .any(|txt| txt.contains(needle) || (!short.is_empty() && txt.contains(&short)))
        }) {
            return Some(*matched);
        }
    }

    if let Some(target_ms) = target_time_ms {
        let mut best: Option<(&ZCodeParsedTurn, i64)> = None;
        for t in &with_steps {
            let mid = if t.end_time > 0 {
                t.end_time
            } else {
                t.start_time
            };
            let diff = (mid - target_ms).abs();
            if diff <= TIME_MATCH_WINDOW_MS && best.is_none_or(|(_, b)| diff < b) {
                best = Some((*t, diff));
            }
        }
        if let Some((t, _)) = best {
            return Some(t);
        }
    }

    with_steps.last().copied()
}
