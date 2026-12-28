//! Unified CodeBuddy session log parser shared by [`crate::sessiongraph::CodeBuddySessionScanner`],
//! on-demand [`WorkRecordResult`] extraction, and [`crate::runtime::CodeBuddyRuntimeAdapter`].
//!
//! Supports:
//! - Tencent JSONL transcripts (`~/.codebuddy/projects/<slug>/<session_id>.jsonl`):
//!   `session-meta`, `message`, `function_call`, `function_call_result` (`function_call_output`),
//!   `reasoning`, `ai-title`, `custom-title`, `summary`, plus Claude-style `user`/`assistant` fallback.
//! - Strictly read-only `SQLITE_OPEN_READ_ONLY` `codebuddy.db` (`conversations` &
//!   `conversation_runtime_sources` tables), gracefully skipping missing/locked/encrypted/corrupt DBs.

use crate::layout::CODEBUDDY_SESSIONGRAPH_SOURCE_ID;
use chrono::DateTime;
use flock_sessiongraph::parse::format_tool_result_text;
use flock_sessiongraph::{
    ParseLimits, ParsedEntry, ParsedSession, WorkRecordRequest, WorkRecordResult, WorkRecordStep,
    WorkStepKind,
};
use rusqlite::{Connection, types::ValueRef};
use serde_json::Value;
use std::collections::{HashMap, HashSet};
use std::fs;
use std::io::{self, BufRead, BufReader, Read};
use std::path::Path;
use std::time::Duration;

#[path = "sqlite_snapshot.rs"]
mod sqlite_snapshot;

const MAX_WORK_STEP_CHARS: usize = 8_000;
const DEFAULT_MAX_WORK_STEPS: usize = 100;
const TIME_MATCH_WINDOW_MS: i64 = 10 * 60 * 1_000;

const CODEBUDDY_INJECTED_BLOCKS: [(&str, &str); 4] = [
    ("<system-reminder>", "</system-reminder>"),
    ("<system_instruction>", "</system_instruction>"),
    ("<ide_opened_file>", "</ide_opened_file>"),
    ("<ide_selection>", "</ide_selection>"),
];

/// Derives a fallback session ID from a CodeBuddy JSONL filename (`<session_id>.jsonl` -> `<session_id>`).
pub fn codebuddy_fallback_id(file_path: &Path) -> String {
    file_path
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default()
}

/// Decodes a CodeBuddy project directory slug (e.g. `Users-admin-www-flock`) back into a path,
/// probing existing filesystem directories greedily so hyphenated repo names stay intact.
pub fn decode_workspace_slug(slug: &str) -> String {
    let slug = slug.trim();
    let (mut path, separator, mut rest) = match slug.split_once('-') {
        Some((drive, rest)) if drive.len() == 1 && drive.as_bytes()[0].is_ascii_alphabetic() => {
            (format!("{drive}:\\"), "\\", rest)
        }
        _ if slug.trim_matches('-').is_empty() => return String::new(),
        _ => ("/".to_owned(), "/", slug.trim_start_matches('/')),
    };

    rest = rest.trim_matches('-');
    while !rest.is_empty() {
        // Probe longest first, including repeated hyphens within a directory.
        let end = std::iter::once(rest.len())
            .chain(rest.rmatch_indices('-').map(|(idx, _)| idx))
            .find(|&end| Path::new(&path).join(&rest[..end]).is_dir());
        let Some(end) = end else {
            // Below a missing parent, no more filesystem probes can succeed.
            path.push_str(
                &rest
                    .split('-')
                    .filter(|s| !s.is_empty())
                    .collect::<Vec<_>>()
                    .join(separator),
            );
            break;
        };
        path.push_str(&rest[..end]);
        rest = rest[end..].trim_start_matches('-');
        if !rest.is_empty() {
            path.push_str(separator);
        }
    }
    path
}

/// Decode local file URIs and UNC authorities, retaining URI-style separators.
/// Native Windows verbatim paths are also accepted without their device prefix.
pub fn parse_file_uri(uri: &str) -> Option<String> {
    let trimmed = uri.trim();
    if let Some(native) = trimmed.strip_prefix(r"\\?\") {
        if let Some(unc) = native.strip_prefix(r"UNC\") {
            return Some(format!(r"\\{unc}"));
        }
        return (!native.is_empty()).then(|| native.to_owned());
    }
    let rest = trimmed.strip_prefix("file://")?;
    let decoded = percent_decode(rest).replace('\\', "/");
    let (authority, _) = decoded.split_once('/').unwrap_or((&decoded, ""));
    let path = if authority.eq_ignore_ascii_case("localhost") {
        &decoded[authority.len()..]
    } else if !authority.is_empty() && !is_drive_path(&decoded) {
        return Some(format!("//{decoded}"));
    } else {
        &decoded
    };

    if path.is_empty() {
        return None;
    }
    let bare = path.trim_start_matches('/');
    if let Some(native) = bare.strip_prefix("?/") {
        if let Some(unc) = native.strip_prefix("UNC/") {
            return Some(format!("//{unc}"));
        }
        return (!native.is_empty()).then(|| native.to_owned());
    }
    if is_drive_path(bare) {
        return Some(bare.to_owned());
    }
    Some(path.to_owned())
}

fn is_drive_path(path: &str) -> bool {
    matches!(path.as_bytes(), [drive, b':', ..] if drive.is_ascii_alphabetic())
}

