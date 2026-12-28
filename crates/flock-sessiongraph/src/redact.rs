//! Deterministic pure-Rust redaction for secrets and credentials.
//!
//! Zero external dependencies. Redacts:
//! - PEM private key blocks (`[REDACTED:pem_key]`)
//! - URL credentials `://user:pass@` (`[REDACTED:url_creds]`)
//! - `Authorization: Bearer ...` (`[REDACTED:bearer]`)
//! - Provider API keys & tokens (`sk-ant-...`, `sk-...`, `AIza...`, `ghp_...`, `gho_...`,
//!   `github_pat_...`, `xoxb-...`, `AKIA...`)
//! - `.env`-style secret assignments (`KEY=[REDACTED:env_secret]`)

use std::borrow::Cow;

use serde_json::Value;

const PEM_BEGIN_MARKER: &str = "-----BEGIN ";
const PEM_PRIVATE_KEY_LABEL: &str = "PRIVATE KEY-----";
const PEM_END_PREFIX: &str = "-----END ";
const MAX_PRIVATE_TAGS: usize = 100;
const PRIVATE_OPEN_BYTES: &[u8] = b"<private>";
const PRIVATE_CLOSE_BYTES: &[u8] = b"</private>";

/// Non-secret metadata describing a redacted/flagged span detected by [`scan_for_secrets`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SecretFinding {
    pub kind: &'static str,
    pub byte_start: usize,
    pub byte_end: usize,
    pub len: usize,
}

/// Redact secrets and `<private>` blocks in `input`, returning a borrowed slice when unchanged.
pub fn redact_text(input: &str) -> Cow<'_, str> {
    if !may_contain_secret(input) {
        return Cow::Borrowed(input);
    }

    let step0 = strip_private_tags(input);
    let step1 = redact_pem_blocks(&step0);
    let step2 = redact_url_creds(&step1);
    let step3 = redact_bearer_headers(&step2);
    let step4 = redact_env_assignments(&step3);
    let step5 = redact_known_tokens(&step4);

    if step5 == input {
        Cow::Borrowed(input)
    } else {
        Cow::Owned(step5.into_owned())
    }
}

/// Convenience wrapper returning an owned redacted `String`.
pub fn redact_owned(input: &str) -> String {
    redact_text(input).into_owned()
}

/// Recursively redact a JSON value in place (strings and sensitive object keys).
pub fn redact_json_value(value: &mut Value) {
    match value {
        Value::String(s) => {
            if let Cow::Owned(redacted) = redact_text(s) {
                *s = redacted;
            }
        }
        Value::Array(items) => {
            for item in items {
                redact_json_value(item);
            }
        }
        Value::Object(map) => {
            for (key, val) in map.iter_mut() {
                if is_sensitive_json_key(key) {
                    if let Value::String(s) = val {
                        if is_redactable_json_secret_value(s) {
                            *s = "[REDACTED:json_secret]".to_string();
                            continue;
                        }
                    }
                }
                redact_json_value(val);
            }
        }
        _ => {}
    }
}

