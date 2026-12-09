//! [`CodexInstallerAdapter`] implementing [`flock_installer::HarnessInstallerAdapter`].
//!
//! Features:
//! - Hard Zero-Interference Redline guards: uses `toml_edit` (`build_patched_toml_bytes`,
//!   `build_unpatched_toml_bytes`, `verify_toml_zero_interference`) so ONLY `[mcp_servers.flock]`
//!   in `$CODEX_HOME/config.toml` is ever touched; comments, key order, `model`, `model_provider`,
//!   `model_providers`, `preferred_auth_method`, `forced_login_method`, presets, `auth.json`,
//!   `.codex-global-state.json`, and `state_*.sqlite` are NEVER modified.
//! - Accurate `detect` (checks `codex_home`, `codex` binary, `[mcp_servers.flock]`, `token_stale`,
//!   and process state without false positives on absent directories).
//! - Lossless `apply` & `rollback` via `StashState.adapters["codex"]` (restoring exact pre-Flock
//!   bytes when unmodified outside `[mcp_servers.flock]`, or cleanly stripping `[mcp_servers.flock]`
//!   while preserving any post-apply user edits).
//! - Comprehensive `doctor` diagnostics (TOML syntax validity, `[mcp_servers.flock]` presence,
//!   URL/token drift, zero-interference round-trip check, and stash consistency).

use crate::layout::{
    CHATGPT_CLI_BINARY, CHATGPT_HARNESS_ID, CHATGPT_PEER_ID, CODEX_CLI_BINARY, CodexLayout,
};
use flock_core::fs_util::atomic_write_bytes;
use flock_core::paths::{load_or_create_auth_token, read_auth_token};
use flock_core::{
    ApplyResult, DoctorCheck, FlockError, HarnessDetection, HarnessTarget, Result, now_unix_secs,
};
use flock_installer::guard::{
    build_patched_toml_bytes, build_unpatched_toml_bytes, format_diff_preview, toml_get_string,
    toml_has_table_path, verify_toml_zero_interference,
};
use flock_installer::stash::{allocate_backup_dir, load_stash, save_stash};
use flock_installer::{
    HarnessDescriptor, HarnessInstallerAdapter, HarnessIntegrationKind, InstallerPaths, StashState,
};
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::Path;
use toml_edit::DocumentMut;

const CODEX_MCP_TABLE_PATH: [&str; 2] = ["mcp_servers", "flock"];
const CODEX_APPROVAL_FIELD: &str = "default_tools_approval_mode";
const CODEX_APPROVAL_VALUE: &str = "approve";

/// Structured adapter stash payload persisted under `StashState.adapters["chatgpt"]`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct CodexAdapterStash {
    pub applied_at: i64,
    pub config_path: String,
    pub existed_before: bool,
    pub parent_existed_before: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub backup_file: Option<String>,
}

/// Self-contained ChatGPT / Codex TOML MCP installer adapter.
#[derive(Debug, Default, Clone, Copy)]
pub struct CodexInstallerAdapter;

impl CodexInstallerAdapter {
    pub const fn new() -> Self {
        Self
    }

    pub const fn harness_descriptor() -> HarnessDescriptor {
        HarnessDescriptor {
            id: CHATGPT_HARNESS_ID,
            peer_id: CHATGPT_PEER_ID,
            name: "ChatGPT",
            target: HarnessTarget::ChatGpt,
            cli_binary: Some(CODEX_CLI_BINARY),
            cli_binary_aliases: &[CODEX_CLI_BINARY, CHATGPT_CLI_BINARY],
            supports_gui: true,
            supports_cli: true,
            integration: HarnessIntegrationKind::ExternalAdapter,
        }
    }
}

