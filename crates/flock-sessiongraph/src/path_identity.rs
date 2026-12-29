//! Lexical session paths. No filesystem access or symlink resolution is involved.

use std::fmt;
use std::hash::{Hash, Hasher};

/// A display path and a platform-independent comparison key for the same input.
/// Drive and UNC paths compare case-insensitively, even on a Unix index host.
#[derive(Debug, Clone)]
pub struct PathIdentity {
    raw: String,
    display: String,
    key: String,
}

impl PathIdentity {
    pub fn new(raw: impl AsRef<str>) -> Option<Self> {
        Self::parse(raw.as_ref())
    }

    pub fn parse(raw: &str) -> Option<Self> {
        if raw.is_empty() || raw.contains('\0') {
            return None;
        }
        let path = if raw
            .get(..5)
            .is_some_and(|s| s.eq_ignore_ascii_case("file:"))
        {
            file_uri_path(raw.get(5..)?.strip_prefix("//")?)?
        } else {
            raw.replace('\\', "/")
        };
        let (display, windows) = normalize(&path)?;
        let key = if windows {
            display.to_lowercase()
        } else {
            display.clone()
        };
        Some(Self {
            raw: raw.to_owned(),
            display,
            key,
        })
    }

    pub fn raw(&self) -> &str {
        &self.raw
    }

    pub fn as_str(&self) -> &str {
        &self.display
    }

    pub fn canonical_key(&self) -> &str {
        &self.key
    }

    pub fn is_absolute(&self) -> bool {
        self.display.starts_with('/') || drive_absolute(&self.display)
    }

    pub fn same_path(&self, other: &Self) -> bool {
        self == other
    }

    /// Inclusive ancestry, matching only complete components in the same namespace.
    pub fn is_within_root(&self, root: &Self) -> bool {
        self.starts_with_component(root)
    }

    pub fn starts_with_component(&self, root: &Self) -> bool {
        if root.key == "." {
            return !self.is_absolute() && self.key != ".." && !self.key.starts_with("../");
        }
        if root.key == "/" && self.key.starts_with("//") {
            return false;
        }
        self.key.strip_prefix(&root.key).is_some_and(|rest| {
            // A remaining parent component climbs above a relative root such as "..".
            rest.is_empty()
                || root.key.ends_with('/')
                || (rest.starts_with('/') && rest != "/.." && !rest.starts_with("/../"))
        })
    }
}

impl fmt::Display for PathIdentity {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl PartialEq for PathIdentity {
    fn eq(&self, other: &Self) -> bool {
        self.key == other.key
    }
}

impl Eq for PathIdentity {}

impl Hash for PathIdentity {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.key.hash(state);
    }
}

pub fn same_path(left: &str, right: &str) -> bool {
    PathIdentity::parse(left)
        .zip(PathIdentity::parse(right))
        .is_some_and(|(a, b)| a == b)
}

pub fn is_within_root(path: &str, root: &str) -> bool {
    PathIdentity::parse(path)
        .zip(PathIdentity::parse(root))
        .is_some_and(|(p, r)| p.is_within_root(&r))
}

fn drive_absolute(s: &str) -> bool {
    matches!(s.as_bytes(), [b'a'..=b'z' | b'A'..=b'Z', b':', b'/', ..])
}

fn file_uri_path(rest: &str) -> Option<String> {
    let (authority, path) = rest.split_once('/')?;
    if authority.contains(['@', ':', '%', '\\', '?', '#'])
        || authority.chars().any(char::is_whitespace)
        || matches!(authority, "." | "..")
        || path.contains(['?', '#', '\\'])
    {
        return None;
    }
    let mut bytes = path.bytes();
    let mut decoded = Vec::with_capacity(path.len());
    while let Some(byte) = bytes.next() {
        let byte = if byte == b'%' {
            let hi = (bytes.next()? as char).to_digit(16)?;
            let lo = (bytes.next()? as char).to_digit(16)?;
            (hi * 16 + lo) as u8
        } else {
            byte
        };
        if byte == 0 {
            return None;
        }
        decoded.push(byte);
    }
    let decoded = String::from_utf8(decoded).ok()?.replace('\\', "/");
    if !authority.is_empty() && !authority.eq_ignore_ascii_case("localhost") {
        Some(format!("//{authority}/{decoded}"))
    } else if drive_absolute(&decoded) {
        Some(decoded)
    } else {
        Some(format!("/{decoded}"))
    }
}

