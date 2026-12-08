use flock_core::{FlockError, Result};
use serde_json::{Map, Value as JsonValue};
use toml_edit::{DocumentMut, Item as TomlItem, Table as TomlTable, Value as TomlValue};

pub const FLOCK_BLOCK_START: &str = "# >>> flock-managed >>>";
pub const FLOCK_BLOCK_END: &str = "# <<< flock-managed <<<";
pub const FLOCK_DSH_PATCH_LINE: &str =
    "- insert: [{ id: dsh-plugin-flock, name: 'dsh-plugin-flock' }]";

/// Returns the canonical 3-line fenced YAML block inserted into `cordis.patch.yml`.
pub fn canonical_flock_block() -> String {
    format!("{FLOCK_BLOCK_START}\n{FLOCK_DSH_PATCH_LINE}\n{FLOCK_BLOCK_END}\n")
}

/// Returns true if `bytes` contains both `# >>> flock-managed >>>` and `# <<< flock-managed <<<`
/// as complete line markers.
pub fn has_flock_block(bytes: &[u8]) -> bool {
    let mut saw_start = false;
    for line in split_lines_preserve(bytes) {
        let trimmed = trim_line_ending(line);
        if trimmed == FLOCK_BLOCK_START.as_bytes() {
            saw_start = true;
        } else if saw_start && trimmed == FLOCK_BLOCK_END.as_bytes() {
            return true;
        }
    }
    false
}

/// Inspects ONLY the lines strictly inside well-formed
/// `# >>> flock-managed >>> ... # <<< flock-managed <<<` blocks and returns `true`
/// if `plugin_id` (e.g. `dsh-plugin-flock`) appears as an uncommented YAML token.
///
/// Tolerant of DSH YAML reformatting (extra spaces, blank lines, quotes, or block style),
/// while rejecting malformed fences, commented-out entries, partial token matches, and
/// occurrences outside the fence.
pub fn flock_block_contains_plugin(bytes: &[u8], plugin_id: &str) -> bool {
    let plugin_id = plugin_id.trim();
    if plugin_id.is_empty() {
        return false;
    }

    let mut in_block = false;
    let mut saw_closed_block = false;
    let mut inside_lines: Vec<&[u8]> = Vec::new();

    for line in split_lines_preserve(bytes) {
        let trimmed = trim_line_ending(line);
        if !in_block {
            if trimmed == FLOCK_BLOCK_START.as_bytes() {
                in_block = true;
                continue;
            }
            if trimmed == FLOCK_BLOCK_END.as_bytes() {
                return false;
            }
        } else {
            if trimmed == FLOCK_BLOCK_START.as_bytes() {
                return false;
            }
            if trimmed == FLOCK_BLOCK_END.as_bytes() {
                in_block = false;
                saw_closed_block = true;
                continue;
            }
            inside_lines.push(trimmed);
        }
    }

    if in_block || !saw_closed_block {
        return false;
    }

    inside_lines.into_iter().any(|raw_line| {
        let line = String::from_utf8_lossy(raw_line);
        let uncommented = strip_yaml_inline_comment(&line);
        contains_yaml_token(uncommented, plugin_id)
    })
}

fn strip_flock_block_parts(bytes: &[u8]) -> Result<(Vec<u8>, bool, bool)> {
    let mut out = Vec::with_capacity(bytes.len());
    let mut in_block = false;
    let mut found_block = false;
    let mut has_after_block = false;

    for line in split_lines_preserve(bytes) {
        let trimmed = trim_line_ending(line);
        if !in_block {
            if trimmed == FLOCK_BLOCK_START.as_bytes() {
                in_block = true;
                continue;
            }
            if trimmed == FLOCK_BLOCK_END.as_bytes() {
                return Err(FlockError::InvalidRequest(
                    "unexpected `# <<< flock-managed <<<` marker without opening fence".to_string(),
                ));
            }
            if found_block {
                has_after_block = true;
            }
            out.extend_from_slice(line);
        } else {
            if trimmed == FLOCK_BLOCK_START.as_bytes() {
                return Err(FlockError::InvalidRequest(
                    "nested `# >>> flock-managed >>>` marker found".to_string(),
                ));
            }
            if trimmed == FLOCK_BLOCK_END.as_bytes() {
                in_block = false;
                found_block = true;
            }
        }
    }

    if in_block {
        return Err(FlockError::InvalidRequest(
            "unclosed `# >>> flock-managed >>>` block in cordis.patch.yml".to_string(),
        ));
    }

    Ok((out, found_block, has_after_block))
}

/// Strips the `# >>> flock-managed >>> ... # <<< flock-managed <<<` section from `bytes`,
/// preserving every byte outside the fence untouched.
pub fn strip_flock_block_bytes(bytes: &[u8]) -> Result<Vec<u8>> {
    let (out, _, _) = strip_flock_block_parts(bytes)?;
    Ok(out)
}

