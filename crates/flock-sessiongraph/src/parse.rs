//! Normalized session/entry types, DSH JSONL parser, and shared text/timestamp helpers.

use std::io::Read;

use serde_json::Value;
use zstd::stream::read::Decoder;

/// Maximum decompressed bytes across all frames of a DSH log by default.
pub const DEFAULT_MAX_DECOMPRESSED_BYTES: usize = crate::DEFAULT_MAX_FILE_BYTES as usize;

/// Bounds applied while normalizing one session's entries.
#[derive(Debug, Clone, Copy, serde::Serialize, serde::Deserialize)]
pub struct ParseLimits {
    /// Longest message text stored whole; longer text is clipped.
    pub max_entry_chars: usize,
    /// Longest tool invocation text (name plus arguments) stored whole.
    pub tool_call_chars: usize,
}

/// One searchable entry extracted from a session log.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct ParsedEntry {
    /// Event sequence number inside the session.
    pub seq: i64,
    /// Event timestamp, epoch milliseconds.
    pub time: i64,
    /// Turn the entry belongs to, when the event records one.
    pub turn: Option<i64>,
    /// What the entry is: `user`, `assistant`, `tool`, `tool_result`, or `title`.
    #[serde(deserialize_with = "crate::wire_kind")]
    pub kind: crate::ScannerLabel,
    /// Entry text, already bounded by the parse limits.
    pub text: String,
    /// True when the source is incomplete or the index clipped the text.
    pub clipped: bool,
}

/// One session log, normalized for the index.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct ParsedSession {
    /// Session id (`session-...` or bare uuid).
    pub id: String,
    /// Working directory the session ran in.
    pub cwd: String,
    /// Epoch milliseconds of the session's first event.
    pub created_at: i64,
    /// Epoch milliseconds of the session's last event.
    pub last_at: i64,
    /// Final session title, when recorded.
    pub title: Option<String>,
    /// Parent session id when delegated from another.
    pub parent_session: Option<String>,
    /// Session origin label (`user`, `subagent`, ...), when recorded.
    pub origin: Option<String>,
    /// Agent preset / label when recorded (read-only metadata from DSH/Codex logs).
    pub agent_preset: Option<String>,
    /// Number of turns the session contains.
    pub turns: i64,
    /// Searchable entries in chronological order (the title entry last).
    pub entries: Vec<ParsedEntry>,
}

/// Parse one DSH session log from its raw compressed bytes.
pub fn parse_session_log(
    buffer: &[u8],
    fallback_id: &str,
    limits: &ParseLimits,
) -> Result<ParsedSession, String> {
    parse_session_log_with_limit(buffer, fallback_id, limits, DEFAULT_MAX_DECOMPRESSED_BYTES)
}

/// Parse a DSH log with a caller-supplied cumulative decompression budget.
pub fn parse_session_log_with_limit(
    buffer: &[u8],
    fallback_id: &str,
    limits: &ParseLimits,
    max_bytes: usize,
) -> Result<ParsedSession, String> {
    let raw = decompress_zstd_bounded_prefix(buffer, max_bytes)?;
    Ok(parse_jsonl(
        &String::from_utf8_lossy(&raw),
        fallback_id,
        limits,
    ))
}