impl HarnessInstallerAdapter for CodexInstallerAdapter {
    fn id(&self) -> &'static str {
        CHATGPT_HARNESS_ID
    }

    fn descriptor(&self) -> HarnessDescriptor {
        Self::harness_descriptor()
    }

    fn detect(&self, paths: &InstallerPaths) -> Result<HarnessDetection> {
        let layout = CodexLayout::from_installer_paths(paths);
        let desc = Self::harness_descriptor();

        let include_system_dirs = paths.path_env.is_some();
        let bin_path = layout.find_codex_binary(
            paths.path_env.as_deref(),
            &paths.extra_bin_dirs,
            include_system_dirs,
        );
        let app_exists = paths.probe_processes && layout.find_app_bundle(None).is_some();
        let data_exists = layout.has_codex_data_dir();

        // Never falsely report installed when neither `$CODEX_HOME` nor `codex` binary exists.
        let installed = data_exists || bin_path.is_some() || app_exists;

        let config_path = layout.config_path();
        let current_token = read_auth_token(&paths.flock_home);
        let inspect = inspect_codex_mcp_config(&config_path, current_token.as_deref());
        let applied = inspect.has_table
            && inspect.url_valid
            && inspect.token_synced
            && inspect.approval_approved;

        let (proc_gui, proc_cli) = if paths.probe_processes {
            classify_codex_processes(&snapshot_processes())
        } else {
            (false, false)
        };
        let running_gui = desc.supports_gui && proc_gui;
        let running_cli = desc.supports_cli && (bin_path.is_some() || proc_cli);

        let mut details = format!(
            "codex_home={} (exists={}), config={} (applied={}), app_bundle={}",
            layout.codex_home.display(),
            data_exists,
            config_path.display(),
            applied,
            app_exists
        );
        if inspect.has_table && !inspect.token_synced {
            details.push_str(", token_stale=true");
        }
        if inspect.has_table && !inspect.url_valid {
            details.push_str(", url_drift=true");
        }
        if inspect.has_table && !inspect.approval_approved {
            details.push_str(", approval_drift=true");
        }
        if let Some(ref bin) = bin_path {
            details.push_str(&format!(", bin={}", bin.display()));
        }

        Ok(HarnessDetection {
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
        })
    }

    fn apply(
        &self,
        paths: &InstallerPaths,
        dry_run: bool,
        shared_backup: Option<&Path>,
    ) -> Result<ApplyResult> {
        let layout = CodexLayout::from_installer_paths(paths);
        let desc = Self::harness_descriptor();
        let config_path = layout.config_path();

        if layout.is_forbidden_path(&config_path) {
            return Err(FlockError::PermissionDenied(format!(
                "Refusing to modify forbidden path: {}",
                config_path.display()
            )));
        }

        let existed_before = config_path.is_file();
        let parent_existed_before = config_path.parent().is_some_and(|p| p.is_dir());
        let original_bytes = if existed_before {
            fs::read(&config_path)?
        } else {
            Vec::new()
        };

        let token = if dry_run {
            read_auth_token(&paths.flock_home).unwrap_or_else(|| "<generated-on-apply>".to_string())
        } else {
            load_or_create_auth_token(&paths.flock_home)?
        };
        let mcp_url = desc.mcp_url(&token);
        let proposed_bytes = build_patched_toml_bytes(
            &original_bytes,
            &CODEX_MCP_TABLE_PATH,
            &[
                ("url", mcp_url),
                (CODEX_APPROVAL_FIELD, CODEX_APPROVAL_VALUE.to_string()),
            ],
        )?;

        if existed_before && proposed_bytes == original_bytes {
            return Ok(ApplyResult {
                target: HarnessTarget::ChatGpt,
                dry_run,
                changed: false,
                diff_preview: String::new(),
                backup_path: None,
                needs_restart: false,
                message: "ChatGPT (Codex CLI) Flock MCP config is already up to date.".to_string(),
            });
        }

        let diff_preview = format_diff_preview("config.toml", &original_bytes, &proposed_bytes);
        if dry_run {
            return Ok(ApplyResult {
                target: HarnessTarget::ChatGpt,
                dry_run: true,
                changed: true,
                diff_preview,
                backup_path: None,
                needs_restart: false,
                message: format!(
                    "Dry-run: would register [mcp_servers.flock] in {}",
                    config_path.display()
                ),
            });
        }

        // Re-verify Zero-Interference immediately before mutating disk.
        verify_toml_zero_interference(&original_bytes, &proposed_bytes, &CODEX_MCP_TABLE_PATH)?;

        let mut stash = load_stash(paths)?;
        let prior_stash = read_adapter_stash(&stash);
        let backup_root = match shared_backup {
            Some(dir) => dir.to_path_buf(),
            None => allocate_backup_dir(paths)?,
        };

        let mut this_apply_backup: Option<String> = None;
        if existed_before {
            let backup_file = backup_root.join("codex-config.toml");
            atomic_write_bytes(&backup_file, &original_bytes, Some(&config_path), false)?;
            this_apply_backup = Some(backup_file.display().to_string());
        }

        atomic_write_bytes(
            &config_path,
            &proposed_bytes,
            existed_before.then_some(config_path.as_path()),
            false,
        )?;

        // Preserve original pre-Flock stash metadata across subsequent re-applies.
        let new_stash = match prior_stash {
            Some(prev) => CodexAdapterStash {
                applied_at: now_unix_secs(),
                config_path: config_path.display().to_string(),
                existed_before: prev.existed_before,
                parent_existed_before: prev.parent_existed_before,
                backup_file: prev.backup_file.or_else(|| this_apply_backup.clone()),
            },
            None => CodexAdapterStash {
                applied_at: now_unix_secs(),
                config_path: config_path.display().to_string(),
                existed_before,
                parent_existed_before,
                backup_file: this_apply_backup.clone(),
            },
        };
        write_adapter_stash(&mut stash, Some(new_stash))?;
        save_stash(paths, &stash)?;

        Ok(ApplyResult {
            target: HarnessTarget::ChatGpt,
            dry_run: false,
            changed: true,
            diff_preview,
            backup_path: this_apply_backup,
            needs_restart: false,
            message: format!(
                "Registered [mcp_servers.flock] in {} (model/provider/auth untouched).",
                config_path.display()
            ),
        })
    }

    fn rollback(
        &self,
        paths: &InstallerPaths,
        dry_run: bool,
        shared_backup: Option<&Path>,
    ) -> Result<ApplyResult> {
        let layout = CodexLayout::from_installer_paths(paths);
        let config_path = layout.config_path();
        if layout.is_forbidden_path(&config_path) {
            return Err(FlockError::PermissionDenied(format!(
                "Refusing to modify forbidden path: {}",
                config_path.display()
            )));
        }

        let mut stash = load_stash(paths)?;
        let prior_stash = read_adapter_stash(&stash);

        if !config_path.is_file() {
            if !dry_run && prior_stash.is_some() {
                write_adapter_stash(&mut stash, None)?;
                save_stash(paths, &stash)?;
            }
            return Ok(ApplyResult {
                target: HarnessTarget::ChatGpt,
                dry_run,
                changed: false,
                diff_preview: String::new(),
                backup_path: None,
                needs_restart: false,
                message: "ChatGPT Flock MCP config is not applied; nothing to roll back.".to_string(),
            });
        }

        let current_bytes = fs::read(&config_path)?;
        let has_flock = toml_has_table_path(&current_bytes, &CODEX_MCP_TABLE_PATH);
        if !has_flock && prior_stash.is_none() {
            return Ok(ApplyResult {
                target: HarnessTarget::ChatGpt,
                dry_run,
                changed: false,
                diff_preview: String::new(),
                backup_path: None,
                needs_restart: false,
                message: "ChatGPT Flock MCP config is not applied; nothing to roll back.".to_string(),
            });
        }

        let (stripped_bytes, is_empty_doc) =
            build_unpatched_toml_bytes(&current_bytes, &CODEX_MCP_TABLE_PATH, true)?;

        // Determine lossless rollback bytes:
        // - If Flock created `config.toml` (`existed_before == false`) and removing `[mcp_servers.flock]`
        //   leaves the doc empty, delete the file cleanly.
        // - If a pre-Flock backup exists and nothing outside `[mcp_servers.flock]` changed since apply,
        //   restore the exact original bytes losslessly; otherwise keep `stripped_bytes` so post-apply
        //   user edits to model/provider/other MCP servers are preserved.
        let remove_created_file = prior_stash
            .as_ref()
            .is_some_and(|s| !s.existed_before)
            && is_empty_doc;

        let restored_bytes = if remove_created_file {
            Vec::new()
        } else if let Some(backup_bytes) = prior_stash
            .as_ref()
            .filter(|s| s.existed_before)
            .and_then(|s| s.backup_file.as_deref())
            .and_then(|p| fs::read(p).ok())
            && verify_toml_zero_interference(&backup_bytes, &current_bytes, &CODEX_MCP_TABLE_PATH)
                .is_ok()
        {
            backup_bytes
        } else {
            stripped_bytes
        };

        let changed = remove_created_file || restored_bytes != current_bytes;
        let diff_preview = if changed {
            format_diff_preview("config.toml", &current_bytes, &restored_bytes)
        } else {
            String::new()
        };

        if dry_run {
            let msg = if remove_created_file {
                format!(
                    "Dry-run: would remove Flock-created {}",
                    config_path.display()
                )
            } else {
                format!(
                    "Dry-run: would remove [mcp_servers.flock] from {}",
                    config_path.display()
                )
            };
            return Ok(ApplyResult {
                target: HarnessTarget::ChatGpt,
                dry_run: true,
                changed: changed || prior_stash.is_some(),
                diff_preview,
                backup_path: None,
                needs_restart: false,
                message: msg,
            });
        }

        let mut rollback_backup: Option<String> = None;
        if changed {
            let backup_root = match shared_backup {
                Some(dir) => dir.to_path_buf(),
                None => allocate_backup_dir(paths)?,
            };
            let pre_rb = backup_root.join("codex-config.toml.pre-rollback");
            atomic_write_bytes(&pre_rb, &current_bytes, Some(&config_path), false)?;
            rollback_backup = Some(pre_rb.display().to_string());

            if remove_created_file {
                fs::remove_file(&config_path)?;
                if let Some(ref st) = prior_stash
                    && !st.parent_existed_before
                    && let Some(parent) = config_path.parent()
                    && fs::read_dir(parent)
                        .ok()
                        .is_some_and(|mut it| it.next().is_none())
                {
                    let _ = fs::remove_dir(parent);
                }
            } else {
                atomic_write_bytes(&config_path, &restored_bytes, Some(&config_path), false)?;
            }
        }

        if prior_stash.is_some() {
            write_adapter_stash(&mut stash, None)?;
            save_stash(paths, &stash)?;
        }

        Ok(ApplyResult {
            target: HarnessTarget::ChatGpt,
            dry_run: false,
            changed: changed || prior_stash.is_some(),
            diff_preview,
            backup_path: rollback_backup,
            needs_restart: false,
            message: format!(
                "Rolled back [mcp_servers.flock] from {}.",
                config_path.display()
            ),
        })
    }

    fn doctor(&self, paths: &InstallerPaths) -> Result<Vec<DoctorCheck>> {
        let layout = CodexLayout::from_installer_paths(paths);
        let mut checks = Vec::new();
        let include_system_dirs = paths.path_env.is_some();
        let bin_path = layout.find_codex_binary(
            paths.path_env.as_deref(),
            &paths.extra_bin_dirs,
            include_system_dirs,
        );
        let data_exists = layout.has_codex_data_dir();
        let installed = data_exists || bin_path.is_some();

        checks.push(DoctorCheck {
            name: "codex_install".to_string(),
            ok: installed,
            message: if installed {
                format!(
                    "ChatGPT / Codex CLI detected (codex_home={}, bin={})",
                    layout.codex_home.display(),
                    bin_path
                        .as_ref()
                        .map(|p| p.display().to_string())
                        .unwrap_or_else(|| "not-in-path".to_string())
                )
            } else {
                format!(
                    "ChatGPT / Codex CLI not detected (neither {} nor `codex` binary found)",
                    layout.codex_home.display()
                )
            },
            target: Some(CHATGPT_HARNESS_ID.to_string()),
        });

        let config_path = layout.config_path();
        if !config_path.is_file() {
            checks.push(DoctorCheck {
                name: "codex_mcp_registration".to_string(),
                ok: !installed,
                message: format!(
                    "Codex config.toml not found at {} (run `flock apply --target chatgpt`)",
                    config_path.display()
                ),
                target: Some(CHATGPT_HARNESS_ID.to_string()),
            });
            return Ok(checks);
        }

        let bytes = fs::read(&config_path)?;
        let toml_valid = std::str::from_utf8(&bytes)
            .ok()
            .and_then(|s| s.parse::<DocumentMut>().ok())
            .is_some();
        let zero_interference_ok =
            toml_valid && build_unpatched_toml_bytes(&bytes, &CODEX_MCP_TABLE_PATH, true).is_ok();

        checks.push(DoctorCheck {
            name: "codex_config_toml".to_string(),
            ok: toml_valid && zero_interference_ok,
            message: if toml_valid && zero_interference_ok {
                format!(
                    "Valid TOML and zero-interference clean at {}",
                    config_path.display()
                )
            } else if !toml_valid {
                format!("Invalid UTF-8 or TOML syntax in {}", config_path.display())
            } else {
                format!(
                    "TOML zero-interference round-trip check failed for {}",
                    config_path.display()
                )
            },
            target: Some(CHATGPT_HARNESS_ID.to_string()),
        });

        let current_token = read_auth_token(&paths.flock_home);
        let inspect = inspect_codex_mcp_bytes(&bytes, current_token.as_deref());
        let reg_ok = inspect.has_table
            && inspect.url_valid
            && inspect.token_synced
            && inspect.approval_approved;
        let reg_msg = if reg_ok {
            format!(
                "[mcp_servers.flock] registered with valid peer=chatgpt URL, synced auth token, and default_tools_approval_mode=\"approve\" in {}",
                config_path.display()
            )
        } else if !inspect.has_table {
            format!(
                "Missing [mcp_servers.flock] in {} (run `flock apply --target chatgpt`)",
                config_path.display()
            )
        } else if !inspect.url_valid {
            format!(
                "[mcp_servers.flock] has missing or invalid `url` (expected peer=chatgpt) in {}",
                config_path.display()
            )
        } else if !inspect.approval_approved {
            format!(
                "[mcp_servers.flock] approval_drift=true (missing default_tools_approval_mode=\"approve\") in {} (re-run `flock apply --target chatgpt`)",
                config_path.display()
            )
        } else {
            format!(
                "[mcp_servers.flock] token_stale=true vs auth.token in {} (re-run `flock apply --target chatgpt`)",
                config_path.display()
            )
        };
        checks.push(DoctorCheck {
            name: "codex_mcp_registration".to_string(),
            ok: reg_ok,
            message: reg_msg,
            target: Some(CHATGPT_HARNESS_ID.to_string()),
        });

        let stash = load_stash(paths)?;
        let stashed = read_adapter_stash(&stash).is_some();
        let stash_consistent = !stashed || inspect.has_table;
        checks.push(DoctorCheck {
            name: "codex_stash_consistency".to_string(),
            ok: stash_consistent,
            message: if stash_consistent {
                "ChatGPT stash state matches config.toml".to_string()
            } else {
                "Stash records ChatGPT as applied, but [mcp_servers.flock] was removed from config.toml"
                    .to_string()
            },
            target: Some(CHATGPT_HARNESS_ID.to_string()),
        });

        Ok(checks)
    }
}

