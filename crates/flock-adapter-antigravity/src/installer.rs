//! [`AntigravityInstallerAdapter`] implementing [`flock_installer::HarnessInstallerAdapter`].
//!
//! Features:
//! - Atomic staging-directory `apply` (copies plugin bundle including `hooks.json` &
//!   `scripts/flock-hook.mjs`, replaces/injects `token=<tok>` in `/mcpServers/flock/url`,
//!   preserves executable permissions, backs up any pre-existing dir, atomically swaps).
//! - Real `rollback` that restores any saved pre-existing `backup_dir` (not just deleting).
//! - Accurate `detect` (never falsely marks installed solely because `~/.gemini` exists;
//!   accurately checks `token_stale`, `running_gui`, and `running_cli` across macOS/Windows/Linux).
//! - Comprehensive `doctor` (validates `plugin.json`, `mcp_config.json` + token match,
//!   `hooks.json` presence/validity, partial-install detection, and source drift).

use crate::layout::{ANTIGRAVITY_PEER_ID, AntigravityLayout};
use flock_core::fs_util::atomic_write_bytes;
use flock_core::paths::{load_or_create_auth_token, read_auth_token};
use flock_core::{
    ApplyResult, DoctorCheck, FlockError, HarnessDetection, HarnessTarget, Result, now_unix_secs,
};
use flock_installer::guard::format_dir_preview_lines;
use flock_installer::stash::{allocate_backup_dir, load_stash, save_stash};
use flock_installer::{
    AntigravityStash, HarnessDescriptor, HarnessInstallerAdapter, HarnessIntegrationKind,
    InstallerPaths, StashState,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use uuid::Uuid;

/// Structured adapter stash payload persisted under `StashState.adapters["antigravity"]`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct AntigravityAdapterStash {
    pub applied_at: i64,
    pub dest_dir: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub backup_dir: Option<String>,
    /// True when `dest_dir` already existed before Flock's first install and should be restored on rollback.
    #[serde(default)]
    pub restore_on_rollback: bool,
}

/// Embedded fallback copy of `adapters/antigravity-flock` runtime files so the
/// standalone `flock` CLI can install/doctor Antigravity without a repo checkout or `Flock.app`.
const EMBEDDED_ANTIGRAVITY_FILES: &[(&str, &[u8], bool)] = &[
    (
        "plugin.json",
        include_bytes!("../../../adapters/antigravity-flock/plugin.json"),
        false,
    ),
    (
        "mcp_config.json",
        include_bytes!("../../../adapters/antigravity-flock/mcp_config.json"),
        false,
    ),
    (
        "hooks.json",
        include_bytes!("../../../adapters/antigravity-flock/hooks.json"),
        false,
    ),
    (
        "assets/logo.svg",
        include_bytes!("../../../adapters/antigravity-flock/assets/logo.svg"),
        false,
    ),
    (
        "rules/AGENTS.md",
        include_bytes!("../../../adapters/antigravity-flock/rules/AGENTS.md"),
        false,
    ),
    (
        "scripts/flock-hook.mjs",
        include_bytes!("../../../adapters/antigravity-flock/scripts/flock-hook.mjs"),
        true,
    ),
    (
        "scripts/flock-mcp-bridge.mjs",
        include_bytes!("../../../adapters/antigravity-flock/scripts/flock-mcp-bridge.mjs"),
        true,
    ),
    (
        "skills/flock/SKILL.md",
        include_bytes!("../../../adapters/antigravity-flock/skills/flock/SKILL.md"),
        false,
    ),
    (
        "sidecars/flock-wake/sidecar.json",
        include_bytes!("../../../adapters/antigravity-flock/sidecars/flock-wake/sidecar.json"),
        false,
    ),
    (
        "sidecars/flock-wake/flock-sidecar.mjs",
        include_bytes!("../../../adapters/antigravity-flock/sidecars/flock-wake/flock-sidecar.mjs"),
        true,
    ),
];

#[derive(Debug, Clone, PartialEq, Eq)]
struct FileEntry {
    bytes: Vec<u8>,
    executable: bool,
}

/// Self-contained Antigravity plugin installer adapter.
#[derive(Debug, Default, Clone, Copy)]
pub struct AntigravityInstallerAdapter;

impl AntigravityInstallerAdapter {
    pub const fn new() -> Self {
        Self
    }

    pub const fn harness_descriptor() -> HarnessDescriptor {
        HarnessDescriptor {
            id: ANTIGRAVITY_PEER_ID,
            peer_id: ANTIGRAVITY_PEER_ID,
            name: "Antigravity",
            target: HarnessTarget::Antigravity,
            cli_binary: Some("agy"),
            cli_binary_aliases: &["agy"],
            supports_gui: true,
            supports_cli: true,
            integration: HarnessIntegrationKind::AntigravityPlugin,
        }
    }
}