/// Decode consecutive complete zstd frames. An interrupted append leaves the last
/// complete prefix usable. Exceeding the byte budget is always a hard failure.
pub fn decompress_zstd_bounded_prefix(
    mut input: &[u8],
    max_bytes: usize,
) -> Result<Vec<u8>, String> {
    let mut output = Vec::new();
    let mut complete = false;
    let mut chunk = [0_u8; 16 * 1024];
    while !input.is_empty() {
        // ZSTD_findFrameCompressedSize walks the RFC 8878 frame and block headers
        // (including RLE blocks and checksum trailers), never scanning payload for magic.
        let size = match zstd::zstd_safe::find_frame_compressed_size(input) {
            Ok(n) if n >= 4 && n <= input.len() => n,
            _ if complete => break,
            _ => return Err("invalid or truncated zstd frame".into()),
        };
        let (frame, rest) = input.split_at(size);
        input = rest;
        if matches!(&frame[..4], [0x50..=0x5f, 0x2a, 0x4d, 0x18]) {
            continue;
        }
        let start = output.len();
        let mut decoder = Decoder::with_buffer(frame)
            .map_err(|e| format!("zstd decoder: {e}"))?
            .single_frame();
        loop {
            // Probe one extra byte so finishing exactly at the limit is allowed.
            let remaining = max_bytes - output.len();
            let read_len = chunk.len().min(remaining.saturating_add(1));
            match decoder.read(&mut chunk[..read_len]) {
                Ok(0) => {
                    complete = true;
                    break;
                }
                Ok(n) if n > remaining => {
                    return Err(format!(
                        "zstd decompressed size exceeds limit of {max_bytes} bytes"
                    ));
                }
                Ok(n) => {
                    // Grow geometrically within the caller's budget, including non-power-of-two caps.
                    if output.capacity() - output.len() < n {
                        let additional = output.len().max(n).min(remaining);
                        output
                            .try_reserve_exact(additional)
                            .map_err(|e| format!("zstd output allocation: {e}"))?;
                    }
                    output.extend_from_slice(&chunk[..n]);
                }
                Err(_) if complete => {
                    output.truncate(start);
                    return Ok(output);
                }
                Err(e) => return Err(format!("zstd: {e}")),
            }
        }
    }
    if !complete {
        return Err("session log contains no zstd data frame".into());
    }
    Ok(output)
}