/// Scan `input` for private tags or credential-like spans without returning plaintext values.
pub fn scan_for_secrets(input: &str) -> Vec<SecretFinding> {
    if !may_contain_secret(input) {
        return Vec::new();
    }

    let mut findings = Vec::new();
    let lower = input.to_ascii_lowercase();
    let lbytes = lower.as_bytes();
    let mut cursor = 0usize;
    let mut count = 0usize;

    while cursor < lbytes.len() && count < MAX_PRIVATE_TAGS {
        let Some(rel_open) = find_subslice(&lbytes[cursor..], PRIVATE_OPEN_BYTES) else {
            break;
        };
        let open_start = cursor + rel_open;
        let body_start = open_start + PRIVATE_OPEN_BYTES.len();
        let end = find_subslice(&lbytes[body_start..], PRIVATE_CLOSE_BYTES)
            .map(|rel| body_start + rel + PRIVATE_CLOSE_BYTES.len())
            .unwrap_or(lbytes.len());
        findings.push(SecretFinding {
            kind: "private_tag",
            byte_start: open_start,
            byte_end: end,
            len: end.saturating_sub(open_start),
        });
        cursor = end;
        count += 1;
    }

    // Record spans redacted by redact_text without exposing original text.
    let mut scan_cursor = 0usize;
    while scan_cursor < lbytes.len() {
        let Some(rel) = find_subslice(&lbytes[scan_cursor..], b"bearer ") else {
            break;
        };
        let pos = scan_cursor + rel;
        let prefix_start = pos.saturating_sub(32);
        let prefix_bytes = &lbytes[prefix_start..pos];
        if is_bearer_auth_prefix(prefix_bytes) {
            let token_start = pos + b"bearer ".len();
            let mut token_end = token_start;
            let bytes = input.as_bytes();
            while token_end < bytes.len() && is_bearer_token_char(bytes[token_end]) {
                token_end += 1;
            }
            let token = &input[token_start..token_end];
            if token.len() >= 8
                && !token.starts_with("[REDACTED:")
                && !token.starts_with('$')
                && !token.starts_with('<')
            {
                findings.push(SecretFinding {
                    kind: "bearer",
                    byte_start: token_start,
                    byte_end: token_end,
                    len: token_end - token_start,
                });
            }
            scan_cursor = token_end;
        } else {
            scan_cursor = pos + b"bearer ".len();
        }
    }

    // Flag env-style assignments by key/span metadata only.
    let mut line_offset = 0usize;
    for segment in input.split_inclusive('\n') {
        let line = segment.strip_suffix('\n').unwrap_or(segment);
        let trimmed = line.trim_start();
        if !trimmed.starts_with('#') && !trimmed.starts_with("//") {
            let bytes = line.as_bytes();
            let mut eq_cursor = 0usize;
            while let Some(rel_eq) = line[eq_cursor..].find('=') {
                let eq = eq_cursor + rel_eq;
                let mut key_start = eq;
                while key_start > eq_cursor && is_env_key_char(bytes[key_start - 1]) {
                    key_start -= 1;
                }
                let key = &line[key_start..eq];
                let key_ok = is_secret_env_key(key)
                    && (key_start == 0
                        || matches!(
                            bytes[key_start - 1],
                            b' ' | b'\t'
                                | b';'
                                | b','
                                | b'('
                                | b'{'
                                | b'['
                                | b'"'
                                | b'\''
                                | b'&'
                                | b'|'
                        ));
                if !key_ok {
                    eq_cursor = eq + 1;
                    continue;
                }
                let val_start = eq + 1;
                if val_start >= bytes.len() {
                    break;
                }
                let (quote_char, inner_start) = match bytes[val_start] {
                    b'"' => (Some(b'"'), val_start + 1),
                    b'\'' => (Some(b'\''), val_start + 1),
                    _ => (None, val_start),
                };
                let inner_end = match quote_char {
                    Some(q) => {
                        let mut i = inner_start;
                        while i < bytes.len() && bytes[i] != q {
                            if bytes[i] == b'\\' && i + 1 < bytes.len() {
                                i += 2;
                            } else {
                                i += 1;
                            }
                        }
                        i
                    }
                    None => {
                        let mut i = inner_start;
                        while i < bytes.len()
                            && !matches!(
                                bytes[i],
                                b' ' | b'\t'
                                    | b'\r'
                                    | b';'
                                    | b','
                                    | b')'
                                    | b'}'
                                    | b']'
                                    | b'&'
                                    | b'|'
                            )
                        {
                            i += 1;
                        }
                        i
                    }
                };
                let val = &line[inner_start..inner_end];
                if is_redactable_env_value(val, quote_char.is_some()) {
                    findings.push(SecretFinding {
                        kind: "env_secret",
                        byte_start: line_offset + inner_start,
                        byte_end: line_offset + inner_end,
                        len: inner_end - inner_start,
                    });
                }
                eq_cursor = inner_end;
            }
        }
        line_offset += segment.len();
    }

    // Known token prefixes (metadata only, no plaintext).
    let bytes = input.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        let matched =
            match_known_token(&input[i..], i == 0 || !is_token_boundary_char(bytes[i - 1]));
        if let Some((token_len, label)) = matched {
            findings.push(SecretFinding {
                kind: label,
                byte_start: i,
                byte_end: i + token_len,
                len: token_len,
            });
            i += token_len;
        } else {
            let ch = input[i..].chars().next().expect("valid utf8 boundary");
            i += ch.len_utf8();
        }
    }

    // PEM block headers.
    let mut pem_cursor = 0usize;
    while let Some(rel_start) = input[pem_cursor..].find(PEM_BEGIN_MARKER) {
        let start = pem_cursor + rel_start;
        let header_search = &input[start..];
        let header_end = header_search
            .get(PEM_BEGIN_MARKER.len()..)
            .and_then(|after_begin| {
                let label_end = after_begin.find("-----")?;
                let label = &after_begin[..label_end + 5];
                if label.to_ascii_uppercase().ends_with(PEM_PRIVATE_KEY_LABEL) {
                    Some(PEM_BEGIN_MARKER.len() + label_end + 5)
                } else {
                    None
                }
            });
        if let Some(header_end_rel) = header_end {
            let body_start = start + header_end_rel;
            let end = input[body_start..]
                .find(PEM_END_PREFIX)
                .map(|end_rel| {
                    let end_marker_start = body_start + end_rel;
                    let after_end_prefix = &input[end_marker_start + PEM_END_PREFIX.len()..];
                    after_end_prefix
                        .find("-----")
                        .map(|close_rel| end_marker_start + PEM_END_PREFIX.len() + close_rel + 5)
                        .unwrap_or(input.len())
                })
                .unwrap_or(input.len());
            findings.push(SecretFinding {
                kind: "pem_key",
                byte_start: start,
                byte_end: end,
                len: end.saturating_sub(start),
            });
            pem_cursor = end;
        } else {
            pem_cursor = start + PEM_BEGIN_MARKER.len();
        }
    }

    findings.sort_by_key(|f| (f.byte_start, f.byte_end));
    findings
}

