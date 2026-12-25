use flock_core::{FlockError, Result, SecretScanFinding};
use std::collections::HashMap;
use std::path::Path;
use unicode_normalization::UnicodeNormalization;

pub const MAX_PROJECTION_PATH_DEPTH: usize = 32;
pub const MAX_PROJECTION_PATH_LEN: usize = 1024;

const ALLOWED_ENV_TEMPLATES: &[&str] = &[
    ".env.example",
    ".env.sample",
    ".env.template",
    ".env.dist",
];

const WINDOWS_RESERVED_NAMES: &[&str] = &[
    "CON", "PRN", "AUX", "NUL", "COM1", "COM2", "COM3", "COM4", "COM5", "COM6", "COM7", "COM8",
    "COM9", "LPT1", "LPT2", "LPT3", "LPT4", "LPT5", "LPT6", "LPT7", "LPT8", "LPT9",
];

const FORBIDDEN_WINDOWS_CHARS: &[char] = &[':', '*', '?', '"', '<', '>', '|'];

/// Normalizes a relative path to forward slashes and validates it against cross-OS
/// path traversal, Windows reserved names/ADS, depth, and control character rules.
pub fn validate_rel_path(raw: &str) -> Result<String> {
    if raw.is_empty() {
        return Err(FlockError::InvalidRequest("empty projection path".into()));
    }
    if raw.contains('\0') {
        return Err(FlockError::InvalidRequest(format!(
            "projection path contains NUL byte: {raw:?}"
        )));
    }
    if raw.starts_with('/') || raw.starts_with('\\') {
        return Err(FlockError::InvalidRequest(format!(
            "absolute projection path rejected: {raw}"
        )));
    }
    let normalized = raw.replace('\\', "/");
    if normalized.len() > MAX_PROJECTION_PATH_LEN {
        return Err(FlockError::InvalidRequest(format!(
            "projection path too long ({} bytes): {normalized}",
            normalized.len()
        )));
    }
    // Reject drive prefixes such as `C:/foo` or `C:foo`.
    let bytes = normalized.as_bytes();
    if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
        return Err(FlockError::InvalidRequest(format!(
            "drive-prefixed projection path rejected: {normalized}"
        )));
    }

    let parts: Vec<&str> = normalized.split('/').collect();
    if parts.len() > MAX_PROJECTION_PATH_DEPTH {
        return Err(FlockError::InvalidRequest(format!(
            "projection path exceeds max depth {MAX_PROJECTION_PATH_DEPTH}: {normalized}"
        )));
    }

    let mut clean_parts = Vec::with_capacity(parts.len());
    for seg in parts {
        if seg.is_empty() || seg == "." || seg == ".." {
            return Err(FlockError::InvalidRequest(format!(
                "invalid path segment '{seg}' in projection path: {normalized}"
            )));
        }
        if seg.ends_with(' ') || seg.ends_with('.') {
            return Err(FlockError::InvalidRequest(format!(
                "Windows-unsafe trailing dot/space in segment '{seg}': {normalized}"
            )));
        }
        if seg.chars().any(|c| c.is_control() || FORBIDDEN_WINDOWS_CHARS.contains(&c)) {
            return Err(FlockError::InvalidRequest(format!(
                "illegal character in projection path segment '{seg}': {normalized}"
            )));
        }
        let stem = seg.split('.').next().unwrap_or(seg).to_ascii_uppercase();
        if WINDOWS_RESERVED_NAMES.contains(&stem.as_str()) {
            return Err(FlockError::InvalidRequest(format!(
                "Windows reserved device name '{seg}' rejected: {normalized}"
            )));
        }
        clean_parts.push(seg);
    }

    Ok(clean_parts.join("/"))
}

/// Checks for NFC-normalized and case-insensitive collisions across a set of relative paths
/// (protects macOS NFD/NFC and Windows/macOS case-insensitive filesystems).
pub fn check_path_collisions(paths: &[String]) -> Result<()> {
    let mut seen: HashMap<String, &str> = HashMap::with_capacity(paths.len());
    for path in paths {
        let key: String = path.nfc().collect::<String>().to_lowercase();
        if let Some(prev) = seen.insert(key, path.as_str()) {
            return Err(FlockError::InvalidRequest(format!(
                "projection path collision (case/NFC): '{prev}' vs '{path}'"
            )));
        }
    }
    Ok(())
}

