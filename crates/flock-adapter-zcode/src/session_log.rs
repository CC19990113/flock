//! Strictly read-only SQLite parser for ZCode's `~/.zcode/cli/db/db.sqlite`.
//!
//! Reads `session`, `message`, and `part` tables using `SQLITE_OPEN_READ_ONLY | SQLITE_OPEN_NO_MUTEX`
//! with a short busy timeout (`200ms`). Never writes, migrates, or creates WAL/SHM sidecars.
//! Filters out ZCode internal runtime messages (`metadata.visibility == "model-only"` and
//! `metadata.runtimeMessage`) and synthetic/ignored text parts so only clean user/assistant turns,
//! reasoning steps, and tool calls/results enter SessionGraph and `WorkRecordResult`.

use crate::layout::ZCODE_SESSIONGRAPH_SOURCE_ID;
use flock_sessiongraph::parse::format_tool_result_text;
use flock_sessiongraph::{
    ParseLimits, ParsedEntry, ParsedSession, WorkRecordRequest, WorkRecordResult, WorkRecordStep,
    WorkStepKind,
};
use rusqlite::{Connection, OpenFlags};
use serde_json::Value;
use std::collections::{BTreeMap, HashMap};
use std::path::Path;
use std::time::Duration;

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

#[derive(Debug, Clone)]
struct ParsedMessageRow {
    id: String,
    role: String,
    time_ms: i64,
    model: Option<String>,
}

#[derive(Debug, Clone)]
enum ZCodeEntryKind {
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
        status: Option<String>,
        output: String,
        is_error: Option<bool>,
    },
}

#[derive(Debug, Clone)]
struct ZCodeLogEntry {
    seq: i64,
    time: i64,
    turn: i64,
    kind: ZCodeEntryKind,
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
    entries: Vec<ZCodeLogEntry>,
    turns: Vec<ZCodeParsedTurn>,
}

/// Opens `db_path` strictly read-only with `SQLITE_OPEN_NO_MUTEX` and a `200ms` busy timeout.
pub fn open_sqlite_read_only(db_path: &Path) -> Option<Connection> {
    if !db_path.is_file() {
        return None;
    }
    let flags = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX;
    let conn = Connection::open_with_flags(db_path, flags).ok()?;
    let _ = conn.busy_timeout(Duration::from_millis(200));
    let _ = conn.query_row("PRAGMA schema_version;", [], |_| Ok(()));
    Some(conn)
}

/// Reads session rows (`time_deleted IS NULL`) from ZCode's `db.sqlite`.
pub fn read_zcode_db_snapshot(db_path: &Path) -> ZCodeDbSnapshot {
    let mut snap = ZCodeDbSnapshot::default();
    if let Ok(meta) = std::fs::metadata(db_path) {
        snap.size_bytes = meta.len() as i64;
        snap.mtime_ms = meta
            .modified()
            .ok()
            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
            .map(|d| d.as_millis() as i64)
            .unwrap_or(0);
    }

    let Some(conn) = open_sqlite_read_only(db_path) else {
        return snap;
    };

    let sql = "SELECT id, directory, path, owner_project_path, title, time_created, time_updated, task_type
               FROM session
               WHERE time_deleted IS NULL
               ORDER BY time_updated DESC";
    let Ok(mut stmt) = conn.prepare(sql) else {
        return snap;
    };
    let Ok(rows) = stmt.query_map([], |row| {
        let id: String = row.get(0)?;
        let directory: String = row.get::<_, Option<String>>(1)?.unwrap_or_default();
        let path: String = row.get::<_, Option<String>>(2)?.unwrap_or_default();
        let owner_path: String = row.get::<_, Option<String>>(3)?.unwrap_or_default();
        let title: Option<String> = row.get(4)?;
        let time_created: i64 = row.get(5)?;
        let time_updated: i64 = row.get(6)?;
        let task_type: Option<String> = row.get(7)?;
        let cwd = first_non_empty(&[&directory, &owner_path, &path]).unwrap_or_default();
        Ok(ZCodeDbSession {
            id,
            cwd,
            title: title.filter(|t| !t.trim().is_empty()),
            time_created: normalize_epoch_ms(time_created),
            time_updated: normalize_epoch_ms(time_updated),
            task_type,
            model: None,
        })
    }) else {
        return snap;
    };

    for row in rows.flatten() {
        snap.sessions.push(row);
    }
    snap
}

