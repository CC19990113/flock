//! Read-only Pi Coding Agent (`@earendil-works/pi-coding-agent`) JSONL schema v3 parser
//! shared by [`crate::sessiongraph::PiSessionScanner`], on-demand [`WorkRecordResult`]
//! extraction, and [`crate::runtime::PiRuntimeAdapter`].
//!
//! Strictly read-only support for:
//! - `<sessions_dir>/--<encoded-cwd>--/<iso-timestamp>_<uuid>.jsonl`
//! - Line 1 header: `{"type":"session","version":3,"id":"<uuid>","timestamp":"<iso8601>","cwd":"<abs-path>","parentSession"?:...}`
//! - `session_info`: latest non-empty `name` overrides session title
//! - `message`: `role: "user" | "assistant" | "toolResult"` (`role: "system"` skipped)
//! - Unknown / metadata lines (`model_change`, `thinking_level_change`, `compaction`,
//!   `branch_summary`, `custom`, `label`, `usage`, `custom_message`, etc.) safely ignored.

use crate::layout::{PI_SESSIONGRAPH_SOURCE_ID, validate_session_id};
use crate::session_io::JsonlReader;
use chrono::DateTime;
use flock_sessiongraph::parse::format_tool_result_text;
use flock_sessiongraph::{
    ParseLimits, ParsedEntry, ParsedSession, WorkRecordRequest, WorkRecordResult, WorkRecordStep,
    WorkStepKind,
};
use serde_json::Value;
use std::borrow::Cow;
use std::collections::HashMap;
use std::fs;
use std::io::{self, Read};
use std::path::{Path, PathBuf};

// Callers without a SessionGraph config still receive bounded display text.
pub(crate) const DEFAULT_PARSE_LIMITS: ParseLimits = ParseLimits {
    max_entry_chars: 4_000,
    tool_call_chars: 2_000,
};

const MAX_WORK_STEP_CHARS: usize = 8_000;
const DEFAULT_MAX_WORK_STEPS: usize = 100;
const TIME_MATCH_WINDOW_MS: u64 = 10 * 60 * 1_000;

/// Header parsed from line 1 (`type: "session"`) of a Pi JSONL v3 transcript.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PiSessionHeader {
    pub id: String,
    pub version: Option<u64>,
    pub timestamp: i64,
    pub cwd: String,
    pub parent_session: Option<String>,
}

/// One conversational turn aggregated during single-pass parsing (for WorkRecord extraction).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PiParsedTurn {
    pub turn_index: i64,
    /// Inclusive bounds in physical JSONL lines. Late results can overlap later turns.
    pub start_seq: i64,
    pub end_seq: i64,
    pub start_time: i64,
    pub end_time: i64,
    pub steps: Vec<WorkRecordStep>,
    pub assistant_texts: Vec<String>,
    pub flock_send_contents: Vec<String>,
}

impl PiParsedTurn {
    fn new(turn_index: i64, seq: i64, time: i64) -> Self {
        Self {
            turn_index,
            start_seq: seq,
            end_seq: seq,
            start_time: time,
            end_time: time,
            steps: Vec::new(),
            assistant_texts: Vec::new(),
            flock_send_contents: Vec::new(),
        }
    }

