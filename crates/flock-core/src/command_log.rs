use crate::{
    daemon_log_path, flock_home, read_admin_token, read_auth_token, DaemonLogsResponse, Result,
};
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::SystemTime;

pub const COMMAND_LOG_MAX_OUTPUT_BYTES: usize = 8 * 1024;
pub const COMMAND_LOG_MAX_COMMAND_LINE_BYTES: usize = 4 * 1024;
pub const COMMAND_LOG_MAX_ARG_BYTES: usize = 1024;
pub const COMMAND_LOG_MAX_ARGV_TOTAL_BYTES: usize = 4 * 1024;
pub const COMMAND_LOG_MAX_META_BYTES: usize = 512;
pub const COMMAND_LOG_RETENTION_DAYS: u32 = 3;
pub const COMMAND_LOG_HOOK_RETENTION_HOURS: u64 = 24;
pub const COMMAND_LOG_MAX_CLI_ENTRIES: usize = 2000;
pub const COMMAND_LOG_MAX_HOOK_ENTRIES: usize = 300;
pub const DAEMON_LOG_MAX_TAIL_READ_BYTES: u64 = 2 * 1024 * 1024;

const SENSITIVE_FLAGS: &[&str] = &[
    "--csrf-token",
    "--token",
    "--api-key",
    "--apikey",
    "--secret",
    "--password",
];

const SENSITIVE_ASSIGN_KEYS: &[&str] = &[
    "access_token=",
    "refresh_token=",
    "id_token=",
    "csrf_token=",
    "csrf-token=",
    "api_key=",
    "apikey=",
    "auth_token=",
    "callback_token=",
    "issued_token=",
    "poll_secret=",
    "secret=",
    "password=",
    "token=",
];

const SENSITIVE_JSON_KEYS: &[&str] = &[
    "token",
    "csrf_token",
    "csrf-token",
    "access_token",
    "refresh_token",
    "id_token",
    "api_key",
    "apikey",
    "auth_token",
    "callback_token",
    "issued_token",
    "poll_secret",
    "secret",
    "password",
    "authorization",
];

struct CachedFileTokens {
    home: PathBuf,
    admin_mtime: Option<SystemTime>,
    auth_mtime: Option<SystemTime>,
    tokens: Vec<String>,
}

static FILE_TOKEN_CACHE: OnceLock<Mutex<Option<CachedFileTokens>>> = OnceLock::new();

fn cached_live_file_tokens(home: &Path) -> Vec<String> {
    let admin_path = home.join("admin.token");
    let auth_path = home.join("auth.token");
    let admin_mtime = std::fs::metadata(&admin_path).and_then(|m| m.modified()).ok();
    let auth_mtime = std::fs::metadata(&auth_path).and_then(|m| m.modified()).ok();

    let lock = FILE_TOKEN_CACHE.get_or_init(|| Mutex::new(None));
    if let Ok(mut guard) = lock.lock() {
        if let Some(ref cached) = *guard {
            if cached.home == home
                && cached.admin_mtime == admin_mtime
                && cached.auth_mtime == auth_mtime
            {
                return cached.tokens.clone();
            }
        }
        let tokens: Vec<String> = [read_admin_token(home), read_auth_token(home)]
            .into_iter()
            .flatten()
            .filter(|t| t.len() >= 16)
            .collect();
        *guard = Some(CachedFileTokens {
            home: home.to_path_buf(),
            admin_mtime,
            auth_mtime,
            tokens: tokens.clone(),
        });
        return tokens;
    }

    [read_admin_token(home), read_auth_token(home)]
        .into_iter()
        .flatten()
        .filter(|t| t.len() >= 16)
        .collect()
}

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

/// Redacts Bearer/Basic credentials, CLI secret flags, `token=` / OAuth query params,
/// JSON sensitive keys, and live Flock / Antigravity tokens from command lines, outputs,
/// and errors before writing to `logs.db`.
pub fn redact_secrets(input: &str) -> String {
    if input.is_empty() {
        return String::new();
    }
    let mut out = redact_auth_scheme(input, "bearer ");
    out = redact_auth_scheme(&out, "basic ");
    out = redact_cli_flags(&out);
    out = redact_key_assignments(&out);
    out = redact_json_secret_fields(&out);
    out = redact_prefixed_token(&out, "flk_fed_");
    out = redact_prefixed_token(&out, "flk_inv_");
    out = redact_prefixed_token(&out, "flock-invite://v1/");

    let home = flock_home();
    for tok in cached_live_file_tokens(&home) {
        out = out.replace(&tok, "***REDACTED***");
    }
    for env_key in [
        "FLOCK_ADMIN_TOKEN",
        "FLOCK_AUTH_TOKEN",
        "ANTIGRAVITY_CSRF_TOKEN",
    ] {
        if let Ok(tok) = std::env::var(env_key) {
            let trimmed = tok.trim();
            if trimmed.len() >= 8 {
                out = out.replace(trimmed, "***REDACTED***");
            }
        }
    }
    out
}