/// Checks whether `db_path` contains a non-deleted session matching `session_id`.
pub fn zcode_db_has_session(db_path: &Path, session_id: &str) -> bool {
    let Some(conn) = open_sqlite_read_only(db_path) else {
        return false;
    };
    conn.query_row(
        "SELECT 1 FROM session WHERE id = ?1 AND time_deleted IS NULL LIMIT 1",
        [session_id],
        |_| Ok(true),
    )
    .unwrap_or(false)
}

/// Loads messages + parts for `session_id` from `db_path` in chronological order.
pub fn read_zcode_session_data(
    db_path: &Path,
    session_id: &str,
) -> Result<ParsedZCodeSessionData, String> {
    let conn = open_sqlite_read_only(db_path)
        .ok_or_else(|| format!("unable to open ZCode db read-only: {}", db_path.display()))?;

    let (cwd, title, s_created, s_updated) = conn
        .query_row(
            "SELECT directory, path, owner_project_path, title, time_created, time_updated
             FROM session
             WHERE id = ?1 AND time_deleted IS NULL",
            [session_id],
            |row| {
                let directory: String = row.get::<_, Option<String>>(0)?.unwrap_or_default();
                let path: String = row.get::<_, Option<String>>(1)?.unwrap_or_default();
                let owner_path: String = row.get::<_, Option<String>>(2)?.unwrap_or_default();
                let title: Option<String> = row.get(3)?;
                let tc: i64 = row.get(4)?;
                let tu: i64 = row.get(5)?;
                Ok((
                    first_non_empty(&[&directory, &owner_path, &path]).unwrap_or_default(),
                    title.filter(|t| !t.trim().is_empty()),
                    normalize_epoch_ms(tc),
                    normalize_epoch_ms(tu),
                ))
            },
        )
        .map_err(|e| format!("ZCode session `{session_id}` not found in db: {e}"))?;

    let mut messages = Vec::new();
    {
        let mut msg_stmt = conn
            .prepare(
                "SELECT id, time_created, data
                 FROM message
                 WHERE session_id = ?1
                 ORDER BY COALESCE(sequence, 0) ASC, time_created ASC, id ASC",
            )
            .map_err(|e| format!("failed to prepare ZCode message query: {e}"))?;
        let msg_rows = msg_stmt
            .query_map([session_id], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, i64>(1)?,
                    row.get::<_, String>(2)?,
                ))
            })
            .map_err(|e| format!("failed to query ZCode messages: {e}"))?;

        for row in msg_rows.flatten() {
            let (msg_id, row_ts, raw_json) = row;
            let Ok(val) = serde_json::from_str::<Value>(&raw_json) else {
                continue;
            };
            if is_hidden_runtime_message(&val) {
                continue;
            }
            let role = val
                .get("role")
                .and_then(Value::as_str)
                .map(str::trim)
                .unwrap_or("")
                .to_string();
            if role != "user" && role != "assistant" {
                continue;
            }
            let msg_ts = val
                .pointer("/time/created")
                .and_then(Value::as_i64)
                .map(normalize_epoch_ms)
                .unwrap_or_else(|| normalize_epoch_ms(row_ts));
            let model = val
                .pointer("/modelSelection/modelId")
                .and_then(Value::as_str)
                .map(str::to_owned);
            messages.push(ParsedMessageRow {
                id: msg_id,
                role,
                time_ms: msg_ts,
                model,
            });
        }
    }

    // Load all parts for the session grouped by message_id in chronological order.
    let mut parts_by_msg: BTreeMap<String, Vec<(i64, Value)>> = BTreeMap::new();
    {
        let mut part_stmt = conn
            .prepare(
                "SELECT message_id, time_created, data
                 FROM part
                 WHERE session_id = ?1
                 ORDER BY COALESCE(sequence, 0) ASC, time_created ASC, id ASC",
            )
            .map_err(|e| format!("failed to prepare ZCode part query: {e}"))?;
        let part_rows = part_stmt
            .query_map([session_id], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, i64>(1)?,
                    row.get::<_, String>(2)?,
                ))
            })
            .map_err(|e| format!("failed to query ZCode parts: {e}"))?;

        for row in part_rows.flatten() {
            let (msg_id, p_ts, raw_json) = row;
            if let Ok(val) = serde_json::from_str::<Value>(&raw_json) {
                parts_by_msg
                    .entry(msg_id)
                    .or_default()
                    .push((normalize_epoch_ms(p_ts), val));
            }
        }
    }

    let mut out = ParsedZCodeSessionData {
        session_id: session_id.to_string(),
        cwd,
        title,
        created_at: s_created,
        last_at: s_updated.max(s_created),
        ..Default::default()
    };

    let mut seq = 0_i64;
    let mut turn_seq = 0_i64;

    for msg in &messages {
        let Some(parts) = parts_by_msg.get(&msg.id) else {
            continue;
        };
        let _ = &msg.model;
        if msg.role == "user" {
            let mut texts = Vec::new();
            for (_pts, part) in parts {
                if part.get("type").and_then(Value::as_str) != Some("text") {
                    continue;
                }
                if part.get("synthetic").and_then(Value::as_bool) == Some(true)
                    || part.get("ignored").and_then(Value::as_bool) == Some(true)
                {
                    continue;
                }
                if let Some(t) = part.get("text").and_then(Value::as_str)
                    && !t.trim().is_empty()
                {
                    texts.push(t.trim().to_string());
                }
            }
            if !texts.is_empty() {
                let joined = texts.join("\n");
                turn_seq += 1;
                seq += 1;
                let mut turn = ZCodeParsedTurn::new(turn_seq, msg.time_ms);
                turn.touch_time(msg.time_ms);
                out.turns.push(turn);
                if out.first_user_text.is_none() {
                    out.first_user_text = Some(joined.clone());
                }
                out.entries.push(ZCodeLogEntry {
                    seq,
                    time: msg.time_ms,
                    turn: turn_seq,
                    kind: ZCodeEntryKind::User { text: joined },
                });
                out.last_at = out.last_at.max(msg.time_ms);
            }
        } else if msg.role == "assistant" {
            if out.turns.is_empty() {
                turn_seq = 1;
                out.turns.push(ZCodeParsedTurn::new(turn_seq, msg.time_ms));
            }
            let turn = out.turns.last_mut().expect("turns non-empty");
            turn.touch_time(msg.time_ms);

            let mut assistant_texts = Vec::new();
            for (pts, part) in parts {
                let step_ts = (*pts).max(msg.time_ms);
                out.last_at = out.last_at.max(step_ts);
                turn.touch_time(step_ts);
                let p_type = part.get("type").and_then(Value::as_str).unwrap_or("");
                match p_type {
                    "reasoning" => {
                        if let Some(text) = part.get("text").and_then(Value::as_str)
                            && !text.trim().is_empty()
                        {
                            seq += 1;
                            turn.steps.push(WorkRecordStep {
                                seq,
                                time: step_ts,
                                kind: WorkStepKind::Thinking,
                                text: Some(text.trim().to_string()),
                                call_id: None,
                                tool_name: None,
                                tool_input: None,
                                tool_output: None,
                                is_error: None,
                            });
                        }
                    }
                    "text" => {
                        if part.get("synthetic").and_then(Value::as_bool) == Some(true)
                            || part.get("ignored").and_then(Value::as_bool) == Some(true)
                        {
                            continue;
                        }
                        if let Some(text) = part.get("text").and_then(Value::as_str)
                            && !text.trim().is_empty()
                        {
                            assistant_texts.push(text.trim().to_string());
                        }
                    }
                    "tool" => {
                        let call_id = part
                            .get("callId")
                            .or_else(|| part.get("callID"))
                            .and_then(Value::as_str)
                            .map(str::to_owned);
                        let tool_name = part
                            .get("tool")
                            .or_else(|| part.get("toolName"))
                            .and_then(Value::as_str)
                            .unwrap_or("tool")
                            .to_string();
                        let state = part.get("state").unwrap_or(part);
                        let input_val = state.get("input").or_else(|| part.get("input"));
                        let input_text = summarize_json_opt(input_val);

                        seq += 1;
                        turn.steps.push(WorkRecordStep {
                            seq,
                            time: step_ts,
                            kind: WorkStepKind::ToolCall,
                            text: None,
                            call_id: call_id.clone(),
                            tool_name: Some(tool_name.clone()),
                            tool_input: (!input_text.is_empty()).then_some(input_text.clone()),
                            tool_output: None,
                            is_error: None,
                        });
                        out.entries.push(ZCodeLogEntry {
                            seq,
                            time: step_ts,
                            turn: turn.turn_index,
                            kind: ZCodeEntryKind::Tool {
                                text: if input_text.is_empty() {
                                    tool_name.clone()
                                } else {
                                    format!("{tool_name}: {input_text}")
                                },
                            },
                        });

                        let status_opt = state
                            .get("status")
                            .and_then(Value::as_str)
                            .map(str::to_owned);
                        let status = status_opt.as_deref().unwrap_or("");
                        let is_err = status == "error"
                            || state.get("error").is_some_and(|v| !v.is_null());
                        let output_val = state
                            .get("output")
                            .or_else(|| state.get("result"))
                            .or_else(|| state.get("error"));
                        let output_text = summarize_json_opt(output_val);
                        if !output_text.is_empty() || is_err {
                            seq += 1;
                            turn.steps.push(WorkRecordStep {
                                seq,
                                time: step_ts,
                                kind: WorkStepKind::ToolResult,
                                text: None,
                                call_id,
                                tool_name: Some(tool_name.clone()),
                                tool_input: None,
                                tool_output: (!output_text.is_empty()).then_some(output_text.clone()),
                                is_error: is_err.then_some(true).or(Some(false)),
                            });
                            if !output_text.is_empty() {
                                out.entries.push(ZCodeLogEntry {
                                    seq,
                                    time: step_ts,
                                    turn: turn.turn_index,
                                    kind: ZCodeEntryKind::ToolResult {
                                        tool_name: Some(tool_name),
                                        status: status_opt,
                                        output: output_text,
                                        is_error: is_err.then_some(true),
                                    },
                                });
                            }
                        }
                    }
                    _ => {}
                }
            }

            if !assistant_texts.is_empty() {
                let joined = assistant_texts.join("\n");
                seq += 1;
                turn.assistant_texts.push(joined.clone());
                out.last_assistant_text = Some(joined.clone());
                out.entries.push(ZCodeLogEntry {
                    seq,
                    time: msg.time_ms,
                    turn: turn.turn_index,
                    kind: ZCodeEntryKind::Assistant { text: joined },
                });
            }
        }
    }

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

    Ok(out)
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
    meta.contains_key("runtimeMessage")
}