    fn touch_time(&mut self, seq: i64, time: i64) {
        self.start_seq = self.start_seq.min(seq);
        self.end_seq = self.end_seq.max(seq);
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

/// Raw parsed event emitted during single-pass Pi JSONL parsing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PiLogEntryKind {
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
pub struct PiLogEntry {
    pub seq: i64,
    /// Last physical line contributing to an entry, inclusive.
    pub end_seq: i64,
    pub time: i64,
    pub turn: i64,
    pub kind: PiLogEntryKind,
}

/// Complete single-pass parse of a Pi JSONL v3 session log.
#[derive(Debug, Clone, Default)]
pub struct ParsedPiLog {
    pub session_id: Option<String>,
    pub version: Option<u64>,
    pub cwd: String,
    pub parent_session: Option<String>,
    pub title: Option<String>,
    pub created_at: i64,
    pub last_at: i64,
    pub turn_count: i64,
    pub first_user_text: Option<String>,
    pub last_assistant_text: Option<String>,
    pub entries: Vec<PiLogEntry>,
    pub turns: Vec<PiParsedTurn>,
}

/// Compare canonical paths before removing Windows extended-length prefixes.
pub(crate) struct SessionRoot(PathBuf);

impl SessionRoot {
    pub(crate) fn new(root: &Path) -> Option<Self> {
        let root = fs::canonicalize(root).ok()?;
        root.is_dir().then_some(Self(root))
    }

    pub(crate) fn resolve_dir(&self, candidate: &Path) -> Option<PathBuf> {
        let path = fs::canonicalize(candidate).ok()?;
        if path == self.0 || !path.starts_with(&self.0) || !path.is_dir() {
            return None;
        }
        Some(strip_verbatim_path(path))
    }

    pub(crate) fn resolve_file(&self, candidate: &Path) -> Option<PathBuf> {
        let path = fs::canonicalize(candidate).ok()?;
        if path == self.0 || !path.starts_with(&self.0) || !path.is_file() {
            return None;
        }
        Some(strip_verbatim_path(path))
    }
}

fn strip_verbatim_path(path: PathBuf) -> PathBuf {
    use std::ffi::OsString;

    let Some(rest) = path.as_os_str().as_encoded_bytes().strip_prefix(br"\\?\") else {
        return path;
    };
    let (prefix, skip) = if rest
        .get(..4)
        .is_some_and(|s| s.eq_ignore_ascii_case(br"UNC\"))
    {
        (r"\\", 8)
    } else {
        ("", 4)
    };
    let mut clean = OsString::from(prefix);
    if let Some(text) = path.to_str() {
        clean.push(&text[skip..]);
    } else {
        // Only the ASCII prefix is removed. Preserve unpaired Windows UTF-16 units.
        #[cfg(windows)]
        {
            use std::os::windows::ffi::{OsStrExt, OsStringExt};
            let tail: Vec<_> = path.as_os_str().encode_wide().skip(skip).collect();
            clean.push(OsString::from_wide(&tail));
        }
        #[cfg(not(windows))]
        return path;
    }
    clean.into()
}

/// Avoid following a log or intermediate directory symlink outside the session root.
pub(crate) fn is_session_file(session_dir: &Path, file: &Path) -> bool {
    file.is_file()
        && fs::canonicalize(session_dir)
            .is_ok_and(|root| fs::canonicalize(file).is_ok_and(|path| path.starts_with(root)))
}

/// Encodes an absolute workspace path into Pi's session subdirectory name:
/// `--<cwd stripped leading / or \, with /, \, : replaced by ->--`.
///
/// Example: `/Users/admin` -> `--Users-admin--`.
pub fn encode_cwd_dir(cwd: &str) -> String {
    format!(
        "--{}--",
        cwd.trim()
            .trim_start_matches(['/', '\\'])
            .replace(['/', '\\', ':'], "-")
    )
}

/// Best-effort decoding of a Pi `--<encoded-cwd>--` folder name when a JSONL header lacks `cwd`.
///
/// Note: hyphens within original directory names are ambiguous with path separators, so callers
/// should always prefer the `cwd` field from the `session` header when present.
pub fn decode_cwd_dir(dir_name: &str) -> Option<String> {
    let inner = dir_name.strip_prefix("--")?.strip_suffix("--")?;
    if inner.is_empty() {
        return None;
    }
    let bytes = inner.as_bytes();
    if bytes.len() >= 3 && bytes[0].is_ascii_alphabetic() && bytes[1] == b'-' && bytes[2] == b'-' {
        let drive = inner[..1].to_ascii_uppercase();
        let rest = inner[3..].replace('-', "/");
        if rest.is_empty() {
            return Some(format!("{drive}:/"));
        }
        return Some(format!("{drive}:/{rest}"));
    }
    Some(format!("/{}", inner.replace('-', "/")))
}

/// Derives the enclosing directory from a Pi session log path.
pub fn session_dir_from_log_path(log_path: &Path) -> Option<PathBuf> {
    log_path.parent().map(Path::to_path_buf)
}

/// Derives a fallback session ID from a Pi session filename (`<iso-timestamp>_<uuid>.jsonl`).
pub fn pi_fallback_id(log_path: &Path) -> String {
    let Some(stem) = log_path
        .file_stem()
        .and_then(|s| s.to_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
    else {
        return log_path
            .file_stem()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_default();
    };
    if let Some((_, uuid)) = stem.rsplit_once('_')
        && validate_session_id(uuid)
    {
        return uuid.to_owned();
    }
    stem.to_owned()
}

/// Reads the `type: "session"` header from the start of a Pi JSONL v3 file strictly read-only.
pub fn read_pi_session_header(path: &Path) -> Option<PiSessionHeader> {
    let file = fs::File::open(path).ok()?;
    let mut lines = JsonlReader::new(file);
    let (_, raw_line) = lines.next_line().ok()??;
    let record: Value = serde_json::from_str(raw_line.trim()).ok()?;
    if string_field(&record, "type") != Some("session") {
        return None;
    }
    let id = string_field(&record, "id")
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)?;
    let version = record.get("version").and_then(Value::as_u64);
    let timestamp = record
        .get("timestamp")
        .and_then(parse_timestamp_ms)
        .unwrap_or(0);
    let cwd = string_field(&record, "cwd")
        .map(str::trim)
        .unwrap_or("")
        .to_owned();
    let parent_session = string_field(&record, "parentSession")
        .or_else(|| string_field(&record, "parent_session"))
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    Some(PiSessionHeader {
        id,
        version,
        timestamp,
        cwd,
        parent_session,
    })
}

/// Reads and parses a Pi JSONL v3 session file.
pub fn parse_pi_log_file(path: &Path) -> Result<ParsedPiLog, String> {
    fs::File::open(path)
        .and_then(parse_pi_reader)
        .map_err(|e| format!("read {}: {e}", path.display()))
}

/// Parses Pi JSONL v3 content with the same physical line numbering as file input.
pub fn parse_pi_jsonl(text: &str) -> ParsedPiLog {
    parse_pi_reader(text.as_bytes()).expect("reading a byte slice cannot fail")
}

fn parse_pi_reader(input: impl Read) -> io::Result<ParsedPiLog> {
    let mut lines = JsonlReader::new(input);
    let mut parser = LogParser::default();
    let mut first_at: Option<i64> = None;
    while let Some((seq, raw_line)) = lines.next_line()? {
        let trimmed = raw_line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let Ok(record) = serde_json::from_str::<Value>(trimmed) else {
            continue;
        };
        if !record.is_object() {
            continue;
        }
        let time = record_time_ms(&record);
        if let Some(ts) = time {
            first_at = Some(first_at.map_or(ts, |first| first.min(ts)));
            parser.log.last_at = parser.log.last_at.max(ts);
        }
        let event_time = time.unwrap_or(parser.log.last_at);
        parser.record(&record, seq, event_time);
    }
    parser.log.created_at = first_at.unwrap_or(0);
    parser.log.last_at = parser.log.last_at.max(parser.log.created_at);
    parser.log.turn_count = parser.log.turns.len() as i64;
    Ok(parser.log)
}

struct ToolCall {
    name: String,
    turn_index: i64,
}

#[derive(Default)]
struct LogParser {
    log: ParsedPiLog,
    tool_calls: HashMap<String, ToolCall>,
}

impl LogParser {
    fn record(&mut self, record: &Value, seq: i64, time: i64) {
        let kind = string_field(record, "type").unwrap_or("");
        match kind {
            "session" => {
                if self.log.session_id.is_none() {
                    self.log.session_id = string_field(record, "id")
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(str::to_owned);
                }
                if self.log.version.is_none() {
                    self.log.version = record.get("version").and_then(Value::as_u64);
                }
                if self.log.cwd.is_empty()
                    && let Some(dir) = string_field(record, "cwd")
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                {
                    self.log.cwd = dir.to_owned();
                }
                if self.log.parent_session.is_none() {
                    self.log.parent_session = string_field(record, "parentSession")
                        .or_else(|| string_field(record, "parent_session"))
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(str::to_owned);
                }
            }
            "session_info" => {
                // Latest non-empty `name` wins as session title.
                if let Some(name) = string_field(record, "name")
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    self.log.title = Some(name.to_owned());
                }
            }
            "message" => {
                let msg = record
                    .get("message")
                    .filter(|v| v.is_object())
                    .unwrap_or(record);
                self.chat_message(msg, seq, time);
            }
            "model_change"
            | "thinking_level_change"
            | "compaction"
            | "branch_summary"
            | "custom"
            | "label"
            | "usage"
            | "custom_message" => {}
            "" if string_field(record, "role").is_some() => {
                self.chat_message(record, seq, time);
            }
            _ => {}
        }
    }

    fn start_turn(&mut self, text: &str, seq: i64, time: i64) {
        let turn = self.log.turns.len() as i64 + 1;
        self.log.turns.push(PiParsedTurn::new(turn, seq, time));
        self.log
            .first_user_text
            .get_or_insert_with(|| text.to_owned());
        self.log.entries.push(PiLogEntry {
            seq,
            end_seq: seq,
            time,
            turn,
            kind: PiLogEntryKind::User {
                text: text.to_owned(),
            },
        });
    }

    fn chat_message(&mut self, msg: &Value, seq: i64, time: i64) {
        match string_field(msg, "role") {
            Some("system") => {}
            Some("user") => {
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
                self.start_turn(trimmed, seq, time);
            }
            Some("assistant") => {
                self.log.active_turn(seq, time).touch_time(seq, time);
                for key in ["thinking", "reasoning_content", "reasoning"] {
                    if let Some(text) = string_field(msg, key) {
                        self.log
                            .message_content(text, WorkStepKind::Thinking, seq, time);
                    }
                }
                match msg.get("content") {
                    Some(Value::String(text)) => {
                        self.log
                            .message_content(text, WorkStepKind::Text, seq, time);
                    }
                    Some(Value::Array(parts)) => {
                        for part in parts {
                            if is_thinking(part) {
                                if let Some(text) = thinking_text(part) {
                                    self.log.message_content(
                                        text,
                                        WorkStepKind::Thinking,
                                        seq,
                                        time,
                                    );
                                }
                            } else if is_tool_call(part) {
                                self.record_tool_call(part, seq, time);
                            } else if let Some(text) =
                                string_field(part, "text").or_else(|| part.as_str())
                            {
                                self.log
                                    .message_content(text, WorkStepKind::Text, seq, time);
                            }
                        }
                    }
                    _ => {}
                }
                if let Some(calls) = msg.get("tool_calls").and_then(Value::as_array) {
                    for call in calls {
                        self.record_tool_call(call, seq, time);
                    }
                }
            }
            Some("toolResult") | Some("tool") | Some("tool_result") => {
                self.record_tool_result(msg, seq, time);
            }
            _ => {}
        }
    }

    fn record_tool_call(&mut self, event: &Value, seq: i64, time: i64) {
        let tc = event
            .get("tool_call")
            .or_else(|| event.get("call"))
            .filter(|v| v.is_object())
            .unwrap_or(event);
        let call_id = tool_call_id(tc, event);
        let func = tc.get("function").filter(|v| v.is_object());
        let name = func
            .and_then(|f| string_field(f, "name"))
            .or_else(|| string_field(tc, "name"))
            .or_else(|| string_field(tc, "toolName"))
            .or_else(|| string_field(tc, "tool_name"))
            .unwrap_or("tool")
            .to_owned();
        let turn = self.log.active_turn(seq, time);
        if let Some(ref cid) = call_id {
            // Replayed assistant messages must not change the original owner.
            let std::collections::hash_map::Entry::Vacant(slot) =
                self.tool_calls.entry(cid.clone())
            else {
                return;
            };
            slot.insert(ToolCall {
                name: name.clone(),
                turn_index: turn.turn_index,
            });
        }
        let input = func
            .and_then(|f| f.get("arguments"))
            .or_else(|| tc.get("arguments"))
            .or_else(|| tc.get("input"));
        let args = argument_text(input);
        if name.to_ascii_lowercase().contains("flock_send")
            && let Some(content) = extract_flock_send_content(input)
        {
            turn.flock_send_contents.push(content);
        }
        let text = if args.is_empty() {
            name.clone()
        } else {
            format!("{name} {args}")
        };
        turn.touch_time(seq, time);
        turn.steps.push(WorkRecordStep {
            seq,
            time,
            kind: WorkStepKind::ToolCall,
            text: None,
            call_id,
            tool_name: Some(name),
            tool_input: (!args.trim().is_empty()).then_some(args),
            tool_output: None,
            is_error: None,
        });
        if !text.trim().is_empty() {
            let turn = turn.turn_index;
            self.log.entries.push(PiLogEntry {
                seq,
                end_seq: seq,
                time,
                turn,
                kind: PiLogEntryKind::Tool { text },
            });
        }
    }

    fn record_tool_result(&mut self, event: &Value, seq: i64, time: i64) {
        let inner = event.get("result").filter(|v| v.is_object());
        let field = |key: &str| inner.and_then(|v| v.get(key)).or_else(|| event.get(key));
        let call_id = tool_call_id(inner.unwrap_or(event), event);
        let call = call_id.as_ref().and_then(|id| self.tool_calls.get(id));
        let tool_name = ["toolName", "tool_name", "name"]
            .into_iter()
            .find_map(|key| {
                field(key)
                    .and_then(Value::as_str)
                    .filter(|s| !s.trim().is_empty())
            })
            .map(str::to_owned)
            .or_else(|| call.map(|c| c.name.clone()));
        let is_error = tool_result_error(event);
        let output = ["content", "output", "return_value"]
            .into_iter()
            .filter_map(field)
            .chain(inner.unwrap_or(event).get("result"))
            .chain(["text", "message"].into_iter().filter_map(field))
            .map(extract_content_text)
            .find(|s| !s.trim().is_empty())
            .or_else(|| {
                if is_error != Some(true) {
                    return None;
                }
                [
                    "error",
                    "status",
                    "exit_code",
                    "exitCode",
                    "returncode",
                    "is_error",
                    "isError",
                ]
                .into_iter()
                .find_map(|key| {
                    let value = field(key)?;
                    let text = extract_content_text(value);
                    (!text.trim().is_empty()).then(|| format!("{key}: {text}"))
                })
            });

        // Never move the active turn backward when a result arrives late.
        let turn = match call {
            Some(owner) => &mut self.log.turns[(owner.turn_index - 1) as usize],
            None => self.log.active_turn(seq, time),
        };
        turn.touch_time(seq, time);
        turn.steps.push(WorkRecordStep {
            seq,
            time,
            kind: WorkStepKind::ToolResult,
            text: None,
            call_id,
            tool_name: tool_name.clone(),
            tool_input: None,
            tool_output: output.clone(),
            is_error,
        });
        if let Some(output) = output {
            let turn = turn.turn_index;
            self.log.entries.push(PiLogEntry {
                seq,
                end_seq: seq,
                time,
                turn,
                kind: PiLogEntryKind::ToolResult {
                    tool_name,
                    output,
                    is_error,
                },
            });
        }
    }
}

fn tool_call_id(payload: &Value, event: &Value) -> Option<String> {
    ["toolCallId", "tool_call_id", "call_id", "id"]
        .into_iter()
        .find_map(|key| {
            [payload, event].into_iter().find_map(|obj| {
                string_field(obj, key)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
            })
        })
        .map(str::to_owned)
}

fn tool_result_error(event: &Value) -> Option<bool> {
    let mut explicit = None;
    let result = event.get("result");
    for obj in [
        Some(event),
        result,
        event.get("return_value"),
        result.and_then(|v| v.get("return_value")),
    ]
    .into_iter()
    .flatten()
    {
        for key in ["isError", "is_error"] {
            if let Some(flag) = obj.get(key).and_then(Value::as_bool) {
                if flag {
                    return Some(true);
                }
                explicit = Some(false);
            }
        }
        if let Some(status) = string_field(obj, "status").map(str::trim)
            && (status.eq_ignore_ascii_case("error") || status.eq_ignore_ascii_case("failed"))
        {
            return Some(true);
        }
        if obj.get("error").is_some_and(|value| match value {
            Value::Null => false,
            Value::Bool(b) => *b,
            Value::Number(n) => n.as_f64() != Some(0.0),
            Value::String(s) => !s.trim().is_empty(),
            Value::Array(a) => !a.is_empty(),
            Value::Object(o) => !o.is_empty(),
        }) {
            return Some(true);
        }
        for key in ["exit_code", "exitCode", "returncode"] {
            if let Some(code) = obj.get(key).and_then(|v| {
                v.as_f64()
                    .or_else(|| v.as_str()?.trim().parse::<i64>().ok().map(|n| n as f64))
            }) {
                if code != 0.0 {
                    return Some(true);
                }
                explicit = Some(false);
            }
        }
    }
    explicit
}

fn is_thinking(part: &Value) -> bool {
    matches!(
        string_field(part, "type"),
        Some("thinking" | "think" | "reasoning")
    )
}

fn is_tool_call(part: &Value) -> bool {
    matches!(
        string_field(part, "type"),
        Some("toolCall" | "tool_call" | "tool_use" | "function_call")
    )
}

fn thinking_text(part: &Value) -> Option<&str> {
    ["thinking", "think", "text", "reasoning"]
        .into_iter()
        .find_map(|key| string_field(part, key))
}

impl ParsedPiLog {
    fn active_turn(&mut self, seq: i64, time: i64) -> &mut PiParsedTurn {
        if self.turns.is_empty() {
            self.turns.push(PiParsedTurn::new(1, seq, time));
        }
        self.turns.last_mut().expect("turns non-empty")
    }

    fn message_content(&mut self, text: &str, kind: WorkStepKind, seq: i64, time: i64) {
        let trimmed = text.trim();
        if trimmed.is_empty() {
            return;
        }
        let turn = self.active_turn(seq, time);
        if turn
            .steps
            .iter()
            .any(|step| step.kind == kind && step.text.as_deref().map(str::trim) == Some(trimmed))
        {
            return;
        }
        let stored = if kind == WorkStepKind::Text {
            trimmed.to_owned()
        } else {
            text.to_owned()
        };
        turn.touch_time(seq, time);
        let assistant = kind == WorkStepKind::Text;
        turn.steps.push(WorkRecordStep {
            seq,
            time,
            kind,
            text: Some(stored.clone()),
            call_id: None,
            tool_name: None,
            tool_input: None,
            tool_output: None,
            is_error: None,
        });
        if assistant {
            turn.assistant_texts.push(stored.clone());
            let turn_idx = turn.turn_index;
            self.last_assistant_text = Some(stored.clone());
            self.entries.push(PiLogEntry {
                seq,
                end_seq: seq,
                time,
                turn: turn_idx,
                kind: PiLogEntryKind::Assistant { text: stored },
            });
        }
    }
}

/// Converts [`ParsedPiLog`] into a normalized SessionGraph [`ParsedSession`].
pub fn to_parsed_session(
    parsed: &ParsedPiLog,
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
        .filter(|t| !t.trim().is_empty())
        .or(title_fallback);
    let mut entries = Vec::with_capacity(parsed.entries.len() + 1);
    for e in &parsed.entries {
        match &e.kind {
            PiLogEntryKind::User { text } => {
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
            PiLogEntryKind::Assistant { text } => {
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
            PiLogEntryKind::Tool { text } => {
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
            PiLogEntryKind::ToolResult {
                tool_name,
                output,
                is_error,
            } => {
                let text = format_tool_result_text(tool_name.as_deref(), None, *is_error, output);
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

    let title = push_title_entry(
        &mut entries,
        title,
        parsed.first_user_text.as_deref(),
        last_at,
        limits,
    );

    ParsedSession {
        id,
        cwd,
        created_at,
        last_at,
        title,
        parent_session: parsed.parent_session.clone(),
        origin: Some(PI_SESSIONGRAPH_SOURCE_ID.to_owned()),
        agent_preset: None,
        turns: parsed.turn_count,
        entries,
    }
}

/// Extracts a per-turn [`WorkRecordResult`] directly from a Pi JSONL v3 session log.
pub fn extract_work_record_from_pi_log(
    source_path: &Path,
    req: &WorkRecordRequest,
) -> flock_sessiongraph::Result<Option<WorkRecordResult>> {
    let parsed = match parse_pi_log_file(source_path) {
        Ok(p) => p,
        Err(reason) => {
            return Ok(Some(WorkRecordResult {
                available: false,
                source: Some(PI_SESSIONGRAPH_SOURCE_ID.to_owned()),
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
            source: Some(PI_SESSIONGRAPH_SOURCE_ID.to_owned()),
            session_id: Some(req.session_id.clone()),
            turn: None,
            steps: Vec::new(),
            note: Some("No model work steps recorded in Pi log".to_owned()),
        }));
    }

    let target_ms = req.target_time_ms.map(normalize_epoch_ms);
    let max_steps = req.max_steps.unwrap_or(DEFAULT_MAX_WORK_STEPS).max(1);
    let selected = select_matching_turn(&parsed.turns, target_ms, req.message_content.as_deref());

    let Some(turn) = selected else {
        return Ok(Some(WorkRecordResult {
            available: false,
            source: Some(PI_SESSIONGRAPH_SOURCE_ID.to_owned()),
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
        source: Some(PI_SESSIONGRAPH_SOURCE_ID.to_owned()),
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
    turns: &'a [PiParsedTurn],
    target_ms: Option<i64>,
    message_content: Option<&str>,
) -> Option<&'a PiParsedTurn> {
    let content_needle = message_content
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(normalize_match_text);

    let mut best: Option<(&PiParsedTurn, i64, u64)> = None;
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
                    u64::MAX / 4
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

        if content_score == 0 && target_ms.is_some() && time_distance > TIME_MATCH_WINDOW_MS {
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
    let first_line = text.lines().map(str::trim).find(|l| !l.is_empty())?;
    let mut words = first_line.split_whitespace();
    let first = words.next()?;
    Some(
        first
            .chars()
            .chain(words.flat_map(|word| std::iter::once(' ').chain(word.chars())))
            .take(80)
            .collect(),
    )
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
    if let Some(msg) = record.get("message")
        && let Some(ms) = record_time_ms(msg)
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
                    } else if string_field(item, "type") == Some("image") {
                        None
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

pub(crate) fn push_title_entry(
    entries: &mut Vec<ParsedEntry>,
    title: Option<&str>,
    prompt: Option<&str>,
    time: i64,
    limits: &ParseLimits,
) -> Option<String> {
    let title = title
        .map(str::trim)
        .filter(|t| !t.is_empty())
        .map(Cow::Borrowed)
        .or_else(|| prompt.and_then(fallback_title_from_text).map(Cow::Owned))?;
    let (text, clipped) = clip_utf16(&title, limits.max_entry_chars);
    entries.push(ParsedEntry {
        seq: 0,
        time,
        turn: None,
        kind: "title",
        text: text.clone(),
        clipped,
    });
    Some(text)
}

pub(crate) fn push_entry(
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

pub(crate) fn display_text(text: &str) -> String {
    clip_utf16(text, DEFAULT_PARSE_LIMITS.max_entry_chars).0
}

pub(crate) fn clip_utf16(s: &str, max_units: usize) -> (String, bool) {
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

#[cfg(test)]
mod path_tests {
    use super::*;

    #[cfg(windows)]
    #[test]
    fn strip_verbatim_unc_preserves_non_unicode_components() {
        use std::ffi::OsString;
        use std::os::windows::ffi::OsStringExt;

        let tail = OsString::from_wide(&[0xd800]);
        let raw = Path::new(r"\\?\UNC\srv\share").join(&tail);
        let expected = Path::new(r"\\srv\share").join(tail);
        assert_eq!(strip_verbatim_path(raw), expected);
    }

    #[test]
    fn strip_canonical_windows_prefixes_without_losing_the_share() {
        for (raw, expected) in [
            (r"\\?\C:\folder\中文", r"C:\folder\中文"),
            (r"\\?\UNC\server\share\dir", r"\\server\share\dir"),
            (r"\\server\share\dir", r"\\server\share\dir"),
            ("/home/用户", "/home/用户"),
        ] {
            assert_eq!(
                strip_verbatim_path(PathBuf::from(raw)),
                PathBuf::from(expected)
            );
        }
    }
}
