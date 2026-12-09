//! [`GrokInstallerAdapter`] implementing [`flock_installer::HarnessInstallerAdapter`].
//!
//! Features:
//! - Hard Zero-Interference Redline guard: manages ONLY `mcpServers.flock` in
//!   `<cursor_dir>/mcp.json` via `build_patched_json_bytes`, `build_unpatched_json_bytes`,
//!   and `verify_json_zero_interference`, leaving all sibling MCP servers, key order, auth,
//!   CLI state, managed TOMLs, and VS Code `state.vscdb*` untouched.
//! - Writes `{"type": "http", "url": "http://127.0.0.1:PORT/mcp?peer=grok&token=..."}`
//!   (explicitly using `url`, NEVER `httpUrl`).
//! - Accurate `detect` (no false positives on absent directories; reports `token_stale=true`,
//!   `url_drift=true`, `type_drift=true`, and GUI/CLI process states).
//! - Lossless `apply` & `rollback` via `StashState.adapters["grok"]`.
//! - Comprehensive `doctor` diagnostics covering CLI/App install, JSON syntax & zero-interference
//!   round-trip check, `mcpServers.flock` registration/drift, and stash consistency.

use crate::layout::{
    GROK_CLI_BINARY, GROK_DISPLAY_NAME, GROK_HARNESS_ID, GROK_PEER_ID, GrokLayout,
};
use flock_core::fs_util::atomic_write_bytes;
use flock_core::paths::{load_or_create_auth_token, read_auth_token};
use flock_core::{
    ApplyResult, DoctorCheck, FlockError, HarnessDetection, HarnessTarget, Result, now_unix_secs,
};
use flock_installer::guard::{
    build_patched_json_bytes, build_unpatched_json_bytes, format_diff_preview, json_get_key_path,
    json_has_key_path, verify_json_zero_interference,
};
use flock_installer::stash::{allocate_backup_dir, load_stash, save_stash};
use flock_installer::{
    HarnessDescriptor, HarnessInstallerAdapter, HarnessIntegrationKind, InstallerPaths, StashState,
};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value as JsonValue};
use std::fs;
use std::path::Path;

const GROK_MCP_KEY_PATH: [&str; 2] = ["mcpServers", "flock"];

/// Structured adapter stash payload persisted under `StashState.adapters["grok"]`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct GrokAdapterStash {
    pub applied_at: i64,
    pub config_path: String,
    pub existed_before: bool,
    pub parent_existed_before: bool,
    #[serde(default)]
    pub container_existed_before: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub backup_file: Option<String>,
}

/// Self-contained Grok Build (formerly Cursor) JSON MCP installer adapter.
#[derive(Debug, Default, Clone, Copy)]
pub struct GrokInstallerAdapter;

impl GrokInstallerAdapter {
    pub const fn new() -> Self {
        Self
    }

    pub const fn harness_descriptor() -> HarnessDescriptor {
        HarnessDescriptor {
            id: GROK_HARNESS_ID,
            peer_id: GROK_PEER_ID,
            name: GROK_DISPLAY_NAME,
            target: HarnessTarget::Grok,
            cli_binary: Some(GROK_CLI_BINARY),
            cli_binary_aliases: &["agent", "cursor-agent", "grok-build"],
            supports_gui: true,
            supports_cli: true,
            integration: HarnessIntegrationKind::ExternalAdapter,
        }
    }
}