/// Parse the decompressed JSONL text of one DSH session log.
pub fn parse_jsonl(text: &str, fallback_id: &str, limits: &ParseLimits) -> ParsedSession {
    let first_line = text
        .split('\n')
        .enumerate()
        .find(|(_, line)| !line.trim().is_empty())
        .map(|(index, _)| index);

    let mut header: Option<Value> = None;
    let mut start = 0usize;
    if let Some(index) = first_line {
        let record = text.split('\n').nth(index).and_then(parse_record);
        if record
            .as_ref()
            .and_then(|record| record.get("type"))
            .and_then(Value::as_str)
            == Some("session")
        {
            header = record;
            start = index + 1;
        } else {
            start = index;
        }
    }

    let id = header
        .as_ref()
        .and_then(|header| string_field(header, "id"))
        .unwrap_or(fallback_id)
        .to_owned();
    let mut created_at = header
        .as_ref()
        .and_then(|header| number_field(header, "createdAt"))
        .unwrap_or(0);
    let parent_session = header
        .as_ref()
        .and_then(|header| string_field(header, "parentSession"))
        .map(str::to_owned);
    let origin = header
        .as_ref()
        .and_then(|header| string_field(header, "origin"))
        .map(str::to_owned);
    let agent_preset = header
        .as_ref()
        .and_then(|header| string_field(header, "agentPreset"))
        .map(str::to_owned);
    let cwd = header
        .as_ref()
        .and_then(|header| string_field(header, "cwd"))
        .unwrap_or_default()
        .to_owned();

    let mut entries: Vec<ParsedEntry> = Vec::new();
    let mut title: Option<String> = None;
    let mut title_seq = 0i64;
    let mut title_time = 0i64;
    let mut first_event_time: Option<i64> = None;
    let mut last_at = created_at;
    let mut turns = 0i64;

    for line in text.split('\n').skip(start) {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let Some(record) = parse_record(line) else {
            continue;
        };

        let seq = number_field(&record, "seq").unwrap_or(0);
        let time = number_field(&record, "time");
        if let Some(time) = time {
            first_event_time.get_or_insert(time);
            if time > last_at {
                last_at = time;
            }
        }
        let event_time = time.unwrap_or(last_at);

        match record.get("type").and_then(Value::as_str).unwrap_or("") {
            "turn/start" => turns += 1,
            "session/title" => {
                let data = record.get("data");
                if let Some(next) = data.and_then(|data| string_field(data, "title"))
                    && !next.trim().is_empty()
                {
                    title = Some(next.to_owned());
                    title_seq = seq;
                    title_time = event_time;
                }
            }
            "user/message" => {
                let data = record.get("data");
                let kind = data
                    .and_then(|data| data.get("source"))
                    .and_then(|source| string_field(source, "kind"));
                if kind != Some("user") {
                    continue;
                }
                let text = text_blocks(data.and_then(|data| data.get("content")));
                if !text.is_empty() {
                    push_entry(
                        &mut entries,
                        "user",
                        text,
                        seq,
                        event_time,
                        data.and_then(|data| number_field(data, "turn")),
                        limits.max_entry_chars,
                    );
                }
            }
            "assistant/message" => {
                let data = record.get("data");
                let blocks = data
                    .and_then(|data| data.get("message"))
                    .and_then(|message| message.get("content"))
                    .and_then(Value::as_array);
                let Some(blocks) = blocks else {
                    continue;
                };
                for block in blocks {
                    if string_field(block, "type") != Some("text") {
                        continue;
                    }
                    let Some(text) = string_field(block, "text") else {
                        continue;
                    };
                    if text.trim().is_empty() {
                        continue;
                    }
                    push_entry(
                        &mut entries,
                        "assistant",
                        text.to_owned(),
                        seq,
                        event_time,
                        data.and_then(|data| number_field(data, "turn")),
                        limits.max_entry_chars,
                    );
                }
            }
            "tool/call" => {
                let data = record.get("data");
                let name = data
                    .and_then(|data| string_field(data, "name"))
                    .unwrap_or_default();
                let args = argument_text(data.and_then(|data| data.get("arguments")));
                let text = if args.is_empty() {
                    name.to_owned()
                } else {
                    format!("{name} {args}")
                };
                if text.trim().is_empty() {
                    continue;
                }
                push_entry(
                    &mut entries,
                    "tool",
                    text,
                    seq,
                    event_time,
                    data.and_then(|data| number_field(data, "turn")),
                    limits.tool_call_chars,
                );
            }
            "tool/result" => {
                let Some(data) = record.get("data") else {
                    continue;
                };
                let msg = data.get("message");
                let tool_name = msg
                    .and_then(|m| string_field(m, "toolName").or_else(|| string_field(m, "name")))
                    .or_else(|| string_field(data, "toolName"))
                    .or_else(|| string_field(data, "name"));
                let status = msg
                    .and_then(|m| string_field(m, "status"))
                    .or_else(|| string_field(data, "status"));
                let is_error = msg
                    .and_then(|m| m.get("isError").and_then(Value::as_bool))
                    .or_else(|| data.get("isError").and_then(Value::as_bool))
                    .or_else(|| data.get("is_error").and_then(Value::as_bool));
                let output = msg
                    .and_then(|m| m.get("content").or_else(|| m.get("output")))
                    .or_else(|| data.get("content"))
                    .or_else(|| data.get("output"))
                    .or_else(|| data.get("result"))
                    .map(extract_text_from_value)
                    .unwrap_or_default();
                let text = format_tool_result_text(tool_name, status, is_error, &output);
                if !text.is_empty() {
                    push_entry(
                        &mut entries,
                        "tool_result",
                        text,
                        seq,
                        event_time,
                        number_field(data, "turn"),
                        limits.tool_call_chars,
                    );
                }
            }
            _ => {}
        }
    }

    if created_at == 0
        && let Some(time) = first_event_time
    {
        created_at = time;
    }
    if last_at < created_at {
        last_at = created_at;
    }
    push_title_entry(&mut entries, &title, title_seq, title_time, limits.max_entry_chars);

    ParsedSession {
        id,
        cwd,
        created_at,
        last_at,
        title,
        parent_session,
        origin,
        agent_preset,
        turns,
        entries,
    }
}

/// Append a `title` entry at the end of `entries` when `title` is present and non-blank.
pub(crate) fn push_title_entry(
    entries: &mut Vec<ParsedEntry>,
    title: &Option<String>,
    seq: i64,
    time: i64,
    max_entry_chars: usize,
) {
    if let Some(title) = title {
        let trimmed = title.trim();
        if !trimmed.is_empty() {
            let (text, clipped) = clip_text(trimmed, max_entry_chars);
            entries.push(ParsedEntry {
                seq,
                time,
                turn: None,
                kind: "title",
                text,
                clipped,
            });
        }
    }
}

