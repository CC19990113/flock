//! Shared workspace path normalization for Kimi session discovery and routing.
//!
//! The values come from Kimi JSON files and caller routing requests, so they may use
//! either Windows or POSIX separators regardless of the host platform.

/// Normalizes a workspace path while preserving its display casing.
///
/// Windows verbatim prefixes are removed, separators are made uniform, redundant
/// components are folded, and `..` never escapes an absolute root. Exactly two
/// leading separators with at least a server and share identify a UNC path. Three
/// or more leading `/` characters remain a POSIX root path.
pub(crate) fn normalize_workspace_path(path: &str) -> String {
    let raw = path.trim().replace('\\', "/");
    let mut rest = raw.as_str();
    let mut prefix = String::new();
    let mut verbatim_unc = false;
    if let Some(stripped) = rest.strip_prefix("//?/") {
        rest = stripped;
        if rest
            .get(..4)
            .is_some_and(|s| s.eq_ignore_ascii_case("UNC/"))
        {
            rest = &rest[4..];
            verbatim_unc = true;
        }
    }

    let unc = verbatim_unc || (rest.starts_with("//") && !rest.starts_with("///"));
    if rest.as_bytes().first().is_some_and(u8::is_ascii_alphabetic)
        && rest.as_bytes().get(1) == Some(&b':')
    {
        prefix = rest[..2].to_ascii_uppercase();
        rest = &rest[2..];
    }
    let absolute = verbatim_unc || rest.starts_with('/');
    if absolute {
        prefix.push('/');
    }

    let mut parts = rest.split('/').filter(|p| !p.is_empty() && *p != ".");
    let mut components = Vec::new();
    if unc {
        let mut candidate = parts.clone();
        if let (Some(server), Some(share)) = (candidate.next(), candidate.next())
            && server != ".."
            && share != ".."
        {
            prefix.push('/');
            components.extend([server, share]);
            parts = candidate;
        }
    }
    let root_len = components.len();
    for part in parts {
        if part != ".." {
            components.push(part);
        } else if components.len() > root_len && components.last() != Some(&"..") {
            components.pop();
        } else if !absolute {
            components.push("..");
        }
    }
    // A bare drive prefix is relative to that drive's current directory.
    prefix.push_str(&components.join("/"));
    prefix
}

/// Returns a stable comparison/deduplication key for a workspace path.
pub(crate) fn workspace_key(path: &str) -> String {
    let normalized = normalize_workspace_path(path);
    if cfg!(any(windows, target_os = "macos")) {
        normalized.to_ascii_lowercase()
    } else {
        normalized
    }
}

/// Compares workspace paths using the shared normalization policy.
pub(crate) fn workspace_matches(a: &str, b: &str) -> bool {
    let na = workspace_key(a);
    let nb = workspace_key(b);
    !na.is_empty() && na == nb
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalizes_posix_and_dot_components() {
        assert_eq!(normalize_workspace_path("///a//./b/"), "/a/b");
        assert_eq!(normalize_workspace_path("/a/b/../../c"), "/c");
        assert_eq!(normalize_workspace_path("/../a"), "/a");
    }

    #[test]
    fn preserves_true_unc_roots() {
        assert_eq!(
            normalize_workspace_path("//server/share//a/./b/"),
            "//server/share/a/b"
        );
        assert_eq!(
            normalize_workspace_path(r"\\server\share\dir"),
            "//server/share/dir"
        );
        assert_eq!(
            normalize_workspace_path(r"\\?\UNC\srv\share\dir"),
            "//srv/share/dir"
        );
    }

    #[test]
    fn strips_verbatim_drive_and_keeps_drive_root() {
        assert_eq!(normalize_workspace_path(r"\\?\C:\foo\bar\"), "C:/foo/bar");
        assert_eq!(normalize_workspace_path(r"C:\"), "C:/");
        assert_eq!(normalize_workspace_path(r"C:\foo\..\bar"), "C:/bar");
    }

    #[test]
    fn relative_parent_components_do_not_disappear() {
        assert_eq!(normalize_workspace_path("a/../b"), "b");
        assert_eq!(normalize_workspace_path("../../b"), "../../b");
    }

    #[test]
    fn honors_root_boundaries_and_unicode() {
        for (input, expected) in [
            ("//server//share", "//server/share"),
            ("//server/share/../../a", "//server/share/a"),
            ("//?/UNC/主机/共享/a/../../b", "//主机/共享/b"),
            ("//?/c:/../folder", "C:/folder"),
            ("c:", "C:"),
            ("c:foo/../bar", "C:bar"),
            ("C:/a/../..", "C:/"),
            ("////a//../b/", "/b"),
            ("..", ".."),
            ("../x/../../a", "../../a"),
            ("/中文/😀/./目录", "/中文/😀/目录"),
            ("//server", "/server"),
        ] {
            assert_eq!(normalize_workspace_path(input), expected, "{input}");
        }
        assert!(workspace_matches("///a//./b/", "/a/b"));
        assert!(workspace_matches(
            r"\\?\UNC\srv\share\dir",
            "//srv/share/dir/"
        ));
        assert!(!workspace_matches("//a/b", "/a/b"));
        assert!(!workspace_matches("C:", "C:/"));
        assert!(!workspace_matches("", ""));
    }
}