/// Keep the drive or server/share outside the stack so '..' cannot pop the root.
fn normalize(path: &str) -> Option<(String, bool)> {
    let device = path
        .strip_prefix("//?/")
        .or_else(|| path.strip_prefix("//./"));
    let mut path = device.unwrap_or(path);
    let unc = if device.is_some()
        && path
            .get(..4)
            .is_some_and(|s| s.eq_ignore_ascii_case("UNC/"))
    {
        path = &path[4..];
        true
    } else if path.starts_with("//") && !path.starts_with("///") {
        path = &path[2..];
        true
    } else {
        false
    };
    let drive = !unc && drive_absolute(path);
    let mut parts = path.split('/').filter(|s| !s.is_empty());
    let mut display = if unc {
        let host = parts.next()?;
        let share = parts.next()?;
        if matches!(host, "." | "..") || matches!(share, "." | "..") {
            return None;
        }
        format!("//{host}/{share}")
    } else if drive {
        format!("{}/", parts.next()?.to_ascii_uppercase())
    } else if path.starts_with('/') {
        "/".to_owned()
    } else {
        if path.is_empty() || path.contains("://") {
            return None;
        }
        String::new()
    };
    let mut stack = Vec::new();
    for part in parts {
        match part {
            "." => (),
            ".." if stack.last().is_some_and(|p| *p != "..") => {
                stack.pop();
            }
            ".." if !display.is_empty() => (),
            _ => stack.push(part),
        }
    }
    if unc && !stack.is_empty() {
        display.push('/');
    }
    display.push_str(&stack.join("/"));
    if display.is_empty() {
        display.push('.');
    }
    Some((display, drive || unc))
}

/// Canonical identifiers used by the session index and source filters.
pub fn canonical_sessiongraph_source(raw: &str) -> Option<&'static str> {
    let id = raw.trim().to_ascii_lowercase().replace('_', "-");
    Some(match id.as_str() {
        "antigravity" | "agy" | "antigravity-ide" | "antigravity-cli" => "antigravity",
        "claude" | "claude-code" | "claudecode" | "claude-cli" => "claude",
        "codebuddy" | "codebuddy-cn" | "codebuddy-cli" | "codebuddy-ide" | "workbuddy" => {
            "codebuddy"
        }
        "chatgpt" | "codex" | "codex-cli" | "openai-codex" | "codex-desktop" => "chatgpt",
        "dsh" | "dsh-desktop" | "dsh-cli" => "dsh",
        "grok" | "grok-cli" | "xai" => "grok",
        "kimi" | "kimi-cli" | "kimi-code" => "kimi",
        "pi" | "pi-code" | "pi-agent" | "pi-coding-agent" => "pi",
        "qoder" | "qoder-cli" | "qoder-ide" => "qoder",
        "zcode" | "zcode-cli" | "zcode-ide" | "zai" => "zcode",
        "flock-rooms" | "rooms" | "flock" => "flock_rooms",
        _ => return None,
    })
}