impl HarnessInstallerAdapter for AntigravityInstallerAdapter {
    fn id(&self) -> &'static str {
        ANTIGRAVITY_PEER_ID
    }

    fn descriptor(&self) -> HarnessDescriptor {
        Self::harness_descriptor()
    }

    fn detect(&self, paths: &InstallerPaths) -> Result<HarnessDetection> {
        let layout = AntigravityLayout::from_installer_paths(paths);
        let desc = Self::harness_descriptor();

        let app_path = paths
            .antigravity_app
            .as_deref()
            .and_then(|override_p| layout.find_app_bundle(Some(override_p)));
        let app_exists = app_path.is_some();
        let data_dir_exists = layout.has_antigravity_data_dir();

        // Include system search dirs only when `path_env` is present (non-sandbox mode).
        let include_system_dirs = paths.path_env.is_some();
        let bin_path = layout.find_agy_binary(
            paths.path_env.as_deref(),
            &paths.extra_bin_dirs,
            include_system_dirs,
        );

        // Accurate detection: NEVER falsely report installed merely because `~/.gemini` exists!
        let installed = app_exists || data_dir_exists || bin_path.is_some();

        let plugin_dir = layout.plugin_dest_dir();
        let plugin_json_path = plugin_dir.join("plugin.json");
        let mcp_json_path = plugin_dir.join("mcp_config.json");
        let files_present = plugin_json_path.is_file() && mcp_json_path.is_file();

        let current_token = read_auth_token(&paths.flock_home);
        let mcp_inspect = if !files_present {
            McpConfigInspect::default()
        } else {
            fs::read(&mcp_json_path)
                .ok()
                .map(|bytes| inspect_flock_mcp_config(&bytes, &plugin_dir, current_token.as_deref()))
                .unwrap_or_default()
        };
        let applied = files_present && mcp_inspect.valid && mcp_inspect.token_synced;

        let (proc_gui, proc_cli) = if paths.probe_processes {
            classify_antigravity_processes(&snapshot_processes())
        } else {
            (false, false)
        };
        let running_gui = desc.supports_gui && proc_gui;
        let running_cli = desc.supports_cli && (bin_path.is_some() || proc_cli);

        let mut details = format!(
            "gemini_home={} (data_dir={}), plugin_dir={} (applied={}), app_bundle={}",
            layout.gemini_home.display(),
            data_dir_exists,
            plugin_dir.display(),
            applied,
            app_exists
        );
        if files_present && !mcp_inspect.token_synced {
            details.push_str(", token_stale=true");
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
        let layout = AntigravityLayout::from_installer_paths(paths);
        let disk_src = paths
            .antigravity_adapter_src()
            .ok()
            .filter(|src| src.is_dir() && src.join("plugin.json").is_file());

        let dest = layout.plugin_dest_dir();
        if layout.is_forbidden_path(&dest) {
            return Err(FlockError::PermissionDenied(format!(
                "Refusing to modify forbidden path: {}",
                dest.display()
            )));
        }

        let token = if dry_run {
            read_auth_token(&paths.flock_home).unwrap_or_else(|| "<generated-on-apply>".to_string())
        } else {
            load_or_create_auth_token(&paths.flock_home)?
        };
        let src_files = match disk_src {
            Some(ref src) => collect_prepared_source_files(src, &dest, &token)?,
            None => collect_prepared_embedded_files(&dest, &token)?,
        };
        let dest_files = if dest.exists() {
            collect_dir_files(&dest)?
        } else {
            BTreeMap::new()
        };

        if files_equal_content(&src_files, &dest_files) {
            let diff_preview = if dry_run {
                format_applied_dir_preview(&dest, &dest_files)
            } else {
                String::new()
            };
            return Ok(ApplyResult {
                target: HarnessTarget::Antigravity,
                dry_run,
                changed: false,
                diff_preview,
                backup_path: None,
                needs_restart: false,
                message: "Antigravity Flock plugin is already up to date.".to_string(),
            });
        }

        let diff_preview = build_dir_diff_preview(&dest, &dest_files, &src_files);
        if dry_run {
            return Ok(ApplyResult {
                target: HarnessTarget::Antigravity,
                dry_run: true,
                changed: true,
                diff_preview,
                backup_path: None,
                needs_restart: false,
                message: format!(
                    "Dry-run: would atomically install Antigravity Flock plugin to {}",
                    dest.display()
                ),
            });
        }

        let mut stash = load_stash(paths)?;
        let prior_stash = read_adapter_stash(&stash);
        let backup_root = match shared_backup {
            Some(dir) => dir.to_path_buf(),
            None => allocate_backup_dir(paths)?,
        };

        let mut this_apply_backup: Option<String> = None;
        let existed_before = dest.exists();
        if existed_before {
            let agy_backup = backup_root.join("antigravity-flock");
            write_dir_files(&dest_files, &agy_backup)?;
            this_apply_backup = Some(agy_backup.display().to_string());
        }

        // Atomic staging swap: stage into sibling dir, move old dir aside, rename staging -> dest.
        atomic_swap_directory(&dest, &src_files)?;

        // Preserve the original pre-Flock backup across subsequent re-applies so rollback
        // restores whatever the user originally had before Flock touched `plugins/flock`.
        let (recorded_backup, restore_on_rollback) = match prior_stash {
            Some(prev) => (prev.backup_dir, prev.restore_on_rollback),
            None => (this_apply_backup.clone(), existed_before),
        };

        let now = now_unix_secs();
        let adapter_stash = AntigravityAdapterStash {
            applied_at: now,
            dest_dir: dest.display().to_string(),
            backup_dir: recorded_backup.clone(),
            restore_on_rollback,
        };
        stash.adapters.insert(
            ANTIGRAVITY_PEER_ID.to_string(),
            serde_json::to_value(&adapter_stash)?,
        );
        // Keep legacy `stash.antigravity` in sync for backward compatibility.
        stash.antigravity = Some(AntigravityStash {
            applied_at: now,
            dest_dir: dest.display().to_string(),
            backup_dir: recorded_backup,
        });
        save_stash(paths, &stash)?;
        cleanup_empty_dir(&backup_root);

        Ok(ApplyResult {
            target: HarnessTarget::Antigravity,
            dry_run: false,
            changed: true,
            diff_preview,
            backup_path: this_apply_backup,
            needs_restart: false,
            message: format!(
                "Installed Antigravity Flock plugin atomically into {} (config.json untouched).",
                dest.display()
            ),
        })
    }

    fn rollback(
        &self,
        paths: &InstallerPaths,
        dry_run: bool,
        shared_backup: Option<&Path>,
    ) -> Result<ApplyResult> {
        let layout = AntigravityLayout::from_installer_paths(paths);
        let dest = layout.plugin_dest_dir();
        let mut stash = load_stash(paths)?;
        let prior_stash = read_adapter_stash(&stash);

        if !dest.exists() && prior_stash.is_none() {
            return Ok(ApplyResult {
                target: HarnessTarget::Antigravity,
                dry_run,
                changed: false,
                diff_preview: String::new(),
                backup_path: None,
                needs_restart: false,
                message: "Antigravity Flock plugin is not installed; nothing to roll back."
                    .to_string(),
            });
        }

        let dest_files = if dest.exists() {
            collect_dir_files(&dest)?
        } else {
            BTreeMap::new()
        };

        let restore_backup_path = prior_stash
            .as_ref()
            .filter(|s| s.restore_on_rollback)
            .and_then(|s| s.backup_dir.as_deref())
            .map(PathBuf::from)
            .filter(|p| p.is_dir());

        let restore_files = match restore_backup_path.as_deref() {
            Some(backup_dir) => collect_dir_files(backup_dir)?,
            None => BTreeMap::new(),
        };

        let diff_preview = build_dir_diff_preview(&dest, &dest_files, &restore_files);

        if dry_run {
            let msg = if let Some(ref b) = restore_backup_path {
                format!(
                    "Dry-run: would remove Antigravity Flock plugin at {} and restore backup from {}",
                    dest.display(),
                    b.display()
                )
            } else {
                format!(
                    "Dry-run: would remove Antigravity Flock plugin at {}",
                    dest.display()
                )
            };
            return Ok(ApplyResult {
                target: HarnessTarget::Antigravity,
                dry_run: true,
                changed: true,
                diff_preview,
                backup_path: None,
                needs_restart: false,
                message: msg,
            });
        }

        let backup_root = match shared_backup {
            Some(dir) => dir.to_path_buf(),
            None => allocate_backup_dir(paths)?,
        };

        let mut rollback_backup = None;
        if dest.exists() {
            let agy_backup = backup_root.join("antigravity-flock-rollback");
            write_dir_files(&dest_files, &agy_backup)?;
            rollback_backup = Some(agy_backup.display().to_string());
        }

        let restored = if let Some(ref backup_dir) = restore_backup_path {
            let files = collect_dir_files(backup_dir)?;
            atomic_swap_directory(&dest, &files)?;
            true
        } else {
            if dest.exists() {
                remove_plugin_dir_for_rollback(&dest)?;
            }
            false
        };

        stash.adapters.remove(ANTIGRAVITY_PEER_ID);
        stash.antigravity = None;
        save_stash(paths, &stash)?;
        cleanup_empty_dir(&backup_root);

        let message = if restored {
            format!(
                "Rolled back Antigravity Flock plugin and restored prior directory at {}.",
                dest.display()
            )
        } else {
            format!(
                "Removed Antigravity Flock plugin from {}.",
                dest.display()
            )
        };

        Ok(ApplyResult {
            target: HarnessTarget::Antigravity,
            dry_run: false,
            changed: true,
            diff_preview,
            backup_path: rollback_backup,
            needs_restart: false,
            message,
        })
    }

    fn doctor(&self, paths: &InstallerPaths) -> Result<Vec<DoctorCheck>> {
        let layout = AntigravityLayout::from_installer_paths(paths);
        let dest = layout.plugin_dest_dir();
        let plugin_json_path = dest.join("plugin.json");
        let mcp_json_path = dest.join("mcp_config.json");
        let hooks_json_path = dest.join("hooks.json");

        let has_plugin = plugin_json_path.is_file();
        let has_mcp = mcp_json_path.is_file();
        let has_hooks = hooks_json_path.is_file();
        let any_present = has_plugin || has_mcp || has_hooks;

        let mut checks = Vec::new();
        if !any_present {
            checks.push(DoctorCheck {
                name: "antigravity_plugin".to_string(),
                ok: true,
                message: format!(
                    "Antigravity Flock plugin not applied yet ({})",
                    dest.display()
                ),
                target: Some(ANTIGRAVITY_PEER_ID.to_string()),
            });
            return Ok(checks);
        }

        // Partial installation check (e.g. mcp_config.json present without plugin.json or vice versa).
        if !has_plugin || !has_mcp {
            checks.push(DoctorCheck {
                name: "antigravity_plugin".to_string(),
                ok: false,
                message: format!(
                    "Partial Antigravity plugin installation at {} (plugin.json={}, mcp_config.json={}); run `flock apply antigravity`",
                    dest.display(),
                    has_plugin,
                    has_mcp
                ),
                target: Some(ANTIGRAVITY_PEER_ID.to_string()),
            });
            return Ok(checks);
        }

        let plugin_valid = fs::read_to_string(&plugin_json_path)
            .ok()
            .and_then(|s| serde_json::from_str::<Value>(&s).ok())
            .is_some_and(|v| v.get("name").and_then(Value::as_str) == Some("flock"));

        let mcp_bytes = fs::read(&mcp_json_path).unwrap_or_default();
        let auth_token = read_auth_token(&paths.flock_home);
        let mcp_inspect = inspect_flock_mcp_config(&mcp_bytes, &dest, auth_token.as_deref());

        let plugin_ok = plugin_valid && mcp_inspect.valid && mcp_inspect.token_synced;
        let plugin_msg = if !plugin_valid {
            format!(
                "Invalid plugin.json at {} (expected JSON with name=\"flock\")",
                plugin_json_path.display()
            )
        } else if !mcp_inspect.valid {
            mcp_inspect.error_message.unwrap_or_else(|| {
                format!(
                    "Invalid mcp_config.json at {} (missing stdio bridge or /mcpServers/flock/url)",
                    mcp_json_path.display()
                )
            })
        } else if !mcp_inspect.token_synced {
            format!(
                "Antigravity plugin at {} has stale or missing auth token; run `flock apply antigravity`",
                dest.display()
            )
        } else if let Some(ref bridge_path) = mcp_inspect.stdio_bridge_arg {
            format!(
                "Antigravity Flock plugin valid at {} (transport=stdio-bridge, bridge_script={})",
                dest.display(),
                bridge_path
            )
        } else {
            let redacted_url =
                flock_core::redact_secrets(mcp_inspect.legacy_url.as_deref().unwrap_or(""));
            format!(
                "Antigravity Flock plugin valid at {} (mcp_url={})",
                dest.display(),
                redacted_url
            )
        };
        checks.push(DoctorCheck {
            name: "antigravity_plugin".to_string(),
            ok: plugin_ok,
            message: plugin_msg,
            target: Some(ANTIGRAVITY_PEER_ID.to_string()),
        });

        // Validate hooks.json presence & JSON validity.
        let (hooks_ok, hooks_msg) = if !has_hooks {
            (
                false,
                format!(
                    "hooks.json missing at {}; run `flock apply antigravity` to install lifecycle hooks",
                    hooks_json_path.display()
                ),
            )
        } else {
            match fs::read_to_string(&hooks_json_path)
                .ok()
                .and_then(|s| serde_json::from_str::<Value>(&s).ok())
            {
                Some(val) if val.is_object() => {
                    let raw = val.to_string();
                    let script_missing = raw.contains("scripts/flock-hook.mjs")
                        && !dest.join("scripts").join("flock-hook.mjs").is_file();
                    if script_missing {
                        (
                            false,
                            format!(
                                "hooks.json references scripts/flock-hook.mjs which is missing under {}",
                                dest.display()
                            ),
                        )
                    } else {
                        (
                            true,
                            format!("hooks.json valid at {}", hooks_json_path.display()),
                        )
                    }
                }
                _ => (
                    false,
                    format!("hooks.json at {} is not valid JSON", hooks_json_path.display()),
                ),
            }
        };
        checks.push(DoctorCheck {
            name: "antigravity_hooks".to_string(),
            ok: hooks_ok,
            message: hooks_msg,
            target: Some(ANTIGRAVITY_PEER_ID.to_string()),
        });

        // Validate bundled `flock-wake` sidecar manifest & script (when present).
        let sidecar_dir = dest.join("sidecars").join("flock-wake");
        let sidecar_json_path = sidecar_dir.join("sidecar.json");
        let sidecar_script_path = sidecar_dir.join("flock-sidecar.mjs");
        if sidecar_dir.exists() || sidecar_json_path.is_file() || sidecar_script_path.is_file() {
            let (sidecar_ok, sidecar_msg) = if !sidecar_json_path.is_file() {
                (
                    false,
                    format!(
                        "flock-wake sidecar.json missing at {}; run `flock apply antigravity`",
                        sidecar_json_path.display()
                    ),
                )
            } else if !sidecar_script_path.is_file() {
                (
                    false,
                    format!(
                        "flock-wake script missing at {}; run `flock apply antigravity`",
                        sidecar_script_path.display()
                    ),
                )
            } else {
                match fs::read_to_string(&sidecar_json_path)
                    .ok()
                    .and_then(|s| serde_json::from_str::<Value>(&s).ok())
                {
                    Some(val) if val.is_object() => (
                        true,
                        format!("flock-wake sidecar valid at {}", sidecar_dir.display()),
                    ),
                    _ => (
                        false,
                        format!(
                            "flock-wake sidecar.json at {} is not valid JSON",
                            sidecar_json_path.display()
                        ),
                    ),
                }
            };
            checks.push(DoctorCheck {
                name: "antigravity_sidecar".to_string(),
                ok: sidecar_ok,
                message: sidecar_msg,
                target: Some(ANTIGRAVITY_PEER_ID.to_string()),
            });
        }

        // Drift check against disk source adapter (or embedded bundle in standalone CLI mode).
        if let Some(ref tok) = auth_token {
            let disk_src = paths
                .antigravity_adapter_src()
                .ok()
                .filter(|src| src.is_dir() && src.join("plugin.json").is_file());
            let expected_res = match disk_src {
                Some(ref src) => (
                    collect_prepared_source_files(src, &dest, tok),
                    format!("source {}", src.display()),
                    "source adapter".to_string(),
                ),
                None => (
                    collect_prepared_embedded_files(&dest, tok),
                    "embedded adapter".to_string(),
                    "embedded adapter".to_string(),
                ),
            };
            if let (Ok(expected), Ok(actual)) = (expected_res.0, collect_dir_files(&dest)) {
                let synced = files_equal_content(&expected, &actual);
                checks.push(DoctorCheck {
                    name: "antigravity_drift".to_string(),
                    ok: synced,
                    message: if synced {
                        format!("Installed Antigravity plugin matches {}", expected_res.2)
                    } else {
                        format!(
                            "Installed Antigravity plugin at {} has drifted from {}; run `flock apply antigravity`",
                            dest.display(),
                            expected_res.1
                        )
                    },
                    target: Some(ANTIGRAVITY_PEER_ID.to_string()),
                });
            }
        }

        Ok(checks)
    }
}

