use crate::guard::{has_flock_block, json_has_key_path, toml_has_table_path};
use crate::paths::InstallerPaths;
use crate::registry::{HARNESS_REGISTRY, HarnessDescriptor, HarnessIntegrationKind};
use flock_core::paths::read_auth_token;
use flock_core::{HarnessDetection, HarnessTarget, Result};
use std::fs;
use std::path::{Path, PathBuf};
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
        .is_some_and(|m| m.file_type().is_symlink())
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
    let path_env = paths.path_env.as_deref();
    let bin_path = desc
        .cli_binary
        .and_then(|bin| find_binary_in_path(bin, path_env));
    let config_path = desc
        .config_path(paths)
        .unwrap_or_else(|| paths.home_dir.clone());
    let config_exists = config_path.is_file();

    let extra_dir_exists = match desc.target {
        HarnessTarget::ClaudeCode => paths.claude_dir().exists(),
        HarnessTarget::Codex => paths.codex_dir().exists(),
        HarnessTarget::OpenCode => paths.opencode_dir().exists(),
        HarnessTarget::GeminiCli => paths.gemini_cli_dir().exists(),
        _ => false,
    };

    let installed = config_exists || extra_dir_exists || bin_path.is_some();

    let raw_bytes = fs::read(&config_path).ok();
    let entry_present = raw_bytes.as_deref().is_some_and(has_flock_entry);
    let token_synced = !entry_present
        || raw_bytes
            .as_deref()
            .is_some_and(|bytes| config_has_current_token(paths, bytes));
    let applied = entry_present && token_synced;

    let details = format_config_details(
        &config_path,
        config_exists,
        applied,
        entry_present && !token_synced,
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
    if let Some(bin) = bin_path {
        parts.push(format!("bin={}", bin.display()));
    }
    parts.join(", ")
}

fn find_binary_in_path(bin_name: &str, path_env: Option<&str>) -> Option<PathBuf> {
    let path_str = path_env?;
    for dir in std::env::split_paths(path_str) {
        #[cfg(windows)]
        {
            for ext in ["", ".exe", ".cmd", ".bat"] {
                let candidate = dir.join(format!("{bin_name}{ext}"));
                if candidate.is_file() {
                    return Some(candidate);
                }
            }
        }
        #[cfg(not(windows))]
        {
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
