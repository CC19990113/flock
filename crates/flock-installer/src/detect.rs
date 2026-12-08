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
#[cfg(any(unix, windows))]
use std::process::Command;

#[derive(Debug, Clone, PartialEq, Eq)]
struct ProcessEntry {
    tty: String,
    args: String,
}

/// Detects installed, applied, and running status for all 6 Flock harnesses.
pub fn detect_with_paths(paths: &InstallerPaths) -> Result<Vec<HarnessDetection>> {
    let processes = if paths.probe_processes {
        snapshot_processes()
    } else {
        Vec::new()
    };

    let mut results = Vec::with_capacity(HARNESS_REGISTRY.len());
    for desc in HARNESS_REGISTRY {
        results.push(detect_descriptor_with_processes(paths, desc, &processes));
    }
    Ok(results)
}

pub(crate) fn detect_descriptor_with_paths(
    paths: &InstallerPaths,
    desc: &HarnessDescriptor,
) -> HarnessDetection {
    let processes = if paths.probe_processes {
        snapshot_processes()
    } else {
        Vec::new()
    };
    detect_descriptor_with_processes(paths, desc, &processes)
}

fn detect_descriptor_with_processes(
    paths: &InstallerPaths,
    desc: &HarnessDescriptor,
    processes: &[ProcessEntry],
) -> HarnessDetection {
    match desc.integration {
        HarnessIntegrationKind::AntigravityPlugin => detect_antigravity(paths, desc, processes),
        HarnessIntegrationKind::DshDesktopCordis => detect_dsh_desktop(paths, desc, processes),
        HarnessIntegrationKind::JsonMcpConfig { key_path, .. } => {
            detect_config_harness(paths, desc, processes, |bytes| {
                json_has_key_path(bytes, key_path)
            })
        }
        HarnessIntegrationKind::TomlMcpConfig { table_path, .. } => {
            detect_config_harness(paths, desc, processes, |bytes| {
                toml_has_table_path(bytes, table_path)
            })
        }
    }
}

fn find_harness_cli_binary(desc: &HarnessDescriptor, paths: &InstallerPaths) -> Option<PathBuf> {
    desc.cli_binary_aliases
        .iter()
        .find_map(|bin| find_binary_for_paths(bin, paths))
        .or_else(|| {
            desc.cli_binary
                .and_then(|bin| find_binary_for_paths(bin, paths))
        })
}

fn detect_antigravity(
    paths: &InstallerPaths,
    desc: &HarnessDescriptor,
    processes: &[ProcessEntry],
) -> HarnessDetection {
    let app_exists = paths
        .antigravity_app
        .as_ref()
        .is_some_and(|p| p.exists());
    let gemini_exists = paths.gemini_home.exists();
    let bin_path = find_harness_cli_binary(desc, paths);
    let installed = gemini_exists || app_exists || bin_path.is_some();

    let plugin_dir = paths.antigravity_plugin_dest();
    let files_present = plugin_dir.join("plugin.json").is_file()
        && plugin_dir.join("mcp_config.json").is_file();
    let token_synced = !files_present
        || fs::read(plugin_dir.join("mcp_config.json"))
            .map(|b| config_has_current_token(paths, &b))
            .unwrap_or(false);
    let applied = files_present && token_synced;

    let (proc_gui, proc_cli) = classify_running_modes(processes, desc.target);
    let running_gui = desc.supports_gui && proc_gui;
    let running_cli = desc.supports_cli && (bin_path.is_some() || proc_cli);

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
    if let Some(bin) = bin_path.as_deref() {
        details.push_str(&format!(", bin={}", bin.display()));
    }

    HarnessDetection {
        id: desc.id.to_string(),
        name: desc.name.to_string(),
        installed,
        applied,
        running: running_gui || running_cli,
        running_gui,
        running_cli,
        supports_gui: desc.supports_gui,
        supports_cli: desc.supports_cli,
        details,
        phase2: false,
    }
}