fn is_sensitive_json_key(key: &str) -> bool {
    let lower = key.to_ascii_lowercase();
    matches!(
        lower.as_str(),
        "api_key"
            | "apikey"
            | "access_token"
            | "refresh_token"
            | "auth_token"
            | "client_secret"
            | "private_key"
            | "secret"
            | "password"
            | "passwd"
            | "authorization"
            | "cookie"
            | "set-cookie"
            | "webhook_secret"
            | "signing_secret"
            | "session_secret"
            | "jwt_secret"
            | "bot_token"
            | "api_token"
    )
}

fn strip_private_tags(input: &str) -> Cow<'_, str> {
    let lower = input.to_ascii_lowercase();
    if find_subslice(lower.as_bytes(), PRIVATE_OPEN_BYTES).is_none() {
        return Cow::Borrowed(input);
    }

    let lbytes = lower.as_bytes();
    let mut out = String::with_capacity(input.len());
    let mut cursor = 0usize;
    let mut stripped = 0usize;
    let mut changed = false;

    while cursor < lbytes.len() && stripped < MAX_PRIVATE_TAGS {
        let Some(rel_open) = find_subslice(&lbytes[cursor..], PRIVATE_OPEN_BYTES) else {
            break;
        };
        let open_start = cursor + rel_open;
        let body_start = open_start + PRIVATE_OPEN_BYTES.len();
        let next_cursor = find_subslice(&lbytes[body_start..], PRIVATE_CLOSE_BYTES)
            .map(|rel_close| body_start + rel_close + PRIVATE_CLOSE_BYTES.len())
            .unwrap_or(lbytes.len());

        out.push_str(&input[cursor..open_start]);
        out.push_str("[REDACTED:private]");
        cursor = next_cursor;
        stripped += 1;
        changed = true;
    }

    if !changed {
        return Cow::Borrowed(input);
    }
    out.push_str(&input[cursor..]);
    Cow::Owned(out)
}

fn is_bearer_auth_prefix(prefix_bytes: &[u8]) -> bool {
    if find_subslice(prefix_bytes, b"authorization").is_some() {
        return true;
    }
    let mut end = prefix_bytes.len();
    while end > 0 && prefix_bytes[end - 1].is_ascii_whitespace() {
        end -= 1;
    }
    end > 0 && matches!(prefix_bytes[end - 1], b':' | b'=')
}

