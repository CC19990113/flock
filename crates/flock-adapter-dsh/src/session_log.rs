//! Unified DSH zstd JSONL session log parser shared by [`crate::sessiongraph::DshSessionScanner`]
//! and on-demand [`WorkRecordResult`] extraction (zero duplication).

use crate::layout::DSH_PEER_ID;
use flock_sessiongraph::parse::format_tool_result_text;
use flock_sessiongraph::{
    ParseLimits, ParsedEntry, ParsedSession, WorkRecordRequest, WorkRecordResult, WorkRecordStep,
    WorkStepKind,
};
use serde_json::Value;
use std::collections::HashMap;
use std::fs;
use std::io::Read;
use std::path::Path;

const MAX_WORK_STEP_CHARS: usize = 8_000;
const DEFAULT_MAX_WORK_STEPS: usize = 100;
const TIME_MATCH_WINDOW_MS: i64 = 10 * 60 * 1_000;
/// Maximum compressed input accepted by the default file/byte parser.
pub const DEFAULT_MAX_DSH_LOG_INPUT_BYTES: usize = 64 * 1024 * 1024;
/// Maximum decompressed output accepted by the default file/byte parser.
pub const DEFAULT_MAX_DSH_LOG_OUTPUT_BYTES: usize = 64 * 1024 * 1024;

/// Normalizes a DSH timestamp expressed in seconds, milliseconds, microseconds, or
/// nanoseconds to Unix milliseconds. Invalid, non-positive, and implausibly large values
/// return zero. The magnitude checks are deliberately conservative so a unit mistake cannot
/// overflow a multiplication or produce an unusable date.
pub fn normalize_dsh_timestamp_millis(timestamp: i64) -> i64 {
    if timestamp <= 0 {
        return 0;
    }
    // Values above this are outside the plausible range for a Unix timestamp even when
    // interpreted as nanoseconds. Reject them before any unit conversion.
    if timestamp > 5_000_000_000_000_000_000 {
        return 0;
    }

    const MAX_MILLIS: i64 = 100_000_000_000_000;
    let millis = if timestamp < 100_000_000_000 {
        timestamp.saturating_mul(1_000)
    } else if timestamp < 100_000_000_000_000 {
        timestamp
    } else if timestamp < 100_000_000_000_000_000 {
        timestamp / 1_000
    } else {
        timestamp / 1_000_000
    };

    if millis <= 0 || millis > MAX_MILLIS {
        0
    } else {
        millis
    }
}

/// Normalizes a DSH timestamp to Unix seconds using [`normalize_dsh_timestamp_millis`].
pub fn normalize_dsh_timestamp_secs(timestamp: i64) -> i64 {
    normalize_dsh_timestamp_millis(timestamp) / 1_000
}

const ZSTD_MAGIC_BYTES: [u8; 4] = [0x28, 0xb5, 0x2f, 0xfd];
const ZSTD_MAGIC: u32 = 0xfd2f_b528;
const ZSTD_SKIPPABLE_MASK: u32 = 0xffff_fff0;
const ZSTD_SKIPPABLE_MAGIC: u32 = 0x184d_2a50;
const CONTENT_SIZE_BYTES: [usize; 3] = [2, 4, 8];
const DICTIONARY_ID_BYTES: [usize; 4] = [0, 1, 2, 4];

/// Returns the DSH log format version for a filename inside a session directory:
/// - `session.v<N>.jsonl.zstd` -> `Some(N)` (e.g. `session.v4.jsonl.zstd` -> `Some(4)`)
/// - `session.jsonl.zstd` -> `Some(0)` (legacy v0–v2 format)
/// - Any other filename -> `None`
pub fn log_version(file_name: &str) -> Option<u32> {
    if file_name == "session.jsonl.zstd" {
        return Some(0);
    }
    let rest = file_name.strip_prefix("session.v")?;
    let digits = rest.strip_suffix(".jsonl.zstd")?;
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    digits.parse().ok()
}

/// Parsed line-0 `{"type": "session", ...}` header from a DSH log.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DshSessionHeader {
    pub id: Option<String>,
    pub version: Option<u32>,
    pub cwd: Option<String>,
    pub created_at: Option<i64>,
    pub parent_session: Option<String>,
    pub origin: Option<String>,
    pub agent_preset: Option<String>,
    pub delegation_depth: Option<i64>,
}

/// Semantic event kinds decoded in a single pass over a DSH JSONL log.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DshLogEventKind {
    TurnStart {
        turn: i64,
    },
    SessionTitle {
        title: String,
    },
    UserMessage {
        text: String,
        is_human: bool,
    },
    AssistantMessage {
        reasoning_blocks: Vec<String>,
        text_blocks: Vec<String>,
    },
    ToolCall {
        call_id: Option<String>,
        name: String,
        arguments_text: String,
        flock_send_content: Option<String>,
    },
    ToolResult {
        call_id: Option<String>,
        tool_name: Option<String>,
        status: Option<String>,
        output: String,
        is_error: Option<bool>,
    },
}

/// One parsed event from a DSH session log.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DshLogEvent {
    pub seq: i64,
    pub time: i64,
    pub turn: Option<i64>,
    pub kind: DshLogEventKind,
}

/// One conversational turn aggregated during the single-pass parse (for WorkRecord extraction).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DshParsedTurn {
    pub turn_index: i64,
    pub start_time: i64,
    pub end_time: i64,
    pub steps: Vec<WorkRecordStep>,
    pub assistant_texts: Vec<String>,
    pub flock_send_contents: Vec<String>,
}

