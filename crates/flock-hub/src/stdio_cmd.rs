use std::collections::HashSet;
use std::path::{Path, PathBuf};

fn collect_cli_search_dirs() -> Vec<PathBuf> {
    let mut candidates: Vec<PathBuf> = Vec::new();
    if let Some(path_var) = std::env::var_os("PATH") {
        candidates.extend(std::env::split_paths(&path_var));
    }
    let home = flock_core::paths::user_home_dir();
    candidates.extend(flock_core::paths::extra_cli_bin_dirs(&home));
    candidates
}

fn find_binary_in_search_paths(binary_name: &str) -> Option<PathBuf> {
    let candidates = collect_cli_search_dirs();
    find_binary_in_dirs(binary_name, &candidates, cfg!(windows))
}

pub(crate) fn resolve_stdio_command(command: &str, args: &[String]) -> (PathBuf, Vec<String>) {
    let resolved = find_binary_in_search_paths(command).unwrap_or_else(|| PathBuf::from(command));
    #[cfg(windows)]
    {
        if is_windows_batch_file(&resolved) {
            let candidates = collect_cli_search_dirs();
            if let Some((prog, mut new_args)) =
                unwrap_windows_cmd_shim(&resolved, &candidates, true)
            {
                new_args.extend_from_slice(args);
                return (prog, new_args);
            }
        }
    }
    (resolved, args.to_vec())
}

#[cfg(any(windows, test))]
fn is_windows_batch_file(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|ext| ext.eq_ignore_ascii_case("cmd") || ext.eq_ignore_ascii_case("bat"))
}

#[cfg(any(windows, test))]
fn collect_cmd_tokens(content: &str) -> Vec<&str> {
    // Collect double-quoted tokens first, then whitespace tokens.
    let mut tokens = Vec::new();
    let mut rest = content;
    while let Some(start) = rest.find('"') {
        let after = &rest[start + 1..];
        if let Some(end) = after.find('"') {
            tokens.push(&after[..end]);
            rest = &after[end + 1..];
        } else {
            break;
        }
    }
    tokens.extend(content.split_whitespace());
    tokens
}

#[cfg(any(windows, test))]
fn resolve_dp0_target(
    cmd_dir: &Path,
    tokens: &[&str],
    extensions: &[&str],
    skip_file_names: &[&str],
) -> Option<PathBuf> {
    for tok in tokens {
        let clean = tok.trim_matches('"').trim();
        let lower = clean.to_ascii_lowercase();
        if !extensions.iter().any(|ext| lower.ends_with(ext)) {
            continue;
        }
        let rel = if let Some(idx) = lower.find("%dp0%") {
            &clean[idx + 5..]
        } else if let Some(idx) = lower.find("%~dp0") {
            &clean[idx + 5..]
        } else {
            continue;
        };

        let mut candidate = cmd_dir.to_path_buf();
        for seg in rel.split(['\\', '/']) {
            match seg {
                "" | "." => {}
                ".." => {
                    candidate.pop();
                }
                other => candidate.push(other),
            }
        }
        if candidate.is_file() {
            let skipped = candidate
                .file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|name| {
                    skip_file_names
                        .iter()
                        .any(|skip| name.eq_ignore_ascii_case(skip))
                });
            if !skipped {
                return Some(candidate);
            }
        }
    }
    None
}

#[cfg(any(windows, test))]
fn unwrap_node_cmd_shim_from_content(
    cmd_dir: &Path,
    content: &str,
    tokens: &[&str],
    search_dirs: &[PathBuf],
    windows_mode: bool,
) -> Option<(PathBuf, Vec<String>)> {
    if !content.to_ascii_lowercase().contains("node") {
        return None;
    }

    let script = resolve_dp0_target(cmd_dir, tokens, &[".js", ".mjs", ".cjs"], &[])?;
    let local_node = cmd_dir.join(if windows_mode { "node.exe" } else { "node" });
    let node_bin = if (windows_mode && local_node.is_file())
        || (!windows_mode && is_executable_file(&local_node))
    {
        local_node
    } else {
        find_binary_in_dirs("node", search_dirs, windows_mode)?
    };

    Some((node_bin, vec![script.to_string_lossy().into_owned()]))
}

