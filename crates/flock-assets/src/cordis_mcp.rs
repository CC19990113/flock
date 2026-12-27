//! Byte-exact parser, remover, and restorer for `@deepseek-ai/dsh-mcp-client` entries
//! inside DSH `cordis.patch.yml`.
//!
//! Zero-Interference guarantees:
//! - Never parses or modifies anything inside `# >>> flock-managed >>> ... # <<< flock-managed <<<`.
//! - Never re-serializes the YAML file; all untouched lines (models, providers, presets, comments,
//!   formatting) remain 100% byte-identical.

use crate::types::{McpTransport, StashedMcpPayload};
use flock_core::{FlockError, Result};
use flock_installer::guard::{FLOCK_BLOCK_END, FLOCK_BLOCK_START};
use serde_json::{Map as JsonMap, Value as JsonValue};
use std::collections::BTreeMap;

/// Parsed `@deepseek-ai/dsh-mcp-client` item from `cordis.patch.yml`.
#[derive(Debug, Clone)]
pub struct CordisMcpEntry {
    pub server_id: String,
    pub transport: McpTransport,
    pub raw_config_json: JsonValue,
    /// Exact byte range to slice out when removing this entry.
    pub remove_range: (usize, usize),
    /// Standalone `- insert:` YAML snippet saved into `assets-stash.json` for rollback.
    pub stash_raw_block: String,
}

#[derive(Debug, Clone)]
struct LineSpan<'a> {
    start: usize,
    end: usize, // includes trailing `\n` / `\r\n` if present
    indent: usize, // leading ASCII spaces
    trimmed: &'a str,
}

fn split_lines_with_offsets(src: &str) -> Vec<LineSpan<'_>> {
    let mut lines = Vec::new();
    let bytes = src.as_bytes();
    let mut start = 0usize;
    while start < bytes.len() {
        let mut nl = start;
        while nl < bytes.len() && bytes[nl] != b'\n' {
            nl += 1;
        }
        let end = if nl < bytes.len() { nl + 1 } else { nl };
        let raw_line = &src[start..nl];
        let text = raw_line.strip_suffix('\r').unwrap_or(raw_line);
        let indent = text.bytes().take_while(|&b| b == b' ').count();
        let trimmed = &text[indent..];
        lines.push(LineSpan {
            start,
            end,
            indent,
            trimmed,
        });
        start = end;
    }
    lines
}

fn find_flock_fence_range(lines: &[LineSpan<'_>]) -> Option<(usize, usize)> {
    let start_idx = lines
        .iter()
        .position(|l| l.trimmed.trim_end() == FLOCK_BLOCK_START)?;
    let end_rel = lines[start_idx + 1..]
        .iter()
        .position(|l| l.trimmed.trim_end() == FLOCK_BLOCK_END)?;
    let end_idx = start_idx + 1 + end_rel;
    Some((lines[start_idx].start, lines[end_idx].end))
}

fn in_range(pos: usize, range: Option<(usize, usize)>) -> bool {
    range.is_some_and(|(s, e)| pos >= s && pos < e)
}

/// Strips an unquoted YAML `# ...` comment (per YAML rules, `#` must start at col 0 or follow whitespace).
fn strip_yaml_comment(raw: &str) -> &str {
    let mut quote: Option<u8> = None;
    let bytes = raw.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        let b = bytes[i];
        match quote {
            Some(q) => {
                if q == b'"' && b == b'\\' {
                    i += 2;
                    continue;
                }
                if b == q {
                    if q == b'\'' && i + 1 < bytes.len() && bytes[i + 1] == b'\'' {
                        i += 2;
                        continue;
                    }
                    quote = None;
                }
            }
            None => {
                if b == b'\'' || b == b'"' {
                    quote = Some(b);
                } else if b == b'#' && (i == 0 || bytes[i - 1].is_ascii_whitespace()) {
                    return raw[..i].trim_end();
                }
            }
        }
        i += 1;
    }
    raw.trim()
}

fn unquote_yaml_scalar(raw: &str) -> String {
    let s = strip_yaml_comment(raw).trim();
    if s.len() >= 2 && s.starts_with('\'') && s.ends_with('\'') {
        return s[1..s.len() - 1].replace("''", "'");
    }
    if s.len() >= 2 && s.starts_with('"') && s.ends_with('"') {
        let inner = &s[1..s.len() - 1];
        return inner
            .replace("\\\"", "\"")
            .replace("\\\\", "\\")
            .replace("\\n", "\n")
            .replace("\\t", "\t");
    }
    s.to_string()
}

