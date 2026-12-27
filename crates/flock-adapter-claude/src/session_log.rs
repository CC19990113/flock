//! Unified Claude Code JSONL log parser shared by [`crate::sessiongraph::ClaudeSessionScanner`],
//! on-demand [`WorkRecordResult`] extraction, and [`crate::runtime::ClaudeRuntimeAdapter`].
//!
//! Parses `~/.claude/projects/**/*.jsonl` logs in a single pass, stripping Claude IDE injected
//! tag blocks (`<system-reminder>`, `<ide_opened_file>`, `<ide_selection>`) and extracting
//! per-turn thinking, tool calls, tool results, and text steps for `WorkRecord`.

use crate::jsonl::LineBuffer;
use crate::layout::{CLAUDE_PEER_ID, validate_session_id};
use crate::message::{assistant_blocks, clean_message_text, is_noise_event, nonempty_field};
use crate::tool_result;
use crate::workspace::normalize_workspace;
use chrono::DateTime;
use flock_sessiongraph::parse::format_tool_result_text;
use flock_sessiongraph::{
    ParseLimits, ParsedEntry, ParsedSession, WorkRecordRequest, WorkRecordResult, WorkRecordStep,
    WorkStepKind,
};
use serde_json::Value;
use std::collections::HashMap;
use std::fs::File;
use std::io::{self, BufRead, BufReader};
use std::path::Path;

const MAX_WORK_STEP_CHARS: usize = 8_000;
const DEFAULT_MAX_WORK_STEPS: usize = 100;
const TIME_MATCH_WINDOW_MS: u64 = 10 * 60 * 1_000;

pub(crate) const SUBAGENT_SEPARATOR: &str = ":subagent:";

fn valid_part(id: &str) -> bool {
    validate_session_id(id) && !id.contains(':')
}

/// A child shares its parent's sessionId. The directory and file name remain
/// available even before Claude has finished writing the first event.
pub(crate) fn subagent_path(path: &Path) -> Option<(&str, &str)> {
    let dir = path.parent()?;
    if dir.file_name()? != "subagents" {
        return None;
    }
    let parent = dir.parent()?.file_name()?.to_str()?;
    let agent = path.file_stem()?.to_str()?.strip_prefix("agent-")?;
    (valid_part(parent) && valid_part(agent)).then_some((parent, agent))
}

/// Derives the scan-time identity without reading the transcript.
pub fn claude_fallback_id(file_path: &Path) -> String {
    if let Some((parent, agent)) = subagent_path(file_path) {
        return format!("{parent}{SUBAGENT_SEPARATOR}{agent}");
    }
    file_path
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default()
}

/// One conversational turn aggregated during single-pass parsing (for WorkRecord extraction).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ClaudeParsedTurn {
    pub turn_index: i64,
    pub start_time: i64,
    pub end_time: i64,
    pub steps: Vec<WorkRecordStep>,
    pub assistant_texts: Vec<String>,
    pub flock_send_contents: Vec<String>,
}

