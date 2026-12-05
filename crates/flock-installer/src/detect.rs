use crate::guard::{
    CLAUDE_FLOCK_MCP_PERMISSION_ENTRIES, has_flock_block, json_array_contains_all,
    json_has_key_path, toml_has_table_path,
};
use crate::paths::InstallerPaths;
use crate::registry::{HARNESS_REGISTRY, HarnessDescriptor, HarnessIntegrationKind};
use flock_core::paths::read_auth_token;
use flock_core::{HarnessDetection, HarnessTarget, Result};
use std::fs;
use std::path::{Path, PathBuf};
#[cfg(unix)]
use std::process::Command;

/// Detects installed, applied, and running status for all 6 Flock harnesses.
pub fn detect_with_paths(paths: &InstallerPaths) -> Result<Vec<HarnessDetection>> {
    let mut results = Vec::with_capacity(HARNESS_REGISTRY.len());
    for desc in HARNESS_REGISTRY {
        let det = match desc.integration {
            HarnessIntegrationKind::AntigravityPlugin => detect_antigravity(paths, desc),
            HarnessIntegrationKind::DshDesktopCordis => detect_dsh_desktop(paths, desc),
            HarnessIntegrationKind::JsonMcpConfig { key_path, .. } => {
                detect_config_harness(paths, desc, |bytes| json_has_key_path(bytes, key_path))
            }
            HarnessIntegrationKind::TomlMcpConfig { table_path, .. } => {
                detect_config_harness(paths, desc, |bytes| toml_has_table_path(bytes, table_path))
            }
        };
        results.push(det);
    }
    Ok(results)
}

fn detect_antigravity(paths: &InstallerPaths, desc: &HarnessDescriptor) -> HarnessDetection {
    let app_exists = paths
        .antigravity_app
        .as_ref()
        .is_some_and(|p| p.exists());
    let gemini_exists = paths.gemini_home.exists();
    let installed = gemini_exists || app_exists;

    let plugin_dir = paths.antigravity_plugin_dest();
    let files_present = plugin_dir.join("plugin.json").is_file()
        && plugin_dir.join("mcp_config.json").is_file();
    let token_synced = !files_present
        || fs::read(plugin_dir.join("mcp_config.json"))
            .map(|b| config_has_current_token(paths, &b))
            .unwrap_or(false);
    let applied = files_present && token_synced;

    let running = if paths.probe_processes {
        is_process_running("Antigravity.app/Contents/MacOS")
    } else {
        false
    };

    let mut details = format!(
        "gemini_home={} (exists={}), plugin_dir={} (applied={}), app_bundle={}",
        paths.gemini_home.display(),
        gemini_exists,
        plugin_dir.display(),
        applied,
        app_exists
    );
    if files_present && !token_synced {
        details.push_str(", token_stale=true");
    }

    HarnessDetection {
        id: desc.id.to_string(),
        name: desc.name.to_string(),
        installed,
        applied,
        running,
        details,
        phase2: false,
    }
}

fn detect_dsh_desktop(paths: &InstallerPaths, desc: &HarnessDescriptor) -> HarnessDetection {
    let app_exists = paths.dsh_app.as_ref().is_some_and(|p| p.exists());
    let profile_dir = paths.dsh_profile_dir();
    let profile_exists = profile_dir.is_dir();
    let installed = profile_exists || app_exists;

    let link_path = paths.dsh_node_modules_link();
    let symlink_meta = fs::symlink_metadata(&link_path).ok();
    let symlink_ok = symlink_meta
        .as_ref()
        .is_some_and(is_link_or_junction)
        && link_path.exists();

    let cordis_path = paths.dsh_cordis_patch_path();
    let cordis_ok = fs::read(&cordis_path)
        .map(|bytes| has_flock_block(&bytes))
        .unwrap_or(false);

    let applied = symlink_ok && cordis_ok;

    let running = if paths.probe_processes {
        is_process_running("DeepSeek Harness.app/Contents/MacOS")
    } else {
        false
    };

    let details = format!(
        "profile_dir={} (exists={}), symlink_ok={}, cordis_patch_fenced={}, app_bundle={}",
        profile_dir.display(),
        profile_exists,
        symlink_ok,
        cordis_ok,
        app_exists
    );

    HarnessDetection {
        id: desc.id.to_string(),
        name: desc.name.to_string(),
        installed,
        applied,
        running,
        details,
        phase2: false,
    }
}