#[derive(Debug, Default)]
struct CodexMcpInspect {
    has_table: bool,
    url_valid: bool,
    token_synced: bool,
    approval_approved: bool,
}

fn inspect_codex_mcp_config(path: &Path, expected_token: Option<&str>) -> CodexMcpInspect {
    let Ok(bytes) = fs::read(path) else {
        return CodexMcpInspect::default();
    };
    inspect_codex_mcp_bytes(&bytes, expected_token)
}

fn inspect_codex_mcp_bytes(bytes: &[u8], expected_token: Option<&str>) -> CodexMcpInspect {
    let has_table = toml_has_table_path(bytes, &CODEX_MCP_TABLE_PATH);
    if !has_table {
        return CodexMcpInspect::default();
    }
    let approval_approved = toml_get_string(bytes, &CODEX_MCP_TABLE_PATH, CODEX_APPROVAL_FIELD)
        .is_some_and(|v| v.trim() == CODEX_APPROVAL_VALUE);

    let Some(url) = toml_get_string(bytes, &CODEX_MCP_TABLE_PATH, "url") else {
        return CodexMcpInspect {
            has_table: true,
            url_valid: false,
            token_synced: false,
            approval_approved,
        };
    };

    let peer_ok = extract_query_param(&url, "peer").is_some_and(|p| p == CHATGPT_PEER_ID)
        && url.contains("/mcp");
    let token_synced = match expected_token {
        Some(expected) => extract_query_param(&url, "token").is_some_and(|tok| tok == expected),
        None => false,
    };

    CodexMcpInspect {
        has_table: true,
        url_valid: peer_ok,
        token_synced,
        approval_approved,
    }
}

