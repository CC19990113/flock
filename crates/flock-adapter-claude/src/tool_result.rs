//! Shared projection for Claude tool results in logs and live stream deltas.
use crate::message::{is_noise_event, nonempty_field};
use serde_json::Value;

// Bound retained tool text before copying it into the work record and index.
const MAX_RESULT_BYTES: usize = 32 * 1024;
const BINARY: &str = "[binary omitted]";

pub(crate) struct ToolResult<'a> {
    pub call_id: Option<&'a str>,
    pub name: Option<&'a str>,
    pub output: String,
    pub is_error: Option<bool>,
}

/// Prefer explicit blocks. Some logs only carry the result in toolUseResult,
/// with a text copy in the user message that must not open another turn.
pub(crate) fn results(record: &Value) -> impl Iterator<Item = ToolResult<'_>> {
    let content = record.get("message").and_then(|m| m.get("content"));
    let blocks = content
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter(|block| nonempty_field(block, "type") == Some("tool_result"));
    let extra = record.get("toolUseResult").filter(|value| !value.is_null());
    let single = if nonempty_field(record, "type") == Some("tool_result") {
        Some((
            record,
            record.get("content").or_else(|| record.get("output")),
        ))
    } else if blocks.clone().next().is_none() {
        extra.map(|v| (v, v.get("content").or(content).or(extra)))
    } else {
        None
    };
    blocks
        .map(|b| (b, b.get("content").or_else(|| b.get("output"))))
        .chain(single)
        .filter(|(block, _)| !is_noise_event(block))
        .map(move |(block, body)| ToolResult {
            call_id: result_call_id(block, record),
            name: nonempty_field(block, "name"),
            output: tool_result_text(body),
            is_error: result_error(block, record),
        })
}

fn result_call_id<'a>(block: &'a Value, record: &'a Value) -> Option<&'a str> {
    [block, record].into_iter().find_map(|source| {
        [
            "tool_use_id",
            "toolUseId",
            "toolUseID",
            "call_id",
            "sourceToolUseID",
        ]
        .into_iter()
        .find_map(|key| nonempty_field(source, key))
    })
}

fn result_error(block: &Value, record: &Value) -> Option<bool> {
    [Some(block), record.get("toolUseResult"), Some(record)]
        .into_iter()
        .flatten()
        .find_map(|source| {
            ["is_error", "isError", "error"]
                .into_iter()
                .find_map(|key| source.get(key).and_then(Value::as_bool))
                .or_else(|| {
                    nonempty_field(source, "status")
                        .filter(|s| {
                            s.eq_ignore_ascii_case("error") || s.eq_ignore_ascii_case("failed")
                        })
                        .map(|_| true)
                })
        })
}

pub(crate) fn tool_result_text(content: Option<&Value>) -> String {
    let mut out = String::new();
    if let Some(value) = content {
        collect(value, &mut out);
    }
    out
}

fn collect(value: &Value, out: &mut String) {
    if out.len() >= MAX_RESULT_BYTES {
        return;
    }
    match value {
        Value::Null => {}
        Value::String(text) => append_text(out, text),
        Value::Array(items) => {
            for item in items {
                collect(item, out);
                if out.len() >= MAX_RESULT_BYTES {
                    break;
                }
            }
        }
        Value::Object(fields) => {
            if is_noise_event(value) {
                return;
            }
            let kind = nonempty_field(value, "type").unwrap_or_default();
            let media = nonempty_field(value, "media_type")
                .or_else(|| nonempty_field(value, "mimeType"))
                .unwrap_or_default();
            if matches!(kind, "image" | "image_url" | "input_image") || media.starts_with("image/")
            {
                append_text(out, "[image omitted]");
                return;
            }
            if matches!(kind, "base64" | "binary" | "audio" | "video" | "blob")
                || nonempty_field(value, "encoding")
                    .is_some_and(|s| s.eq_ignore_ascii_case("base64"))
                || (!media.is_empty() && !media.starts_with("text/") && fields.contains_key("data"))
            {
                append_text(out, BINARY);
                return;
            }
            for (key, item) in fields {
                match key.as_str() {
                    "type" | "mimeType" | "media_type" | "encoding" | "is_error" | "isError"
                    | "tool_use_id" | "id" | "name" => {}
                    "data" if item.is_object() || media.starts_with("text/") => collect(item, out),
                    "data" | "base64" | "blob" | "bytes" | "image" | "image_url"
                    | "image_base64" => append_text(out, BINARY),
                    _ => collect(item, out),
                }
                if out.len() >= MAX_RESULT_BYTES {
                    break;
                }
            }
        }
        Value::Bool(_) | Value::Number(_) => append_text(out, &value.to_string()),
    }
}

fn push(out: &mut String, text: &str) {
    let room = MAX_RESULT_BYTES - out.len();
    out.push_str(&text[..text.floor_char_boundary(room.min(text.len()))]);
}

fn append_text(out: &mut String, text: &str) {
    if text.trim().is_empty() {
        return;
    }
    if !out.is_empty() {
        push(out, "\n");
    }
    // A tool can embed a data URL inside prose or return bare encoded bytes.
    // Keep the surrounding words without ever allocating a copy of the payload.
    for word in text.split_inclusive(char::is_whitespace) {
        if out.len() >= MAX_RESULT_BYTES {
            break;
        }
        let token = word.trim_end();
        if let Some(start) = token
            .as_bytes()
            .windows(5)
            .enumerate()
            .find(|&(i, p)| {
                p.eq_ignore_ascii_case(b"data:")
                    && (i == 0 || !token.as_bytes()[i - 1].is_ascii_alphanumeric())
            })
            .map(|(i, _)| i)
            && token[start..].contains(',')
        {
            push(out, &token[..start]);
            push(out, BINARY);
        } else if token.len() >= 1024
            && token
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'+' | b'/' | b'=' | b'-' | b'_'))
        {
            push(out, BINARY);
        } else {
            push(out, token);
        }
        push(out, &word[token.len()..]);
    }
}
