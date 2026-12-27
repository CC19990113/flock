//! Render Codex results without turning encoded media into owned JSON strings.

use super::{MAX_WORK_STEP_CHARS, nonempty};
use serde::de::{IgnoredAny, SeqAccess, Visitor};
use serde::{Deserialize, Deserializer};
use serde_json::{Value, value::RawValue};
use std::{borrow::Cow, collections::HashMap, fmt};

pub(super) struct Output {
    pub call_id: Option<String>,
    pub turn_id: Option<String>,
    pub name: Option<String>,
    pub text: String,
    pub is_error: Option<bool>,
}

#[derive(Deserialize)]
struct Kind {
    #[serde(rename = "type")]
    kind: String,
}

type Fields<'a> = HashMap<String, &'a RawValue>;

#[derive(Deserialize)]
struct Text<'a>(#[serde(borrow)] Cow<'a, str>);

fn string<'a>(fields: &Fields<'a>, key: &str) -> Option<Cow<'a, str>> {
    let text: Text = serde_json::from_str(fields.get(key)?.get()).ok()?;
    Some(text.0)
}

pub(super) fn parse(raw: &str) -> Option<Output> {
    let Kind { kind } = serde_json::from_str(raw).ok()?;
    if !matches!(
        kind.as_str(),
        "function_call_output"
            | "custom_tool_call_output"
            | "local_shell_call_output"
            | "tool_result"
    ) {
        return None;
    }
    let fields: Fields = serde_json::from_str(raw).ok()?;
    let id = |key| {
        string(&fields, key)
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty())
    };
    let mut body = Body::default();
    body.object(&fields, 0);
    Some(Output {
        call_id: id("call_id").or_else(|| id("tool_call_id")),
        turn_id: id("turn_id"),
        name: id("name").or_else(|| id("tool_name")),
        text: body.text,
        is_error: body.error,
    })
}

pub(super) fn failed(fields: &Value) -> bool {
    fields["is_error"] == true
        || nonempty(fields, "status").is_some_and(|s| {
            ["failed", "error", "canceled", "cancelled"]
                .iter()
                .any(|v| s.eq_ignore_ascii_case(v))
        })
        || ["exit_code", "exitCode"].iter().any(|k| {
            let code = &fields[*k];
            code.as_i64()
                .or_else(|| code.as_str()?.trim().parse().ok())
                .is_some_and(|n| n != 0)
        })
        || nonempty(fields, "stderr").is_some()
}

// Only inspect the conventional process status header, never search arbitrary
// stdout for numbers that might resemble exit codes.
fn error_header(text: &str) -> bool {
    text.lines().take(6).any(|line| {
        let line = line.trim();
        if let Some(stderr) = line.strip_prefix("stderr:") {
            return !stderr.trim().is_empty();
        }
        ["Exit code", "exit code", "Process exited with code"]
            .iter()
            .any(|prefix| {
                line.strip_prefix(prefix)
                    .map(|s| s.trim_start_matches([' ', ':', '=']))
                    .and_then(|s| s.split([' ', ':']).next()?.parse::<i64>().ok())
                    .is_some_and(|code| code != 0)
            })
    })
}

#[derive(Default)]
struct Body {
    text: String,
    units: usize,
    error: Option<bool>,
}

impl Body {
    fn full(&self) -> bool {
        self.units >= MAX_WORK_STEP_CHARS
    }

    fn append(&mut self, text: &str) {
        if self.full() || text.is_empty() {
            return;
        }
        let separator = (!self.text.is_empty()).then_some('\n');
        for c in separator.into_iter().chain(text.chars()) {
            self.units += c.len_utf16();
            if self.units > MAX_WORK_STEP_CHARS {
                break;
            }
            self.text.push(c);
        }
    }