fn parse_inline_yaml_array(raw: &str) -> Vec<String> {
    let s = strip_yaml_comment(raw).trim();
    let Some(inner) = s.strip_prefix('[').and_then(|r| r.strip_suffix(']')) else {
        return Vec::new();
    };
    let mut items = Vec::new();
    let mut cur = String::new();
    let mut quote: Option<u8> = None;
    let bytes = inner.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        let b = bytes[i];
        match quote {
            Some(q) => {
                cur.push(b as char);
                if q == b'"' && b == b'\\' && i + 1 < bytes.len() {
                    cur.push(bytes[i + 1] as char);
                    i += 2;
                    continue;
                }
                if b == q {
                    quote = None;
                }
            }
            None => {
                if b == b'\'' || b == b'"' {
                    quote = Some(b);
                    cur.push(b as char);
                } else if b == b',' {
                    let val = unquote_yaml_scalar(cur.trim());
                    if !val.is_empty() {
                        items.push(val);
                    }
                    cur.clear();
                } else {
                    cur.push(b as char);
                }
            }
        }
        i += 1;
    }
    let tail = unquote_yaml_scalar(cur.trim());
    if !tail.is_empty() {
        items.push(tail);
    }
    items
}

fn parse_kv_line(trimmed: &str) -> Option<(&str, &str)> {
    let colon = trimmed.find(':')?;
    let key = trimmed[..colon].trim();
    if key.is_empty() || key.contains(char::is_whitespace) {
        return None;
    }
    let rest = trimmed[colon + 1..].trim();
    Some((key, rest))
}

