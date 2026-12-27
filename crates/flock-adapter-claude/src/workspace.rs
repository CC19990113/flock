//! Workspace paths in Claude logs can come from a different OS than the scanner.

fn drive_absolute(path: &str) -> bool {
    matches!(path.as_bytes(), [drive, b':', b'/', ..] if drive.is_ascii_alphabetic())
}

/// Reject project slugs and relative paths without probing the local filesystem.
pub(crate) fn normalize_workspace(path: &str) -> Option<String> {
    let raw = path.trim();
    if raw.contains('\0') {
        return None;
    }
    let slashes = raw.replace('\\', "/");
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
        (slashes.as_str(), slashes.starts_with("//"))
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
    } else if raw.starts_with('/') {
        // A single leading backslash is relative to the current Windows drive.
        String::from("/")
    } else {
        return None;
    };
    for part in parts {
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
