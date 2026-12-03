//! Parse OpenAI Codex rollout logs into normalized sessions.

use std::collections::HashMap;
use std::path::Path;

use serde_json::Value;

use crate::decode::decompress_session_log;
use crate::parse::{
    number_field, parse_iso_millis, parse_record, push_entry, push_title_entry, string_field,
    strip_tag_blocks, ParseLimits, ParsedEntry, ParsedSession,
};

const INJECTED_BLOCKS: [(&str, &str); 4] = [
    ("<environment_context>", "</environment_context>"),
    ("<user_instructions>", "</user_instructions>"),
    ("<permissions instructions>", "</permissions instructions>"),
    ("<turn_aborted>", "</turn_aborted>"),
];

/// Parse one Codex rollout log from raw bytes (compressed `.zst` or plain `.jsonl`).
pub fn parse_codex_log(
    buffer: &[u8],
    fallback_id: &str,
    limits: &ParseLimits,
    titles: &HashMap<String, String>,
    is_plain_jsonl: bool,
) -> Result<ParsedSession, String> {
    if is_plain_jsonl {
        Ok(parse_codex_lines(
            &String::from_utf8_lossy(buffer),
            fallback_id,
            limits,
            titles,
        ))
    } else {
        let raw = decompress_session_log(buffer)?;
        Ok(parse_codex_lines(
            &String::from_utf8_lossy(&raw),
            fallback_id,
            limits,
            titles,
        ))
    }
}

/// Parse decompressed JSONL lines of one Codex rollout log.
pub fn parse_codex_lines(
    text: &str,
    fallback_id: &str,
    limits: &ParseLimits,
    titles: &HashMap<String, String>,
) -> ParsedSession {
    let mut meta: Option<Value> = None;
    let mut turn_seq = 0i64;
    let mut last_turn_id: Option<String> = None;
    let mut last_at = 0i64;
    let mut first_at: Option<i64> = None;
    let mut entries: Vec<ParsedEntry> = Vec::new();

    for line in text.split('\n') {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let Some(record) = parse_record(line) else {
            continue;
        };

        let time = time_field(&record);
        if let Some(time) = time {
            if first_at.is_none_or(|first| time < first) {
                first_at = Some(time);
            }
            if time > last_at {
                last_at = time;
            }
        }
        let seq = number_field(&record, "ordinal").unwrap_or(0);
        let payload = record.get("payload").filter(|value| value.is_object());

        match string_field(&record, "type").unwrap_or("") {
            "session_meta" => meta = payload.cloned(),
            "turn_context" => {
                if let Some(payload) = payload {
                    if let Some(turn_id) = string_field(payload, "turn_id") {
                        if last_turn_id.as_deref() != Some(turn_id) {
                            turn_seq += 1;
                            last_turn_id = Some(turn_id.to_owned());
                        }
                    }
                }
            }
            "response_item" => collect_response_item(
                &mut entries,
                payload,
                seq,
                time.unwrap_or(last_at),
                turn_seq,
                limits,
            ),
            _ => {}
        }
    }

    let created_at = match &meta {
        None => first_at.unwrap_or(0),
        Some(meta) => time_field(meta).or(first_at).unwrap_or(0),
    };
    let id = meta
        .as_ref()
        .and_then(|meta| string_field(meta, "session_id"))
        .unwrap_or(fallback_id)
        .to_owned();
    let title = titles
        .get(&id)
        .map(|title| title.trim())
        .filter(|title| !title.is_empty())
        .map(str::to_owned);
    let final_last_at = last_at.max(created_at);
    push_title_entry(&mut entries, &title, 0, final_last_at, limits.max_entry_chars);

    ParsedSession {
        id,
        cwd: meta
            .as_ref()
            .and_then(|meta| string_field(meta, "cwd"))
            .unwrap_or_default()
            .to_owned(),
        created_at,
        last_at: final_last_at,
        title,
        parent_session: None,
        origin: meta
            .as_ref()
            .and_then(|meta| string_field(meta, "originator"))
            .map(str::to_owned),
        agent_preset: None,
        turns: turn_seq,
        entries,
    }
}