#[allow(clippy::too_many_arguments)]
fn parse_dsh_client_item(
    src: &str,
    lines: &[LineSpan<'_>],
    item_start_idx: usize,
    item_end_idx: usize,
    block_start_byte: usize,
    block_end_byte: usize,
    sibling_count: usize,
    insert_indent: usize,
) -> Option<CordisMcpEntry> {
    let first = &lines[item_start_idx];
    let item_indent = first.indent;
    let after_dash = first.trimmed.strip_prefix("- ")?.trim();

    let mut id_val: Option<String> = None;
    let mut name_val: Option<String> = None;
    let mut disabled = false;

    if let Some((k, v)) = parse_kv_line(after_dash) {
        if k == "id" {
            id_val = Some(unquote_yaml_scalar(v));
        } else if k == "name" {
            name_val = Some(unquote_yaml_scalar(v));
        }
    }

    // Locate direct fields under this item (`item_indent + 2` usually)
    let mut config_start_idx: Option<(usize, usize)> = None;
    let mut idx = item_start_idx + 1;
    while idx < item_end_idx {
        let line = &lines[idx];
        if line.trimmed.is_empty() || line.trimmed.starts_with('#') {
            idx += 1;
            continue;
        }
        if line.indent <= item_indent {
            break;
        }
        if let Some((k, v)) = parse_kv_line(line.trimmed) {
            match k {
                "id" => id_val = Some(unquote_yaml_scalar(v)),
                "name" => name_val = Some(unquote_yaml_scalar(v)),
                "disabled" => {
                    disabled = unquote_yaml_scalar(v).eq_ignore_ascii_case("true");
                }
                "config" => {
                    config_start_idx = Some((idx, line.indent));
                    break;
                }
                _ => {}
            }
        }
        idx += 1;
    }

    if disabled || name_val.as_deref() != Some("@deepseek-ai/dsh-mcp-client") {
        return None;
    }
    let (cfg_idx, cfg_indent) = config_start_idx?;

    // Parse fields inside `config:`
    let mut server_name: Option<String> = None;
    let mut transport_kind: Option<String> = None;
    let mut command: Option<String> = None;
    let mut args: Vec<String> = Vec::new();
    let mut cwd: Option<String> = None;
    let mut url: Option<String> = None;
    let mut env: BTreeMap<String, String> = BTreeMap::new();
    let mut headers: BTreeMap<String, String> = BTreeMap::new();
    let mut raw_cfg_map = JsonMap::new();

    let mut i = cfg_idx + 1;
    while i < item_end_idx {
        let line = &lines[i];
        if line.trimmed.is_empty() || line.trimmed.starts_with('#') {
            i += 1;
            continue;
        }
        if line.indent <= cfg_indent {
            break;
        }
        let field_indent = line.indent;
        let Some((k, v)) = parse_kv_line(line.trimmed) else {
            i += 1;
            continue;
        };
        let clean_v = strip_yaml_comment(v);
        match k {
            "serverName" => {
                let val = unquote_yaml_scalar(v);
                if !val.is_empty() {
                    raw_cfg_map.insert(k.to_string(), JsonValue::String(val.clone()));
                    server_name = Some(val);
                }
            }
            "transport" | "type" => {
                let val = unquote_yaml_scalar(v);
                if !val.is_empty() {
                    raw_cfg_map.insert(k.to_string(), JsonValue::String(val.clone()));
                    transport_kind = Some(val);
                }
            }
            "command" => {
                let val = unquote_yaml_scalar(v);
                if !val.is_empty() {
                    raw_cfg_map.insert(k.to_string(), JsonValue::String(val.clone()));
                    command = Some(val);
                }
            }
            "cwd" => {
                let val = unquote_yaml_scalar(v);
                if !val.is_empty() {
                    raw_cfg_map.insert(k.to_string(), JsonValue::String(val.clone()));
                    cwd = Some(val);
                }
            }
            "url" | "serverUrl" => {
                let val = unquote_yaml_scalar(v);
                if !val.is_empty() {
                    raw_cfg_map.insert(k.to_string(), JsonValue::String(val.clone()));
                    url = Some(val);
                }
            }
            "args" => {
                if clean_v.starts_with('[') {
                    args = parse_inline_yaml_array(clean_v);
                } else if clean_v.is_empty() {
                    let mut j = i + 1;
                    while j < item_end_idx {
                        let sub = &lines[j];
                        if sub.trimmed.is_empty() || sub.trimmed.starts_with('#') {
                            j += 1;
                            continue;
                        }
                        if sub.indent <= field_indent {
                            break;
                        }
                        if let Some(elem) = sub.trimmed.strip_prefix('-') {
                            let val = unquote_yaml_scalar(elem.trim());
                            if !val.is_empty() {
                                args.push(val);
                            }
                        }
                        j += 1;
                    }
                    i = j;
                    raw_cfg_map.insert(
                        "args".to_string(),
                        JsonValue::Array(args.iter().cloned().map(JsonValue::String).collect()),
                    );
                    continue;
                }
                raw_cfg_map.insert(
                    "args".to_string(),
                    JsonValue::Array(args.iter().cloned().map(JsonValue::String).collect()),
                );
            }
            "env" | "headers" => {
                let target_map = if k == "env" { &mut env } else { &mut headers };
                let mut json_sub = JsonMap::new();
                if clean_v.is_empty() {
                    let mut j = i + 1;
                    while j < item_end_idx {
                        let sub = &lines[j];
                        if sub.trimmed.is_empty() || sub.trimmed.starts_with('#') {
                            j += 1;
                            continue;
                        }
                        if sub.indent <= field_indent {
                            break;
                        }
                        if let Some((sk, sv)) = parse_kv_line(sub.trimmed) {
                            let val = unquote_yaml_scalar(sv);
                            target_map.insert(sk.to_string(), val.clone());
                            json_sub.insert(sk.to_string(), JsonValue::String(val));
                        }
                        j += 1;
                    }
                    raw_cfg_map.insert(k.to_string(), JsonValue::Object(json_sub));
                    i = j;
                    continue;
                }
                raw_cfg_map.insert(k.to_string(), JsonValue::Object(json_sub));
            }
            _ => {
                let val = unquote_yaml_scalar(v);
                if val.eq_ignore_ascii_case("true") {
                    raw_cfg_map.insert(k.to_string(), JsonValue::Bool(true));
                } else if val.eq_ignore_ascii_case("false") {
                    raw_cfg_map.insert(k.to_string(), JsonValue::Bool(false));
                } else if !val.is_empty() {
                    raw_cfg_map.insert(k.to_string(), JsonValue::String(val));
                } else if clean_v.is_empty() {
                    // Non-empty nested object (e.g. `oauth: { ... }` or `variables: { ... }`)
                    let mut nested = JsonMap::new();
                    let mut j = i + 1;
                    while j < item_end_idx {
                        let sub = &lines[j];
                        if sub.trimmed.is_empty() || sub.trimmed.starts_with('#') {
                            j += 1;
                            continue;
                        }
                        if sub.indent <= field_indent {
                            break;
                        }
                        if let Some((sk, sv)) = parse_kv_line(sub.trimmed) {
                            nested.insert(
                                sk.to_string(),
                                JsonValue::String(unquote_yaml_scalar(sv)),
                            );
                        }
                        j += 1;
                    }
                    if !nested.is_empty() {
                        raw_cfg_map.insert(k.to_string(), JsonValue::Object(nested));
                    }
                    i = j;
                    continue;
                }
            }
        }
        i += 1;
    }

    let server_id = server_name
        .or(id_val)
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())?;

    let kind = transport_kind
        .as_deref()
        .map(|s| s.to_ascii_lowercase())
        .unwrap_or_default();

    let transport = if kind == "stdio" || (kind.is_empty() && command.is_some()) {
        let cmd = command?;
        McpTransport::Stdio {
            command: cmd,
            args,
            env,
            cwd,
        }
    } else if kind == "sse" {
        McpTransport::Sse {
            url: url?,
            headers,
        }
    } else if matches!(kind.as_str(), "streamable-http" | "http" | "") {
        McpTransport::Http {
            url: url?,
            headers,
        }
    } else {
        return None;
    };

    let item_start_byte = lines[item_start_idx].start;
    let item_end_byte = lines[item_end_idx - 1].end;

    let (remove_range, stash_raw_block) = if sibling_count <= 1 {
        let raw = src[block_start_byte..block_end_byte].to_string();
        ((block_start_byte, block_end_byte), raw)
    } else {
        let indent_prefix = " ".repeat(insert_indent);
        let item_slice = &src[item_start_byte..item_end_byte];
        let eol = if item_slice.contains("\r\n") {
            "\r\n"
        } else {
            "\n"
        };
        let raw = format!("{indent_prefix}- insert:{eol}{item_slice}");
        ((item_start_byte, item_end_byte), raw)
    };

    Some(CordisMcpEntry {
        server_id,
        transport,
        raw_config_json: JsonValue::Object(raw_cfg_map),
        remove_range,
        stash_raw_block,
    })
}