impl ClaudeParsedTurn {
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

/// Raw parsed event emitted during the single-pass Claude JSONL parse.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ClaudeLogEntryKind {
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
pub struct ClaudeLogEntry {
    pub seq: i64,
    pub time: i64,
    pub turn: i64,
    pub kind: ClaudeLogEntryKind,
}

/// Complete single-pass parse of a Claude Code project JSONL log.
#[derive(Debug, Clone, Default)]
pub struct ParsedClaudeLog {
    /// Effective identity, including the parent and agent for sidechains.
    pub session_id: Option<String>,
    pub parent_session: Option<String>,
    pub is_sidechain: bool,
    pub agent_id: Option<String>,
    /// First recorded message and tool links, distinct from the session id.
    pub parent_uuid: Option<String>,
    pub source_tool_use_id: Option<String>,
    pub cwd: String,
    pub title: Option<String>,
    pub created_at: i64,
    pub last_at: i64,
    pub turn_count: i64,
    pub first_user_text: Option<String>,
    pub last_assistant_text: Option<String>,
    pub entries: Vec<ClaudeLogEntry>,
    pub turns: Vec<ClaudeParsedTurn>,
}

/// Reads and parses a Claude Code JSONL transcript file.
pub fn parse_claude_log_file(path: &Path) -> Result<ParsedClaudeLog, String> {
    File::open(path)
        .and_then(|file| parse_reader(BufReader::new(file), Some(path)))
        .map_err(|e| format!("read {}: {e}", path.display()))
}

/// Parses Claude Code JSONL text in a single pass.
pub fn parse_claude_jsonl(text: &str) -> ParsedClaudeLog {
    // Reading from a byte slice cannot fail with an I/O error.
    parse_reader(text.as_bytes(), None).unwrap_or_default()
}

impl ParsedClaudeLog {
    pub(crate) fn effective_id(&self, fallback: &str) -> String {
        if let Some(id) = &self.session_id {
            return id.clone();
        }
        if self.is_sidechain && !fallback.contains(SUBAGENT_SEPARATOR) {
            // Even an incomplete child must not replace its parent in the index.
            let parent = self.parent_session.as_deref().unwrap_or(fallback);
            let agent = self.agent_id.as_deref().unwrap_or(fallback);
            return format!("{parent}{SUBAGENT_SEPARATOR}{agent}");
        }
        fallback.to_owned()
    }
}

#[derive(Default)]
struct Transcript {
    parsed: ParsedClaudeLog,
    custom_title: Option<String>,
    ai_title: Option<String>,
    summary_title: Option<String>,
    // Results can arrive after another user turn has started.
    calls: HashMap<String, (usize, usize)>,
}

fn parse_reader(mut reader: impl BufRead, path: Option<&Path>) -> io::Result<ParsedClaudeLog> {
    let child = path.and_then(subagent_path);
    let mut log = Transcript::default();
    let mut sidechain = child.map(|_| true);
    log.parsed.agent_id = child.map(|(_, agent)| agent.to_owned());
    let mut lines = LineBuffer::default();
    let mut seq = 0;
    while let Some(raw_line) = lines.read(&mut reader)? {
        seq += 1;
        let Ok(record) = serde_json::from_str::<Value>(raw_line.trim()) else {
            continue;
        };
        if !record.is_object() || is_noise_event(&record) {
            continue;
        }

        let kind = string_field(&record, "type").unwrap_or_default();
        let agent = nonempty_field(&record, "agentId");
        // Invalid ownership must not silently inherit the current transcript.
        if agent.is_some_and(|id| !valid_part(id)) {
            continue;
        }
        let explicit = record.get("isSidechain").and_then(Value::as_bool);
        if matches!(kind, "user" | "assistant" | "tool_result")
            || explicit.is_some()
            || agent.is_some()
        {
            let is_child = explicit.unwrap_or(agent.is_some() || sidechain == Some(true));
            // Prefer the main conversation in a mixed transcript, even if the
            // first complete line was an inline sidechain. Dedicated child
            // files stay pinned to the directory and filename throughout.
            if sidechain == Some(true) && !is_child && child.is_none() {
                log = Transcript::default();
                sidechain = Some(false);
            }
            if *sidechain.get_or_insert(is_child) != is_child {
                continue;
            }
            if is_child && let Some(id) = agent {
                if log
                    .parsed
                    .agent_id
                    .as_deref()
                    .is_some_and(|current| current != id)
                {
                    continue;
                }
                log.parsed.agent_id.get_or_insert_with(|| id.to_owned());
            }
        }
        log.record(&record, kind, seq);
    }

    let mut parsed = log.parsed;
    parsed.turn_count = parsed.turns.len() as i64;
    parsed.title = log
        .custom_title
        .or(log.ai_title)
        .or(parsed.title)
        .or(log.summary_title);
    parsed.is_sidechain = sidechain == Some(true);
    if parsed.is_sidechain {
        parsed.parent_session = child
            .map(|(parent, _)| parent.to_owned())
            .or(parsed.session_id.take());
        if parsed.agent_id.is_none() {
            parsed.agent_id = path
                .and_then(|p| p.file_stem()?.to_str()?.strip_prefix("agent-"))
                .filter(|id| valid_part(id))
                .map(str::to_owned);
        }
        if let (Some(parent), Some(agent)) = (&parsed.parent_session, &parsed.agent_id) {
            parsed.session_id = Some(format!("{parent}{SUBAGENT_SEPARATOR}{agent}"));
        }
    }
    Ok(parsed)
}

impl Transcript {
    fn record(&mut self, record: &Value, kind: &str, seq: i64) {
        let parsed = &mut self.parsed;
        if parsed.parent_uuid.is_none() {
            parsed.parent_uuid = nonempty_field(record, "parentUuid").map(str::to_owned);
        }
        if parsed.source_tool_use_id.is_none() {
            parsed.source_tool_use_id =
                nonempty_field(record, "sourceToolUseID").map(str::to_owned);
        }
        if parsed.session_id.is_none() {
            parsed.session_id = nonempty_field(record, "sessionId")
                .or_else(|| nonempty_field(record, "session_id"))
                .filter(|id| valid_part(id))
                .map(str::to_owned);
        }
        if parsed.cwd.is_empty()
            && let Some(dir) = nonempty_field(record, "cwd").and_then(normalize_workspace)
        {
            parsed.cwd = dir;
        }
        let time = time_field(record);
        if let Some(ts) = time {
            if parsed.created_at == 0 || ts < parsed.created_at {
                parsed.created_at = ts;
            }
            parsed.last_at = parsed.last_at.max(ts);
        }
        let event_time = time.unwrap_or(parsed.last_at);
        match kind {
            "ai-title" => {
                if let Some(t) = title_field(record, "aiTitle") {
                    self.ai_title = Some(t);
                }
            }
            "custom-title" => {
                if let Some(t) = title_field(record, "customTitle") {
                    self.custom_title = Some(t);
                }
            }
            "summary" => {
                if let Some(t) = title_field(record, "summary") {
                    self.summary_title = Some(t);
                }
            }
            "user" | "tool_result" => {
                for result in tool_result::results(record) {
                    self.record_result(result, seq, event_time);
                }
                if kind == "user"
                    && record.get("toolUseResult").is_none_or(Value::is_null)
                    && let Some(content) = record.pointer("/message/content")
                {
                    self.record_user(content, seq, event_time);
                }
            }
            "assistant" => {
                if let Some(content) = record.pointer("/message/content") {
                    self.record_assistant(content, seq, event_time);
                }
            }
            _ => {}
        }
    }