/// HARD ZERO-INTERFERENCE GUARD:
/// Asserts that stripping the `# >>> flock-managed >>> ... # <<< flock-managed <<<` section from
/// `proposed_bytes` equals `original_bytes` (minus any prior flock block) BYTE-FOR-BYTE.
/// Rejects and aborts if ANY other byte differs.
pub fn verify_zero_interference(original_bytes: &[u8], proposed_bytes: &[u8]) -> Result<()> {
    let orig_stripped = strip_flock_block_bytes(original_bytes)?;
    let prop_stripped = strip_flock_block_bytes(proposed_bytes)?;

    if prop_stripped == orig_stripped {
        return Ok(());
    }

    // If the original content was non-empty and lacked a trailing newline, appending the
    // fenced block requires inserting exactly one `\n` immediately before `# >>> flock-managed >>>`.
    if !orig_stripped.is_empty()
        && !orig_stripped.ends_with(b"\n")
        && prop_stripped.strip_suffix(b"\n") == Some(orig_stripped.as_slice())
        && has_separator_newline_before_fence(proposed_bytes, orig_stripped.len())
    {
        return Ok(());
    }

    let mismatch_offset = first_diff_offset(&orig_stripped, &prop_stripped);
    Err(FlockError::InvalidRequest(format!(
        "zero-interference guard rejected cordis.patch.yml write: non-flock bytes differ at offset {mismatch_offset} (expected {} bytes, got {} bytes)",
        orig_stripped.len(),
        prop_stripped.len()
    )))
}

/// Produces the proposed `cordis.patch.yml` bytes with the canonical 3-line flock block,
/// and validates it through [`verify_zero_interference`] before returning.
pub fn build_patched_cordis_bytes(original_bytes: &[u8]) -> Result<Vec<u8>> {
    let mut proposed = strip_flock_block_bytes(original_bytes)?;
    if !proposed.is_empty() && !proposed.ends_with(b"\n") {
        proposed.push(b'\n');
    }
    proposed.extend_from_slice(canonical_flock_block().as_bytes());
    verify_zero_interference(original_bytes, &proposed)?;
    Ok(proposed)
}

/// Strips the flock-managed block for rollback while verifying zero interference against
/// the current file contents.
pub fn build_unpatched_cordis_bytes(
    current_bytes: &[u8],
    had_trailing_newline: Option<bool>,
) -> Result<Vec<u8>> {
    let (mut restored, found_block, has_after_block) = strip_flock_block_parts(current_bytes)?;
    // Only remove the single separator `\n` Flock inserted immediately before
    // `# >>> flock-managed >>>` when nothing was appended after `# <<< flock-managed <<<`.
    // If the user later appended YAML after the closing fence, keep both the separator
    // (to avoid gluing lines together) and the user's own trailing newline.
    if had_trailing_newline == Some(false)
        && found_block
        && !has_after_block
        && restored.ends_with(b"\n")
        && restored.len() > 1
        && !restored[..restored.len() - 1].ends_with(b"\n")
        && has_separator_newline_before_fence(current_bytes, restored.len() - 1)
    {
        restored.pop();
    }
    verify_zero_interference(&restored, current_bytes)?;
    Ok(restored)
}

/// Renders a readable unified-style line diff preview between `before` and `after`.
pub fn format_diff_preview(label: &str, before: &[u8], after: &[u8]) -> String {
    if before == after {
        return String::new();
    }
    let before_str = String::from_utf8_lossy(before);
    let after_str = String::from_utf8_lossy(after);
    let mut out = format!("--- a/{label}\n+++ b/{label}\n");
    let before_lines: Vec<&str> = before_str.lines().collect();
    let after_lines: Vec<&str> = after_str.lines().collect();

    let prefix_len = before_lines
        .iter()
        .zip(after_lines.iter())
        .take_while(|(a, b)| a == b)
        .count();

    let suffix_len = before_lines[prefix_len..]
        .iter()
        .rev()
        .zip(after_lines[prefix_len..].iter().rev())
        .take_while(|(a, b)| a == b)
        .count();

    let context_start = prefix_len.saturating_sub(2);
    for line in &before_lines[context_start..prefix_len] {
        out.push_str(&format!(" {line}\n"));
    }
    for line in &before_lines[prefix_len..before_lines.len() - suffix_len] {
        out.push_str(&format!("-{line}\n"));
    }
    for line in &after_lines[prefix_len..after_lines.len() - suffix_len] {
        out.push_str(&format!("+{line}\n"));
    }
    let after_suffix_start = after_lines.len() - suffix_len;
    let context_end = (after_suffix_start + 2).min(after_lines.len());
    for line in &after_lines[after_suffix_start..context_end] {
        out.push_str(&format!(" {line}\n"));
    }
    out
}

fn split_lines_preserve(bytes: &[u8]) -> Vec<&[u8]> {
    if bytes.is_empty() {
        return Vec::new();
    }
    let mut lines = Vec::new();
    let mut start = 0;
    for (i, &b) in bytes.iter().enumerate() {
        if b == b'\n' {
            lines.push(&bytes[start..=i]);
            start = i + 1;
        }
    }
    if start < bytes.len() {
        lines.push(&bytes[start..]);
    }
    lines
}

