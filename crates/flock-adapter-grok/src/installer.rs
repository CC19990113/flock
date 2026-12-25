//! [`GrokInstallerAdapter`] implementing [`flock_installer::HarnessInstallerAdapter`].
//!
//! Features:
//! - Hard Zero-Interference Redline guard:
//!   1. `<cursor_dir>/mcp.json` (`mcpServers.flock`): manages ONLY `mcpServers.flock` via
//!      `build_patched_json_bytes`, `build_unpatched_json_bytes`, and
//!      `verify_json_zero_interference`, leaving all sibling MCP servers, key order, auth,
//!      CLI state, managed TOMLs, and VS Code `state.vscdb*` untouched.
//!   2. `<cursor_dir>/cli-config.json` (`permissions.allow`): appends ONLY `"Mcp(flock:*)"`
//!      via `build_patched_cli_config_allowlist_bytes` and
//!      `verify_cli_config_allowlist_zero_interference`, leaving `authInfo`, `model`,
//!      `selectedModel`, `approvalMode`, `network`, `privacyCache`, `permissions.deny`, and
//!      existing `permissions.allow` entries 100% untouched.
//! - Writes `{"type": "http", "url": "http://127.0.0.1:PORT/mcp?peer=grok&token=..."}`
//!   (explicitly using `url`, NEVER `httpUrl`).
//! - Accurate `detect` (no false positives on absent directories; reports `token_stale=true`,
//!   `url_drift=true`, `type_drift=true`, `permissions_drift=true`, and GUI/CLI process states).
//! - Lossless `apply` & `rollback` via `StashState.adapters["grok"]` across both files.
//! - Comprehensive `doctor` diagnostics covering CLI/App install, JSON syntax & zero-interference
//!   round-trip checks, `mcpServers.flock` registration/drift, `cli-config.json` permissions,
//!   and stash consistency.

use crate::layout::{
    GROK_CLI_BINARY, GROK_DISPLAY_NAME, GROK_HARNESS_ID, GROK_PEER_ID, GrokLayout,
};
use flock_core::fs_util::atomic_write_bytes;
use flock_core::paths::{load_or_create_auth_token, read_auth_token};
use flock_core::{
    ApplyResult, DoctorCheck, FlockError, HarnessDetection, HarnessTarget, Result, now_unix_secs,
};
use flock_installer::guard::{
    build_patched_json_bytes, build_unpatched_json_bytes, format_allowlist_preview,
    format_json_path_preview, json_get_key_path, json_has_key_path, json_strict_eq_preserving_order,
    verify_json_zero_interference,
};
use flock_installer::stash::{allocate_backup_dir, load_stash, save_stash};
use flock_installer::{
    HarnessDescriptor, HarnessInstallerAdapter, HarnessIntegrationKind, InstallerPaths, StashState,
};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value as JsonValue};
use std::fs;
use std::path::{Path, PathBuf};

const GROK_MCP_KEY_PATH: [&str; 2] = ["mcpServers", "flock"];
const GROK_PERMISSIONS_ARRAY_PATH: [&str; 2] = ["permissions", "allow"];

/// Canonical Flock MCP permission entry registered in Grok Build / Cursor CLI's
/// `<cursor_dir>/cli-config.json` (`permissions.allow`).
pub const GROK_FLOCK_MCP_PERMISSION_ENTRY: &str = "Mcp(flock:*)";

/// Canonical Flock MCP permission entries managed in `<cursor_dir>/cli-config.json`.
pub const GROK_FLOCK_MCP_PERMISSION_ENTRIES: &[&str] = &[GROK_FLOCK_MCP_PERMISSION_ENTRY];

