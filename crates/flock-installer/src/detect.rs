use crate::guard::has_flock_block;
use crate::paths::InstallerPaths;
use flock_core::{HarnessDetection, Result};
use std::fs;
use std::path::Path;
use std::process::Command;

/// Detects installed, applied, and running status for Antigravity, DSH Desktop,
/// and Phase 2 read-only harnesses.
pub fn detect_with_paths(paths: &InstallerPaths) -> Result<Vec<HarnessDetection>> {
    let mut results = Vec::with_capacity(6);
    results.push(detect_antigravity(paths));
    results.push(detect_dsh_desktop(paths));
    results.extend(detect_phase2_harnesses(paths));
    Ok(results)
}

fn detect_antigravity(paths: &InstallerPaths) -> HarnessDetection {
    let app_exists = paths
        .antigravity_app
        .as_ref()
        .is_some_and(|p| p.exists());
    let gemini_exists = paths.gemini_home.exists();
    let installed = gemini_exists || app_exists;

    let plugin_dir = paths.antigravity_plugin_dest();
    let applied = plugin_dir.join("plugin.json").is_file()
        && plugin_dir.join("mcp_config.json").is_file();

    let running = if paths.probe_processes {
        is_process_running("Antigravity.app/Contents/MacOS")
    } else {
        false
    };

    let details = format!(
        "gemini_home={} (exists={}), plugin_dir={} (applied={}), app_bundle={}",
        paths.gemini_home.display(),
        gemini_exists,
        plugin_dir.display(),
        applied,
        app_exists
    );

    HarnessDetection {
        id: "antigravity".to_string(),
        name: "Antigravity".to_string(),
        installed,
        applied,
        running,
        details,
        phase2: false,
    }
}

fn detect_dsh_desktop(paths: &InstallerPaths) -> HarnessDetection {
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
        id: "dsh_desktop".to_string(),
        name: "DeepSeek Harness Desktop".to_string(),
        installed,
        applied,
        running,
        details,
        phase2: false,
    }
}

fn detect_phase2_harnesses(paths: &InstallerPaths) -> Vec<HarnessDetection> {
    let path_env = paths.path_env.as_deref();

    let claude_dir = paths.home_dir.join(".claude");
    let claude_bin = find_binary_in_path("claude", path_env);
    let claude_installed = claude_dir.exists() || claude_bin.is_some();

    let codex_dir = paths.home_dir.join(".codex");
    let codex_bin = find_binary_in_path("codex", path_env);
    let codex_installed = codex_dir.exists() || codex_bin.is_some();

    let opencode_dir = paths.home_dir.join(".config").join("opencode");
    let opencode_bin = find_binary_in_path("opencode", path_env);
    let opencode_installed = opencode_dir.exists() || opencode_bin.is_some();

    let gemini_cli_dir = paths.gemini_home.join("antigravity-cli");
    let gemini_settings = paths.gemini_home.join("settings.json");
    let gemini_bin = find_binary_in_path("gemini", path_env);
    let gemini_installed =
        gemini_cli_dir.exists() || gemini_settings.exists() || gemini_bin.is_some();

    vec![
        HarnessDetection {
            id: "claude".to_string(),
            name: "Claude Code".to_string(),
            installed: claude_installed,
            applied: false,
            running: false,
            details: phase2_details("Claude Code", &claude_dir, claude_bin.as_deref()),
            phase2: true,
        },
        HarnessDetection {
            id: "codex".to_string(),
            name: "Codex".to_string(),
            installed: codex_installed,
            applied: false,
            running: false,
            details: phase2_details("Codex", &codex_dir, codex_bin.as_deref()),
            phase2: true,
        },
        HarnessDetection {
            id: "opencode".to_string(),
            name: "OpenCode".to_string(),
            installed: opencode_installed,
            applied: false,
            running: false,
            details: phase2_details("OpenCode", &opencode_dir, opencode_bin.as_deref()),
            phase2: true,
        },
        HarnessDetection {
            id: "gemini".to_string(),
            name: "Gemini CLI".to_string(),
            installed: gemini_installed,
            applied: false,
            running: false,
            details: phase2_details("Gemini CLI", &gemini_cli_dir, gemini_bin.as_deref()),
            phase2: true,
        },
    ]
}

fn phase2_details(label: &str, config_dir: &Path, bin_path: Option<&Path>) -> String {
    let mut parts = Vec::new();
    if config_dir.exists() {
        parts.push(format!("config={}", config_dir.display()));
    }
    if let Some(bin) = bin_path {
        parts.push(format!("bin={}", bin.display()));
    }
    if parts.is_empty() {
        format!("Phase 2 read-only detection: {label} not found")
    } else {
        format!(
            "Phase 2 read-only detection ({}): {}",
            label,
            parts.join(", ")
        )
    }
}

fn find_binary_in_path(bin_name: &str, path_env: Option<&str>) -> Option<std::path::PathBuf> {
    let path_str = path_env?;
    for dir in std::env::split_paths(path_str) {
        let candidate = dir.join(bin_name);
        if candidate.is_file() {
            return Some(candidate);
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