fn trim_line_ending(line: &[u8]) -> &[u8] {
    let line = line.strip_suffix(b"\n").unwrap_or(line);
    line.strip_suffix(b"\r").unwrap_or(line)
}

fn strip_yaml_inline_comment(line: &str) -> &str {
    let mut in_single = false;
    let mut in_double = false;
    let mut escaped = false;
    for (idx, ch) in line.char_indices() {
        if in_double {
            if escaped {
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else if ch == '"' {
                in_double = false;
            }
            continue;
        }
        if in_single {
            if ch == '\'' {
                in_single = false;
            }
            continue;
        }
        match ch {
            '\'' => in_single = true,
            '"' => in_double = true,
            '#' => return &line[..idx],
            _ => {}
        }
    }
    line
}

fn is_yaml_ident_char(ch: char) -> bool {
    ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_' | '.' | '/' | '@')
}

fn contains_yaml_token(haystack: &str, needle: &str) -> bool {
    let mut search_start = 0;
    while let Some(rel) = haystack[search_start..].find(needle) {
        let start = search_start + rel;
        let end = start + needle.len();
        let before_ok = haystack[..start]
            .chars()
            .next_back()
            .is_none_or(|c| !is_yaml_ident_char(c));
        let after_ok = haystack[end..]
            .chars()
            .next()
            .is_none_or(|c| !is_yaml_ident_char(c));
        if before_ok && after_ok {
            return true;
        }
        search_start = end;
    }
    false
}

fn has_separator_newline_before_fence(proposed_bytes: &[u8], orig_len: usize) -> bool {
    let Some(rest) = proposed_bytes.get(orig_len..) else {
        return false;
    };
    let expected_prefix = format!("\n{FLOCK_BLOCK_START}");
    rest.starts_with(expected_prefix.as_bytes())
}

fn first_diff_offset(a: &[u8], b: &[u8]) -> usize {
    a.iter()
        .zip(b.iter())
        .position(|(x, y)| x != y)
        .unwrap_or_else(|| a.len().min(b.len()))
}

// ============================================================================
// JSON Zero-Interference Engine (serde_json with preserve_order)
// ============================================================================

fn parse_json_object(bytes: &[u8], label: &str) -> Result<JsonValue> {
    if bytes.iter().all(|b| b.is_ascii_whitespace()) {
        return Ok(JsonValue::Object(Map::new()));
    }
    let val: JsonValue = serde_json::from_slice(bytes)
        .map_err(|e| FlockError::InvalidRequest(format!("invalid JSON in {label}: {e}")))?;
    if !val.is_object() {
        return Err(FlockError::InvalidRequest(format!(
            "expected top-level JSON object in {label}"
        )));
    }
    Ok(val)
}

/// Looks up a nested key path inside a JSON value.
pub fn json_get_key_path<'a>(val: &'a JsonValue, key_path: &[&str]) -> Option<&'a JsonValue> {
    let mut cur = val;
    for seg in key_path {
        cur = cur.as_object()?.get(*seg)?;
    }
    Some(cur)
}

/// Returns `true` if `bytes` parses as a JSON object containing `key_path`.
pub fn json_has_key_path(bytes: &[u8], key_path: &[&str]) -> bool {
    if key_path.is_empty() {
        return false;
    }
    serde_json::from_slice::<JsonValue>(bytes)
        .ok()
        .is_some_and(|v| json_get_key_path(&v, key_path).is_some())
}

/// Strict recursive JSON equality that also enforces identical object key ordering
/// (enabled by `serde_json`'s `preserve_order` feature).
pub fn json_strict_eq_preserving_order(a: &JsonValue, b: &JsonValue) -> bool {
    match (a, b) {
        (JsonValue::Object(ma), JsonValue::Object(mb)) => {
            if ma.len() != mb.len() {
                return false;
            }
            ma.iter()
                .zip(mb.iter())
                .all(|((ka, va), (kb, vb))| ka == kb && json_strict_eq_preserving_order(va, vb))
        }
        (JsonValue::Array(aa), JsonValue::Array(ab)) => {
            aa.len() == ab.len()
                && aa
                    .iter()
                    .zip(ab.iter())
                    .all(|(va, vb)| json_strict_eq_preserving_order(va, vb))
        }
        _ => a == b,
    }
}

fn strip_json_key_path_with_prune(
    val: &mut JsonValue,
    key_path: &[&str],
    prune_mask: &[bool],
) -> bool {
    if key_path.is_empty() {
        return false;
    }
    let Some(obj) = val.as_object_mut() else {
        return false;
    };
    if key_path.len() == 1 {
        return obj.shift_remove(key_path[0]).is_some();
    }
    let Some(child) = obj.get_mut(key_path[0]) else {
        return false;
    };
    let removed = strip_json_key_path_with_prune(child, &key_path[1..], &prune_mask[1..]);
    if removed
        && prune_mask[0]
        && child.as_object().is_some_and(|m| m.is_empty())
    {
        obj.shift_remove(key_path[0]);
    }
    removed
}