/// Sanitizes an argv slice: masks flag-value secret pairs (`--csrf-token <val>`,
/// `--token <val>`, sensitive `-H` headers), applies `redact_secrets`, and caps both
/// per-argument size (`COMMAND_LOG_MAX_ARG_BYTES`) and total serialized size
/// (`COMMAND_LOG_MAX_ARGV_TOTAL_BYTES`).
pub fn sanitize_argv(raw: &[String]) -> Vec<String> {
    let mut out = Vec::with_capacity(raw.len().min(64));
    let mut total_bytes = 0usize;
    let mut i = 0usize;

    while i < raw.len() {
        let arg = &raw[i];
        let lower = arg.to_ascii_lowercase();
        let mut push_pair_redacted = false;
        let sanitized: String;

        if SENSITIVE_FLAGS.iter().any(|f| lower == *f) {
            sanitized = arg.clone();
            push_pair_redacted = true;
        } else if let Some((flag, _)) = arg.split_once('=')
            && SENSITIVE_FLAGS
                .iter()
                .any(|f| flag.eq_ignore_ascii_case(f))
        {
            sanitized = format!("{flag}=***REDACTED***");
        } else if (arg == "-H" || lower == "--header") && i + 1 < raw.len() {
            let next_val = &raw[i + 1];
            let next_lower = next_val.to_ascii_lowercase();
            let header_sensitive = next_lower.starts_with("authorization:")
                || next_lower.starts_with("x-csrf")
                || next_lower.starts_with("x-api-key")
                || next_lower.contains("bearer ")
                || next_lower.contains("basic ");
            sanitized = arg.clone();
            if header_sensitive {
                let redacted_hdr = if let Some((k, _)) = next_val.split_once(':') {
                    format!("{k}: ***REDACTED***")
                } else {
                    "***REDACTED***".to_string()
                };
                if !push_bounded_arg(&mut out, &mut total_bytes, &sanitized)
                    || !push_bounded_arg(&mut out, &mut total_bytes, &redacted_hdr)
                {
                    break;
                }
                i += 2;
                continue;
            }
        } else {
            sanitized = redact_secrets(arg);
        }

        if !push_bounded_arg(&mut out, &mut total_bytes, &sanitized) {
            break;
        }
        i += 1;
        if push_pair_redacted && i < raw.len() {
            if !push_bounded_arg(&mut out, &mut total_bytes, "***REDACTED***") {
                break;
            }
            i += 1;
        }
    }

    out
}

fn push_bounded_arg(out: &mut Vec<String>, total_bytes: &mut usize, raw_arg: &str) -> bool {
    let capped = truncate_utf8_bytes(raw_arg, COMMAND_LOG_MAX_ARG_BYTES);
    let next_total = total_bytes.saturating_add(capped.len()).saturating_add(4);
    if !out.is_empty() && next_total > COMMAND_LOG_MAX_ARGV_TOTAL_BYTES {
        out.push("...[truncated]".to_string());
        return false;
    }
    *total_bytes = next_total;
    out.push(capped);
    true
}

fn redact_prefixed_token(input: &str, prefix: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut cursor = 0;
    while let Some(rel) = input[cursor..].find(prefix) {
        let start = cursor + rel;
        out.push_str(&input[cursor..start]);
        let rest = &input[start + prefix.len()..];
        let body_len = rest
            .find(|c: char| !c.is_ascii_alphanumeric() && c != '_' && c != '-')
            .unwrap_or(rest.len());
        if body_len >= 8 {
            out.push_str("***REDACTED***");
            cursor = start + prefix.len() + body_len;
        } else {
            out.push_str(prefix);
            cursor = start + prefix.len();
        }
    }
    out.push_str(&input[cursor..]);
    out
}