fn detect_dsh_desktop(
    paths: &InstallerPaths,
    desc: &HarnessDescriptor,
    processes: &[ProcessEntry],
) -> HarnessDetection {
    let app_exists = paths.dsh_app.as_ref().is_some_and(|p| p.exists());
    let profile_dir = paths.dsh_profile_dir();
    let profile_exists = profile_dir.is_dir();
    let bin_path = find_harness_cli_binary(desc, paths);
    let installed = profile_exists || app_exists || bin_path.is_some();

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

    let (proc_gui, proc_cli) = classify_running_modes(processes, desc.target);
    let running_gui = desc.supports_gui && proc_gui;
    let running_cli = desc.supports_cli && (bin_path.is_some() || proc_cli);

    let mut details = format!(
        "profile_dir={} (exists={}), symlink_ok={}, cordis_patch_fenced={}, app_bundle={}",
        profile_dir.display(),
        profile_exists,
        symlink_ok,
        cordis_ok,
        app_exists
    );
    if let Some(bin) = bin_path.as_deref() {
        details.push_str(&format!(", bin={}", bin.display()));
    }

    HarnessDetection {
        id: desc.id.to_string(),
        name: desc.name.to_string(),
        installed,
        applied,
        running: running_gui || running_cli,
        running_gui,
        running_cli,
        supports_gui: desc.supports_gui,
        supports_cli: desc.supports_cli,
        details,
        phase2: false,
    }
}