/// HARD JSON ZERO-INTERFERENCE GUARD:
/// Strips ONLY `flock_key_path` (e.g. `["mcpServers", "flock"]` or `["mcp", "flock"]`) from
/// both `original_bytes` and `proposed_bytes`, and asserts strict JSON tree + key-order equality
/// on every other key and value before allowing any write.
pub fn verify_json_zero_interference(
    original_bytes: &[u8],
    proposed_bytes: &[u8],
    flock_key_path: &[&str],
) -> Result<()> {
    if flock_key_path.is_empty() {
        return Err(FlockError::InvalidRequest(
            "flock_key_path must not be empty".to_string(),
        ));
    }

    let mut orig_val = parse_json_object(original_bytes, "original JSON config")?;
    let mut prop_val = parse_json_object(proposed_bytes, "proposed JSON config")?;

    // Track which ancestor containers did NOT exist in `original_bytes`, so pruning a
    // newly-created empty parent container (e.g. `mcpServers: {}`) is allowed while never
    // pruning a pre-existing container or allowing extra sibling keys.
    let mut prune_in_prop = Vec::with_capacity(flock_key_path.len());
    for depth in 1..flock_key_path.len() {
        let existed_in_orig = json_get_key_path(&orig_val, &flock_key_path[..depth]).is_some();
        prune_in_prop.push(!existed_in_orig);
    }
    prune_in_prop.push(false);

    let no_prune = vec![false; flock_key_path.len()];
    strip_json_key_path_with_prune(&mut orig_val, flock_key_path, &no_prune);
    strip_json_key_path_with_prune(&mut prop_val, flock_key_path, &prune_in_prop);

    if !json_strict_eq_preserving_order(&orig_val, &prop_val) {
        return Err(FlockError::InvalidRequest(format!(
            "zero-interference guard rejected JSON config write: non-flock keys/values or key order differ outside `{}`",
            flock_key_path.join(".")
        )));
    }

    Ok(())
}

/// Produces the proposed JSON config bytes with ONLY `flock_key_path` inserted/updated,
/// preserving unrelated keys & order, and validates through [`verify_json_zero_interference`].
pub fn build_patched_json_bytes(
    original_bytes: &[u8],
    flock_key_path: &[&str],
    flock_entry: JsonValue,
) -> Result<Vec<u8>> {
    if flock_key_path.is_empty() {
        return Err(FlockError::InvalidRequest(
            "flock_key_path must not be empty".to_string(),
        ));
    }

    let mut val = parse_json_object(original_bytes, "existing JSON config")?;

    // Byte-exact idempotency: if the target entry already matches strictly, do not reformat.
    if json_get_key_path(&val, flock_key_path)
        .is_some_and(|existing| json_strict_eq_preserving_order(existing, &flock_entry))
    {
        return Ok(original_bytes.to_vec());
    }

    let mut cur = &mut val;
    for &seg in &flock_key_path[..flock_key_path.len() - 1] {
        let obj = cur.as_object_mut().ok_or_else(|| {
            FlockError::InvalidRequest(format!(
                "JSON config parent `{seg}` is not an object"
            ))
        })?;
        if !obj.contains_key(seg) {
            obj.insert(seg.to_string(), JsonValue::Object(Map::new()));
        }
        cur = obj.get_mut(seg).ok_or_else(|| {
            FlockError::Internal(format!("failed to navigate JSON segment `{seg}`"))
        })?;
        if !cur.is_object() {
            return Err(FlockError::InvalidRequest(format!(
                "JSON config key `{seg}` exists but is not an object; refusing to overwrite"
            )));
        }
    }

    let leaf = flock_key_path[flock_key_path.len() - 1];
    let leaf_parent = cur.as_object_mut().ok_or_else(|| {
        FlockError::InvalidRequest(format!("JSON config parent for `{leaf}` is not an object"))
    })?;
    leaf_parent.insert(leaf.to_string(), flock_entry);

    let mut proposed = serde_json::to_vec_pretty(&val)?;
    proposed.push(b'\n');

    verify_json_zero_interference(original_bytes, &proposed, flock_key_path)?;
    Ok(proposed)
}