fn redact_auth_scheme(input: &str, scheme_lower_with_space: &str) -> String {
    let lower = input.to_ascii_lowercase();
    let mut out = String::with_capacity(input.len());
    let mut cursor = 0;

    while let Some(rel_idx) = lower[cursor..].find(scheme_lower_with_space) {
        let start = cursor + rel_idx;
        let prefix_end = start + scheme_lower_with_space.len();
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

fn redact_cli_flags(input: &str) -> String {
    let mut current = input.to_string();
    for flag in SENSITIVE_FLAGS {
        current = redact_single_cli_flag(&current, flag);
    }
    current
}

fn redact_single_cli_flag(input: &str, flag_lower: &str) -> String {
    let lower = input.to_ascii_lowercase();
    let mut out = String::with_capacity(input.len());
    let mut cursor = 0;

    while let Some(rel_idx) = lower[cursor..].find(flag_lower) {
        let start = cursor + rel_idx;
        let prev_ok = start == 0
            || matches!(
                input[..start].chars().next_back(),
                Some(' ' | '\t' | '\n' | '\r' | '"' | '\'' | '(' | '[')
            );
        let flag_end = start + flag_lower.len();
        if !prev_ok || flag_end >= input.len() {
            out.push_str(&input[cursor..flag_end]);
            cursor = flag_end;
            continue;
        }

        let after = &input[flag_end..];
        if let Some(rest_eq) = after.strip_prefix('=') {
            out.push_str(&input[cursor..flag_end + 1]);
            let (consumed, quote) = span_flag_value(rest_eq);
            if let Some(q) = quote {
                out.push(q);
                out.push_str("***REDACTED***");
                out.push(q);
            } else if consumed > 0 {
                out.push_str("***REDACTED***");
            }
            cursor = flag_end + 1 + consumed;
        } else if let Some(first_ws) = after.chars().next()
            && first_ws.is_whitespace()
        {
            let ws_len: usize = after
                .chars()
                .take_while(|c| *c == ' ' || *c == '\t')
                .map(char::len_utf8)
                .sum();
            if ws_len == 0 {
                out.push_str(&input[cursor..flag_end]);
                cursor = flag_end;
                continue;
            }
            let val_start = flag_end + ws_len;
            let rest_val = &input[val_start..];
            if rest_val.starts_with("--") {
                out.push_str(&input[cursor..val_start]);
                cursor = val_start;
                continue;
            }
            out.push_str(&input[cursor..val_start]);
            let (consumed, quote) = span_flag_value(rest_val);
            if let Some(q) = quote {
                out.push(q);
                out.push_str("***REDACTED***");
                out.push(q);
            } else if consumed > 0 {
                out.push_str("***REDACTED***");
            }
            cursor = val_start + consumed;
        } else {
            out.push_str(&input[cursor..flag_end]);
            cursor = flag_end;
        }
    }
    out.push_str(&input[cursor..]);
    out
}

fn span_flag_value(rest: &str) -> (usize, Option<char>) {
    let mut chars = rest.char_indices();
    let Some((_, first)) = chars.next() else {
        return (0, None);
    };
    if first == '"' || first == '\'' {
        let mut escaped = false;
        for (idx, ch) in chars {
            if escaped {
                escaped = false;
                continue;
            }
            if ch == '\\' {
                escaped = true;
                continue;
            }
            if ch == first {
                return (idx + ch.len_utf8(), Some(first));
            }
        }
        return (rest.len(), None);
    }
    let len = rest
        .find(|c: char| c.is_whitespace() || matches!(c, '"' | '\'' | ',' | ';' | ')'))
        .unwrap_or(rest.len());
    (len, None)
}

fn redact_key_assignments(input: &str) -> String {
    let mut current = input.to_string();
    for key_eq in SENSITIVE_ASSIGN_KEYS {
        current = redact_single_key_assignment(&current, key_eq);
    }
    current
}

fn redact_single_key_assignment(input: &str, key_eq_lower: &str) -> String {
    let lower = input.to_ascii_lowercase();
    let mut out = String::with_capacity(input.len());
    let mut cursor = 0;

    while let Some(rel_idx) = lower[cursor..].find(key_eq_lower) {
        let start = cursor + rel_idx;
        let prev_ok = start == 0
            || matches!(
                input[..start].chars().next_back(),
                Some('?' | '&' | ' ' | '\t' | '\n' | '"' | '\'' | ';' | ',' | '(')
            );
        let prefix_end = start + key_eq_lower.len();
        if !prev_ok {
            out.push_str(&input[cursor..prefix_end]);
            cursor = prefix_end;
            continue;
        }
        out.push_str(&input[cursor..prefix_end]);
        let rest = &input[prefix_end..];
        let tok_len = rest
            .find(|c: char| {
                c.is_whitespace() || matches!(c, '&' | '"' | '\'' | '#' | ')' | ';' | ',')
            })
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

fn redact_json_secret_fields(input: &str) -> String {
    if !input.contains('"') || !input.contains(':') {
        return input.to_string();
    }
    let bytes = input.as_bytes();
    let mut out = String::with_capacity(input.len());
    let mut cursor = 0usize;

    while let Some(rel_q) = input[cursor..].find('"') {
        let key_open = cursor + rel_q;
        let after_open = key_open + 1;
        let Some(rel_close) = input[after_open..].find('"') else {
            break;
        };
        let key_close = after_open + rel_close;
        let key = &input[after_open..key_close];
        if !SENSITIVE_JSON_KEYS
            .iter()
            .any(|k| key.eq_ignore_ascii_case(k))
        {
            out.push_str(&input[cursor..key_close + 1]);
            cursor = key_close + 1;
            continue;
        }

        let mut p = key_close + 1;
        while p < bytes.len() && bytes[p].is_ascii_whitespace() {
            p += 1;
        }
        if p >= bytes.len() || bytes[p] != b':' {
            out.push_str(&input[cursor..key_close + 1]);
            cursor = key_close + 1;
            continue;
        }
        p += 1;
        while p < bytes.len() && bytes[p].is_ascii_whitespace() {
            p += 1;
        }
        if p >= bytes.len() || bytes[p] != b'"' {
            out.push_str(&input[cursor..p]);
            cursor = p;
            continue;
        }
        let val_open = p + 1;
        let mut q = val_open;
        let mut escaped = false;
        while q < bytes.len() {
            if escaped {
                escaped = false;
                q += 1;
                continue;
            }
            if bytes[q] == b'\\' {
                escaped = true;
                q += 1;
                continue;
            }
            if bytes[q] == b'"' {
                break;
            }
            q += 1;
        }
        if q >= bytes.len() {
            break;
        }
        out.push_str(&input[cursor..val_open]);
        if q > val_open {
            out.push_str("***REDACTED***");
        }
        out.push('"');
        cursor = q + 1;
    }

    out.push_str(&input[cursor..]);
    out
}

/// Reads the trailing lines from `flockd.log` (or a custom log file path) with optional
/// case-insensitive substring filtering. Uses a tail read window (`DAEMON_LOG_MAX_TAIL_READ_BYTES`)
/// so large rotated log files never get read completely into memory.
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
            matched_lines: 0,
            truncated: false,
        });
    }

    let mut file = std::fs::File::open(path)?;
    let file_len = file.metadata()?.len();
    let (bytes, truncated) = if file_len > DAEMON_LOG_MAX_TAIL_READ_BYTES {
        let offset = file_len - DAEMON_LOG_MAX_TAIL_READ_BYTES;
        file.seek(SeekFrom::Start(offset))?;
        let mut buf = Vec::with_capacity(DAEMON_LOG_MAX_TAIL_READ_BYTES as usize + 64);
        file.read_to_end(&mut buf)?;
        // Drop the leading partial line so UTF-8/line boundaries stay clean.
        if let Some(pos) = buf.iter().position(|&b| b == b'\n') {
            buf.drain(..=pos);
        }
        (buf, true)
    } else {
        let mut buf = Vec::with_capacity(file_len as usize);
        file.read_to_end(&mut buf)?;
        (buf, false)
    };

    let text = String::from_utf8_lossy(&bytes);
    let needle = query
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| s.to_lowercase());

    let mut matched: Vec<String> = Vec::new();
    let mut total_lines = 0usize;
    for line in text.lines() {
        total_lines += 1;
        if let Some(ref q) = needle {
            if !line.to_lowercase().contains(q) {
                continue;
            }
        }
        matched.push(line.to_string());
    }

    let matched_lines = matched.len();
    let start = matched.len().saturating_sub(clamped);
    Ok(DaemonLogsResponse {
        log_path,
        lines: matched.split_off(start),
        total_lines,
        matched_lines,
        truncated,
    })
}