fn detect_config_harness<F>(
    paths: &InstallerPaths,
    desc: &HarnessDescriptor,
    processes: &[ProcessEntry],
    has_flock_entry: F,
) -> HarnessDetection
where
    F: Fn(&[u8]) -> bool,
{
    let bin_path = find_harness_cli_binary(desc, paths);
    let config_path = desc
        .config_path(paths)
        .unwrap_or_else(|| paths.home_dir.clone());
    let config_exists = config_path.is_file();

    let extra_dir_exists = match desc.target {
        HarnessTarget::ClaudeCode => paths.claude_dir().exists(),
        HarnessTarget::Codex => paths.codex_dir().exists(),
        HarnessTarget::OpenCode => paths.opencode_dir().exists(),
        HarnessTarget::GeminiCli => {
            paths.gemini_home.join("oauth_creds.json").is_file()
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

    let (proc_gui, proc_cli) = classify_running_modes(processes, desc.target);
    let running_gui = desc.supports_gui && proc_gui;
    let running_cli = desc.supports_cli && (bin_path.is_some() || proc_cli);

    HarnessDetection {
        id: desc.id.to_string(),
        name: desc.name.to_string(),
        installed,
        applied,
        running: running_gui || running_cli,
        running_gui,
        running_cli,
        supports_gui: desc.supports_gui,
        supports_cli: desc.supports_cli,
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
    flock_core::fs_util::is_link_or_junction(meta)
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

fn snapshot_processes() -> Vec<ProcessEntry> {
    #[cfg(unix)]
    {
        let Ok(out) = Command::new("ps").args(["-eo", "tty=,args="]).output() else {
            return Vec::new();
        };
        if !out.status.success() {
            return Vec::new();
        }
        String::from_utf8_lossy(&out.stdout)
            .lines()
            .filter_map(|line| {
                let trimmed = line.trim_start();
                if trimmed.is_empty() {
                    return None;
                }
                let (tty, rest) = match trimmed.find(char::is_whitespace) {
                    Some(idx) => (&trimmed[..idx], trimmed[idx..].trim_start()),
                    None => (trimmed, ""),
                };
                if rest.is_empty() {
                    return None;
                }
                Some(ProcessEntry {
                    tty: tty.to_string(),
                    args: rest.to_string(),
                })
            })
            .collect()
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        let Ok(out) = Command::new("tasklist")
            .args(["/FO", "CSV", "/NH"])
            .creation_flags(CREATE_NO_WINDOW)
            .output()
        else {
            return Vec::new();
        };
        if !out.status.success() {
            return Vec::new();
        }
        String::from_utf8_lossy(&out.stdout)
            .lines()
            .filter_map(|line| {
                let trimmed = line.trim();
                let inner = trimmed.strip_prefix('"')?;
                let end = inner.find('"')?;
                let image = inner[..end].trim();
                if image.is_empty() {
                    return None;
                }
                Some(ProcessEntry {
                    tty: String::new(),
                    args: image.to_string(),
                })
            })
            .collect()
    }
    #[cfg(not(any(unix, windows)))]
    {
        Vec::new()
    }
}

fn basename_lower(token: &str) -> String {
    let trimmed = token.trim_matches(|c| c == '"' || c == '\'');
    let name = trimmed.rsplit(['/', '\\']).next().unwrap_or(trimmed);
    name.to_ascii_lowercase()
}

fn is_excluded_cli_process(args: &str) -> bool {
    let lower = args.to_ascii_lowercase();
    lower.contains(".app/contents/")
        || lower.contains("crashpad_handler")
        || lower.contains("antigravity-gateway")
        || lower.contains("gemini-bridge")
        || lower.contains("app-server")
        || lower.contains("/extensions/openai.chatgpt")
        || lower.contains("flock-desktop")
        || lower.contains("flock daemon")
}

fn matches_cli_process(args: &str, bins: &[&str], script_suffixes: &[&str]) -> bool {
    if is_excluded_cli_process(args) {
        return false;
    }
    let mut parts = args.split_whitespace();
    let Some(tok0) = parts.next() else {
        return false;
    };
    let bin0 = basename_lower(tok0);
    if bins.iter().any(|b| bin0 == *b) {
        return true;
    }

    if matches!(bin0.as_str(), "node" | "bun" | "deno") {
        if let Some(script_tok) = parts.find(|tok| !tok.starts_with('-')) {
            let norm = script_tok
                .trim_matches(|c| c == '"' || c == '\'')
                .replace('\\', "/")
                .to_ascii_lowercase();
            let script_base = basename_lower(script_tok);
            if bins.iter().any(|b| script_base == *b)
                || script_suffixes.iter().any(|s| norm.ends_with(s))
            {
                return true;
            }
        }
    }
    false
}

fn classify_running_modes(processes: &[ProcessEntry], target: HarnessTarget) -> (bool, bool) {
    let mut gui = false;
    let mut cli = false;

    for proc in processes {
        let args = proc.args.as_str();
        let lower = args.to_ascii_lowercase();

        // Windows `tasklist` image-name matching (bare `<name>.exe` with no path separators).
        if !args.contains('/') && !args.contains('\\') && lower.ends_with(".exe") {
            match target {
                HarnessTarget::Antigravity if lower == "antigravity.exe" => gui = true,
                HarnessTarget::DshDesktop if lower == "deepseek harness.exe" => gui = true,
                HarnessTarget::OpenCode if lower == "opencode.exe" => gui = true,
                HarnessTarget::OpenCode if lower == "opencode-cli.exe" => cli = true,
                HarnessTarget::GeminiCli if lower == "gemini.exe" => cli = true,
                _ => {}
            }
            continue;
        }

        // macOS / Unix GUI app bundle main executable matching.
        match target {
            HarnessTarget::Antigravity => {
                if args.contains("Antigravity.app/Contents/MacOS/Antigravity") {
                    gui = true;
                }
            }
            HarnessTarget::DshDesktop => {
                if args.contains("DeepSeek Harness.app/Contents/MacOS/DeepSeek Harness")
                    && !args.contains("--no-open")
                {
                    gui = true;
                }
            }
            HarnessTarget::ClaudeCode => {
                if args.contains("Claude.app/Contents/MacOS/Claude") {
                    gui = true;
                }
            }
            HarnessTarget::Codex => {
                if args.contains("Codex.app/Contents/MacOS/Codex") {
                    gui = true;
                }
            }
            HarnessTarget::OpenCode => {
                if args.contains("OpenCode.app/Contents/MacOS/OpenCode") {
                    gui = true;
                }
            }
            HarnessTarget::GeminiCli | HarnessTarget::All => {}
        }

        // macOS / Unix CLI terminal process matching.
        let is_cli = match target {
            HarnessTarget::Antigravity => matches_cli_process(args, &["agy"], &[]),
            HarnessTarget::DshDesktop => {
                matches_cli_process(args, &["dsh"], &["/dsh/cli.js", "/dsh-cli/cli.js"])
            }
            HarnessTarget::ClaudeCode => matches_cli_process(
                args,
                &["claude"],
                &[
                    "/claude",
                    "/claude.js",
                    "/claude-code/cli.js",
                    "/@anthropic-ai/claude-code/cli.js",
                ],
            ),
            HarnessTarget::Codex => matches_cli_process(
                args,
                &["codex"],
                &["/codex", "/codex.js", "/@openai/codex/bin/codex.js"],
            ),
            HarnessTarget::OpenCode => matches_cli_process(
                args,
                &["opencode", "opencode-cli"],
                &["/opencode", "/opencode-cli", "/opencode/bin/opencode"],
            ),
            HarnessTarget::GeminiCli => matches_cli_process(
                args,
                &["gemini"],
                &[
                    "/gemini",
                    "/gemini.js",
                    "/gemini-cli/dist/index.js",
                    "/@google/gemini-cli/dist/index.js",
                ],
            ),
            HarnessTarget::All => false,
        };
        if is_cli {
            cli = true;
        }

        if gui && cli {
            break;
        }
    }

    (gui, cli)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn proc_entry(args: &str) -> ProcessEntry {
        ProcessEntry {
            tty: "ttys001".to_string(),
            args: args.to_string(),
        }
    }

    #[test]
    fn classifies_gui_apps_and_rejects_helpers_and_consumer_gemini() {
        let procs = vec![
            proc_entry("/Applications/Antigravity.app/Contents/MacOS/Antigravity --remote-debugging-port=0"),
            proc_entry("/Applications/Antigravity.app/Contents/Frameworks/Antigravity Helper.app/Contents/MacOS/Antigravity Helper"),
            proc_entry("/Applications/DeepSeek Harness.app/Contents/MacOS/DeepSeek Harness --expose-internals /Applications/DeepSeek Harness.app/Contents/Resources/app.asar/dsh/node_modules/@deepseek-ai/dsh-desktop-host/lib/index.js"),
            proc_entry("/Applications/DeepSeek Harness.app/Contents/MacOS/DeepSeek Harness --profile larkqa --no-open"),
            proc_entry("/Applications/Claude.app/Contents/MacOS/Claude"),
            proc_entry("/Applications/Claude Code URL Handler.app/Contents/MacOS/Claude Code URL Handler"),
            proc_entry("/Applications/Codex.app/Contents/MacOS/Codex"),
            proc_entry("/Applications/OpenCode.app/Contents/MacOS/OpenCode"),
            proc_entry("/Applications/Gemini.app/Contents/MacOS/Gemini"),
        ];

        assert_eq!(classify_running_modes(&procs, HarnessTarget::Antigravity), (true, false));
        assert_eq!(classify_running_modes(&procs, HarnessTarget::DshDesktop), (true, false));
        assert_eq!(classify_running_modes(&procs, HarnessTarget::ClaudeCode), (true, false));
        assert_eq!(classify_running_modes(&procs, HarnessTarget::Codex), (true, false));
        assert_eq!(classify_running_modes(&procs, HarnessTarget::OpenCode), (true, false));
        // Consumer Gemini.app must NOT count as Gemini CLI GUI.
        assert_eq!(classify_running_modes(&procs, HarnessTarget::GeminiCli), (false, false));

        // --no-open DSH background daemon alone does not count as active GUI.
        let no_open_only = vec![proc_entry(
            "/Applications/DeepSeek Harness.app/Contents/MacOS/DeepSeek Harness --profile larkqa --no-open",
        )];
        assert_eq!(
            classify_running_modes(&no_open_only, HarnessTarget::DshDesktop),
            (false, false)
        );
    }

    #[test]
    fn classifies_cli_binaries_and_node_wrappers_and_ignores_false_positives() {
        let procs = vec![
            proc_entry("/usr/local/bin/claude"),
            proc_entry("/opt/homebrew/bin/codex --search"),
            proc_entry("/Users/admin/.local/bin/opencode-cli serve"),
            proc_entry("node --no-warnings /usr/local/lib/node_modules/@google/gemini-cli/dist/index.js"),
            proc_entry("/usr/local/bin/dsh"),
            proc_entry("/usr/local/bin/agy chat"),
            // False positives that must be excluded:
            proc_entry("/Users/admin/.trae/extensions/openai.chatgpt-26.908.40401-darwin-arm64/bin/macos-aarch64/codex -c features.code_mode_host=true app-server"),
            proc_entry("/usr/local/bin/node /usr/local/lib/node_modules/antigravity-gateway/src/service-runner.js"),
            proc_entry("/Users/admin/.dsh/gemini-bridge/cli-proxy-api --config /Users/admin/.dsh/gemini-bridge/config.yaml"),
            proc_entry("/Applications/Gemini.app/Contents/Helpers/crashpad_handler --database=/tmp"),
        ];

        assert_eq!(classify_running_modes(&procs, HarnessTarget::Antigravity), (false, true));
        assert_eq!(classify_running_modes(&procs, HarnessTarget::DshDesktop), (false, true));
        assert_eq!(classify_running_modes(&procs, HarnessTarget::ClaudeCode), (false, true));
        assert_eq!(classify_running_modes(&procs, HarnessTarget::Codex), (false, true));
        assert_eq!(classify_running_modes(&procs, HarnessTarget::OpenCode), (false, true));
        assert_eq!(classify_running_modes(&procs, HarnessTarget::GeminiCli), (false, true));

        let false_positives_only = procs[6..].to_vec();
        for target in [
            HarnessTarget::Antigravity,
            HarnessTarget::DshDesktop,
            HarnessTarget::ClaudeCode,
            HarnessTarget::Codex,
            HarnessTarget::OpenCode,
            HarnessTarget::GeminiCli,
        ] {
            assert_eq!(classify_running_modes(&false_positives_only, target), (false, false));
        }
    }

    #[test]
    fn classifies_simultaneous_gui_and_cli_running() {
        let procs = vec![
            proc_entry("/Applications/Claude.app/Contents/MacOS/Claude"),
            proc_entry("/usr/local/bin/claude -p hello"),
        ];
        assert_eq!(
            classify_running_modes(&procs, HarnessTarget::ClaudeCode),
            (true, true)
        );
    }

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

    #[test]
    fn cli_binary_presence_marks_running_cli_always_ready() {
        let tmp = tempfile::tempdir().unwrap();
        let bin_dir = tmp.path().join("bin");
        fs::create_dir_all(&bin_dir).unwrap();
        #[cfg(windows)]
        let agy_name = "agy.exe";
        #[cfg(not(windows))]
        let agy_name = "agy";
        fs::write(bin_dir.join(agy_name), "#!/bin/sh\n").unwrap();

        let mut paths = InstallerPaths::for_sandbox(
            tmp.path().to_path_buf(),
            tmp.path().join("flock"),
            tmp.path().join("dsh"),
            tmp.path().join("gemini"),
            tmp.path().to_path_buf(),
        );
        paths.extra_bin_dirs = vec![bin_dir];
        paths.probe_processes = false;

        let detected = detect_with_paths(&paths).unwrap();
        let agy = detected.iter().find(|d| d.id == "antigravity").unwrap();
        assert!(agy.installed);
        assert!(agy.running_cli);
        assert!(!agy.running_gui);
        assert!(agy.running);
    }

    #[test]
    fn capability_matrix_and_consumer_claude_app_do_not_expose_unsupported_gui_or_cli() {
        let tmp = tempfile::tempdir().unwrap();
        let bin_dir = tmp.path().join("bin");
        fs::create_dir_all(&bin_dir).unwrap();
        for name in ["agy", "dsh", "claude", "codex", "opencode", "gemini"] {
            #[cfg(windows)]
            let file = format!("{name}.exe");
            #[cfg(not(windows))]
            let file = name.to_string();
            fs::write(bin_dir.join(file), "#!/bin/sh\n").unwrap();
        }

        let mut paths = InstallerPaths::for_sandbox(
            tmp.path().to_path_buf(),
            tmp.path().join("flock"),
            tmp.path().join("dsh"),
            tmp.path().join("gemini"),
            tmp.path().to_path_buf(),
        );
        paths.extra_bin_dirs = vec![bin_dir];
        paths.probe_processes = false;

        let detected = detect_with_paths(&paths).unwrap();
        let by_id = |id: &str| detected.iter().find(|d| d.id == id).unwrap().clone();

        let agy = by_id("antigravity");
        assert_eq!((agy.supports_gui, agy.supports_cli), (true, true));
        assert!(agy.running_cli);

        let dsh = by_id("dsh_desktop");
        assert_eq!((dsh.supports_gui, dsh.supports_cli), (true, false));
        assert!(!dsh.running_cli);

        for id in ["claude", "codex", "opencode", "gemini"] {
            let item = by_id(id);
            assert_eq!(
                (item.supports_gui, item.supports_cli),
                (false, true),
                "harness {id}"
            );
            assert!(!item.running_gui, "harness {id} must not report running_gui");
            assert!(item.running_cli, "harness {id} should report running_cli");
        }

        // Consumer Claude.app must never be promoted to Flock GUI running when supports_gui is false.
        let desc = HarnessDescriptor::find_by_id("claude").unwrap();
        let procs = vec![proc_entry("/Applications/Claude.app/Contents/MacOS/Claude")];
        let (proc_gui, _) = classify_running_modes(&procs, desc.target);
        assert!(proc_gui);
        assert!(!(desc.supports_gui && proc_gui));
    }
}