/// Strips ONLY `flock_key_path` from `current_bytes`, returning `(restored_bytes, is_empty_object)`.
/// Validates zero interference against `current_bytes` before returning.
pub fn build_unpatched_json_bytes(
    current_bytes: &[u8],
    flock_key_path: &[&str],
    prune_empty_parent: bool,
) -> Result<(Vec<u8>, bool)> {
    if flock_key_path.is_empty() {
        return Err(FlockError::InvalidRequest(
            "flock_key_path must not be empty".to_string(),
        ));
    }

    let mut val = parse_json_object(current_bytes, "current JSON config")?;
    if json_get_key_path(&val, flock_key_path).is_none() {
        let is_empty = val.as_object().is_some_and(|m| m.is_empty());
        return Ok((current_bytes.to_vec(), is_empty));
    }

    let mut prune_mask = vec![prune_empty_parent; flock_key_path.len()];
    if let Some(last) = prune_mask.last_mut() {
        *last = false;
    }
    strip_json_key_path_with_prune(&mut val, flock_key_path, &prune_mask);

    let is_empty = val.as_object().is_some_and(|m| m.is_empty());
    let mut restored = serde_json::to_vec_pretty(&val)?;
    restored.push(b'\n');

    verify_json_zero_interference(&restored, current_bytes, flock_key_path)?;
    Ok((restored, is_empty))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn build_unpatched_cordis_preserves_user_appended_yaml_after_fence_when_original_lacked_newline() {
        // Original file had NO trailing newline
        let original = b"- insert: [{ id: user-plugin, name: 'user-plugin' }]";
        let patched = build_patched_cordis_bytes(original).unwrap();

        // 1. Immediate rollback with nothing appended after fence restores original byte-for-byte
        let restored_clean = build_unpatched_cordis_bytes(&patched, Some(false)).unwrap();
        assert_eq!(restored_clean, original);

        // 2. Regression case (#51): user later appends YAML after `# <<< flock-managed <<<` ending in `\n`
        let mut edited_with_nl = patched.clone();
        edited_with_nl
            .extend_from_slice(b"- insert: [{ id: later-plugin, name: 'later-plugin' }]\n");
        let restored_after_edit =
            build_unpatched_cordis_bytes(&edited_with_nl, Some(false)).unwrap();
        assert_eq!(
            restored_after_edit,
            b"- insert: [{ id: user-plugin, name: 'user-plugin' }]\n- insert: [{ id: later-plugin, name: 'later-plugin' }]\n"
        );
        verify_zero_interference(&restored_after_edit, &edited_with_nl).unwrap();

        // 3. User later appends YAML after `# <<< flock-managed <<<` WITHOUT trailing `\n`
        let mut edited_no_nl = patched.clone();
        edited_no_nl.extend_from_slice(b"- insert: [{ id: later-plugin }]");
        let restored_no_nl = build_unpatched_cordis_bytes(&edited_no_nl, Some(false)).unwrap();
        assert_eq!(
            restored_no_nl,
            b"- insert: [{ id: user-plugin, name: 'user-plugin' }]\n- insert: [{ id: later-plugin }]"
        );

        // 4. User added a blank line before the fence while original lacked trailing newline
        let with_blank_line = format!(
            "- insert: [{{ id: user-plugin, name: 'user-plugin' }}]\n\n{}",
            canonical_flock_block()
        );
        let restored_blank =
            build_unpatched_cordis_bytes(with_blank_line.as_bytes(), Some(false)).unwrap();
        assert_eq!(
            restored_blank,
            b"- insert: [{ id: user-plugin, name: 'user-plugin' }]\n\n"
        );

        // 5. Fence was already manually removed and file now ends with `\n`
        let manual_removed = b"- insert: [{ id: user-plugin, name: 'user-plugin' }]\n";
        let restored_manual = build_unpatched_cordis_bytes(manual_removed, Some(false)).unwrap();
        assert_eq!(restored_manual, manual_removed);
    }

    #[test]
    fn flock_block_contains_plugin_handles_canonical_reformatted_and_negative_cases() {
        // Canonical format
        let canonical = format!("- insert: [{{ id: foo }}]\n{}", canonical_flock_block());
        assert!(flock_block_contains_plugin(
            canonical.as_bytes(),
            "dsh-plugin-flock"
        ));

        // DSH-reformatted flow YAML with extra spaces and blank line inside fence
        let dsh_reformatted = concat!(
            "- insert: [ { id: user-a, name: 'user-a' } ]\n",
            "# >>> flock-managed >>>\n",
            "- insert: [ { id: dsh-plugin-flock, name: 'dsh-plugin-flock' } ]\n",
            "\n",
            "# <<< flock-managed <<<\n",
        );
        assert!(flock_block_contains_plugin(
            dsh_reformatted.as_bytes(),
            "dsh-plugin-flock"
        ));

        // Multi-line block YAML with CRLF line endings
        let block_yaml_crlf = concat!(
            "# >>> flock-managed >>>\r\n",
            "- insert:\r\n",
            "    - id: \"dsh-plugin-flock\"\r\n",
            "      name: dsh-plugin-flock\r\n",
            "# <<< flock-managed <<<\r\n",
        );
        assert!(flock_block_contains_plugin(
            block_yaml_crlf.as_bytes(),
            "dsh-plugin-flock"
        ));

        // Empty fence -> false
        let empty_fence = "# >>> flock-managed >>>\n\n# <<< flock-managed <<<\n";
        assert!(!flock_block_contains_plugin(
            empty_fence.as_bytes(),
            "dsh-plugin-flock"
        ));

        // Unrelated plugin inside fence -> false
        let unrelated_fence = concat!(
            "# >>> flock-managed >>>\n",
            "- insert: [{ id: other-plugin, name: 'other-plugin' }]\n",
            "# <<< flock-managed <<<\n",
        );
        assert!(!flock_block_contains_plugin(
            unrelated_fence.as_bytes(),
            "dsh-plugin-flock"
        ));

        // Substring / prefix / suffix collision inside fence -> false
        let partial_match = concat!(
            "# >>> flock-managed >>>\n",
            "- insert: [{ id: dsh-plugin-flock-dev, name: 'my-dsh-plugin-flock' }]\n",
            "# <<< flock-managed <<<\n",
        );
        assert!(!flock_block_contains_plugin(
            partial_match.as_bytes(),
            "dsh-plugin-flock"
        ));

        // Commented-out plugin inside fence -> false
        let commented = concat!(
            "# >>> flock-managed >>>\n",
            "# - insert: [{ id: dsh-plugin-flock, name: 'dsh-plugin-flock' }]\n",
            "# <<< flock-managed <<<\n",
        );
        assert!(!flock_block_contains_plugin(
            commented.as_bytes(),
            "dsh-plugin-flock"
        ));

        // Plugin present ONLY outside the fence -> false
        let outside_only = concat!(
            "- insert: [{ id: dsh-plugin-flock, name: 'dsh-plugin-flock' }]\n",
            "# >>> flock-managed >>>\n",
            "# <<< flock-managed <<<\n",
        );
        assert!(!flock_block_contains_plugin(
            outside_only.as_bytes(),
            "dsh-plugin-flock"
        ));

        // Unclosed fence -> false
        let unclosed = concat!(
            "# >>> flock-managed >>>\n",
            "- insert: [{ id: dsh-plugin-flock, name: 'dsh-plugin-flock' }]\n",
        );
        assert!(!flock_block_contains_plugin(
            unclosed.as_bytes(),
            "dsh-plugin-flock"
        ));

        // Empty plugin_id -> false
        assert!(!flock_block_contains_plugin(canonical.as_bytes(), ""));
    }
}