impl HarnessInstallerAdapter for GrokInstallerAdapter {
    fn id(&self) -> &'static str {
        GROK_HARNESS_ID
    }

    fn descriptor(&self) -> HarnessDescriptor {
        Self::harness_descriptor()
    }

    fn detect(&self, paths: &InstallerPaths) -> Result<HarnessDetection> {
        let layout = GrokLayout::from_installer_paths(paths);
        let desc = Self::harness_descriptor();

        let include_system_dirs = paths.path_env.is_some();
        let bin_path = layout.find_grok_binary(
            paths.path_env.as_deref(),
            &paths.extra_bin_dirs,
            include_system_dirs,
        );
        let app_exists = paths.probe_processes && layout.find_app_bundle(None).is_some();
        let data_exists = layout.has_grok_data_dir();

        // Never falsely report installed when neither Cursor/Grok data, CLI binary, nor app bundle exist.
        let installed = data_exists || bin_path.is_some() || app_exists;

        let mcp_json_path = layout.mcp_json_path();
        let current_token = read_auth_token(&paths.flock_home);
        let inspect = inspect_grok_mcp_config(&mcp_json_path, current_token.as_deref());
        let applied =
            inspect.has_entry && inspect.type_valid && inspect.url_valid && inspect.token_synced;

        let (proc_gui, proc_cli) = if paths.probe_processes {
            classify_grok_processes(&snapshot_processes())
        } else {
            (false, false)
        };
        let running_gui = desc.supports_gui && proc_gui;
        let running_cli = desc.supports_cli && (bin_path.is_some() || proc_cli);

        let mut details = format!(
            "cursor_dir={} (exists={}), mcp_json={} (applied={}), app_bundle={}",
            layout.cursor_dir.display(),
            data_exists,
            mcp_json_path.display(),
            applied,
            app_exists
        );
        if inspect.has_entry && !inspect.type_valid {
            details.push_str(", type_drift=true");
        }
        if inspect.has_entry && !inspect.url_valid {
            details.push_str(", url_drift=true");
        }
        if inspect.has_entry && !inspect.token_synced {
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
        let layout = GrokLayout::from_installer_paths(paths);
        let desc = Self::harness_descriptor();
        let mcp_json_path = layout.mcp_json_path();

        if layout.is_forbidden_path(&mcp_json_path) {
            return Err(FlockError::PermissionDenied(format!(
                "Refusing to modify forbidden path: {}",
                mcp_json_path.display()
            )));
        }

        let existed_before = mcp_json_path.is_file();
        let parent_existed_before = mcp_json_path.parent().is_some_and(|p| p.is_dir());
        let original_bytes = if existed_before {
            fs::read(&mcp_json_path)?
        } else {
            Vec::new()
        };
        let container_existed_before =
            existed_before && json_has_key_path(&original_bytes, &[GROK_MCP_KEY_PATH[0]]);

        let token = if dry_run {
            read_auth_token(&paths.flock_home).unwrap_or_else(|| "<generated-on-apply>".to_string())
        } else {
            load_or_create_auth_token(&paths.flock_home)?
        };
        let entry = build_grok_mcp_entry(&desc.mcp_url(&token));
        let proposed_bytes =
            build_patched_json_bytes(&original_bytes, &GROK_MCP_KEY_PATH, entry)?;

        if existed_before && proposed_bytes == original_bytes {
            return Ok(ApplyResult {
                target: HarnessTarget::Grok,
                dry_run,
                changed: false,
                diff_preview: String::new(),
                backup_path: None,
                needs_restart: false,
                message: "Grok Build Flock MCP config is already up to date.".to_string(),
            });
        }

        let diff_preview = format_diff_preview("mcp.json", &original_bytes, &proposed_bytes);
        if dry_run {
            return Ok(ApplyResult {
                target: HarnessTarget::Grok,
                dry_run: true,
                changed: true,
                diff_preview,
                backup_path: None,
                needs_restart: false,
                message: format!(
                    "Dry-run: would register mcpServers.flock in {}",
                    mcp_json_path.display()
                ),
            });
        }

        // Re-verify Zero-Interference immediately before mutating disk.
        verify_json_zero_interference(&original_bytes, &proposed_bytes, &GROK_MCP_KEY_PATH)?;

        let mut stash = load_stash(paths)?;
        let prior_stash = read_adapter_stash(&stash);
        let backup_root = match shared_backup {
            Some(dir) => dir.to_path_buf(),
            None => allocate_backup_dir(paths)?,
        };

        let mut this_apply_backup: Option<String> = None;
        if existed_before {
            let backup_file = backup_root.join("grok-mcp.json");
            atomic_write_bytes(
                &backup_file,
                &original_bytes,
                Some(&mcp_json_path),
                false,
            )?;
            this_apply_backup = Some(backup_file.display().to_string());
        }

        atomic_write_bytes(
            &mcp_json_path,
            &proposed_bytes,
            existed_before.then_some(mcp_json_path.as_path()),
            false,
        )?;

        let new_stash = match prior_stash {
            Some(prev) => GrokAdapterStash {
                applied_at: now_unix_secs(),
                config_path: mcp_json_path.display().to_string(),
                existed_before: prev.existed_before,
                parent_existed_before: prev.parent_existed_before,
                container_existed_before: prev.container_existed_before,
                backup_file: prev.backup_file.or_else(|| this_apply_backup.clone()),
            },
            None => GrokAdapterStash {
                applied_at: now_unix_secs(),
                config_path: mcp_json_path.display().to_string(),
                existed_before,
                parent_existed_before,
                container_existed_before,
                backup_file: this_apply_backup.clone(),
            },
        };
        write_adapter_stash(&mut stash, Some(new_stash))?;
        save_stash(paths, &stash)?;
        cleanup_empty_dir(&backup_root);

        Ok(ApplyResult {
            target: HarnessTarget::Grok,
            dry_run: false,
            changed: true,
            diff_preview,
            backup_path: this_apply_backup,
            needs_restart: false,
            message: format!(
                "Registered mcpServers.flock in {} (sibling MCP servers & auth/state untouched).",
                mcp_json_path.display()
            ),
        })
    }

    fn rollback(
        &self,
        paths: &InstallerPaths,
        dry_run: bool,
        shared_backup: Option<&Path>,
    ) -> Result<ApplyResult> {
        let layout = GrokLayout::from_installer_paths(paths);
        let mcp_json_path = layout.mcp_json_path();

        if layout.is_forbidden_path(&mcp_json_path) {
            return Err(FlockError::PermissionDenied(format!(
                "Refusing to modify forbidden path: {}",
                mcp_json_path.display()
            )));
        }

        let mut stash = load_stash(paths)?;
        let prior_stash = read_adapter_stash(&stash);

        if !mcp_json_path.is_file() {
            if !dry_run && prior_stash.is_some() {
                write_adapter_stash(&mut stash, None)?;
                save_stash(paths, &stash)?;
            }
            return Ok(ApplyResult {
                target: HarnessTarget::Grok,
                dry_run,
                changed: false,
                diff_preview: String::new(),
                backup_path: None,
                needs_restart: false,
                message: "Grok Build Flock MCP config is not applied; nothing to roll back."
                    .to_string(),
            });
        }

        let current_bytes = fs::read(&mcp_json_path)?;
        let has_flock = json_has_key_path(&current_bytes, &GROK_MCP_KEY_PATH);
        if !has_flock && prior_stash.is_none() {
            return Ok(ApplyResult {
                target: HarnessTarget::Grok,
                dry_run,
                changed: false,
                diff_preview: String::new(),
                backup_path: None,
                needs_restart: false,
                message: "Grok Build Flock MCP config is not applied; nothing to roll back."
                    .to_string(),
            });
        }

        let prune_parent = prior_stash
            .as_ref()
            .is_none_or(|s| !s.container_existed_before);
        let (stripped_bytes, is_empty_doc) =
            build_unpatched_json_bytes(&current_bytes, &GROK_MCP_KEY_PATH, prune_parent)?;

        let remove_created_file = prior_stash
            .as_ref()
            .is_some_and(|s| !s.existed_before)
            && is_empty_doc;
        let remove_empty_parent = prior_stash
            .as_ref()
            .is_some_and(|s| !s.parent_existed_before);

        let restored_bytes = if remove_created_file {
            Vec::new()
        } else if let Some(backup_bytes) = prior_stash
            .as_ref()
            .filter(|s| s.existed_before)
            .and_then(|s| s.backup_file.as_deref())
            .and_then(|p| fs::read(p).ok())
            && verify_json_zero_interference(&backup_bytes, &current_bytes, &GROK_MCP_KEY_PATH)
                .is_ok()
        {
            backup_bytes
        } else {
            stripped_bytes
        };

        let changed = remove_created_file || restored_bytes != current_bytes;
        let diff_preview = if changed {
            format_diff_preview("mcp.json", &current_bytes, &restored_bytes)
        } else {
            String::new()
        };

        if dry_run {
            let msg = if remove_created_file {
                format!(
                    "Dry-run: would remove Flock-created {}",
                    mcp_json_path.display()
                )
            } else {
                format!(
                    "Dry-run: would remove mcpServers.flock from {}",
                    mcp_json_path.display()
                )
            };
            return Ok(ApplyResult {
                target: HarnessTarget::Grok,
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
            let pre_rb = backup_root.join("grok-mcp.json.pre-rollback");
            atomic_write_bytes(&pre_rb, &current_bytes, Some(&mcp_json_path), false)?;
            rollback_backup = Some(pre_rb.display().to_string());

            if remove_created_file {
                fs::remove_file(&mcp_json_path)?;
                if remove_empty_parent && let Some(parent) = mcp_json_path.parent() {
                    cleanup_empty_dir(parent);
                }
            } else {
                atomic_write_bytes(
                    &mcp_json_path,
                    &restored_bytes,
                    Some(&mcp_json_path),
                    false,
                )?;
            }
            cleanup_empty_dir(&backup_root);
        }

        if prior_stash.is_some() {
            write_adapter_stash(&mut stash, None)?;
            save_stash(paths, &stash)?;
        }

        Ok(ApplyResult {
            target: HarnessTarget::Grok,
            dry_run: false,
            changed: changed || prior_stash.is_some(),
            diff_preview,
            backup_path: rollback_backup,
            needs_restart: false,
            message: format!(
                "Rolled back mcpServers.flock from {}.",
                mcp_json_path.display()
            ),
        })
    }

    fn doctor(&self, paths: &InstallerPaths) -> Result<Vec<DoctorCheck>> {
        let layout = GrokLayout::from_installer_paths(paths);
        let mut checks = Vec::new();

        let include_system_dirs = paths.path_env.is_some();
        let bin_path = layout.find_grok_binary(
            paths.path_env.as_deref(),
            &paths.extra_bin_dirs,
            include_system_dirs,
        );
        let app_bundle = if paths.probe_processes {
            layout.find_app_bundle(None)
        } else {
            None
        };
        let data_exists = layout.has_grok_data_dir();
        let installed = data_exists || bin_path.is_some() || app_bundle.is_some();

        checks.push(DoctorCheck {
            name: "grok_install".to_string(),
            ok: installed,
            message: if installed {
                format!(
                    "Grok Build detected (cursor_dir={}, bin={}, app={})",
                    layout.cursor_dir.display(),
                    bin_path
                        .as_ref()
                        .map(|p| p.display().to_string())
                        .unwrap_or_else(|| "not-in-path".to_string()),
                    app_bundle
                        .as_ref()
                        .map(|p| p.display().to_string())
                        .unwrap_or_else(|| "not-found".to_string()),
                )
            } else {
                format!(
                    "Grok Build not detected (neither {}, `agent`/`cursor-agent` binary, nor Grok Build.app found)",
                    layout.cursor_dir.display()
                )
            },
            target: Some(GROK_HARNESS_ID.to_string()),
        });

        let mcp_json_path = layout.mcp_json_path();
        if !mcp_json_path.is_file() {
            checks.push(DoctorCheck {
                name: "grok_mcp_json".to_string(),
                ok: !installed,
                message: format!(
                    "Grok Build mcp.json not found at {} (run `flock apply --target grok`)",
                    mcp_json_path.display()
                ),
                target: Some(GROK_HARNESS_ID.to_string()),
            });
            return Ok(checks);
        }

        let bytes = fs::read(&mcp_json_path)?;
        let zi_ok = build_unpatched_json_bytes(&bytes, &GROK_MCP_KEY_PATH, false).is_ok();
        checks.push(DoctorCheck {
            name: "grok_mcp_json_syntax".to_string(),
            ok: zi_ok,
            message: if zi_ok {
                format!(
                    "Valid JSON and zero-interference clean at {}",
                    mcp_json_path.display()
                )
            } else {
                format!(
                    "Invalid JSON or zero-interference round-trip check failed for {}",
                    mcp_json_path.display()
                )
            },
            target: Some(GROK_HARNESS_ID.to_string()),
        });

        let current_token = read_auth_token(&paths.flock_home);
        let inspect = inspect_grok_mcp_bytes(&bytes, current_token.as_deref());
        let reg_ok = zi_ok
            && inspect.has_entry
            && inspect.type_valid
            && inspect.url_valid
            && inspect.token_synced;
        let reg_msg = if reg_ok {
            format!(
                "mcpServers.flock registered with type=\"http\", valid peer=grok URL, and synced auth token in {}",
                mcp_json_path.display()
            )
        } else if !inspect.has_entry {
            format!(
                "Missing mcpServers.flock in {} (run `flock apply --target grok`)",
                mcp_json_path.display()
            )
        } else if !inspect.type_valid {
            format!(
                "mcpServers.flock type_drift=true (expected type=\"http\") in {} (re-run `flock apply --target grok`)",
                mcp_json_path.display()
            )
        } else if !inspect.url_valid {
            format!(
                "mcpServers.flock url_drift=true (expected HTTP `url` with peer=grok) in {} (re-run `flock apply --target grok`)",
                mcp_json_path.display()
            )
        } else {
            format!(
                "mcpServers.flock token_stale=true vs auth.token in {} (re-run `flock apply --target grok`)",
                mcp_json_path.display()
            )
        };
        checks.push(DoctorCheck {
            name: "grok_mcp_registration".to_string(),
            ok: reg_ok,
            message: reg_msg,
            target: Some(GROK_HARNESS_ID.to_string()),
        });

        let stash = load_stash(paths)?;
        let stashed = read_adapter_stash(&stash).is_some();
        let stash_consistent = !stashed || inspect.has_entry;
        checks.push(DoctorCheck {
            name: "grok_stash_consistency".to_string(),
            ok: stash_consistent,
            message: if stash_consistent {
                "Grok Build stash state matches mcp.json".to_string()
            } else {
                "Stash records Grok Build as applied, but mcpServers.flock was removed from mcp.json"
                    .to_string()
            },
            target: Some(GROK_HARNESS_ID.to_string()),
        });

        Ok(checks)
    }
}

// ============================================================================
// Inspection & Helpers
// ============================================================================

#[derive(Debug, Default)]
struct GrokMcpInspect {
    has_entry: bool,
    type_valid: bool,
    url_valid: bool,
    token_synced: bool,
}

fn inspect_grok_mcp_config(path: &Path, expected_token: Option<&str>) -> GrokMcpInspect {
    let Ok(bytes) = fs::read(path) else {
        return GrokMcpInspect::default();
    };
    inspect_grok_mcp_bytes(&bytes, expected_token)
}

fn inspect_grok_mcp_bytes(bytes: &[u8], expected_token: Option<&str>) -> GrokMcpInspect {
    let Ok(val) = serde_json::from_slice::<JsonValue>(bytes) else {
        return GrokMcpInspect::default();
    };
    let Some(entry) = json_get_key_path(&val, &GROK_MCP_KEY_PATH) else {
        return GrokMcpInspect::default();
    };
    let Some(obj) = entry.as_object() else {
        return GrokMcpInspect {
            has_entry: true,
            ..Default::default()
        };
    };

    let type_valid = obj
        .get("type")
        .and_then(JsonValue::as_str)
        .is_some_and(|t| t == "http");

    // Must use `url`, NOT `httpUrl`.
    let has_forbidden_http_url = obj.contains_key("httpUrl");
    let Some(url) = obj.get("url").and_then(JsonValue::as_str) else {
        return GrokMcpInspect {
            has_entry: true,
            type_valid,
            url_valid: false,
            token_synced: false,
        };
    };

    let url_valid = !has_forbidden_http_url
        && url.contains("/mcp")
        && extract_query_param(url, "peer").is_some_and(|p| p == GROK_PEER_ID);
    let token_synced = match expected_token {
        Some(expected) => extract_query_param(url, "token").is_some_and(|tok| tok == expected),
        None => false,
    };

    GrokMcpInspect {
        has_entry: true,
        type_valid,
        url_valid,
        token_synced,
    }
}

fn build_grok_mcp_entry(mcp_url: &str) -> JsonValue {
    let mut map = Map::new();
    map.insert("type".to_string(), JsonValue::String("http".to_string()));
    map.insert("url".to_string(), JsonValue::String(mcp_url.to_string()));
    JsonValue::Object(map)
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

fn read_adapter_stash(stash: &StashState) -> Option<GrokAdapterStash> {
    stash
        .adapters
        .get(GROK_HARNESS_ID)
        .or_else(|| stash.adapters.get("cursor"))
        .and_then(|v| serde_json::from_value::<GrokAdapterStash>(v.clone()).ok())
}

fn write_adapter_stash(stash: &mut StashState, entry: Option<GrokAdapterStash>) -> Result<()> {
    stash.adapters.remove("cursor");
    match entry {
        Some(val) => {
            stash
                .adapters
                .insert(GROK_HARNESS_ID.to_string(), serde_json::to_value(val)?);
        }
        None => {
            stash.adapters.remove(GROK_HARNESS_ID);
        }
    }
    Ok(())
}

fn cleanup_empty_dir(dir: &Path) {
    if fs::read_dir(dir)
        .ok()
        .is_some_and(|mut it| it.next().is_none())
    {
        let _ = fs::remove_dir(dir);
    }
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

/// Classifies running Grok Build / Cursor GUI and CLI processes `(running_gui, running_cli)`
/// from raw process command lines.
pub fn classify_grok_processes(processes: &[String]) -> (bool, bool) {
    let mut gui = false;
    let mut cli = false;

    for args in processes {
        let lower = args.to_ascii_lowercase();
        if !args.contains('/') && !args.contains('\\') && lower.ends_with(".exe") {
            if lower == "grok build.exe" || lower == "cursor.exe" {
                gui = true;
            } else if lower == "agent.exe" || lower == "cursor-agent.exe" {
                cli = true;
            }
            continue;
        }
        if lower.contains("crashpad_handler")
            || lower.contains("flock-desktop")
            || lower.contains("flock daemon")
            || lower.contains("cursor-tunnel")
        {
            continue;
        }

        if (lower.contains("grok build.app/contents/macos/")
            || lower.contains("cursor.app/contents/macos/"))
            && !lower.contains(" helper")
            && !lower.contains("electron_run_as_node")
            && !lower.contains("/resources/app/")
        {
            gui = true;
            continue;
        }

        if lower.contains(".app/contents/macos/") {
            continue;
        }

        let mut parts = args.split_whitespace();
        if let Some(tok0) = parts.next() {
            let base = tok0
                .trim_matches(|c| c == '"' || c == '\'')
                .rsplit(['/', '\\'])
                .next()
                .unwrap_or(tok0)
                .to_ascii_lowercase();
            if matches!(
                base.as_str(),
                "agent" | "agent.exe" | "cursor-agent" | "cursor-agent.exe"
            ) || (matches!(
                base.as_str(),
                "grok-build" | "grok-build.exe" | "cursor" | "cursor.exe"
            ) && parts.next() == Some("agent"))
            {
                cli = true;
            }
        }
    }

    (gui, cli)
}