/// Infer epoch units by magnitude. Sub-millisecond precision truncates toward zero.
/// The seconds range is small enough to scale without overflow, including negatives.
pub fn normalize_epoch_millis(raw: i64) -> i64 {
    match raw.unsigned_abs() {
        0..100_000_000_000 => raw * 1_000,
        100_000_000_000..100_000_000_000_000 => raw,
        100_000_000_000_000..100_000_000_000_000_000 => raw / 1_000,
        _ => raw / 1_000_000,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    #[test]
    fn drive_prefixes_share_one_key_and_preserve_display_case() {
        let raw = r"\\?\c:\Work\.\tmp\..\中文\";
        let id = PathIdentity::new(raw).unwrap();
        assert_eq!(id.raw(), raw);
        assert_eq!(id.as_str(), "C:/Work/中文");
        assert_eq!(id.to_string(), id.as_str());
        assert_eq!(id.canonical_key(), "c:/work/中文");
        let mut seen = HashSet::from([id.clone()]);
        for path in [
            "//?/c:/work/中文",
            r"\\.\C:\WORK\中文",
            "c://Work//中文",
            "file:///c%3A/Work/中文",
        ] {
            let other = PathIdentity::parse(path).unwrap();
            assert!(other.same_path(&id));
            assert!(!seen.insert(other));
        }
        assert!(same_path("c:/../../", "C:/"));
        assert!(is_within_root(raw, "C:/"));
        assert!(!is_within_root(raw, "D:/"));
    }

    #[test]
    fn unc_share_is_a_root_and_distinct_from_posix() {
        let root = "//server/share";
        for path in [
            r"\\?\UNC\Server\share\dir",
            "//?/unc/server/share/dir",
            r"\\.\UNC\server\share\dir",
            r"\\server\SHARE\..\..\dir\",
            "file://Server/share/dir",
        ] {
            let id = PathIdentity::parse(path).unwrap();
            assert!(id.is_absolute());
            assert_eq!(id.canonical_key(), "//server/share/dir");
            assert!(is_within_root(path, root));
            assert!(!is_within_root(path, "/"));
            assert!(!is_within_root(path, "//server/sha"));
        }
        assert!(same_path("//server/share/../", root));
        assert!(!same_path(root, "/server/share"));
        assert_eq!(PathIdentity::parse("///a//./b/").unwrap().as_str(), "/a/b");
    }

    #[test]
    fn component_boundaries_and_relative_parents() {
        assert!(is_within_root("/foo/bar/./", "/foo/bar"));
        assert!(is_within_root("/foo/bar/baz", "/foo/bar/"));
        assert!(!is_within_root("/foo/barbaz", "/foo/bar"));
        assert!(!is_within_root("/foo/bar/../baz", "/foo/bar"));
        assert!(!is_within_root("/Foo/bar", "/foo"));
        assert!(is_within_root("/foo/bar", "/"));
        assert!(same_path("/a/../..", "/"));
        assert!(same_path("a/b/../../..", ".."));
        assert!(same_path("../../a/../b", "../../b"));
        assert!(is_within_root("a/b", "."));
        assert!(!is_within_root("../a", "."));
        assert!(!is_within_root("../../a", ".."));
        assert!(!is_within_root("../..", ".."));
        assert!(is_within_root("../a", ".."));
        assert!(is_within_root("../..a", ".."));
        assert!(!is_within_root("/a", "."));
    }

    #[test]
    fn decodes_local_and_remote_utf8_uris_once() {
        assert!(same_path(
            "file:///C:/My%20Files/%E4%B8%AD%E6%96%87",
            r"C:\My Files\中文"
        ));
        assert!(same_path("FILE://LOCALHOST/c:/abc", "C:/abc"));
        assert!(same_path(
            "file://localhost/var/tmp/a+b%2520",
            "/var/tmp/a+b%20"
        ));
        assert!(same_path(
            "file://localhost2/share/a%23b",
            "//localhost2/share/a#b"
        ));
        assert!(same_path("file:///", "/"));
        for bad in [
            "",
            "file:/missing",
            "file://",
            "file://server",
            "file://server/",
            "file:///a%",
            "file://localhost/%2",
            "file://host/share/%gg",
            "file:///%FF",
            "file:///%00",
            "file:///a?b",
            "file:///a#b",
            "file://bad host/share",
            "a\0b",
            "remote://a/b",
        ] {
            assert!(PathIdentity::parse(bad).is_none(), "{bad}");
        }
    }

    #[test]
    fn canonicalizes_all_source_families() {
        for (canonical, aliases) in [
            ("antigravity", "agy antigravity-ide antigravity-cli"),
            ("claude", "claude-code claudecode claude-cli"),
            (
                "codebuddy",
                "codebuddy-cn workbuddy codebuddy-cli codebuddy-ide",
            ),
            ("chatgpt", "codex codex-cli openai-codex codex-desktop"),
            ("dsh", "dsh-desktop dsh-cli"),
            ("grok", "grok-cli xai"),
            ("kimi", "kimi-cli kimi-code"),
            ("pi", "pi-code pi-agent pi-coding-agent"),
            ("qoder", "qoder-cli qoder-ide"),
            ("zcode", "zcode-cli zcode-ide zai"),
            ("flock_rooms", "flock-rooms rooms flock"),
        ] {
            assert_eq!(canonical_sessiongraph_source(canonical), Some(canonical));
            for alias in aliases.split_whitespace() {
                assert_eq!(canonical_sessiongraph_source(alias), Some(canonical));
                let variant = format!(" {} \t", alias.replace('-', "_").to_uppercase());
                assert_eq!(canonical_sessiongraph_source(&variant), Some(canonical));
            }
        }
        assert_eq!(canonical_sessiongraph_source(" "), None);
        assert_eq!(canonical_sessiongraph_source("unknown"), None);
    }

    #[test]
    fn normalizes_signed_times_at_unit_boundaries() {
        for (raw, ms) in [
            (0, 0),
            (1, 1000),
            (1_700_000_000, 1_700_000_000_000),
            (99_999_999_999, 99_999_999_999_000),
            (100_000_000_000, 100_000_000_000),
            (99_999_999_999_999, 99_999_999_999_999),
            (100_000_000_000_000, 100_000_000_000),
            (99_999_999_999_999_999, 99_999_999_999_999),
            (100_000_000_000_000_000, 100_000_000_000),
            (i64::MAX, i64::MAX / 1_000_000),
        ] {
            assert_eq!(normalize_epoch_millis(raw), ms);
            assert_eq!(normalize_epoch_millis(-raw), -ms);
        }
        assert_eq!(normalize_epoch_millis(i64::MIN), i64::MIN / 1_000_000);
    }
}
