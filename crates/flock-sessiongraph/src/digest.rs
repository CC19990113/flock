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

use serde::{Deserialize, Serialize};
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

/// Deterministic category assigned to a structured session observation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ObservationType {
    Bugfix,
    Feature,
    Refactor,
    Discovery,
    Decision,
    Change,
}

impl ObservationType {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Bugfix => "bugfix",
            Self::Feature => "feature",
            Self::Refactor => "refactor",
            Self::Discovery => "discovery",
            Self::Decision => "decision",
            Self::Change => "change",
        }
    }
}

/// A compact, deterministic observation extracted from one contiguous session segment.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Observation {
    pub obs_type: ObservationType,
    pub title: String,
    pub summary: String,
    pub detail: String,
    pub errors: String,
    pub files: Vec<String>,
    pub start_seq: i64,
    pub end_seq: i64,
    pub start_time: i64,
    pub end_time: i64,
    pub start_turn: Option<i64>,
    pub end_turn: Option<i64>,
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
    let mut carried_intent = None;
    for (idx, &slice) in slices.iter().enumerate() {
        let chunk = build_chunk(
            idx as i64,
            title,
            workspace,
            carried_intent.as_deref(),
            slice,
        );
        carried_intent = None;
        if let Some(end_turn) = chunk.end_turn
            && let Some(next) = slices.get(idx + 1)
            && next.iter().filter_map(|e| e.turn).min() == Some(end_turn)
        {
            // A hard cut can land in the last of several turns. In that case
            // the chunk's first intent belongs to a different conversation turn.
            carried_intent = Some(if chunk.start_turn == Some(end_turn) {
                chunk.intent.clone()
            } else {
                let final_turn: Vec<_> = slice
                    .iter()
                    .copied()
                    .filter(|e| e.turn == Some(end_turn))
                    .collect();
                extract_intent(idx as i64, None, &final_turn)
            });
        }
        out.push(chunk);
    }
    out
}

/// Extract deterministic observations from parsed session entries.
pub fn extract_observations(entries: &[ParsedEntry]) -> Vec<Observation> {
    extract_observations_with_workspace(None, "", entries)
}

/// Extract deterministic observations with optional title and workspace normalization.
pub fn extract_observations_with_workspace(
    title: Option<&str>,
    workspace: &str,
    entries: &[ParsedEntry],
) -> Vec<Observation> {
    let inputs: Vec<DigestInputEntry<'_>> = entries.iter().map(DigestInputEntry::from).collect();
    extract_observations_from_entries_with_workspace(title, workspace, &inputs)
}

