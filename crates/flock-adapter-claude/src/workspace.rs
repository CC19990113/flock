//! Workspace paths in Claude logs can come from a different OS than the scanner.

fn drive_absolute(path: &str) -> bool {
    matches!(path.as_bytes(), [drive, b':', b'/', ..] if drive.is_ascii_alphabetic())
}

// Decode only local file URLs. An encoded separator must not introduce a
// different root, and malformed escapes must not alias another workspace.
fn local_file_path(path: &str) -> Option<String> {
    if !path.starts_with('/') || path.starts_with("//") || path.contains(['?', '#', '\\']) {
        return None;
    }
    let mut parts = path.split('%');
    let mut bytes = parts.next()?.as_bytes().to_vec();
    for part in parts {
        let (hex, rest) = part.split_at_checked(2)?;
        if !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
            return None;
        }
        let byte = u8::from_str_radix(hex, 16).ok()?;
        if matches!(byte, b'/' | b'\\' | 0) {
            return None;
        }
        bytes.push(byte);
        bytes.extend_from_slice(rest.as_bytes());
    }
    let mut decoded = String::from_utf8(bytes).ok()?;
    if matches!(decoded.as_bytes(), [b'/', drive, b':', ..] if drive.is_ascii_alphabetic()) {
        decoded.remove(0);
        if !drive_absolute(&decoded) {
            return None;
        }
    }
    Some(decoded)
}

/// Reject project slugs and relative paths without probing the local filesystem.
pub(crate) fn normalize_workspace(path: &str) -> Option<String> {
    let raw = path.trim();
    if raw.contains('\0') {
        return None;
    }
    let slashes = if let Some(local) = raw.strip_prefix("file://") {
        local_file_path(local)?
    } else {
        raw.replace('\\', "/")
    };
    let (path, unc) = if let Some(rest) = slashes.strip_prefix("//?/") {
        let (kind, tail) = rest.split_once('/')?;
        if kind.eq_ignore_ascii_case("unc") {
            (tail, true)
        } else if drive_absolute(rest) {
            (rest, false)
        } else {
            return None;
        }
    } else {
        // Three or more leading POSIX slashes denote the ordinary root.
        (
            slashes.as_str(),
            slashes.starts_with("//") && !slashes.starts_with("///"),
        )
    };

    let mut parts = path.split('/').filter(|part| !part.is_empty());
    let mut normalized = if unc {
        let server = parts.next()?;
        let share = parts.next()?;
        if [server, share]
            .iter()
            .any(|part| matches!(part.trim(), "" | "." | "..") || part.contains(['?', ':']))
        {
            return None;
        }
        format!("//{server}/{share}")
    } else if drive_absolute(path) {
        format!("{}/", parts.next()?)
    } else if raw.starts_with('/') || raw.starts_with("file:///") {
        // A single leading backslash is relative to the current Windows drive.
        String::from("/")
    } else {
        return None;
    };
    for part in parts.filter(|&part| part != ".") {
        if !normalized.ends_with('/') {
            normalized.push('/');
        }
        normalized.push_str(part);
    }
    Some(normalized)
}

pub(crate) fn workspace_key(path: &str) -> Option<String> {
    let mut key = normalize_workspace(path)?;
    if cfg!(any(windows, target_os = "macos")) || drive_absolute(&key) || key.starts_with("//") {
        key.make_ascii_lowercase();
    }
    Some(key)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalizes_windows_paths_independently_of_host_platform() {
        for (input, expected) in [
            (r"\\?\C:\", "C:/"),
            (r" C:\Work//资料\ ", "C:/Work/资料"),
            (r"//?/C:/Work\资料/", "C:/Work/资料"),
            (r"\\Server\Share\", "//Server/Share"),
            (r"\\?\UNC\Server\Share\A", "//Server/Share/A"),
            (r"//?/uNc/Server\Share//A/", "//Server/Share/A"),
            ("/", "/"),
            ("/Users//Dev/项目/", "/Users/Dev/项目"),
        ] {
            assert_eq!(normalize_workspace(input).as_deref(), Some(expected));
        }
        assert_eq!(workspace_key(r"\\?\D:\Work"), workspace_key("d:/work/"));
        assert_eq!(
            workspace_key(r"\\?\UNC\Server\Share\A"),
            workspace_key("//server/share/a")
        );
        assert_ne!(
            workspace_key("//server/share"),
            workspace_key("/server/share")
        );
    }

    #[test]
    fn posix_and_local_file_paths_do_not_route_to_another_workspace() {
        assert_ne!(
            workspace_key("///server/share/dir"),
            workspace_key("//server/share/dir")
        );
        assert_eq!(normalize_workspace("///a//./b/").as_deref(), Some("/a/b"));
        assert_eq!(
            workspace_key("file:///C:/Work/Repo"),
            workspace_key(r"c:\Work\Repo")
        );
        assert_eq!(
            normalize_workspace("file:///C:/Work/My%20Repo").as_deref(),
            Some("C:/Work/My Repo")
        );
        for bad in [
            "file:relative",
            "file:///C:repo",
            "file:///C:/bad%00dir",
            "file:///C:/bad%FF",
        ] {
            assert_eq!(workspace_key(bad), None);
        }
    }

    #[test]
    fn rejects_slugs_relative_paths_and_device_namespaces() {
        for input in [
            "",
            "-Users-dev-repo",
            "C--Work",
            "../repo",
            r".\repo",
            r"\repo",
            "C:",
            "C:repo",
            "//server",
            r"\\.\pipe\app",
            r"\\?\UNC\server",
            r"\\?\C:repo",
            r"\\?\other\repo",
            "//../share",
            "//server/../share",
            "/bad\0path",
        ] {
            assert_eq!(workspace_key(input), None, "{input:?}");
        }
    }
}
