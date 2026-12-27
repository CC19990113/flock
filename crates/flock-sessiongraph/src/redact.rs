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

const PEM_BEGIN_MARKER: &str = "-----BEGIN ";
const PEM_PRIVATE_KEY_LABEL: &str = "PRIVATE KEY-----";
const PEM_END_PREFIX: &str = "-----END ";

/// Redact secrets and credentials in `input`, returning a borrowed slice when unchanged.
pub fn redact_text(input: &str) -> Cow<'_, str> {
    if !may_contain_secret(input) {
        return Cow::Borrowed(input);
    }

    let step1 = redact_pem_blocks(input);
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

fn may_contain_secret(input: &str) -> bool {
    if input.len() < 8 {
        return false;
    }
    input.contains("-----BEGIN ")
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
        // Require Bearer preceded by Authorization header context (`:` or quote or start/space)
        let prefix_start = pos.saturating_sub(32);
        let prefix = &lower[prefix_start..pos];
        let is_auth_header = prefix.contains("authorization")
            || prefix.trim_end().ends_with(':')
            || prefix.trim_end().ends_with('=');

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

    #[test]
    fn redacts_provider_tokens_and_keys() {
        let raw = concat!(
            "openai=sk-proj-1234567890abcdef1234567890 ",
            "ant=sk-ant-api03-abcdefghijklmnop1234 ",
            "gcp=AIzaSyAbCdEfGhIjKlMnOpQrStUvWxYz12345 ",
            "gh1=ghp_1234567890abcdef1234567890abcdef ",
            "gh2=gho_abcdef1234567890abcdef1234567890 ",
            "gh3=github_pat_11ABCDEF0_1234567890abcdef12345 ",
            "slack=xoxb-123456789012-123456789012-abcdef ",
            "aws=AKIAIOSFODNN7EXAMPLE"
        );
        let out = redact_text(raw);
        assert!(out.contains("[REDACTED:api_key]"), "{out}");
        assert!(out.contains("[REDACTED:anthropic_key]"), "{out}");
        assert!(out.contains("[REDACTED:google_key]"), "{out}");
        assert!(out.contains("[REDACTED:github_token]"), "{out}");
        assert!(out.contains("[REDACTED:slack_token]"), "{out}");
        assert!(out.contains("[REDACTED:aws_key]"), "{out}");
        assert!(!out.contains("1234567890abcdef"));
        assert!(!out.contains("AIzaSy"));
        assert!(!out.contains("AKIAIOSFODNN7EXAMPLE"));
    }

    #[test]
    fn redacts_bearer_url_creds_env_and_pem_blocks() {
        let raw = "\
Authorization: Bearer eyJhbGciOiJIUzI1NiIsInR5cCI6IkpXVCJ9.abc.def\n\
postgres://admin:supersecret@db.internal:5432/app\n\
OPENAI_API_KEY=custom_secret_value_1234\n\
DB_PASSWORD=\"my-secret-pw-99\"\n\
-----BEGIN RSA PRIVATE KEY-----\n\
MIIEowIBAAKCAQEA...\n\
-----END RSA PRIVATE KEY-----\n";
        let out = redact_text(raw);
        assert!(out.contains("Authorization: Bearer [REDACTED:bearer]"), "{out}");
        assert!(out.contains("postgres://[REDACTED:url_creds]@db.internal:5432/app"), "{out}");
        assert!(out.contains("OPENAI_API_KEY=[REDACTED:env_secret]"), "{out}");
        assert!(out.contains("DB_PASSWORD=\"[REDACTED:env_secret]\""), "{out}");
        assert!(out.contains("[REDACTED:pem_key]"), "{out}");
        assert!(!out.contains("supersecret"));
        assert!(!out.contains("my-secret-pw-99"));
        assert!(!out.contains("MIIEowIBAAKCAQEA"));
        assert!(!out.contains("eyJhbGciOiJIUzI1NiIs"));
    }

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
    fn idempotent_redaction() {
        let raw = "OPENAI_API_KEY=sk-proj-1234567890abcdef123456";
        let once = redact_owned(raw);
        let twice = redact_owned(&once);
        assert_eq!(once, twice);
    }
}