fn may_contain_secret(input: &str) -> bool {
    if input.len() < 8 {
        return false;
    }
    let lower_private = input.len() >= PRIVATE_OPEN_BYTES.len()
        && input.as_bytes().windows(PRIVATE_OPEN_BYTES.len()).any(|w| {
            w.iter()
                .zip(PRIVATE_OPEN_BYTES)
                .all(|(a, b)| a.to_ascii_lowercase() == *b)
        });
    lower_private
        || input.contains("-----BEGIN ")
        || input.contains("://")
        || input.contains("sk-")
        || input.contains("AIza")
        || input.contains("ghp_")
        || input.contains("gho_")
        || input.contains("github_pat_")
        || input.contains("xoxb-")
        || input.contains("AKIA")
        || input.contains("Bearer ")
        || input.contains("bearer ")
        || input.contains("BEARER ")
        || input.contains('=')
        || (input.contains(':') && has_env_like_keyword_ascii(input))
}

fn has_env_like_keyword_ascii(s: &str) -> bool {
    let lower = s.to_ascii_lowercase();
    lower.contains("authorization")
        || lower.contains("api_key")
        || lower.contains("apikey")
        || lower.contains("secret")
        || lower.contains("password")
        || lower.contains("passwd")
        || lower.contains("private_key")
        || lower.contains("access_key")
        || lower.contains("auth_token")
}

fn redact_pem_blocks(input: &str) -> Cow<'_, str> {
    if !input.contains(PEM_BEGIN_MARKER) {
        return Cow::Borrowed(input);
    }

    let mut out = String::with_capacity(input.len());
    let mut cursor = 0usize;
    let mut changed = false;

    while let Some(rel_start) = input[cursor..].find(PEM_BEGIN_MARKER) {
        let start = cursor + rel_start;
        let header_search = &input[start..];
        let Some(header_end_rel) = header_search.find("-----").and_then(|_| {
            // Find end of the opening header line.
            let after_begin = &header_search[PEM_BEGIN_MARKER.len()..];
            let label_end = after_begin.find("-----")?;
            let label = &after_begin[..label_end + 5];
            if label.to_ascii_uppercase().ends_with(PEM_PRIVATE_KEY_LABEL) {
                Some(PEM_BEGIN_MARKER.len() + label_end + 5)
            } else {
                None
            }
        }) else {
            let next = start + PEM_BEGIN_MARKER.len();
            out.push_str(&input[cursor..next]);
            cursor = next;
            continue;
        };

        changed = true;
        out.push_str(&input[cursor..start]);
        out.push_str("[REDACTED:pem_key]");

        let body_start = start + header_end_rel;
        if let Some(end_rel) = input[body_start..].find(PEM_END_PREFIX) {
            let end_marker_start = body_start + end_rel;
            let after_end_prefix = &input[end_marker_start + PEM_END_PREFIX.len()..];
            if let Some(close_rel) = after_end_prefix.find("-----") {
                cursor = end_marker_start + PEM_END_PREFIX.len() + close_rel + 5;
            } else {
                cursor = input.len();
            }
        } else {
            cursor = input.len();
        }
    }

    if !changed {
        return Cow::Borrowed(input);
    }
    out.push_str(&input[cursor..]);
    Cow::Owned(out)
}