/// Append one bounded entry, unless its text is blank.
pub(crate) fn push_entry(
    entries: &mut Vec<ParsedEntry>,
    kind: &'static str,
    text: String,
    seq: i64,
    time: i64,
    turn: Option<i64>,
    max_chars: usize,
) {
    if text.trim().is_empty() {
        return;
    }
    let (text, clipped) = clip_text(&text, max_chars);
    entries.push(ParsedEntry {
        seq,
        time,
        turn,
        kind,
        text,
        clipped,
    });
}

/// Bound one text to the configured UTF-16 code-unit cap.
pub fn clip_text(text: &str, max_chars: usize) -> (String, bool) {
    if text.encode_utf16().count() <= max_chars {
        return (text.to_owned(), false);
    }
    let mut taken = 0usize;
    let mut end = 0usize;
    for (index, character) in text.char_indices() {
        let width = character.len_utf16();
        if taken + width > max_chars {
            break;
        }
        taken += width;
        end = index + character.len_utf8();
    }
    (text[..end].to_owned(), true)
}

/// Concatenate the text blocks of a message's content array.
fn text_blocks(content: Option<&Value>) -> String {
    let Some(blocks) = content.and_then(Value::as_array) else {
        return String::new();
    };
    let parts: Vec<&str> = blocks
        .iter()
        .filter(|block| string_field(block, "type") == Some("text"))
        .filter_map(|block| string_field(block, "text"))
        .filter(|text| !text.is_empty())
        .collect();
    parts.join("\n")
}

/// Render a tool call's arguments for indexing.
pub(crate) fn argument_text(value: Option<&Value>) -> String {
    match value {
        Some(Value::String(text)) => text.clone(),
        None | Some(Value::Null) => String::new(),
        Some(value) => serde_json::to_string(value).unwrap_or_default(),
    }
}

/// Extract plain text from a structured JSON value (`string`, content-block `array`, or `object`).
pub(crate) fn extract_text_from_value(value: &Value) -> String {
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
                                .or_else(|| string_field(item, "content"))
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
        Value::Object(map) => {
            if let Some(text) = map.get("text").and_then(Value::as_str) {
                return text.to_owned();
            }
            if let Some(content) = map.get("content") {
                let inner = extract_text_from_value(content);
                if !inner.trim().is_empty() {
                    return inner;
                }
            }
            serde_json::to_string(value).unwrap_or_default()
        }
        Value::Null => String::new(),
        other => other.to_string(),
    }
}

/// Format a lightweight `tool_result` entry with an optional concise metadata prefix.
pub fn format_tool_result_text(
    tool_name: Option<&str>,
    status: Option<&str>,
    is_error: Option<bool>,
    output: &str,
) -> String {
    let body = output.trim();
    if body.is_empty() {
        return String::new();
    }
    let mut tags: Vec<String> = Vec::new();
    if let Some(name) = tool_name.map(str::trim).filter(|s| !s.is_empty()) {
        tags.push(name.to_owned());
    }
    let normalized_status = status.map(str::trim).filter(|s| !s.is_empty());
    let status_is_err = normalized_status.is_some_and(|s| {
        s.eq_ignore_ascii_case("ERROR")
            || s.eq_ignore_ascii_case("FAILED")
            || s.eq_ignore_ascii_case("CANCELED")
            || s.eq_ignore_ascii_case("CANCELLED")
    });
    if is_error == Some(true) {
        tags.push("error".to_owned());
    } else if status_is_err {
        if let Some(st) = normalized_status {
            tags.push(st.to_ascii_lowercase());
        }
    } else if let Some(st) = normalized_status
        && !st.eq_ignore_ascii_case("DONE")
        && !st.eq_ignore_ascii_case("OK")
    {
        tags.push(format!("status={st}"));
    }
    if tags.is_empty() {
        body.to_owned()
    } else {
        format!("[{}] {body}", tags.join(" "))
    }
}

/// Parse one JSONL line into a JSON object, tolerating a corrupt line.
pub(crate) fn parse_record(line: &str) -> Option<Value> {
    let value: Value = serde_json::from_str(line).ok()?;
    value.is_object().then_some(value)
}

/// Read a string field from a value that may not be an object.
pub(crate) fn string_field<'a>(value: &'a Value, key: &str) -> Option<&'a str> {
    value.get(key).and_then(Value::as_str)
}

