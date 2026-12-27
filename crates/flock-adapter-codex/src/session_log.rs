//! Unified OpenAI Codex rollout log parser shared by [`crate::sessiongraph::CodexSessionScanner`],
//! on-demand [`WorkRecordResult`] extraction, and [`crate::runtime::CodexRuntimeAdapter`].
//!
//! Plain and multi-frame zstd inputs share the same strict physical-line decoder.

mod tool_result;

use crate::layout::{CHATGPT_PEER_ID, is_absolute_workspace};
use chrono::DateTime;
use flock_sessiongraph::parse::format_tool_result_text;
use flock_sessiongraph::{
    ParseLimits, ParsedEntry, ParsedSession, WorkRecordRequest, WorkRecordResult, WorkRecordStep,
    WorkStepKind,
};
use serde::Deserialize;
use serde_json::{Value, value::RawValue};
use std::collections::{HashMap, HashSet};
use std::fs;
use std::io::{self, BufRead, BufReader, Read};
use std::path::Path;

const MAX_WORK_STEP_CHARS: usize = 8_000;
const DEFAULT_MAX_WORK_STEPS: usize = 100;
const MAX_DECOMPRESSED_BYTES: u64 = 64 * 1024 * 1024;
const TIME_MATCH_WINDOW_MS: u64 = 10 * 60 * 1_000;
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
    let stem = rollout_stem(&name);
    trailing_uuid(stem).unwrap_or(stem).to_owned()
}

pub(super) fn rollout_stem(name: &str) -> &str {
    name.strip_suffix(".jsonl.zst")
        .or_else(|| name.strip_suffix(".jsonl"))
        .unwrap_or(name)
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
        if !tail
            .get(at..end)?
            .bytes()
            .all(|byte| byte.is_ascii_hexdigit())
        {
            return None;
        }
        at = end;
    }
    Some(tail)
}

// Consume the BOM opportunity before discarding a corrupt first line.
// Keep physical line numbers for records without an explicit ordinal.
fn visit_lines(
    mut reader: impl BufRead,
    mut visit: impl FnMut(i64, &str) -> bool,
) -> io::Result<()> {
    let mut bytes = Vec::new();
    let mut first = true;
    let mut seq = 0;
    loop {
        bytes.clear();
        if reader.read_until(b'\n', &mut bytes)? == 0 {
            break;
        }
        seq += 1;
        let Ok(line) = std::str::from_utf8(&bytes) else {
            first = false;
            continue;
        };
        let mut line = line.trim();
        if line.is_empty() {
            continue;
        }
        if first {
            first = false;
            line = line.strip_prefix('\u{feff}').unwrap_or(line).trim_start();
        }
        if !visit(seq, line) {
            break;
        }
    }
    Ok(())
}