/// Unwrap a Windows `.cmd`/`.bat` shim directly to a native executable so BatBadBut
/// (`\r`/`\n` rejection in batch arguments) never blocks multiline arguments.
#[cfg(any(windows, test))]
fn unwrap_windows_cmd_shim(
    cmd_path: &Path,
    search_dirs: &[PathBuf],
    windows_mode: bool,
) -> Option<(PathBuf, Vec<String>)> {
    let cmd_dir = cmd_path.parent()?;
    let bytes = std::fs::read(cmd_path).ok()?;
    let limit = bytes.len().min(32 * 1024);
    let content = String::from_utf8_lossy(&bytes[..limit]);
    let tokens = collect_cmd_tokens(&content);

    // Check Node (.js/.mjs/.cjs) shims first so `IF EXIST "%dp0%\node.exe"` never shadows the script.
    if let Some(unwrapped) =
        unwrap_node_cmd_shim_from_content(cmd_dir, &content, &tokens, search_dirs, windows_mode)
    {
        return Some(unwrapped);
    }

    let exe = resolve_dp0_target(
        cmd_dir,
        &tokens,
        &[".exe", ".com"],
        &["node.exe", "node.com"],
    )?;
    Some((exe, Vec::new()))
}

fn find_binary_in_dirs(
    binary_name: &str,
    dirs: &[PathBuf],
    windows_mode: bool,
) -> Option<PathBuf> {
    let mut seen = HashSet::new();
    for dir in dirs {
        if !seen.insert(dir.clone()) {
            continue;
        }
        if windows_mode {
            for ext in [".exe", ".cmd", ".bat", ".com"] {
                let candidate = dir.join(format!("{binary_name}{ext}"));
                if candidate.is_file() {
                    return Some(candidate);
                }
            }
        } else {
            let full = dir.join(binary_name);
            if is_executable_file(&full) {
                return Some(full);
            }
        }
    }
    None
}

fn is_executable_file(path: &Path) -> bool {
    let Ok(meta) = std::fs::metadata(path) else {
        return false;
    };
    if !meta.is_file() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        meta.permissions().mode() & 0o111 != 0
    }
    #[cfg(not(unix))]
    {
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unwraps_windows_node_cmd_shim_and_appends_caller_args() {
        let tmp = tempfile::tempdir().unwrap();
        let npm_dir = tmp.path().join("npm");
        let pkg_dir = npm_dir.join("node_modules").join("demo-mcp").join("bin");
        let node_dir = tmp.path().join("nodejs");
        std::fs::create_dir_all(&pkg_dir).unwrap();
        std::fs::create_dir_all(&node_dir).unwrap();

        let script = pkg_dir.join("server.js");
        std::fs::write(&script, "console.log('ok');\n").unwrap();
        let node_exe = node_dir.join("node.exe");
        std::fs::write(&node_exe, "MZ").unwrap();

        let cmd_shim = npm_dir.join("demo-mcp.cmd");
        std::fs::write(
            &cmd_shim,
            "@ECHO off\r\nIF EXIST \"%dp0%\\node.exe\" (\r\n  \"%dp0%\\node.exe\" \"%dp0%\\node_modules\\demo-mcp\\bin\\server.js\" %*\r\n) ELSE (\r\n  node \"%dp0%\\node_modules\\demo-mcp\\bin\\server.js\" %*\r\n)\r\n",
        )
        .unwrap();

        assert!(is_windows_batch_file(&cmd_shim));
        let (prog, mut unwrapped_args) =
            unwrap_windows_cmd_shim(&cmd_shim, &[node_dir], true).unwrap();
        unwrapped_args.extend_from_slice(&["--stdio".to_string()]);
        assert_eq!(prog, node_exe);
        assert_eq!(
            unwrapped_args,
            vec![script.to_string_lossy().into_owned(), "--stdio".to_string()]
        );
    }
}