/// Injects or replaces the `token=<token>` query parameter inside `/mcpServers/flock/url`
/// in `mcp_config.json`. Preserves all other fields and query parameters.
pub fn inject_token_into_mcp_config(raw: &[u8], token: &str) -> Result<Vec<u8>> {
    let mut val: Value = serde_json::from_slice(raw)?;
    if let Some(url_val) = val.pointer_mut("/mcpServers/flock/url") {
        let base = url_val
            .as_str()
            .unwrap_or("http://127.0.0.1:47200/mcp?peer=antigravity");
        let new_url = upsert_query_param(base, "token", token);
        *url_val = Value::String(new_url);
    }
    let mut out = serde_json::to_vec_pretty(&val)?;
    out.push(b'\n');
    Ok(out)
}

/// Prepares `mcp_config.json` for installation at `dest`:
/// - For stdio bridge configs (`/mcpServers/flock/command`), resolves `./scripts/flock-mcp-bridge.mjs`
///   to `<dest>/scripts/flock-mcp-bridge.mjs` so Antigravity LS can launch it from any workspace.
/// - For legacy HTTP URL configs (`/mcpServers/flock/url`), injects `?token=<token>`.
pub fn prepare_mcp_config_for_dest(raw: &[u8], dest: &Path, token: &str) -> Result<Vec<u8>> {
    let mut val: Value = serde_json::from_slice(raw)?;
    let has_stdio_cmd = val
        .pointer("/mcpServers/flock/command")
        .and_then(Value::as_str)
        .is_some_and(|s| !s.trim().is_empty());

    if has_stdio_cmd {
        if let Some(args) = val.pointer_mut("/mcpServers/flock/args").and_then(Value::as_array_mut) {
            if let Some(first) = args.first_mut() {
                if first
                    .as_str()
                    .is_some_and(|s| s.trim().ends_with("flock-mcp-bridge.mjs"))
                {
                    let resolved = dest
                        .join("scripts")
                        .join("flock-mcp-bridge.mjs")
                        .to_string_lossy()
                        .into_owned();
                    *first = Value::String(resolved);
                }
            }
        }
        let mut out = serde_json::to_vec_pretty(&val)?;
        out.push(b'\n');
        return Ok(out);
    }

    inject_token_into_mcp_config(raw, token)
}