// ============================================================================
// TOML Zero-Interference Engine (`toml_edit`)
// ============================================================================

fn parse_toml_doc(bytes: &[u8], label: &str) -> Result<DocumentMut> {
    let text = std::str::from_utf8(bytes)
        .map_err(|e| FlockError::InvalidRequest(format!("non-UTF-8 TOML in {label}: {e}")))?;
    text.parse::<DocumentMut>()
        .map_err(|e| FlockError::InvalidRequest(format!("invalid TOML in {label}: {e}")))
}

fn toml_get_item<'a>(table: &'a TomlTable, path: &[&str]) -> Option<&'a TomlItem> {
    if path.is_empty() {
        return None;
    }
    let item = table.get(path[0])?;
    if path.len() == 1 {
        return Some(item);
    }
    match item {
        TomlItem::Table(t) => toml_get_item(t, &path[1..]),
        _ => None,
    }
}

/// Returns `true` if `bytes` parses as TOML containing a table at `table_path`.
pub fn toml_has_table_path(bytes: &[u8], table_path: &[&str]) -> bool {
    let Ok(doc) = parse_toml_doc(bytes, "toml") else {
        return false;
    };
    matches!(
        toml_get_item(doc.as_table(), table_path),
        Some(TomlItem::Table(_)) | Some(TomlItem::Value(TomlValue::InlineTable(_)))
    )
}

/// Reads a string field from `table_path` in a TOML document.
pub fn toml_get_string(bytes: &[u8], table_path: &[&str], field: &str) -> Option<String> {
    let doc = parse_toml_doc(bytes, "toml").ok()?;
    let item = toml_get_item(doc.as_table(), table_path)?;
    match item {
        TomlItem::Table(t) => t.get(field)?.as_str().map(str::to_string),
        TomlItem::Value(TomlValue::InlineTable(t)) => t.get(field)?.as_str().map(str::to_string),
        _ => None,
    }
}

fn strip_toml_path_with_prune(table: &mut TomlTable, path: &[&str], prune_mask: &[bool]) -> bool {
    if path.is_empty() {
        return false;
    }
    if path.len() == 1 {
        return table.remove(path[0]).is_some();
    }
    let removed = match table.get_mut(path[0]) {
        Some(TomlItem::Table(child)) => {
            strip_toml_path_with_prune(child, &path[1..], &prune_mask[1..])
        }
        _ => false,
    };
    if removed
        && prune_mask[0]
        && matches!(table.get(path[0]), Some(TomlItem::Table(t)) if t.is_empty())
    {
        table.remove(path[0]);
    }
    removed
}

fn toml_value_eq(a: &TomlValue, b: &TomlValue) -> bool {
    match (a, b) {
        (TomlValue::String(sa), TomlValue::String(sb)) => sa.value() == sb.value(),
        (TomlValue::Integer(ia), TomlValue::Integer(ib)) => ia.value() == ib.value(),
        (TomlValue::Float(fa), TomlValue::Float(fb)) => fa.value().to_bits() == fb.value().to_bits(),
        (TomlValue::Boolean(ba), TomlValue::Boolean(bb)) => ba.value() == bb.value(),
        (TomlValue::Datetime(da), TomlValue::Datetime(db)) => da.value() == db.value(),
        (TomlValue::Array(aa), TomlValue::Array(ab)) => {
            aa.len() == ab.len()
                && aa.iter().zip(ab.iter()).all(|(va, vb)| toml_value_eq(va, vb))
        }
        (TomlValue::InlineTable(ta), TomlValue::InlineTable(tb)) => {
            if ta.len() != tb.len() {
                return false;
            }
            ta.iter()
                .zip(tb.iter())
                .all(|((ka, va), (kb, vb))| ka == kb && toml_value_eq(va, vb))
        }
        _ => false,
    }
}