fn redact_url_creds(input: &str) -> Cow<'_, str> {
    if !input.contains("://") || !input.contains('@') {
        return Cow::Borrowed(input);
    }

    let mut out = String::with_capacity(input.len());
    let mut cursor = 0usize;
    let mut changed = false;

    while let Some(rel) = input[cursor..].find("://") {
        let authority_start = cursor + rel + 3;
        let rest = &input[authority_start..];
        // Authority ends at first whitespace, path slash, query, fragment, or quote.
        let authority_end = rest
            .find(|c: char| {
                c.is_whitespace() || matches!(c, '/' | '?' | '#' | '"' | '\'' | ')' | ']' | '>')
            })
            .unwrap_or(rest.len());
        let authority = &rest[..authority_end];

        if let Some(at_pos) = authority.rfind('@') {
            let userinfo = &authority[..at_pos];
            // Require `user:pass` (non-empty password) and avoid already-redacted markers.
            if let Some(colon_pos) = userinfo.find(':') {
                let user = &userinfo[..colon_pos];
                let pass = &userinfo[colon_pos + 1..];
                if !user.is_empty()
                    && !pass.is_empty()
                    && !userinfo.contains("[REDACTED:")
                    && !user.contains(',')
                {
                    changed = true;
                    out.push_str(&input[cursor..authority_start]);
                    out.push_str("[REDACTED:url_creds]@");
                    cursor = authority_start + at_pos + 1;
                    continue;
                }
            }
        }

        out.push_str(&input[cursor..authority_start]);
        cursor = authority_start;
    }

    if !changed {
        return Cow::Borrowed(input);
    }
    out.push_str(&input[cursor..]);
    Cow::Owned(out)
}

fn redact_bearer_headers(input: &str) -> Cow<'_, str> {
    let lower = input.to_ascii_lowercase();
    if !lower.contains("bearer ") {
        return Cow::Borrowed(input);
    }

    let bytes = input.as_bytes();
    let lbytes = lower.as_bytes();
    let needle = b"bearer ";
    let mut out = String::with_capacity(input.len());
    let mut cursor = 0usize;
    let mut changed = false;

    while cursor < lbytes.len() {
        let Some(rel) = find_subslice(&lbytes[cursor..], needle) else {
            break;
        };
        let pos = cursor + rel;
        // Require Bearer preceded by Authorization header context (`:` or quote or start/space).
        // Slice bytes (not `&str`) so multi-byte UTF-8 prefixes never panic on non-char boundaries.
        let prefix_start = pos.saturating_sub(32);
        let is_auth_header = is_bearer_auth_prefix(&lbytes[prefix_start..pos]);

        let token_start = pos + needle.len();
        let mut token_end = token_start;
        while token_end < bytes.len() && is_bearer_token_char(bytes[token_end]) {
            token_end += 1;
        }
        let token = &input[token_start..token_end];
        let should_redact = is_auth_header
            && token.len() >= 8
            && !token.starts_with("[REDACTED:")
            && !token.starts_with('$')
            && !token.starts_with('<');

        if should_redact {
            changed = true;
            out.push_str(&input[cursor..token_start]);
            out.push_str("[REDACTED:bearer]");
            cursor = token_end;
        } else {
            out.push_str(&input[cursor..token_start]);
            cursor = token_start;
        }
    }

    if !changed {
        return Cow::Borrowed(input);
    }
    out.push_str(&input[cursor..]);
    Cow::Owned(out)
}

fn is_bearer_token_char(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'+' | b'/' | b'=')
}

fn redact_env_assignments(input: &str) -> Cow<'_, str> {
    if !input.contains('=') {
        return Cow::Borrowed(input);
    }

    let mut out = String::with_capacity(input.len());
    let mut changed = false;

    for segment in input.split_inclusive('\n') {
        let (line, newline) = match segment.strip_suffix('\n') {
            Some(l) => (l, "\n"),
            None => (segment, ""),
        };
        let redacted_line = redact_env_line(line);
        if matches!(redacted_line, Cow::Owned(_)) {
            changed = true;
        }
        out.push_str(&redacted_line);
        out.push_str(newline);
    }

    if changed {
        Cow::Owned(out)
    } else {
        Cow::Borrowed(input)
    }
}