/// Replaces an existing query parameter `key=...` in `url`, or appends it if absent.
pub fn upsert_query_param(url: &str, key: &str, value: &str) -> String {
    let (without_frag, frag) = match url.split_once('#') {
        Some((before, after)) => (before, Some(after)),
        None => (url, None),
    };

    let rebuilt = match without_frag.split_once('?') {
        Some((base, query)) => {
            let mut replaced = false;
            let mut params: Vec<String> = query
                .split('&')
                .filter(|seg| !seg.is_empty())
                .map(|seg| {
                    let k = seg.split_once('=').map(|(k, _)| k).unwrap_or(seg);
                    if k == key {
                        replaced = true;
                        format!("{key}={value}")
                    } else {
                        seg.to_string()
                    }
                })
                .collect();
            if !replaced {
                params.push(format!("{key}={value}"));
            }
            format!("{base}?{}", params.join("&"))
        }
        None => format!("{without_frag}?{key}={value}"),
    };

    match frag {
        Some(f) => format!("{rebuilt}#{f}"),
        None => rebuilt,
    }
}

fn extract_flock_mcp_url(raw: &[u8]) -> Option<String> {
    let val: Value = serde_json::from_slice(raw).ok()?;
    val.pointer("/mcpServers/flock/url")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

fn extract_query_param<'a>(url: &'a str, key: &str) -> Option<&'a str> {
    let without_frag = url.split('#').next().unwrap_or(url);
    let (_, query) = without_frag.split_once('?')?;
    for seg in query.split('&') {
        if let Some((k, v)) = seg.split_once('=') {
            if k == key {
                return Some(v);
            }
        }
    }
    None
}

