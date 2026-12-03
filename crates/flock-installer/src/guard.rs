use flock_core::{FlockError, Result};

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

/// Strips the `# >>> flock-managed >>> ... # <<< flock-managed <<<` section from `bytes`,
/// preserving every byte outside the fence untouched.
pub fn strip_flock_block_bytes(bytes: &[u8]) -> Result<Vec<u8>> {
    let mut out = Vec::with_capacity(bytes.len());
    let mut in_block = false;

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
            out.extend_from_slice(line);
        } else {
            if trimmed == FLOCK_BLOCK_START.as_bytes() {
                return Err(FlockError::InvalidRequest(
                    "nested `# >>> flock-managed >>>` marker found".to_string(),
                ));
            }
            if trimmed == FLOCK_BLOCK_END.as_bytes() {
                in_block = false;
            }
        }
    }

    if in_block {
        return Err(FlockError::InvalidRequest(
            "unclosed `# >>> flock-managed >>>` block in cordis.patch.yml".to_string(),
        ));
    }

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
    let mut restored = strip_flock_block_bytes(current_bytes)?;
    if had_trailing_newline == Some(false) && restored.ends_with(b"\n") {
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