/// Hard deny list evaluated AFTER `.gitignore` (so `!` negations cannot bypass secret/build protection).
/// Returns `Some(reason)` if the normalized relative path must never be projected or applied.
pub fn hard_deny_reason(rel_path: &str) -> Option<&'static str> {
    let lower = rel_path.to_ascii_lowercase();
    let segments: Vec<&str> = lower.split('/').collect();
    let file_name = *segments.last().unwrap_or(&"");

    // Hard-deny VCS internals & agent credential directories anywhere in the tree.
    for seg in &segments[..segments.len().saturating_sub(1)] {
        match *seg {
            ".git" => return Some("deny:.git"),
            ".ssh" => return Some("deny:.ssh"),
            ".aws" => return Some("deny:.aws"),
            ".gcp" => return Some("deny:.gcp"),
            ".dsh" => return Some("deny:.dsh"),
            ".claude" => return Some("deny:.claude"),
            ".codex" => return Some("deny:.codex"),
            "node_modules" => return Some("deny:node_modules"),
            "target" => return Some("deny:target"),
            ".venv" | "venv" => return Some("deny:venv"),
            "__pycache__" => return Some("deny:__pycache__"),
            "dist" => return Some("deny:dist"),
            "build" => return Some("deny:build"),
            _ => {}
        }
    }
    if lower.contains(".config/flock") || file_name == ".git" {
        return Some("deny:.config/flock_or_.git");
    }
    if matches!(
        file_name,
        ".npmrc" | ".netrc" | ".pypirc" | "credentials" | "credentials.json" | "id_rsa" | "id_ed25519" | "id_ecdsa" | "id_dsa"
    ) {
        return Some("deny:credential_file");
    }
    if file_name == ".env"
        || (file_name.starts_with(".env.") && !ALLOWED_ENV_TEMPLATES.contains(&file_name))
    {
        return Some("deny:.env");
    }
    if file_name.starts_with("id_rsa.")
        || file_name.starts_with("id_ed25519.")
        || file_name.starts_with("id_ecdsa.")
        || file_name.starts_with("id_dsa.")
    {
        return Some("deny:ssh_key");
    }
    for ext in [".pem", ".key", ".p12", ".pfx", ".jks", ".keystore", ".kdbx"] {
        if file_name.ends_with(ext) {
            return Some("deny:key_or_cert");
        }
    }
    None
}

/// Validates a relative path from an untrusted peer before applying or unpacking.
pub fn is_safe_apply_target(rel_path: &str) -> Result<String> {
    let clean = validate_rel_path(rel_path)?;
    if let Some(reason) = hard_deny_reason(&clean) {
        return Err(FlockError::PermissionDenied(format!(
            "refusing to write denied path '{clean}' ({reason})"
        )));
    }
    Ok(clean)
}

/// Verifies that no existing ancestor directory under `root` for `rel_path` is a symlink.
pub fn ensure_no_symlink_ancestors(root: &Path, rel_path: &str) -> Result<()> {
    let mut cur = root.to_path_buf();
    for seg in rel_path.split('/') {
        cur.push(seg);
        match std::fs::symlink_metadata(&cur) {
            Ok(meta) => {
                if meta.file_type().is_symlink() {
                    return Err(FlockError::PermissionDenied(format!(
                        "symlink detected along path '{}'",
                        cur.display()
                    )));
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => break,
            Err(e) => {
                return Err(FlockError::Internal(format!(
                    "failed to stat path '{}': {e}",
                    cur.display()
                )));
            }
        }
    }
    Ok(())
}

/// Lightweight redacted secret scanner run on UTF-8 text slices (never returns matched secret values).
pub fn scan_bytes_for_secrets(rel_path: &str, bytes: &[u8]) -> Vec<SecretScanFinding> {
    // Skip obviously binary blobs.
    if bytes.len() > 2 * 1024 * 1024 || bytes.iter().take(4096).any(|&b| b == 0) {
        return Vec::new();
    }
    let Ok(text) = std::str::from_utf8(bytes) else {
        return Vec::new();
    };
    let mut findings = Vec::new();
    for (idx, line) in text.lines().enumerate() {
        let line_no = idx + 1;
        if line.contains("-----BEGIN ") && line.contains("PRIVATE KEY-----") {
            findings.push(SecretScanFinding {
                path: rel_path.to_string(),
                line: line_no,
                rule: "private_key_header".into(),
            });
        } else if contains_aws_key(line) {
            findings.push(SecretScanFinding {
                path: rel_path.to_string(),
                line: line_no,
                rule: "aws_access_key".into(),
            });
        } else if contains_prefixed_token(line, "ghp_", 24)
            || contains_prefixed_token(line, "github_pat_", 32)
        {
            findings.push(SecretScanFinding {
                path: rel_path.to_string(),
                line: line_no,
                rule: "github_token".into(),
            });
        } else if contains_prefixed_token(line, "sk-", 24)
            && !line.contains(concat!("sk", "-ant-example"))
            && !line.contains(concat!("sk", "-placeholder"))
        {
            findings.push(SecretScanFinding {
                path: rel_path.to_string(),
                line: line_no,
                rule: "api_secret_key".into(),
            });
        } else if contains_prefixed_token(line, "xoxb-", 20)
            || contains_prefixed_token(line, "xoxp-", 20)
        {
            findings.push(SecretScanFinding {
                path: rel_path.to_string(),
                line: line_no,
                rule: "slack_token".into(),
            });
        }
        if findings.len() >= 5 {
            break;
        }
    }
    findings
}

fn contains_aws_key(line: &str) -> bool {
    let bytes = line.as_bytes();
    if bytes.len() < 20 {
        return false;
    }
    for i in 0..=bytes.len() - 20 {
        if &bytes[i..i + 4] == b"AKIA"
            && bytes[i + 4..i + 20]
                .iter()
                .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit())
        {
            return true;
        }
    }
    false
}

fn contains_prefixed_token(line: &str, prefix: &str, min_tail_len: usize) -> bool {
    let mut rest = line;
    while let Some(pos) = rest.find(prefix) {
        let after = &rest[pos + prefix.len()..];
        let run = after
            .bytes()
            .take_while(|b| b.is_ascii_alphanumeric() || *b == b'_' || *b == b'-')
            .count();
        if run >= min_tail_len {
            return true;
        }
        rest = after;
    }
    false
}

/// Validates a projection ID or node ID used as a single path component inside sandbox roots.
pub fn validate_safe_id(raw: &str, label: &str) -> Result<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > 128 {
        return Err(FlockError::InvalidRequest(format!(
            "invalid {label} length: '{}'",
            raw
        )));
    }
    if !trimmed
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
    {
        return Err(FlockError::InvalidRequest(format!(
            "invalid characters in {label}: '{raw}'"
        )));
    }
    Ok(trimmed.to_string())
}