fn mcp_config_matches_token(raw: &[u8], expected_token: Option<&str>) -> bool {
    let Some(url) = extract_flock_mcp_url(raw) else {
        return false;
    };
    match expected_token {
        Some(tok) => extract_query_param(&url, "token") == Some(tok),
        None => true,
    }
}

fn read_adapter_stash(stash: &StashState) -> Option<AntigravityAdapterStash> {
    if let Some(val) = stash.adapters.get(ANTIGRAVITY_PEER_ID) {
        if let Ok(parsed) = serde_json::from_value::<AntigravityAdapterStash>(val.clone()) {
            return Some(parsed);
        }
    }
    stash.antigravity.as_ref().map(|legacy| AntigravityAdapterStash {
        applied_at: legacy.applied_at,
        dest_dir: legacy.dest_dir.clone(),
        backup_dir: legacy.backup_dir.clone(),
        restore_on_rollback: legacy.backup_dir.is_some(),
    })
}

#[derive(Debug, Default)]
struct McpConfigInspect {
    valid: bool,
    token_synced: bool,
    stdio_bridge_arg: Option<String>,
    legacy_url: Option<String>,
    error_message: Option<String>,
}

fn inspect_flock_mcp_config(raw: &[u8], dest: &Path, expected_token: Option<&str>) -> McpConfigInspect {
    let Ok(val) = serde_json::from_slice::<Value>(raw) else {
        return McpConfigInspect {
            error_message: Some(format!(
                "Invalid mcp_config.json at {} (malformed JSON)",
                dest.join("mcp_config.json").display()
            )),
            ..Default::default()
        };
    };

    let has_stdio_cmd = val
        .pointer("/mcpServers/flock/command")
        .and_then(Value::as_str)
        .is_some_and(|s| !s.trim().is_empty());

    if has_stdio_cmd {
        let arg0 = val
            .pointer("/mcpServers/flock/args/0")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        let bridge_file = dest.join("scripts").join("flock-mcp-bridge.mjs");
        let points_to_bridge = arg0
            .as_deref()
            .is_some_and(|a| a.ends_with("flock-mcp-bridge.mjs"));
        let script_exists = bridge_file.is_file();
        if !points_to_bridge || !script_exists {
            return McpConfigInspect {
                valid: false,
                token_synced: false,
                stdio_bridge_arg: arg0,
                error_message: Some(format!(
                    "Antigravity stdio bridge script missing or misconfigured under {}",
                    dest.display()
                )),
                ..Default::default()
            };
        }
        return McpConfigInspect {
            valid: true,
            // Stdio bridge reads auth.token dynamically per request, so token rotation never stales mcp_config.json.
            token_synced: true,
            stdio_bridge_arg: arg0,
            legacy_url: None,
            error_message: None,
        };
    }

    let legacy_url = extract_flock_mcp_url(raw);
    let token_synced = mcp_config_matches_token(raw, expected_token);
    McpConfigInspect {
        valid: legacy_url.is_some(),
        token_synced,
        stdio_bridge_arg: None,
        legacy_url,
        error_message: None,
    }
}

fn load_embedded_source_files() -> BTreeMap<PathBuf, FileEntry> {
    let mut map = BTreeMap::new();
    for (rel, bytes, executable) in EMBEDDED_ANTIGRAVITY_FILES {
        map.insert(
            PathBuf::from(rel),
            FileEntry {
                bytes: bytes.to_vec(),
                executable: *executable,
            },
        );
    }
    map
}

fn collect_prepared_embedded_files(
    dest: &Path,
    token: &str,
) -> Result<BTreeMap<PathBuf, FileEntry>> {
    let mut files = load_embedded_source_files();
    let mcp_rel = PathBuf::from("mcp_config.json");
    if let Some(entry) = files.get_mut(&mcp_rel) {
        entry.bytes = prepare_mcp_config_for_dest(&entry.bytes, dest, token)?;
    }
    Ok(files)
}

fn collect_prepared_source_files(
    src: &Path,
    dest: &Path,
    token: &str,
) -> Result<BTreeMap<PathBuf, FileEntry>> {
    let mut files = collect_dir_files(src)?;
    let mcp_rel = PathBuf::from("mcp_config.json");
    if let Some(entry) = files.get_mut(&mcp_rel) {
        entry.bytes = prepare_mcp_config_for_dest(&entry.bytes, dest, token)?;
    }
    Ok(files)
}

fn collect_dir_files(root: &Path) -> Result<BTreeMap<PathBuf, FileEntry>> {
    let mut map = BTreeMap::new();
    collect_recursive(root, root, &mut map)?;
    Ok(map)
}

fn collect_recursive(
    base: &Path,
    dir: &Path,
    out: &mut BTreeMap<PathBuf, FileEntry>,
) -> Result<()> {
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let name = entry.file_name();
        let name_str = name.to_string_lossy();
        if name_str == ".DS_Store" || name_str == ".git" || name_str == "node_modules" {
            continue;
        }
        let path = entry.path();
        let meta = fs::metadata(&path)?;
        if meta.is_dir() {
            collect_recursive(base, &path, out)?;
        } else if meta.is_file() {
            let rel = path
                .strip_prefix(base)
                .map_err(|e| FlockError::Internal(e.to_string()))?
                .to_path_buf();
            #[cfg(unix)]
            let executable = {
                use std::os::unix::fs::PermissionsExt;
                meta.permissions().mode() & 0o111 != 0
            };
            #[cfg(not(unix))]
            let executable = false;
            out.insert(
                rel,
                FileEntry {
                    bytes: fs::read(&path)?,
                    executable,
                },
            );
        }
    }
    Ok(())
}