/// Read a finite numeric field, truncated to an integer for storage.
pub(crate) fn number_field(value: &Value, key: &str) -> Option<i64> {
    let value = value.get(key)?;
    if let Some(integer) = value.as_i64() {
        return Some(integer);
    }
    let float = value.as_f64()?;
    float.is_finite().then_some(float as i64)
}

/// Remove injected XML-like tag blocks (`<open>...</close>`) non-greedily, then trim.
pub(crate) fn strip_tag_blocks(text: &str, blocks: &[(&str, &str)]) -> String {
    let mut clean = text.to_owned();
    for &(open, close) in blocks {
        while let Some(start) = clean.find(open) {
            let after_open = start + open.len();
            let Some(offset) = clean[after_open..].find(close) else {
                break;
            };
            let end = after_open + offset + close.len();
            clean.replace_range(start..end, "");
        }
    }
    clean.trim().to_owned()
}

/// Parse an ISO-8601 date-time (`YYYY-MM-DDTHH:MM:SS[.fff...](Z|±HH:MM)`) into epoch milliseconds.
pub(crate) fn parse_iso_millis(raw: &str) -> Option<i64> {
    let bytes = raw.as_bytes();
    let digit = |at: usize| -> Option<i64> {
        bytes
            .get(at)
            .filter(|byte| byte.is_ascii_digit())
            .map(|byte| i64::from(byte - b'0'))
    };
    let two = |at: usize| -> Option<i64> { Some(digit(at)? * 10 + digit(at + 1)?) };

    let year = digit(0)? * 1000 + digit(1)? * 100 + digit(2)? * 10 + digit(3)?;
    if bytes.get(4) != Some(&b'-') {
        return None;
    }
    let month = two(5)?;
    if bytes.get(7) != Some(&b'-') {
        return None;
    }
    let day = two(8)?;
    if !matches!(bytes.get(10), Some(b'T' | b't')) {
        return None;
    }
    let hour = two(11)?;
    if bytes.get(13) != Some(&b':') {
        return None;
    }
    let minute = two(14)?;
    if bytes.get(16) != Some(&b':') {
        return None;
    }
    let second = two(17)?;
    if !(1..=12).contains(&month) || !(1..=31).contains(&day) {
        return None;
    }
    if hour > 23 || minute > 59 || second > 59 {
        return None;
    }

    let mut at = 19usize;
    let mut millis = 0i64;
    if bytes.get(at) == Some(&b'.') {
        at += 1;
        let start = at;
        while bytes.get(at).is_some_and(|byte| byte.is_ascii_digit()) {
            at += 1;
        }
        if at == start {
            return None;
        }
        for (index, byte) in raw[start..at].bytes().take(3).enumerate() {
            millis += i64::from(byte - b'0') * 10i64.pow(2 - index as u32);
        }
    }

    let offset_seconds = match bytes.get(at) {
        Some(b'Z' | b'z') => {
            at += 1;
            0
        }
        Some(sign @ (b'+' | b'-')) => {
            let direction = if *sign == b'-' { -1 } else { 1 };
            at += 1;
            let hours = two(at)?;
            at += 2;
            if bytes.get(at) == Some(&b':') {
                at += 1;
            }
            let minutes = two(at)?;
            at += 2;
            direction * (hours * 3600 + minutes * 60)
        }
        None => 0,
        _ => return None,
    };
    if !raw[at..].trim().is_empty() {
        return None;
    }

    let days = days_from_civil(year, month, day);
    let seconds = days
        .checked_mul(86_400)?
        .checked_add(hour * 3600 + minute * 60 + second - offset_seconds)?;
    seconds.checked_mul(1000)?.checked_add(millis)
}

/// Days since 1970-01-01 for a proleptic Gregorian date.
fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let year = if month <= 2 { year - 1 } else { year };
    let era = if year >= 0 { year } else { year - 399 } / 400;
    let year_of_era = year - era * 400;
    let month_index = (month + 9) % 12;
    let day_of_year = (153 * month_index + 2) / 5 + day - 1;
    let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
    era * 146_097 + day_of_era - 719_468
}