pub fn read_daemon_log_tail(max_lines: usize, query: Option<&str>) -> Result<DaemonLogsResponse> {
    read_daemon_log_tail_at(&daemon_log_path(), max_lines, query)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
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
    fn federation_invite_psks_are_redacted_in_output_and_argv() {
        let code = "flock-invite://v1/SYNTHETIC_ABC-xyz";
        let output = redact_secrets(&format!("{code} flk_inv_SYNTHETIC_SECRET"));
        assert!(!output.contains("SYNTHETIC"));
        assert_eq!(sanitize_argv(&[code.into()]), vec!["***REDACTED***"]);
    }

    #[test]
    fn redact_secrets_masks_bearer_basic_flags_query_and_json_keys() {
        let raw = concat!(
            "curl -H 'Authorization: Bearer secret_abc_123' ",
            "-H 'Authorization: Basic dXNlcjpwYXNz' ",
            "flock agy register-env --csrf-token csrf_val_999 --token=tok_eq_888 ",
            "'http://127.0.0.1:47200/ws/ui?token=my_ws_token_456&access_token=acc_777&max_tokens=100' ",
            r#"{"api_key":""#,
            "sk",
            "-live-secret",
            r#"","password":"hunter2","safe":"ok"}"#
        );
        let clean = redact_secrets(raw);
        for leaked in [
            "secret_abc_123",
            "dXNlcjpwYXNz",
            "csrf_val_999",
            "tok_eq_888",
            "my_ws_token_456",
            "acc_777",
            concat!("sk", "-live-secret"),
            "hunter2",
        ] {
            assert!(!clean.contains(leaked), "leaked secret {leaked} in {clean}");
        }
        assert!(clean.contains("Bearer ***REDACTED***"));
        assert!(clean.contains("Basic ***REDACTED***"));
        assert!(clean.contains("--csrf-token ***REDACTED***"));
        assert!(clean.contains("--token=***REDACTED***"));
        assert!(clean.contains("token=***REDACTED***"));
        assert!(clean.contains("access_token=***REDACTED***"));
        assert!(clean.contains("max_tokens=100"));
        assert!(clean.contains(r#""api_key":"***REDACTED***""#));
        assert!(clean.contains(r#""safe":"ok""#));
    }

    #[test]
    fn sanitize_argv_redacts_flag_pairs_headers_and_caps_total_bytes() {
        let mut args = vec![
            "agy".to_string(),
            "register-env".to_string(),
            "--csrf-token".to_string(),
            "secret-csrf-token-value".to_string(),
            "-H".to_string(),
            "Authorization: Bearer top-secret-jwt".to_string(),
            "x".repeat(5000),
        ];
        for i in 0..6 {
            args.push(format!("{i}:{}", "y".repeat(900)));
        }
        args.push("tail-dropped".to_string());
        let clean = sanitize_argv(&args);
        assert_eq!(clean[0], "agy");
        assert_eq!(clean[1], "register-env");
        assert_eq!(clean[2], "--csrf-token");
        assert_eq!(clean[3], "***REDACTED***");
        assert_eq!(clean[4], "-H");
        assert_eq!(clean[5], "Authorization: ***REDACTED***");
        assert!(clean[6].len() <= COMMAND_LOG_MAX_ARG_BYTES);
        assert!(clean.iter().any(|s| s == "...[truncated]"));
        assert!(!clean.iter().any(|s| s.contains("secret-csrf-token-value")));
        assert!(!clean.iter().any(|s| s.contains("top-secret-jwt")));
        assert!(!clean.iter().any(|s| s == "tail-dropped"));
    }

    #[test]
    fn read_daemon_log_tail_filters_unicode_and_seeks_large_files() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("flockd.log");
        std::fs::write(
            &path,
            "2026-12-18 INFO boot\n2026-12-18 WARN slow\n2026-12-18 INFO Журнал ok\n2026-12-18 ERROR boom\n",
        )
        .unwrap();

        let tail = read_daemon_log_tail_at(&path, 2, None).unwrap();
        assert_eq!(tail.total_lines, 4);
        assert_eq!(tail.matched_lines, 4);
        assert!(!tail.truncated);
        assert_eq!(
            tail.lines,
            vec![
                "2026-12-18 INFO Журнал ok".to_string(),
                "2026-12-18 ERROR boom".to_string()
            ]
        );

        let filtered = read_daemon_log_tail_at(&path, 10, Some("журнал")).unwrap();
        assert_eq!(filtered.total_lines, 4);
        assert_eq!(filtered.matched_lines, 1);
        assert_eq!(
            filtered.lines,
            vec!["2026-12-18 INFO Журнал ok".to_string()]
        );

        // Large file (> 2 MiB) seeks tail cleanly instead of full read.
        let large_path = dir.path().join("large.log");
        {
            let mut f = std::fs::File::create(&large_path).unwrap();
            let line = format!("2026-12-18 INFO {}\n", "a".repeat(200));
            for _ in 0..12_000 {
                f.write_all(line.as_bytes()).unwrap();
            }
            f.write_all(b"2026-12-18 INFO FINAL_MARKER\n").unwrap();
        }
        let large_tail = read_daemon_log_tail_at(&large_path, 5, None).unwrap();
        assert!(large_tail.truncated);
        assert_eq!(large_tail.lines.last().unwrap(), "2026-12-18 INFO FINAL_MARKER");
    }
}