fn write_dir_files(files: &BTreeMap<PathBuf, FileEntry>, dest: &Path) -> Result<()> {
    fs::create_dir_all(dest)?;
    for (rel, entry) in files {
        let target = dest.join(rel);
        atomic_write_bytes(&target, &entry.bytes, None, false)?;
        #[cfg(unix)]
        if entry.executable {
            use std::os::unix::fs::PermissionsExt;
            let _ = fs::set_permissions(&target, fs::Permissions::from_mode(0o755));
        }
    }
    Ok(())
}

const REMOVE_DIR_LOCK_RETRY_DELAYS_MS: &[u64] = &[40, 100, 200, 400];

fn remove_plugin_dir_for_rollback(dest: &Path) -> Result<()> {
    remove_dir_all_with_retry_impl(
        dest,
        REMOVE_DIR_LOCK_RETRY_DELAYS_MS,
        |path| fs::remove_dir_all(path),
        std::thread::sleep,
    )
}

fn remove_dir_all_with_retry_impl<R, S>(
    dest: &Path,
    retry_delays_ms: &[u64],
    mut remove: R,
    mut sleep: S,
) -> Result<()>
where
    R: FnMut(&Path) -> std::io::Result<()>,
    S: FnMut(std::time::Duration),
{
    let attempts = retry_delays_ms.len() + 1;
    let mut last_lock_err: Option<std::io::Error> = None;

    for attempt in 0..attempts {
        match remove(dest) {
            Ok(()) => return Ok(()),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(err)
                if err.kind() == std::io::ErrorKind::PermissionDenied
                    || flock_core::fs_util::is_windows_file_lock_error(&err) =>
            {
                last_lock_err = Some(err);
                if attempt < retry_delays_ms.len() {
                    sleep(std::time::Duration::from_millis(retry_delays_ms[attempt]));
                    continue;
                }
            }
            Err(err) => return Err(err.into()),
        }
    }

    let err = last_lock_err.expect("lock retry loop always records the final error");
    Err(FlockError::PermissionDenied(format!(
        "cannot remove Antigravity Flock plugin directory at {} because a file or directory is still in use ({err}). Close Antigravity Desktop and any running flock-wake sidecar/plugin using this directory, then retry rollback or uninstall. The plugin directory and rollback backups were preserved.",
        dest.display()
    )))
}

/// Atomically installs `files` into `dest` via a sibling staging directory + rename swap.
fn atomic_swap_directory(dest: &Path, files: &BTreeMap<PathBuf, FileEntry>) -> Result<()> {
    let parent = dest.parent().ok_or_else(|| {
        FlockError::InvalidRequest(format!("invalid plugin destination: {}", dest.display()))
    })?;
    fs::create_dir_all(parent)?;

    let nonce = Uuid::new_v4().simple().to_string();
    let staging = parent.join(format!(".flock.staging-{nonce}"));
    let previous = parent.join(format!(".flock.prev-{nonce}"));

    if let Err(err) = write_dir_files(files, &staging) {
        let _ = fs::remove_dir_all(&staging);
        return Err(err);
    }

    let moved_prev = if dest.exists() {
        if let Err(err) = fs::rename(dest, &previous) {
            #[cfg(windows)]
            if flock_core::fs_util::is_windows_file_lock_error(&err) {
                let _ = fs::remove_dir_all(&staging);
                return in_place_sync_directory(dest, files);
            }
            let _ = fs::remove_dir_all(&staging);
            return Err(err.into());
        }
        true
    } else {
        false
    };

    if let Err(err) = fs::rename(&staging, dest) {
        let restored = if moved_prev {
            fs::rename(&previous, dest).is_ok()
        } else {
            true
        };
        let _ = fs::remove_dir_all(&staging);
        #[cfg(windows)]
        if flock_core::fs_util::is_windows_file_lock_error(&err) && restored {
            return in_place_sync_directory(dest, files);
        }
        let _ = restored;
        return Err(err.into());
    }

    if moved_prev {
        let _ = fs::remove_dir_all(&previous);
    }
    Ok(())
}

/// Fallback for Windows hosts where `antigravity` or `flock-mcp-bridge.mjs` holds open handles
/// inside `dest`, making `fs::rename(dest, ...)` fail with `PermissionDenied` (`os error 5`) or
/// `ERROR_SHARING_VIOLATION` (`os error 32`). Removes stale files and writes only missing or
/// modified files in place via `atomic_write_bytes`.
#[cfg_attr(not(windows), allow(dead_code))]
fn in_place_sync_directory(dest: &Path, files: &BTreeMap<PathBuf, FileEntry>) -> Result<()> {
    fs::create_dir_all(dest)?;
    remove_stale_dir_files(dest, dest, files)?;
    write_changed_dir_files(files, dest)
}

#[cfg_attr(not(windows), allow(dead_code))]
fn write_changed_dir_files(files: &BTreeMap<PathBuf, FileEntry>, dest: &Path) -> Result<()> {
    fs::create_dir_all(dest)?;
    for (rel, entry) in files {
        let target = dest.join(rel);
        if target.is_file() && fs::read(&target).ok().as_deref() == Some(entry.bytes.as_slice()) {
            continue;
        }
        atomic_write_bytes(&target, &entry.bytes, None, false)?;
        #[cfg(unix)]
        if entry.executable {
            use std::os::unix::fs::PermissionsExt;
            let _ = fs::set_permissions(&target, fs::Permissions::from_mode(0o755));
        }
    }
    Ok(())
}

#[cfg_attr(not(windows), allow(dead_code))]
fn remove_stale_dir_files(
    base: &Path,
    dir: &Path,
    expected: &BTreeMap<PathBuf, FileEntry>,
) -> Result<()> {
    if !dir.is_dir() {
        return Ok(());
    }
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let path = entry.path();
        let meta = fs::symlink_metadata(&path)?;
        if meta.is_dir() {
            remove_stale_dir_files(base, &path, expected)?;
            cleanup_empty_dir(&path);
        } else {
            let rel = path
                .strip_prefix(base)
                .map_err(|e| FlockError::Internal(e.to_string()))?;
            if !expected.contains_key(rel) {
                let _ = fs::remove_file(&path);
            }
        }
    }
    Ok(())
}

fn files_equal_content(
    a: &BTreeMap<PathBuf, FileEntry>,
    b: &BTreeMap<PathBuf, FileEntry>,
) -> bool {
    if a.len() != b.len() {
        return false;
    }
    a.iter()
        .all(|(k, v)| b.get(k).is_some_and(|bv| bv.bytes == v.bytes))
}

fn cleanup_empty_dir(dir: &Path) {
    if let Ok(mut it) = fs::read_dir(dir) {
        if it.next().is_none() {
            let _ = fs::remove_dir(dir);
        }
    }
}