/// Scans all `@deepseek-ai/dsh-mcp-client` entries outside the Flock fenced block in `cordis.patch.yml`.
pub fn parse_cordis_mcp_entries(src: &str) -> Vec<CordisMcpEntry> {
    let lines = split_lines_with_offsets(src);
    let fence = find_flock_fence_range(&lines);
    let mut results = Vec::new();

    let mut i = 0usize;
    while i < lines.len() {
        let line = &lines[i];
        if in_range(line.start, fence) {
            i += 1;
            continue;
        }
        // Match top-level `- insert:` (indent 0, no inline `[` flow array)
        if line.indent != 0 {
            i += 1;
            continue;
        }
        let Some(after_insert) = line.trimmed.strip_prefix("- insert:") else {
            i += 1;
            continue;
        };
        if !strip_yaml_comment(after_insert).trim().is_empty() {
            i += 1;
            continue;
        }

        let block_start_byte = line.start;
        // Find end of this top-level `- insert:` block (up to next col-0 YAML item or fence)
        let mut block_end_line = i + 1;
        while block_end_line < lines.len() {
            let cur = &lines[block_end_line];
            if in_range(cur.start, fence) {
                break;
            }
            if cur.indent == 0 && !cur.trimmed.is_empty() && !cur.trimmed.starts_with('#') {
                break;
            }
            block_end_line += 1;
        }
        // Trim trailing blank/comment lines from the block boundary so unrelated comments/spacing stay untouched
        let mut content_end_line = block_end_line;
        while content_end_line > i + 1 {
            let prev = &lines[content_end_line - 1];
            if prev.trimmed.is_empty() || prev.trimmed.starts_with('#') {
                content_end_line -= 1;
            } else {
                break;
            }
        }
        if content_end_line <= i + 1 {
            i = block_end_line;
            continue;
        }
        let block_end_byte = lines[content_end_line - 1].end;

        // Discover child `- ...` items inside this `- insert:` block (the shallowest nested list indent)
        let nested_indent = lines[i + 1..content_end_line]
            .iter()
            .filter(|l| l.trimmed.starts_with("- "))
            .map(|l| l.indent)
            .min();
        let Some(child_indent) = nested_indent else {
            i = block_end_line;
            continue;
        };

        let mut item_starts: Vec<usize> = lines[i + 1..content_end_line]
            .iter()
            .enumerate()
            .filter_map(|(rel, l)| {
                (l.indent == child_indent && l.trimmed.starts_with("- ")).then_some(i + 1 + rel)
            })
            .collect();
        if item_starts.is_empty() {
            i = block_end_line;
            continue;
        }
        item_starts.push(content_end_line);
        let sibling_count = item_starts.len() - 1;

        for w in item_starts.windows(2) {
            let item_start = w[0];
            let mut item_end = w[1];
            while item_end > item_start {
                let prev = &lines[item_end - 1];
                if prev.trimmed.is_empty() || prev.trimmed.starts_with('#') {
                    item_end -= 1;
                } else {
                    break;
                }
            }
            if item_end <= item_start {
                continue;
            }
            if let Some(entry) = parse_dsh_client_item(
                src,
                &lines,
                item_start,
                item_end,
                block_start_byte,
                block_end_byte,
                sibling_count,
                line.indent,
            ) {
                results.push(entry);
            }
        }

        i = block_end_line;
    }

    results
}