    fn record_result(&mut self, result: tool_result::ToolResult<'_>, seq: i64, event_time: i64) {
        let turns = &mut self.parsed.turns;
        let call_id = result.call_id;
        let output = result.output;
        let is_err = result.is_error;
        if output.trim().is_empty() && is_err.is_none() {
            return;
        }
        if turns.is_empty() {
            turns.push(ClaudeParsedTurn::new(1, event_time));
        }
        let owner = call_id.and_then(|id| self.calls.get(id));
        let turn_index = owner.map_or(turns.len() - 1, |&(idx, _)| idx);
        let turn = &mut turns[turn_index];
        turn.touch_time(event_time);
        let tool_name = owner
            .and_then(|&(_, step)| {
                let call = &mut turn.steps[step];
                if call.is_error != Some(true) {
                    call.is_error = is_err.or(call.is_error);
                }
                call.tool_name.clone()
            })
            .or_else(|| result.name.map(str::to_owned));
        turn.steps.push(WorkRecordStep {
            seq,
            time: event_time,
            kind: WorkStepKind::ToolResult,
            text: None,
            call_id: call_id.map(str::to_owned),
            tool_name: tool_name.clone(),
            tool_input: None,
            tool_output: Some(output.clone()),
            is_error: is_err,
        });
        self.parsed.entries.push(ClaudeLogEntry {
            seq,
            time: event_time,
            turn: turn.turn_index,
            kind: ClaudeLogEntryKind::ToolResult {
                tool_name,
                output,
                is_error: is_err,
            },
        });
    }

    fn record_user(&mut self, content: &Value, seq: i64, event_time: i64) {
        let parsed = &mut self.parsed;
        let clean = extract_claude_user_text(content);
        if !clean.is_empty() {
            let turn_seq = parsed.turns.len() as i64 + 1;
            parsed
                .turns
                .push(ClaudeParsedTurn::new(turn_seq, event_time));
            if parsed.first_user_text.is_none() {
                parsed.first_user_text = Some(clean.clone());
            }
            if parsed.title.is_none() {
                parsed.title = fallback_title_from_clean_text(&clean);
            }
            parsed.entries.push(ClaudeLogEntry {
                seq,
                time: event_time,
                turn: turn_seq,
                kind: ClaudeLogEntryKind::User { text: clean },
            });
        }
    }