fn is_priority_plugin_file(rel: &Path) -> bool {
    matches!(
        rel.file_name().and_then(|n| n.to_str()),
        Some("mcp_config.json" | "hooks.json" | "plugin.json" | "AGENTS.md" | "SKILL.md")
    )
}

fn format_applied_dir_preview(dest_root: &Path, files: &BTreeMap<PathBuf, FileEntry>) -> String {
    let header = format!(
        "# Installed Antigravity Flock plugin in {} ({} files):",
        dest_root.display(),
        files.len()
    );
    let mut prioritized = Vec::new();
    let mut others = Vec::new();
    for (rel, entry) in files {
        let line = format!("  {} ({} bytes)", dest_root.join(rel).display(), entry.bytes.len());
        if is_priority_plugin_file(rel) {
            prioritized.push(line);
        } else {
            others.push(line);
        }
    }
    format_dir_preview_lines(Some(&header), prioritized, others)
}

fn build_dir_diff_preview(
    dest_root: &Path,
    before: &BTreeMap<PathBuf, FileEntry>,
    after: &BTreeMap<PathBuf, FileEntry>,
) -> String {
    let mut prioritized = Vec::new();
    let mut others = Vec::new();
    for (rel, entry) in after {
        let path_display = dest_root.join(rel).display().to_string();
        let line = match before.get(rel) {
            None => Some(format!("+ {path_display} ({} bytes)", entry.bytes.len())),
            Some(old) if old.bytes != entry.bytes => Some(format!(
                "~ {path_display} ({} -> {} bytes)",
                old.bytes.len(),
                entry.bytes.len()
            )),
            Some(_) => None,
        };
        if let Some(l) = line {
            if is_priority_plugin_file(rel) {
                prioritized.push(l);
            } else {
                others.push(l);
            }
        }
    }
    for (rel, entry) in before {
        if !after.contains_key(rel) {
            let path_display = dest_root.join(rel).display().to_string();
            let line = format!("- {path_display} ({} bytes)", entry.bytes.len());
            if is_priority_plugin_file(rel) {
                prioritized.push(line);
            } else {
                others.push(line);
            }
        }
    }
    format_dir_preview_lines(None, prioritized, others)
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

/// Classifies running Antigravity GUI and CLI (`agy`) processes from raw process command lines.
pub fn classify_antigravity_processes(processes: &[String]) -> (bool, bool) {
    let mut gui = false;
    let mut cli = false;

    for args in processes {
        let lower = args.to_ascii_lowercase();

        // Windows bare executable name from `tasklist`
        if !args.contains('/') && !args.contains('\\') && lower.ends_with(".exe") {
            if lower == "antigravity.exe" {
                gui = true;
            } else if lower == "agy.exe" {
                cli = true;
            }
            continue;
        }

        if args.contains("Antigravity.app/Contents/MacOS/Antigravity")
            || lower.ends_with("/antigravity")
        {
            if !lower.contains("antigravity-gateway") && !lower.contains("crashpad_handler") {
                gui = true;
            }
        }

        // CLI `agy` process matching (excluding helper/gateway/app-bundle internal processes)
        if !lower.contains(".app/contents/")
            && !lower.contains("crashpad_handler")
            && !lower.contains("antigravity-gateway")
            && !lower.contains("flock-desktop")
            && !lower.contains("flock daemon")
        {
            if let Some(tok0) = args.split_whitespace().next() {
                let base = tok0
                    .trim_matches(|c| c == '"' || c == '\'')
                    .rsplit(['/', '\\'])
                    .next()
                    .unwrap_or(tok0)
                    .to_ascii_lowercase();
                if base == "agy" || base == "agy.exe" {
                    cli = true;
                }
            }
        }
    }

    (gui, cli)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn in_place_sync_directory_updates_adds_and_removes_stale_files() {
        let dir = tempfile::tempdir().unwrap();
        let dest = dir.path().join("plugins").join("flock");
        fs::create_dir_all(dest.join("stale_dir")).unwrap();
        fs::create_dir_all(dest.join("scripts")).unwrap();
        fs::write(dest.join("keep.txt"), b"old").unwrap();
        fs::write(dest.join("scripts").join("unchanged.mjs"), b"same-content").unwrap();
        let mut ro_perms = fs::metadata(dest.join("scripts").join("unchanged.mjs"))
            .unwrap()
            .permissions();
        ro_perms.set_readonly(true);
        fs::set_permissions(dest.join("scripts").join("unchanged.mjs"), ro_perms).unwrap();
        fs::write(dest.join("stale.txt"), b"bye").unwrap();
        fs::write(dest.join("stale_dir").join("nested.txt"), b"gone").unwrap();

        let mut expected = BTreeMap::new();
        expected.insert(
            PathBuf::from("keep.txt"),
            FileEntry {
                bytes: b"new".to_vec(),
                executable: false,
            },
        );
        expected.insert(
            PathBuf::from("scripts/unchanged.mjs"),
            FileEntry {
                bytes: b"same-content".to_vec(),
                executable: false,
            },
        );
        expected.insert(
            PathBuf::from("sub/added.txt"),
            FileEntry {
                bytes: b"added".to_vec(),
                executable: false,
            },
        );

        in_place_sync_directory(&dest, &expected).unwrap();

        assert_eq!(fs::read(dest.join("keep.txt")).unwrap(), b"new");
        assert_eq!(
            fs::read(dest.join("scripts/unchanged.mjs")).unwrap(),
            b"same-content"
        );
        assert_eq!(fs::read(dest.join("sub/added.txt")).unwrap(), b"added");
        assert!(!dest.join("stale.txt").exists());
        assert!(!dest.join("stale_dir").exists());
    }

    #[test]
    fn uninstall_remove_retries_transient_lock_and_partial_cleanup() {
        let dir = tempfile::tempdir().unwrap();
        let dest = dir.path().join("plugins").join("flock");
        fs::create_dir_all(&dest).unwrap();
        fs::write(dest.join("partial.tmp"), b"partial").unwrap();

        let mut calls = 0usize;
        let mut sleeps = Vec::new();
        remove_dir_all_with_retry_impl(
            &dest,
            &[5, 10],
            |path| {
                calls += 1;
                if calls == 1 {
                    fs::remove_file(path.join("partial.tmp"))?;
                    return Err(std::io::Error::new(
                        std::io::ErrorKind::PermissionDenied,
                        "simulated sharing violation after partial removal",
                    ));
                }
                fs::remove_dir_all(path)
            },
            |delay| sleeps.push(delay),
        )
        .unwrap();

        assert_eq!(calls, 2);
        assert_eq!(sleeps, vec![std::time::Duration::from_millis(5)]);
        assert!(!dest.exists());
    }

    #[test]
    fn uninstall_remove_lock_exhaustion_preserves_directory_and_backup_with_clear_error() {
        let dir = tempfile::tempdir().unwrap();
        let dest = dir.path().join("plugins").join("flock");
        let backup = dir.path().join("backups").join("antigravity-flock-rollback");
        fs::create_dir_all(&dest).unwrap();
        fs::create_dir_all(&backup).unwrap();
        fs::write(dest.join("sidecar.lock"), b"live plugin").unwrap();
        fs::write(backup.join("sentinel.txt"), b"keep backup").unwrap();

        let mut calls = 0usize;
        let mut sleeps = Vec::new();
        let err = remove_dir_all_with_retry_impl(
            &dest,
            &[1, 2, 3],
            |_path| {
                calls += 1;
                Err(std::io::Error::new(
                    std::io::ErrorKind::PermissionDenied,
                    "simulated Windows file lock",
                ))
            },
            |delay| sleeps.push(delay),
        )
        .expect_err("persistent lock must fail rollback cleanup");

        assert_eq!(calls, 4);
        assert_eq!(
            sleeps,
            vec![
                std::time::Duration::from_millis(1),
                std::time::Duration::from_millis(2),
                std::time::Duration::from_millis(3),
            ]
        );
        let message = err.to_string();
        assert!(matches!(err, FlockError::PermissionDenied(_)));
        assert!(message.contains("Close Antigravity Desktop"));
        assert!(message.contains("flock-wake sidecar"));
        assert!(message.contains("retry rollback or uninstall"));
        assert!(message.contains("rollback backups were preserved"));
        assert!(dest.join("sidecar.lock").is_file());
        assert!(backup.join("sentinel.txt").is_file());
    }

    #[cfg(windows)]
    #[test]
    fn uninstall_remove_retries_real_windows_sharing_violation_until_handle_closes() {
        use std::os::windows::fs::OpenOptionsExt;

        let dir = tempfile::tempdir().unwrap();
        let dest = dir.path().join("plugins").join("flock");
        fs::create_dir_all(&dest).unwrap();
        let locked_path = dest.join("sidecar.lock");
        fs::write(&locked_path, b"held open by a live Windows process").unwrap();

        let locked = fs::OpenOptions::new()
            .read(true)
            .write(true)
            .share_mode(0)
            .open(&locked_path)
            .unwrap();
        let closer = std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(60));
            drop(locked);
        });

        remove_plugin_dir_for_rollback(&dest).unwrap();
        closer.join().unwrap();
        assert!(!dest.exists(), "directory must be removable once the lock is released");
    }

    #[test]
    fn legacy_antigravity_doctor_redacts_token_query_param() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("home");
        let flock_home = dir.path().join("flock");
        let dsh_home = dir.path().join("dsh");
        let gemini_home = dir.path().join("gemini");
        let repo = dir.path().join("repo");
        fs::create_dir_all(&repo).unwrap();
        let paths = flock_assets::AssetPaths::for_sandbox(
            home,
            flock_home.clone(),
            dsh_home,
            gemini_home.clone(),
            repo,
        )
        .installer;

        let token = load_or_create_auth_token(&paths.flock_home).unwrap();
        let dest = gemini_home.join("config/plugins/flock");
        fs::create_dir_all(&dest).unwrap();
        fs::write(
            dest.join("plugin.json"),
            r#"{"name":"flock","version":"0.2.9"}"#,
        )
        .unwrap();
        fs::write(dest.join("hooks.json"), r#"{"hooks":{}}"#).unwrap();
        fs::write(
            dest.join("mcp_config.json"),
            format!(
                r#"{{"mcpServers":{{"flock":{{"url":"http://127.0.0.1:47200/mcp?peer=antigravity&token={token}"}}}}}}"#
            ),
        )
        .unwrap();

        let adapter = AntigravityInstallerAdapter::new();
        let checks = adapter.doctor(&paths).unwrap();
        let plugin_chk = checks
            .iter()
            .find(|c| c.name == "antigravity_plugin")
            .unwrap();
        assert!(plugin_chk.ok, "expected ok: {plugin_chk:?}");
        assert!(
            !plugin_chk.message.contains(&token),
            "doctor message leaked token: {}",
            plugin_chk.message
        );
        assert!(
            plugin_chk.message.contains("token=***REDACTED***"),
            "expected redacted token in message: {}",
            plugin_chk.message
        );
    }

    #[test]
    fn standalone_apply_and_doctor_use_embedded_bundle_without_repo_root() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("home");
        let flock_home = dir.path().join("flock");
        let dsh_home = dir.path().join("dsh");
        let gemini_home = dir.path().join("gemini");
        let mut paths = flock_assets::AssetPaths::for_sandbox(
            home,
            flock_home,
            dsh_home,
            gemini_home.clone(),
            dir.path().join("no-repo"),
        )
        .installer;
        paths.repo_root = None;

        let adapter = AntigravityInstallerAdapter::new();
        let applied = adapter.apply(&paths, false, None).unwrap();
        assert!(applied.changed);
        let dest = gemini_home.join("config/plugins/flock");
        assert!(dest.join("plugin.json").is_file());
        assert!(dest.join("hooks.json").is_file());
        assert!(dest.join("scripts/flock-hook.mjs").is_file());
        assert!(dest.join("scripts/flock-mcp-bridge.mjs").is_file());
        assert!(dest.join("sidecars/flock-wake/sidecar.json").is_file());
        assert!(dest.join("sidecars/flock-wake/flock-sidecar.mjs").is_file());

        let checks = adapter.doctor(&paths).unwrap();
        let sidecar = checks
            .iter()
            .find(|c| c.name == "antigravity_sidecar")
            .unwrap();
        assert!(sidecar.ok, "expected sidecar doctor ok: {sidecar:?}");
        let drift = checks
            .iter()
            .find(|c| c.name == "antigravity_drift")
            .unwrap();
        assert!(drift.ok, "expected embedded drift ok: {drift:?}");
        assert!(
            drift.message.contains("embedded adapter"),
            "unexpected message: {}",
            drift.message
        );
    }
}