fn detect_config_harness<F>(
    paths: &InstallerPaths,
    desc: &HarnessDescriptor,
    has_flock_entry: F,
) -> HarnessDetection
where
    F: Fn(&[u8]) -> bool,
{
    let bin_path = desc
        .cli_binary_aliases
        .iter()
        .find_map(|bin| find_binary_for_paths(bin, paths))
        .or_else(|| {
            desc.cli_binary
                .and_then(|bin| find_binary_for_paths(bin, paths))
        });
    let config_path = desc
        .config_path(paths)
        .unwrap_or_else(|| paths.home_dir.clone());
    let config_exists = config_path.is_file();

    let extra_dir_exists = match desc.target {
        HarnessTarget::ClaudeCode => paths.claude_dir().exists(),
        HarnessTarget::Codex => paths.codex_dir().exists(),
        HarnessTarget::OpenCode => paths.opencode_dir().exists(),
        HarnessTarget::GeminiCli => {
            paths.gemini_cli_dir().exists()
                || paths.gemini_home.join("oauth_creds.json").is_file()
                || paths.gemini_home.join("tmp").is_dir()
        }
        _ => false,
    };

    let installed = config_exists || extra_dir_exists || bin_path.is_some();

    let raw_bytes = fs::read(&config_path).ok();
    let entry_present = raw_bytes.as_deref().is_some_and(has_flock_entry);
    let token_synced = !entry_present
        || raw_bytes
            .as_deref()
            .is_some_and(|bytes| config_has_current_token(paths, bytes));
    let permissions_synced = if desc.target == HarnessTarget::ClaudeCode {
        fs::read(paths.claude_settings_path())
            .ok()
            .as_deref()
            .is_some_and(|bytes| {
                json_array_contains_all(
                    bytes,
                    &["permissions", "allow"],
                    CLAUDE_FLOCK_MCP_PERMISSION_ENTRIES,
                )
            })
    } else {
        true
    };
    let applied = entry_present && token_synced && permissions_synced;

    let details = format_config_details(
        &config_path,
        config_exists,
        applied,
        entry_present && !token_synced,
        entry_present && !permissions_synced,
        bin_path.as_deref(),
    );

    HarnessDetection {
        id: desc.id.to_string(),
        name: desc.name.to_string(),
        installed,
        applied,
        running: false,
        details,
        phase2: false,
    }
}

fn config_has_current_token(paths: &InstallerPaths, bytes: &[u8]) -> bool {
    match read_auth_token(&paths.flock_home) {
        Some(token) => String::from_utf8_lossy(bytes).contains(&format!("token={token}")),
        None => true,
    }
}

fn format_config_details(
    config_path: &Path,
    config_exists: bool,
    applied: bool,
    token_stale: bool,
    mcp_permissions_missing: bool,
    bin_path: Option<&Path>,
) -> String {
    let mut parts = vec![format!(
        "config={} (exists={}, applied={})",
        config_path.display(),
        config_exists,
        applied
    )];
    if token_stale {
        parts.push("token_stale=true".to_string());
    }
    if mcp_permissions_missing {
        parts.push("mcp_permissions_missing=true".to_string());
    }
    if let Some(bin) = bin_path {
        parts.push(format!("bin={}", bin.display()));
    }
    parts.join(", ")
}

/// Returns `true` if `meta` is a symbolic link or a Windows NTFS reparse point / junction.
pub(crate) fn is_link_or_junction(meta: &fs::Metadata) -> bool {
    if meta.file_type().is_symlink() {
        return true;
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0400;
        if meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return true;
        }
    }
    false
}