impl DshParsedTurn {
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

/// Complete single-pass parse of a DSH session log.
#[derive(Debug, Clone, Default)]
pub struct ParsedDshLog {
    pub header: DshSessionHeader,
    pub events: Vec<DshLogEvent>,
    pub turns: Vec<DshParsedTurn>,
    /// Last explicit `session/title` recorded: `(title, seq, time)`.
    pub explicit_title: Option<(String, i64, i64)>,
    /// First non-empty human user message text (for fallback title derivation).
    pub first_user_text: Option<String>,
    pub first_event_time: Option<i64>,
    pub last_event_time: Option<i64>,
    /// Number of explicit `turn/start` events observed.
    pub turn_start_count: i64,
}

/// Parses a DSH session log file on disk (multi-frame `.zstd`/`.zst` or plain JSONL fallback).
pub fn parse_dsh_log_file(path: &Path) -> Result<ParsedDshLog, String> {
    parse_dsh_log_file_with_limit(
        path,
        DEFAULT_MAX_DSH_LOG_INPUT_BYTES,
        DEFAULT_MAX_DSH_LOG_OUTPUT_BYTES,
    )
}

/// Parses a DSH log with explicit compressed/input and decompressed/output byte limits.
pub fn parse_dsh_log_file_with_limit(
    path: &Path,
    max_input_bytes: usize,
    max_output_bytes: usize,
) -> Result<ParsedDshLog, String> {
    let buffer = read_file_with_limit(path, max_input_bytes)?;
    let name = path.to_string_lossy();
    if name.ends_with(".zstd") || name.ends_with(".zst") {
        parse_dsh_zstd_bytes_with_limit(&buffer, max_input_bytes, max_output_bytes)
    } else {
        Ok(parse_dsh_jsonl_bytes(&buffer))
    }
}

/// Decompresses and parses a DSH zstd log using the default safety limits.
pub fn parse_dsh_zstd_bytes(bytes: &[u8]) -> Result<ParsedDshLog, String> {
    parse_dsh_zstd_bytes_with_limit(
        bytes,
        DEFAULT_MAX_DSH_LOG_INPUT_BYTES,
        DEFAULT_MAX_DSH_LOG_OUTPUT_BYTES,
    )
}

/// Decompresses and parses a multi-frame zstd log with explicit byte limits.
pub fn parse_dsh_zstd_bytes_with_limit(
    bytes: &[u8],
    max_input_bytes: usize,
    max_output_bytes: usize,
) -> Result<ParsedDshLog, String> {
    let raw = decompress_dsh_zstd_bytes_with_limit(bytes, max_input_bytes, max_output_bytes)?;
    Ok(parse_dsh_jsonl_bytes(&raw))
}

/// Bounded RFC 8878 multi-frame decompression used by the DSH adapter.
///
/// Complete frames are walked from their headers, so a zstd magic sequence inside a compressed
/// block cannot split the stream. If a stream has a non-frame prefix, a bounded magic scan finds
/// the first valid frame and then resumes frame walking. A truncated or corrupt later frame is
/// reported as an error instead of silently returning an incomplete log.
pub fn decompress_dsh_zstd_bytes_with_limit(
    bytes: &[u8],
    max_input_bytes: usize,
    max_output_bytes: usize,
) -> Result<Vec<u8>, String> {
    if bytes.len() > max_input_bytes {
        return Err(format!(
            "DSH zstd input exceeds limit ({} > {} bytes)",
            bytes.len(),
            max_input_bytes
        ));
    }
    if bytes.is_empty() {
        return Err("DSH zstd input is empty".to_owned());
    }

    let starts_with_frame = bytes.len() >= 4 && is_zstd_frame_magic(&bytes[..4]);
    if starts_with_frame {
        decompress_frames_from(bytes, 0, max_output_bytes)
    } else {
        decompress_frames_by_scan(bytes, max_output_bytes)
    }
}

fn read_file_with_limit(path: &Path, max_input_bytes: usize) -> Result<Vec<u8>, String> {
    let metadata = fs::metadata(path).map_err(|e| format!("read {}: {e}", path.display()))?;
    read_after_stat(path, metadata.len(), max_input_bytes)
}

fn read_after_stat(path: &Path, initial_len: u64, max_input_bytes: usize) -> Result<Vec<u8>, String> {
    if initial_len > max_input_bytes as u64 {
        return Err(format!(
            "DSH log input exceeds limit ({initial_len} > {max_input_bytes} bytes)"
        ));
    }
    let file = fs::File::open(path).map_err(|e| format!("open {}: {e}", path.display()))?;
    // Metadata is only a hint. A writer can append between stat and read.
    let mut buffer = Vec::with_capacity(initial_len.min(64 * 1024) as usize);
    file.take((max_input_bytes as u64).saturating_add(1))
        .read_to_end(&mut buffer)
        .map_err(|e| format!("read {}: {e}", path.display()))?;
    if buffer.len() > max_input_bytes {
        return Err(format!(
            "DSH log input exceeds limit ({} > {} bytes)",
            buffer.len(),
            max_input_bytes
        ));
    }
    Ok(buffer)
}

fn is_zstd_frame_magic(bytes: &[u8]) -> bool {
    bytes.len() >= 4
        && (bytes[..4] == ZSTD_MAGIC_BYTES
            || (u32::from_le_bytes(bytes[..4].try_into().unwrap()) & ZSTD_SKIPPABLE_MASK
                == ZSTD_SKIPPABLE_MAGIC))
}

fn decompress_frames_from(
    bytes: &[u8],
    mut at: usize,
    max_output_bytes: usize,
) -> Result<Vec<u8>, String> {
    let mut out = Vec::new();
    let mut frame_count = 0usize;
    while at < bytes.len() {
        let magic = read_u32_le(bytes, at)?;
        let end = frame_end(bytes, at)?;
        if end <= at {
            return Err(format!("zstd frame at byte {at} does not advance"));
        }
        if magic & ZSTD_SKIPPABLE_MASK != ZSTD_SKIPPABLE_MAGIC {
            decode_frame_limited(&bytes[at..end], at, &mut out, max_output_bytes)?;
        }
        frame_count = frame_count.saturating_add(1);
        at = end;
    }
    if frame_count == 0 {
        return Err("DSH zstd stream contains no frames".to_owned());
    }
    Ok(out)
}

fn decompress_frames_by_scan(bytes: &[u8], max_output_bytes: usize) -> Result<Vec<u8>, String> {
    let mut at = 0usize;
    while at + 4 <= bytes.len() {
        if !is_zstd_frame_magic(&bytes[at..at + 4]) {
            at += 1;
            continue;
        }
        let Ok(end) = frame_end(bytes, at) else {
            at += 1;
            continue;
        };
        let magic = read_u32_le(bytes, at)?;
        let mut output = Vec::new();
        if magic & ZSTD_SKIPPABLE_MASK != ZSTD_SKIPPABLE_MAGIC
            && let Err(error) =
                decode_frame_limited(&bytes[at..end], at, &mut output, max_output_bytes)
        {
            if error.contains("output exceeds limit") {
                return Err(error);
            }
            // A magic sequence in an arbitrary prefix can look frame-shaped. Only accept
            // it after the bounded decoder validates the complete frame.
            at += 1;
            continue;
        }
        if end == bytes.len() {
            return Ok(output);
        }
        let tail =
            decompress_frames_from(bytes, end, max_output_bytes.saturating_sub(output.len()))?;
        output.extend_from_slice(&tail);
        return Ok(output);
    }
    Err("DSH log is not a zstd stream".to_owned())
}

fn decode_frame_limited(
    frame: &[u8],
    offset: usize,
    output: &mut Vec<u8>,
    max_output_bytes: usize,
) -> Result<(), String> {
    if let Some(declared) = frame_content_size(frame)?
        && declared > max_output_bytes.saturating_sub(output.len())
    {
        return Err(format!(
            "zstd output exceeds limit at frame byte {offset} (declared {declared} bytes)"
        ));
    }
    let mut decoder = zstd::stream::read::Decoder::new(frame)
        .map_err(|error| format!("zstd frame at byte {offset}: {error}"))?;
    let mut chunk = [0u8; 32 * 1024];
    loop {
        let read = decoder
            .read(&mut chunk)
            .map_err(|error| format!("zstd frame at byte {offset}: {error}"))?;
        if read == 0 {
            break;
        }
        if read > max_output_bytes.saturating_sub(output.len()) {
            return Err(format!(
                "zstd output exceeds limit at frame byte {offset} (limit {max_output_bytes} bytes)"
            ));
        }
        output.extend_from_slice(&chunk[..read]);
    }
    Ok(())
}

fn frame_content_size(frame: &[u8]) -> Result<Option<usize>, String> {
    if frame.len() < 5 || frame[..4] != ZSTD_MAGIC_BYTES {
        return Ok(None);
    }
    let descriptor = frame[4];
    let content_size_flag = descriptor >> 6;
    let single_segment = descriptor & 0x20 != 0;
    let mut at = 5usize;
    if !single_segment {
        at = at.saturating_add(1);
    }
    let dictionary_flag = usize::from(descriptor & 0x03);
    at = at.saturating_add(DICTIONARY_ID_BYTES[dictionary_flag]);
    let width = if content_size_flag == 0 {
        usize::from(single_segment)
    } else {
        CONTENT_SIZE_BYTES[(content_size_flag - 1) as usize]
    };
    if width == 0 {
        return Ok(None);
    }
    let field = frame
        .get(at..at.saturating_add(width))
        .ok_or_else(|| "truncated zstd content-size field".to_owned())?;
    let mut value = 0u64;
    for (shift, byte) in field.iter().enumerate() {
        value |= u64::from(*byte) << (shift * 8);
    }
    // The two-byte field encodes size minus 256 for both frame layouts.
    if width == 2 {
        value = value.saturating_add(256);
    }
    usize::try_from(value)
        .map(Some)
        .map_err(|_| "zstd content size does not fit this platform".to_owned())
}

fn frame_end(buffer: &[u8], start: usize) -> Result<usize, String> {
    let magic = read_u32_le(buffer, start)?;
    if magic & ZSTD_SKIPPABLE_MASK == ZSTD_SKIPPABLE_MAGIC {
        let payload = usize::try_from(read_u32_le(buffer, start + 4)?)
            .map_err(|_| format!("zstd skippable frame at byte {start} overflows"))?;
        return start
            .checked_add(8)
            .and_then(|value| value.checked_add(payload))
            .filter(|end| *end <= buffer.len())
            .ok_or_else(|| format!("truncated zstd skippable frame at byte {start}"));
    }
    if magic != ZSTD_MAGIC {
        return Err(format!("unexpected zstd magic at byte {start}"));
    }

    let mut at = start
        .checked_add(5)
        .ok_or_else(|| "zstd frame offset overflow".to_owned())?;
    let descriptor = *buffer
        .get(start + 4)
        .ok_or_else(|| format!("truncated zstd frame header at byte {start}"))?;
    let content_size_flag = descriptor >> 6;
    let single_segment = descriptor & 0x20 != 0;
    let dictionary_flag = usize::from(descriptor & 0x03);
    if !single_segment {
        at = at
            .checked_add(1)
            .ok_or_else(|| "zstd frame header overflow".to_owned())?;
    }
    at = at
        .checked_add(DICTIONARY_ID_BYTES[dictionary_flag])
        .and_then(|value| {
            value.checked_add(if content_size_flag == 0 {
                usize::from(single_segment)
            } else {
                CONTENT_SIZE_BYTES[(content_size_flag - 1) as usize]
            })
        })
        .ok_or_else(|| "zstd frame header overflow".to_owned())?;

    loop {
        let header = read_u24_le(buffer, at)?;
        at = at
            .checked_add(3)
            .ok_or_else(|| "zstd block offset overflow".to_owned())?;
        let last_block = header & 1 == 1;
        let block_type = (header >> 1) & 3;
        let block_size =
            usize::try_from(header >> 3).map_err(|_| "zstd block size overflow".to_owned())?;
        at = match block_type {
            0 | 2 => at
                .checked_add(block_size)
                .ok_or_else(|| "zstd block offset overflow".to_owned())?,
            1 => at
                .checked_add(1)
                .ok_or_else(|| "zstd RLE block overflow".to_owned())?,
            _ => return Err("reserved zstd block type".to_owned()),
        };
        if last_block {
            break;
        }
    }
    if descriptor & 0x04 != 0 {
        at = at
            .checked_add(4)
            .ok_or_else(|| "zstd checksum offset overflow".to_owned())?;
    }
    if at > buffer.len() {
        return Err(format!("truncated zstd frame at byte {start}"));
    }
    Ok(at)
}

fn read_u32_le(buffer: &[u8], at: usize) -> Result<u32, String> {
    let slice = buffer
        .get(at..at.saturating_add(4))
        .ok_or_else(|| format!("truncated zstd frame header at byte {at}"))?;
    Ok(u32::from_le_bytes(slice.try_into().unwrap()))
}

fn read_u24_le(buffer: &[u8], at: usize) -> Result<u32, String> {
    let slice = buffer
        .get(at..at.saturating_add(3))
        .ok_or_else(|| format!("truncated zstd frame body at byte {at}"))?;
    Ok(u32::from(slice[0]) | (u32::from(slice[1]) << 8) | (u32::from(slice[2]) << 16))
}

/// Single-pass parser for decompressed DSH JSONL text.
pub fn parse_dsh_jsonl(text: &str) -> ParsedDshLog {
    parse_dsh_jsonl_bytes(text.as_bytes())
}

/// Parses JSONL by splitting the decompressed bytes at newline (`\n`) boundaries.
///
/// Each line is decoded independently. Invalid UTF-8 is replaced only in that line, so a
/// malformed or half-written tail cannot panic or force a lossy conversion of the whole log.
pub fn parse_dsh_jsonl_bytes(bytes: &[u8]) -> ParsedDshLog {
    let mut parsed = ParsedDshLog::default();
    let mut last_time = 0;
    let mut tool_names: HashMap<String, String> = HashMap::new();
    let mut first_record_checked = false;

    for (line_no, raw_line) in bytes.split(|byte| *byte == b'\n').enumerate() {
        let raw_line = raw_line.strip_suffix(b"\r").unwrap_or(raw_line);
        let raw_line = if line_no == 0 {
            raw_line.strip_prefix(b"\xef\xbb\xbf").unwrap_or(raw_line)
        } else {
            raw_line
        };
        let line = String::from_utf8_lossy(raw_line);
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let Some(record) = parse_record(line) else {
            // Invalid JSON and an incomplete final line are ignored safely.
            continue;
        };

        if !first_record_checked {
            first_record_checked = true;
            if string_field(&record, "type") == Some("session") {
                parsed.header = DshSessionHeader {
                    id: non_empty_string_field(&record, "id").map(str::to_owned),
                    version: number_field(&record, "version").and_then(|v| u32::try_from(v).ok()),
                    cwd: non_empty_string_field(&record, "cwd").map(str::to_owned),
                    created_at: number_field(&record, "createdAt")
                        .map(normalize_dsh_timestamp_millis),
                    parent_session: non_empty_string_field(&record, "parentSession")
                        .map(str::to_owned),
                    origin: non_empty_string_field(&record, "origin").map(str::to_owned),
                    agent_preset: non_empty_string_field(&record, "agentPreset").map(str::to_owned),
                    delegation_depth: number_field(&record, "delegationDepth"),
                };
                last_time = parsed.header.created_at.unwrap_or(0);
                continue;
            }
        }

        let seq = number_field(&record, "seq").unwrap_or((line_no + 1) as i64);
        let explicit_time = number_field(&record, "time").map(normalize_dsh_timestamp_millis);
        if let Some(t) = explicit_time {
            parsed.first_event_time.get_or_insert(t);
            if t > last_time {
                last_time = t;
            }
            if parsed.last_event_time.is_none_or(|prev| t > prev) {
                parsed.last_event_time = Some(t);
            }
        }
        let event_time = explicit_time.unwrap_or(last_time);
        let data = record.get("data");
        let turn_num = data.and_then(|d| number_field(d, "turn"));

        match string_field(&record, "type").unwrap_or("") {
            "turn/start" => {
                parsed.turn_start_count += 1;
                let turn_idx = turn_num.unwrap_or((parsed.turns.len() + 1) as i64);
                parsed.turns.push(DshParsedTurn::new(turn_idx, event_time));
                parsed.events.push(DshLogEvent {
                    seq,
                    time: event_time,
                    turn: Some(turn_idx),
                    kind: DshLogEventKind::TurnStart { turn: turn_idx },
                });
            }
            "session/title" => {
                if let Some(title_str) = data
                    .and_then(|d| non_empty_string_field(d, "title"))
                    .map(str::to_owned)
                {
                    parsed.explicit_title = Some((title_str.clone(), seq, event_time));
                    parsed.events.push(DshLogEvent {
                        seq,
                        time: event_time,
                        turn: None,
                        kind: DshLogEventKind::SessionTitle { title: title_str },
                    });
                }
            }
            "user/message" => {
                let source_kind = data
                    .and_then(|d| d.get("source"))
                    .and_then(|s| string_field(s, "kind"));
                let is_human = source_kind == Some("user");
                let text = extract_text_blocks(data.and_then(|d| d.get("content")));
                if is_human && !text.trim().is_empty() && parsed.first_user_text.is_none() {
                    parsed.first_user_text = Some(text.clone());
                }
                if !text.is_empty() {
                    parsed.events.push(DshLogEvent {
                        seq,
                        time: event_time,
                        turn: turn_num,
                        kind: DshLogEventKind::UserMessage { text, is_human },
                    });
                }
            }
            "assistant/message" => {
                let Some(blocks) = data
                    .and_then(|d| d.get("message"))
                    .and_then(|m| m.get("content"))
                    .and_then(Value::as_array)
                else {
                    continue;
                };
                let mut reasoning_blocks = Vec::new();
                let mut text_blocks = Vec::new();
                let turn = ensure_turn(&mut parsed.turns, event_time);
                turn.touch_time(event_time);

                for block in blocks {
                    match string_field(block, "type").unwrap_or("") {
                        "reasoning" => {
                            if let Some(t) = string_field(block, "text")
                                && !t.trim().is_empty()
                            {
                                reasoning_blocks.push(t.to_owned());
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
                        "text" => {
                            if let Some(t) = string_field(block, "text")
                                && !t.trim().is_empty()
                            {
                                text_blocks.push(t.to_owned());
                                turn.assistant_texts.push(t.to_owned());
                            }
                        }
                        _ => {}
                    }
                }

                if !reasoning_blocks.is_empty() || !text_blocks.is_empty() {
                    parsed.events.push(DshLogEvent {
                        seq,
                        time: event_time,
                        turn: turn_num,
                        kind: DshLogEventKind::AssistantMessage {
                            reasoning_blocks,
                            text_blocks,
                        },
                    });
                }
            }
            "tool/call" => {
                let Some(d) = data else {
                    continue;
                };
                let name = string_field(d, "name").unwrap_or("tool").to_owned();
                let call_id = string_field(d, "callId")
                    .or_else(|| string_field(d, "id"))
                    .map(str::to_owned);
                let args_val = d.get("arguments");
                let arguments_text = argument_text(args_val);
                let flock_send_content = if name == "flock_send" || name.ends_with("flock_send") {
                    extract_flock_send_content(args_val)
                } else {
                    None
                };

                let turn = ensure_turn(&mut parsed.turns, event_time);
                turn.touch_time(event_time);
                if let Some(ref content) = flock_send_content {
                    turn.flock_send_contents.push(content.clone());
                }
                turn.steps.push(WorkRecordStep {
                    seq,
                    time: event_time,
                    kind: WorkStepKind::ToolCall,
                    text: None,
                    call_id: call_id.clone(),
                    tool_name: Some(name.clone()),
                    tool_input: (!arguments_text.trim().is_empty())
                        .then_some(arguments_text.clone()),
                    tool_output: None,
                    is_error: None,
                });

                if let Some(ref cid) = call_id {
                    tool_names.insert(cid.clone(), name.clone());
                }

                parsed.events.push(DshLogEvent {
                    seq,
                    time: event_time,
                    turn: turn_num,
                    kind: DshLogEventKind::ToolCall {
                        call_id,
                        name,
                        arguments_text,
                        flock_send_content,
                    },
                });
            }
            "tool/result" => {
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
                let tool_name = msg
                    .and_then(|m| string_field(m, "toolName").or_else(|| string_field(m, "name")))
                    .or_else(|| string_field(d, "toolName"))
                    .or_else(|| string_field(d, "name"))
                    .map(str::to_owned)
                    .or_else(|| {
                        call_id
                            .as_ref()
                            .and_then(|cid| tool_names.get(cid).cloned())
                    });
                let status = msg
                    .and_then(|m| string_field(m, "status"))
                    .or_else(|| string_field(d, "status"))
                    .map(str::to_owned);
                let output = msg
                    .and_then(|m| m.get("content").or_else(|| m.get("output")))
                    .or_else(|| data.and_then(|d| d.get("content")))
                    .or_else(|| data.and_then(|d| d.get("output")))
                    .or_else(|| data.and_then(|d| d.get("result")))
                    .map(extract_text_from_value)
                    .unwrap_or_default();
                let is_error = msg
                    .and_then(|m| m.get("isError").and_then(Value::as_bool))
                    .or_else(|| d.get("isError").and_then(Value::as_bool))
                    .or_else(|| d.get("is_error").and_then(Value::as_bool));

                let turn = ensure_turn(&mut parsed.turns, event_time);
                turn.touch_time(event_time);
                turn.steps.push(WorkRecordStep {
                    seq,
                    time: event_time,
                    kind: WorkStepKind::ToolResult,
                    text: None,
                    call_id: call_id.clone(),
                    tool_name: tool_name.clone(),
                    tool_input: None,
                    tool_output: (!output.trim().is_empty()).then_some(output.clone()),
                    is_error,
                });

                parsed.events.push(DshLogEvent {
                    seq,
                    time: event_time,
                    turn: turn_num,
                    kind: DshLogEventKind::ToolResult {
                        call_id,
                        tool_name,
                        status,
                        output,
                        is_error,
                    },
                });
            }
            _ => {}
        }
    }

    parsed
}

/// Converts a [`ParsedDshLog`] into a [`ParsedSession`] for Flock SessionGraph indexing.
pub fn to_parsed_session(
    parsed: &ParsedDshLog,
    fallback_id: &str,
    workspace_fallback: &str,
    fallback_mtime_ms: i64,
    limits: &ParseLimits,
) -> ParsedSession {
    let id = parsed
        .header
        .id
        .clone()
        .unwrap_or_else(|| fallback_id.to_owned());
    let cwd = parsed
        .header
        .cwd
        .clone()
        .unwrap_or_else(|| workspace_fallback.to_owned());

    let mut created_at = parsed
        .header
        .created_at
        .filter(|&t| t > 0)
        .or_else(|| parsed.first_event_time.filter(|&t| t > 0))
        .unwrap_or(0);
    let mut last_at = parsed
        .last_event_time
        .filter(|&t| t > 0)
        .unwrap_or(created_at);

    if fallback_mtime_ms > 0 {
        if created_at == 0 {
            created_at = fallback_mtime_ms;
        }
        if last_at == 0 {
            last_at = fallback_mtime_ms;
        }
    }
    if last_at < created_at {
        last_at = created_at;
    }

    let mut entries: Vec<ParsedEntry> = Vec::new();
    for event in &parsed.events {
        match &event.kind {
            DshLogEventKind::UserMessage { text, is_human } if *is_human => {
                push_entry(
                    &mut entries,
                    "user",
                    text,
                    event.seq,
                    event.time,
                    event.turn,
                    limits.max_entry_chars,
                );
            }
            DshLogEventKind::AssistantMessage { text_blocks, .. } => {
                for text in text_blocks {
                    push_entry(
                        &mut entries,
                        "assistant",
                        text,
                        event.seq,
                        event.time,
                        event.turn,
                        limits.max_entry_chars,
                    );
                }
            }
            DshLogEventKind::ToolCall {
                name,
                arguments_text,
                ..
            } => {
                let text = if arguments_text.is_empty() {
                    name.clone()
                } else {
                    format!("{name} {arguments_text}")
                };
                push_entry(
                    &mut entries,
                    "tool",
                    &text,
                    event.seq,
                    event.time,
                    event.turn,
                    limits.tool_call_chars,
                );
            }
            DshLogEventKind::ToolResult {
                tool_name,
                status,
                output,
                is_error,
                ..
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
                        event.seq,
                        event.time,
                        event.turn,
                        limits.tool_call_chars,
                    );
                }
            }
            _ => {}
        }
    }

    let (title, title_seq, title_time) = match &parsed.explicit_title {
        Some((t, seq, time)) => (Some(t.clone()), *seq, *time),
        None => {
            let fallback = parsed
                .first_user_text
                .as_deref()
                .and_then(fallback_title_from_text);
            (fallback, 0, last_at)
        }
    };

    if let Some(ref t) = title {
        push_entry(
            &mut entries,
            "title",
            t.trim(),
            title_seq,
            title_time,
            None,
            limits.max_entry_chars,
        );
    }

    let turns = if parsed.turn_start_count > 0 {
        parsed.turn_start_count
    } else {
        parsed.turns.len() as i64
    };

    ParsedSession {
        id,
        cwd,
        created_at,
        last_at,
        title,
        parent_session: parsed.header.parent_session.clone(),
        origin: parsed.header.origin.clone(),
        agent_preset: parsed.header.agent_preset.clone(),
        turns,
        entries,
    }
}

/// Extracts a per-turn [`WorkRecordResult`] directly from a DSH session log file.
pub fn extract_work_record_from_dsh_log(
    source_path: &Path,
    req: &WorkRecordRequest,
) -> flock_sessiongraph::Result<Option<WorkRecordResult>> {
    let session_id = req.session_id.trim().to_owned();
    let parsed = match parse_dsh_log_file(source_path) {
        Ok(p) => p,
        Err(reason) => {
            return Ok(Some(WorkRecordResult {
                available: false,
                source: Some(DSH_PEER_ID.to_owned()),
                session_id: Some(session_id),
                turn: None,
                steps: Vec::new(),
                note: Some(reason),
            }));
        }
    };

    if parsed.turns.is_empty() {
        return Ok(Some(WorkRecordResult {
            available: false,
            source: Some(DSH_PEER_ID.to_owned()),
            session_id: Some(session_id),
            turn: None,
            steps: Vec::new(),
            note: Some("No model work steps recorded in source log".to_owned()),
        }));
    }

    let target_ms = req
        .target_time_ms
        .map(normalize_dsh_timestamp_millis)
        .filter(|time| *time > 0);
    let max_steps = req.max_steps.unwrap_or(DEFAULT_MAX_WORK_STEPS).max(1);
    let Some(turn) = select_matching_turn(&parsed.turns, target_ms, req.message_content.as_deref())
    else {
        return Ok(Some(WorkRecordResult {
            available: false,
            source: Some(DSH_PEER_ID.to_owned()),
            session_id: Some(session_id),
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
        source: Some(DSH_PEER_ID.to_owned()),
        session_id: Some(session_id),
        turn: Some(turn.turn_index),
        steps,
        note: if available {
            None
        } else {
            Some("Matched turn had no thinking or tool steps".to_owned())
        },
    }))
}

/// Derives a fallback short title from the first non-empty, non-XML-tag line of user text.
pub fn fallback_title_from_text(text: &str) -> Option<String> {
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

fn ensure_turn(turns: &mut Vec<DshParsedTurn>, default_time: i64) -> &mut DshParsedTurn {
    if turns.is_empty() {
        turns.push(DshParsedTurn::new(1, default_time));
    }
    turns.last_mut().expect("non-empty turns")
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
    if text.trim().is_empty() {
        return;
    }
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
        let width = ch.len_utf16();
        if units + width > max_units {
            return (text[..end].to_owned(), true);
        }
        units += width;
        end = idx + ch.len_utf8();
    }
    (text.to_owned(), false)
}

fn parse_record(line: &str) -> Option<Value> {
    let val: Value = serde_json::from_str(line).ok()?;
    val.is_object().then_some(val)
}

fn string_field<'a>(value: &'a Value, key: &str) -> Option<&'a str> {
    value.get(key).and_then(Value::as_str)
}