fn toml_item_eq(a: &TomlItem, b: &TomlItem) -> bool {
    match (a, b) {
        (TomlItem::None, TomlItem::None) => true,
        (TomlItem::Value(va), TomlItem::Value(vb)) => toml_value_eq(va, vb),
        (TomlItem::Table(ta), TomlItem::Table(tb)) => toml_table_eq(ta, tb),
        (TomlItem::ArrayOfTables(aa), TomlItem::ArrayOfTables(ab)) => {
            aa.len() == ab.len()
                && aa.iter().zip(ab.iter()).all(|(ta, tb)| toml_table_eq(ta, tb))
        }
        _ => false,
    }
}

fn toml_table_eq(a: &TomlTable, b: &TomlTable) -> bool {
    let a_entries: Vec<(&str, &TomlItem)> = a.iter().collect();
    let b_entries: Vec<(&str, &TomlItem)> = b.iter().collect();
    if a_entries.len() != b_entries.len() {
        return false;
    }
    a_entries
        .iter()
        .zip(b_entries.iter())
        .all(|((ka, va), (kb, vb))| ka == kb && toml_item_eq(va, vb))
}

fn extract_comment_lines(text: &str) -> Vec<&str> {
    text.lines()
        .map(str::trim)
        .filter(|line| line.starts_with('#'))
        .collect()
}

/// HARD TOML ZERO-INTERFERENCE GUARD:
/// Strips ONLY `flock_table_path` (e.g. `["mcp_servers", "flock"]`) from `original_bytes` and
/// `proposed_bytes`, and asserts:
/// 1. Strict structural & key-order equivalence of every unrelated key, value, and table.
/// 2. Byte-exact preservation of formatting/decor for every unrelated top-level item and sibling table.
/// 3. Preservation of all comments outside the Flock table.
pub fn verify_toml_zero_interference(
    original_bytes: &[u8],
    proposed_bytes: &[u8],
    flock_table_path: &[&str],
) -> Result<()> {
    if flock_table_path.is_empty() {
        return Err(FlockError::InvalidRequest(
            "flock_table_path must not be empty".to_string(),
        ));
    }

    let mut orig_doc = parse_toml_doc(original_bytes, "original TOML config")?;
    let mut prop_doc = parse_toml_doc(proposed_bytes, "proposed TOML config")?;

    let mut prune_in_prop = Vec::with_capacity(flock_table_path.len());
    for depth in 1..flock_table_path.len() {
        let existed_in_orig =
            toml_get_item(orig_doc.as_table(), &flock_table_path[..depth]).is_some();
        prune_in_prop.push(!existed_in_orig);
    }
    prune_in_prop.push(false);

    let no_prune = vec![false; flock_table_path.len()];
    strip_toml_path_with_prune(orig_doc.as_table_mut(), flock_table_path, &no_prune);
    strip_toml_path_with_prune(prop_doc.as_table_mut(), flock_table_path, &prune_in_prop);

    // 1. Strict structural + key-order equivalence across the entire stripped document.
    if !toml_table_eq(orig_doc.as_table(), prop_doc.as_table()) {
        return Err(FlockError::InvalidRequest(format!(
            "zero-interference guard rejected TOML config write: non-flock structure or key order differs outside `{}`",
            flock_table_path.join(".")
        )));
    }

    // 2. Byte-exact formatting preservation on all unrelated top-level items & sibling tables.
    let parent_root_key = flock_table_path[0];
    for (k, orig_item) in orig_doc.as_table().iter() {
        if k == parent_root_key {
            if flock_table_path.len() >= 2
                && let (Some(TomlItem::Table(ot)), Some(TomlItem::Table(pt))) =
                    (Some(orig_item), prop_doc.as_table().get(k))
            {
                for (sk, orig_sub) in ot.iter() {
                    let prop_sub = pt.get(sk);
                    if prop_sub.map(|i| i.to_string()) != Some(orig_sub.to_string()) {
                        return Err(FlockError::InvalidRequest(format!(
                            "zero-interference guard rejected TOML write: unrelated sibling `{k}.{sk}` formatting changed"
                        )));
                    }
                }
            }
            continue;
        }
        let prop_item = prop_doc.as_table().get(k);
        if prop_item.map(|i| i.to_string()) != Some(orig_item.to_string()) {
            return Err(FlockError::InvalidRequest(format!(
                "zero-interference guard rejected TOML write: unrelated section `{k}` formatting or comments changed"
            )));
        }
    }

    // 3. All comment lines outside the Flock table must be preserved in order.
    let orig_stripped_text = orig_doc.to_string();
    let prop_stripped_text = prop_doc.to_string();
    if extract_comment_lines(&orig_stripped_text) != extract_comment_lines(&prop_stripped_text) {
        return Err(FlockError::InvalidRequest(
            "zero-interference guard rejected TOML write: comments outside Flock table were modified or stripped"
                .to_string(),
        ));
    }

    Ok(())
}