/// Derive a fallback short title from the first non-empty line of user text.
pub(crate) fn fallback_title_from_text(text: &str) -> Option<String> {
    let first_line = text
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty() && !line.starts_with('<'))?;
    let (clipped, was_clipped) = clip_text(first_line, 80);
    if was_clipped {
        Some(format!("{clipped}…"))
    } else {
        Some(clipped)
    }
}

#[cfg(test)]
mod tests {
    use super::{
        clip_text, decompress_zstd_bounded_prefix, parse_iso_millis, parse_jsonl,
        parse_session_log, parse_session_log_with_limit, ParseLimits,
    };

    const LIMITS: ParseLimits = ParseLimits {
        max_entry_chars: 4_000,
        tool_call_chars: 2_000,
    };

    fn frame(raw: &[u8]) -> Vec<u8> {
        zstd::stream::encode_all(raw, 1).unwrap()
    }

    #[test]
    fn parses_single_and_concatenated_frames_across_jsonl_lines() {
        let raw = br#"{"type":"session","id":"example"}
{"type":"user/message","data":{"source":{"kind":"user"},"content":[{"type":"text","text":"hi"}]}}"#;
        let one = frame(raw);
        let many = [frame(&raw[..12]), frame(&raw[12..])].concat();
        for log in [&one, &many] {
            assert_eq!(decompress_zstd_bounded_prefix(log, raw.len()).unwrap(), raw);
            let parsed = parse_session_log(log, "fallback", &LIMITS).unwrap();
            assert_eq!(parsed.id, "example");
            assert_eq!(parsed.entries[0].text, "hi");
            assert!(parse_session_log_with_limit(log, "fallback", &LIMITS, raw.len() - 1).is_err());
        }
    }

    #[test]
    fn skips_only_complete_skippable_frames_at_frame_boundaries() {
        let embedded = frame(b"ignored");
        for magic in [0x184d_2a50u32, 0x184d_2a5f] {
            let skip = [
                magic.to_le_bytes().as_slice(),
                &(embedded.len() as u32).to_le_bytes(),
                &embedded,
            ]
            .concat();
            let log = [
                skip.clone(),
                frame(b"first"),
                skip.clone(),
                frame(b"last"),
                skip,
            ]
            .concat();
            assert_eq!(
                decompress_zstd_bounded_prefix(&log, 9).unwrap(),
                b"firstlast"
            );
            assert_eq!(
                decompress_zstd_bounded_prefix(&log[..log.len() - 1], 9).unwrap(),
                b"firstlast"
            );
        }
    }

    #[test]
    fn enforces_one_budget_even_after_complete_prefix() {
        let large = frame(&vec![0; 1024 * 1024]);
        for log in [
            large.clone(),
            [frame(b"good"), large].concat(),
            [frame(&[0; 512]), frame(&[1; 513])].concat(),
        ] {
            let err = decompress_zstd_bounded_prefix(&log, 1024).unwrap_err();
            assert!(err.contains("limit"), "{err}");
        }
        assert!(decompress_zstd_bounded_prefix(&frame(b"x"), 0).is_err());
        assert!(decompress_zstd_bounded_prefix(&frame(b""), 0)
            .unwrap()
            .is_empty());
    }

    #[test]
    fn default_parser_rejects_a_single_frame_one_byte_over_budget() {
        use std::io::Read;

        let raw_len = super::DEFAULT_MAX_DECOMPRESSED_BYTES as u64 + 1;
        let input = zstd::stream::encode_all(std::io::repeat(0).take(raw_len), 1).unwrap();
        let error = parse_session_log(&input, "fallback", &LIMITS).unwrap_err();
        assert!(error.contains("exceeds limit"), "{error}");
    }

    #[test]
    fn non_power_of_two_budget_includes_all_data_frames_but_no_skippable_payload() {
        let max = 100_003;
        let bytes = vec![b'a'; max];
        let skip = [0x50, 0x2a, 0x4d, 0x18, 1, 0, 0, 0, 42];
        let input = [frame(&bytes[..1]), skip.to_vec(), frame(&bytes[1..])].concat();
        let decoded = decompress_zstd_bounded_prefix(&input, max).unwrap();
        assert_eq!(decoded, bytes);
        assert!(decompress_zstd_bounded_prefix(&input, max - 1).is_err());
        let mut partial = input;
        partial.extend_from_slice(&skip[..6]);
        assert_eq!(
            decompress_zstd_bounded_prefix(&partial, max).unwrap(),
            bytes
        );
    }