fn non_empty_string_field<'a>(value: &'a Value, key: &str) -> Option<&'a str> {
    string_field(value, key).filter(|s| !s.trim().is_empty())
}

fn number_field(value: &Value, key: &str) -> Option<i64> {
    let v = value.get(key)?;
    if let Some(i) = v.as_i64() {
        return Some(i);
    }
    let f = v.as_f64()?;
    f.is_finite().then_some(f as i64)
}

fn extract_text_blocks(content: Option<&Value>) -> String {
    let Some(blocks) = content.and_then(Value::as_array) else {
        return String::new();
    };
    let parts: Vec<&str> = blocks
        .iter()
        .filter(|b| string_field(b, "type") == Some("text"))
        .filter_map(|b| string_field(b, "text"))
        .filter(|t| !t.is_empty())
        .collect();
    parts.join("\n")
}

fn argument_text(value: Option<&Value>) -> String {
    match value {
        Some(Value::String(s)) => s.clone(),
        None | Some(Value::Null) => String::new(),
        Some(v) => serde_json::to_string(v).unwrap_or_default(),
    }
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
                        if matches!(
                            btype,
                            "text" | "input_text" | "output_text" | "summary_text"
                        ) {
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

fn select_matching_turn<'a>(
    turns: &'a [DshParsedTurn],
    target_time_ms: Option<i64>,
    message_content: Option<&str>,
) -> Option<&'a DshParsedTurn> {
    let needle = message_content
        .map(normalize_for_match)
        .filter(|s| !s.is_empty());

    // Priority 1: match message text against `flock_send` args or assistant text.
    if let Some(ref snippet) = needle {
        let mut text_matches: Vec<&DshParsedTurn> = turns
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

    // Priority 2: closest turn by timestamp within 10-minute window.
    if let Some(target) = target_time_ms {
        let mut timed: Vec<(&DshParsedTurn, i64)> = turns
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

fn clip_step(mut step: WorkRecordStep) -> WorkRecordStep {
    step.text = step.text.map(|s| clip_utf16(&s, MAX_WORK_STEP_CHARS).0);
    step.tool_input = step
        .tool_input
        .map(|s| clip_utf16(&s, MAX_WORK_STEP_CHARS).0);
    step.tool_output = step
        .tool_output
        .map(|s| clip_utf16(&s, MAX_WORK_STEP_CHARS).0);
    step
}

#[cfg(test)]
mod tests {
    use super::*;

    fn frame(payload: &[u8]) -> Vec<u8> {
        zstd::encode_all(payload, 3).expect("zstd frame")
    }

    fn skippable(payload: &[u8]) -> Vec<u8> {
        let mut frame = Vec::with_capacity(8 + payload.len());
        frame.extend_from_slice(&0x184d2a50u32.to_le_bytes());
        frame.extend_from_slice(&(payload.len() as u32).to_le_bytes());
        frame.extend_from_slice(payload);
        frame
    }

    #[test]
    fn growth_after_stat_stops_at_the_first_excess_byte() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("sample-entry.jsonl");
        fs::write(&path, b"he").unwrap();
        let initial = fs::metadata(&path).unwrap().len();
        fs::write(&path, b"hello").unwrap();
        assert_eq!(read_after_stat(&path, initial, 5).unwrap(), b"hello");
        for len in [6, 7, 1024 * 1024] {
            fs::write(&path, vec![b'x'; len]).unwrap();
            assert_eq!(
                read_after_stat(&path, initial, 5).unwrap_err(),
                "DSH log input exceeds limit (6 > 5 bytes)"
            );
        }
    }

    #[test]
    fn timestamp_normalization_handles_all_units_and_bounds() {
        let seconds = 1_774_576_703_i64;
        assert_eq!(normalize_dsh_timestamp_millis(seconds), seconds * 1_000);
        assert_eq!(
            normalize_dsh_timestamp_millis(seconds * 1_000),
            seconds * 1_000
        );
        assert_eq!(
            normalize_dsh_timestamp_millis(seconds * 1_000_000),
            seconds * 1_000
        );
        assert_eq!(
            normalize_dsh_timestamp_millis(seconds * 1_000_000_000),
            seconds * 1_000
        );
        assert_eq!(normalize_dsh_timestamp_millis(0), 0);
        assert_eq!(normalize_dsh_timestamp_millis(-1), 0);
        assert_eq!(normalize_dsh_timestamp_millis(i64::MIN), 0);
        assert_eq!(normalize_dsh_timestamp_millis(i64::MAX), 0);
    }

    #[test]
    fn log_version_accepts_legacy_v0_and_rejects_near_matches() {
        assert_eq!(log_version("session.jsonl.zstd"), Some(0));
        assert_eq!(log_version("session.v0.jsonl.zstd"), Some(0));
        assert_eq!(log_version("session.v12.jsonl.zstd"), Some(12));
        for name in [
            "session.v.jsonl.zstd",
            "session.vabc.jsonl.zstd",
            "session.jsonl.zstd.tmp",
            "Session.jsonl.zstd",
            "session.V2.jsonl.zstd",
            "session.v2.jsonl.ZSTD",
        ] {
            assert_eq!(log_version(name), None, "unexpected match for {name}");
        }
    }

    #[test]
    fn byte_parser_accepts_v0_logs_without_a_header() {
        let parsed = parse_dsh_jsonl_bytes(
            br#"{"type":"user/message","seq":1,"time":1774576704,"data":{"source":{"kind":"user"},"content":[{"type":"text","text":"legacy"}]}}
"#,
        );
        assert!(parsed.header.id.is_none());
        assert_eq!(parsed.first_user_text.as_deref(), Some("legacy"));
        assert_eq!(parsed.events.len(), 1);
    }

    #[test]
    fn byte_parser_handles_crlf_invalid_utf8_and_half_written_tail() {
        let bytes = [
            br#"{"type":"session","id":"byte-lines","createdAt":1774576703}"#.as_slice(),
            b"\r\n".as_slice(),
            r#"{"type":"user/message","seq":1,"time":1774576704,"data":{"source":{"kind":"user"},"content":[{"type":"text","text":"中文"}]}}"#.as_bytes(),
            b"\n".as_slice(),
            &[0xff, 0xfe, b'\n'][..],
            br#"{"type":"user/message","seq":2,"data":{"source":{"kind":"user"},"content":[{"type":"text","text":"half"}]}"#.as_slice(),
        ]
        .concat();
        let parsed = parse_dsh_jsonl_bytes(&bytes);
        assert_eq!(parsed.header.id.as_deref(), Some("byte-lines"));
        assert!(parsed
            .events
            .iter()
            .any(|event| matches!(&event.kind, DshLogEventKind::UserMessage { text, .. } if text == "中文")));
        assert_eq!(parsed.events.len(), 1);
    }

    #[test]
    fn bounded_decoder_walks_skippable_and_multiframe_data_without_magic_splitting() {
        let mut first = br#"{"type":"session","id":"magic","createdAt":1774576703,"cwd":"/repo"}
{"type":"user/message","seq":1,"time":1774576704,"data":{"source":{"kind":"user"},"content":[{"type":"text","text":"contains magic bytes"}]}}
"#.to_vec();
        // These bytes are inside the compressed payload and must not be treated as a frame split.
        first.extend_from_slice(&[0x28, 0xb5, 0x2f, 0xfd]);
        first.push(b'\n');
        let second = r#"{"type":"assistant/message","seq":2,"time":1774576705,"data":{"message":{"content":[{"type":"text","text":"跨帧中文"}]}}}
"#.as_bytes();
        let mut compressed = frame(&first);
        compressed.extend_from_slice(&skippable(b"metadata"));
        compressed.extend_from_slice(&frame(second));
        let parsed = parse_dsh_zstd_bytes_with_limit(&compressed, compressed.len(), 4096).unwrap();
        assert_eq!(parsed.header.id.as_deref(), Some("magic"));
        assert!(parsed.events.iter().any(|event| matches!(
            &event.kind,
            DshLogEventKind::AssistantMessage { text_blocks, .. } if text_blocks.iter().any(|text| text == "跨帧中文")
        )));
    }

    #[test]
    fn bounded_decoder_uses_magic_scan_only_for_a_non_frame_prefix() {
        let mut prefixed = b"DSH prefix\0".to_vec();
        prefixed.extend_from_slice(&frame(b"prefixed\n"));
        assert_eq!(
            decompress_dsh_zstd_bytes_with_limit(&prefixed, prefixed.len(), 128).unwrap(),
            b"prefixed\n"
        );
    }

    #[test]
    fn bounded_decoder_rejects_output_budget_and_truncated_tail() {
        let payload = vec![b'a'; 32 * 1024];
        let compressed = frame(&payload);
        let error = decompress_dsh_zstd_bytes_with_limit(&compressed, compressed.len(), 128)
            .expect_err("output budget must stop decompression");
        assert!(error.contains("output exceeds limit"));

        let mut truncated = frame(b"complete\n");
        truncated.extend_from_slice(&[0x28, 0xb5, 0x2f, 0xfd, 0x20]);
        let error = decompress_dsh_zstd_bytes_with_limit(
            &truncated,
            truncated.len(),
            DEFAULT_MAX_DSH_LOG_OUTPUT_BYTES,
        )
        .expect_err("truncated tail must be reported");
        assert!(error.contains("truncated") || error.contains("header"));
    }
}