fn redact_env_line(line: &str) -> Cow<'_, str> {
    let trimmed = line.trim_start();
    if trimmed.starts_with('#') || trimmed.starts_with("//") {
        return Cow::Borrowed(line);
    }

    // Handle multiple space-separated `KEY=VAL` assignments on one line (e.g. shell commands).
    let mut out = String::with_capacity(line.len());
    let mut cursor = 0usize;
    let mut changed = false;
    let bytes = line.as_bytes();

    while let Some(rel_eq) = line[cursor..].find('=') {
        let eq = cursor + rel_eq;
        // Walk backwards to read the key identifier immediately before `=`.
        let mut key_start = eq;
        while key_start > cursor && is_env_key_char(bytes[key_start - 1]) {
            key_start -= 1;
        }
        let key = &line[key_start..eq];
        let key_ok = is_secret_env_key(key)
            && (key_start == 0
                || matches!(
                    bytes[key_start - 1],
                    b' ' | b'\t' | b';' | b',' | b'(' | b'{' | b'[' | b'"' | b'\'' | b'&' | b'|'
                ));

        if !key_ok {
            out.push_str(&line[cursor..eq + 1]);
            cursor = eq + 1;
            continue;
        }

        // Skip optional whitespace immediately after `=`? `.env` usually has no space;
        // avoid touching Rust/JS `let API_KEY = expr` when spaces surround `=`.
        let val_start = eq + 1;
        if val_start >= bytes.len() {
            out.push_str(&line[cursor..val_start]);
            cursor = val_start;
            continue;
        }

        let (quote_char, inner_start) = match bytes[val_start] {
            b'"' => (Some(b'"'), val_start + 1),
            b'\'' => (Some(b'\''), val_start + 1),
            _ => (None, val_start),
        };

        let inner_end = match quote_char {
            Some(q) => {
                let mut i = inner_start;
                while i < bytes.len() && bytes[i] != q {
                    if bytes[i] == b'\\' && i + 1 < bytes.len() {
                        i += 2;
                    } else {
                        i += 1;
                    }
                }
                i
            }
            None => {
                let mut i = inner_start;
                while i < bytes.len()
                    && !matches!(
                        bytes[i],
                        b' ' | b'\t' | b'\r' | b';' | b',' | b')' | b'}' | b']' | b'&' | b'|'
                    )
                {
                    i += 1;
                }
                i
            }
        };

        let val = &line[inner_start..inner_end];
        if is_redactable_env_value(val, quote_char.is_some()) {
            changed = true;
            out.push_str(&line[cursor..inner_start]);
            out.push_str("[REDACTED:env_secret]");
            cursor = inner_end;
        } else {
            out.push_str(&line[cursor..val_start]);
            cursor = val_start;
        }
    }

    if !changed {
        return Cow::Borrowed(line);
    }
    out.push_str(&line[cursor..]);
    Cow::Owned(out)
}

fn is_env_key_char(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

fn is_secret_env_key(key: &str) -> bool {
    if key.len() < 4 {
        return false;
    }
    let upper = key.to_ascii_uppercase();
    // Require uppercase-dominant env keys (e.g. OPENAI_API_KEY, DB_PASSWORD, AUTH_TOKEN)
    // to avoid false positives on lowercase code identifiers like `token_url` or `max_tokens`.
    let has_upper = key.bytes().any(|b| b.is_ascii_uppercase());
    if !has_upper {
        return false;
    }
    let secret_suffixes = [
        "API_KEY",
        "APIKEY",
        "SECRET_KEY",
        "PRIVATE_KEY",
        "ACCESS_KEY",
        "CLIENT_SECRET",
        "WEBHOOK_SECRET",
        "SIGNING_SECRET",
        "SESSION_SECRET",
        "JWT_SECRET",
        "AUTH_TOKEN",
        "ACCESS_TOKEN",
        "REFRESH_TOKEN",
        "BOT_TOKEN",
        "API_TOKEN",
        "SECRET",
        "PASSWORD",
        "PASSWD",
        "DB_PASS",
    ];
    if secret_suffixes
        .iter()
        .any(|suf| upper == *suf || upper.ends_with(&format!("_{suf}")))
    {
        return true;
    }
    matches!(upper.as_str(), "TOKEN" | "GH_TOKEN" | "GITHUB_TOKEN" | "OPENAI_KEY" | "ANTHROPIC_KEY")
}

fn is_redactable_json_secret_value(val: &str) -> bool {
    let trimmed = val.trim();
    if trimmed.is_empty() {
        return false;
    }
    if trimmed.starts_with("[REDACTED:")
        || trimmed.starts_with('$')
        || trimmed.starts_with('<')
        || trimmed.starts_with('{')
    {
        return false;
    }
    let lower = trimmed.to_ascii_lowercase();
    if matches!(
        lower.as_str(),
        "placeholder" | "changeme" | "your_api_key" | "your-api-key" | "example" | "redacted"
    ) {
        return false;
    }
    true
}

fn is_redactable_env_value(val: &str, quoted: bool) -> bool {
    let trimmed = val.trim();
    if trimmed.len() < 8 {
        return false;
    }
    if trimmed.starts_with("[REDACTED:")
        || trimmed.starts_with('$')
        || trimmed.starts_with('<')
        || trimmed.starts_with('{')
    {
        return false;
    }
    let lower = trimmed.to_ascii_lowercase();
    if matches!(
        lower.as_str(),
        "placeholder" | "changeme" | "your_api_key" | "your-api-key" | "example" | "redacted"
    ) {
        return false;
    }
    if !quoted && (trimmed.contains("::") || trimmed.contains("()")) {
        return false;
    }
    true
}

fn redact_known_tokens(input: &str) -> Cow<'_, str> {
    let bytes = input.as_bytes();
    let mut out = String::with_capacity(input.len());
    let mut i = 0usize;
    let mut changed = false;

    while i < bytes.len() {
        let matched = match_known_token(&input[i..], i == 0 || !is_token_boundary_char(bytes[i - 1]));
        if let Some((token_len, label)) = matched {
            changed = true;
            out.push_str("[REDACTED:");
            out.push_str(label);
            out.push(']');
            i += token_len;
        } else {
            let ch = input[i..].chars().next().expect("valid utf8 boundary");
            out.push(ch);
            i += ch.len_utf8();
        }
    }

    if changed {
        Cow::Owned(out)
    } else {
        Cow::Borrowed(input)
    }
}