/// Lossless stash metadata for `<cursor_dir>/cli-config.json` (`permissions.allow`).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct GrokCliConfigStash {
    pub path: String,
    pub created: bool,
    pub existed_before: bool,
    pub parent_existed_before: bool,
    #[serde(default)]
    pub container_existed_before: bool,
    #[serde(default)]
    pub leaf_container_existed_before: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub added_entries: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub backup_file: Option<String>,
}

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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cli_config: Option<GrokCliConfigStash>,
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
        let cli_config_path = layout.cli_config_path();
        let current_token = read_auth_token(&paths.flock_home);
        let inspect = inspect_grok_mcp_config(&mcp_json_path, current_token.as_deref());
        let mcp_applied =
            inspect.has_entry && inspect.type_valid && inspect.url_valid && inspect.token_synced;
        let perms_ok = inspect_grok_cli_permissions(&cli_config_path);
        let applied = mcp_applied && perms_ok;

        let (proc_gui, proc_cli) = if paths.probe_processes {
            classify_grok_processes(&snapshot_processes())
        } else {
            (false, false)
        };
        let running_gui = desc.supports_gui && proc_gui;
        let running_cli = desc.supports_cli && (bin_path.is_some() || proc_cli);

        let mut details = format!(
            "cursor_dir={} (exists={}), mcp_json={} (applied={}), cli_config={} (perms={}), app_bundle={}",
            layout.cursor_dir.display(),
            data_exists,
            mcp_json_path.display(),
            mcp_applied,
            cli_config_path.display(),
            perms_ok,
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
        if (cli_config_path.is_file() || inspect.has_entry) && !perms_ok {
            details.push_str(", permissions_drift=true");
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
        let cli_config_path = layout.cli_config_path();

        if layout.is_forbidden_path(&mcp_json_path) {
            return Err(FlockError::PermissionDenied(format!(
                "Refusing to modify forbidden path: {}",
                mcp_json_path.display()
            )));
        }
        if is_core_redline_path(&layout, &cli_config_path) {
            return Err(FlockError::PermissionDenied(format!(
                "Refusing to modify forbidden path: {}",
                cli_config_path.display()
            )));
        }

        // Validate/plan cli-config.json before generating auth.token or touching disk.
        let cli_plan = prepare_cli_config_allowlist_patch(
            &cli_config_path,
            "cli-config.json",
            &GROK_PERMISSIONS_ARRAY_PATH,
            GROK_FLOCK_MCP_PERMISSION_ENTRIES,
        )?;

        let token = if dry_run {
            read_auth_token(&paths.flock_home).unwrap_or_else(|| "<generated-on-apply>".to_string())
        } else {
            load_or_create_auth_token(&paths.flock_home)?
        };
        let entry = build_grok_mcp_entry(&desc.mcp_url(&token));
        let mcp_plan = prepare_json_object_patch(
            &mcp_json_path,
            "mcp.json",
            &GROK_MCP_KEY_PATH,
            entry,
        )?;

        if !mcp_plan.changed && !cli_plan.changed {
            return Ok(ApplyResult {
                target: HarnessTarget::Grok,
                dry_run,
                changed: false,
                diff_preview: String::new(),
                backup_path: None,
                needs_restart: false,
                message: "Grok Build Flock MCP config and CLI permissions are already up to date."
                    .to_string(),
            });
        }

        let diff_preview = join_non_empty_diffs(&[
            mcp_plan.diff_preview.clone(),
            cli_plan.diff_preview.clone(),
        ]);
        if dry_run {
            return Ok(ApplyResult {
                target: HarnessTarget::Grok,
                dry_run: true,
                changed: true,
                diff_preview,
                backup_path: None,
                needs_restart: false,
                message: format!(
                    "Dry-run: would register mcpServers.flock in {} and pre-authorize {} in {}",
                    mcp_json_path.display(),
                    GROK_FLOCK_MCP_PERMISSION_ENTRY,
                    cli_config_path.display()
                ),
            });
        }

        // Re-verify Zero-Interference immediately before mutating disk.
        if mcp_plan.changed {
            verify_json_zero_interference(
                &mcp_plan.original_bytes,
                &mcp_plan.proposed_bytes,
                &GROK_MCP_KEY_PATH,
            )?;
        }
        if cli_plan.changed {
            verify_cli_config_allowlist_zero_interference(
                &cli_plan.original_bytes,
                &cli_plan.proposed_bytes,
                &GROK_PERMISSIONS_ARRAY_PATH,
                GROK_FLOCK_MCP_PERMISSION_ENTRIES,
            )?;
        }

        let mut stash = load_stash(paths)?;
        let prior_stash = read_adapter_stash(&stash);
        let backup_root = match shared_backup {
            Some(dir) => dir.to_path_buf(),
            None => allocate_backup_dir(paths)?,
        };

        let mut first_backup: Option<String> = None;
        let mcp_backup = commit_json_plan(
            &mcp_plan,
            &backup_root,
            "grok-mcp.json",
            &mut first_backup,
        )?;
        let cli_backup = commit_json_plan(
            &cli_plan,
            &backup_root,
            "grok-cli-config.json",
            &mut first_backup,
        )?;

        let new_cli_stash = match prior_stash.as_ref().and_then(|s| s.cli_config.clone()) {
            Some(prev) => merge_cli_config_stash(prev, &cli_plan, cli_backup),
            None => new_cli_config_stash(&cli_plan, cli_backup),
        };

        let new_stash = match prior_stash {
            Some(prev) => GrokAdapterStash {
                applied_at: now_unix_secs(),
                config_path: mcp_json_path.display().to_string(),
                existed_before: prev.existed_before,
                parent_existed_before: prev.parent_existed_before,
                container_existed_before: prev.container_existed_before,
                backup_file: prev.backup_file.or(mcp_backup),
                cli_config: Some(new_cli_stash),
            },
            None => GrokAdapterStash {
                applied_at: now_unix_secs(),
                config_path: mcp_json_path.display().to_string(),
                existed_before: mcp_plan.existed_before,
                parent_existed_before: mcp_plan.parent_existed_before,
                container_existed_before: mcp_plan.container_existed_before,
                backup_file: mcp_backup,
                cli_config: Some(new_cli_stash),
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
            backup_path: first_backup,
            needs_restart: false,
            message: format!(
                "Registered mcpServers.flock in {} and pre-authorized {} in {} (sibling MCP servers, authInfo, model, approvalMode & permissions.deny untouched).",
                mcp_json_path.display(),
                GROK_FLOCK_MCP_PERMISSION_ENTRY,
                cli_config_path.display()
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
        let cli_config_path = layout.cli_config_path();

        if layout.is_forbidden_path(&mcp_json_path) {
            return Err(FlockError::PermissionDenied(format!(
                "Refusing to modify forbidden path: {}",
                mcp_json_path.display()
            )));
        }
        if is_core_redline_path(&layout, &cli_config_path) {
            return Err(FlockError::PermissionDenied(format!(
                "Refusing to modify forbidden path: {}",
                cli_config_path.display()
            )));
        }

        let mut stash = load_stash(paths)?;
        let prior_stash = read_adapter_stash(&stash);

        let mcp_rb = prepare_mcp_json_rollback(
            &mcp_json_path,
            "mcp.json",
            &GROK_MCP_KEY_PATH,
            prior_stash.as_ref(),
        )?;
        let cli_rb = prepare_cli_config_allowlist_rollback(
            &cli_config_path,
            "cli-config.json",
            &GROK_PERMISSIONS_ARRAY_PATH,
            GROK_FLOCK_MCP_PERMISSION_ENTRIES,
            prior_stash.as_ref().and_then(|s| s.cli_config.as_ref()),
        )?;

        let any_changed = mcp_rb.changed || cli_rb.changed;
        if !any_changed && prior_stash.is_none() {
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

        let diff_preview = join_non_empty_diffs(&[
            mcp_rb.diff_preview.clone(),
            cli_rb.diff_preview.clone(),
        ]);

        if dry_run {
            return Ok(ApplyResult {
                target: HarnessTarget::Grok,
                dry_run: true,
                changed: any_changed || prior_stash.is_some(),
                diff_preview,
                backup_path: None,
                needs_restart: false,
                message: format!(
                    "Dry-run: would roll back Flock entries from {} and {}",
                    mcp_json_path.display(),
                    cli_config_path.display()
                ),
            });
        }

        let mut rollback_backup: Option<String> = None;
        if any_changed {
            let backup_root = match shared_backup {
                Some(dir) => dir.to_path_buf(),
                None => allocate_backup_dir(paths)?,
            };
            commit_json_rollback(
                &mcp_rb,
                &backup_root,
                "grok-mcp.json.pre-rollback",
                &mut rollback_backup,
            )?;
            commit_json_rollback(
                &cli_rb,
                &backup_root,
                "grok-cli-config.json.pre-rollback",
                &mut rollback_backup,
            )?;
            cleanup_empty_dir(&backup_root);
        }

        if prior_stash.is_some() {
            write_adapter_stash(&mut stash, None)?;
            save_stash(paths, &stash)?;
        }

        Ok(ApplyResult {
            target: HarnessTarget::Grok,
            dry_run: false,
            changed: any_changed || prior_stash.is_some(),
            diff_preview,
            backup_path: rollback_backup,
            needs_restart: false,
            message: format!(
                "Rolled back mcpServers.flock from {} and {} from {}.",
                mcp_json_path.display(),
                GROK_FLOCK_MCP_PERMISSION_ENTRY,
                cli_config_path.display()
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
            ok: true,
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
                    "Grok Build not detected on this host (neither {}, `agent`/`cursor-agent` binary, nor Grok Build.app found)",
                    layout.cursor_dir.display()
                )
            },
            target: Some(GROK_HARNESS_ID.to_string()),
        });

        let mcp_json_path = layout.mcp_json_path();
        let mcp_has_entry = if !mcp_json_path.is_file() {
            checks.push(DoctorCheck {
                name: "grok_mcp_json".to_string(),
                ok: !installed,
                message: format!(
                    "Grok Build mcp.json not found at {} (run `flock apply --target grok`)",
                    mcp_json_path.display()
                ),
                target: Some(GROK_HARNESS_ID.to_string()),
            });
            false
        } else {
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
            inspect.has_entry
        };

        let cli_config_path = layout.cli_config_path();
        let (cli_perms_check, cli_has_entries) =
            check_grok_cli_permissions_doctor(&cli_config_path, installed);
        checks.push(cli_perms_check);

        let stash = load_stash(paths)?;
        let prior_stash = read_adapter_stash(&stash);
        let stashed = prior_stash.is_some();
        let cli_perms_stashed = prior_stash
            .as_ref()
            .and_then(|s| s.cli_config.as_ref())
            .is_some_and(|c| !c.added_entries.is_empty() || c.created);
        let stash_consistent =
            !stashed || (mcp_has_entry && (!cli_perms_stashed || cli_has_entries));
        checks.push(DoctorCheck {
            name: "grok_stash_consistency".to_string(),
            ok: stash_consistent,
            message: if stash_consistent {
                "Grok Build stash state matches mcp.json and cli-config.json".to_string()
            } else {
                "Stash records Grok Build as applied, but Flock entries were removed from mcp.json or cli-config.json"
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

fn is_core_redline_path(layout: &GrokLayout, path: &Path) -> bool {
    // `is_forbidden_path` intentionally blocks `cli-config.json` for generic/asset writes,
    // so validate `cursor_dir` against core redlines via a sibling path and ensure `path` is
    // strictly `<cursor_dir>/cli-config.json`.
    path != layout.cli_config_path() || layout.is_forbidden_path(&layout.mcp_json_path())
}

fn inspect_grok_cli_permissions(path: &Path) -> bool {
    let Ok(bytes) = fs::read(path) else {
        return false;
    };
    json_array_contains_all(
        &bytes,
        &GROK_PERMISSIONS_ARRAY_PATH,
        GROK_FLOCK_MCP_PERMISSION_ENTRIES,
    )
}

fn check_grok_cli_permissions_doctor(path: &Path, installed: bool) -> (DoctorCheck, bool) {
    if !path.is_file() {
        let message = if installed {
            format!(
                "permissions_drift=true: Grok Build cli-config.json not found at {} (run `flock apply --target grok`)",
                path.display()
            )
        } else {
            format!(
                "Grok Build cli-config.json not found at {} (run `flock apply --target grok`)",
                path.display()
            )
        };
        return (
            DoctorCheck {
                name: "grok_cli_permissions".to_string(),
                ok: !installed,
                message,
                target: Some(GROK_HARNESS_ID.to_string()),
            },
            false,
        );
    }

    let Ok(bytes) = fs::read(path) else {
        return (
            DoctorCheck {
                name: "grok_cli_permissions".to_string(),
                ok: false,
                message: format!("Failed to read {}", path.display()),
                target: Some(GROK_HARNESS_ID.to_string()),
            },
            false,
        );
    };

    let zi_ok = build_unpatched_cli_config_allowlist_bytes(
        &bytes,
        &GROK_PERMISSIONS_ARRAY_PATH,
        GROK_FLOCK_MCP_PERMISSION_ENTRIES,
        false,
        false,
    )
    .is_ok();
    let has_all = json_array_contains_all(
        &bytes,
        &GROK_PERMISSIONS_ARRAY_PATH,
        GROK_FLOCK_MCP_PERMISSION_ENTRIES,
    );
    let has_any = json_array_contains_any(
        &bytes,
        &GROK_PERMISSIONS_ARRAY_PATH,
        GROK_FLOCK_MCP_PERMISSION_ENTRIES,
    );
    let ok = zi_ok && has_all;

    let msg = if ok {
        format!(
            "permissions_allowed=true ({} pre-authorized, authInfo/model/approvalMode untouched) in {}",
            GROK_FLOCK_MCP_PERMISSION_ENTRY,
            path.display()
        )
    } else if !zi_ok {
        format!(
            "Invalid JSON or allowlist zero-interference check failed in {}",
            path.display()
        )
    } else {
        format!(
            "permissions_drift=true (missing {} in permissions.allow) in {} (run `flock apply --target grok`)",
            GROK_FLOCK_MCP_PERMISSION_ENTRY,
            path.display()
        )
    };

    (
        DoctorCheck {
            name: "grok_cli_permissions".to_string(),
            ok,
            message: msg,
            target: Some(GROK_HARNESS_ID.to_string()),
        },
        has_any,
    )
}

// ============================================================================
// Apply / Rollback Plan Execution
// ============================================================================

struct JsonPatchPlan {
    path: PathBuf,
    existed_before: bool,
    parent_existed_before: bool,
    container_existed_before: bool,
    leaf_container_existed_before: bool,
    original_bytes: Vec<u8>,
    proposed_bytes: Vec<u8>,
    changed: bool,
    diff_preview: String,
}

fn prepare_json_object_patch(
    path: &Path,
    label: &str,
    key_path: &[&str],
    entry: JsonValue,
) -> Result<JsonPatchPlan> {
    let existed_before = path.is_file();
    let parent_existed_before = path.parent().is_some_and(|p| p.is_dir());
    let original_bytes = if existed_before {
        fs::read(path)?
    } else {
        Vec::new()
    };
    let container_existed_before =
        existed_before && key_path.len() >= 2 && json_has_key_path(&original_bytes, &[key_path[0]]);
    let leaf_container_existed_before = container_existed_before;

    let proposed_bytes = build_patched_json_bytes(&original_bytes, key_path, entry)?;
    let changed = !(existed_before && proposed_bytes == original_bytes);
    let diff_preview = if changed {
        format_json_path_preview(label, &original_bytes, &proposed_bytes, key_path)
    } else {
        String::new()
    };

    Ok(JsonPatchPlan {
        path: path.to_path_buf(),
        existed_before,
        parent_existed_before,
        container_existed_before,
        leaf_container_existed_before,
        original_bytes,
        proposed_bytes,
        changed,
        diff_preview,
    })
}

fn prepare_cli_config_allowlist_patch(
    path: &Path,
    label: &str,
    array_path: &[&str],
    managed_entries: &[&str],
) -> Result<JsonPatchPlan> {
    let existed_before = path.is_file();
    let parent_existed_before = path.parent().is_some_and(|p| p.is_dir());
    let original_bytes = if existed_before {
        fs::read(path)?
    } else {
        Vec::new()
    };
    let container_existed_before =
        existed_before && json_has_key_path(&original_bytes, &[array_path[0]]);
    let leaf_container_existed_before =
        existed_before && json_has_key_path(&original_bytes, array_path);

    let proposed_bytes =
        build_patched_cli_config_allowlist_bytes(&original_bytes, array_path, managed_entries)?;
    let changed = !(existed_before && proposed_bytes == original_bytes);
    let diff_preview = if changed {
        format_allowlist_preview(label, &original_bytes, &proposed_bytes, managed_entries)
    } else {
        String::new()
    };

    Ok(JsonPatchPlan {
        path: path.to_path_buf(),
        existed_before,
        parent_existed_before,
        container_existed_before,
        leaf_container_existed_before,
        original_bytes,
        proposed_bytes,
        changed,
        diff_preview,
    })
}

fn commit_json_plan(
    plan: &JsonPatchPlan,
    backup_root: &Path,
    backup_name: &str,
    first_backup: &mut Option<String>,
) -> Result<Option<String>> {
    if !plan.changed {
        return Ok(None);
    }
    let mut backup_path_str = None;
    if plan.existed_before {
        let backup_file = backup_root.join(backup_name);
        atomic_write_bytes(&backup_file, &plan.original_bytes, Some(&plan.path), false)?;
        let s = backup_file.display().to_string();
        if first_backup.is_none() {
            *first_backup = Some(s.clone());
        }
        backup_path_str = Some(s);
    }
    atomic_write_bytes(
        &plan.path,
        &plan.proposed_bytes,
        plan.existed_before.then_some(plan.path.as_path()),
        false,
    )?;
    Ok(backup_path_str)
}

fn new_cli_config_stash(plan: &JsonPatchPlan, backup_file: Option<String>) -> GrokCliConfigStash {
    let added_entries = if plan.changed {
        vec![GROK_FLOCK_MCP_PERMISSION_ENTRY.to_string()]
    } else {
        Vec::new()
    };
    GrokCliConfigStash {
        path: plan.path.display().to_string(),
        created: !plan.existed_before && plan.changed,
        existed_before: plan.existed_before,
        parent_existed_before: plan.parent_existed_before,
        container_existed_before: plan.container_existed_before,
        leaf_container_existed_before: plan.leaf_container_existed_before,
        added_entries,
        backup_file,
    }
}

fn merge_cli_config_stash(
    mut prev: GrokCliConfigStash,
    plan: &JsonPatchPlan,
    new_backup: Option<String>,
) -> GrokCliConfigStash {
    if plan.changed
        && !prev
            .added_entries
            .iter()
            .any(|e| e == GROK_FLOCK_MCP_PERMISSION_ENTRY)
    {
        prev.added_entries
            .push(GROK_FLOCK_MCP_PERMISSION_ENTRY.to_string());
    }
    GrokCliConfigStash {
        path: plan.path.display().to_string(),
        created: prev.created,
        existed_before: prev.existed_before,
        parent_existed_before: prev.parent_existed_before,
        container_existed_before: prev.container_existed_before,
        leaf_container_existed_before: prev.leaf_container_existed_before,
        added_entries: prev.added_entries,
        backup_file: prev.backup_file.or(new_backup),
    }
}

struct JsonRollbackPlan {
    path: PathBuf,
    current_bytes: Vec<u8>,
    restored_bytes: Vec<u8>,
    remove_created_file: bool,
    remove_empty_parent: bool,
    changed: bool,
    diff_preview: String,
}

fn empty_rollback_plan(path: &Path) -> JsonRollbackPlan {
    JsonRollbackPlan {
        path: path.to_path_buf(),
        current_bytes: Vec::new(),
        restored_bytes: Vec::new(),
        remove_created_file: false,
        remove_empty_parent: false,
        changed: false,
        diff_preview: String::new(),
    }
}

fn prepare_mcp_json_rollback(
    path: &Path,
    label: &str,
    key_path: &[&str],
    stash: Option<&GrokAdapterStash>,
) -> Result<JsonRollbackPlan> {
    if !path.is_file() {
        return Ok(empty_rollback_plan(path));
    }

    let current_bytes = fs::read(path)?;
    let has_entry = json_has_key_path(&current_bytes, key_path);
    if !has_entry && stash.is_none() {
        return Ok(empty_rollback_plan(path));
    }

    let prune_parent = stash.is_none_or(|s| !s.container_existed_before);
    let (stripped_bytes, is_empty_doc) =
        build_unpatched_json_bytes(&current_bytes, key_path, prune_parent)?;

    let remove_created_file = stash.is_some_and(|s| !s.existed_before) && is_empty_doc;
    let remove_empty_parent = stash.is_some_and(|s| !s.parent_existed_before);

    let restored_bytes = if remove_created_file {
        Vec::new()
    } else if let Some(backup_bytes) = stash
        .filter(|s| s.existed_before)
        .and_then(|s| s.backup_file.as_deref())
        .and_then(|p| fs::read(p).ok())
        && verify_json_zero_interference(&backup_bytes, &current_bytes, key_path).is_ok()
    {
        backup_bytes
    } else {
        stripped_bytes
    };

    let changed = remove_created_file || restored_bytes != current_bytes;
    let diff_preview = if changed {
        format_json_path_preview(label, &current_bytes, &restored_bytes, key_path)
    } else {
        String::new()
    };

    Ok(JsonRollbackPlan {
        path: path.to_path_buf(),
        current_bytes,
        restored_bytes,
        remove_created_file,
        remove_empty_parent,
        changed,
        diff_preview,
    })
}

fn prepare_cli_config_allowlist_rollback(
    path: &Path,
    label: &str,
    array_path: &[&str],
    default_managed_entries: &[&str],
    stash: Option<&GrokCliConfigStash>,
) -> Result<JsonRollbackPlan> {
    if !path.is_file() {
        return Ok(empty_rollback_plan(path));
    }

    // If stash explicitly records that Flock neither created cli-config.json nor added entries,
    // preserve any pre-existing user entries untouched.
    if let Some(s) = stash
        && !s.created
        && s.added_entries.is_empty()
    {
        return Ok(empty_rollback_plan(path));
    }

    let managed_owned: Vec<&str> = match stash {
        Some(s) if !s.added_entries.is_empty() => {
            s.added_entries.iter().map(String::as_str).collect()
        }
        Some(_) => Vec::new(),
        None => default_managed_entries.to_vec(),
    };
    let managed_entries: &[&str] = &managed_owned;

    let current_bytes = fs::read(path)?;
    let has_managed = json_array_contains_any(&current_bytes, array_path, managed_entries);
    if !has_managed && stash.is_none() {
        return Ok(empty_rollback_plan(path));
    }

    let prune_array = stash.is_none_or(|s| !s.leaf_container_existed_before);
    let prune_parent = stash.is_none_or(|s| !s.container_existed_before);
    let (stripped_bytes, is_empty_doc) = build_unpatched_cli_config_allowlist_bytes(
        &current_bytes,
        array_path,
        managed_entries,
        prune_array,
        prune_parent,
    )?;

    let remove_created_file =
        stash.is_some_and(|s| s.created || !s.existed_before) && is_empty_doc;
    let remove_empty_parent = stash.is_some_and(|s| !s.parent_existed_before);

    let restored_bytes = if remove_created_file {
        Vec::new()
    } else if let Some(backup_bytes) = stash
        .filter(|s| s.existed_before)
        .and_then(|s| s.backup_file.as_deref())
        .and_then(|p| fs::read(p).ok())
        && verify_cli_config_allowlist_zero_interference(
            &backup_bytes,
            &current_bytes,
            array_path,
            managed_entries,
        )
        .is_ok()
    {
        backup_bytes
    } else {
        stripped_bytes
    };

    let changed = remove_created_file || restored_bytes != current_bytes;
    let diff_preview = if changed {
        format_allowlist_preview(label, &current_bytes, &restored_bytes, default_managed_entries)
    } else {
        String::new()
    };

    Ok(JsonRollbackPlan {
        path: path.to_path_buf(),
        current_bytes,
        restored_bytes,
        remove_created_file,
        remove_empty_parent,
        changed,
        diff_preview,
    })
}

fn commit_json_rollback(
    plan: &JsonRollbackPlan,
    backup_root: &Path,
    backup_name: &str,
    rollback_backup: &mut Option<String>,
) -> Result<()> {
    if !plan.changed {
        return Ok(());
    }
    let pre_rb = backup_root.join(backup_name);
    atomic_write_bytes(&pre_rb, &plan.current_bytes, Some(&plan.path), false)?;
    if rollback_backup.is_none() {
        *rollback_backup = Some(pre_rb.display().to_string());
    }

    if plan.remove_created_file {
        fs::remove_file(&plan.path)?;
        if plan.remove_empty_parent
            && let Some(parent) = plan.path.parent()
        {
            cleanup_empty_dir(parent);
        }
    } else {
        atomic_write_bytes(&plan.path, &plan.restored_bytes, Some(&plan.path), false)?;
    }
    Ok(())
}

fn join_non_empty_diffs(parts: &[String]) -> String {
    parts
        .iter()
        .filter(|s| !s.is_empty())
        .cloned()
        .collect::<Vec<_>>()
        .join("\n")
}

// ============================================================================
// CLI Config Allowlist Zero-Interference Engine (`serde_json` preserve_order)
// ============================================================================

fn parse_json_object(bytes: &[u8], label: &str) -> Result<JsonValue> {
    if bytes.iter().all(|b| b.is_ascii_whitespace()) {
        return Ok(JsonValue::Object(Map::new()));
    }
    let val: JsonValue = serde_json::from_slice(bytes)
        .map_err(|e| FlockError::InvalidRequest(format!("invalid JSON in {label}: {e}")))?;
    if !val.is_object() {
        return Err(FlockError::InvalidRequest(format!(
            "expected top-level JSON object in {label}"
        )));
    }
    Ok(val)
}

/// Returns `true` if `bytes` parses as JSON and the array at `array_path` contains every string in `required`.
pub fn json_array_contains_all(bytes: &[u8], array_path: &[&str], required: &[&str]) -> bool {
    if array_path.is_empty() {
        return false;
    }
    let Ok(val) = serde_json::from_slice::<JsonValue>(bytes) else {
        return false;
    };
    let Some(arr) = json_get_key_path(&val, array_path).and_then(JsonValue::as_array) else {
        return false;
    };
    required
        .iter()
        .all(|req| arr.iter().any(|item| item.as_str() == Some(*req)))
}

/// Returns `true` if `bytes` parses as JSON and the array at `array_path` contains any string in `entries`.
pub fn json_array_contains_any(bytes: &[u8], array_path: &[&str], entries: &[&str]) -> bool {
    if array_path.is_empty() {
        return false;
    }
    let Ok(val) = serde_json::from_slice::<JsonValue>(bytes) else {
        return false;
    };
    let Some(arr) = json_get_key_path(&val, array_path).and_then(JsonValue::as_array) else {
        return false;
    };
    entries
        .iter()
        .any(|entry| arr.iter().any(|item| item.as_str() == Some(*entry)))
}

fn strip_managed_array_entries_with_prune(
    val: &mut JsonValue,
    array_path: &[&str],
    managed_entries: &[&str],
    prune_empty_array: bool,
    prune_empty_parents: &[bool],
) -> bool {
    if array_path.is_empty() {
        return false;
    }
    let Some(obj) = val.as_object_mut() else {
        return false;
    };
    if array_path.len() == 1 {
        let key = array_path[0];
        let Some(JsonValue::Array(arr)) = obj.get_mut(key) else {
            return false;
        };
        let before = arr.len();
        arr.retain(|item| item.as_str().is_none_or(|s| !managed_entries.contains(&s)));
        let removed = arr.len() != before;
        if prune_empty_array && arr.is_empty() {
            obj.shift_remove(key);
            return true;
        }
        return removed;
    }

    let Some(child) = obj.get_mut(array_path[0]) else {
        return false;
    };
    let removed = strip_managed_array_entries_with_prune(
        child,
        &array_path[1..],
        managed_entries,
        prune_empty_array,
        &prune_empty_parents[1..],
    );
    if removed
        && prune_empty_parents.first().copied().unwrap_or(false)
        && child.as_object().is_some_and(|m| m.is_empty())
    {
        obj.shift_remove(array_path[0]);
    }
    removed
}

/// HARD CLI-CONFIG ALLOWLIST ZERO-INTERFERENCE GUARD:
/// Strips ONLY `managed_entries` strings (e.g. `"Mcp(flock:*)"`) from the JSON array at
/// `array_path` (`permissions.allow`) in both `original_bytes` and `proposed_bytes` (pruning
/// newly-created empty `allow`/`permissions` containers ONLY when absent in `original_bytes`),
/// and asserts strict JSON tree + key-order equality on every other key (`authInfo`, `model`,
/// `selectedModel`, `approvalMode`, `network`, `privacyCache`, `permissions.deny`, and existing
/// `permissions.allow` entries).
pub fn verify_cli_config_allowlist_zero_interference(
    original_bytes: &[u8],
    proposed_bytes: &[u8],
    array_path: &[&str],
    managed_entries: &[&str],
) -> Result<()> {
    if array_path.is_empty() {
        return Err(FlockError::InvalidRequest(
            "array_path must not be empty".to_string(),
        ));
    }

    let mut orig_val = parse_json_object(original_bytes, "original cli-config.json")?;
    let mut prop_val = parse_json_object(proposed_bytes, "proposed cli-config.json")?;

    let prune_array_in_prop = json_get_key_path(&orig_val, array_path).is_none();
    let mut prune_parents_in_prop = Vec::with_capacity(array_path.len());
    for depth in 1..array_path.len() {
        let existed = json_get_key_path(&orig_val, &array_path[..depth]).is_some();
        prune_parents_in_prop.push(!existed);
    }
    prune_parents_in_prop.push(false);

    let no_prune = vec![false; array_path.len()];
    strip_managed_array_entries_with_prune(
        &mut orig_val,
        array_path,
        managed_entries,
        false,
        &no_prune,
    );
    strip_managed_array_entries_with_prune(
        &mut prop_val,
        array_path,
        managed_entries,
        prune_array_in_prop,
        &prune_parents_in_prop,
    );

    if !json_strict_eq_preserving_order(&orig_val, &prop_val) {
        return Err(FlockError::InvalidRequest(format!(
            "zero-interference guard rejected cli-config.json write: non-flock keys/values (authInfo/model/approvalMode/permissions.deny), user allowlist entries, or key order differ outside `{}`",
            array_path.join(".")
        )));
    }

    Ok(())
}

/// Produces the proposed `cli-config.json` bytes with `managed_entries` appended to the array at
/// `array_path` (preserving `authInfo`, `model`, `selectedModel`, `approvalMode`, `network`,
/// `privacyCache`, `permissions.deny`, user entries, and key order), and validates through
/// [`verify_cli_config_allowlist_zero_interference`].
pub fn build_patched_cli_config_allowlist_bytes(
    original_bytes: &[u8],
    array_path: &[&str],
    managed_entries: &[&str],
) -> Result<Vec<u8>> {
    if array_path.is_empty() {
        return Err(FlockError::InvalidRequest(
            "array_path must not be empty".to_string(),
        ));
    }

    let mut val = parse_json_object(original_bytes, "existing cli-config.json")?;

    if let Some(existing_arr) = json_get_key_path(&val, array_path).and_then(JsonValue::as_array)
        && managed_entries
            .iter()
            .all(|entry| existing_arr.iter().any(|item| item.as_str() == Some(*entry)))
    {
        return Ok(original_bytes.to_vec());
    }

    let mut cur = &mut val;
    for &seg in &array_path[..array_path.len() - 1] {
        let obj = cur.as_object_mut().ok_or_else(|| {
            FlockError::InvalidRequest(format!("cli-config.json parent `{seg}` is not an object"))
        })?;
        if !obj.contains_key(seg) {
            obj.insert(seg.to_string(), JsonValue::Object(Map::new()));
        }
        cur = obj.get_mut(seg).ok_or_else(|| {
            FlockError::Internal(format!(
                "failed to navigate cli-config.json segment `{seg}`"
            ))
        })?;
        if !cur.is_object() {
            return Err(FlockError::InvalidRequest(format!(
                "cli-config.json key `{seg}` exists but is not an object; refusing to overwrite"
            )));
        }
    }

    let leaf = array_path[array_path.len() - 1];
    let leaf_parent = cur.as_object_mut().ok_or_else(|| {
        FlockError::InvalidRequest(format!(
            "cli-config.json parent for `{leaf}` is not an object"
        ))
    })?;
    if !leaf_parent.contains_key(leaf) {
        leaf_parent.insert(leaf.to_string(), JsonValue::Array(Vec::new()));
    }
    let arr = leaf_parent
        .get_mut(leaf)
        .and_then(JsonValue::as_array_mut)
        .ok_or_else(|| {
            FlockError::InvalidRequest(format!(
                "cli-config.json key `{leaf}` exists but is not an array; refusing to overwrite"
            ))
        })?;

    for &entry in managed_entries {
        if !arr.iter().any(|item| item.as_str() == Some(entry)) {
            arr.push(JsonValue::String(entry.to_string()));
        }
    }

    let mut proposed = serde_json::to_vec_pretty(&val)?;
    proposed.push(b'\n');

    verify_cli_config_allowlist_zero_interference(
        original_bytes,
        &proposed,
        array_path,
        managed_entries,
    )?;
    Ok(proposed)
}

/// Removes ONLY `managed_entries` from the JSON array at `array_path` in `current_bytes`,
/// preserving all user entries, keys, and order, returning `(restored_bytes, is_empty_object)`.
pub fn build_unpatched_cli_config_allowlist_bytes(
    current_bytes: &[u8],
    array_path: &[&str],
    managed_entries: &[&str],
    prune_empty_array: bool,
    prune_empty_parent: bool,
) -> Result<(Vec<u8>, bool)> {
    if array_path.is_empty() {
        return Err(FlockError::InvalidRequest(
            "array_path must not be empty".to_string(),
        ));
    }

    let mut val = parse_json_object(current_bytes, "current cli-config.json")?;
    let Some(existing_arr) = json_get_key_path(&val, array_path).and_then(JsonValue::as_array)
    else {
        let is_empty = val.as_object().is_some_and(|m| m.is_empty());
        return Ok((current_bytes.to_vec(), is_empty));
    };

    let has_managed = managed_entries
        .iter()
        .any(|entry| existing_arr.iter().any(|item| item.as_str() == Some(*entry)));
    if !has_managed {
        let is_empty = val.as_object().is_some_and(|m| m.is_empty());
        return Ok((current_bytes.to_vec(), is_empty));
    }

    let mut prune_parents = vec![prune_empty_parent; array_path.len()];
    if let Some(last) = prune_parents.last_mut() {
        *last = false;
    }
    strip_managed_array_entries_with_prune(
        &mut val,
        array_path,
        managed_entries,
        prune_empty_array,
        &prune_parents,
    );

    let is_empty = val.as_object().is_some_and(|m| m.is_empty());
    let mut restored = serde_json::to_vec_pretty(&val)?;
    restored.push(b'\n');

    verify_cli_config_allowlist_zero_interference(
        &restored,
        current_bytes,
        array_path,
        managed_entries,
    )?;
    Ok((restored, is_empty))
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