/// Extract one structured observation per digest chunk, preserving the digest's
/// exact sequence, time and turn ranges without changing its storage schema.
pub fn extract_observations_from_entries_with_workspace(
    title: Option<&str>,
    workspace: &str,
    entries: &[DigestInputEntry<'_>],
) -> Vec<Observation> {
    let chunks = extract_digests_from_entries_with_workspace(title, workspace, entries);
    chunks
        .into_iter()
        .map(|chunk| {
            let obs_type = classify_observation(&chunk);
            let title = if !chunk.intent.is_empty() {
                &chunk.intent
            } else if !chunk.conclusion.is_empty() {
                &chunk.conclusion
            } else {
                &chunk.digest_text
            };
            let title = truncate_chars_with_ellipsis(title, MAX_INTENT_CHARS);
            let detail = if !chunk.conclusion.is_empty() {
                chunk.conclusion
            } else if !chunk.errors.is_empty() {
                chunk.errors.clone()
            } else {
                chunk.digest_text.clone()
            };
            Observation {
                obs_type,
                title,
                summary: chunk.digest_text,
                detail,
                errors: chunk.errors,
                files: chunk.files,
                start_seq: chunk.start_seq,
                end_seq: chunk.end_seq,
                start_time: chunk.start_time,
                end_time: chunk.end_time,
                start_turn: chunk.start_turn,
                end_turn: chunk.end_turn,
            }
        })
        .collect()
}

fn classify_observation(chunk: &SessionDigestChunk) -> ObservationType {
    // Prefer the first explicit action in the request. For example, investigating
    // a crash or deciding to add a feature need not be a fix or implementation.
    use ObservationType::*;
    const ACTIONS: &[(ObservationType, &[&str])] = &[
        (
            Bugfix,
            &[
                "修复",
                "修正",
                "解决",
                "修好",
                "修补",
                "bugfix",
                "fix",
                "fixed",
                "fixes",
                "fixing",
                "resolve",
                "resolved",
                "resolving",
            ],
        ),
        (
            Feature,
            &[
                "新增",
                "增加",
                "添加",
                "新功能",
                "实现",
                "支持",
                "feat",
                "feature",
                "add",
                "added",
                "adding",
                "implement",
                "implemented",
                "implementing",
                "introduce",
                "introduced",
                "enable",
                "enabled",
            ],
        ),
        (
            Refactor,
            &[
                "重构",
                "优化",
                "整理",
                "简化",
                "抽取",
                "重写",
                "refactor",
                "refactored",
                "refactoring",
                "optimize",
                "optimized",
                "simplify",
                "simplified",
                "cleanup",
                "clean up",
                "restructure",
                "restructured",
                "rewrite",
                "rewrote",
                "optimization",
            ],
        ),
        (
            Decision,
            &[
                "决定",
                "决策",
                "权衡",
                "取舍",
                "选择",
                "采用",
                "decision",
                "decide",
                "decided",
                "choose",
                "chose",
                "chosen",
                "tradeoff",
                "trade-off",
                "trade off",
            ],
        ),
        (
            Discovery,
            &[
                "排查",
                "定位",
                "发现",
                "阅读",
                "检查",
                "分析",
                "调研",
                "调查",
                "根因",
                "原因",
                "discovery",
                "investigation",
                "analysis",
                "discover",
                "discovered",
                "investigate",
                "investigated",
                "investigating",
                "diagnose",
                "diagnosed",
                "inspect",
                "inspected",
                "root cause",
                "found",
                "identify",
                "identified",
                "read",
                "analyze",
                "analyzed",
            ],
        ),
    ];
    for text in [&chunk.intent, &chunk.conclusion] {
        let lower = text.to_ascii_lowercase();
        let mut first = None;
        for &(category, signals) in ACTIONS {
            for &signal in signals {
                if let Some((before, _)) =
                    signal_contexts(&lower, signal).find(|(before, _)| !is_negated(before))
                    && first.is_none_or(|(offset, _)| before.len() < offset)
                {
                    first = Some((before.len(), category));
                }
            }
        }
        if let Some((_, category)) = first {
            return category;
        }
    }
    let intent = chunk.intent.to_ascii_lowercase();
    if !chunk.errors.is_empty()
        || line_has_error_signal(&intent)
        || ["panic", "crash", "exception", "故障"]
            .iter()
            .any(|word| signal_contexts(&intent, word).any(|(before, _)| !is_negated(before)))
    {
        Bugfix
    } else {
        Change
    }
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
            // Never let a multi-entry chunk cross the hard character budget. A
            // single entry that is itself larger than the budget remains a
            // standalone chunk because there is no earlier boundary to cut.
            let hard_char_cut = chunk_chars >= HARD_CHUNK_CHARS
                || chunk_chars.saturating_add(entry_chars) > HARD_CHUNK_CHARS;
            let should_cut = if hard_char_cut || chunk_len >= HARD_ENTRIES_PER_CHUNK {
                true
            } else if has_turns {
                let turn_changed =
                    matches!((last_turn, entry.turn), (Some(prev), Some(curr)) if curr != prev);
                turn_changed
                    && (turns_seen >= TARGET_TURNS_PER_CHUNK
                        || (turns_seen >= SOFT_TURNS_PER_CHUNK && chunk_chars >= 2_500)
                        || chunk_chars >= TARGET_CHUNK_CHARS)
            } else {
                chunk_len >= TARGET_ENTRIES_NO_TURN
                    || (chunk_len >= SOFT_ENTRIES_NO_TURN && entry.kind == "user")
                    || (chunk_chars >= TARGET_CHUNK_CHARS
                        && (chunk_len >= 2 || entry.kind == "user"))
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
    lower.chars().count() < 12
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
    let mut fence: Option<&str> = None;
    let mut language = None;
    let mut first_code = None;
    let mut comment_end = None;

    for raw_line in text.lines() {
        let line = raw_line.trim();
        if let Some(marker) = fence {
            if line.starts_with(marker) && line.trim_matches(['`', '~']).is_empty() {
                fence = None;
            } else if first_code.is_none()
                && let Some(code) = first_code_fragment(line, &mut comment_end)
            {
                first_code = Some((language.unwrap_or_default(), code));
            }
            continue;
        }
        if line.starts_with("```") || line.starts_with("~~~") {
            let info = line.trim_start_matches(['`', '~']);
            fence = Some(&line[..line.len() - info.len()]);
            language = Some(info.split_whitespace().next().unwrap_or_default());
            comment_end = None;
        }
        if fence.is_some() || line.is_empty() || is_horizontal_rule(line) {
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
        let preview = match (first_code, language) {
            (Some(("", code)), _) => code.to_owned(),
            (Some((lang, code)), _) => format!("{lang}: {code}"),
            (None, Some("")) => "Code block".to_owned(),
            (None, Some(lang)) => format!("{lang} code block"),
            (None, None) => return clean_inline_prose(text),
        };
        return truncate_chars_with_ellipsis(&preview, MAX_CONCLUSION_CHARS);
    }

    let last = paragraphs.pop().unwrap_or_default();
    if last.chars().count() < 16
        && let Some(prev) = paragraphs.pop()
    {
        return format!("{prev} {last}");
    }
    last
}

fn first_code_fragment<'a>(
    mut line: &'a str,
    comment_end: &mut Option<&'static str>,
) -> Option<&'a str> {
    loop {
        if let Some(end) = *comment_end {
            line = line.split_once(end)?.1.trim_start();
            *comment_end = None;
        } else if line.starts_with("/*") {
            *comment_end = Some("*/");
        } else if line.starts_with("<!--") {
            *comment_end = Some("-->");
        } else {
            return (!line.is_empty()
                && !line.starts_with("//")
                && !line.starts_with("--")
                && (!line.starts_with('#')
                    || line.starts_with("#[")
                    || line.starts_with("#include")))
            .then_some(line);
        }
    }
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
    let lower = line.to_ascii_lowercase();
    // Exit codes and compiler/runtime diagnostics can coexist with a success
    // summary on the same line. Do not scrub substrings such as "0 failed"
    // (also a suffix of "10 failed") or discard a whole line on a negation.
    for marker in [
        "exited with code",
        "exit status",
        "exit code",
        "exit_code",
        "exit=",
        "returncode",
        "return code",
    ] {
        for (offset, _) in lower.match_indices(marker) {
            let rest = lower[offset + marker.len()..].trim_start_matches(|c: char| {
                c.is_ascii_whitespace() || matches!(c, ':' | '=' | '"' | '\'')
            });
            if parse_leading_int(rest).is_some_and(|code| code != 0) {
                return true;
            }
        }
    }

    if [
        "error[e",
        "rust_backtrace",
        "traceback (most recent call last)",
        "stack trace:",
        "status=error",
        "status=failed",
        "level=error",
        "\"iserror\":true",
        "\"iserror\": true",
        "\"is_error\":true",
        "\"is_error\": true",
        "fatal:",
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
    ]
    .iter()
    .any(|phrase| lower.contains(phrase))
    {
        return true;
    }

    for signal in [
        "failed",
        "fail",
        "failure",
        "failures",
        "error",
        "errors",
        "error_count",
        "exception",
        "panic",
        "panicked",
        "panicking",
        "crashed",
        "errno",
        "enoent",
        "eacces",
        "econnrefused",
        "etimedout",
        "eaddrinuse",
        "econnreset",
        "eperm",
        "报错",
        "出错",
        "错误",
        "异常",
        "失败",
        "崩溃",
    ] {
        for (before, after) in signal_contexts(&lower, signal) {
            if is_negated(before) {
                continue;
            }
            let value = after
                .trim_start_matches('"')
                .trim_start()
                .strip_prefix([':', '：', '='])
                .map(str::trim_start);
            if value.is_some_and(|s| {
                s.starts_with("[]")
                    || s.starts_with("\"\"")
                    || matches!(s.split([',', '}']).next(), Some("false" | "null"))
                    || parse_leading_int(s) == Some(0)
            }) {
                continue;
            }
            let count = before
                .trim_end()
                .trim_end_matches('个')
                .trim_end()
                .rsplit(|c: char| !c.is_ascii_digit())
                .next()
                .and_then(parse_leading_int);
            // A zero counter does not negate a following independent diagnostic.
            if count == Some(0) && value.is_none() && !after.starts_with(" at") {
                continue;
            }
            let counted = count.is_some();
            let positive = match signal {
                "error" if after.starts_with(" handling") || after.starts_with(" message") => false,
                "error" | "errors" | "failure" | "failures" | "error_count" | "错误" | "异常" => {
                    value.is_some() || counted || (signal == "error" && after.starts_with(']'))
                }
                "fail" => line[before.len()..].starts_with("FAIL"),
                "panic" | "exception" => value.is_some() || after.starts_with('!'),
                "panicked" | "panicking" => after.starts_with(" at"),
                "失败" | "报错" | "出错" | "崩溃" => {
                    value.is_some()
                        || counted
                        || after.is_empty()
                        || after.starts_with(['，', '。', '；', ',', ';', '！', ' '])
                        || [
                            "编译", "构建", "测试", "执行", "运行", "连接", "请求", "索引",
                        ]
                        .iter()
                        .any(|prefix| before.ends_with(prefix))
                }
                _ => true,
            };
            if positive {
                return true;
            }
        }
    }
    false
}

/// Match ASCII words without treating an English substring (e.g. "fix" in
/// "prefix") as an action. CJK signals do not need whitespace delimiters.
fn signal_contexts<'a>(text: &'a str, signal: &'a str) -> impl Iterator<Item = (&'a str, &'a str)> {
    let ident = |c: char| c.is_ascii_alphanumeric() || c == '_';
    text.match_indices(signal)
        .filter_map(move |(index, matched)| {
            let before = &text[..index];
            let after = &text[index + matched.len()..];
            (!signal.is_ascii() || !(before.ends_with(ident) || after.starts_with(ident)))
                .then_some((before, after))
        })
}

