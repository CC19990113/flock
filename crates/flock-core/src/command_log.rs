use crate::{
    daemon_log_path, flock_home, read_admin_token, read_auth_token, DaemonLogsResponse, Result,
};
use std::path::Path;

pub const COMMAND_LOG_MAX_OUTPUT_BYTES: usize = 8 * 1024;
pub const COMMAND_LOG_RETENTION_DAYS: u32 = 3;
pub const COMMAND_LOG_HOOK_RETENTION_HOURS: u64 = 24;
pub const COMMAND_LOG_MAX_CLI_ENTRIES: usize = 2000;
pub const COMMAND_LOG_MAX_HOOK_ENTRIES: usize = 300;

/// Truncates `s` on a UTF-8 char boundary so the returned string fits comfortably
/// and appends `"\n...[truncated]"` when truncation occurs.
pub fn truncate_utf8_bytes(s: &str, max_bytes: usize) -> String {
    if s.len() <= max_bytes {
        return s.to_string();
    }
    const SUFFIX: &str = "\n...[truncated]";
    if max_bytes <= SUFFIX.len() {
        let mut end = max_bytes.min(s.len());
        while end > 0 && !s.is_char_boundary(end) {
            end -= 1;
        }
        return s[..end].to_string();
    }
    let budget = max_bytes - SUFFIX.len();
    let mut end = budget.min(s.len());
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    let mut out = String::with_capacity(end + SUFFIX.len());
    out.push_str(&s[..end]);
    out.push_str(SUFFIX);
    out
}

/// Redacts Bearer tokens, `token=` query params, and live Flock auth/admin tokens
/// from command lines, outputs, and errors before writing to `logs.db`.
pub fn redact_secrets(input: &str) -> String {
    if input.is_empty() {
        return String::new();
    }
    let mut out = redact_bearer_tokens(input);
    out = redact_token_query_params(&out);

    let home = flock_home();
    for tok in [read_admin_token(&home), read_auth_token(&home)]
        .into_iter()
        .flatten()
    {
        if tok.len() >= 16 {
            out = out.replace(&tok, "***REDACTED***");
        }
    }
    out
}

fn redact_bearer_tokens(input: &str) -> String {
    let lower = input.to_ascii_lowercase();
    let mut out = String::with_capacity(input.len());
    let mut cursor = 0;

    while let Some(rel_idx) = lower[cursor..].find("bearer ") {
        let start = cursor + rel_idx;
        let prefix_end = start + "bearer ".len();
        out.push_str(&input[cursor..prefix_end]);

        let rest = &input[prefix_end..];
        let tok_len = rest
            .find(|c: char| c.is_whitespace() || matches!(c, '"' | '\'' | ',' | ';' | ')'))
            .unwrap_or(rest.len());
        if tok_len > 0 {
            out.push_str("***REDACTED***");
            cursor = prefix_end + tok_len;
        } else {
            cursor = prefix_end;
        }
    }
    out.push_str(&input[cursor..]);
    out
}

fn redact_token_query_params(input: &str) -> String {
    let lower = input.to_ascii_lowercase();
    let mut out = String::with_capacity(input.len());
    let mut cursor = 0;

    while let Some(rel_idx) = lower[cursor..].find("token=") {
        let start = cursor + rel_idx;
        // Avoid altering identifiers like `max_token=` or `next_token=`.
        let prev_ok = start == 0
            || matches!(
                input[..start].chars().next_back(),
                Some('?' | '&' | ' ' | '"' | '\'')
            );
        let prefix_end = start + "token=".len();
        if !prev_ok {
            out.push_str(&input[cursor..prefix_end]);
            cursor = prefix_end;
            continue;
        }
        out.push_str(&input[cursor..prefix_end]);
        let rest = &input[prefix_end..];
        let tok_len = rest
            .find(|c: char| c.is_whitespace() || matches!(c, '&' | '"' | '\'' | '#' | ')'))
            .unwrap_or(rest.len());
        if tok_len > 0 {
            out.push_str("***REDACTED***");
            cursor = prefix_end + tok_len;
        } else {
            cursor = prefix_end;
        }
    }
    out.push_str(&input[cursor..]);
    out
}

/// Reads the trailing lines from `flockd.log` (or a custom log file path) with optional
/// case-insensitive substring filtering.
pub fn read_daemon_log_tail_at(
    path: &Path,
    max_lines: usize,
    query: Option<&str>,
) -> Result<DaemonLogsResponse> {
    let clamped = max_lines.clamp(1, 2000);
    let log_path = path.display().to_string();
    if !path.exists() {
        return Ok(DaemonLogsResponse {
            log_path,
            lines: Vec::new(),
            total_lines: 0,
        });
    }

    let bytes = std::fs::read(path)?;
    let text = String::from_utf8_lossy(&bytes);
    let needle = query
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| s.to_ascii_lowercase());

    let mut matched: Vec<String> = Vec::new();
    let mut total_lines = 0usize;
    for line in text.lines() {
        total_lines += 1;
        if let Some(ref q) = needle {
            if !line.to_ascii_lowercase().contains(q) {
                continue;
            }
        }
        matched.push(line.to_string());
    }

    let start = matched.len().saturating_sub(clamped);
    Ok(DaemonLogsResponse {
        log_path,
        lines: matched.split_off(start),
        total_lines,
    })
}

pub fn read_daemon_log_tail(max_lines: usize, query: Option<&str>) -> Result<DaemonLogsResponse> {
    read_daemon_log_tail_at(&daemon_log_path(), max_lines, query)
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn truncate_utf8_bytes_respects_cjk_boundaries() {
        let text = "你好世界hello";
        let truncated = truncate_utf8_bytes(text, 6);
        assert!(truncated.len() <= 6);
        assert!(std::str::from_utf8(truncated.as_bytes()).is_ok());

        let larger = "你好世界".repeat(20);
        let with_suffix = truncate_utf8_bytes(&larger, 40);
        assert!(with_suffix.len() <= 40);
        assert!(with_suffix.ends_with("\n...[truncated]"));
    }

    #[test]
    fn redact_secrets_masks_bearer_and_query_tokens() {
        let raw = "curl -H 'Authorization: Bearer secret_abc_123' 'http://127.0.0.1:47200/ws/ui?token=my_ws_token_456&foo=1'";
        let clean = redact_secrets(raw);
        assert!(!clean.contains("secret_abc_123"));
        assert!(!clean.contains("my_ws_token_456"));
        assert!(clean.contains("Bearer ***REDACTED***"));
        assert!(clean.contains("token=***REDACTED***&foo=1"));
    }

    #[test]
    fn read_daemon_log_tail_filters_and_slices() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("flockd.log");
        std::fs::write(
            &path,
            "2026-12-18 INFO boot\n2026-12-18 WARN slow\n2026-12-18 INFO ready\n2026-12-18 ERROR boom\n",
        )
        .unwrap();

        let tail = read_daemon_log_tail_at(&path, 2, None).unwrap();
        assert_eq!(tail.total_lines, 4);
        assert_eq!(
            tail.lines,
            vec![
                "2026-12-18 INFO ready".to_string(),
                "2026-12-18 ERROR boom".to_string()
            ]
        );

        let filtered = read_daemon_log_tail_at(&path, 10, Some("error")).unwrap();
        assert_eq!(filtered.total_lines, 4);
        assert_eq!(filtered.lines, vec!["2026-12-18 ERROR boom".to_string()]);
    }
}