/// Removes `entry` byte-exactly from `orig_bytes`, returning `(stashed_payload, updated_bytes)`.
pub fn remove_cordis_mcp_entry_bytes(
    orig_bytes: &[u8],
    entry: &CordisMcpEntry,
) -> Result<(StashedMcpPayload, Vec<u8>)> {
    let text = std::str::from_utf8(orig_bytes)
        .map_err(|e| FlockError::InvalidRequest(format!("non-UTF-8 cordis.patch.yml: {e}")))?;
    let (start, end) = entry.remove_range;
    if start >= end || end > text.len() {
        return Err(FlockError::Internal(
            "invalid byte range for cordis.patch.yml MCP removal".to_string(),
        ));
    }

    // Also swallow one redundant consecutive blank line if removal left two blank lines adjacent
    let mut adjusted_end = end;
    if text[end..].starts_with('\n') && (start == 0 || text[..start].ends_with("\n\n")) {
        adjusted_end += 1;
    } else if text[end..].starts_with("\r\n") && (start == 0 || text[..start].ends_with("\r\n\r\n")) {
        adjusted_end += 2;
    }

    let mut out = String::with_capacity(text.len() - (adjusted_end - start));
    out.push_str(&text[..start]);
    out.push_str(&text[adjusted_end..]);
    Ok((
        StashedMcpPayload::YamlBlock {
            raw_block: entry.stash_raw_block.clone(),
        },
        out.into_bytes(),
    ))
}

/// Restores a stashed `raw_block` back into `cordis.patch.yml` byte-identically (idempotent).
pub fn restore_yaml_block_bytes(current_bytes: &[u8], raw_block: &str) -> Result<Vec<u8>> {
    let current = std::str::from_utf8(current_bytes)
        .map_err(|e| FlockError::InvalidRequest(format!("non-UTF-8 cordis.patch.yml: {e}")))?;
    let trimmed_block = raw_block.trim_end_matches(['\r', '\n']);
    if trimmed_block.is_empty() {
        return Ok(current_bytes.to_vec());
    }
    if current.contains(trimmed_block) {
        return Ok(current_bytes.to_vec());
    }

    let eol = if current.contains("\r\n") {
        "\r\n"
    } else {
        "\n"
    };
    let normalized_block = if eol == "\r\n" {
        format!("{}{}", trimmed_block.replace("\r\n", "\n").replace('\n', "\r\n"), eol)
    } else {
        format!("{}{}", trimmed_block.replace("\r\n", "\n"), eol)
    };

    let lines = split_lines_with_offsets(current);
    if let Some((fence_start, _)) = find_flock_fence_range(&lines) {
        let mut out = String::with_capacity(current.len() + normalized_block.len() + 4);
        out.push_str(&current[..fence_start]);
        if !out.is_empty() && !out.ends_with('\n') {
            out.push_str(eol);
        }
        out.push_str(&normalized_block);
        out.push_str(&current[fence_start..]);
        return Ok(out.into_bytes());
    }

    let mut out = String::with_capacity(current.len() + normalized_block.len() + 4);
    out.push_str(current);
    if !out.is_empty() && !out.ends_with('\n') {
        out.push_str(eol);
    }
    out.push_str(&normalized_block);
    Ok(out.into_bytes())
}