/// Read titles without losing earlier records when the last write was interrupted.
pub fn read_codex_titles(codex_root: &Path) -> HashMap<String, String> {
    let mut titles = HashMap::new();
    if let Ok(file) = fs::File::open(codex_root.join("session_index.jsonl")) {
        let _ = visit_lines(BufReader::new(file), |_, line| {
            if let Ok(record) = serde_json::from_str::<Value>(line)
                && let Some(id) = nonempty(&record, "id")
                && let Some(title) = nonempty(&record, "thread_name")
            {
                titles.insert(id.to_owned(), title.to_owned());
            }
            true
        });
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
    /// Native Codex ID for CLI resume. SessionGraph uses index_id for delegated sessions.
    pub session_id: Option<String>,
    pub parent_session: Option<String>,
    pub origin: Option<String>,
    pub agent_preset: Option<String>,
    pub agent_id: Option<String>,
    pub agent_nickname: Option<String>,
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

fn nonempty<'a>(v: &'a Value, field: &str) -> Option<&'a str> {
    string_field(v, field)
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

impl ParsedCodexLog {
    fn set_identity(&mut self, meta: &Value) {
        self.session_id = nonempty(meta, "session_id")
            .or_else(|| nonempty(meta, "id"))
            .map(str::to_owned);
        self.originator = nonempty(meta, "originator").map(str::to_owned);
        let source = &meta["source"];
        let sub = &source["subagent"];
        let spawn = &sub["thread_spawn"];
        let field = |key: &str| {
            [spawn, sub, meta, source]
                .into_iter()
                .find_map(|v| nonempty(v, key))
        };
        let parent = field("parent_thread_id")
            .or_else(|| field("parent_session_id"))
            .or_else(|| field("parent_session"))
            .or_else(|| field("parent_id"));
        let fork = field("forked_from_id");
        self.parent_session = parent.or(fork).map(str::to_owned);
        self.agent_id = field("agent_id")
            .or_else(|| nonempty(spawn, "thread_id"))
            .or_else(|| nonempty(spawn, "session_id"))
            .map(str::to_owned);
        self.agent_nickname = field("agent_nickname").map(str::to_owned);
        self.agent_preset = field("agent_role")
            .or_else(|| field("agent_preset"))
            .or_else(|| field("agent_nickname"))
            .map(str::to_owned);
        self.origin = if !sub.is_null()
            || source.as_str() == Some("subagent")
            || (parent.is_some() && fork.is_none())
        {
            Some("subagent".into())
        } else if fork.is_some() {
            Some("fork".into())
        } else {
            None
        };
    }

    pub(super) fn index_id(&self, fallback: &str) -> String {
        let native = self
            .session_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let Some(parent) = self.parent_session.as_deref() else {
            return native.unwrap_or(fallback).to_owned();
        };
        let kind = self.origin.as_deref().unwrap_or("subagent");
        let agent = self
            .agent_id
            .as_deref()
            .or(native.filter(|id| *id != parent))
            .or(self.agent_nickname.as_deref())
            .unwrap_or(fallback);
        format!("{parent}:{kind}:{agent}")
    }
}

#[derive(Deserialize)]
struct Record<'a> {
    #[serde(rename = "type")]
    kind: String,
    timestamp: Option<String>,
    ordinal: Option<i64>,
    #[serde(borrow)]
    payload: &'a RawValue,
}

// The default zstd reader continues across frame boundaries. Apply one budget
// to the entire decoded stream, including lines skipped by the JSON parser.
fn visit_zstd(
    reader: impl BufRead,
    max_bytes: u64,
    visit: impl FnMut(i64, &str) -> bool,
) -> io::Result<()> {
    let mut decoder = zstd::stream::read::Decoder::with_buffer(reader)?;
    decoder.window_log_max(MAX_DECOMPRESSED_BYTES.ilog2())?;
    let mut limited = decoder.take(max_bytes + 1);
    visit_lines(BufReader::new(&mut limited), visit)?;
    if limited.limit() == 0 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("Codex rollout exceeds decompression limit of {max_bytes} bytes"),
        ));
    }
    Ok(())
}

fn visit_file(path: &Path, visit: impl FnMut(i64, &str) -> bool) -> io::Result<()> {
    let mut reader = BufReader::new(fs::File::open(path)?);
    let header = reader.fill_buf()?;
    if matches!(
        path.extension().and_then(|e| e.to_str()),
        Some("zst" | "zstd")
    ) || header.starts_with(&ZSTD_MAGIC)
        || matches!(header, [0x50..=0x5f, 0x2a, 0x4d, 0x18, ..])
    {
        visit_zstd(reader, MAX_DECOMPRESSED_BYTES, visit)
    } else {
        visit_lines(reader, visit)
    }
}

/// Stop at the metadata header when locating a session without indexing its history.
pub(super) fn read_identity(path: &Path) -> Option<ParsedCodexLog> {
    let mut identity = None;
    visit_file(path, |_, line| {
        if let Ok(record) = serde_json::from_str::<Record>(line)
            && record.kind == "session_meta"
            && let Ok(meta) = serde_json::from_str::<Value>(record.payload.get())
            && meta.is_object()
        {
            let mut log = ParsedCodexLog::default();
            log.set_identity(&meta);
            identity = Some(log);
            return false;
        }
        true
    })
    .ok()?;
    identity
}

/// Reads and parses a plain or zstd-compressed Codex rollout.
pub fn parse_codex_log_file(path: &Path) -> Result<ParsedCodexLog, String> {
    let mut parser = RolloutParser::default();
    visit_file(path, |seq, line| parser.line(seq, line))
        .map_err(|e| format!("read {}: {e}", path.display()))?;
    Ok(parser.finish())
}