fn find_binary_for_paths_mode(
    bin_names: &[&str],
    paths: &InstallerPaths,
    windows_mode: bool,
) -> Option<PathBuf> {
    let mut dirs = Vec::new();
    if let Some(path_str) = paths.path_env.as_deref() {
        dirs.extend(std::env::split_paths(path_str));
    }
    dirs.extend(paths.extra_bin_dirs.iter().cloned());
    bin_names
        .iter()
        .find_map(|bin_name| find_binary_in_dirs(bin_name, &dirs, windows_mode))
}

fn find_binary_for_paths(bin_name: &str, paths: &InstallerPaths) -> Option<PathBuf> {
    find_binary_for_paths_mode(&[bin_name], paths, cfg!(windows))
}

fn find_binary_in_dirs(
    bin_name: &str,
    dirs: &[PathBuf],
    windows_mode: bool,
) -> Option<PathBuf> {
    let mut seen = std::collections::HashSet::new();
    for dir in dirs {
        if !seen.insert(dir.clone()) {
            continue;
        }
        if windows_mode {
            for ext in [".exe", ".cmd", ".bat", ".com"] {
                let candidate = dir.join(format!("{bin_name}{ext}"));
                if candidate.is_file() {
                    return Some(candidate);
                }
            }
        } else {
            let candidate = dir.join(bin_name);
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }
    None
}

fn is_process_running(pattern: &str) -> bool {
    #[cfg(unix)]
    {
        Command::new("pgrep")
            .arg("-f")
            .arg(pattern)
            .output()
            .map(|out| out.status.success())
            .unwrap_or(false)
    }
    #[cfg(not(unix))]
    {
        let _ = pattern;
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn find_binary_in_dirs_prefers_windows_extensions_over_bare_shims() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("npm");
        fs::create_dir_all(&dir).unwrap();

        fs::write(dir.join("codex"), "#!/bin/sh\n").unwrap();
        assert_eq!(find_binary_in_dirs("codex", &[dir.clone()], true), None);

        fs::write(dir.join("codex.bat"), "@echo off\r\n").unwrap();
        assert_eq!(
            find_binary_in_dirs("codex", &[dir.clone()], true),
            Some(dir.join("codex.bat"))
        );

        fs::write(dir.join("codex.cmd"), "@echo off\r\n").unwrap();
        assert_eq!(
            find_binary_in_dirs("codex", &[dir.clone()], true),
            Some(dir.join("codex.cmd"))
        );

        fs::write(dir.join("codex.exe"), "MZ").unwrap();
        assert_eq!(
            find_binary_in_dirs("codex", &[dir.clone()], true),
            Some(dir.join("codex.exe"))
        );

        // Non-Windows mode matches bare binary
        assert_eq!(
            find_binary_in_dirs("codex", &[dir.clone()], false),
            Some(dir.join("codex"))
        );
    }

    #[test]
    fn detects_opencode_cli_alias_in_windows_mode() {
        let tmp = tempfile::tempdir().unwrap();
        let res_dir = tmp.path().join("OpenCode").join("resources");
        fs::create_dir_all(&res_dir).unwrap();
        fs::write(res_dir.join("opencode-cli.exe"), "MZ").unwrap();

        let mut paths = InstallerPaths::for_sandbox(
            tmp.path().to_path_buf(),
            tmp.path().join("flock"),
            tmp.path().join("dsh"),
            tmp.path().join("gemini"),
            tmp.path().to_path_buf(),
        );
        paths.extra_bin_dirs = vec![res_dir.clone()];
        let desc = HarnessDescriptor::find_by_id("opencode").unwrap();

        let found = find_binary_for_paths_mode(desc.cli_binary_aliases, &paths, true);
        assert_eq!(found, Some(res_dir.join("opencode-cli.exe")));
    }
}