/// Converts [`ParsedZCodeSessionData`] into a normalized SessionGraph [`ParsedSession`].
pub fn to_parsed_session(
    parsed: &ParsedZCodeSessionData,
    limits: &ParseLimits,
) -> ParsedSession {
    let mut entries = Vec::with_capacity(parsed.entries.len() + 1);
    for e in &parsed.entries {
        match &e.kind {
            ZCodeEntryKind::User { text } => {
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
            ZCodeEntryKind::Assistant { text } => {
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
            ZCodeEntryKind::Tool { text } => {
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
            ZCodeEntryKind::ToolResult {
                tool_name,
                status,
                output,
                is_error,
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
                        e.seq,
                        e.time,
                        Some(e.turn),
                        limits.tool_call_chars,
                    );
                }
            }
        }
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
    let Some(conn) = open_sqlite_read_only(db_path) else {
        return Ok(None);
    };

    let session_row = conn.query_row(
        "SELECT id, directory, path, owner_project_path, title, time_created, time_updated, task_type
         FROM session
         WHERE id = ?1 AND time_deleted IS NULL",
        [session_id],
        |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, Option<String>>(1)?.unwrap_or_default(),
                row.get::<_, Option<String>>(2)?.unwrap_or_default(),
                row.get::<_, Option<String>>(3)?.unwrap_or_default(),
                row.get::<_, Option<String>>(4)?,
                normalize_epoch_ms(row.get::<_, i64>(5)?),
                normalize_epoch_ms(row.get::<_, i64>(6)?),
                row.get::<_, Option<String>>(7)?,
            ))
        },
    );
    let Ok((sid, directory, path, owner_path, title, tc, tu, task_type)) = session_row else {
        return Ok(None);
    };

    if target_seq == 0 {
        return Ok(Some(serde_json::json!({
            "seq": 0,
            "time": tu.max(tc),
            "type": "session",
            "data": {
                "id": sid,
                "directory": directory,
                "path": path,
                "owner_project_path": owner_path,
                "title": title,
                "time_created": tc,
                "time_updated": tu,
                "task_type": task_type,
            },
        })));
    }

    let mut messages: Vec<(String, String, i64, Value)> = Vec::new();
    {
        let mut msg_stmt = conn
            .prepare(
                "SELECT id, time_created, data
                 FROM message
                 WHERE session_id = ?1
                 ORDER BY COALESCE(sequence, 0) ASC, time_created ASC, id ASC",
            )
            .map_err(|e| format!("failed to prepare ZCode message query: {e}"))?;
        let msg_rows = msg_stmt
            .query_map([session_id], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, i64>(1)?,
                    row.get::<_, String>(2)?,
                ))
            })
            .map_err(|e| format!("failed to query ZCode messages: {e}"))?;

        for row in msg_rows.flatten() {
            let (msg_id, row_ts, raw_json) = row;
            let Ok(val) = serde_json::from_str::<Value>(&raw_json) else {
                continue;
            };
            if is_hidden_runtime_message(&val) {
                continue;
            }
            let role = val
                .get("role")
                .and_then(Value::as_str)
                .map(str::trim)
                .unwrap_or("")
                .to_string();
            if role != "user" && role != "assistant" {
                continue;
            }
            let msg_ts = val
                .pointer("/time/created")
                .and_then(Value::as_i64)
                .map(normalize_epoch_ms)
                .unwrap_or_else(|| normalize_epoch_ms(row_ts));
            messages.push((msg_id, role, msg_ts, val));
        }
    }

    let mut parts_by_msg: BTreeMap<String, Vec<(i64, Value)>> = BTreeMap::new();
    {
        let mut part_stmt = conn
            .prepare(
                "SELECT message_id, time_created, data
                 FROM part
                 WHERE session_id = ?1
                 ORDER BY COALESCE(sequence, 0) ASC, time_created ASC, id ASC",
            )
            .map_err(|e| format!("failed to prepare ZCode part query: {e}"))?;
        let part_rows = part_stmt
            .query_map([session_id], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, i64>(1)?,
                    row.get::<_, String>(2)?,
                ))
            })
            .map_err(|e| format!("failed to query ZCode parts: {e}"))?;

        for row in part_rows.flatten() {
            let (msg_id, p_ts, raw_json) = row;
            if let Ok(val) = serde_json::from_str::<Value>(&raw_json) {
                parts_by_msg
                    .entry(msg_id)
                    .or_default()
                    .push((normalize_epoch_ms(p_ts), val));
            }
        }
    }

    let mut seq = 0_i64;
    for (msg_id, role, msg_ts, msg_val) in &messages {
        let Some(parts) = parts_by_msg.get(msg_id) else {
            continue;
        };
        if role == "user" {
            let text_parts: Vec<&Value> = parts
                .iter()
                .filter_map(|(_pts, part)| {
                    if part.get("type").and_then(Value::as_str) != Some("text") {
                        return None;
                    }
                    if part.get("synthetic").and_then(Value::as_bool) == Some(true)
                        || part.get("ignored").and_then(Value::as_bool) == Some(true)
                    {
                        return None;
                    }
                    part.get("text")
                        .and_then(Value::as_str)
                        .is_some_and(|t| !t.trim().is_empty())
                        .then_some(part)
                })
                .collect();
            if !text_parts.is_empty() {
                seq += 1;
                if seq == target_seq {
                    return Ok(Some(serde_json::json!({
                        "seq": seq,
                        "time": msg_ts,
                        "type": "user_message",
                        "data": {
                            "message": msg_val,
                            "parts": text_parts,
                        },
                    })));
                }
            }
        } else if role == "assistant" {
            let mut assistant_text_parts: Vec<&Value> = Vec::new();
            for (pts, part) in parts {
                let step_ts = (*pts).max(*msg_ts);
                let p_type = part.get("type").and_then(Value::as_str).unwrap_or("");
                match p_type {
                    "reasoning" => {
                        if part
                            .get("text")
                            .and_then(Value::as_str)
                            .is_some_and(|t| !t.trim().is_empty())
                        {
                            seq += 1;
                            if seq == target_seq {
                                return Ok(Some(serde_json::json!({
                                    "seq": seq,
                                    "time": step_ts,
                                    "type": "reasoning",
                                    "data": part,
                                })));
                            }
                        }
                    }
                    "text" => {
                        if part.get("synthetic").and_then(Value::as_bool) == Some(true)
                            || part.get("ignored").and_then(Value::as_bool) == Some(true)
                        {
                            continue;
                        }
                        if part
                            .get("text")
                            .and_then(Value::as_str)
                            .is_some_and(|t| !t.trim().is_empty())
                        {
                            assistant_text_parts.push(part);
                        }
                    }
                    "tool" => {
                        seq += 1;
                        if seq == target_seq {
                            return Ok(Some(serde_json::json!({
                                "seq": seq,
                                "time": step_ts,
                                "type": "tool_call",
                                "data": part,
                            })));
                        }
                        let state = part.get("state").unwrap_or(part);
                        let status = state.get("status").and_then(Value::as_str).unwrap_or("");
                        let is_err = status == "error"
                            || state.get("error").is_some_and(|v| !v.is_null());
                        let output_val = state
                            .get("output")
                            .or_else(|| state.get("result"))
                            .or_else(|| state.get("error"));
                        let output_text = summarize_json_opt(output_val);
                        if !output_text.is_empty() || is_err {
                            seq += 1;
                            if seq == target_seq {
                                return Ok(Some(serde_json::json!({
                                    "seq": seq,
                                    "time": step_ts,
                                    "type": "tool_result",
                                    "data": part,
                                })));
                            }
                        }
                    }
                    _ => {}
                }
            }
            if !assistant_text_parts.is_empty() {
                seq += 1;
                if seq == target_seq {
                    return Ok(Some(serde_json::json!({
                        "seq": seq,
                        "time": msg_ts,
                        "type": "assistant_message",
                        "data": {
                            "message": msg_val,
                            "parts": assistant_text_parts,
                        },
                    })));
                }
            }
        }
    }

    Ok(None)
}