/// Parses raw bytes, validating each physical line independently.
pub fn parse_codex_log_bytes(
    buffer: &[u8],
    is_plain_jsonl: bool,
) -> Result<ParsedCodexLog, String> {
    let mut parser = RolloutParser::default();
    let visit = |seq, line: &str| parser.line(seq, line);
    if is_plain_jsonl {
        visit_lines(buffer, visit)
    } else {
        visit_zstd(buffer, MAX_DECOMPRESSED_BYTES, visit)
    }
    .map_err(|e| e.to_string())?;
    Ok(parser.finish())
}

/// Parses decompressed Codex rollout JSONL text in a single pass.
pub fn parse_codex_jsonl(text: &str) -> ParsedCodexLog {
    parse_codex_log_bytes(text.as_bytes(), true).expect("reading a byte slice cannot fail")
}

#[derive(Default)]
struct TurnState {
    id: Option<String>,
    started: bool,
    closed: bool,
    // Track the two representations of one user message, in either order.
    user: Option<(usize, Option<bool>)>,
    last_assistant_was_event: bool,
}

#[derive(Default)]
struct RolloutParser {
    log: ParsedCodexLog,
    first_at: Option<i64>,
    state: TurnState,
    // Coordinates of the initiating step retain its name and failure state
    // without copying either into another per-call record.
    calls: HashMap<String, (usize, usize)>,
    completed: HashSet<String>,
}

#[derive(Clone, Copy)]
struct Stamp {
    seq: i64,
    time: i64,
}

impl Stamp {
    fn step(self, kind: WorkStepKind) -> WorkRecordStep {
        WorkRecordStep {
            seq: self.seq,
            time: self.time,
            kind,
            text: None,
            call_id: None,
            tool_name: None,
            tool_input: None,
            tool_output: None,
            is_error: None,
        }
    }

    fn entry(self, turn: usize, kind: CodexLogEntryKind) -> CodexLogEntry {
        CodexLogEntry {
            seq: self.seq,
            time: self.time,
            turn: turn as i64 + 1,
            kind,
        }
    }
}

impl RolloutParser {
    fn finish(mut self) -> ParsedCodexLog {
        if self.log.created_at == 0 {
            self.log.created_at = self.first_at.unwrap_or_default();
        }
        self.log.last_at = self.log.last_at.max(self.log.created_at);
        self.log.turn_count = self.log.turns.len() as i64;
        self.log
    }

    fn line(&mut self, seq: i64, line: &str) -> bool {
        if let Ok(record) = serde_json::from_str::<Record>(line) {
            self.record(seq, record);
        }
        true
    }

    fn record(&mut self, seq: i64, record: Record<'_>) {
        let time = record.timestamp.as_deref().and_then(parse_time);
        if let Some(t) = time {
            self.first_at = Some(self.first_at.map_or(t, |first| first.min(t)));
            self.log.last_at = self.log.last_at.max(t);
        }
        let stamp = Stamp {
            seq: record.ordinal.unwrap_or(seq),
            time: time.unwrap_or(self.log.last_at),
        };
        let raw = record.payload.get();
        // Route results before constructing a Value: media data must stay borrowed.
        if record.kind == "response_item"
            && let Some(result) = tool_result::parse(raw)
        {
            self.result(stamp, result);
            return;
        }
        let Ok(p) = serde_json::from_str::<Value>(raw) else {
            return;
        };
        let turn_id = nonempty(&p, "turn_id");
        match record.kind.as_str() {
            "session_meta" | "turn_context" => {
                if let Some(cwd) = nonempty(&p, "cwd").filter(|s| is_absolute_workspace(s)) {
                    self.log.cwd = cwd.to_owned();
                }
                if record.kind == "session_meta" && p.is_object() {
                    self.log.set_identity(&p);
                    self.log.created_at = time_field(&p).unwrap_or_default();
                } else if turn_id.is_some() {
                    self.turn(stamp, turn_id, self.state.closed);
                }
            }
            "event_msg" => self.event(stamp, &p),
            "response_item" => self.response(stamp, &p),
            _ => {}
        }
    }