/// Produces the proposed TOML config bytes with ONLY `flock_table_path` inserted/updated using
/// `toml_edit` (preserving comments, whitespace, key order, and unrelated tables byte-faithfully),
/// and validates through [`verify_toml_zero_interference`] before returning.
pub fn build_patched_toml_bytes(
    original_bytes: &[u8],
    flock_table_path: &[&str],
    entries: &[(&str, String)],
) -> Result<Vec<u8>> {
    if flock_table_path.is_empty() {
        return Err(FlockError::InvalidRequest(
            "flock_table_path must not be empty".to_string(),
        ));
    }

    let orig_str = std::str::from_utf8(original_bytes)
        .map_err(|e| FlockError::InvalidRequest(format!("non-UTF-8 TOML config: {e}")))?;
    let mut doc = parse_toml_doc(original_bytes, "existing TOML config")?;

    // Check idempotency: if the target table already has the exact desired key-values, return untouched.
    if let Some(TomlItem::Table(existing)) = toml_get_item(doc.as_table(), flock_table_path)
        && existing.len() == entries.len()
        && entries
            .iter()
            .all(|(k, v)| existing.get(k).and_then(|i| i.as_str()) == Some(v.as_str()))
    {
        return Ok(original_bytes.to_vec());
    }

    let mut cur_table = doc.as_table_mut();
    for &seg in &flock_table_path[..flock_table_path.len() - 1] {
        if !cur_table.contains_key(seg) {
            let mut parent_tbl = TomlTable::new();
            parent_tbl.set_implicit(true);
            cur_table.insert(seg, TomlItem::Table(parent_tbl));
        }
        match cur_table.get_mut(seg) {
            Some(TomlItem::Table(t)) => cur_table = t,
            _ => {
                return Err(FlockError::InvalidRequest(format!(
                    "TOML key `{seg}` exists but is not a table; refusing to overwrite"
                )));
            }
        }
    }

    let leaf = flock_table_path[flock_table_path.len() - 1];
    let mut flock_tbl = TomlTable::new();
    let is_fresh_doc = orig_str.trim().is_empty();
    if is_fresh_doc {
        flock_tbl.decor_mut().set_prefix("");
    } else if !orig_str.ends_with('\n') {
        flock_tbl.decor_mut().set_prefix("\n\n");
    } else if !orig_str.ends_with("\n\n") {
        flock_tbl.decor_mut().set_prefix("\n");
    }
    for (k, v) in entries {
        flock_tbl.insert(k, toml_edit::value(v.as_str()));
    }

    // If the leaf table already existed, update its fields in place so its position & decor stay intact.
    if let Some(TomlItem::Table(existing)) = cur_table.get_mut(leaf) {
        let existing_keys: Vec<String> = existing.iter().map(|(k, _)| k.to_string()).collect();
        for old_k in existing_keys {
            if !entries.iter().any(|(k, _)| *k == old_k) {
                existing.remove(&old_k);
            }
        }
        for (k, v) in entries {
            existing.insert(k, toml_edit::value(v.as_str()));
        }
    } else {
        cur_table.insert(leaf, TomlItem::Table(flock_tbl));
    }

    let mut proposed_str = doc.to_string();
    if !proposed_str.is_empty() && !proposed_str.ends_with('\n') {
        proposed_str.push('\n');
    }
    let proposed = proposed_str.into_bytes();

    verify_toml_zero_interference(original_bytes, &proposed, flock_table_path)?;
    Ok(proposed)
}

/// Strips ONLY `flock_table_path` from `current_bytes` using `toml_edit`, returning
/// `(restored_bytes, is_empty_doc)`. Validates zero interference before returning.
pub fn build_unpatched_toml_bytes(
    current_bytes: &[u8],
    flock_table_path: &[&str],
    prune_empty_parent: bool,
) -> Result<(Vec<u8>, bool)> {
    if flock_table_path.is_empty() {
        return Err(FlockError::InvalidRequest(
            "flock_table_path must not be empty".to_string(),
        ));
    }

    let mut doc = parse_toml_doc(current_bytes, "current TOML config")?;
    if toml_get_item(doc.as_table(), flock_table_path).is_none() {
        let is_empty = doc.as_table().is_empty() && doc.to_string().trim().is_empty();
        return Ok((current_bytes.to_vec(), is_empty));
    }

    let mut prune_mask = vec![prune_empty_parent; flock_table_path.len()];
    if let Some(last) = prune_mask.last_mut() {
        *last = false;
    }
    strip_toml_path_with_prune(doc.as_table_mut(), flock_table_path, &prune_mask);

    let is_empty = doc.as_table().is_empty() && doc.to_string().trim().is_empty();
    let restored = doc.to_string().into_bytes();

    verify_toml_zero_interference(&restored, current_bytes, flock_table_path)?;
    Ok((restored, is_empty))
}