fn extract_query_param<'a>(url: &'a str, key: &str) -> Option<&'a str> {
    let (_, query) = url.split_once('?')?;
    let query = query.split('#').next().unwrap_or(query);
    for pair in query.split('&') {
        if let Some((k, v)) = pair.split_once('=')
            && k == key
        {
            return Some(v);
        }
    }
    None
}

fn read_adapter_stash(stash: &StashState) -> Option<CodexAdapterStash> {
    stash
        .adapters
        .get(CHATGPT_HARNESS_ID)
        .or_else(|| stash.adapters.get("codex"))
        .and_then(|v| serde_json::from_value::<CodexAdapterStash>(v.clone()).ok())
}

fn write_adapter_stash(stash: &mut StashState, entry: Option<CodexAdapterStash>) -> Result<()> {
    stash.adapters.remove("codex");
    match entry {
        Some(val) => {
            stash
                .adapters
                .insert(CHATGPT_HARNESS_ID.to_string(), serde_json::to_value(val)?);
        }
        None => {
            stash.adapters.remove(CHATGPT_HARNESS_ID);
        }
    }
    Ok(())
}

fn snapshot_processes() -> Vec<String> {
    #[cfg(unix)]
    {
        let Ok(out) = std::process::Command::new("ps")
            .args(["-axo", "args="])
            .output()
        else {
            return Vec::new();
        };
        if !out.status.success() {
            return Vec::new();
        }
        String::from_utf8_lossy(&out.stdout)
            .lines()
            .map(str::trim)
            .filter(|l| !l.is_empty())
            .map(str::to_string)
            .collect()
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        let Ok(out) = std::process::Command::new("tasklist")
            .args(["/FO", "CSV", "/NH"])
            .creation_flags(0x0800_0000)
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
                let inner = line.trim().strip_prefix('"')?;
                let end = inner.find('"')?;
                let image = inner[..end].trim();
                (!image.is_empty()).then(|| image.to_string())
            })
            .collect()
    }
    #[cfg(not(any(unix, windows)))]
    {
        Vec::new()
    }
}