    #[test]
    fn damaged_tail_rolls_back_even_after_streaming_partial_output() {
        use std::io::Write;
        let good = frame(b"prefix");
        let mut encoder = zstd::stream::Encoder::new(Vec::new(), 1).unwrap();
        encoder.include_checksum(true).unwrap();
        encoder.write_all(&vec![b'x'; 256 * 1024]).unwrap();
        let mut bad = encoder.finish().unwrap();
        *bad.last_mut().unwrap() ^= 1;
        assert!(decompress_zstd_bounded_prefix(&bad, usize::MAX).is_err());
        for tail in [&bad[..1], &bad[..bad.len() - 1], &bad, b"corrupt"] {
            let log = [good.as_slice(), tail, &frame(b"never resume")].concat();
            assert_eq!(
                decompress_zstd_bounded_prefix(&log, usize::MAX).unwrap(),
                b"prefix"
            );
        }
        let log = [good, bad[..bad.len() - 1].to_vec()].concat();
        assert_eq!(
            decompress_zstd_bounded_prefix(&log, usize::MAX).unwrap(),
            b"prefix"
        );
    }

    #[test]
    fn rejects_missing_or_invalid_first_frame_without_magic_resync() {
        for input in [
            Vec::new(),
            b"not compressed".to_vec(),
            frame(b"log")[..5].to_vec(),
            [b"junk".to_vec(), frame(b"valid")].concat(),
        ] {
            assert!(parse_session_log(&input, "fallback", &LIMITS).is_err());
        }
    }

    #[test]
    fn reads_header_fields_and_final_title() {
        let log = [
            r#"{"type":"session","version":4,"id":"abc","createdAt":100,"cwd":"/tmp/proj","origin":"subagent","agentPreset":"standard"}"#,
            r#"{"type":"session/title","seq":2,"time":120,"data":{"title":"first"}}"#,
            r#"{"type":"turn/start","seq":3,"time":130,"data":{"turn":1}}"#,
            r#"{"type":"session/title","seq":4,"time":140,"data":{"title":"final"}}"#,
        ]
        .join("\n");
        let session = parse_jsonl(&log, "fallback", &LIMITS);
        assert_eq!(session.id, "abc");
        assert_eq!(session.cwd, "/tmp/proj");
        assert_eq!(session.created_at, 100);
        assert_eq!(session.last_at, 140);
        assert_eq!(session.title.as_deref(), Some("final"));
        assert_eq!(session.origin.as_deref(), Some("subagent"));
        assert_eq!(session.agent_preset.as_deref(), Some("standard"));
        assert_eq!(session.turns, 1);
        let titles: Vec<_> = session.entries.iter().filter(|entry| entry.kind == "title").collect();
        assert_eq!(titles.len(), 1);
        assert_eq!(titles[0].seq, 4);
        assert_eq!(titles[0].text, "final");
    }

    #[test]
    fn indexes_only_human_user_messages() {
        let log = [
            r#"{"type":"session","id":"abc","createdAt":1}"#,
            r#"{"type":"user/message","seq":1,"time":10,"data":{"source":{"kind":"runtime-context"},"content":[{"type":"text","text":"injected"}]}}"#,
            r#"{"type":"user/message","seq":2,"time":11,"data":{"source":{"kind":"user"},"content":[{"type":"text","text":"hello"},{"type":"text","text":"world"}]}}"#,
        ]
        .join("\n");
        let session = parse_jsonl(&log, "fallback", &LIMITS);
        assert_eq!(session.entries.len(), 1);
        assert_eq!(session.entries[0].kind, "user");
        assert_eq!(session.entries[0].text, "hello\nworld");
    }

    #[test]
    fn indexes_assistant_text_blocks_but_not_reasoning() {
        let log = [
            r#"{"type":"session","id":"abc","createdAt":1}"#,
            r#"{"type":"assistant/message","seq":5,"time":50,"data":{"turn":2,"message":{"content":[{"type":"reasoning","text":"secret"},{"type":"text","text":"visible"},{"type":"tool-call","name":"x"}]}}}"#,
        ]
        .join("\n");
        let session = parse_jsonl(&log, "fallback", &LIMITS);
        assert_eq!(session.entries.len(), 1);
        assert_eq!(session.entries[0].kind, "assistant");
        assert_eq!(session.entries[0].text, "visible");
        assert_eq!(session.entries[0].turn, Some(2));
    }