    fn turn(&mut self, stamp: Stamp, id: Option<&str>, boundary: bool) -> usize {
        let changed = id.is_some() && self.state.id.is_some() && self.state.id.as_deref() != id;
        if self.log.turns.is_empty() || changed || boundary {
            self.state = TurnState::default();
            self.log.turns.push(CodexParsedTurn::new(
                self.log.turns.len() as i64 + 1,
                stamp.time,
            ));
        }
        if let Some(id) = id {
            self.state.id = Some(id.to_owned());
        }
        let idx = self.log.turns.len() - 1;
        self.log.turns[idx].touch_time(stamp.time);
        idx
    }

    fn event(&mut self, stamp: Stamp, p: &Value) {
        let id = nonempty(p, "turn_id");
        let kind = string_field(p, "type").unwrap_or_default();
        match kind {
            "task_started" | "turn_started" => {
                let repeated = id.is_some() && self.state.id.as_deref() == id;
                let boundary = self.state.closed
                    || (!repeated
                        && (self.state.started
                            || self
                                .log
                                .turns
                                .last()
                                .is_some_and(|turn| !turn.steps.is_empty())));
                self.turn(stamp, id, boundary);
                self.state.started = true;
            }
            "task_complete" | "turn_complete" => {
                self.turn(stamp, id, false);
                if let Some(text) = nonempty(p, "last_agent_message") {
                    self.message(stamp, id, "assistant", text.to_owned(), true);
                }
                self.state.closed = true;
            }
            "turn_aborted" | "error" | "turn_error" => {
                let idx = self.turn(stamp, id, false);
                let message = nonempty(p, "message")
                    .or_else(|| nonempty(p, "reason"))
                    .or_else(|| nonempty(p, "error"))
                    .or_else(|| nonempty(&p["error"], "message"))
                    .unwrap_or(kind);
                let mut step = stamp.step(WorkStepKind::Text);
                step.is_error = Some(true);
                step.text = Some(message.to_owned());
                self.log.turns[idx].steps.push(step);
                if kind == "turn_aborted" {
                    self.state.closed = true;
                }
            }
            "user_message" | "agent_message" => {
                if let Some(text) = nonempty(p, "message") {
                    let role = if kind == "user_message" {
                        "user"
                    } else {
                        "assistant"
                    };
                    self.message(stamp, id, role, text.to_owned(), true);
                }
            }
            _ => {}
        }
    }

    fn message(&mut self, stamp: Stamp, id: Option<&str>, role: &str, text: String, event: bool) {
        let same_turn = id.is_none() || self.state.id.is_none() || self.state.id.as_deref() == id;
        if role == "user" {
            let text = strip_tag_blocks(&text, &INJECTED_BLOCKS);
            if text.is_empty() {
                return;
            }
            let has_steps = self.log.turns.last().is_some_and(|t| !t.steps.is_empty());
            if same_turn
                && !self.state.closed
                && !has_steps
                && let Some((idx, source)) = &mut self.state.user
                && *source == Some(!event)
                && let CodexLogEntryKind::User { text: previous } = &self.log.entries[*idx].kind
                && *previous == text
            {
                *source = None;
                return;
            }
            let boundary =
                self.state.closed || (id.is_none() && (self.state.user.is_some() || has_steps));
            let idx = self.turn(stamp, id, boundary);
            self.state.user = Some((self.log.entries.len(), Some(event)));
            self.log.first_user_text.get_or_insert_with(|| text.clone());
            self.log
                .entries
                .push(stamp.entry(idx, CodexLogEntryKind::User { text }));
        } else if role == "assistant" && !text.trim().is_empty() {
            let idx = self.turn(stamp, id, false);
            let turn = &mut self.log.turns[idx];
            // A completion event can echo the last message. Preserve repeated
            // response items, which may legitimately carry identical text.
            if (event || self.state.last_assistant_was_event)
                && turn
                    .assistant_texts
                    .last()
                    .is_some_and(|t| t.trim() == text.trim())
            {
                self.state.last_assistant_was_event = event && self.state.last_assistant_was_event;
                return;
            }
            self.state.last_assistant_was_event = event;
            self.log.last_assistant_text = Some(text.clone());
            turn.assistant_texts.push(text.clone());
            let mut step = stamp.step(WorkStepKind::Text);
            step.text = Some(text.clone());
            turn.steps.push(step);
            self.log
                .entries
                .push(stamp.entry(idx, CodexLogEntryKind::Assistant { text }));
        }
    }