/// Strips optional `#<session_id>` suffix from synthetic ZCode DB source paths.
pub fn unwrap_zcode_db_path(source_path: &Path) -> &Path {
    if let Some(raw) = source_path.to_str()
        && let Some((left, _)) = raw.rsplit_once('#')
    {
        return Path::new(left);
    }
    source_path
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

/// Normalizes Unix timestamp to milliseconds.
pub fn normalize_epoch_ms(ts: i64) -> i64 {
    if ts > 0 && ts < 10_000_000_000 {
        ts * 1_000
    } else {
        ts.max(0)
    }
}

/// Loads quick summaries (`session_id -> (title, cwd, updated_ms, summary)`) from `db.sqlite`.
pub fn load_zcode_session_summaries(db_path: &Path) -> HashMap<String, String> {
    let mut map = HashMap::new();
    let Some(conn) = open_sqlite_read_only(db_path) else {
        return map;
    };
    let Ok(mut stmt) = conn.prepare(
        "SELECT m.session_id, p.data
         FROM part p
         JOIN message m ON m.id = p.message_id
         WHERE json_extract(m.data, '$.role') = 'assistant'
           AND COALESCE(json_extract(m.data, '$.metadata.visibility'), '') != 'model-only'
           AND json_extract(p.data, '$.type') = 'text'
           AND COALESCE(json_extract(p.data, '$.synthetic'), 0) = 0
         ORDER BY p.time_created DESC",
    ) else {
        return map;
    };
    let Ok(rows) = stmt.query_map([], |row| {
        Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
    }) else {
        return map;
    };
    for row in rows.flatten() {
        if map.contains_key(&row.0) {
            continue;
        }
        if let Ok(val) = serde_json::from_str::<Value>(&row.1)
            && let Some(txt) = val.get("text").and_then(Value::as_str)
            && !txt.trim().is_empty()
        {
            let clipped: String = txt.trim().chars().take(160).collect();
            map.insert(row.0, clipped);
        }
    }
    map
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
    let with_steps: Vec<&ZCodeParsedTurn> =
        turns.iter().filter(|t| !t.steps.is_empty()).collect();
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