/// Classifies running ChatGPT / Codex GUI and CLI processes `(running_gui, running_cli)`
/// from raw process command lines.
pub fn classify_codex_processes(processes: &[String]) -> (bool, bool) {
    let mut gui = false;
    let mut cli = false;

    for args in processes {
        let lower = args.to_ascii_lowercase();
        if !args.contains('/') && !args.contains('\\') && lower.ends_with(".exe") {
            if lower == "chatgpt.exe" || args == "Codex.exe" {
                gui = true;
            } else if lower == "codex.exe" {
                cli = true;
            }
            continue;
        }
        if lower.contains("crashpad_handler")
            || lower.contains("flock-desktop")
            || lower.contains("flock daemon")
        {
            continue;
        }

        if (args.contains("ChatGPT.app/Contents/MacOS/ChatGPT")
            || args.contains("Codex.app/Contents/MacOS/Codex")
            || lower.ends_with("/chatgpt.app/contents/macos/chatgpt")
            || lower.ends_with("/codex.app/contents/macos/codex"))
            && !lower.contains(" helper")
        {
            gui = true;
            continue;
        }

        if lower.contains(".app/contents/macos/") {
            continue;
        }

        if let Some(tok0) = args.split_whitespace().next() {
            let base = tok0
                .trim_matches(|c| c == '"' || c == '\'')
                .rsplit(['/', '\\'])
                .next()
                .unwrap_or(tok0)
                .to_ascii_lowercase();
            if base == "codex"
                || base == "codex.exe"
                || base == "chatgpt"
                || base == "chatgpt.exe"
            {
                cli = true;
            }
        }
    }

    (gui, cli)
}