fn collect_response_item(
    entries: &mut Vec<ParsedEntry>,
    payload: Option<&Value>,
    seq: i64,
    time: i64,
    turn: i64,
    limits: &ParseLimits,
) {
    let Some(payload) = payload else {
        return;
    };
    match string_field(payload, "type").unwrap_or("") {
        "message" => {
            let role = string_field(payload, "role").unwrap_or("");
            if role == "developer" {
                return;
            }
            let text = message_text(payload.get("content"));
            if role == "user" {
                let clean = strip_tag_blocks(&text, &INJECTED_BLOCKS);
                if !clean.is_empty() {
                    push_entry(
                        entries,
                        "user",
                        clean,
                        seq,
                        time,
                        Some(turn),
                        limits.max_entry_chars,
                    );
                }
            } else if role == "assistant" && !text.trim().is_empty() {
                push_entry(
                    entries,
                    "assistant",
                    text,
                    seq,
                    time,
                    Some(turn),
                    limits.max_entry_chars,
                );
            }
        }
        "function_call" => {
            let name = string_field(payload, "name").unwrap_or("");
            let text = call_text(name, string_field(payload, "arguments"));
            if !text.is_empty() {
                push_entry(entries, "tool", text, seq, time, Some(turn), limits.tool_call_chars);
            }
        }
        "custom_tool_call" => {
            let name = string_field(payload, "name").unwrap_or("");
            let text = call_text(name, string_field(payload, "input"));
            if !text.is_empty() {
                push_entry(entries, "tool", text, seq, time, Some(turn), limits.tool_call_chars);
            }
        }
        "web_search_call" => {
            let action = payload.get("action").filter(|value| value.is_object());
            let query = action
                .and_then(|a| string_field(a, "query"))
                .map(str::to_owned)
                .unwrap_or_else(|| string_list(action.and_then(|a| a.get("queries"))).join(" "));
            if !query.trim().is_empty() {
                push_entry(
                    entries,
                    "tool",
                    format!("web_search {query}"),
                    seq,
                    time,
                    Some(turn),
                    limits.tool_call_chars,
                );
            }
        }
        _ => {}
    }
}

fn message_text(content: Option<&Value>) -> String {
    let Some(blocks) = content.and_then(Value::as_array) else {
        return String::new();
    };
    let parts: Vec<&str> = blocks
        .iter()
        .filter_map(|block| {
            let kind = string_field(block, "type")?;
            if kind != "input_text" && kind != "output_text" {
                return None;
            }
            let text = string_field(block, "text")?;
            (!text.is_empty()).then_some(text)
        })
        .collect();
    parts.join("\n")
}

fn call_text(name: &str, argument: Option<&str>) -> String {
    match argument {
        Some(argument) if !argument.is_empty() => format!("{name} {argument}"),
        _ => name.to_owned(),
    }
}

/// Fallback id from Codex rollout filename (`rollout-<iso>-<uuid>.jsonl.zst`).
pub fn codex_fallback_id(file_path: &Path) -> String {
    let name = file_path
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default();
    let stem = name
        .strip_suffix(".jsonl.zst")
        .or_else(|| name.strip_suffix(".jsonl"))
        .unwrap_or(&name);
    trailing_uuid(stem).unwrap_or(stem).to_owned()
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
        if !tail[at..end].bytes().all(|byte| byte.is_ascii_hexdigit()) {
            return None;
        }
        at = end;
    }
    Some(tail)
}

fn string_list(value: Option<&Value>) -> Vec<&str> {
    match value.and_then(Value::as_array) {
        Some(items) => items.iter().filter_map(Value::as_str).collect(),
        None => Vec::new(),
    }
}

fn time_field(record: &Value) -> Option<i64> {
    parse_iso_millis(string_field(record, "timestamp")?)
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;
    use std::path::Path;

    use super::{codex_fallback_id, parse_codex_lines};
    use crate::parse::ParseLimits;

    const LIMITS: ParseLimits = ParseLimits {
        max_entry_chars: 4_000,
        tool_call_chars: 2_000,
    };

    fn titles(pairs: &[(&str, &str)]) -> HashMap<String, String> {
        pairs
            .iter()
            .map(|(id, title)| ((*id).to_owned(), (*title).to_owned()))
            .collect()
    }

    fn envelope(time: &str, ordinal: i64, kind: &str, payload: &str) -> String {
        format!(r#"{{"timestamp":"{time}","ordinal":{ordinal},"type":"{kind}","payload":{payload}}}"#)
    }

    #[test]
    fn reads_meta_turns_and_visible_conversation() {
        let log = [
            envelope(
                "2026-03-27T09:26:55.703Z",
                0,
                "session_meta",
                r#"{"session_id":"abc","cwd":"/tmp/proj","timestamp":"2026-03-27T09:26:43.746Z","originator":"Codex Desktop"}"#,
            ),
            envelope("2026-03-27T09:26:55.710Z", 1, "turn_context", r#"{"turn_id":"t1"}"#),
            envelope(
                "2026-03-27T09:26:57.000Z",
                2,
                "response_item",
                r#"{"type":"message","role":"user","content":[{"type":"input_text","text":"改一下广告 SDK"}]}"#,
            ),
            envelope(
                "2026-03-27T09:27:00.000Z",
                3,
                "response_item",
                r#"{"type":"message","role":"assistant","content":[{"type":"output_text","text":"好"}]}"#,
            ),
        ]
        .join("\n");

        let session = parse_codex_lines(&log, "fallback", &LIMITS, &titles(&[("abc", " 广告调试 ")]));
        assert_eq!(session.id, "abc");
        assert_eq!(session.cwd, "/tmp/proj");
        assert_eq!(session.title.as_deref(), Some("广告调试"));
        assert_eq!(session.turns, 1);
        assert_eq!(session.entries.len(), 3);
    }

    #[test]
    fn derives_fallback_id_from_filename() {
        let id = codex_fallback_id(Path::new(
            "/w/rollout-2026-03-27T09-58-12-019d2d03-6b7c-7f50-94f2-0df2a1c99a49.jsonl.zst",
        ));
        assert_eq!(id, "019d2d03-6b7c-7f50-94f2-0df2a1c99a49");
    }
}
