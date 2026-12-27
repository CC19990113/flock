//! Deterministic offline L1 session digest chunker and 4-dimension extractor.
//!
//! Splits a session's chronological entries into bounded turn/entry windows and extracts:
//! 1. `intent`: first/core user intent (~100 chars)
//! 2. `conclusion`: final substantive assistant conclusion (~100 chars)
//! 3. `errors`: up to 3 deduplicated error fingerprints (~80 chars each) from tool_result/tool/assistant
//! 4. `files`: up to 8 deduplicated touched/referenced file paths
//!
//! Runs 100% locally in pure Rust with zero network or LLM calls.

use std::collections::{HashMap, HashSet};

use serde_json::Value;

use crate::parse::ParsedEntry;

/// Target number of turns per digest chunk when `turn` metadata is available.
const TARGET_TURNS_PER_CHUNK: usize = 5;
/// Soft turn count at which a chunk also splits if accumulated text is already substantial.
const SOFT_TURNS_PER_CHUNK: usize = 4;
/// Character threshold (UTF-8 scalar count) to cut at a turn boundary.
const TARGET_CHUNK_CHARS: usize = 4_000;
/// Hard character threshold to split even inside a very long single turn or turnless run.
const HARD_CHUNK_CHARS: usize = 6_000;
/// Entry count threshold when `turn` metadata is absent.
const TARGET_ENTRIES_NO_TURN: usize = 12;
/// Earlier user-boundary alignment threshold when `turn` metadata is absent.
const SOFT_ENTRIES_NO_TURN: usize = 8;
/// Hard entry cap per chunk when `turn` metadata is mixed or noisy.
const HARD_ENTRIES_PER_CHUNK: usize = 24;

/// Maximum UTF-8 characters for `intent` and `conclusion` dimensions.
const MAX_INTENT_CHARS: usize = 100;
const MAX_CONCLUSION_CHARS: usize = 100;
/// Maximum UTF-8 characters per extracted error fingerprint.
const MAX_ERROR_FINGERPRINT_CHARS: usize = 80;
/// Maximum number of deduplicated error fingerprints kept per chunk.
const MAX_ERRORS_PER_CHUNK: usize = 3;
/// Maximum number of deduplicated file paths kept per chunk.
const MAX_FILES_PER_CHUNK: usize = 8;
/// Strict upper bound on `digest_text` in UTF-8 characters.
pub const MAX_DIGEST_TEXT_CHARS: usize = 280;

/// Borrowed entry view shared between in-memory [`ParsedEntry`] and SQLite backfill rows.
#[derive(Debug, Clone, Copy)]
pub struct DigestInputEntry<'a> {
    pub seq: i64,
    pub time: i64,
    pub turn: Option<i64>,
    pub kind: &'a str,
    pub text: &'a str,
}

impl<'a> From<&'a ParsedEntry> for DigestInputEntry<'a> {
    fn from(entry: &'a ParsedEntry) -> Self {
        Self {
            seq: entry.seq,
            time: entry.time,
            turn: entry.turn,
            kind: entry.kind,
            text: &entry.text,
        }
    }
}

/// One deterministic L1 digest chunk ready for persistence in `session_digest` and `digest_fts`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionDigestChunk {
    pub chunk_idx: i64,
    pub start_seq: i64,
    pub end_seq: i64,
    pub start_turn: Option<i64>,
    pub end_turn: Option<i64>,
    pub start_time: i64,
    pub end_time: i64,
    pub intent: String,
    pub conclusion: String,
    pub errors: String,
    pub files: Vec<String>,
    pub files_json: String,
    pub digest_text: String,
    pub fts_source_text: String,
}

/// Extract deterministic L1 digest chunks from an in-memory [`ParsedSession`] entry slice.
pub fn extract_session_digests(
    title: Option<&str>,
    entries: &[ParsedEntry],
) -> Vec<SessionDigestChunk> {
    extract_session_digests_with_workspace(title, "", entries)
}

/// Extract deterministic L1 digest chunks with workspace-relative path normalization.
pub fn extract_session_digests_with_workspace(
    title: Option<&str>,
    workspace: &str,
    entries: &[ParsedEntry],
) -> Vec<SessionDigestChunk> {
    let inputs: Vec<DigestInputEntry<'_>> = entries.iter().map(DigestInputEntry::from).collect();
    extract_digests_from_entries_with_workspace(title, workspace, &inputs)
}