    fn response(&mut self, stamp: Stamp, p: &Value) {
        let kind = string_field(p, "type").unwrap_or_default();
        let id = nonempty(p, "turn_id");
        match kind {
            "message" => self.message(
                stamp,
                id,
                string_field(p, "role").unwrap_or_default(),
                message_text(p.get("content")),
                false,
            ),
            "reasoning" => {
                let thinking = extract_codex_reasoning(p);
                if !thinking.trim().is_empty() {
                    let idx = self.turn(stamp, id, self.state.closed);
                    let mut step = stamp.step(WorkStepKind::Thinking);
                    step.text = Some(thinking);
                    self.log.turns[idx].steps.push(step);
                }
            }
            "function_call" | "custom_tool_call" | "local_shell_call" | "web_search_call" => {
                let idx = self.turn(stamp, id, self.state.closed);
                let turn = &mut self.log.turns[idx];
                let action = &p["action"];
                let (name, input) = match kind {
                    "web_search_call" => (
                        "web_search",
                        nonempty(action, "query")
                            .map(str::to_owned)
                            .unwrap_or_else(|| string_list(action.get("queries")).join(" ")),
                    ),
                    "local_shell_call" => {
                        let command = action
                            .get("command")
                            .or_else(|| p.get("command"))
                            .or_else(|| p.get("action"));
                        let input = if command.is_some_and(Value::is_array) {
                            string_list(command).join(" ")
                        } else {
                            argument_text(command)
                        };
                        ("local_shell", input)
                    }
                    _ => {
                        let name = nonempty(p, "name").unwrap_or("tool");
                        let args = p.get(if kind == "function_call" {
                            "arguments"
                        } else {
                            "input"
                        });
                        if name.contains("flock_send")
                            && let Some(content) = extract_flock_send_content(args)
                        {
                            turn.flock_send_contents.push(content);
                        }
                        (name, argument_text(args))
                    }
                };
                let mut step = stamp.step(WorkStepKind::ToolCall);
                step.call_id = nonempty(p, "call_id")
                    .or_else(|| nonempty(p, "id"))
                    .map(str::to_owned);
                if let Some(cid) = &step.call_id {
                    self.calls.insert(cid.clone(), (idx, turn.steps.len()));
                }
                step.tool_name = Some(name.to_owned());
                step.tool_input = (!input.trim().is_empty()).then_some(input);
                step.is_error = tool_result::failed(p).then_some(true);
                let text = call_text(name, step.tool_input.as_deref());
                self.log
                    .entries
                    .push(stamp.entry(idx, CodexLogEntryKind::Tool { text }));
                turn.steps.push(step);
            }
            _ => {}
        }
    }