    fn block(&mut self, raw: &RawValue, depth: usize) {
        if self.full() || depth > 16 {
            return;
        }
        let json = raw.get();
        match json.as_bytes().first() {
            Some(b'[') => {
                // Stream array items rather than collecting the whole array first.
                let _ =
                    serde_json::Deserializer::from_str(json).deserialize_seq(Blocks(self, depth));
            }
            Some(b'{') => {
                if let Ok(fields) = serde_json::from_str::<Fields>(json) {
                    self.object(&fields, depth);
                }
            }
            Some(b'"') => {
                if let Ok(Text(text)) = serde_json::from_str(json) {
                    // Some CLI versions return a JSON-encoded result envelope.
                    // Only unwrap recognized block shapes, preserving ordinary
                    // JSON printed by shell commands as text.
                    let trimmed = text.trim();
                    if depth < 16
                        && trimmed.starts_with(['{', '['])
                        && let Ok(nested) = serde_json::from_str::<&RawValue>(trimmed)
                        && (trimmed.starts_with('[')
                            || serde_json::from_str::<Fields>(trimmed).is_ok_and(|obj| {
                                [
                                    "type",
                                    "content",
                                    "output",
                                    "text",
                                    "stderr",
                                    "exit_code",
                                    "metadata",
                                    "data",
                                ]
                                .iter()
                                .any(|key| obj.contains_key(*key))
                            }))
                    {
                        self.block(nested, depth + 1);
                    } else if trimmed.starts_with("data:") && trimmed.contains(";base64,") {
                        self.media("binary", None, trimmed);
                    } else {
                        if error_header(&text) {
                            self.error = Some(true);
                        }
                        self.append(&text);
                    }
                }
            }
            _ if json != "null" => self.append(json),
            _ => {}
        }
    }

    fn object(&mut self, fields: &Fields<'_>, depth: usize) {
        let mut flags = Value::Object(Default::default());
        for key in ["is_error", "status", "exit_code", "exitCode"] {
            if let Some(raw) = fields.get(key).filter(|r| r.get().len() < 64)
                && let Ok(value) = serde_json::from_str(raw.get())
            {
                flags[key] = value;
            }
        }
        if failed(&flags) {
            self.error = Some(true);
        } else if self.error.is_none() {
            self.error = flags["is_error"].as_bool();
        }
        let kind = string(fields, "type").unwrap_or_default();
        let media = match kind.as_ref() {
            "image" | "image_url" | "input_image" | "output_image" => Some("image"),
            "document" | "file" | "input_file" => Some("document"),
            "binary" | "audio" | "video" | "blob" | "base64" | "input_audio" => Some("binary"),
            _ if ["data", "base64", "bytes", "image_url", "blob", "file_data"]
                .iter()
                .any(|k| fields.contains_key(*k)) =>
            {
                Some("binary")
            }
            _ => None,
        };
        if let Some(label) = media {
            let source = fields
                .get("source")
                .or_else(|| fields.get("image_url"))
                .and_then(|s| serde_json::from_str::<Fields>(s.get()).ok());
            let mut sources = source.iter().chain([fields]);
            let mime = sources.clone().find_map(|map| {
                ["mime_type", "mimeType", "media_type", "mime"]
                    .iter()
                    .find_map(|key| string(map, key))
            });
            // Length and padding suffice. Do not decode or clone the data.
            let data = sources
                .find_map(|map| {
                    [
                        "data",
                        "base64",
                        "bytes",
                        "blob",
                        "image_url",
                        "url",
                        "file_data",
                        "content",
                    ]
                    .iter()
                    .find_map(|key| {
                        map.get(*key)
                            .map(|v| v.get())
                            .filter(|s| s.starts_with('"'))
                    })
                })
                .unwrap_or_default()
                .trim_matches('"');
            self.media(label, mime.as_deref(), data);
            return;
        }

        for key in [
            "metadata", "text", "output", "content", "result", "stdout", "stderr", "message",
        ] {
            if let Some(raw) = fields.get(key) {
                if key == "stderr"
                    && raw.get() != "null"
                    && string(fields, key).is_none_or(|s| !s.trim().is_empty())
                {
                    self.error = Some(true);
                }
                self.block(raw, depth + 1);
            }
        }
    }

    fn media(&mut self, kind: &str, mime: Option<&str>, data: &str) {
        let (mime, payload) = match data
            .strip_prefix("data:")
            .and_then(|s| s.split_once(";base64,"))
        {
            Some((ty, bytes)) => (Some(ty), bytes),
            None => (mime, data),
        };
        let mime = mime
            .filter(|s| {
                s.len() <= 80
                    && s.contains('/')
                    && s.bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b"/+.-_".contains(&b))
            })
            .unwrap_or("application/octet-stream");
        let bytes = payload.trim_end_matches('=').len().saturating_mul(3) / 4;
        self.append(&format!("[{kind} {mime} ~{bytes} bytes]"));
    }
}

struct Blocks<'a>(&'a mut Body, usize);

impl<'de> Visitor<'de> for Blocks<'_> {
    type Value = ();

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("an array of Codex content blocks")
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<(), A::Error> {
        while let Some(raw) = seq.next_element::<&RawValue>()? {
            self.0.block(raw, self.1 + 1);
            if self.0.full() {
                while seq.next_element::<IgnoredAny>()?.is_some() {}
                break;
            }
        }
        Ok(())
    }
}