    #[test]
    fn clips_entry_and_tool_text_at_the_configured_cap() {
        let long = "x".repeat(50);
        let log = [
            r#"{"type":"session","id":"abc","createdAt":1}"#.to_owned(),
            format!(
                r#"{{"type":"user/message","seq":1,"time":10,"data":{{"source":{{"kind":"user"}},"content":[{{"type":"text","text":"{long}"}}]}}}}"#
            ),
            format!(
                r#"{{"type":"tool/call","seq":2,"time":11,"data":{{"name":"tool","arguments":"{long}"}}}}"#
            ),
        ]
        .join("\n");
        let limits = ParseLimits {
            max_entry_chars: 20,
            tool_call_chars: 10,
        };
        let session = parse_jsonl(&log, "fallback", &limits);
        assert_eq!(session.entries[0].text.len(), 20);
        assert!(session.entries[0].clipped);
        assert_eq!(session.entries[1].text, "tool xxxxx");
        assert!(session.entries[1].clipped);
    }

    #[test]
    fn skips_corrupt_lines() {
        let log = [
            r#"{"type":"session","id":"abc","createdAt":1}"#,
            "{not json",
            r#"{"type":"turn/start","seq":1,"time":10,"data":{}}"#,
        ]
        .join("\n");
        let session = parse_jsonl(&log, "fallback", &LIMITS);
        assert_eq!(session.turns, 1);
    }

    #[test]
    fn falls_back_to_the_session_directory_name() {
        let log = r#"{"type":"turn/start","seq":1,"time":10,"data":{}}"#;
        let session = parse_jsonl(log, "dir-name", &LIMITS);
        assert_eq!(session.id, "dir-name");
        assert_eq!(session.created_at, 10);
        assert_eq!(session.last_at, 10);
    }

    #[test]
    fn clipping_counts_utf16_units() {
        assert_eq!(clip_text("广告点击", 2), ("广告".to_owned(), true));
        assert_eq!(clip_text("a😀b", 3), ("a😀".to_owned(), true));
        assert_eq!(clip_text("abc", 3), ("abc".to_owned(), false));
    }

    #[test]
    fn parses_iso_timestamps() {
        assert_eq!(parse_iso_millis("1970-01-01T00:00:00.000Z"), Some(0));
        assert_eq!(parse_iso_millis("2026-03-27T01:58:23.430Z"), Some(1_774_576_703_430));
        assert_eq!(parse_iso_millis("1970-01-01T08:00:00+08:00"), Some(0));
    }

    #[test]
    fn indexes_dsh_tool_result_with_cap() {
        let long_out = "y".repeat(40);
        let log = [
            r#"{"type":"session","id":"abc","createdAt":1}"#.to_owned(),
            r#"{"type":"tool/result","seq":3,"time":20,"data":{"turn":2,"message":{"toolCallId":"c1","toolName":"read_file","isError":true,"content":[{"type":"text","text":"permission denied"}]}}}"#.to_owned(),
            format!(
                r#"{{"type":"tool/result","seq":4,"time":21,"data":{{"turn":2,"message":{{"toolCallId":"c2","content":[{{"type":"text","text":"{long_out}"}}]}}}}}}"#
            ),
        ]
        .join("\n");
        let limits = ParseLimits {
            max_entry_chars: 100,
            tool_call_chars: 25,
        };
        let session = parse_jsonl(&log, "fallback", &limits);
        assert_eq!(session.entries.len(), 2);
        assert_eq!(session.entries[0].kind, "tool_result");
        assert_eq!(session.entries[0].turn, Some(2));
        assert_eq!(session.entries[0].text, "[read_file error] permiss");
        assert!(session.entries[0].clipped);
        assert_eq!(session.entries[1].kind, "tool_result");
        assert_eq!(session.entries[1].text, "y".repeat(25));
        assert!(session.entries[1].clipped);
    }
}