    fn record_assistant(&mut self, content: &Value, seq: i64, event_time: i64) {
        let parsed = &mut self.parsed;
        let turns = &mut parsed.turns;
        let entries = &mut parsed.entries;
        for (kind, block) in assistant_blocks(content) {
            let text = match kind {
                "text" => clean_message_text(
                    block
                        .as_str()
                        .or_else(|| string_field(block, "text"))
                        .unwrap_or_default(),
                ),
                "thinking" => clean_message_text(
                    nonempty_field(block, "thinking")
                        .or_else(|| nonempty_field(block, "text"))
                        .unwrap_or_default(),
                ),
                "tool_use" => String::new(),
                _ => continue,
            };
            if text.is_empty() && kind != "tool_use" {
                continue;
            }
            if turns.is_empty() {
                turns.push(ClaudeParsedTurn::new(1, event_time));
            }
            let turn_idx = turns.len() - 1;
            let turn = &mut turns[turn_idx];
            turn.touch_time(event_time);
            let current_turn_idx = turn.turn_index;
            match kind {
                "thinking" => {
                    turn.steps.push(WorkRecordStep {
                        seq,
                        time: event_time,
                        kind: WorkStepKind::Thinking,
                        text: Some(text),
                        call_id: None,
                        tool_name: None,
                        tool_input: None,
                        tool_output: None,
                        is_error: None,
                    });
                }
                "text" => {
                    parsed.last_assistant_text = Some(text.clone());
                    turn.assistant_texts.push(text.clone());
                    turn.steps.push(WorkRecordStep {
                        seq,
                        time: event_time,
                        kind: WorkStepKind::Text,
                        text: Some(text.clone()),
                        call_id: None,
                        tool_name: None,
                        tool_input: None,
                        tool_output: None,
                        is_error: None,
                    });
                    entries.push(ClaudeLogEntry {
                        seq,
                        time: event_time,
                        turn: current_turn_idx,
                        kind: ClaudeLogEntryKind::Assistant { text },
                    });
                }
                "tool_use" => {
                    let name = string_field(block, "name").unwrap_or("tool").to_owned();
                    let call_id = nonempty_field(block, "id").map(str::to_owned);
                    if let Some(ref cid) = call_id {
                        self.calls.insert(cid.clone(), (turn_idx, turn.steps.len()));
                    }
                    let input_val = block.get("input");
                    let args = argument_text(input_val);
                    if name.contains("flock_send")
                        && let Some(content) = extract_flock_send_content(input_val)
                    {
                        turn.flock_send_contents.push(content);
                    }
                    let tool_text = if args.is_empty() {
                        name.clone()
                    } else {
                        format!("{name} {args}")
                    };
                    if !tool_text.trim().is_empty() {
                        entries.push(ClaudeLogEntry {
                            seq,
                            time: event_time,
                            turn: current_turn_idx,
                            kind: ClaudeLogEntryKind::Tool { text: tool_text },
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
}

/// Converts [`ParsedClaudeLog`] into a normalized SessionGraph [`ParsedSession`].
pub fn to_parsed_session(
    parsed: &ParsedClaudeLog,
    fallback_id: &str,
    workspace_fallback: &str,
    mtime_ms: i64,
    limits: &ParseLimits,
) -> ParsedSession {
    let id = parsed.effective_id(fallback_id);

    let created_at = if parsed.created_at > 0 {
        parsed.created_at
    } else {
        mtime_ms.max(0)
    };
    let last_at = parsed.last_at.max(created_at).max(mtime_ms.max(0));

    let cwd = normalize_workspace(&parsed.cwd)
        .or_else(|| normalize_workspace(workspace_fallback))
        .unwrap_or_default();

    let title = parsed
        .title
        .as_deref()
        .map(str::trim)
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
            ClaudeLogEntryKind::User { text } => {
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
            ClaudeLogEntryKind::Assistant { text } => {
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
            ClaudeLogEntryKind::Tool { text } => {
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
            ClaudeLogEntryKind::ToolResult {
                tool_name,
                output,
                is_error,
            } => {
                let text = format_tool_result_text(
                    tool_name.as_deref(),
                    None,
                    *is_error,
                    if output.is_empty() && *is_error == Some(true) {
                        "[no output]"
                    } else {
                        output
                    },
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
        parent_session: parsed.parent_session.clone(),
        origin: Some(
            if parsed.is_sidechain {
                "subagent"
            } else {
                CLAUDE_PEER_ID
            }
            .to_owned(),
        ),
        agent_preset: None,
        turns: parsed.turn_count,
        entries,
    }
}

/// Extracts a per-turn [`WorkRecordResult`] directly from a Claude Code JSONL log file.
pub fn extract_work_record_from_claude_log(
    source_path: &Path,
    req: &WorkRecordRequest,
) -> flock_sessiongraph::Result<Option<WorkRecordResult>> {
    let parsed = match parse_claude_log_file(source_path) {
        Ok(p) => p,
        Err(reason) => {
            return Ok(Some(WorkRecordResult {
                available: false,
                source: Some(CLAUDE_PEER_ID.to_owned()),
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
            source: Some(CLAUDE_PEER_ID.to_owned()),
            session_id: Some(req.session_id.clone()),
            turn: None,
            steps: Vec::new(),
            note: Some("No model work steps recorded in Claude log".to_owned()),
        }));
    }

    let target_ms = req.target_time_ms.map(normalize_epoch_ms);
    let max_steps = req.max_steps.unwrap_or(DEFAULT_MAX_WORK_STEPS).max(1);
    let selected = select_matching_turn(&parsed.turns, target_ms, req.message_content.as_deref());

    let Some(turn) = selected else {
        return Ok(Some(WorkRecordResult {
            available: false,
            source: Some(CLAUDE_PEER_ID.to_owned()),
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
        source: Some(CLAUDE_PEER_ID.to_owned()),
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
    turns: &'a [ClaudeParsedTurn],
    target_ms: Option<i64>,
    message_content: Option<&str>,
) -> Option<&'a ClaudeParsedTurn> {
    let content_needle = message_content
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(normalize_match_text);

    let mut best: Option<(&ClaudeParsedTurn, i64, u64)> = None;
    for turn in turns {
        if turn.steps.is_empty() {
            continue;
        }
        // Content may rank candidates inside the window, never widen it.
        let time_distance = if let Some(target) = target_ms {
            if turn.start_time <= 0 && turn.end_time <= 0 {
                continue;
            }
            let distance = if (turn.start_time..=turn.end_time).contains(&target) {
                0
            } else {
                target
                    .abs_diff(turn.start_time)
                    .min(target.abs_diff(turn.end_time))
            };
            if distance > TIME_MATCH_WINDOW_MS {
                continue;
            }
            distance
        } else {
            0
        };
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

fn extract_claude_user_text(content: &Value) -> String {
    match content {
        Value::String(text) => clean_message_text(text),
        Value::Array(blocks) => {
            let parts: Vec<String> = blocks
                .iter()
                .filter(|b| string_field(b, "type") == Some("text") && !is_noise_event(b))
                .filter_map(|b| string_field(b, "text"))
                .map(clean_message_text)
                .filter(|t| !t.is_empty())
                .collect();
            parts.join("\n")
        }
        _ => String::new(),
    }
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

fn argument_text(value: Option<&Value>) -> String {
    match value {
        None | Some(Value::Null) => String::new(),
        Some(Value::String(s)) => s.clone(),
        Some(other) => serde_json::to_string(other).unwrap_or_default(),
    }
}

fn title_field(record: &Value, key: &str) -> Option<String> {
    let title = clean_message_text(nonempty_field(record, key)?);
    (!title.is_empty()).then_some(title)
}

fn string_field<'a>(value: &'a Value, key: &str) -> Option<&'a str> {
    value.get(key).and_then(Value::as_str)
}

pub(crate) fn time_field(record: &Value) -> Option<i64> {
    let ts = string_field(record, "timestamp")?;
    DateTime::parse_from_rfc3339(ts)
        .ok()
        .map(|dt| dt.timestamp_millis())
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
    fallback_title_from_clean_text(&clean_message_text(text))
}

fn fallback_title_from_clean_text(text: &str) -> Option<String> {
    let first_line = text
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty() && !line.starts_with('<'))?;
    let (clipped, was_clipped) = clip_utf16(first_line, 80);
    if was_clipped {
        Some(format!("{clipped}…"))
    } else {
        Some(clipped)
    }
}