fn is_negated(before: &str) -> bool {
    let prefix = before.trim_end();
    if [
        "没有", "未", "无", "不", "不会", "并非", "避免", "防止", "无需", "零",
    ]
    .iter()
    .any(|s| prefix.ends_with(s))
    {
        return true;
    }
    [
        "zero",
        "no",
        "without",
        "not",
        "not a",
        "not an",
        "never",
        "didn't",
        "doesn't",
        "won't",
        "didn’t",
        "doesn’t",
        "won’t",
        "avoid",
        "prevent",
    ]
    .iter()
    .any(|s| {
        prefix
            .strip_suffix(s)
            .is_some_and(|head| !head.ends_with(|c: char| c.is_ascii_alphanumeric() || c == '_'))
    })
}

fn parse_leading_int(s: &str) -> Option<i64> {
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

fn is_windows_absolute(path: &str) -> bool {
    let bytes = path.as_bytes();
    bytes.len() >= 3
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && matches!(bytes[2], b'/' | b'\\')
}

fn is_non_file_reference(path: &str) -> bool {
    if path.chars().any(char::is_control) || is_virtual_device_path(path) {
        return true;
    }
    let lower = path.to_ascii_lowercase();
    if lower.contains("://") || lower.starts_with("mailto:") || lower.starts_with("data:") {
        return true;
    }
    if let Some((major, minor)) = lower.split_once('/')
        && !minor.contains('/')
        && matches!(
            major,
            "application" | "text" | "image" | "audio" | "video" | "multipart" | "font"
        )
    {
        return true;
    }
    path.contains(['/', '\\'])
        && path
            .chars()
            .all(|c| c.is_ascii_digit() || matches!(c, '/' | '\\' | ' '))
}

/// Normalize `path` relative to `workspace` when it resides inside `workspace`.
pub fn normalize_path_relative_to_workspace(path: &str, workspace: &str) -> String {
    let cleaned = normalize_candidate_path(path);
    if is_non_file_reference(&cleaned) {
        return String::new();
    }
    let ws = workspace.trim().replace('\\', "/");
    let ws = ws.trim_end_matches('/');
    if ws.is_empty() {
        return cleaned;
    }
    let norm_path = cleaned.replace('\\', "/");
    let case_insensitive = cfg!(windows) || is_windows_absolute(&norm_path);
    // Compare whole components. Unicode lowercasing can change byte lengths,
    // so take the suffix from the original path, never from a folded offset.
    let mut rest = norm_path.as_str();
    for expected in ws.split('/') {
        let Some((component, suffix)) = rest.split_once('/') else {
            return cleaned;
        };
        if component != expected
            && !(case_insensitive && component.to_lowercase() == expected.to_lowercase())
        {
            return cleaned;
        }
        rest = suffix;
    }
    rest.to_owned()
}

fn extract_touched_paths_inner(
    tool_text: &str,
    mut scan_other: impl FnMut(&str),
) -> (String, Vec<String>) {
    let trimmed = tool_text.trim();
    let (tool_name, rest) = match trimmed.split_once(char::is_whitespace) {
        Some((name, args)) => (name.to_owned(), args.trim()),
        None => return (trimmed.to_owned(), Vec::new()),
    };

    let mut paths: Vec<String> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    let mut push_unique = |raw: &str| {
        let cleaned = raw.trim().trim_matches('"').trim();
        if !is_non_file_reference(cleaned.strip_prefix("file://").unwrap_or(cleaned))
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
        for (key, value) in &obj {
            let Some(text) = value.as_str() else { continue };
            if matches!(key.as_str(), "patch" | "input" | "diff") {
                for path in text.lines().filter_map(patch_header_path) {
                    push_unique(path);
                }
            }
            if !TOUCHED_PATH_KEYS.contains(&key.as_str()) {
                scan_other(text);
            }
        }
    } else if rest.starts_with('{') {
        // Read individual strings even when the enclosing object/array was clipped.
        for key in TOUCHED_PATH_KEYS.iter().chain(TOUCHED_PATH_ARRAY_KEYS) {
            let needle = format!("\"{key}\"");
            for (offset, _) in rest.match_indices(&needle) {
                let tail = rest[offset + needle.len()..].trim_start();
                let Some(value) = tail.strip_prefix(':') else {
                    continue;
                };
                let array = TOUCHED_PATH_ARRAY_KEYS.contains(key);
                let mut values = value.trim_start();
                if array {
                    let Some(items) = values.strip_prefix('[') else {
                        continue;
                    };
                    values = items.trim_start();
                }
                while let Some(quoted) = values.strip_prefix('"')
                    && let Some((path, tail)) = read_json_string_prefix(quoted)
                {
                    push_unique(&path);
                    if !array {
                        break;
                    }
                    let Some(next) = tail.trim_start().strip_prefix(',') else {
                        break;
                    };
                    values = next.trim_start();
                }
            }
        }
    } else {
        for path in rest.lines().filter_map(patch_header_path) {
            push_unique(path);
        }
        scan_other(rest);
    }

    (tool_name, paths)
}

/// Extract the tool name and non-virtual file/directory paths referenced in a `tool` entry.
pub(crate) fn extract_touched_paths(tool_text: &str) -> (String, Vec<String>) {
    extract_touched_paths_inner(tool_text, |_| {})
}

fn patch_header_path(line: &str) -> Option<&str> {
    let line = line.trim();
    for marker in [
        "*** Update File: ",
        "*** Add File: ",
        "*** Delete File: ",
        "*** Move to: ",
    ] {
        if let Some(path) = line.strip_prefix(marker) {
            return Some(path.trim().trim_matches('"'));
        }
    }
    // Unified diffs delimit timestamps with a tab. Spaces belong to the path.
    let path = line
        .strip_prefix("--- ")
        .or_else(|| line.strip_prefix("+++ "))?;
    let path = path.split('\t').next()?.trim().trim_matches('"');
    path.strip_prefix("a/")
        .or_else(|| path.strip_prefix("b/"))
        .or_else(|| is_plausible_source_path(path).then_some(path))
}

/// Decode just one JSON string and return the remaining input for clipped arrays.
/// Let serde_json validate escapes (including UTF-16 surrogate pairs). Repair
/// only a missing final quote, never an incomplete escape or arbitrary prose.
fn read_json_string_prefix(after_open_quote: &str) -> Option<(String, &str)> {
    let mut chars = after_open_quote.char_indices();
    while let Some((index, ch)) = chars.next() {
        match ch {
            '"' => {
                let raw = &after_open_quote[..index];
                let value = serde_json::from_str(&format!("\"{raw}\"")).ok()?;
                return Some((value, &after_open_quote[index + 1..]));
            }
            '\\' => {
                chars.next()?;
            }
            _ => {}
        }
    }
    let path: String = serde_json::from_str(&format!("\"{after_open_quote}\"")).ok()?;
    is_plausible_source_path(&normalize_candidate_path(&path)).then_some((path, ""))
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
        let scanned = if entry.kind == "tool" {
            // Scan other arguments (e.g. a command) after JSON decoding. Scanning
            // serialized paths would add escaped or partial duplicates.
            let mut references = Vec::new();
            let (_, touched) = extract_touched_paths_inner(entry.text, |text| {
                references.extend(scan_source_paths(text));
            });
            for path in touched {
                let cleaned = normalize_path_relative_to_workspace(&path, workspace);
                if !cleaned.is_empty() {
                    add_score(cleaned, 10);
                }
            }
            references
        } else {
            scan_source_paths(entry.text)
        };
        for scanned in scanned {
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

    let mut add = |raw: &str| {
        if !has_path_marker(raw) {
            return false;
        }
        let normalized = normalize_candidate_path(
            raw.trim()
                .trim_matches([':', '!', '?'])
                .trim_end_matches('.'),
        );
        // A duplicate is still a successful match for a quoted path.
        if seen.contains(&normalized) {
            return true;
        }
        if !is_plausible_source_path(&normalized) {
            return false;
        }
        seen.insert(normalized.clone());
        out.push(normalized);
        true
    };

    for line in text.lines() {
        if !has_path_marker(line) {
            continue;
        }
        if let Some(path) = patch_header_path(line) {
            add(path);
            continue;
        }
        let mut rest = line;
        while let Some(i) = rest.find(['"', '\'', '`', '“', '‘']) {
            scan_unquoted_paths(&rest[..i], &mut add);
            let open = rest[i..].chars().next().unwrap();
            let close = match open {
                '“' => '”',
                '‘' => '’',
                c => c,
            };
            rest = &rest[i + open.len_utf8()..];
            if let Some((quoted, tail)) = rest.split_once(close) {
                if !add(quoted) {
                    scan_unquoted_paths(quoted, &mut add);
                }
                rest = tail;
            }
        }
        scan_unquoted_paths(rest, &mut add);
    }
    out
}

// Normalization only removes text. Every accepted candidate needs either a
// directory separator or a dot for a known standalone filename extension.
fn has_path_marker(text: &str) -> bool {
    text.bytes().any(|b| matches!(b, b'.' | b'/' | b'\\'))
}

fn scan_unquoted_paths(text: &str, add: &mut impl FnMut(&str) -> bool) {
    for part in text.split([
        '(', ')', '[', ']', '{', '}', '<', '>', ',', ';', '，', '。', '；', '：', '（', '）', '、',
        '！', '？', '|', '\t',
    ]) {
        let mut rest = part.trim();
        while !rest.is_empty() {
            let end = unquoted_path_end(rest);
            add(&rest[..end]);
            rest = rest[end..].trim_start();
        }
    }
}

/// Only join space-separated words after an unambiguous directory prefix,
/// and stop at the first filename or the next distinct path.
fn unquoted_path_end(text: &str) -> usize {
    let first = text.find(char::is_whitespace).unwrap_or(text.len());
    if first == text.len()
        || !has_directory_prefix(&text[..first])
        || is_virtual_device_path(&text[..first])
    {
        return first;
    }
    let mut end = 0;
    for part in text.split_inclusive(char::is_whitespace) {
        let word = part.trim_end();
        if end > 0
            && (has_directory_prefix(word)
                || matches!(
                    word,
                    "and" | "or" | "in" | "to" | "from" | "和" | "与" | "或" | "以及"
                ))
        {
            break;
        }
        end += part.len();
        if end > 4 * MAX_PATH_CHARS {
            break;
        }
        let name = normalize_candidate_path(word.trim_end_matches(['.', '!', '?']));
        if has_known_file_extension(&name.to_ascii_lowercase()) {
            return end;
        }
    }
    first
}

fn has_directory_prefix(path: &str) -> bool {
    path.starts_with('/')
        || path.starts_with("file://")
        || is_windows_absolute(path)
        || path.split_once(['/', '\\']).is_some_and(|(dir, _)| {
            matches!(
                dir,
                "." | ".."
                    | "~"
                    | "crates"
                    | "apps"
                    | "src"
                    | "tests"
                    | "docs"
                    | "packages"
                    | "scripts"
                    | "assets"
                    | "config"
            )
        })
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

const MAX_PATH_CHARS: usize = 240;

fn is_plausible_source_path(path: &str) -> bool {
    if !(3..=MAX_PATH_CHARS).contains(&path.chars().count())
        || path.starts_with("//")
        || path.starts_with("\\\\")
        || is_non_file_reference(path)
    {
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
            | "utf-8"
            | "x86_64/aarch64"
    ) {
        return false;
    }
    let windows = is_windows_absolute(path);
    if !path.chars().enumerate().all(|(idx, c)| {
        c.is_alphanumeric()
            || matches!(c, '/' | '\\' | '.' | '_' | '-' | '@' | '+' | '~' | ' '
                | '\u{0300}'..='\u{036f}' | '\u{1f300}'..='\u{1faff}')
            || (windows && idx == 1 && c == ':')
    }) {
        return false;
    }
    let known_ext = has_known_file_extension(&lower);
    if path.contains(['/', '\\']) {
        let mut count = 0;
        for segment in path.split(['/', '\\']).filter(|s| !s.is_empty()) {
            if segment != segment.trim() {
                return false;
            }
            count += 1;
        }
        // Do not interpret arbitrary slash-separated phrases as directories.
        return count >= 2
            && (known_ext
                || has_directory_prefix(path)
                || (count >= 3 && path.is_ascii() && !path.contains(' ')));
    }

    // Standalone filenames, including quoted names with spaces, need a known suffix.
    known_ext
        && path.rsplit_once('.').is_some_and(|(stem, _)| {
            !stem.starts_with('.') && stem.chars().any(char::is_alphabetic)
        })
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
    fn hard_limits_hold_across_turn_boundaries_and_with_missing_turns() {
        let half = "测".repeat(HARD_CHUNK_CHARS / 2);
        let oversized = "界".repeat(HARD_CHUNK_CHARS + 1);
        for (a, b) in [
            (Some(1), Some(1)),
            (Some(1), Some(2)),
            (None, Some(2)),
            (None, None),
        ] {
            let rows = [
                entry(1, 10, a, "user", &half),
                entry(2, 20, b, "tool_result", &half),
                entry(3, 30, b, "assistant", "好"),
                entry(4, 40, b, "tool_result", &oversized),
                entry(5, 50, b, "assistant", "完成"),
            ];
            let chunks = extract_session_digests(None, &rows);
            assert_eq!(
                chunks
                    .iter()
                    .map(|c| (c.start_seq, c.end_seq))
                    .collect::<Vec<_>>(),
                [(1, 2), (3, 3), (4, 4), (5, 5)]
            );
            let over_half = format!("{half}x");
            let rows = [
                entry(1, 10, a, "user", &half),
                entry(2, 20, b, "assistant", &over_half),
            ];
            assert_eq!(extract_session_digests(None, &rows).len(), 2);
        }

        let mut rows: Vec<_> = (1..=HARD_ENTRIES_PER_CHUNK as i64)
            .map(|i| entry(i, i, Some(1), "tool", "read"))
            .collect();
        let next = rows.len() as i64 + 1;
        rows.push(entry(next, next, Some(2), "user", "新任务"));
        assert_eq!(extract_session_digests(None, &rows).len(), 2);
    }

    #[test]
    fn observations_preserve_chunk_ranges_files_errors_and_carried_intent() {
        let rows = [
            entry(5, 100, Some(7), "user", "修复索引"),
            entry(
                6,
                110,
                Some(7),
                "tool_result",
                &"x".repeat(HARD_CHUNK_CHARS),
            ),
            entry(
                7,
                120,
                Some(7),
                "tool",
                r#"edit {"path":"/repo/src/index.rs"}"#,
            ),
            entry(8, 130, Some(7), "tool_result", "error[E0308]: mismatch"),
            entry(9, 140, Some(7), "assistant", "已完成索引修复。"),
        ];
        let chunks = extract_session_digests_with_workspace(None, "/repo", &rows);
        let obs = extract_observations_with_workspace(None, "/repo", &rows);
        assert_eq!(obs.len(), 3);
        for (o, c) in obs.iter().zip(chunks) {
            assert_eq!(o.obs_type, ObservationType::Bugfix);
            assert_eq!(o.title, "修复索引");
            assert_eq!(o.summary, c.digest_text);
            assert_eq!(o.errors, c.errors);
            assert_eq!((o.start_seq, o.end_seq), (c.start_seq, c.end_seq));
            assert_eq!((o.start_time, o.end_time), (c.start_time, c.end_time));
            assert_eq!((o.start_turn, o.end_turn), (c.start_turn, c.end_turn));
        }
        assert_eq!(obs[2].files, ["src/index.rs"]);
        assert_eq!(obs[2].detail, "已完成索引修复。");
        assert!(obs[2].errors.contains("error[E0308]"));
        assert!(extract_observations(&[]).is_empty());
    }

    #[test]
    fn observations_classify_bilingual_actions_not_word_fragments() {
        for (request, expected) in [
            ("修正索引偏移", "bugfix"),
            ("Fix: index offset", "bugfix"),
            ("新增导出功能，没有报错", "feature"),
            ("Implemented error handling without failure", "feature"),
            ("重构缓存实现", "refactor"),
            ("Simplify error handling", "refactor"),
            ("排查编译失败的原因", "discovery"),
            ("Investigate a crash in the new feature", "discovery"),
            ("决定采用新方案", "decision"),
            ("Decided to add a cache", "decision"),
            ("修改配置，没有报错", "change"),
            ("Update the thread prefix and padded width", "change"),
            ("No exception, never panicked, no errors", "change"),
        ] {
            let obs = extract_observations(&[entry(1, 1, None, "user", request)]);
            assert_eq!(obs[0].obs_type.as_str(), expected, "{request}");
        }
        let obs = extract_observations(&[entry(1, 1, None, "tool_result", "exit code 2")]);
        assert_eq!(obs[0].obs_type, ObservationType::Bugfix);
        assert_eq!(obs[0].detail, "exit code 2");
    }

    #[test]
    fn benign_error_mentions_do_not_create_fingerprints() {
        for line in [
            "no errors",
            "no error",
            "without error",
            "zero errors",
            "0 errors",
            "0 failed",
            "0 FAILED",
            "not an error",
            "no failure",
            "no failures",
            "without failure",
            "not failed",
            "did not fail",
            "didn't FAIL",
            "doesn't panic",
            "won't panic",
            "never panicked",
            "error handling",
            r#"{"error":null,"failed":false}"#,
            "Step 2 error handling",
            "00 FAILED",
            "error message",
            "error_count: 0",
            "error: 0",
            "ERROR: 0",
            "errors: 0",
            "errors: []",
            "no exception",
            "No exception: completed",
            "exit code 0",
            "没有报错",
            "无报错",
            "未报错",
            "没有错误",
            "无错误",
            "未出错",
            "没有失败",
            "未失败",
            "不失败",
            "0 个失败",
            "0 个错误",
            "零错误",
            "避免崩溃",
            "防止 panic",
            "测试未失败：全部通过",
            "test result: ok. 30 passed; 0 failed",
        ] {
            assert!(!line_has_error_signal(line), "{line}");
        }
    }

    #[test]
    fn independent_error_evidence_survives_benign_clauses() {
        for line in [
            "no errors in step 1; cargo test FAILED",
            "not failed before, but cargo test failed",
            "0 failed; 10 FAILED",
            "0 errors / 10 errors",
            "errors: 0; errors: 12",
            "no errors; exit code 1",
            "errors: []; exited with code 101",
            "without failure, exit status -2",
            r#"{"errors":[],"exit_code":1}"#,
            "没有错误，但 error[E0308]: mismatch",
            "未报错；thread main panicked at src/main.rs",
            "error_count: 0 ERROR: disk full",
            "errors: 0 panicked at main.rs",
            "error handling ERROR: disk full",
            "ERROR: disk full; no errors elsewhere",
            "没有失败；编译失败：类型不符",
            "0 个失败，10 个错误",
            "防止 panic；执行失败",
            "didn't fail before but FAILED now",
            "no error [cargo error]",
        ] {
            assert!(line_has_error_signal(line), "{line}");
        }
        let rows = [
            entry(
                1,
                1,
                None,
                "tool_result",
                "0 FAILED\nno errors; cargo test FAILED",
            ),
            entry(2, 2, None, "assistant", "没有报错"),
        ];
        assert_eq!(
            extract_session_digests(None, &rows)[0].errors,
            "no errors; cargo test FAILED"
        );
    }

    #[test]
    fn fenced_only_conclusions_summarize_code_and_prefer_outside_prose() {
        let code = "```rust\n// intro\n\n/* details\n * continued */\nfn main() {\n}\n```";
        assert_eq!(
            extract_last_substantive_paragraph(code),
            "rust: fn main() {"
        );
        assert_eq!(
            extract_last_substantive_paragraph(&format!("改动已经完成。\n{code}")),
            "改动已经完成。"
        );
        assert_eq!(
            extract_last_substantive_paragraph(&format!("{code}\n\nThe tests passed.")),
            "The tests passed."
        );
        assert_eq!(
            extract_last_substantive_paragraph("~~~py\n# note\nprint(1)\n~~~"),
            "py: print(1)"
        );
        assert_eq!(
            extract_last_substantive_paragraph("```\n// note\n```"),
            "Code block"
        );
        let long = format!("```js\nconst text = '{}';\n```", "中文🌱".repeat(100));
        let rows = [entry(1, 10, None, "assistant", &long)];
        let c = &extract_session_digests(None, &rows)[0];
        assert!(c.conclusion.starts_with("js: const text = '中文🌱"));
        assert_eq!(c.conclusion.chars().count(), MAX_CONCLUSION_CHARS);
        assert!(c.conclusion.ends_with('…'));
        assert!(!c.digest_text.contains("```"));
    }

    #[test]
    fn tool_paths_decode_unicode_escapes_and_recover_clipped_strings() {
        let win = r"C:\Users\张三\我的 项目\文档.md";
        let tool = r#"read {"path":"C:\\Users\\\u5f20\u4e09\\我的 项目\\文档.md"#;
        assert_eq!(extract_touched_paths(tool).1, [win]);
        let rows = [entry(1, 1, Some(1), "tool", tool)];
        let chunks = extract_session_digests_with_workspace(None, r"c:\users\张三", &rows);
        assert_eq!(chunks[0].files, ["我的 项目/文档.md"]);

        let tool = r#"edit {"files":["docs\/\u4e2d\u6587 目录/设计 说明.md","apps/my app/src/index.ts","docs/\ud83d\ude80.md"#;
        assert_eq!(
            extract_touched_paths(tool).1,
            [
                "docs/中文 目录/设计 说明.md",
                "apps/my app/src/index.ts",
                "docs/🚀.md",
            ]
        );
        let tool = r#"edit {"file_path":"docs/\u8bbe\u8ba1 \"v2\".md","extra":"unfinished"#;
        assert_eq!(extract_touched_paths(tool).1, ["docs/设计 \"v2\".md"]);
        let tool = r#"edit {"files":["src/main.rs","docs/目录/说明.md","src/main.rs"]}"#;
        assert_eq!(
            extract_touched_paths(tool).1,
            ["src/main.rs", "docs/目录/说明.md"]
        );

        let command = r#"run {"directory":"apps/my app","command":"cat docs/设计 说明.md"}"#;
        let rows = [entry(1, 1, None, "tool", command)];
        assert_eq!(
            extract_session_digests(None, &rows)[0].files,
            ["apps/my app", "docs/设计 说明.md"]
        );
        for invalid in [
            r#"read {"path":"这只是一段普通说明"#,
            r#"read {"path":"docs/bad\u12"#,
            r#"read {"path":"docs/bad\q.md"#,
            r#"read {"path":"docs/\ud800.md"#,
            r#"read {"path":"docs/line\nbreak.md"#,
            r#"read {"path":"docs/tab\tname.rs"#,
            r#"read {"path":"https://example.com/file.rs"#,
            r#"read {"path":"text/plain"#,
            r#"read {"path":"12/34"#,
            r#"read {"path":"/dev/null"#,
        ] {
            assert!(extract_touched_paths(invalid).1.is_empty(), "{invalid}");
            let rows = [entry(1, 1, None, "tool", invalid)];
            assert!(
                extract_session_digests(None, &rows)[0].files.is_empty(),
                "{invalid}"
            );
        }
    }

    #[test]
    fn patch_and_unified_diff_preserve_spaces_and_drop_timestamps() {
        let patch = "apply_patch\n*** Begin Patch\n*** Update File: docs/中文 目录/设计 说明.md\n*** Move to: docs/新 说明.md\n*** Add File: apps/my app/src/index.ts\n*** End Patch";
        let paths = [
            "docs/中文 目录/设计 说明.md",
            "docs/新 说明.md",
            "apps/my app/src/index.ts",
        ];
        assert_eq!(extract_touched_paths(patch).1, paths);
        let json = serde_json::json!({"input": patch});
        assert_eq!(
            extract_touched_paths(&format!("apply_patch {json}")).1,
            paths
        );
        let diff = "diff\n--- /dev/null\n+++ b/docs/中文 目录/设计 说明.md\t2026-01-01\n--- \"a/apps/my app/src/index.ts\"\n+++ \"b/apps/my app/src/index.ts\"";
        assert_eq!(extract_touched_paths(diff).1, [paths[0], paths[2]]);
        assert_eq!(scan_source_paths(diff), [paths[0], paths[2]]);
        let rows = [entry(1, 1, None, "tool", patch)];
        assert_eq!(extract_session_digests(None, &rows)[0].files, paths);
    }

    #[test]
    fn source_scanner_keeps_explicit_paths_and_rejects_prose() {
        for path in [
            "docs/中文 目录/设计 说明.md",
            "apps/my app/src/index.ts",
            r"C:\Users\张三\我的 项目\文档.md",
            "目录/说明.md",
            "工具.rs",
            "src/café/索引.rs",
            "docs/🚀.md",
            "crates/flock-sessiongraph/src",
        ] {
            assert_eq!(
                scan_source_paths(&format!("修改 {path}，完成。")),
                [path],
                "{path}"
            );
        }
        assert_eq!(
            scan_source_paths(
                "see 'my folder/设计 说明.md' and `docs/中文 目录/设计 说明.md` 或 “项目 计划.md”"
            ),
            [
                "my folder/设计 说明.md",
                "docs/中文 目录/设计 说明.md",
                "项目 计划.md"
            ]
        );
        assert_eq!(scan_source_paths("/dev/null README.md"), ["README.md"]);
        assert_eq!(
            scan_source_paths("src/main.rs:12:3 and docs/使用.md#L1-L3 src/main.rs. Done"),
            ["src/main.rs", "docs/使用.md"]
        );
        for prose in [
            "普通中文段落，包含一些 空格 和 punctuation.",
            "this is an ordinary English sentence with spaces",
            "输入/输出 说明/或者/普通文字 项目 / 文档 user/message tool/result",
            "https://example.com/docs/test.rs ws://host/src/lib.rs mailto:someone@example.com",
            "application/json text/plain image/png application/vnd.custom.json",
            "12/34 2026/12/27 0/10 /dev/null /dev/zero /dev/tty NUL",
        ] {
            assert!(scan_source_paths(prose).is_empty(), "{prose}");
        }
    }

    #[test]
    fn path_scan_skips_prose_and_preserves_quoted_duplicate_boundaries() {
        assert_eq!(
            scan_source_paths(
                "普通文字 编译成功 🧭\n\
                 check 'my folder/guide.md' then 'my folder/guide.md'\n\
                 read README.md:42 src/bin and tools\\src\\bin\n\
                 *** Update File: src/模块/无后缀"
            ),
            [
                "my folder/guide.md",
                "README.md",
                "src/bin",
                "tools\\src\\bin",
                "src/模块/无后缀"
            ]
        );
    }

    #[test]
    fn path_prefilter_keeps_distinct_spellings_and_deduplicates_only_exact_paths() {
        let text = r#"普通文字，忽略这一行
"docs/开发 说明.md#L10-L20" `docs/开发 说明.md:12:3`
C:\Users\张三\项目\文件.rs:12:3
crates/a/b/c
src/Edit.rs#L10-L20 src/edit.rs src\Edit.rs src/Edit.rs:12:3
https://example.com/src/edit.rs application/vnd.api.json 123/456/789"#;
        assert_eq!(
            scan_source_paths(text),
            [
                "docs/开发 说明.md",
                r"C:\Users\张三\项目\文件.rs",
                "crates/a/b/c",
                "src/Edit.rs",
                "src/edit.rs",
                r"src\Edit.rs"
            ]
        );
    }

    #[test]
    fn relative_paths_use_original_unicode_component_boundaries() {
        assert_eq!(
            normalize_path_relative_to_workspace(
                r"C:\Users\张三\我的 项目\文档.md:5",
                r"c:\users\张三\我的 项目\"
            ),
            "文档.md"
        );
        assert_eq!(
            normalize_path_relative_to_workspace("C:/İ/项目/资料.md", "c:/i\u{307}/项目"),
            "资料.md"
        );
        assert_eq!(
            normalize_path_relative_to_workspace("c:/k/中文.rs", "C:/K/"),
            "中文.rs"
        );
        assert_eq!(
            normalize_path_relative_to_workspace("C:/项目二/笔记.md", "C:/项目"),
            "C:/项目二/笔记.md"
        );
        assert_eq!(
            normalize_path_relative_to_workspace("/dev/null", "/dev"),
            ""
        );
    }

    #[test]
    fn hard_cut_carries_only_the_continuing_turns_intent() {
        let rows = [
            entry(1, 10, Some(1), "user", "Fix the old parser"),
            entry(2, 20, Some(2), "user", "新增索引"),
            entry(3, 30, Some(2), "tool_result", &"x".repeat(HARD_CHUNK_CHARS)),
            entry(4, 40, Some(2), "assistant", "已完成。"),
        ];
        let obs = extract_observations(&rows);
        assert_eq!(obs.len(), 3);
        assert_eq!(obs[0].obs_type, ObservationType::Bugfix);
        for o in &obs[1..] {
            assert_eq!(o.title, "新增索引");
            assert_eq!(o.obs_type, ObservationType::Feature);
        }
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
