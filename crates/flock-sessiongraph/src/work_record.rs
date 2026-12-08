//! On-demand extraction of per-turn model work records (thinking, tool calls, tool results)
//! directly from source harness session logs (`dsh`, `antigravity`, `claude`, `codex`, `opencode`, `gemini`).

use std::fs;
use std::path::{Path, PathBuf};

use rusqlite::{params, OptionalExtension};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::codex::codex_fallback_id;
use crate::decode::decompress_session_log;
use crate::gemini::{extract_gemini_content_text, is_gemini_session_filename, load_gemini_conversation};
use crate::opencode::{
    load_opencode_session_messages_and_parts, normalize_opencode_ms, opencode_session_exists,
    OPENCODE_SOURCE_PREFIX,
};
use crate::parse::{
    argument_text, clip_text, number_field, parse_iso_millis, parse_record, string_field,
};
use crate::query::open_index;
use crate::scan::{log_version, running_wsl_home_dirs, should_probe_wsl, SessionSourceScanner};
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

    let (source, turns) =
        match load_turns_for_session(config, scanners, hint, session_id) {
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

    // OpenCode is stored in SQLite (`opencode.db`), not per-session flat log files.
    let should_try_opencode_first = hint == Some("opencode") || indexed_source_is_opencode(config, session_id);
    if should_try_opencode_first {
        if let Some(db_path) = config.opencode_db_path.as_deref() {
            if opencode_session_exists(db_path, session_id) {
                let turns = parse_opencode_turns(db_path, session_id)
                    .map_err(|reason| (Some("opencode".to_owned()), reason))?;
                return Ok(("opencode".to_owned(), turns));
            }
        }
        if hint == Some("opencode") {
            return Err((
                Some("opencode".to_owned()),
                "Source session log not found on disk".to_owned(),
            ));
        }
    }

    if let Some((source, path)) = locate_source_log_with_scanners(config, scanners, hint, session_id) {
        let text = read_log_text(&path).map_err(|reason| (Some(source.clone()), reason))?;
        let turns = match source.as_str() {
            "dsh" => parse_dsh_turns(&text),
            "antigravity" => parse_antigravity_turns(&text),
            "claude" => parse_claude_turns(&text),
            "codex" => parse_codex_turns(&text),
            "gemini" => parse_gemini_turns(&text),
            _ => Vec::new(),
        };
        return Ok((source, turns));
    }

    if hint.is_none() {
        if let Some(db_path) = config.opencode_db_path.as_deref() {
            if opencode_session_exists(db_path, session_id) {
                let turns = parse_opencode_turns(db_path, session_id)
                    .map_err(|reason| (Some("opencode".to_owned()), reason))?;
                return Ok(("opencode".to_owned(), turns));
            }
        }
    }

    Err((None, "Source session log not found on disk".to_owned()))
}