fn percent_decode(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let (Some(hi), Some(lo)) = (hex_nibble(bytes[i + 1]), hex_nibble(bytes[i + 2]))
        {
            out.push((hi << 4) | lo);
            i += 3;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn hex_nibble(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

/// One conversational turn aggregated during single-pass parsing (for WorkRecord extraction).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CodeBuddyParsedTurn {
    pub turn_index: i64,
    pub start_time: i64,
    pub end_time: i64,
    pub steps: Vec<WorkRecordStep>,
    pub assistant_texts: Vec<String>,
    pub flock_send_contents: Vec<String>,
}

impl CodeBuddyParsedTurn {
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

/// Raw parsed event emitted during single-pass CodeBuddy JSONL parsing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CodeBuddyLogEntryKind {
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

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CodeBuddyLogEntry {
    pub seq: i64,
    pub time: i64,
    pub turn: i64,
    pub kind: CodeBuddyLogEntryKind,
}

/// Complete single-pass parse of a CodeBuddy JSONL log.
#[derive(Debug, Clone, Default)]
pub struct ParsedCodeBuddyLog {
    pub session_id: Option<String>,
    pub cwd: String,
    pub title: Option<String>,
    pub created_at: i64,
    pub last_at: i64,
    pub turn_count: i64,
    pub first_user_text: Option<String>,
    pub last_assistant_text: Option<String>,
    pub entries: Vec<CodeBuddyLogEntry>,
    pub turns: Vec<CodeBuddyParsedTurn>,
}

/// A JSONL reader with a bounded scratch buffer and 1-based physical line numbers.
/// Empty, overlong and corrupt lines count as skipped. Corrupt lines are those
/// with invalid UTF-8, malformed JSON or a non-object JSON value.
pub struct BoundedJsonlLines<R> {
    reader: R,
    buffer: Vec<u8>,
    limit: usize,
    line_number: i64,
    skipped: u64,
    corrupt: u64,
}

impl<R: BufRead> BoundedJsonlLines<R> {
    /// Allow up to 4 MiB of JSON per line, excluding LF or CRLF.
    pub fn new(reader: R) -> Self {
        Self::with_limit(reader, 4 * 1024 * 1024)
    }

    pub fn with_limit(reader: R, limit: usize) -> Self {
        Self {
            reader,
            buffer: Vec::new(),
            limit,
            line_number: 0,
            skipped: 0,
            corrupt: 0,
        }
    }

    pub fn line_number(&self) -> i64 {
        self.line_number
    }

    pub fn skipped_lines(&self) -> u64 {
        self.skipped
    }

    pub fn corrupt_lines(&self) -> u64 {
        self.corrupt
    }

    /// Read exactly one physical line. An absent record means this line was
    /// skipped. Only the outer None signals EOF.
    pub fn next_line(&mut self) -> io::Result<Option<(i64, Option<Value>)>> {
        self.buffer.clear();
        let count = self
            .reader
            .by_ref()
            .take(self.limit.saturating_add(2) as u64)
            .read_until(b'\n', &mut self.buffer)?;
        if count == 0 {
            return Ok(None);
        }

        self.line_number += 1;
        let bytes = match self.buffer.strip_suffix(b"\n") {
            Some(line) => line.strip_suffix(b"\r").unwrap_or(line),
            None => {
                if count > self.limit {
                    // Discard the remainder without appending it to the buffer.
                    self.reader.skip_until(b'\n')?;
                }
                self.buffer.as_slice()
            }
        };

        let record = if bytes.len() > self.limit || bytes.trim_ascii().is_empty() {
            None
        } else {
            let bytes = if self.line_number == 1 {
                bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(bytes)
            } else {
                bytes
            };
            let parsed = std::str::from_utf8(bytes)
                .ok()
                .and_then(|line| serde_json::from_str::<Value>(line.trim()).ok())
                .filter(Value::is_object);
            if parsed.is_none() {
                self.corrupt += 1;
            }
            parsed
        };
        if record.is_none() {
            self.skipped += 1;
        }
        Ok(Some((self.line_number, record)))
    }
}

fn record_session_id(record: &Value) -> Option<&str> {
    [
        "sessionId",
        "session_id",
        "conversationId",
        "conversation_id",
    ]
    .into_iter()
    .filter_map(|key| string_field(record, key))
    .map(str::trim)
    .find(|s| !s.is_empty())
}

/// Detect renamed copies without parsing entire transcripts during discovery.
pub(crate) fn header_session_id(path: &Path) -> Option<String> {
    const HEADER_BYTES: u64 = 64 * 1024;
    let file = fs::File::open(path).ok()?;
    let mut lines = BoundedJsonlLines::new(BufReader::new(file.take(HEADER_BYTES)));
    while let Some((_, record)) = lines.next_line().ok()? {
        if let Some(id) = record.as_ref().and_then(record_session_id) {
            return Some(id.to_owned());
        }
    }
    None
}

/// Reads and parses a CodeBuddy JSONL transcript file.
pub fn parse_codebuddy_log_file(path: &Path) -> Result<ParsedCodeBuddyLog, String> {
    fs::File::open(path)
        .and_then(|file| parse_codebuddy_reader(BufReader::new(file)))
        .map_err(|e| format!("read {}: {e}", path.display()))
}

/// Parses CodeBuddy Tencent JSONL text in a single pass.
pub fn parse_codebuddy_jsonl(text: &str) -> ParsedCodeBuddyLog {
    parse_codebuddy_reader(text.as_bytes()).expect("reading from a byte slice cannot fail")
}

fn parse_codebuddy_reader(reader: impl BufRead) -> io::Result<ParsedCodeBuddyLog> {
    let mut session_id: Option<String> = None;
    let mut cwd: Option<String> = None;
    let mut custom_title: Option<String> = None;
    let mut ai_title: Option<String> = None;
    let mut summary_title: Option<String> = None;
    let mut first_at: Option<i64> = None;
    let mut last_at = 0i64;
    let mut turn_seq = 0i64;
    let mut first_user_text: Option<String> = None;
    let mut last_assistant_text: Option<String> = None;
    let mut entries: Vec<CodeBuddyLogEntry> = Vec::new();
    let mut turns: Vec<CodeBuddyParsedTurn> = Vec::new();
    let mut tool_names: HashMap<String, String> = HashMap::new();

    let mut lines = BoundedJsonlLines::new(reader);
    while let Some((seq, record)) = lines.next_line()? {
        let Some(record) = record else { continue };

        if session_id.is_none() {
            session_id = record_session_id(&record).map(str::to_owned);
        }
        if cwd.is_none()
            && let Some(dir) = string_field(&record, "cwd")
                .or_else(|| string_field(&record, "workspace"))
                .or_else(|| string_field(&record, "displayCwd"))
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

        match string_field(&record, "type").unwrap_or("") {
            "session-meta" | "session_meta" => {
                if let Some(t) = string_field(&record, "title")
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    && ai_title.is_none()
                {
                    ai_title = Some(t.to_owned());
                }
            }
            "ai-title" => {
                if let Some(t) = string_field(&record, "aiTitle")
                    .or_else(|| string_field(&record, "title"))
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    ai_title = Some(t.to_owned());
                }
            }
            "custom-title" => {
                if let Some(t) = string_field(&record, "customTitle")
                    .or_else(|| string_field(&record, "title"))
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    custom_title = Some(t.to_owned());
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
            "reasoning" => {
                let reasoning_text = extract_reasoning_text(&record);
                if !reasoning_text.trim().is_empty() {
                    if turns.is_empty() {
                        turn_seq = 1;
                        turns.push(CodeBuddyParsedTurn::new(1, event_time));
                    }
                    let turn = turns.last_mut().expect("turns non-empty");
                    turn.touch_time(event_time);
                    turn.steps.push(WorkRecordStep {
                        seq,
                        time: event_time,
                        kind: WorkStepKind::Thinking,
                        text: Some(reasoning_text),
                        call_id: None,
                        tool_name: None,
                        tool_input: None,
                        tool_output: None,
                        is_error: None,
                    });
                }
            }
            "function_call" => {
                let name = string_field(&record, "name")
                    .or_else(|| string_field(&record, "tool_name"))
                    .or_else(|| {
                        record
                            .get("function")
                            .and_then(|f| string_field(f, "name"))
                    })
                    .unwrap_or("tool")
                    .to_owned();
                let call_id = string_field(&record, "call_id")
                    .or_else(|| string_field(&record, "callId"))
                    .or_else(|| string_field(&record, "id"))
                    .map(str::to_owned);
                if let Some(ref cid) = call_id {
                    tool_names.insert(cid.clone(), name.clone());
                }
                let args_val = record
                    .get("arguments")
                    .or_else(|| record.get("input"))
                    .or_else(|| record.get("args"))
                    .or_else(|| record.get("function").and_then(|f| f.get("arguments")));
                let args = argument_text(args_val);

                if turns.is_empty() {
                    turn_seq = 1;
                    turns.push(CodeBuddyParsedTurn::new(1, event_time));
                }
                let turn = turns.last_mut().expect("turns non-empty");
                turn.touch_time(event_time);
                let current_turn_idx = turn.turn_index;

                if name.contains("flock_send")
                    && let Some(content) = extract_flock_send_content(args_val)
                {
                    turn.flock_send_contents.push(content);
                }

                let tool_text = if args.is_empty() {
                    name.clone()
                } else {
                    format!("{name} {args}")
                };
                if !tool_text.trim().is_empty() {
                    entries.push(CodeBuddyLogEntry {
                        seq,
                        time: event_time,
                        turn: current_turn_idx,
                        kind: CodeBuddyLogEntryKind::Tool { text: tool_text },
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
            kind if is_tool_result(kind) => {
                handle_tool_result(
                    &record,
                    seq,
                    event_time,
                    &mut turn_seq,
                    &mut turns,
                    &mut entries,
                    &tool_names,
                );
            }
            "message" => {
                if record.get("isMeta").and_then(Value::as_bool) == Some(true) {
                    continue;
                }
                let role = string_field(&record, "role")
                    .or_else(|| {
                        record
                            .get("message")
                            .and_then(|m| string_field(m, "role"))
                    })
                    .unwrap_or("");
                let content = record
                    .get("content")
                    .or_else(|| record.get("message").and_then(|m| m.get("content")));
                let Some(content) = content else {
                    continue;
                };
                match role {
                    "user" => {
                        handle_user_content(
                            content,
                            seq,
                            event_time,
                            &mut turn_seq,
                            &mut turns,
                            &mut first_user_text,
                            &mut entries,
                            &tool_names,
                        );
                    }
                    "assistant" => {
                        handle_assistant_content(
                            content,
                            seq,
                            event_time,
                            &mut turn_seq,
                            &mut turns,
                            &mut last_assistant_text,
                            &mut entries,
                            &mut tool_names,
                        );
                    }
                    _ => {}
                }
            }
            "user" => {
                if record.get("isMeta").and_then(Value::as_bool) == Some(true) {
                    continue;
                }
                if let Some(content) = record
                    .get("message")
                    .and_then(|m| m.get("content"))
                    .or_else(|| record.get("content"))
                {
                    handle_user_content(
                        content,
                        seq,
                        event_time,
                        &mut turn_seq,
                        &mut turns,
                        &mut first_user_text,
                        &mut entries,
                        &tool_names,
                    );
                }
            }
            "assistant" => {
                if let Some(content) = record
                    .get("message")
                    .and_then(|m| m.get("content"))
                    .or_else(|| record.get("content"))
                {
                    handle_assistant_content(
                        content,
                        seq,
                        event_time,
                        &mut turn_seq,
                        &mut turns,
                        &mut last_assistant_text,
                        &mut entries,
                        &mut tool_names,
                    );
                }
            }
            _ => {}
        }
    }

    let created_at = first_at.unwrap_or(0);
    let final_last_at = last_at.max(created_at);

    Ok(ParsedCodeBuddyLog {
        session_id,
        cwd: cwd.unwrap_or_default(),
        title: custom_title.or(ai_title).or(summary_title),
        created_at,
        last_at: final_last_at,
        turn_count: turn_seq,
        first_user_text,
        last_assistant_text,
        entries,
        turns,
    })
}

pub(crate) fn is_tool_result(kind: &str) -> bool {
    matches!(
        kind,
        "tool_result" | "function_call_result" | "function_call_output"
    )
}

/// Extract human-readable output, never serializing opaque attachments into
/// work records, search entries or live stream deltas.
pub(crate) fn tool_result_text(record: &Value) -> String {
    fn append(out: &mut String, text: &str) {
        if !text.trim().is_empty() {
            if !out.is_empty() {
                out.push('\n');
            }
            out.push_str(text);
        }
    }

    fn visit(value: &Value, out: &mut String) {
        match value {
            Value::String(text) if text.starts_with("data:") && text.contains(";base64,") => {
                append(out, "[binary]");
            }
            Value::String(text) => append(out, text),
            Value::Array(items) => {
                for item in items {
                    visit(item, out);
                }
            }
            Value::Object(obj) => {
                match string_field(value, "type") {
                    Some("image" | "image_url" | "input_image" | "output_image") => {
                        append(out, "[image]");
                        return;
                    }
                    Some("binary" | "base64" | "audio" | "video") => {
                        append(out, "[binary]");
                        return;
                    }
                    _ => {}
                }
                for field in [
                    "text", "content", "output", "result", "message", "error", "details", "stdout",
                    "stderr",
                ] {
                    if let Some(inner) = obj.get(field) {
                        visit(inner, out);
                    }
                }
                if obj.contains_key("image") || obj.contains_key("image_url") {
                    append(out, "[image]");
                } else if [
                    "data",
                    "inlineData",
                    "inline_data",
                    "base64",
                    "binary",
                    "bytes",
                ]
                .iter()
                .any(|field| obj.contains_key(*field))
                    || obj.get("source").and_then(|s| s.get("data")).is_some()
                {
                    append(out, "[binary]");
                }
            }
            Value::Null => {}
            Value::Bool(_) | Value::Number(_) => append(out, &value.to_string()),
        }
    }
    let mut output = String::new();
    visit(record, &mut output);
    output
}

fn handle_tool_result(
    record: &Value,
    seq: i64,
    event_time: i64,
    turn_seq: &mut i64,
    turns: &mut Vec<CodeBuddyParsedTurn>,
    entries: &mut Vec<CodeBuddyLogEntry>,
    tool_names: &HashMap<String, String>,
) {
    let call_id = string_field(record, "call_id")
        .or_else(|| string_field(record, "callId"))
        .or_else(|| string_field(record, "tool_use_id"))
        .or_else(|| string_field(record, "id"))
        .map(str::to_owned);
    let tool_name = string_field(record, "name")
        .or_else(|| string_field(record, "tool_name"))
        .map(str::to_owned)
        .or_else(|| {
            call_id
                .as_ref()
                .and_then(|cid| tool_names.get(cid).cloned())
        });
    let status = string_field(record, "status").map(str::to_owned);
    let output = tool_result_text(record);
    let is_error = record
        .get("is_error")
        .or_else(|| record.get("isError"))
        .and_then(Value::as_bool)
        .or_else(|| {
            (status.as_deref() == Some("error")
                || record.get("error").is_some_and(|v| !v.is_null()))
            .then_some(true)
        });

    if output.is_empty() && is_error != Some(true) {
        return;
    }
    if turns.is_empty() {
        *turn_seq = 1;
        turns.push(CodeBuddyParsedTurn::new(1, event_time));
    }
    let turn = turns.last_mut().expect("turns non-empty");
    turn.touch_time(event_time);
    turn.steps.push(WorkRecordStep {
        seq,
        time: event_time,
        kind: WorkStepKind::ToolResult,
        text: None,
        call_id,
        tool_name: tool_name.clone(),
        tool_input: None,
        tool_output: Some(output.clone()),
        is_error,
    });
    if !output.is_empty() {
        entries.push(CodeBuddyLogEntry {
            seq,
            time: event_time,
            turn: turn.turn_index,
            kind: CodeBuddyLogEntryKind::ToolResult {
                tool_name,
                status,
                output,
                is_error,
            },
        });
    }
}

#[allow(clippy::too_many_arguments)]
fn handle_user_content(
    content: &Value,
    seq: i64,
    event_time: i64,
    turn_seq: &mut i64,
    turns: &mut Vec<CodeBuddyParsedTurn>,
    first_user_text: &mut Option<String>,
    entries: &mut Vec<CodeBuddyLogEntry>,
    tool_names: &HashMap<String, String>,
) {
    if let Some(blocks) = content.as_array() {
        for block in blocks {
            if string_field(block, "type").is_some_and(is_tool_result) {
                handle_tool_result(block, seq, event_time, turn_seq, turns, entries, tool_names);
            }
        }
    }

    let user_text = extract_message_text(content, &["input_text", "text"]);
    let clean = strip_tag_blocks(&user_text, &CODEBUDDY_INJECTED_BLOCKS);
    if !clean.is_empty() {
        *turn_seq += 1;
        turns.push(CodeBuddyParsedTurn::new(*turn_seq, event_time));
        if first_user_text.is_none() {
            *first_user_text = Some(clean.clone());
        }
        entries.push(CodeBuddyLogEntry {
            seq,
            time: event_time,
            turn: *turn_seq,
            kind: CodeBuddyLogEntryKind::User { text: clean },
        });
    }
}

#[allow(clippy::too_many_arguments)]
fn handle_assistant_content(
    content: &Value,
    seq: i64,
    event_time: i64,
    turn_seq: &mut i64,
    turns: &mut Vec<CodeBuddyParsedTurn>,
    last_assistant_text: &mut Option<String>,
    entries: &mut Vec<CodeBuddyLogEntry>,
    tool_names: &mut HashMap<String, String>,
) {
    if turns.is_empty() {
        *turn_seq = 1;
        turns.push(CodeBuddyParsedTurn::new(1, event_time));
    }
    let turn = turns.last_mut().expect("turns non-empty");
    turn.touch_time(event_time);
    let current_turn_idx = turn.turn_index;

    if let Some(text) = content.as_str() {
        if !text.trim().is_empty() {
            *last_assistant_text = Some(text.to_owned());
            turn.assistant_texts.push(text.to_owned());
            turn.steps.push(WorkRecordStep {
                seq,
                time: event_time,
                kind: WorkStepKind::Text,
                text: Some(text.to_owned()),
                call_id: None,
                tool_name: None,
                tool_input: None,
                tool_output: None,
                is_error: None,
            });
            entries.push(CodeBuddyLogEntry {
                seq,
                time: event_time,
                turn: current_turn_idx,
                kind: CodeBuddyLogEntryKind::Assistant {
                    text: text.to_owned(),
                },
            });
        }
        return;
    }

    let Some(blocks) = content.as_array() else {
        return;
    };

    for block in blocks {
        match string_field(block, "type").unwrap_or("") {
            "thinking" | "reasoning" | "reasoning_text" => {
                if let Some(t) = string_field(block, "thinking")
                    .or_else(|| string_field(block, "text"))
                    .or_else(|| string_field(block, "reasoning"))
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
            "output_text" | "text" => {
                if let Some(t) = string_field(block, "text")
                    && !t.trim().is_empty()
                {
                    *last_assistant_text = Some(t.to_owned());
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
                    entries.push(CodeBuddyLogEntry {
                        seq,
                        time: event_time,
                        turn: current_turn_idx,
                        kind: CodeBuddyLogEntryKind::Assistant { text: t.to_owned() },
                    });
                }
            }
            "tool_use" | "function_call" => {
                let name = string_field(block, "name").unwrap_or("tool").to_owned();
                let call_id = string_field(block, "id")
                    .or_else(|| string_field(block, "call_id"))
                    .map(str::to_owned);
                if let Some(ref cid) = call_id {
                    tool_names.insert(cid.clone(), name.clone());
                }
                let input_val = block.get("input").or_else(|| block.get("arguments"));
                let args = argument_text(input_val);
                if name.contains("flock_send")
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
                    entries.push(CodeBuddyLogEntry {
                        seq,
                        time: event_time,
                        turn: current_turn_idx,
                        kind: CodeBuddyLogEntryKind::Tool { text: tool_text },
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
            _ => {}
        }
    }
}

fn extract_reasoning_text(record: &Value) -> String {
    if let Some(s) = string_field(record, "text")
        .or_else(|| string_field(record, "thinking"))
        .or_else(|| string_field(record, "reasoning"))
        && !s.trim().is_empty()
    {
        return s.to_owned();
    }
    for key in ["rawContent", "content"] {
        if let Some(val) = record.get(key) {
            if let Some(s) = val.as_str()
                && !s.trim().is_empty()
            {
                return s.to_owned();
            }
            if let Some(arr) = val.as_array() {
                let parts: Vec<&str> = arr
                    .iter()
                    .filter_map(|item| {
                        string_field(item, "text")
                            .or_else(|| string_field(item, "thinking"))
                            .or_else(|| string_field(item, "reasoning"))
                    })
                    .filter(|s| !s.trim().is_empty())
                    .collect();
                if !parts.is_empty() {
                    return parts.join("\n");
                }
            }
        }
    }
    String::new()
}

/// Converts [`ParsedCodeBuddyLog`] into a normalized SessionGraph [`ParsedSession`].
pub fn to_parsed_session(
    parsed: &ParsedCodeBuddyLog,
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
            CodeBuddyLogEntryKind::User { text } => {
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
            CodeBuddyLogEntryKind::Assistant { text } => {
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
            CodeBuddyLogEntryKind::Tool { text } => {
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
            CodeBuddyLogEntryKind::ToolResult {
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
        origin: Some(CODEBUDDY_SESSIONGRAPH_SOURCE_ID.to_owned()),
        agent_preset: None,
        turns: parsed.turn_count,
        entries,
    }
}

/// Extracts a per-turn [`WorkRecordResult`] directly from a CodeBuddy JSONL log file.
pub fn extract_work_record_from_codebuddy_log(
    source_path: &Path,
    req: &WorkRecordRequest,
) -> flock_sessiongraph::Result<Option<WorkRecordResult>> {
    if source_path
        .file_name()
        .and_then(|n| n.to_str())
        .is_some_and(|n| n.starts_with("codebuddy.db"))
    {
        return Ok(Some(WorkRecordResult {
            available: false,
            source: Some(CODEBUDDY_SESSIONGRAPH_SOURCE_ID.to_owned()),
            session_id: Some(req.session_id.clone()),
            turn: None,
            steps: Vec::new(),
            note: Some(
                "Conversation exists only in codebuddy.db without JSONL work steps".to_owned(),
            ),
        }));
    }

    let parsed = match parse_codebuddy_log_file(source_path) {
        Ok(p) => p,
        Err(reason) => {
            return Ok(Some(WorkRecordResult {
                available: false,
                source: Some(CODEBUDDY_SESSIONGRAPH_SOURCE_ID.to_owned()),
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
            source: Some(CODEBUDDY_SESSIONGRAPH_SOURCE_ID.to_owned()),
            session_id: Some(req.session_id.clone()),
            turn: None,
            steps: Vec::new(),
            note: Some("No model work steps recorded in CodeBuddy log".to_owned()),
        }));
    }

    let target_ms = req.target_time_ms.map(normalize_epoch_ms);
    let max_steps = req.max_steps.unwrap_or(DEFAULT_MAX_WORK_STEPS).max(1);
    let selected = select_matching_turn(&parsed.turns, target_ms, req.message_content.as_deref());

    let Some(turn) = selected else {
        return Ok(Some(WorkRecordResult {
            available: false,
            source: Some(CODEBUDDY_SESSIONGRAPH_SOURCE_ID.to_owned()),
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
        source: Some(CODEBUDDY_SESSIONGRAPH_SOURCE_ID.to_owned()),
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
    turns: &'a [CodeBuddyParsedTurn],
    target_ms: Option<i64>,
    message_content: Option<&str>,
) -> Option<&'a CodeBuddyParsedTurn> {
    let content_needle = message_content
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(normalize_match_text);

    let mut best: Option<(&CodeBuddyParsedTurn, i64, u64)> = None;
    // Prefer the latest nonempty turn when there is no timestamp or content match.
    for turn in turns.iter().rev() {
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
                    u64::MAX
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

        if content_score == 0 && target_ms.is_some() && time_distance > TIME_MATCH_WINDOW_MS as u64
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
}

// ============================================================================
// Strictly Read-Only `codebuddy.db` Extraction (`SQLITE_OPEN_READ_ONLY`)
// ============================================================================

/// Conversation metadata row extracted from `~/.codebuddy/codebuddy.db` (`conversations` table).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CodeBuddyDbConversation {
    pub id: String,
    pub cwd: String,
    pub title: Option<String>,
    pub created_at: i64,
    pub last_message_at: i64,
    pub runtime_provider: Option<String>,
    pub runtime_session_id: Option<String>,
}

/// Aggregated read-only snapshot from `~/.codebuddy/codebuddy.db`.
#[derive(Debug, Clone, Default)]
pub struct CodeBuddyDbSnapshot {
    pub conversations: Vec<CodeBuddyDbConversation>,
    pub by_id: HashMap<String, CodeBuddyDbConversation>,
    /// Maps `runtime_session_id -> conversation_id` (from `conversations` and `conversation_runtime_sources`).
    pub runtime_to_conv_id: HashMap<String, String>,
    /// Maps `conversation_id -> runtime_session_id` (from `conversations` and `conversation_runtime_sources`).
    pub conv_to_runtime_id: HashMap<String, String>,
}

/// Opens a SQLite DB strictly read-only (`SQLITE_OPEN_READ_ONLY`), returning `None` if
/// missing, locked, encrypted, or corrupt.
pub fn open_sqlite_read_only(db_path: &Path) -> Option<Connection> {
    let conn = sqlite_snapshot::open(db_path)?;
    let _ = conn.busy_timeout(Duration::from_millis(50));
    let ok = conn
        .query_row(
            "SELECT count(*) FROM sqlite_master WHERE type='table'",
            [],
            |row| row.get::<_, i64>(0),
        )
        .is_ok();
    ok.then_some(conn)
}

fn sqlite_table_exists(conn: &Connection, table_name: &str) -> rusqlite::Result<bool> {
    conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name=?1)",
        [table_name],
        |row| row.get(0),
    )
}

fn value_ref_to_opt_string(v: ValueRef<'_>) -> Option<String> {
    match v {
        ValueRef::Null => None,
        ValueRef::Text(b) => Some(String::from_utf8_lossy(b).into_owned()),
        ValueRef::Blob(b) => std::str::from_utf8(b).ok().map(str::to_owned),
        ValueRef::Integer(i) => Some(i.to_string()),
        ValueRef::Real(f) => Some(f.to_string()),
    }
}

// Dropping an unreadable identity would make a damaged row look like a deletion.
fn required_db_id(row: &rusqlite::Row<'_>, index: usize) -> rusqlite::Result<String> {
    let value = row.get_ref(index)?;
    let id = match value {
        ValueRef::Text(bytes) | ValueRef::Blob(bytes) => {
            std::str::from_utf8(bytes).ok().map(str::trim).map(str::to_owned)
        }
        _ => value_ref_to_opt_string(value),
    };
    id.filter(|id| !id.is_empty()).ok_or_else(|| {
        rusqlite::Error::FromSqlConversionFailure(
            index,
            value.data_type(),
            "missing or invalid CodeBuddy session ID".into(),
        )
    })
}

fn sqlite_timestamp_ms(v: ValueRef<'_>) -> Option<i64> {
    match v {
        ValueRef::Integer(i) => Some(normalize_epoch_ms(i)),
        ValueRef::Real(f) => normalize_float_ms(f),
        ValueRef::Text(b) => parse_timestamp_str(std::str::from_utf8(b).ok()?),
        _ => None,
    }
}

/// Best-effort entry point for callers that only use optional DB metadata.
/// SessionGraph discovery uses [`scan::read_codebuddy_db_snapshot`] to retain failures.
pub fn read_codebuddy_db_snapshot(db_path: &Path) -> CodeBuddyDbSnapshot {
    scan::read_codebuddy_db_snapshot(db_path).unwrap_or_default()
}

/// Fallible reads for session discovery.
pub mod scan {
    use super::{CodeBuddyDbSnapshot, query_codebuddy_db_snapshot, sqlite_snapshot};
    use flock_sessiongraph::{ScanHealth, ScanIssue};
    use rusqlite::ErrorCode;
    use std::{fs, io, path::Path, time::Duration};

    pub(crate) fn codebuddy_scan_issue(path: &Path, error: io::Error) -> ScanIssue {
        ScanIssue {
            path: path.to_owned(),
            health: flock_sessiongraph::scan::classify_scan_error(&error),
            message: error.to_string(),
        }
    }

    /// An absent optional DB is empty. A failed snapshot or query is incomplete.
    pub fn read_codebuddy_db_snapshot(db_path: &Path) -> Result<CodeBuddyDbSnapshot, ScanIssue> {
        match fs::symlink_metadata(db_path) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                return Ok(CodeBuddyDbSnapshot::default());
            }
            Err(error) => return Err(codebuddy_scan_issue(db_path, error)),
            Ok(_) => {}
        }
        let conn = sqlite_snapshot::open(db_path).ok_or_else(|| {
            codebuddy_scan_issue(
                db_path,
                io::Error::other("unable to open CodeBuddy SQLite snapshot"),
            )
        })?;
        conn.busy_timeout(Duration::from_millis(50))
            .and_then(|()| query_codebuddy_db_snapshot(&conn))
            .map_err(|error| ScanIssue {
                path: db_path.to_owned(),
                health: match error.sqlite_error_code() {
                    Some(ErrorCode::DatabaseBusy | ErrorCode::DatabaseLocked) => {
                        ScanHealth::SharingViolation
                    }
                    Some(
                        ErrorCode::PermissionDenied | ErrorCode::AuthorizationForStatementDenied,
                    ) => ScanHealth::PermissionDenied,
                    _ => ScanHealth::IoError,
                },
                message: error.to_string(),
            })
    }
}

fn query_codebuddy_db_snapshot(conn: &Connection) -> rusqlite::Result<CodeBuddyDbSnapshot> {
    let mut snap = CodeBuddyDbSnapshot::default();
    let mut columns = conn.prepare("PRAGMA table_info(conversations)")?;
    let cols = columns
        .query_map([], |row| row.get::<_, String>(1))?
        .collect::<rusqlite::Result<HashSet<_>>>()?;
    let sel_display_cwd = if cols.contains("display_cwd") {
        "display_cwd"
    } else {
        "NULL"
    };
    let sel_workspace_uri = if cols.contains("workspace_uri") {
        "workspace_uri"
    } else {
        "NULL"
    };
    let sel_custom_title = if cols.contains("custom_title") {
        "custom_title"
    } else {
        "NULL"
    };
    let sel_runtime_provider = if cols.contains("runtime_provider") {
        "runtime_provider"
    } else {
        "NULL"
    };
    let sel_runtime_sid = if cols.contains("runtime_session_id") {
        "runtime_session_id"
    } else {
        "NULL"
    };
    let where_clause = if cols.contains("deleted_at") {
        "WHERE deleted_at IS NULL"
    } else {
        ""
    };
    let query = format!(
        "SELECT id, workspace, {sel_display_cwd}, {sel_workspace_uri}, title, {sel_custom_title}, created_at, last_message_at, {sel_runtime_provider}, {sel_runtime_sid} FROM conversations {where_clause}"
    );
    let mut stmt = conn.prepare(&query)?;
    let mut rows = stmt.query([])?;
    while let Some(row) = rows.next()? {
        let id = required_db_id(row, 0)?;
        let workspace = value_ref_to_opt_string(row.get_ref(1)?);
        let display_cwd = value_ref_to_opt_string(row.get_ref(2)?);
        let workspace_uri = value_ref_to_opt_string(row.get_ref(3)?);
        let raw_title = value_ref_to_opt_string(row.get_ref(4)?);
        let raw_custom_title = value_ref_to_opt_string(row.get_ref(5)?);
        let created_at = sqlite_timestamp_ms(row.get_ref(6)?).unwrap_or(0);
        let last_message_at = sqlite_timestamp_ms(row.get_ref(7)?).unwrap_or(0);
        let runtime_provider = value_ref_to_opt_string(row.get_ref(8)?);
        let runtime_session_id = value_ref_to_opt_string(row.get_ref(9)?);
        let cwd = display_cwd
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .or_else(|| {
                workspace
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned)
            })
            .or_else(|| workspace_uri.as_deref().and_then(parse_file_uri))
            .unwrap_or_default();

        let title = raw_custom_title
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .or_else(|| {
                raw_title
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned)
            });

        let runtime_provider = runtime_provider
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        let runtime_session_id = runtime_session_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);

        if let Some(ref rsid) = runtime_session_id {
            snap.runtime_to_conv_id
                .entry(rsid.clone())
                .or_insert_with(|| id.clone());
            snap.conv_to_runtime_id
                .entry(id.clone())
                .or_insert_with(|| rsid.clone());
        }

        let conv = CodeBuddyDbConversation {
            id: id.clone(),
            cwd,
            title,
            created_at,
            last_message_at: last_message_at.max(created_at),
            runtime_provider,
            runtime_session_id,
        };
        snap.by_id.insert(id, conv.clone());
        snap.conversations.push(conv);
    }

    if sqlite_table_exists(conn, "conversation_runtime_sources")? {
        let mut stmt = conn.prepare(
            "SELECT conversation_id, runtime_session_id FROM conversation_runtime_sources",
        )?;
        let mut rows = stmt.query([])?;
        while let Some(row) = rows.next()? {
            let cid = required_db_id(row, 0)?;
            let rsid = required_db_id(row, 1)?;
            snap.runtime_to_conv_id
                .entry(rsid.clone())
                .or_insert_with(|| cid.clone());
            snap.conv_to_runtime_id.entry(cid).or_insert(rsid);
        }
    }

    Ok(snap)
}

/// Reads the raw conversation row for `conv_id` from `codebuddy.db` strictly read-only.
/// DB-only conversations currently emit metadata at `seq == 0` only.
pub fn read_codebuddy_db_raw_event(
    db_path: &Path,
    conv_id: &str,
    seq: i64,
) -> Result<Option<Value>, String> {
    if seq != 0 {
        return Ok(None);
    }
    let Some(conn) = open_sqlite_read_only(db_path) else {
        return Ok(None);
    };
    if !sqlite_table_exists(&conn, "conversations").map_err(|error| error.to_string())? {
        return Ok(None);
    }
    let mut cols: Vec<String> = Vec::new();
    if let Ok(mut stmt) = conn.prepare("PRAGMA table_info(conversations)")
        && let Ok(rows) = stmt.query_map([], |row| row.get::<_, String>(1))
    {
        for col in rows.flatten() {
            if !col.is_empty()
                && col
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'_')
            {
                cols.push(col);
            }
        }
    }
    if cols.is_empty() {
        return Ok(None);
    }
    let select_list = cols.join(", ");
    let query = format!("SELECT {select_list} FROM conversations WHERE id = ?1 LIMIT 1");
    let Ok(mut stmt) = conn.prepare(&query) else {
        return Ok(None);
    };
    let mut rows = match stmt.query([conv_id]) {
        Ok(r) => r,
        Err(_) => return Ok(None),
    };
    let Some(row) = rows.next().ok().flatten() else {
        return Ok(None);
    };
    let mut map = serde_json::Map::new();
    for (idx, col) in cols.iter().enumerate() {
        let val = match row.get_ref(idx) {
            Ok(ValueRef::Null) => Value::Null,
            Ok(ValueRef::Integer(i)) => Value::from(i),
            Ok(ValueRef::Real(f)) => serde_json::Number::from_f64(f)
                .map(Value::Number)
                .unwrap_or(Value::Null),
            Ok(ValueRef::Text(b)) => Value::String(String::from_utf8_lossy(b).into_owned()),
            Ok(ValueRef::Blob(b)) => std::str::from_utf8(b)
                .map(|s| Value::String(s.to_owned()))
                .unwrap_or(Value::Null),
            Err(_) => Value::Null,
        };
        map.insert(col.clone(), val);
    }
    let created_at = map
        .get("created_at")
        .and_then(parse_any_timestamp_ms)
        .unwrap_or(0);
    let last_at = map
        .get("last_message_at")
        .and_then(parse_any_timestamp_ms)
        .unwrap_or(created_at)
        .max(created_at);
    Ok(Some(serde_json::json!({
        "seq": 0,
        "time": last_at,
        "type": "conversation",
        "data": Value::Object(map),
    })))
}

/// Returns `true` if `session_id` exists in `codebuddy.db` (`conversations` or `conversation_runtime_sources`).
pub fn codebuddy_db_has_conversation(db_path: &Path, session_id: &str) -> bool {
    let trimmed = session_id.trim();
    if trimmed.is_empty() {
        return false;
    }
    let snap = read_codebuddy_db_snapshot(db_path);
    snap.by_id.contains_key(trimmed)
        || snap.runtime_to_conv_id.contains_key(trimmed)
        || snap.conv_to_runtime_id.contains_key(trimmed)
}

// ============================================================================
// Shared Text, Timestamp, and Clipping Helpers
// ============================================================================

fn extract_message_text(content: &Value, block_types: &[&str]) -> String {
    match content {
        Value::String(text) => text.clone(),
        Value::Array(blocks) => {
            let parts: Vec<&str> = blocks
                .iter()
                .filter(|b| {
                    string_field(b, "type").is_some_and(|t| block_types.contains(&t))
                })
                .filter_map(|b| string_field(b, "text"))
                .filter(|t| !t.is_empty())
                .collect();
            parts.join("\n")
        }
        _ => String::new(),
    }
}

fn strip_tag_blocks(input: &str, pairs: &[(&str, &str)]) -> String {
    // Scan once and copy only text outside injected blocks. An unclosed
    // outer block stays hidden even if a nested block closes successfully.
    let mut output = String::new();
    let mut visible_start = 0;
    let mut pending: Vec<&str> = Vec::new();
    for (idx, _) in input.match_indices('<') {
        let tail = &input[idx..];
        if let Some(&close) = pending.last()
            && tail.starts_with(close)
        {
            pending.pop();
            visible_start = idx + close.len();
        } else if let Some(&(_, close)) = pairs.iter().find(|(open, _)| tail.starts_with(open)) {
            if pending.is_empty() {
                output.push_str(&input[visible_start..idx]);
            }
            pending.push(close);
        }
    }
    if pending.is_empty() {
        output.push_str(&input[visible_start..]);
    }
    output.trim().to_owned()
}

fn extract_flock_send_content(input: Option<&Value>) -> Option<String> {
    let val = input?;
    if let Some(s) = val.as_str() {
        if let Ok(parsed) = serde_json::from_str::<Value>(s) {
            return extract_flock_send_content(Some(&parsed));
        }
        let trimmed = s.trim();
        return (!trimmed.is_empty()).then(|| trimmed.to_owned());
    }
    for key in ["content", "message", "text"] {
        if let Some(s) = val
            .get(key)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            return Some(s.to_owned());
        }
    }
    None
}

fn argument_text(value: Option<&Value>) -> String {
    match value {
        None | Some(Value::Null) => String::new(),
        Some(Value::String(text)) => text.clone(),
        Some(other) => serde_json::to_string(other).unwrap_or_default(),
    }
}

fn string_field<'a>(value: &'a Value, key: &str) -> Option<&'a str> {
    value.get(key).and_then(Value::as_str)
}

pub(crate) fn time_field(value: &Value) -> Option<i64> {
    for key in ["timestamp", "time", "createdAt", "created_at"] {
        if let Some(v) = value.get(key)
            && let Some(ts) = parse_any_timestamp_ms(v)
        {
            return Some(ts);
        }
    }
    None
}

fn parse_any_timestamp_ms(value: &Value) -> Option<i64> {
    if let Some(num) = value.as_i64() {
        return Some(normalize_epoch_ms(num));
    }
    if let Some(num) = value.as_f64() {
        return normalize_float_ms(num);
    }
    parse_timestamp_str(value.as_str()?)
}

fn parse_timestamp_str(value: &str) -> Option<i64> {
    let text = value.trim();
    if let Ok(num) = text.parse::<i64>() {
        return Some(normalize_epoch_ms(num));
    }
    if let Ok(num) = text.parse::<f64>() {
        return normalize_float_ms(num);
    }
    DateTime::parse_from_rfc3339(text)
        .ok()
        .map(|dt| dt.timestamp_millis())
}

// Distinguish seconds, milliseconds, microseconds and nanoseconds by magnitude.
// Integer timestamps stay exact, including the last millisecond before a boundary.
const MILLIS_THRESHOLD: u64 = 100_000_000_000;
const MICROS_THRESHOLD: u64 = MILLIS_THRESHOLD * 1_000;
const NANOS_THRESHOLD: u64 = MICROS_THRESHOLD * 1_000;

fn normalize_epoch_ms(ts: i64) -> i64 {
    match ts.unsigned_abs() {
        n if n < MILLIS_THRESHOLD => ts * 1_000,
        n if n < MICROS_THRESHOLD => ts,
        n if n < NANOS_THRESHOLD => ts / 1_000,
        _ => ts / 1_000_000,
    }
}

fn normalize_float_ms(ts: f64) -> Option<i64> {
    // Reject non-finite or out-of-range inputs before converting to an integer.
    if !(i64::MIN as f64..-(i64::MIN as f64)).contains(&ts) {
        return None;
    }
    if ts.abs() < MILLIS_THRESHOLD as f64 {
        return Some((ts * 1_000.0) as i64);
    }
    Some(normalize_epoch_ms(ts as i64))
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
    let (clipped_text, clipped) = clip_text(trimmed, max_units);
    entries.push(ParsedEntry {
        seq,
        time,
        turn,
        kind,
        text: clipped_text,
        clipped,
    });
}

fn clip_text(text: &str, max_units: usize) -> (String, bool) {
    if max_units == 0 {
        return (String::new(), !text.is_empty());
    }
    let mut end_byte = None;
    for (count, (idx, _)) in text.char_indices().enumerate() {
        if count == max_units {
            end_byte = Some(idx);
            break;
        }
    }
    if let Some(idx) = end_byte {
        (text[..idx].to_owned(), true)
    } else {
        (text.to_owned(), false)
    }
}

fn clip_step(mut step: WorkRecordStep) -> WorkRecordStep {
    if let Some(t) = step.text {
        step.text = Some(clip_text(&t, MAX_WORK_STEP_CHARS).0);
    }
    if let Some(i) = step.tool_input {
        step.tool_input = Some(clip_text(&i, MAX_WORK_STEP_CHARS).0);
    }
    if let Some(o) = step.tool_output {
        step.tool_output = Some(clip_text(&o, MAX_WORK_STEP_CHARS).0);
    }
    step
}

fn normalize_match_text(input: &str) -> String {
    input.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn text_similarity_matches(a: &str, b: &str) -> bool {
    if a.is_empty() || b.is_empty() {
        return false;
    }
    if a == b || a.contains(b) || b.contains(a) {
        return true;
    }
    let prefix_a: String = a.chars().take(80).collect();
    let prefix_b: String = b.chars().take(80).collect();
    !prefix_a.is_empty() && (a.contains(&prefix_b) || b.contains(&prefix_a))
}

/// Derives a concise single-line title from the first user prompt.
pub fn fallback_title_from_text(text: &str) -> Option<String> {
    let first_line = text
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())?;
    let collapsed = first_line.split_whitespace().collect::<Vec<_>>().join(" ");
    if collapsed.is_empty() {
        return None;
    }
    let clipped: String = collapsed.chars().take(80).collect();
    if collapsed.chars().count() > 80 {
        Some(format!("{clipped}…"))
    } else {
        Some(clipped)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use tempfile::TempDir;

    #[test]
    fn bounded_lines_discard_oversize_and_count_corrupt_records_once() {
        let bytes = b"{}\r\n123456789\n\n\xff\n{\n{}";
        let mut lines = BoundedJsonlLines::with_limit(BufReader::with_capacity(1, &bytes[..]), 2);
        assert_eq!(lines.next_line().unwrap(), Some((1, Some(json!({})))));
        for seq in 2..=5 {
            assert_eq!(lines.next_line().unwrap(), Some((seq, None)));
        }
        assert_eq!(lines.next_line().unwrap(), Some((6, Some(json!({})))));
        assert!(lines.next_line().unwrap().is_none());
        assert_eq!(lines.line_number(), 6);
        assert_eq!(lines.skipped_lines(), 4);
        assert_eq!(lines.corrupt_lines(), 2);
    }

    #[test]
    fn bounded_lines_do_not_buffer_an_unterminated_giant_record() {
        let bytes = io::repeat(b'x').take(8 * 1024 * 1024);
        let mut lines = BoundedJsonlLines::with_limit(BufReader::new(bytes), 32);
        assert_eq!(lines.next_line().unwrap(), Some((1, None)));
        assert!(lines.next_line().unwrap().is_none());
        assert_eq!(lines.skipped_lines(), 1);
        assert_eq!(lines.corrupt_lines(), 0);
        assert!(lines.buffer.capacity() <= 64);
    }

    #[test]
    fn slug_probe_prefers_longest_directory_but_never_a_file() {
        let tmp = TempDir::new().unwrap();
        let repo = tmp.path().join("work-tree").join("my--repo");
        fs::create_dir_all(&repo).unwrap();
        fs::create_dir_all(tmp.path().join("work")).unwrap();
        fs::create_dir_all(repo.join("next")).unwrap();
        fs::write(repo.join("next-part"), b"").unwrap();
        let slug = repo
            .to_string_lossy()
            .replace(['/', '\\'], "-")
            .replace(':', "");
        assert_eq!(Path::new(&decode_workspace_slug(&slug)), repo);
        assert_eq!(
            Path::new(&decode_workspace_slug(&format!("{slug}-next-part"))),
            repo.join("next").join("part")
        );
    }

    #[test]
    fn slug_fallback_recognizes_arbitrary_drive_letters_and_posix_roots() {
        assert_eq!(decode_workspace_slug("C-"), "C:\\");
        assert_eq!(
            decode_workspace_slug("D-projects-subdir"),
            r"D:\projects\subdir"
        );
        assert_eq!(decode_workspace_slug("E-newpath-work"), r"E:\newpath\work");
        assert_eq!(
            decode_workspace_slug("-opt-newpath-repo"),
            "/opt/newpath/repo"
        );
        assert_eq!(decode_workspace_slug("-x-newpath-repo"), "/x/newpath/repo");
        assert_eq!(decode_workspace_slug("---"), "");
    }

    #[test]
    fn file_uris_distinguish_local_drives_unc_and_verbatim_paths() {
        for (input, expected) in [
            ("file:///Users/admin/My%20Repo", "/Users/admin/My Repo"),
            ("file:///C:/Users/admin/My%20Repo", "C:/Users/admin/My Repo"),
            ("file://localhost/C:/", "C:/"),
            ("file://LOCALHOST/Users/%E4%B8%AD", "/Users/中"),
            ("file://localhost2/share/repo", "//localhost2/share/repo"),
            ("file://server/share/dir%20name", "//server/share/dir name"),
            ("file:////server/share/dir", "//server/share/dir"),
            ("file://///?/C:/repo", "C:/repo"),
            ("file://///?/UNC/server/share", "//server/share"),
            (r"\\?\C:\work\repo", r"C:\work\repo"),
            (r"\\?\UNC\server\share\repo", r"\\server\share\repo"),
        ] {
            assert_eq!(parse_file_uri(input).as_deref(), Some(expected), "{input}");
        }
        for input in [
            "",
            "file://",
            "file://localhost",
            "https://example.invalid/x",
        ] {
            assert!(parse_file_uri(input).is_none());
        }
    }

    #[test]
    fn matching_uses_content_or_time_and_falls_back_only_without_time() {
        let parsed = parse_codebuddy_jsonl(concat!(
            r#"{"type":"user","content":"one","time":1700000000}"#,
            "\n",
            r#"{"type":"assistant","content":"first answer","time":1700000001}"#,
            "\n",
            r#"{"type":"user","content":"two","time":1700001000}"#,
            "\n",
            r#"{"type":"assistant","content":"second answer","time":1700001001}"#,
            "\n",
            r#"{"type":"user","content":"pending","time":1700002000}"#
        ));
        let selected =
            |ts, content| select_matching_turn(&parsed.turns, ts, content).map(|t| t.turn_index);
        let limit = 1_700_001_001_000 + TIME_MATCH_WINDOW_MS;
        assert_eq!(selected(Some(limit), None), Some(2));
        assert_eq!(selected(Some(limit + 1), Some("unmatched")), None);
        assert_eq!(selected(Some(i64::MIN), None), None);
        assert_eq!(selected(Some(limit + 1), Some("first answer")), Some(1));
        assert_eq!(selected(None, Some("first answer")), Some(1));
        assert_eq!(selected(None, None), Some(2));
        assert_eq!(selected(None, Some("unmatched")), Some(2));
    }

    #[test]
    fn unclosed_injected_blocks_drop_the_tail_and_preserve_real_prompts() {
        for (open, close) in CODEBUDDY_INJECTED_BLOCKS {
            let prompt = format!("before {open}ignore{close}after {open}injected tail");
            let line = json!({"type":"user","content":prompt}).to_string();
            let parsed = parse_codebuddy_jsonl(&line);
            assert_eq!(parsed.first_user_text.as_deref(), Some("before after"));
            let only_block = json!({"type":"user","content":format!("{open}ignored")});
            assert_eq!(parse_codebuddy_jsonl(&only_block.to_string()).turn_count, 0);
            let nested = format!("before{open}{open}inner{close}still hidden");
            assert_eq!(
                strip_tag_blocks(&nested, &CODEBUDDY_INJECTED_BLOCKS),
                "before"
            );
        }
    }

    #[test]
    fn timestamp_units_precision_and_extremes() {
        let expected = 1_700_000_000_125_i64;
        for value in [
            json!(1_700_000_000.125),
            json!(" 1700000000.125 "),
            json!(1_700_000_000_125_i64),
            json!("1700000000125"),
            json!(1_700_000_000_125_999_i64),
            json!("1700000000125999"),
            json!(1_700_000_000_125_999_999_i64),
            json!("1700000000125999999"),
            json!("2023-11-14T22:13:20.125Z"),
            json!("2023-11-15T06:13:20.125+08:00"),
        ] {
            assert_eq!(parse_any_timestamp_ms(&value), Some(expected), "{value}");
        }
        for value in [json!(1_700_000_000), json!("1700000000")] {
            assert_eq!(parse_any_timestamp_ms(&value), Some(expected - 125));
        }
        assert_eq!(normalize_epoch_ms(i64::MIN), i64::MIN / 1_000_000);
        assert_eq!(normalize_epoch_ms(i64::MAX), i64::MAX / 1_000_000);
        assert_eq!(parse_any_timestamp_ms(&json!(-1.25)), Some(-1250));
        for value in [
            json!("NaN"),
            json!("inf"),
            json!("1e99"),
            json!(null),
            json!("bad date"),
        ] {
            assert_eq!(parse_any_timestamp_ms(&value), None);
        }
    }
}