fn is_token_boundary_char(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

fn is_token_body_char(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_' || b == b'-'
}

fn scan_token_len(s: &str, prefix_len: usize) -> usize {
    let bytes = s.as_bytes();
    let mut i = prefix_len;
    while i < bytes.len() && is_token_body_char(bytes[i]) {
        i += 1;
    }
    i
}

fn match_known_token(s: &str, at_boundary: bool) -> Option<(usize, &'static str)> {
    if !at_boundary || s.len() < 12 {
        return None;
    }

    // Order specific prefixes before shorter prefixes.
    if s.starts_with("sk-ant-") {
        let len = scan_token_len(s, "sk-ant-".len());
        if len >= "sk-ant-".len() + 12 {
            return Some((len, "anthropic_key"));
        }
    } else if s.starts_with("sk-") {
        let len = scan_token_len(s, "sk-".len());
        // Avoid false positives on short hyphenated words or already-redacted text.
        if len >= "sk-".len() + 16 && s[3..len].bytes().any(|b| b.is_ascii_digit()) {
            return Some((len, "api_key"));
        }
        if len >= "sk-".len() + 24 {
            return Some((len, "api_key"));
        }
    } else if s.starts_with("AIza") {
        let len = scan_token_len(s, 4);
        if len >= 24 {
            return Some((len, "google_key"));
        }
    } else if s.starts_with("github_pat_") {
        let len = scan_token_len(s, "github_pat_".len());
        if len >= "github_pat_".len() + 16 {
            return Some((len, "github_token"));
        }
    } else if s.starts_with("ghp_") || s.starts_with("gho_") {
        let len = scan_token_len(s, 4);
        if len >= 20 {
            return Some((len, "github_token"));
        }
    } else if s.starts_with("xoxb-") {
        let len = scan_token_len(s, 5);
        if len >= 20 {
            return Some((len, "slack_token"));
        }
    } else if s.starts_with("AKIA") {
        let bytes = s.as_bytes();
        let mut i = 4;
        while i < bytes.len() && (bytes[i].is_ascii_uppercase() || bytes[i].is_ascii_digit()) {
            i += 1;
        }
        if i == 20 && (i == bytes.len() || !is_token_boundary_char(bytes[i])) {
            return Some((20, "aws_key"));
        }
    }

    None
}

fn find_subslice(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() || haystack.len() < needle.len() {
        return None;
    }
    haystack.windows(needle.len()).position(|w| w == needle)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn preserves_normal_prose_and_code_without_allocation() {
        let clean = "修复 crates/flock-sessiongraph/src/query.rs 的 has_errors=true 筛选问题";
        let out = redact_text(clean);
        assert!(matches!(out, Cow::Borrowed(_)));
        assert_eq!(out, clean);

        let code = "let token_len = 16; OPENAI_API_KEY=$OPENAI_API_KEY DB_PASSWORD=short";
        let out2 = redact_text(code);
        assert_eq!(out2, code);
    }

    #[test]
    fn strips_private_tags_case_insensitive_and_unclosed() {
        let input = "before <Private>hidden_note</PRIVATE> middle <private>tail_without_close";
        let out = redact_text(input);
        assert_eq!(out, "before [REDACTED:private] middle [REDACTED:private]");
        assert!(!out.contains("hidden_note"));
        assert!(!out.contains("tail_without_close"));
    }

    #[test]
    fn strips_private_tags_caps_iterations() {
        let repeated = "<private>item</private>".repeat(MAX_PRIVATE_TAGS + 10);
        let out = redact_text(&repeated);
        assert_eq!(out.matches("[REDACTED:private]").count(), MAX_PRIVATE_TAGS);
    }

    #[test]
    fn bearer_header_with_chinese_prefix_does_not_panic() {
        let input = "中文前缀中文前缀中文前缀中文前缀 authorization: Bearer demo_placeholder_val";
        let out = redact_text(input);
        assert!(out.contains("[REDACTED:bearer]"));
        assert!(!out.contains("demo_placeholder_val"));
    }

    #[test]
    fn redact_json_value_recurses_and_masks_sensitive_keys() {
        let mut payload = json!({
            "note": "ok <private>internal_note</private>",
            "nested": [
                { "password": "demo_field_text", "label": "visible" },
                "MY_API_KEY=demo_placeholder_val"
            ]
        });
        redact_json_value(&mut payload);
        assert_eq!(payload["note"], "ok [REDACTED:private]");
        assert_eq!(payload["nested"][0]["password"], "[REDACTED:json_secret]");
        assert_eq!(payload["nested"][0]["label"], "visible");
        assert_eq!(payload["nested"][1], "MY_API_KEY=[REDACTED:env_secret]");
    }

    #[test]
    fn scan_for_secrets_reports_metadata_without_plaintext() {
        let input = "a <private>hidden_note</private> MY_API_KEY=demo_placeholder_val";
        let findings = scan_for_secrets(input);
        assert!(findings.iter().any(|f| f.kind == "private_tag"));
        assert!(findings.iter().any(|f| f.kind == "env_secret"));
        let dbg = format!("{findings:?}");
        assert!(!dbg.contains("hidden_note"));
        assert!(!dbg.contains("demo_placeholder_val"));
    }

    #[test]
    fn redact_json_value_masks_short_values_under_sensitive_keys() {
        let mut payload = json!({
            "password": "1234",
            "api_key": "abcd",
            "secret": "x",
            "empty": "",
            "env_ref": { "password": "$DB_PASS" },
            "placeholder": { "api_key": "placeholder" },
            "already": { "secret": "[REDACTED:json_secret]" },
            "private_wrapped": { "password": "<private>1234</private>" },
            "label": "1234"
        });
        redact_json_value(&mut payload);
        assert_eq!(payload["password"], "[REDACTED:json_secret]");
        assert_eq!(payload["api_key"], "[REDACTED:json_secret]");
        assert_eq!(payload["secret"], "[REDACTED:json_secret]");
        assert_eq!(payload["empty"], "");
        assert_eq!(payload["env_ref"]["password"], "$DB_PASS");
        assert_eq!(payload["placeholder"]["api_key"], "placeholder");
        assert_eq!(payload["already"]["secret"], "[REDACTED:json_secret]");
        let wrapped = payload["private_wrapped"]["password"].as_str().unwrap();
        assert_eq!(wrapped, "[REDACTED:private]");
        assert!(!wrapped.contains("1234"));
        assert_eq!(payload["label"], "1234");
    }
}