/// Extract deterministic L1 digest chunks from borrowed [`DigestInputEntry`] rows.
pub fn extract_digests_from_entries(
    title: Option<&str>,
    entries: &[DigestInputEntry<'_>],
) -> Vec<SessionDigestChunk> {
    extract_digests_from_entries_with_workspace(title, "", entries)
}

/// Extract deterministic L1 digest chunks from borrowed [`DigestInputEntry`] rows with
/// workspace-relative path normalization and turn-intent carry-forward.
pub fn extract_digests_from_entries_with_workspace(
    title: Option<&str>,
    workspace: &str,
    entries: &[DigestInputEntry<'_>],
) -> Vec<SessionDigestChunk> {
    if entries.is_empty() {
        return Vec::new();
    }

    let substantive: Vec<DigestInputEntry<'_>> = entries
        .iter()
        .copied()
        .filter(|e| e.kind != "title")
        .collect();

    if substantive.is_empty() {
        // Session has only title metadata entries: emit a single compact chunk so
        // incremental/backfill passes treat the session as indexed.
        return vec![build_chunk(0, title, workspace, None, entries)];
    }

    let slices = partition_chunks(&substantive);
    let mut out: Vec<SessionDigestChunk> = Vec::with_capacity(slices.len());
    let mut last_turn: Option<i64> = None;
    let mut last_turn_intent = String::new();

    for (idx, slice) in slices.into_iter().enumerate() {
        let slice_start_turn = slice.iter().filter_map(|e| e.turn).min();
        let carried_intent = if !last_turn_intent.is_empty()
            && slice_start_turn.is_some()
            && slice_start_turn == last_turn
        {
            Some(last_turn_intent.as_str())
        } else {
            None
        };
        let chunk = build_chunk(idx as i64, title, workspace, carried_intent, slice);
        if !chunk.intent.is_empty() {
            last_turn_intent = chunk.intent.clone();
        }
        if let Some(et) = chunk.end_turn {
            last_turn = Some(et);
        }
        out.push(chunk);
    }
    out
}

fn partition_chunks<'a>(entries: &'a [DigestInputEntry<'a>]) -> Vec<&'a [DigestInputEntry<'a>]> {
    let has_turns = entries.iter().any(|e| e.turn.is_some());
    let mut chunks = Vec::new();
    let mut start = 0usize;
    let mut chunk_chars = 0usize;
    let mut turns_seen = 0usize;
    let mut last_turn: Option<i64> = None;

    for (idx, entry) in entries.iter().enumerate() {
        let entry_chars = entry.text.chars().count();
        if idx > start {
            let chunk_len = idx - start;
            let should_cut = if has_turns {
                let turn_changed =
                    matches!((last_turn, entry.turn), (Some(prev), Some(curr)) if curr != prev);
                if turn_changed {
                    turns_seen >= TARGET_TURNS_PER_CHUNK
                        || (turns_seen >= SOFT_TURNS_PER_CHUNK && chunk_chars >= 2_500)
                        || chunk_chars >= TARGET_CHUNK_CHARS
                } else {
                    (chunk_chars >= HARD_CHUNK_CHARS && chunk_len >= 4)
                        || chunk_len >= HARD_ENTRIES_PER_CHUNK
                }
            } else {
                chunk_len >= TARGET_ENTRIES_NO_TURN
                    || (chunk_len >= SOFT_ENTRIES_NO_TURN && entry.kind == "user")
                    || (chunk_chars >= TARGET_CHUNK_CHARS
                        && (chunk_len >= 2 || entry.kind == "user"))
                    || chunk_chars >= HARD_CHUNK_CHARS
            };

            if should_cut {
                chunks.push(&entries[start..idx]);
                start = idx;
                chunk_chars = 0;
                turns_seen = 0;
                last_turn = None;
            }
        }

        chunk_chars = chunk_chars.saturating_add(entry_chars);
        if let Some(turn) = entry.turn
            && last_turn != Some(turn)
        {
            turns_seen += 1;
            last_turn = Some(turn);
        }
    }

    if start < entries.len() {
        chunks.push(&entries[start..]);
    }
    chunks
}

fn build_chunk(
    chunk_idx: i64,
    title: Option<&str>,
    workspace: &str,
    carried_intent: Option<&str>,
    entries: &[DigestInputEntry<'_>],
) -> SessionDigestChunk {
    let start_seq = entries.iter().map(|e| e.seq).min().unwrap_or(0);
    let end_seq = entries.iter().map(|e| e.seq).max().unwrap_or(0);
    let start_turn = entries.iter().filter_map(|e| e.turn).min();
    let end_turn = entries.iter().filter_map(|e| e.turn).max();
    let start_time = entries.iter().map(|e| e.time).min().unwrap_or(0);
    let end_time = entries.iter().map(|e| e.time).max().unwrap_or(0);

    let extracted_intent = extract_intent(chunk_idx, title, entries);
    let intent = if !extracted_intent.is_empty() {
        extracted_intent
    } else if let Some(carried) = carried_intent.filter(|s| !s.is_empty()) {
        carried.to_owned()
    } else {
        String::new()
    };
    let conclusion = extract_conclusion(entries);
    let errors = extract_errors(entries);
    let files = extract_files(entries, workspace);
    let files_json = serde_json::to_string(&files).unwrap_or_else(|_| "[]".to_owned());

    let digest_text = assemble_digest_text(
        title,
        entries,
        &intent,
        &conclusion,
        &errors,
        &files,
    );
    let fts_source_text = build_fts_source_text(
        title,
        &intent,
        &conclusion,
        &errors,
        &files,
        &digest_text,
    );

    SessionDigestChunk {
        chunk_idx,
        start_seq,
        end_seq,
        start_turn,
        end_turn,
        start_time,
        end_time,
        intent,
        conclusion,
        errors,
        files,
        files_json,
        digest_text,
        fts_source_text,
    }
}

/// Build compact FTS5 source text for `entry_fts`.
///
/// For `tool` and `tool_result` entries, emits only a compact summary (tool name + extracted
/// paths + strong error lines + head/tail preview, capped at <= 400 UTF-8 chars) to dramatically
/// reduce index bloat and search noise.
pub fn build_entry_fts_text(kind: &str, text: &str) -> String {
    if kind != "tool" && kind != "tool_result" {
        return text.to_owned();
    }
    const MAX_TOOL_FTS_CHARS: usize = 400;
    let mut parts: Vec<String> = Vec::new();
    if kind == "tool" {
        let (tool_name, paths) = extract_touched_paths(text);
        if !tool_name.is_empty() {
            parts.push(truncate_chars_with_ellipsis(&tool_name, 48));
        }
        if !paths.is_empty() {
            parts.push(paths.iter().take(4).cloned().collect::<Vec<_>>().join(" "));
        }
    } else if let Some(rest) = text.trim_start().strip_prefix('[')
        && let Some(end) = rest.find(']')
        && end <= 64
    {
        parts.push(rest[..end].to_owned());
    }

    let mut err_lines: Vec<String> = Vec::new();
    for raw in text.lines() {
        let line = clean_inline_prose(raw);
        if !line.is_empty() && line_has_error_signal(&line) {
            err_lines.push(truncate_chars_with_ellipsis(&line, 96));
            if err_lines.len() >= 2 {
                break;
            }
        }
    }
    if !err_lines.is_empty() {
        parts.push(err_lines.join(" | "));
    }

    let cleaned = clean_inline_prose(text);
    if !cleaned.is_empty() {
        let current_len: usize = parts.iter().map(|s| s.chars().count() + 1).sum();
        let rem = MAX_TOOL_FTS_CHARS.saturating_sub(current_len);
        if rem >= 32 {
            let char_count = cleaned.chars().count();
            if char_count <= rem {
                parts.push(cleaned);
            } else {
                let half = rem.saturating_sub(3) / 2;
                let head: String = cleaned.chars().take(half).collect();
                let tail: String = cleaned
                    .chars()
                    .skip(char_count.saturating_sub(half))
                    .collect();
                parts.push(format!("{head} … {tail}"));
            }
        }
    }

    truncate_chars_with_ellipsis(&parts.join(" "), MAX_TOOL_FTS_CHARS)
}

/// Build the FTS5 source string tokenized into `digest_fts`.
pub fn build_fts_source_text(
    title: Option<&str>,
    intent: &str,
    conclusion: &str,
    errors: &str,
    files: &[String],
    digest_text: &str,
) -> String {
    let mut parts: Vec<String> = Vec::new();
    if let Some(t) = title.map(str::trim).filter(|s| !s.is_empty()) {
        parts.push(t.to_owned());
    }
    if !intent.trim().is_empty() {
        parts.push(intent.trim().to_owned());
    }
    if !conclusion.trim().is_empty() {
        parts.push(conclusion.trim().to_owned());
    }
    if !errors.trim().is_empty() {
        parts.push(errors.trim().to_owned());
    }
    if !files.is_empty() {
        parts.push(files.join(" "));
    }
    if parts.is_empty() && !digest_text.trim().is_empty() {
        parts.push(digest_text.trim().to_owned());
    }
    parts.join("\n")
}

// ---------------------------------------------------------------------------------------------
// Dimension 1: intent (~100 chars)
// ---------------------------------------------------------------------------------------------

fn extract_intent(
    chunk_idx: i64,
    title: Option<&str>,
    entries: &[DigestInputEntry<'_>],
) -> String {
    let user_texts: Vec<String> = entries
        .iter()
        .filter(|e| e.kind == "user")
        .map(|e| clean_inline_prose(e.text))
        .filter(|s| !s.is_empty())
        .collect();

    if let Some(first) = user_texts.first() {
        let chosen = if is_trivial_ack(first) {
            user_texts
                .iter()
                .find(|s| !is_trivial_ack(s))
                .unwrap_or(first)
        } else {
            first
        };
        return truncate_chars_with_ellipsis(chosen, MAX_INTENT_CHARS);
    }

    if let Some(link) = entries
        .iter()
        .find(|e| e.kind == "session_link")
        .map(|e| clean_inline_prose(e.text))
        .filter(|s| !s.is_empty())
    {
        return truncate_chars_with_ellipsis(&link, MAX_INTENT_CHARS);
    }

    if chunk_idx == 0
        && let Some(t) = title.map(clean_inline_prose).filter(|s| !s.is_empty())
    {
        return truncate_chars_with_ellipsis(&t, MAX_INTENT_CHARS);
    }

    String::new()
}

fn is_trivial_ack(s: &str) -> bool {
    let lower = s.trim().to_ascii_lowercase();
    if lower.chars().count() < 12
        && matches!(
            lower.as_str(),
            "ok" | "okay"
                | "yes"
                | "no"
                | "y"
                | "n"
                | "continue"
                | "proceed"
                | "go"
                | "go on"
                | "done"
                | "thanks"
                | "thank you"
                | "好"
                | "好的"
                | "继续"
                | "嗯"
                | "是"
                | "行"
                | "谢谢"
                | "可以"
        )
    {
        return true;
    }
    false
}

// ---------------------------------------------------------------------------------------------
// Dimension 2: conclusion (~100 chars)
// ---------------------------------------------------------------------------------------------

fn extract_conclusion(entries: &[DigestInputEntry<'_>]) -> String {
    let mut fallback: Option<String> = None;

    for entry in entries.iter().rev().filter(|e| e.kind == "assistant") {
        let candidate = extract_last_substantive_paragraph(entry.text);
        if candidate.is_empty() {
            continue;
        }
        if is_trivial_ack(&candidate) {
            fallback.get_or_insert(candidate);
            continue;
        }
        return truncate_chars_with_ellipsis(&candidate, MAX_CONCLUSION_CHARS);
    }

    fallback
        .map(|s| truncate_chars_with_ellipsis(&s, MAX_CONCLUSION_CHARS))
        .unwrap_or_default()
}

fn extract_last_substantive_paragraph(text: &str) -> String {
    let mut paragraphs: Vec<String> = Vec::new();
    let mut current: Vec<&str> = Vec::new();
    let mut in_code_fence = false;

    for raw_line in text.lines() {
        let line = raw_line.trim();
        if line.starts_with("```") {
            in_code_fence = !in_code_fence;
            if !current.is_empty() {
                paragraphs.push(clean_inline_prose(&current.join(" ")));
                current.clear();
            }
            continue;
        }
        if in_code_fence {
            continue;
        }
        if line.is_empty() || is_horizontal_rule(line) {
            if !current.is_empty() {
                paragraphs.push(clean_inline_prose(&current.join(" ")));
                current.clear();
            }
            continue;
        }
        current.push(line);
    }
    if !current.is_empty() {
        paragraphs.push(clean_inline_prose(&current.join(" ")));
    }

    paragraphs.retain(|p| !p.is_empty());
    if paragraphs.is_empty() {
        return clean_inline_prose(text);
    }

    let last = paragraphs.pop().unwrap_or_default();
    if last.chars().count() < 16
        && let Some(prev) = paragraphs.pop()
    {
        return format!("{prev} {last}");
    }
    last
}

fn is_horizontal_rule(line: &str) -> bool {
    let trimmed = line.trim();
    trimmed.len() >= 3 && trimmed.chars().all(|c| matches!(c, '-' | '=' | '*' | '_'))
}

// ---------------------------------------------------------------------------------------------
// Dimension 3: errors (max 3 deduplicated fingerprints, ~80 chars each)
// ---------------------------------------------------------------------------------------------

fn extract_errors(entries: &[DigestInputEntry<'_>]) -> String {
    let mut fingerprints: Vec<String> = Vec::new();
    let mut seen_keys: HashSet<String> = HashSet::new();

    // Prioritize tool_result first, then tool, then assistant so factual runtime errors
    // keep precedence over prose mentions.
    for target_kind in ["tool_result", "tool", "assistant"] {
        for entry in entries.iter().filter(|e| e.kind == target_kind) {
            for raw_line in entry.text.lines() {
                let line = clean_inline_prose(raw_line);
                if line.is_empty() || !line_has_error_signal(&line) {
                    continue;
                }
                let trimmed = line
                    .trim_start_matches(['-', '*', '>', '•', ' '])
                    .trim();
                if trimmed.is_empty() {
                    continue;
                }
                let fp = truncate_chars_with_ellipsis(trimmed, MAX_ERROR_FINGERPRINT_CHARS);
                let dedupe_key = error_dedupe_key(&fp);
                if dedupe_key.is_empty() || !seen_keys.insert(dedupe_key) {
                    continue;
                }
                fingerprints.push(fp);
                if fingerprints.len() >= MAX_ERRORS_PER_CHUNK {
                    return fingerprints.join(" | ");
                }
            }
        }
    }

    fingerprints.join(" | ")
}

pub(crate) fn line_has_error_signal(line: &str) -> bool {
    let mut scrubbed = line.to_ascii_lowercase();
    for benign in [
        "0 failed",
        "0 error",
        "0 errors",
        "0 warning",
        "0 warnings",
        "no error",
        "no errors",
        "without error",
        "without errors",
        "error: 0",
        "errors: 0",
        "errors: []",
        "exit code 0",
        "exited with code 0",
        "exit status 0",
        "exit=0",
        "\"iserror\":false",
        "\"iserror\": false",
        "\"is_error\":false",
        "\"is_error\": false",
        "0 个失败",
        "无报错",
        "没有报错",
        "未失败",
        "不失败",
    ] {
        if scrubbed.contains(benign) {
            scrubbed = scrubbed.replace(benign, " ");
        }
    }

    // Explicit non-zero exit codes (e.g., `exit code 1`, `exited with code 101`, `exit status 2`).
    for marker in [
        "exited with code",
        "exit status",
        "exit code",
        "exit_code",
        "returncode",
    ] {
        let mut from = 0usize;
        while let Some(pos) = scrubbed[from..].find(marker) {
            let after = from + pos + marker.len();
            let rest = scrubbed[after..].trim_start_matches(|c: char| {
                c.is_ascii_whitespace() || matches!(c, ':' | '=' | '"' | '\'')
            });
            if let Some(code) = parse_leading_nonzero_int(rest)
                && code != 0
            {
                return true;
            }
            from = after;
        }
    }

    // Strong structured / runtime / compiler error signatures.
    for phrase in [
        "error[e",
        "panicked at",
        "panicking at",
        "rust_backtrace",
        "traceback (most recent call last)",
        "stack trace:",
        "assertion failed",
        "test result: failed",
        "status=error",
        "status=failed",
        "level=error",
        "\"iserror\":true",
        "\"iserror\": true",
        "\"is_error\":true",
        "\"is_error\": true",
        "[error]",
        "fatal:",
        "exception:",
        "typeerror:",
        "referenceerror:",
        "syntaxerror:",
        "valueerror:",
        "keyerror:",
        "attributeerror:",
        "runtimeerror:",
        "ioerror:",
        "oserror:",
        "segmentation fault",
        "sigsegv",
        "sigabrt",
    ] {
        if scrubbed.contains(phrase) {
            return true;
        }
    }

    // Case-sensitive `FAILED` / `ERROR:` / `[... error]` markers reduce prose false positives.
    if contains_ascii_word(line, "FAILED") || line.trim_start().starts_with("FAIL ") {
        return true;
    }
    if line.trim_start().starts_with("error:")
        || line.trim_start().starts_with("ERROR:")
        || line.trim_start().starts_with("Error:")
    {
        return true;
    }
    if let Some(open) = line.trim_start().strip_prefix('[')
        && let Some(close) = open.find(']')
        && close <= 64
        && open[..close].to_ascii_lowercase().split_whitespace().any(|t| t == "error" || t == "failed")
    {
        return true;
    }

    // Strong errno / syscall failures.
    for kw in [
        "errno",
        "enoent",
        "eacces",
        "econnrefused",
        "etimedout",
        "eaddrinuse",
        "econnreset",
        "eperm",
    ] {
        if contains_ascii_word(&scrubbed, kw) {
            return true;
        }
    }

    // Strong Chinese error evidence (require colon or explicit compound phrase rather than prose mention).
    for zh in [
        "报错：",
        "报错:",
        "错误：",
        "错误:",
        "异常：",
        "异常:",
        "失败：",
        "失败:",
        "崩溃：",
        "崩溃:",
        "编译报错",
        "编译失败",
        "构建失败",
        "测试失败",
        "执行失败",
        "运行失败",
        "连接失败",
        "请求失败",
        "索引失败",
    ] {
        if scrubbed.contains(zh) {
            return true;
        }
    }

    false
}

fn parse_leading_nonzero_int(s: &str) -> Option<i64> {
    let bytes = s.as_bytes();
    if bytes.is_empty() {
        return None;
    }
    let mut end = 0usize;
    if bytes[0] == b'-' {
        if bytes.len() < 2 || !bytes[1].is_ascii_digit() {
            return None;
        }
        end = 1;
    } else if !bytes[0].is_ascii_digit() {
        return None;
    }
    while end < bytes.len() && bytes[end].is_ascii_digit() {
        end += 1;
    }
    if end < bytes.len() && (bytes[end].is_ascii_alphabetic() || bytes[end] == b'_') {
        return None;
    }
    s[..end].parse::<i64>().ok()
}

fn contains_ascii_word(haystack: &str, needle: &str) -> bool {
    let bytes = haystack.as_bytes();
    let nlen = needle.len();
    if nlen == 0 || bytes.len() < nlen {
        return false;
    }
    let is_ident = |b: u8| b.is_ascii_alphanumeric() || b == b'_';
    let mut start = 0usize;
    while let Some(pos) = haystack[start..].find(needle) {
        let abs = start + pos;
        let before_ok = abs == 0 || !is_ident(bytes[abs - 1]);
        let after_idx = abs + nlen;
        let after_ok = after_idx >= bytes.len() || !is_ident(bytes[after_idx]);
        if before_ok && after_ok {
            return true;
        }
        start = abs + 1;
    }
    false
}

fn error_dedupe_key(fp: &str) -> String {
    let lower = fp.to_ascii_lowercase();
    lower
        .chars()
        .filter(|c| !c.is_whitespace())
        .take(48)
        .collect()
}

// ---------------------------------------------------------------------------------------------
// Dimension 4: files (extract_touched_paths + source path scanning, Top 8)
// ---------------------------------------------------------------------------------------------

const TOUCHED_PATH_KEYS: &[&str] = &[
    "path",
    "Path",
    "file_path",
    "filePath",
    "TargetFile",
    "target_file",
    "filename",
    "file",
    "Directory",
    "directory",
    "SearchDirectory",
    "AbsolutePath",
    "old_path",
    "new_path",
    "notebook_path",
    "relative_path",
    "TargetDir",
    "target_dir",
];

const TOUCHED_PATH_ARRAY_KEYS: &[&str] = &["paths", "files", "target_files", "TargetFiles"];

/// Extract the tool name and file/directory paths referenced in a `tool` entry.
///
/// Handles structured JSON arguments, truncated JSON prefix arguments, `apply_patch`
/// markers, and unified diff headers.
/// Whether `path` refers to a virtual OS device or placeholder rather than a real file.
pub fn is_virtual_device_path(path: &str) -> bool {
    let trimmed = path.trim();
    if trimmed.is_empty() {
        return true;
    }
    let lower = trimmed.replace('\\', "/").to_ascii_lowercase();
    matches!(
        lower.as_str(),
        "/dev/null"
            | "/dev/zero"
            | "/dev/stdin"
            | "/dev/stdout"
            | "/dev/stderr"
            | "/dev/tty"
            | "/dev/urandom"
            | "/dev/random"
            | "nul"
            | "null"
            | "undefined"
            | "con"
            | "prn"
            | "aux"
            | "//./nul"
    )
}

/// Normalize `path` relative to `workspace` when it resides inside `workspace`.
pub fn normalize_path_relative_to_workspace(path: &str, workspace: &str) -> String {
    let cleaned = normalize_candidate_path(path);
    if cleaned.is_empty() || is_virtual_device_path(&cleaned) {
        return String::new();
    }
    let ws = workspace.trim().replace('\\', "/");
    let ws = ws.trim_end_matches('/');
    if ws.is_empty() || ws == "/" {
        return cleaned;
    }
    let norm_path = cleaned.replace('\\', "/");
    let prefix = format!("{ws}/");
    if cfg!(windows) {
        let lp = norm_path.to_ascii_lowercase();
        let lpre = prefix.to_ascii_lowercase();
        if lp.starts_with(&lpre) && norm_path.len() > prefix.len() {
            return norm_path[prefix.len()..].to_owned();
        }
    } else if let Some(rel) = norm_path.strip_prefix(&prefix)
        && !rel.is_empty()
    {
        return rel.to_owned();
    }
    cleaned
}

fn extract_touched_paths_inner(tool_text: &str) -> (String, Vec<String>) {
    let trimmed = tool_text.trim();
    let (tool_name, rest) = match trimmed.split_once(char::is_whitespace) {
        Some((name, args)) => (name.to_owned(), args.trim()),
        None => return (trimmed.to_owned(), Vec::new()),
    };

    let mut paths: Vec<String> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    let mut push_unique = |raw: &str| {
        let cleaned = raw.trim().trim_matches('"').trim();
        if !cleaned.is_empty()
            && !is_virtual_device_path(cleaned)
            && seen.insert(cleaned.to_owned())
        {
            paths.push(cleaned.to_owned());
        }
    };

    if let Ok(Value::Object(obj)) = serde_json::from_str::<Value>(rest) {
        for key in TOUCHED_PATH_KEYS {
            if let Some(raw) = obj.get(*key).and_then(Value::as_str) {
                push_unique(raw);
            }
        }
        for key in TOUCHED_PATH_ARRAY_KEYS {
            if let Some(arr) = obj.get(*key).and_then(Value::as_array) {
                for item in arr {
                    if let Some(raw) = item.as_str() {
                        push_unique(raw);
                    }
                }
            }
        }
    } else if rest.starts_with('{') {
        // Fallback for tool arguments clipped mid-JSON by `tool_call_chars`:
        // extract `"<known_key>":"<value>"` pairs directly.
        for key in TOUCHED_PATH_KEYS {
            let needle = format!("\"{key}\"");
            let mut search_from = 0usize;
            while let Some(pos) = rest[search_from..].find(&needle) {
                let after_key = search_from + pos + needle.len();
                let tail = rest[after_key..].trim_start();
                if let Some(after_colon) = tail.strip_prefix(':') {
                    let after_colon = after_colon.trim_start();
                    if let Some(quoted) = after_colon.strip_prefix('"')
                        && let Some(val) = read_json_string_prefix(quoted)
                    {
                        push_unique(&val);
                    }
                }
                search_from = after_key;
            }
        }
    }

    // Parse `apply_patch` and unified diff file markers.
    for line in rest.lines() {
        let l = line.trim();
        for prefix in [
            "*** Update File: ",
            "*** Add File: ",
            "*** Delete File: ",
            "*** Move to: ",
            "+++ b/",
            "--- a/",
        ] {
            if let Some(p) = l.strip_prefix(prefix) {
                let p = p.trim();
                if !p.is_empty() && p != "/dev/null" {
                    push_unique(p);
                }
            }
        }
    }

    (tool_name, paths)
}

/// Extract the tool name and non-virtual file/directory paths referenced in a `tool` entry.
pub(crate) fn extract_touched_paths(tool_text: &str) -> (String, Vec<String>) {
    extract_touched_paths_inner(tool_text)
}

fn read_json_string_prefix(after_open_quote: &str) -> Option<String> {
    let mut out = String::new();
    let mut chars = after_open_quote.chars();
    while let Some(ch) = chars.next() {
        match ch {
            '"' => return (!out.is_empty()).then_some(out),
            '\\' => match chars.next()? {
                '"' => out.push('"'),
                '\\' => out.push('\\'),
                '/' => out.push('/'),
                'n' | 'r' | 't' => return None,
                other => out.push(other),
            },
            c if c.is_control() => return None,
            c => out.push(c),
        }
    }
    None
}

fn extract_files(entries: &[DigestInputEntry<'_>], workspace: &str) -> Vec<String> {
    struct PathScore {
        score: usize,
        first_seen: usize,
    }

    let mut scores: HashMap<String, PathScore> = HashMap::new();
    let mut seq_order = 0usize;

    let mut add_score = |path: String, weight: usize| {
        let entry = scores.entry(path).or_insert_with(|| {
            let idx = seq_order;
            seq_order += 1;
            PathScore {
                score: 0,
                first_seen: idx,
            }
        });
        entry.score = entry.score.saturating_add(weight);
    };

    for entry in entries {
        if entry.kind == "tool" {
            let (_, touched) = extract_touched_paths(entry.text);
            for path in touched {
                let cleaned = normalize_path_relative_to_workspace(&path, workspace);
                if !cleaned.is_empty() {
                    add_score(cleaned, 10);
                }
            }
        }
        for scanned in scan_source_paths(entry.text) {
            let cleaned = normalize_path_relative_to_workspace(&scanned, workspace);
            if !cleaned.is_empty() {
                let weight = if cleaned.contains('/') { 3 } else { 2 };
                add_score(cleaned, weight);
            }
        }
    }

    let mut ranked: Vec<(String, PathScore)> = scores.into_iter().collect();
    ranked.sort_by(|(pa, sa), (pb, sb)| {
        sb.score
            .cmp(&sa.score)
            .then_with(|| sa.first_seen.cmp(&sb.first_seen))
            .then_with(|| pa.cmp(pb))
    });
    ranked
        .into_iter()
        .take(MAX_FILES_PER_CHUNK)
        .map(|(p, _)| p)
        .collect()
}

/// Scan free-form text for source/config file paths without false-triggering on URLs,
/// MIME types, or numeric fractions.
pub fn scan_source_paths(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut seen = HashSet::new();

    for raw_token in text.split(|c: char| {
        c.is_whitespace()
            || matches!(
                c,
                '"' | '\'' | '`' | '(' | ')' | '[' | ']' | '{' | '}' | '<' | '>' | ',' | ';'
            )
    }) {
        let token = raw_token.trim_matches(|c: char| matches!(c, ':' | '.' | '!' | '?'));
        if token.is_empty() {
            continue;
        }
        let lower = token.to_ascii_lowercase();
        if lower.starts_with("http://")
            || lower.starts_with("https://")
            || lower.starts_with("ws://")
            || lower.starts_with("wss://")
            || lower.starts_with("mailto:")
            || lower.starts_with("data:")
            || token.contains("://") && !lower.starts_with("file://")
        {
            continue;
        }
        let normalized = normalize_candidate_path(token);
        if is_plausible_source_path(&normalized) && seen.insert(normalized.clone()) {
            out.push(normalized);
        }
    }

    out
}

fn normalize_candidate_path(raw: &str) -> String {
    let mut s = raw.trim();
    if let Some(rest) = s.strip_prefix("file://") {
        s = rest;
    }
    // Strip markdown line anchor `#L123` or `#L12-L34`
    if let Some((before_hash, anchor)) = s.rsplit_once('#')
        && anchor.starts_with('L')
        && anchor[1..]
            .chars()
            .all(|c| c.is_ascii_digit() || c == '-' || c == 'L')
    {
        s = before_hash;
    }
    // Strip trailing `:line` or `:line:col`
    while let Some((head, tail)) = s.rsplit_once(':') {
        if !tail.is_empty() && tail.chars().all(|c| c.is_ascii_digit()) && !head.is_empty() {
            s = head;
        } else {
            break;
        }
    }
    s.trim_end_matches(['/', '\\']).to_owned()
}

fn is_plausible_source_path(path: &str) -> bool {
    let len = path.len();
    if !(3..=240).contains(&len) || path.chars().any(char::is_control) {
        return false;
    }
    if path == "." || path == ".." || path.starts_with("//") || path.starts_with("\\\\") {
        return false;
    }
    if is_virtual_device_path(path) {
        return false;
    }

    let lower = path.to_ascii_lowercase();
    if matches!(
        lower.as_str(),
        "user/message"
            | "assistant/message"
            | "tool/call"
            | "tool/result"
            | "turn/start"
            | "session/title"
            | "application/json"
            | "application/octet-stream"
            | "text/plain"
            | "text/html"
            | "text/markdown"
            | "utf-8"
            | "x86_64/aarch64"
    ) {
        return false;
    }

    let has_known_ext = has_known_file_extension(&lower);
    let is_windows_abs = {
        let bytes = path.as_bytes();
        bytes.len() >= 3
            && bytes[0].is_ascii_alphabetic()
            && bytes[1] == b':'
            && (bytes[2] == b'\\' || bytes[2] == b'/')
    };
    if path.contains('/') || path.contains('\\') {
        let segments: Vec<&str> = path
            .split(['/', '\\'])
            .filter(|seg| !seg.is_empty())
            .collect();
        if segments.len() < 2 {
            return false;
        }
        if segments
            .iter()
            .all(|seg| seg.chars().all(|c| c.is_ascii_digit()))
        {
            return false;
        }
        let valid_chars = path.chars().enumerate().all(|(idx, c)| {
            c.is_ascii_alphanumeric()
                || matches!(c, '/' | '\\' | '.' | '_' | '-' | '@' | '+' | '~')
                || (is_windows_abs && idx == 1 && c == ':')
        });
        if !valid_chars {
            return false;
        }
        let starts_like_path = path.starts_with('/')
            || path.starts_with("./")
            || path.starts_with("../")
            || path.starts_with("~/")
            || path.starts_with(".\\")
            || path.starts_with("..\\")
            || is_windows_abs;
        if starts_like_path || has_known_ext {
            return true;
        }
        // Multi-segment repo paths like `crates/flock-sessiongraph/src`
        return segments.len() >= 3
            || matches!(
                segments.first().copied(),
                Some(
                    "crates"
                        | "apps"
                        | "src"
                        | "tests"
                        | "docs"
                        | "packages"
                        | "scripts"
                        | "assets"
                        | "config"
                )
            );
    }

    // Standalone filenames without `/` must have a known code/config extension and valid stem.
    if !has_known_ext {
        return false;
    }
    let Some((stem, _ext)) = path.rsplit_once('.') else {
        return false;
    };
    !stem.is_empty()
        && !stem.starts_with('.')
        && stem
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.'))
        && stem.chars().any(|c| c.is_ascii_alphabetic())
}

fn has_known_file_extension(lower: &str) -> bool {
    const EXTS: &[&str] = &[
        ".rs", ".ts", ".tsx", ".js", ".jsx", ".mjs", ".cjs", ".py", ".go", ".java", ".kt", ".swift",
        ".c", ".cc", ".cpp", ".h", ".hpp", ".json", ".toml", ".yaml", ".yml", ".md", ".sql", ".sh",
        ".zsh", ".css", ".scss", ".html", ".vue", ".svelte", ".xml", ".proto", ".lock", ".txt",
        ".db", ".sqlite", ".jsonl", ".zstd",
    ];
    EXTS.iter().any(|ext| lower.ends_with(ext))
}

// ---------------------------------------------------------------------------------------------
// Compact digest_text assembly (strictly <= 280 Unicode chars)
// ---------------------------------------------------------------------------------------------

fn assemble_digest_text(
    title: Option<&str>,
    entries: &[DigestInputEntry<'_>],
    intent: &str,
    conclusion: &str,
    errors: &str,
    files: &[String],
) -> String {
    let files_short = format_short_files(files);

    let has_i = !intent.is_empty();
    let has_c = !conclusion.is_empty();
    let has_e = !errors.is_empty();
    let has_f = !files_short.is_empty();

    let active_count = [has_i, has_c, has_e, has_f]
        .into_iter()
        .filter(|b| *b)
        .count();

    if active_count == 0 {
        if let Some(t) = title.map(clean_inline_prose).filter(|s| !s.is_empty()) {
            return truncate_chars_with_ellipsis(&format!("Q: {t}"), MAX_DIGEST_TEXT_CHARS);
        }
        let first_text = entries
            .iter()
            .map(|e| clean_inline_prose(e.text))
            .find(|s| !s.is_empty())
            .unwrap_or_default();
        return truncate_chars_with_ellipsis(&first_text, MAX_DIGEST_TEXT_CHARS);
    }

    // Reserve exact overhead for `"X: "` prefixes (3 chars each) and `" | "` separators (3 chars each).
    let overhead = active_count * 3 + (active_count - 1) * 3;
    let mut remaining = MAX_DIGEST_TEXT_CHARS.saturating_sub(overhead);

    let f_str = if has_f {
        let cap = remaining.min(45);
        let s = truncate_chars_with_ellipsis(&files_short, cap);
        remaining = remaining.saturating_sub(s.chars().count());
        Some(s)
    } else {
        None
    };

    let e_str = if has_e {
        let cap = if has_i || has_c {
            remaining.min(70)
        } else {
            remaining
        };
        let s = truncate_chars_with_ellipsis(errors, cap);
        remaining = remaining.saturating_sub(s.chars().count());
        Some(s)
    } else {
        None
    };

    let (i_str, c_str) = match (has_i, has_c) {
        (true, true) => {
            let i_len = intent.chars().count();
            let c_len = conclusion.chars().count();
            let half = remaining / 2;
            let (i_cap, c_cap) = if i_len <= half {
                (i_len, remaining.saturating_sub(i_len))
            } else if c_len <= half {
                (remaining.saturating_sub(c_len), c_len)
            } else {
                (half, remaining.saturating_sub(half))
            };
            (
                Some(truncate_chars_with_ellipsis(intent, i_cap)),
                Some(truncate_chars_with_ellipsis(conclusion, c_cap)),
            )
        }
        (true, false) => (Some(truncate_chars_with_ellipsis(intent, remaining)), None),
        (false, true) => (None, Some(truncate_chars_with_ellipsis(conclusion, remaining))),
        (false, false) => (None, None),
    };

    let mut sections: Vec<String> = Vec::with_capacity(4);
    if let Some(s) = i_str.filter(|s| !s.is_empty()) {
        sections.push(format!("Q: {s}"));
    }
    if let Some(s) = c_str.filter(|s| !s.is_empty()) {
        sections.push(format!("A: {s}"));
    }
    if let Some(s) = e_str.filter(|s| !s.is_empty()) {
        sections.push(format!("E: {s}"));
    }
    if let Some(s) = f_str.filter(|s| !s.is_empty()) {
        sections.push(format!("F: {s}"));
    }

    let assembled = sections.join(" | ");
    truncate_chars_with_ellipsis(&assembled, MAX_DIGEST_TEXT_CHARS)
}

fn format_short_files(files: &[String]) -> String {
    if files.is_empty() {
        return String::new();
    }
    let mut labels = Vec::new();
    let mut seen = HashSet::new();
    for path in files.iter().take(4) {
        let label = path
            .rsplit(['/', '\\'])
            .find(|s| !s.is_empty())
            .unwrap_or(path.as_str());
        if seen.insert(label.to_owned()) {
            labels.push(label.to_owned());
        }
    }
    labels.join(",")
}

// ---------------------------------------------------------------------------------------------
// Text & UTF-8 boundary helpers
// ---------------------------------------------------------------------------------------------

fn clean_inline_prose(text: &str) -> String {
    let mut out = String::with_capacity(text.len().min(512));
    for word in text.split_whitespace() {
        if !out.is_empty() {
            out.push(' ');
        }
        out.push_str(word);
    }
    out
}

/// Truncate `s` to at most `max_chars` Unicode scalar values on a valid UTF-8 char boundary,
/// appending `…` when truncated while preserving `result.chars().count() <= max_chars`.
pub fn truncate_chars_with_ellipsis(s: &str, max_chars: usize) -> String {
    if max_chars == 0 {
        return String::new();
    }
    if s.chars().count() <= max_chars {
        return s.to_owned();
    }
    if max_chars == 1 {
        return "…".to_owned();
    }
    let end_byte = s
        .char_indices()
        .nth(max_chars - 1)
        .map(|(idx, _)| idx)
        .unwrap_or(s.len());
    let mut out = s[..end_byte].trim_end().to_owned();
    out.push('…');
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(seq: i64, time: i64, turn: Option<i64>, kind: &'static str, text: &str) -> ParsedEntry {
        ParsedEntry {
            seq,
            time,
            turn,
            kind,
            text: text.to_owned(),
            clipped: false,
        }
    }

    #[test]
    fn chunks_by_turns_and_preserves_exact_seq_turn_time_ranges() {
        let mut entries = Vec::new();
        let mut seq = 1;
        for turn in 1..=11 {
            entries.push(entry(seq, turn * 100, Some(turn), "user", &format!("问题 {turn}")));
            seq += 1;
            entries.push(entry(seq, turn * 100 + 50, Some(turn), "assistant", &format!("完成步骤 {turn}")));
            seq += 1;
        }
        entries.push(entry(seq, 2000, None, "title", "测试会话"));

        let chunks = extract_session_digests(Some("测试会话"), &entries);
        assert_eq!(chunks.len(), 3);

        assert_eq!(chunks[0].chunk_idx, 0);
        assert_eq!((chunks[0].start_seq, chunks[0].end_seq), (1, 10));
        assert_eq!((chunks[0].start_turn, chunks[0].end_turn), (Some(1), Some(5)));
        assert_eq!((chunks[0].start_time, chunks[0].end_time), (100, 550));

        assert_eq!(chunks[1].chunk_idx, 1);
        assert_eq!((chunks[1].start_seq, chunks[1].end_seq), (11, 20));
        assert_eq!((chunks[1].start_turn, chunks[1].end_turn), (Some(6), Some(10)));
        assert_eq!((chunks[1].start_time, chunks[1].end_time), (600, 1050));

        assert_eq!(chunks[2].chunk_idx, 2);
        assert_eq!((chunks[2].start_seq, chunks[2].end_seq), (21, 22));
        assert_eq!((chunks[2].start_turn, chunks[2].end_turn), (Some(11), Some(11)));
        assert_eq!((chunks[2].start_time, chunks[2].end_time), (1100, 1150));
    }

    #[test]
    fn chunks_by_entry_count_when_turns_are_absent() {
        let entries: Vec<ParsedEntry> = (1..=25)
            .map(|i| {
                let kind = if i % 2 == 1 { "assistant" } else { "tool" };
                entry(i, i * 10, None, kind, &format!("step {i}"))
            })
            .collect();

        let chunks = extract_session_digests(None, &entries);
        assert_eq!(chunks.len(), 3);
        assert_eq!((chunks[0].start_seq, chunks[0].end_seq), (1, 12));
        assert_eq!((chunks[1].start_seq, chunks[1].end_seq), (13, 24));
        assert_eq!((chunks[2].start_seq, chunks[2].end_seq), (25, 25));
        assert_eq!(chunks[0].start_turn, None);
        assert_eq!(chunks[0].end_turn, None);
    }

    #[test]
    fn chunks_by_accumulated_char_budget() {
        let long_text = "a".repeat(2_200);
        let entries = vec![
            entry(1, 10, Some(1), "user", &long_text),
            entry(2, 20, Some(1), "assistant", "ok"),
            entry(3, 30, Some(2), "user", &long_text),
            entry(4, 40, Some(2), "assistant", "done"),
            entry(5, 50, Some(3), "user", "next"),
            entry(6, 60, Some(3), "assistant", "final"),
        ];

        let chunks = extract_session_digests(None, &entries);
        assert_eq!(chunks.len(), 2);
        assert_eq!((chunks[0].start_turn, chunks[0].end_turn), (Some(1), Some(2)));
        assert_eq!((chunks[1].start_turn, chunks[1].end_turn), (Some(3), Some(3)));
    }

    #[test]
    fn extracts_four_dimensions_and_caps_digest_text_utf8_safely() {
        let entries = vec![
            entry(1, 100, Some(1), "user", "请修复 crates/flock-sessiongraph/src/write.rs 中的增量索引和 UTF-8 截断 panic 问题"),
            entry(
                2,
                110,
                Some(1),
                "tool",
                r#"read_file {"AbsolutePath":"/Users/admin/www/flock/crates/flock-sessiongraph/src/write.rs","StartLine":1}"#,
            ),
            entry(
                3,
                120,
                Some(1),
                "tool_result",
                "[cargo error] error[E0308]: mismatched types in crates/flock-sessiongraph/src/lib.rs:42\nthread 'main' panicked at byte index 5\n86 passed / 0 failed",
            ),
            entry(
                4,
                130,
                Some(1),
                "tool",
                r#"edit_file {"path":"crates/flock-sessiongraph/src/digest.rs"}"#,
            ),
            entry(
                5,
                140,
                Some(1),
                "assistant",
                "先定位问题。\n\n已完成 crates/flock-sessiongraph/src/digest.rs 抽取器实现并修复 panic，全部单元测试通过。",
            ),
        ];

        let chunks = extract_session_digests(Some("修复增量索引"), &entries);
        assert_eq!(chunks.len(), 1);
        let c = &chunks[0];

        assert!(c.intent.contains("请修复"));
        assert!(c.conclusion.contains("已完成"));
        assert!(!c.conclusion.contains("先定位问题"));
        assert!(c.errors.contains("error[E0308]"));
        assert!(c.errors.contains("panicked"));
        assert!(!c.errors.contains("86 passed / 0 failed"));
        assert!(c.files.contains(&"/Users/admin/www/flock/crates/flock-sessiongraph/src/write.rs".to_owned()));
        assert!(c.files.contains(&"crates/flock-sessiongraph/src/digest.rs".to_owned()));
        assert!(c.files.contains(&"crates/flock-sessiongraph/src/lib.rs".to_owned()));
        assert!(c.digest_text.chars().count() <= MAX_DIGEST_TEXT_CHARS);
        assert!(c.fts_source_text.contains("修复增量索引"));
    }

    #[test]
    fn handles_dense_multibyte_cjk_and_emoji_without_panic() {
        let cjk = "广告点击归因统计🚀".repeat(40);
        let entries = vec![
            entry(1, 10, Some(1), "user", &cjk),
            entry(2, 20, Some(1), "tool_result", &"编译报错：索引失败🔥".repeat(20)),
            entry(3, 30, Some(1), "assistant", &"已处理完成🎉".repeat(30)),
        ];

        let chunks = extract_session_digests(Some(&cjk), &entries);
        assert_eq!(chunks.len(), 1);
        assert!(chunks[0].intent.chars().count() <= MAX_INTENT_CHARS);
        assert!(chunks[0].conclusion.chars().count() <= MAX_CONCLUSION_CHARS);
        assert!(chunks[0].digest_text.chars().count() <= MAX_DIGEST_TEXT_CHARS);
    }

    #[test]
    fn extracts_paths_from_clipped_tool_json_and_dedupes_top_8() {
        let mut entries = Vec::new();
        for i in 1..=12 {
            entries.push(entry(
                i,
                i * 10,
                Some(1),
                "tool",
                &format!(
                    r#"read_file {{"AbsolutePath":"crates/mod_{i}/src/file_{i}.rs","extra":"{}"#,
                    "x".repeat(50)
                ),
            ));
        }

        let chunks = extract_session_digests(None, &entries);
        assert_eq!(chunks.len(), 1);
        assert_eq!(chunks[0].files.len(), 8);
        assert_eq!(chunks[0].files[0], "crates/mod_1/src/file_1.rs");
    }
}