fn indexed_source_is_opencode(config: &SessionGraphConfig, session_id: &str) -> bool {
    let Ok(conn) = open_index(&config.index_path) else {
        return false;
    };
    let row: Option<(String, String)> = conn
        .query_row(
            "SELECT source, source_path FROM session WHERE id = ?1 LIMIT 1",
            params![session_id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()
        .ok()
        .flatten();
    row.is_some_and(|(src, sp)| src == "opencode" && sp.starts_with(OPENCODE_SOURCE_PREFIX))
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

    // 1. Check SessionGraph SQLite index first.
    if let Ok(conn) = open_index(&config.index_path) {
        let row: Option<(String, String)> = conn
            .query_row(
                "SELECT source, source_path FROM session
                 WHERE id = ?1 AND source != 'flock_rooms' AND source != 'opencode'
                 LIMIT 1",
                params![session_id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()
            .ok()
            .flatten();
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
        None => vec!["dsh", "antigravity", "claude", "codex", "gemini"],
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
            "claude" => {
                if let Some(root) = config.claude_root.as_deref() {
                    if let Some(p) = find_claude_session_file(root, session_id) {
                        return Some(("claude".to_owned(), p));
                    }
                    if should_probe_wsl(root) {
                        for wsl_home in running_wsl_home_dirs() {
                            let wsl_claude = wsl_home.join(".claude").join("projects");
                            if let Some(p) = find_claude_session_file(&wsl_claude, session_id) {
                                return Some(("claude".to_owned(), p));
                            }
                        }
                    }
                }
            }
            "codex" => {
                if let Some(root) = config.codex_root.as_deref() {
                    if let Some(p) = find_codex_session_file(root, session_id) {
                        return Some(("codex".to_owned(), p));
                    }
                    if should_probe_wsl(root) {
                        for wsl_home in running_wsl_home_dirs() {
                            let wsl_codex = wsl_home.join(".codex");
                            if let Some(p) = find_codex_session_file(&wsl_codex, session_id) {
                                return Some(("codex".to_owned(), p));
                            }
                        }
                    }
                }
            }
            "gemini" => {
                if let Some(root) = config.gemini_root.as_deref() {
                    if let Some(p) = find_gemini_session_file(root, session_id) {
                        return Some(("gemini".to_owned(), p));
                    }
                }
            }
            _ => {}
        }
    }

    None
}

fn find_gemini_session_file(gemini_root: &Path, session_id: &str) -> Option<PathBuf> {
    let projects = fs::read_dir(gemini_root).ok()?;
    let short_suffix = session_id.get(..8);
    let mut fallback_candidates = Vec::new();

    for project in projects.flatten() {
        if !project.file_type().map(|t| t.is_dir()).unwrap_or(false) {
            continue;
        }
        let chats_dir = project.path().join("chats");
        let Ok(files) = fs::read_dir(&chats_dir) else {
            continue;
        };
        for file in files.flatten() {
            if !file.file_type().map(|t| t.is_file()).unwrap_or(false) {
                continue;
            }
            let name = file.file_name().to_string_lossy().into_owned();
            if !is_gemini_session_filename(&name) {
                continue;
            }
            let path = file.path();
            let stem_match = path
                .file_stem()
                .and_then(|s| s.to_str())
                .is_some_and(|s| s == session_id);
            if stem_match {
                return Some(path);
            }
            let name_hint = name.contains(session_id)
                || short_suffix.is_some_and(|short| {
                    name.ends_with(&format!("-{short}.json"))
                        || name.ends_with(&format!("-{short}.jsonl"))
                });
            if name_hint {
                if let Ok(text) = fs::read_to_string(&path) {
                    if load_gemini_conversation(&text).session_id.as_deref() == Some(session_id) {
                        return Some(path);
                    }
                }
            } else {
                fallback_candidates.push(path);
            }
        }
    }

    for path in fallback_candidates {
        if let Ok(text) = fs::read_to_string(&path) {
            if load_gemini_conversation(&text).session_id.as_deref() == Some(session_id) {
                return Some(path);
            }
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

fn find_claude_session_file(claude_root: &Path, session_id: &str) -> Option<PathBuf> {
    let target_name = format!("{session_id}.jsonl");
    let projects = fs::read_dir(claude_root).ok()?;
    for project in projects.flatten() {
        if !project.file_type().map(|t| t.is_dir()).unwrap_or(false) {
            continue;
        }
        let candidate = project.path().join(&target_name);
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    None
}

fn find_codex_session_file(codex_root: &Path, session_id: &str) -> Option<PathBuf> {
    for (dir, depth) in [
        (codex_root.join("sessions"), 3u32),
        (codex_root.join("archived_sessions"), 0u32),
    ] {
        if let Some(found) = walk_codex_for_session(&dir, depth, session_id) {
            return Some(found);
        }
    }
    None
}

fn walk_codex_for_session(dir: &Path, depth: u32, session_id: &str) -> Option<PathBuf> {
    let entries = fs::read_dir(dir).ok()?;
    for entry in entries.flatten() {
        let path = entry.path();
        let Ok(ft) = entry.file_type() else {
            continue;
        };
        if ft.is_dir() {
            if depth > 0 {
                if let Some(found) = walk_codex_for_session(&path, depth - 1, session_id) {
                    return Some(found);
                }
            }
            continue;
        }
        if !ft.is_file() {
            continue;
        }
        let name = entry.file_name().to_string_lossy().into_owned();
        if !name.starts_with("rollout-")
            || !(name.ends_with(".jsonl") || name.ends_with(".jsonl.zst"))
        {
            continue;
        }
        if codex_fallback_id(&path) == session_id || name.contains(session_id) {
            return Some(path);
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

fn parse_claude_turns(text: &str) -> Vec<ParsedTurn> {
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
        let seq = (idx + 1) as i64;
        let time = string_field(&record, "timestamp")
            .and_then(parse_iso_millis)
            .unwrap_or(last_time);
        if time > last_time {
            last_time = time;
        }

        match string_field(&record, "type").unwrap_or("") {
            "user" => {
                if record.get("isMeta").and_then(Value::as_bool) == Some(true) {
                    continue;
                }
                let Some(content) = record.get("message").and_then(|m| m.get("content")) else {
                    continue;
                };
                let mut has_tool_result = false;
                if let Some(blocks) = content.as_array() {
                    for block in blocks {
                        if string_field(block, "type") == Some("tool_result") {
                            has_tool_result = true;
                            let turn = ensure_turn(&mut turns, time);
                            turn.touch_time(time);
                            let call_id = string_field(block, "tool_use_id").map(str::to_owned);
                            let output = block
                                .get("content")
                                .map(extract_text_from_value)
                                .unwrap_or_default();
                            let is_error = block.get("is_error").and_then(Value::as_bool);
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
                    }
                }
                if !has_tool_result {
                    let user_txt = extract_text_from_value(content);
                    if !user_txt.trim().is_empty() {
                        let turn_idx = (turns.len() + 1) as i64;
                        turns.push(ParsedTurn::new(turn_idx, time));
                    }
                }
            }
            "assistant" => {
                let Some(blocks) = record
                    .get("message")
                    .and_then(|m| m.get("content"))
                    .and_then(Value::as_array)
                else {
                    continue;
                };
                let turn = ensure_turn(&mut turns, time);
                turn.touch_time(time);
                for block in blocks {
                    match string_field(block, "type").unwrap_or("") {
                        "thinking" => {
                            if let Some(thinking) = string_field(block, "thinking")
                                .or_else(|| string_field(block, "text"))
                            {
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
                        }
                        "tool_use" => {
                            let name = string_field(block, "name").unwrap_or("tool").to_owned();
                            let call_id = string_field(block, "id").map(str::to_owned);
                            let args_val = block.get("input");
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
            _ => {}
        }
    }

    turns
}

fn parse_codex_turns(text: &str) -> Vec<ParsedTurn> {
    let mut turns: Vec<ParsedTurn> = Vec::new();
    let mut last_turn_id: Option<String> = None;
    let mut last_time = 0i64;

    for (idx, raw_line) in text.split('\n').enumerate() {
        let line = raw_line.trim();
        if line.is_empty() {
            continue;
        }
        let Some(record) = parse_record(line) else {
            continue;
        };
        let time = string_field(&record, "timestamp")
            .and_then(parse_iso_millis)
            .unwrap_or(last_time);
        if time > last_time {
            last_time = time;
        }
        let seq = number_field(&record, "ordinal").unwrap_or((idx + 1) as i64);
        let payload = record.get("payload").filter(|v| v.is_object());

        match string_field(&record, "type").unwrap_or("") {
            "turn_context" => {
                if let Some(p) = payload {
                    if let Some(tid) = string_field(p, "turn_id") {
                        if last_turn_id.as_deref() != Some(tid) {
                            last_turn_id = Some(tid.to_owned());
                            let turn_idx = (turns.len() + 1) as i64;
                            turns.push(ParsedTurn::new(turn_idx, time));
                        }
                    }
                }
            }
            "response_item" => {
                let Some(p) = payload else {
                    continue;
                };
                let turn = ensure_turn(&mut turns, time);
                turn.touch_time(time);
                match string_field(p, "type").unwrap_or("") {
                    "reasoning" => {
                        let thinking = extract_codex_reasoning(p);
                        if !thinking.trim().is_empty() {
                            turn.steps.push(WorkRecordStep {
                                seq,
                                time,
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
                        let args_val = p.get("arguments");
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
                    "custom_tool_call" => {
                        let name = string_field(p, "name").unwrap_or("tool").to_owned();
                        let call_id = string_field(p, "call_id").map(str::to_owned);
                        let input = argument_text(p.get("input"));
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
                    "web_search_call" => {
                        let action = p.get("action").filter(|v| v.is_object());
                        let query = action
                            .and_then(|a| string_field(a, "query"))
                            .map(str::to_owned)
                            .unwrap_or_else(|| argument_text(action.and_then(|a| a.get("queries"))));
                        turn.steps.push(WorkRecordStep {
                            seq,
                            time,
                            kind: WorkStepKind::ToolCall,
                            text: None,
                            call_id: string_field(p, "id").map(str::to_owned),
                            tool_name: Some("web_search".to_owned()),
                            tool_input: (!query.trim().is_empty()).then_some(query),
                            tool_output: None,
                            is_error: None,
                        });
                    }
                    "function_call_output" | "custom_tool_call_output" => {
                        let call_id = string_field(p, "call_id").map(str::to_owned);
                        let output = p
                            .get("output")
                            .map(extract_text_from_value)
                            .unwrap_or_default();
                        turn.steps.push(WorkRecordStep {
                            seq,
                            time,
                            kind: WorkStepKind::ToolResult,
                            text: None,
                            call_id,
                            tool_name: None,
                            tool_input: None,
                            tool_output: (!output.trim().is_empty()).then_some(output),
                            is_error: None,
                        });
                    }
                    "message" => {
                        if string_field(p, "role") == Some("assistant") {
                            let text = p
                                .get("content")
                                .map(extract_text_from_value)
                                .unwrap_or_default();
                            if !text.trim().is_empty() {
                                turn.assistant_texts.push(text);
                            }
                        }
                    }
                    _ => {}
                }
            }
            _ => {}
        }
    }

    turns
}

fn parse_opencode_turns(db_path: &Path, session_id: &str) -> Result<Vec<ParsedTurn>, String> {
    let (messages, parts_by_msg) = load_opencode_session_messages_and_parts(db_path, session_id)?;
    let mut turns: Vec<ParsedTurn> = Vec::new();
    let mut seq = 0i64;

    for msg in &messages {
        let msg_time = normalize_opencode_ms(msg.time_created);
        let msg_val = parse_record(&msg.data);
        let role = msg_val
            .as_ref()
            .and_then(|v| string_field(v, "role"))
            .unwrap_or("assistant");
        let Some(parts) = parts_by_msg.get(&msg.id) else {
            continue;
        };

        if role == "user" {
            let has_text = parts.iter().any(|p| {
                parse_record(&p.data).is_some_and(|v| {
                    string_field(&v, "type") == Some("text")
                        && string_field(&v, "text").is_some_and(|t| !t.trim().is_empty())
                })
            });
            if has_text {
                let turn_idx = (turns.len() + 1) as i64;
                turns.push(ParsedTurn::new(turn_idx, msg_time));
            }
            seq += parts.len() as i64;
            continue;
        }

        let turn = ensure_turn(&mut turns, msg_time);
        turn.touch_time(msg_time);
        for part in parts {
            seq += 1;
            let part_time = normalize_opencode_ms(part.time_created).max(msg_time);
            turn.touch_time(part_time);
            let Some(part_val) = parse_record(&part.data) else {
                continue;
            };
            match string_field(&part_val, "type").unwrap_or("") {
                "reasoning" => {
                    if let Some(thinking) = string_field(&part_val, "text") {
                        if !thinking.trim().is_empty() {
                            turn.steps.push(WorkRecordStep {
                                seq,
                                time: part_time,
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
                }
                "tool" => {
                    let name = string_field(&part_val, "tool").unwrap_or("tool").to_owned();
                    let call_id = string_field(&part_val, "callID").map(str::to_owned);
                    let state_obj = part_val.get("state");
                    let input_val = state_obj.and_then(|s| s.get("input"));
                    let input = argument_text(input_val);
                    if name.contains("flock_send") {
                        if let Some(content) = extract_flock_send_content(input_val) {
                            turn.flock_send_contents.push(content);
                        }
                    }
                    turn.steps.push(WorkRecordStep {
                        seq,
                        time: part_time,
                        kind: WorkStepKind::ToolCall,
                        text: None,
                        call_id: call_id.clone(),
                        tool_name: Some(name),
                        tool_input: (!input.trim().is_empty()).then_some(input),
                        tool_output: None,
                        is_error: None,
                    });

                    let status = state_obj.and_then(|s| string_field(s, "status"));
                    let output = state_obj
                        .and_then(|s| s.get("output").or_else(|| s.get("error")))
                        .map(extract_text_from_value)
                        .unwrap_or_default();
                    if !output.trim().is_empty() {
                        turn.steps.push(WorkRecordStep {
                            seq,
                            time: part_time,
                            kind: WorkStepKind::ToolResult,
                            text: None,
                            call_id,
                            tool_name: None,
                            tool_input: None,
                            tool_output: Some(output),
                            is_error: status.map(|s| s == "error"),
                        });
                    }
                }
                "text" => {
                    if let Some(t) = string_field(&part_val, "text") {
                        if !t.trim().is_empty() {
                            turn.assistant_texts.push(t.to_owned());
                        }
                    }
                }
                _ => {}
            }
        }
    }

    Ok(turns)
}

fn parse_gemini_turns(text: &str) -> Vec<ParsedTurn> {
    let conv = load_gemini_conversation(text);
    let mut turns: Vec<ParsedTurn> = Vec::new();
    let mut last_time = conv.start_time.or(conv.last_updated).unwrap_or(0);

    for (idx, msg) in conv.messages.iter().enumerate() {
        let seq = (idx + 1) as i64;
        let time = string_field(msg, "timestamp")
            .and_then(parse_iso_millis)
            .unwrap_or(last_time);
        if time > last_time {
            last_time = time;
        }
        let mtype = string_field(msg, "type").unwrap_or("");
        match mtype {
            "user" => {
                let user_txt = msg
                    .get("content")
                    .map(extract_gemini_content_text)
                    .unwrap_or_default();
                if !user_txt.trim().is_empty() {
                    let turn_idx = (turns.len() + 1) as i64;
                    turns.push(ParsedTurn::new(turn_idx, time));
                }
            }
            "gemini" | "assistant" | "model" => {
                let turn = ensure_turn(&mut turns, time);
                turn.touch_time(time);

                if let Some(thoughts) = msg.get("thoughts").and_then(Value::as_array) {
                    for thought in thoughts {
                        let thought_text = match thought {
                            Value::String(s) => s.trim().to_owned(),
                            Value::Object(map) => {
                                let subj = map
                                    .get("subject")
                                    .and_then(Value::as_str)
                                    .map(str::trim)
                                    .unwrap_or("");
                                let desc = map
                                    .get("description")
                                    .or_else(|| map.get("text"))
                                    .and_then(Value::as_str)
                                    .map(str::trim)
                                    .unwrap_or("");
                                match (subj.is_empty(), desc.is_empty()) {
                                    (false, false) => format!("{subj}: {desc}"),
                                    (false, true) => subj.to_owned(),
                                    (true, false) => desc.to_owned(),
                                    (true, true) => String::new(),
                                }
                            }
                            _ => String::new(),
                        };
                        if !thought_text.is_empty() {
                            turn.steps.push(WorkRecordStep {
                                seq,
                                time,
                                kind: WorkStepKind::Thinking,
                                text: Some(thought_text),
                                call_id: None,
                                tool_name: None,
                                tool_input: None,
                                tool_output: None,
                                is_error: None,
                            });
                        }
                    }
                }

                if let Some(tool_calls) = msg.get("toolCalls").and_then(Value::as_array) {
                    for tc in tool_calls {
                        let name = string_field(tc, "name")
                            .or_else(|| string_field(tc, "displayName"))
                            .unwrap_or("tool")
                            .to_owned();
                        let call_id = string_field(tc, "id").map(str::to_owned);
                        let args_val = tc.get("args");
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
                            call_id: call_id.clone(),
                            tool_name: Some(name),
                            tool_input: (!input.trim().is_empty()).then_some(input),
                            tool_output: None,
                            is_error: None,
                        });

                        let status = string_field(tc, "status");
                        let result_text = tc
                            .get("resultDisplay")
                            .or_else(|| tc.get("result"))
                            .map(extract_text_from_value)
                            .unwrap_or_default();
                        if !result_text.trim().is_empty() {
                            turn.steps.push(WorkRecordStep {
                                seq,
                                time,
                                kind: WorkStepKind::ToolResult,
                                text: None,
                                call_id,
                                tool_name: None,
                                tool_input: None,
                                tool_output: Some(result_text),
                                is_error: status.map(|s| s.eq_ignore_ascii_case("error")),
                            });
                        }
                    }
                }

                if let Some(body) = msg.get("content").map(extract_gemini_content_text) {
                    if !body.trim().is_empty() {
                        turn.assistant_texts.push(body);
                    }
                }
            }
            _ => {}
        }
    }

    turns
}

fn extract_codex_reasoning(payload: &Value) -> String {
    let mut parts = Vec::new();
    if let Some(summary) = payload.get("summary").and_then(Value::as_array) {
        for item in summary {
            if let Some(t) = string_field(item, "text") {
                if !t.trim().is_empty() {
                    parts.push(t.trim().to_owned());
                }
            }
        }
    }
    if parts.is_empty() {
        if let Some(content) = payload.get("content").and_then(Value::as_array) {
            for item in content {
                if let Some(t) = string_field(item, "text") {
                    if !t.trim().is_empty() {
                        parts.push(t.trim().to_owned());
                    }
                }
            }
        }
    }
    if parts.is_empty() {
        if let Some(t) = string_field(payload, "text") {
            if !t.trim().is_empty() {
                parts.push(t.trim().to_owned());
            }
        }
    }
    parts.join("\n")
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
    fn extracts_antigravity_claude_and_codex_work_records() {
        let tmp = TempDir::new().unwrap();

        // Antigravity fixture (unindexed fallback)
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

        // Claude fixture
        let cl_root = tmp.path().join("claude_projects");
        fs::create_dir_all(cl_root.join("proj-a")).unwrap();
        let cl_log = [
            r#"{"type":"user","timestamp":"2026-12-04T10:00:00Z","message":{"content":"Audit queue.rs"}}"#,
            r#"{"type":"assistant","timestamp":"2026-12-04T10:00:01Z","message":{"content":[{"type":"thinking","thinking":"Inspecting queue logic"},{"type":"tool_use","id":"tu-1","name":"Read","input":{"file_path":"queue.rs"}}]}}"#,
            r#"{"type":"user","timestamp":"2026-12-04T10:00:02Z","message":{"content":[{"type":"tool_result","tool_use_id":"tu-1","content":"fn run_queue_tick() {}"}]}}"#,
            r#"{"type":"assistant","timestamp":"2026-12-04T10:00:03Z","message":{"content":[{"type":"text","text":"Queue looks healthy."}]}}"#,
        ]
        .join("\n");
        fs::write(cl_root.join("proj-a").join("claude-s1.jsonl"), cl_log).unwrap();

        // Codex fixture
        let cx_root = tmp.path().join("codex");
        fs::create_dir_all(cx_root.join("sessions/2026/12/04")).unwrap();
        let cx_log = [
            r#"{"timestamp":"2026-12-04T10:00:00Z","ordinal":1,"type":"turn_context","payload":{"turn_id":"t1"}}"#,
            r#"{"timestamp":"2026-12-04T10:00:01Z","ordinal":2,"type":"response_item","payload":{"type":"reasoning","summary":[{"type":"summary_text","text":"Need to run cargo check"}]}}"#,
            r#"{"timestamp":"2026-12-04T10:00:02Z","ordinal":3,"type":"response_item","payload":{"type":"function_call","call_id":"fc-1","name":"shell","arguments":"{\"cmd\":\"cargo check\"}"}}"#,
            r#"{"timestamp":"2026-12-04T10:00:03Z","ordinal":4,"type":"response_item","payload":{"type":"function_call_output","call_id":"fc-1","output":"Finished dev profile"}}"#,
            r#"{"timestamp":"2026-12-04T10:00:04Z","ordinal":5,"type":"response_item","payload":{"type":"message","role":"assistant","content":[{"type":"output_text","text":"Build succeeded."}]}}"#,
        ]
        .join("\n");
        fs::write(
            cx_root
                .join("sessions/2026/12/04")
                .join("rollout-2026-12-04T10-00-00-019d2d03-6b7c-7f50-94f2-0df2a1c99a49.jsonl"),
            cx_log,
        )
        .unwrap();

        let mut cfg = SessionGraphConfig::isolated(tmp.path().join("sg.db"));
        cfg.antigravity_root = Some(ag_root);
        cfg.claude_root = Some(cl_root);
        cfg.codex_root = Some(cx_root);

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

        let cl_res = read_work_record_with_config(
            &cfg,
            &WorkRecordRequest {
                source: Some("claude".to_owned()),
                session_id: "claude-s1".to_owned(),
                target_time_ms: None,
                message_content: Some("Queue looks healthy.".to_owned()),
                max_steps: None,
            },
        );
        assert!(cl_res.available);
        assert_eq!(cl_res.steps.len(), 3);
        assert_eq!(cl_res.steps[0].kind, WorkStepKind::Thinking);
        assert_eq!(cl_res.steps[1].kind, WorkStepKind::ToolCall);
        assert_eq!(cl_res.steps[2].kind, WorkStepKind::ToolResult);

        let cx_res = read_work_record_with_config(
            &cfg,
            &WorkRecordRequest {
                source: Some("codex".to_owned()),
                session_id: "019d2d03-6b7c-7f50-94f2-0df2a1c99a49".to_owned(),
                target_time_ms: None,
                message_content: Some("Build succeeded.".to_owned()),
                max_steps: None,
            },
        );
        assert!(cx_res.available);
        assert_eq!(cx_res.steps.len(), 3);
        assert_eq!(cx_res.steps[0].text.as_deref(), Some("Need to run cargo check"));
        assert_eq!(cx_res.steps[1].tool_name.as_deref(), Some("shell"));
        assert_eq!(
            cx_res.steps[2].tool_output.as_deref(),
            Some("Finished dev profile")
        );
    }

    #[test]
    fn extracts_opencode_and_gemini_work_records() {
        let tmp = TempDir::new().unwrap();

        // OpenCode SQLite fixture
        let oc_db = tmp.path().join("opencode.db");
        {
            let conn = rusqlite::Connection::open(&oc_db).unwrap();
            conn.execute_batch(
                "CREATE TABLE session (id TEXT PRIMARY KEY, project_id TEXT NOT NULL, parent_id TEXT, slug TEXT NOT NULL, directory TEXT NOT NULL, title TEXT NOT NULL, version TEXT NOT NULL, time_created INTEGER NOT NULL, time_updated INTEGER NOT NULL);
                 CREATE TABLE message (id TEXT PRIMARY KEY, session_id TEXT NOT NULL, time_created INTEGER NOT NULL, time_updated INTEGER NOT NULL, data TEXT NOT NULL);
                 CREATE TABLE part (id TEXT PRIMARY KEY, message_id TEXT NOT NULL, session_id TEXT NOT NULL, time_created INTEGER NOT NULL, time_updated INTEGER NOT NULL, data TEXT NOT NULL);",
            )
            .unwrap();
            conn.execute(
                "INSERT INTO session VALUES ('ses_oc_wr', 'p1', NULL, 's1', '/tmp/proj', 'OC WR', '1.0', 1000, 2000)",
                [],
            )
            .unwrap();
            conn.execute(
                "INSERT INTO message VALUES ('m1', 'ses_oc_wr', 1100, 1100, ?1)",
                params![r#"{"role":"user"}"#],
            )
            .unwrap();
            conn.execute(
                "INSERT INTO part VALUES ('p1', 'm1', 'ses_oc_wr', 1100, 1100, ?1)",
                params![r#"{"type":"text","text":"Run check"}"#],
            )
            .unwrap();
            conn.execute(
                "INSERT INTO message VALUES ('m2', 'ses_oc_wr', 1200, 1500, ?1)",
                params![r#"{"role":"assistant"}"#],
            )
            .unwrap();
            conn.execute(
                "INSERT INTO part VALUES ('p2', 'm2', 'ses_oc_wr', 1210, 1210, ?1)",
                params![r#"{"type":"reasoning","text":"Checking Cargo status"}"#],
            )
            .unwrap();
            conn.execute(
                "INSERT INTO part VALUES ('p3', 'm2', 'ses_oc_wr', 1300, 1300, ?1)",
                params![r#"{"type":"tool","tool":"bash","callID":"c1","state":{"status":"completed","input":{"command":"cargo check"},"output":"ok"}}"#],
            )
            .unwrap();
            conn.execute(
                "INSERT INTO part VALUES ('p4', 'm2', 'ses_oc_wr', 1400, 1400, ?1)",
                params![r#"{"type":"text","text":"All green."}"#],
            )
            .unwrap();
        }

        // Gemini CLI fixture
        let gm_root = tmp.path().join("gemini_tmp");
        fs::create_dir_all(gm_root.join("proj/chats")).unwrap();
        fs::write(
            gm_root.join("proj/chats/session-2026-12-05T10-00-gemwr123.json"),
            serde_json::json!({
                "sessionId": "gemwr123-full",
                "startTime": "2026-12-05T10:00:00Z",
                "lastUpdated": "2026-12-05T10:01:00Z",
                "messages": [
                    {"id":"u1","type":"user","timestamp":"2026-12-05T10:00:01Z","content":"Inspect files"},
                    {
                        "id":"g1",
                        "type":"gemini",
                        "timestamp":"2026-12-05T10:00:05Z",
                        "thoughts":[{"subject":"Plan","description":"Read Cargo.toml"}],
                        "toolCalls":[{"id":"tc1","name":"read_file","args":{"path":"Cargo.toml"},"status":"success","resultDisplay":"[workspace]"}],
                        "content":"Inspected Cargo.toml."
                    }
                ]
            })
            .to_string(),
        )
        .unwrap();

        let mut cfg = SessionGraphConfig::isolated(tmp.path().join("sg.db"));
        cfg.opencode_db_path = Some(oc_db);
        cfg.gemini_root = Some(gm_root);

        let oc_res = read_work_record_with_config(
            &cfg,
            &WorkRecordRequest {
                source: Some("opencode".to_owned()),
                session_id: "ses_oc_wr".to_owned(),
                target_time_ms: None,
                message_content: Some("All green.".to_owned()),
                max_steps: None,
            },
        );
        assert!(oc_res.available);
        assert_eq!(oc_res.steps.len(), 3);
        assert_eq!(oc_res.steps[0].kind, WorkStepKind::Thinking);
        assert_eq!(oc_res.steps[0].text.as_deref(), Some("Checking Cargo status"));
        assert_eq!(oc_res.steps[1].tool_name.as_deref(), Some("bash"));
        assert_eq!(oc_res.steps[2].tool_output.as_deref(), Some("ok"));

        let gm_res = read_work_record_with_config(
            &cfg,
            &WorkRecordRequest {
                source: Some("gemini".to_owned()),
                session_id: "gemwr123-full".to_owned(),
                target_time_ms: None,
                message_content: Some("Inspected Cargo.toml.".to_owned()),
                max_steps: None,
            },
        );
        assert!(gm_res.available);
        assert_eq!(gm_res.steps.len(), 3);
        assert_eq!(gm_res.steps[0].kind, WorkStepKind::Thinking);
        assert_eq!(gm_res.steps[0].text.as_deref(), Some("Plan: Read Cargo.toml"));
        assert_eq!(gm_res.steps[1].tool_name.as_deref(), Some("read_file"));
        assert_eq!(gm_res.steps[2].tool_output.as_deref(), Some("[workspace]"));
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
    }
}