/// Validates a lowercase 64-char hex BLAKE3 digest.
pub fn validate_blake3_hex(raw: &str) -> Result<String> {
    let trimmed = raw.trim().to_ascii_lowercase();
    if trimmed.len() != 64 || !trimmed.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(FlockError::InvalidRequest(format!(
            "invalid blake3 digest '{raw}'"
        )));
    }
    Ok(trimmed)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_unsafe_paths_and_reserved_names() {
        assert!(validate_rel_path("/etc/passwd").is_err());
        assert!(validate_rel_path("../secret").is_err());
        assert!(validate_rel_path("a/../../b").is_err());
        assert!(validate_rel_path("C:/foo/bar").is_err());
        assert!(validate_rel_path("dir/CON.txt").is_err());
        assert!(validate_rel_path("dir/file:stream").is_err());
        assert!(validate_rel_path("dir/trail ").is_err());
        assert!(validate_rel_path("dir/a\0b").is_err());
        assert_eq!(validate_rel_path("src\\lib.rs").unwrap(), "src/lib.rs");
    }

    #[test]
    fn detects_case_and_nfc_collisions() {
        assert!(check_path_collisions(&["src/Foo.ts".into(), "src/foo.ts".into()]).is_err());
        let nfc = "caf\u{00e9}.txt".to_string();
        let nfd = "cafe\u{0301}.txt".to_string();
        assert!(check_path_collisions(&[nfc, nfd]).is_err());
        assert!(check_path_collisions(&["src/a.rs".into(), "src/b.rs".into()]).is_ok());
    }

    #[test]
    fn hard_deny_overrides_env_and_git() {
        assert!(hard_deny_reason(".git/config").is_some());
        assert!(hard_deny_reason(".env").is_some());
        assert!(hard_deny_reason(".env.local").is_some());
        assert!(hard_deny_reason(".env.example").is_none());
        assert!(hard_deny_reason("certs/server.pem").is_some());
        assert!(hard_deny_reason(".ssh/id_rsa").is_some());
        assert!(hard_deny_reason("node_modules/pkg/index.js").is_some());
        assert!(hard_deny_reason("src/main.rs").is_none());
    }

    #[test]
    fn secret_scanner_redacts_matches() {
        let content =
            concat!("const k = \"", "sk", "-", "1234567890", "abcdefghijklmnop\";\n").as_bytes();
        let hits = scan_bytes_for_secrets("src/cfg.ts", content);
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].rule, "api_secret_key");
        assert_eq!(hits[0].line, 1);
        let serialized = serde_json::to_string(&hits).unwrap();
        assert!(!serialized.contains("1234567890"));
    }
}