    fn result(&mut self, stamp: Stamp, mut result: tool_result::Output) {
        let origin = result
            .call_id
            .as_ref()
            .and_then(|id| self.calls.get(id))
            .copied();
        if let Some((idx, step)) = origin {
            let call = &self.log.turns[idx].steps[step];
            result.name.clone_from(&call.tool_name);
            if call.is_error == Some(true) {
                result.is_error = Some(true);
            }
        }
        if result.text.trim().is_empty() {
            if result.is_error != Some(true) {
                return;
            }
            result.text = "[tool error]".into();
        }
        if let Some(id) = &result.call_id
            && !self.completed.insert(id.clone())
        {
            return;
        }
        let idx = match origin {
            Some((idx, _)) => idx,
            None => self.turn(stamp, result.turn_id.as_deref(), false),
        };
        let turn = &mut self.log.turns[idx];
        turn.touch_time(stamp.time);
        let mut step = stamp.step(WorkStepKind::ToolResult);
        step.tool_name = result.name.clone();
        step.tool_output = Some(result.text.clone());
        step.is_error = result.is_error;
        step.call_id = result.call_id;
        turn.steps.push(step);
        self.log.entries.push(stamp.entry(
            idx,
            CodexLogEntryKind::ToolResult {
                tool_name: result.name,
                output: result.text,
                is_error: result.is_error,
            },
        ));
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
    let id = parsed.index_id(fallback_id);

    let created_at = if parsed.created_at > 0 {
        parsed.created_at
    } else {
        mtime_ms.max(0)
    };
    let last_at = parsed.last_at.max(created_at).max(mtime_ms.max(0));

    let cwd = [parsed.cwd.as_str(), workspace_fallback]
        .into_iter()
        .map(str::trim)
        .find(|s| is_absolute_workspace(s))
        .unwrap_or_default()
        .to_owned();

    let title = titles
        .get(&id)
        .or_else(|| {
            parsed
                .session_id
                .as_ref()
                .filter(|native| Some(*native) != parsed.parent_session.as_ref())
                .and_then(|native| titles.get(native))
        })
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
                let text = if *is_error == Some(true) && output == "[tool error]" {
                    output.clone()
                } else {
                    format_tool_result_text(tool_name.as_deref(), None, *is_error, output)
                };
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
        parent_session: parsed.parent_session.clone(),
        origin: parsed
            .origin
            .clone()
            .or_else(|| parsed.originator.clone())
            .or_else(|| Some(CHATGPT_PEER_ID.to_owned())),
        agent_preset: parsed.agent_preset.clone(),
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

    let mut best: Option<(&CodexParsedTurn, i64, u64)> = None;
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

        if content_score == 0 && target_ms.is_some() && time_distance > TIME_MATCH_WINDOW_MS {
            continue;
        }

        // With an explicit timestamp prefer the nearest eligible turn.
        // Otherwise rank by content. Iteration order resolves ties in favor
        // of the most recent nonempty turn in either case.
        let is_better = match best {
            None => true,
            Some((_, _, best_dist)) if target_ms.is_some() => time_distance <= best_dist,
            Some((_, best_score, _)) => content_score >= best_score,
        };
        if is_better {
            best = Some((turn, content_score, time_distance));
        }
    }

    best.map(|(t, _, _)| t)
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
    if let Some(text) = content.and_then(Value::as_str) {
        return text.to_owned();
    }
    let Some(blocks) = content.and_then(Value::as_array) else {
        return String::new();
    };
    let parts: Vec<&str> = blocks
        .iter()
        .filter_map(|block| {
            let kind = string_field(block, "type")?;
            if !matches!(kind, "input_text" | "output_text" | "text") {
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
        while let Some(start) = current.find(open) {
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

fn string_list(value: Option<&Value>) -> Vec<&str> {
    match value.and_then(Value::as_array) {
        Some(items) => items.iter().filter_map(Value::as_str).collect(),
        None => Vec::new(),
    }
}

fn time_field(record: &Value) -> Option<i64> {
    parse_time(string_field(record, "timestamp")?)
}

fn parse_time(ts: &str) -> Option<i64> {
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn file_parser_enforces_the_production_limit_across_many_frames() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("rollout-limit.jsonl.zst");
        // Keep the fixture small and every physical line short.
        let mut line = vec![b' '; 65_536];
        *line.last_mut().unwrap() = b'\n';
        let frame = zstd::encode_all(line.as_slice(), 1).unwrap();
        let mut encoded = frame.repeat(MAX_DECOMPRESSED_BYTES as usize / line.len());
        encoded.extend(zstd::encode_all(&b"\n"[..], 1).unwrap());
        fs::write(&path, encoded).unwrap();
        assert!(
            parse_codex_log_file(&path)
                .unwrap_err()
                .contains("decompression limit")
        );
    }

    #[test]
    fn zstd_uses_one_byte_limit_across_frames() {
        let frame = zstd::encode_all(&b"1234\n"[..], 1).unwrap();
        let two = [frame.as_slice(), frame.as_slice()].concat();
        let mut lines = 0;
        visit_zstd(&two[..], 10, |_, _| {
            lines += 1;
            true
        })
        .unwrap();
        assert_eq!(lines, 2);
        let err = visit_zstd(&two[..], 9, |_, _| true).unwrap_err();
        assert!(err.to_string().contains("decompression limit"));
        assert!(parse_codex_log_bytes(&two[..two.len() - 1], false).is_err());
    }
}
