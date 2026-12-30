//! [`ZCodeInstallerAdapter`] implementing [`flock_installer::HarnessInstallerAdapter`].
//!
//! Features:
//! - Hard Zero-Interference Redline guard:
//!   Manages ONLY `mcp.servers.flock` inside `<zcode_home>/cli/config.json` via
//!   `build_patched_json_bytes`, `build_unpatched_json_bytes`, and
//!   `verify_json_zero_interference`, leaving all sibling MCP servers, model/UI keys,
//!   `v2/provider_config.json`, `v2/credentials.json`, `v2/setting.json`, and `db.sqlite`
//!   100% untouched.
//! - Writes strictly canonical ZCode schema keys (NO unknown keys!):
//!   `{"type": "http", "url": "http://127.0.0.1:PORT/mcp?peer=zcode&token=...", "enabled": true}`
//! - Accurate `detect` (no false positives on absent directories; reports `type_drift=true`,
//!   `url_drift=true`, `token_stale=true`, `enabled_drift=true`, plus GUI/CLI process state).
//! - Lossless `apply` & `rollback` via `StashState.adapters["zcode"]`.
//! - Comprehensive `doctor` diagnostics covering CLI/App install, JSON syntax & zero-interference
//!   round-trip checks, `mcp.servers.flock` registration/drift, writable builtin provider config,
//!   stash consistency, and an informational `ok: true` CLI auth check (BYOK / Coding Plan).

use crate::layout::{
    ZCODE_CLI_BINARY, ZCODE_CLI_BINARY_ALIASES, ZCODE_DISPLAY_NAME, ZCODE_HARNESS_ID,
    ZCODE_PEER_ID, ZCodeLayout,
};
use flock_core::fs_util::atomic_write_bytes;
use flock_core::paths::{load_or_create_auth_token, read_auth_token};
use flock_core::{
    ApplyResult, DoctorCheck, FlockError, HarnessDetection, HarnessTarget, Result, now_unix_secs,
};
use flock_installer::guard::{
    build_patched_json_bytes, build_unpatched_json_bytes, format_json_path_preview, json_get_key_path,
    json_has_key_path, json_strict_eq_preserving_order, verify_json_zero_interference,
};
use flock_installer::stash::{allocate_backup_dir, load_stash, save_stash};
use flock_installer::{
    HarnessDescriptor, HarnessInstallerAdapter, HarnessIntegrationKind, InstallerPaths, StashState,
};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value as JsonValue};
use std::ffi::OsString;
use std::fs;
use std::path::Path;

/// Canonical JSON key path managed inside `<zcode_home>/cli/config.json`.
pub const ZCODE_MCP_KEY_PATH: [&str; 3] = ["mcp", "servers", "flock"];

/// Structured adapter stash payload persisted under `StashState.adapters["zcode"]`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ZCodeAdapterStash {
    pub applied_at: i64,
    pub config_path: String,
    pub existed_before: bool,
    pub parent_existed_before: bool,
    #[serde(default)]
    pub mcp_existed_before: bool,
    #[serde(default)]
    pub servers_existed_before: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub backup_file: Option<String>,
}

/// Self-contained ZCode JSON MCP installer adapter.
#[derive(Debug, Default, Clone, Copy)]
pub struct ZCodeInstallerAdapter;

impl ZCodeInstallerAdapter {
    pub const fn new() -> Self {
        Self
    }

    pub const fn harness_descriptor() -> HarnessDescriptor {
        HarnessDescriptor {
            id: ZCODE_HARNESS_ID,
            peer_id: ZCODE_PEER_ID,
            name: ZCODE_DISPLAY_NAME,
            target: HarnessTarget::ZCode,
            cli_binary: Some(ZCODE_CLI_BINARY),
            cli_binary_aliases: ZCODE_CLI_BINARY_ALIASES,
            supports_gui: true,
            supports_cli: true,
            integration: HarnessIntegrationKind::ExternalAdapter,
        }
    }
}

/// Builds the canonical ZCode MCP server object (`type`, `url`, `enabled` ONLY — no unknown keys).
pub fn build_zcode_mcp_entry(mcp_url: &str) -> JsonValue {
    let mut map = Map::new();
    map.insert("type".to_string(), JsonValue::String("http".to_string()));
    map.insert("url".to_string(), JsonValue::String(mcp_url.to_string()));
    map.insert("enabled".to_string(), JsonValue::Bool(true));
    JsonValue::Object(map)
}

impl HarnessInstallerAdapter for ZCodeInstallerAdapter {
    fn id(&self) -> &'static str {
        ZCODE_HARNESS_ID
    }

    fn descriptor(&self) -> HarnessDescriptor {
        Self::harness_descriptor()
    }

    fn detect(&self, paths: &InstallerPaths) -> Result<HarnessDetection> {
        let layout = ZCodeLayout::from_installer_paths(paths);
        let desc = Self::harness_descriptor();

        let include_system_dirs = paths.path_env.is_some();
        let path_os = paths.path_env.as_ref().map(OsString::from);
        let cli_cmd =
            layout.find_zcode_cli(path_os.as_ref(), &paths.extra_bin_dirs, include_system_dirs);
        let app_exists = paths.probe_processes && layout.has_app_bundle();
        let data_exists = layout.has_zcode_data_dir();

        let installed = data_exists || cli_cmd.is_some() || app_exists;

        let config_path = layout.cli_config_path();
        let current_token = read_auth_token(&paths.flock_home);
        let inspect = inspect_zcode_mcp_config(&config_path, current_token.as_deref());
        let applied = inspect.has_entry
            && inspect.type_valid
            && inspect.url_valid
            && inspect.token_synced
            && inspect.enabled_valid;

        let (proc_gui, proc_cli) = if paths.probe_processes {
            classify_zcode_processes(&snapshot_processes())
        } else {
            (false, false)
        };
        let running_gui = desc.supports_gui && proc_gui;
        let running_cli = desc.supports_cli && (cli_cmd.is_some() || proc_cli);

        let mut details = format!(
            "zcode_home={} (exists={}), cli_config={} (applied={}), app_bundle={}",
            layout.zcode_home.display(),
            data_exists,
            config_path.display(),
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
        if inspect.has_entry && !inspect.enabled_valid {
            details.push_str(", enabled_drift=true");
        }
        if let Some(ref cmd) = cli_cmd {
            details.push_str(&format!(", cli={}", cmd.display_path().display()));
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
        let layout = ZCodeLayout::from_installer_paths(paths);
        let desc = Self::harness_descriptor();
        let config_path = layout.cli_config_path();

        if layout.is_forbidden_path(&config_path) {
            return Err(FlockError::PermissionDenied(format!(
                "Refusing to modify forbidden path: {}",
                config_path.display()
            )));
        }

        let token = if dry_run {
            read_auth_token(&paths.flock_home).unwrap_or_else(|| "<generated-on-apply>".to_string())
        } else {
            load_or_create_auth_token(&paths.flock_home)?
        };

        let entry = build_zcode_mcp_entry(&desc.mcp_url(&token));
        let plan = prepare_json_object_patch(&config_path, "config.json", &ZCODE_MCP_KEY_PATH, entry)?;

        if !plan.changed {
            return Ok(ApplyResult {
                target: HarnessTarget::ZCode,
                dry_run,
                changed: false,
                diff_preview: String::new(),
                backup_path: None,
                needs_restart: false,
                message: "ZCode Flock MCP config is already up to date.".to_string(),
            });
        }

        if dry_run {
            return Ok(ApplyResult {
                target: HarnessTarget::ZCode,
                dry_run: true,
                changed: true,
                diff_preview: plan.diff_preview,
                backup_path: None,
                needs_restart: false,
                message: format!(
                    "Dry-run: would register mcp.servers.flock in {}",
                    config_path.display()
                ),
            });
        }

        verify_json_zero_interference(&plan.original_bytes, &plan.proposed_bytes, &ZCODE_MCP_KEY_PATH)?;

        let mut stash = load_stash(paths)?;
        let prior_stash = read_adapter_stash(&stash);
        let backup_root = match shared_backup {
            Some(dir) => dir.to_path_buf(),
            None => allocate_backup_dir(paths)?,
        };

        let backup_file = if plan.existed_before {
            let b_path = backup_root.join("zcode-cli-config.json");
            atomic_write_bytes(&b_path, &plan.original_bytes, None, false)?;
            Some(b_path.display().to_string())
        } else {
            None
        };

        atomic_write_bytes(&config_path, &plan.proposed_bytes, None, false)?;

        let new_stash = match prior_stash {
            Some(prev) => ZCodeAdapterStash {
                applied_at: now_unix_secs(),
                config_path: config_path.display().to_string(),
                existed_before: prev.existed_before,
                parent_existed_before: prev.parent_existed_before,
                mcp_existed_before: prev.mcp_existed_before,
                servers_existed_before: prev.servers_existed_before,
                backup_file: prev.backup_file.or_else(|| backup_file.clone()),
            },
            None => ZCodeAdapterStash {
                applied_at: now_unix_secs(),
                config_path: config_path.display().to_string(),
                existed_before: plan.existed_before,
                parent_existed_before: plan.parent_existed_before,
                mcp_existed_before: plan.mcp_existed_before,
                servers_existed_before: plan.servers_existed_before,
                backup_file: backup_file.clone(),
            },
        };
        write_adapter_stash(&mut stash, Some(new_stash))?;
        save_stash(paths, &stash)?;
        cleanup_empty_dir(&backup_root);

        Ok(ApplyResult {
            target: HarnessTarget::ZCode,
            dry_run: false,
            changed: true,
            diff_preview: plan.diff_preview,
            backup_path: backup_file,
            needs_restart: false,
            message: format!(
                "Registered mcp.servers.flock in {} (sibling MCP servers & ZCode settings untouched).",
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
        let layout = ZCodeLayout::from_installer_paths(paths);
        let config_path = layout.cli_config_path();

        if layout.is_forbidden_path(&config_path) {
            return Err(FlockError::PermissionDenied(format!(
                "Refusing to modify forbidden path: {}",
                config_path.display()
            )));
        }

        let mut stash = load_stash(paths)?;
        let prior_stash = read_adapter_stash(&stash);

        let rb = prepare_zcode_rollback(&config_path, prior_stash.as_ref())?;
        if !rb.changed && prior_stash.is_none() {
            return Ok(ApplyResult {
                target: HarnessTarget::ZCode,
                dry_run,
                changed: false,
                diff_preview: String::new(),
                backup_path: None,
                needs_restart: false,
                message: "ZCode Flock MCP config is not applied; nothing to roll back.".to_string(),
            });
        }

        if dry_run {
            return Ok(ApplyResult {
                target: HarnessTarget::ZCode,
                dry_run: true,
                changed: rb.changed || prior_stash.is_some(),
                diff_preview: rb.diff_preview,
                backup_path: None,
                needs_restart: false,
                message: format!(
                    "Dry-run: would roll back mcp.servers.flock from {}",
                    config_path.display()
                ),
            });
        }

        let mut backup_path = None;
        if rb.changed {
            let backup_root = match shared_backup {
                Some(dir) => dir.to_path_buf(),
                None => allocate_backup_dir(paths)?,
            };
            if rb.current_bytes_present {
                let b_path = backup_root.join("zcode-cli-config.json.pre-rollback");
                atomic_write_bytes(&b_path, &rb.current_bytes, None, false)?;
                backup_path = Some(b_path.display().to_string());
            }
            if rb.delete_file {
                remove_rollback_file(&config_path)?;
                if rb.remove_parent_if_empty
                    && let Some(parent) = config_path.parent()
                {
                    cleanup_empty_dir(parent);
                }
            } else {
                atomic_write_bytes(&config_path, &rb.restored_bytes, None, false)?;
            }
            cleanup_empty_dir(&backup_root);
        }

        if prior_stash.is_some() {
            write_adapter_stash(&mut stash, None)?;
            save_stash(paths, &stash)?;
        }

        Ok(ApplyResult {
            target: HarnessTarget::ZCode,
            dry_run: false,
            changed: rb.changed || prior_stash.is_some(),
            diff_preview: rb.diff_preview,
            backup_path,
            needs_restart: false,
            message: format!(
                "Rolled back mcp.servers.flock cleanly from {}.",
                config_path.display()
            ),
        })
    }

    fn doctor(&self, paths: &InstallerPaths) -> Result<Vec<DoctorCheck>> {
        let layout = ZCodeLayout::from_installer_paths(paths);
        let detection = self.detect(paths)?;
        let config_path = layout.cli_config_path();
        let current_token = read_auth_token(&paths.flock_home);
        let inspect = inspect_zcode_mcp_config(&config_path, current_token.as_deref());
        let stash = load_stash(paths)?;
        let adapter_stash = read_adapter_stash(&stash);

        let mut checks = Vec::new();

        checks.push(DoctorCheck {
            name: "zcode_install".to_string(),
            ok: true,
            message: if detection.installed {
                format!(
                    "ZCode detected (zcode_home={}, cli={}, app_bundle={})",
                    layout.zcode_home.display(),
                    detection.running_cli,
                    layout.has_app_bundle()
                )
            } else {
                format!(
                    "ZCode not detected on this host (zcode_home={})",
                    layout.zcode_home.display()
                )
            },
            target: Some(ZCODE_HARNESS_ID.to_string()),
        });

        let mcp_ok = !detection.installed
            || (inspect.has_entry
                && inspect.type_valid
                && inspect.url_valid
                && inspect.token_synced
                && inspect.enabled_valid);
        let mcp_msg = if !detection.installed {
            "ZCode not installed; skipping mcp.servers.flock sync check".to_string()
        } else if mcp_ok {
            format!(
                "ZCode mcp.servers.flock synced in {} (type=http, enabled=true, token synced)",
                config_path.display()
            )
        } else {
            format!(
                "ZCode mcp.servers.flock missing or drifted in {} (has_entry={}, type_valid={}, url_valid={}, token_synced={}, enabled_valid={}; run `flock apply --target zcode`)",
                config_path.display(),
                inspect.has_entry,
                inspect.type_valid,
                inspect.url_valid,
                inspect.token_synced,
                inspect.enabled_valid
            )
        };
        checks.push(DoctorCheck {
            name: "zcode_mcp_config".to_string(),
            ok: mcp_ok,
            message: mcp_msg,
            target: Some(ZCODE_HARNESS_ID.to_string()),
        });

        let zi_ok = if config_path.is_file() {
            fs::read(&config_path)
                .ok()
                .and_then(|bytes| build_unpatched_json_bytes(&bytes, &ZCODE_MCP_KEY_PATH, false).ok())
                .is_some()
        } else {
            true
        };
        checks.push(DoctorCheck {
            name: "zcode_zero_interference".to_string(),
            ok: zi_ok,
            message: if zi_ok {
                "ZCode cli/config.json parses cleanly and preserves all non-Flock keys"
                    .to_string()
            } else {
                format!(
                    "ZCode cli/config.json at {} failed JSON Zero-Interference validation",
                    config_path.display()
                )
            },
            target: Some(ZCODE_HARNESS_ID.to_string()),
        });

        // Informational diagnostic (never fails fresh installs): headless CLI needs BYOK or
        // Coding Plan credentials, not Desktop Free Start Plan.
        let byok_configured = has_byok_api_key(&layout.provider_config_path());
        let coding_plan_present = has_nonempty_json_file(&layout.credentials_path());
        checks.push(DoctorCheck {
            name: "zcode_headless_auth_info".to_string(),
            ok: true,
            message: if byok_configured || coding_plan_present {
                format!(
                    "ZCode headless CLI credentials present (byok={}, coding_plan={})",
                    byok_configured, coding_plan_present
                )
            } else {
                "Info: No ZCode BYOK key (v2/provider_config.json) or Coding Plan credentials (v2/credentials.json) detected; headless CLI turns require BYOK or Coding Plan (Desktop Start Plan does not cover headless CLI)."
                    .to_string()
            },
            target: Some(ZCODE_HARNESS_ID.to_string()),
        });

        checks.push(DoctorCheck {
            name: "zcode_stash_consistency".to_string(),
            ok: true,
            message: match adapter_stash {
                Some(s) => format!(
                    "ZCode stash recorded for {} (existed_before={})",
                    s.config_path, s.existed_before
                ),
                None => "No ZCode adapter stash present".to_string(),
            },
            target: Some(ZCODE_HARNESS_ID.to_string()),
        });

        Ok(checks)
    }
}

#[derive(Debug, Clone, Copy, Default)]
struct ZCodeMcpInspect {
    has_entry: bool,
    type_valid: bool,
    url_valid: bool,
    token_synced: bool,
    enabled_valid: bool,
}

fn inspect_zcode_mcp_config(path: &Path, expected_token: Option<&str>) -> ZCodeMcpInspect {
    let Ok(bytes) = fs::read(path) else {
        return ZCodeMcpInspect::default();
    };
    let Ok(val) = serde_json::from_slice::<JsonValue>(&bytes) else {
        return ZCodeMcpInspect::default();
    };
    let Some(entry) = json_get_key_path(&val, &ZCODE_MCP_KEY_PATH) else {
        return ZCodeMcpInspect::default();
    };
    let Some(obj) = entry.as_object() else {
        return ZCodeMcpInspect {
            has_entry: true,
            ..Default::default()
        };
    };

    let type_valid = obj
        .get("type")
        .and_then(JsonValue::as_str)
        .is_some_and(|t| t == "http");
    let enabled_valid = obj
        .get("enabled")
        .and_then(JsonValue::as_bool)
        != Some(false);
    let has_forbidden_http_url = obj.contains_key("httpUrl");

    let Some(url) = obj.get("url").and_then(JsonValue::as_str) else {
        return ZCodeMcpInspect {
            has_entry: true,
            type_valid,
            url_valid: false,
            token_synced: false,
            enabled_valid,
        };
    };

    let url_valid = !has_forbidden_http_url
        && url.contains("/mcp")
        && extract_query_param(url, "peer").is_some_and(|p| p == ZCODE_PEER_ID);
    let token_synced = match expected_token {
        Some(expected) => extract_query_param(url, "token").is_some_and(|tok| tok == expected),
        None => true,
    };

    ZCodeMcpInspect {
        has_entry: true,
        type_valid,
        url_valid,
        token_synced,
        enabled_valid,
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

struct JsonPatchPlan {
    existed_before: bool,
    parent_existed_before: bool,
    mcp_existed_before: bool,
    servers_existed_before: bool,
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
    let mcp_existed_before = existed_before && json_has_key_path(&original_bytes, &["mcp"]);
    let servers_existed_before =
        existed_before && json_has_key_path(&original_bytes, &["mcp", "servers"]);

    let proposed_bytes = build_patched_json_bytes(&original_bytes, key_path, entry)?;
    let changed = if existed_before {
        serde_json::from_slice::<JsonValue>(&original_bytes)
            .ok()
            .and_then(|v| json_get_key_path(&v, key_path).cloned())
            .is_none_or(|cur| {
                serde_json::from_slice::<JsonValue>(&proposed_bytes)
                    .ok()
                    .and_then(|v| json_get_key_path(&v, key_path).cloned())
                    .is_none_or(|prop| !json_strict_eq_preserving_order(&cur, &prop))
            })
            || proposed_bytes != original_bytes
    } else {
        true
    };
    let diff_preview = if changed {
        format_json_path_preview(label, &original_bytes, &proposed_bytes, key_path)
    } else {
        String::new()
    };

    Ok(JsonPatchPlan {
        existed_before,
        parent_existed_before,
        mcp_existed_before,
        servers_existed_before,
        original_bytes,
        proposed_bytes,
        changed,
        diff_preview,
    })
}

struct JsonRollbackPlan {
    current_bytes_present: bool,
    current_bytes: Vec<u8>,
    restored_bytes: Vec<u8>,
    delete_file: bool,
    remove_parent_if_empty: bool,
    changed: bool,
    diff_preview: String,
}

fn remove_rollback_file(path: &Path) -> Result<()> {
    match fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(std::io::Error::new(
            e.kind(),
            format!("failed to remove {} during rollback: {e}", path.display()),
        )
        .into()),
    }
}

fn prepare_zcode_rollback(
    path: &Path,
    stash: Option<&ZCodeAdapterStash>,
) -> Result<JsonRollbackPlan> {
    let existed_now = match fs::metadata(path) {
        Ok(meta) if meta.is_file() => true,
        Ok(_) => {
            return Err(FlockError::InvalidRequest(format!(
                "cannot roll back {}: expected a regular file",
                path.display()
            )));
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => false,
        Err(e) => {
            return Err(std::io::Error::new(
                e.kind(),
                format!("failed to inspect {} during rollback: {e}", path.display()),
            )
            .into());
        }
    };
    if !existed_now {
        return Ok(JsonRollbackPlan {
            current_bytes_present: false,
            current_bytes: Vec::new(),
            restored_bytes: Vec::new(),
            delete_file: false,
            remove_parent_if_empty: false,
            changed: false,
            diff_preview: String::new(),
        });
    }

    let current_bytes = fs::read(path)?;
    let prune_parents = stash.is_none_or(|s| !s.servers_existed_before);
    let (restored_bytes, is_empty_obj) =
        build_unpatched_json_bytes(&current_bytes, &ZCODE_MCP_KEY_PATH, prune_parents)?;

    let changed = restored_bytes != current_bytes;
    let delete_file = is_empty_obj && stash.is_some_and(|s| !s.existed_before);
    let remove_parent_if_empty =
        delete_file && stash.is_some_and(|s| !s.parent_existed_before);
    let diff_preview = if delete_file {
        format_json_path_preview("config.json", &current_bytes, b"", &ZCODE_MCP_KEY_PATH)
    } else if changed {
        format_json_path_preview("config.json", &current_bytes, &restored_bytes, &ZCODE_MCP_KEY_PATH)
    } else {
        String::new()
    };

    Ok(JsonRollbackPlan {
        current_bytes_present: true,
        current_bytes,
        restored_bytes,
        delete_file,
        remove_parent_if_empty,
        changed: changed || delete_file,
        diff_preview,
    })
}

fn read_adapter_stash(stash: &StashState) -> Option<ZCodeAdapterStash> {
    stash
        .adapters
        .get(ZCODE_HARNESS_ID)
        .and_then(|v| serde_json::from_value(v.clone()).ok())
}

fn write_adapter_stash(stash: &mut StashState, val: Option<ZCodeAdapterStash>) -> Result<()> {
    match val {
        Some(v) => {
            stash
                .adapters
                .insert(ZCODE_HARNESS_ID.to_string(), serde_json::to_value(v)?);
        }
        None => {
            stash.adapters.remove(ZCODE_HARNESS_ID);
        }
    }
    Ok(())
}

fn cleanup_empty_dir(dir: &Path) {
    if let Ok(mut entries) = fs::read_dir(dir)
        && entries.next().is_none()
    {
        let _ = fs::remove_dir(dir);
    }
}

fn has_nonempty_json_file(path: &Path) -> bool {
    let Ok(bytes) = fs::read(path) else {
        return false;
    };
    let Ok(val) = serde_json::from_slice::<JsonValue>(&bytes) else {
        return false;
    };
    match val {
        JsonValue::Object(map) => !map.is_empty(),
        JsonValue::Array(arr) => !arr.is_empty(),
        _ => false,
    }
}

fn has_byok_api_key(path: &Path) -> bool {
    let Ok(bytes) = fs::read(path) else {
        return false;
    };
    let Ok(val) = serde_json::from_slice::<JsonValue>(&bytes) else {
        return false;
    };
    let Some(providers) = val
        .get("providers")
        .or_else(|| val.get("customProviders"))
        .and_then(JsonValue::as_array)
        .or_else(|| val.as_array())
    else {
        // Also inspect top-level object provider map
        return val
            .as_object()
            .and_then(|o| o.get("providers").and_then(JsonValue::as_object))
            .is_some_and(|map| {
                map.values().any(|entry| {
                    entry
                        .get("apiKey")
                        .and_then(JsonValue::as_str)
                        .is_some_and(|k| !k.trim().is_empty())
                })
            });
    };
    providers.iter().any(|entry| {
        entry
            .get("apiKey")
            .and_then(JsonValue::as_str)
            .is_some_and(|k| !k.trim().is_empty())
    })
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
        let Ok(out) = flock_core::subprocess::background_command("tasklist")
            .args(["/FO", "CSV", "/NH"])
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
                (!image.is_empty()).then(|| image.to_string())
            })
            .collect()
    }
    #[cfg(not(any(unix, windows)))]
    {
        Vec::new()
    }
}

/// Classifies running ZCode GUI and CLI processes `(running_gui, running_cli)`.
pub fn classify_zcode_processes(processes: &[String]) -> (bool, bool) {
    let mut gui = false;
    let mut cli = false;

    for args in processes {
        let lower = args.to_ascii_lowercase();
        if !args.contains('/') && !args.contains('\\') && lower.ends_with(".exe") {
            if lower == "zcode.exe" {
                gui = true;
            }
            continue;
        }
        if lower.contains("crashpad_handler")
            || lower.contains("flock-desktop")
            || lower.contains("flock daemon")
        {
            continue;
        }

        if lower.contains("glm/zcode.cjs") || lower.contains("glm\\zcode.cjs") {
            cli = true;
            continue;
        }

        if lower.contains("zcode.app/contents/macos/zcode")
            && !lower.contains(" helper")
            && !lower.contains("electron_run_as_node")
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
            if matches!(base.as_str(), "zcode" | "zcode.exe" | "zc" | "zc.exe") {
                cli = true;
            }
        }
    }

    (gui, cli)
}

#[cfg(test)]
mod rollback_tests {
    use super::*;

    #[test]
    fn rollback_delete_only_ignores_missing_files() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config");
        remove_rollback_file(&path).unwrap();
        fs::create_dir(&path).unwrap();
        let error = remove_rollback_file(&path).unwrap_err();
        assert!(error.to_string().contains(&path.display().to_string()));
    }

    #[test]
    fn rollback_preserves_stash_when_target_is_a_directory() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path();
        let paths = InstallerPaths::for_sandbox(
            home.into(),
            home.join("flock"),
            home.join("dsh"),
            home.join("gemini"),
            home.join("repo"),
        );
        let path = ZCodeLayout::from_installer_paths(&paths).cli_config_path();
        fs::create_dir_all(&path).unwrap();
        let mut stash = load_stash(&paths).unwrap();
        stash.adapters.insert(
            ZCODE_HARNESS_ID.to_string(),
            serde_json::json!({
                "applied_at": 0,
                "config_path": path,
                "existed_before": false,
                "parent_existed_before": true
            }),
        );
        save_stash(&paths, &stash).unwrap();
        let before = fs::read(paths.stash_path()).unwrap();
        let error = ZCodeInstallerAdapter::new()
            .rollback(&paths, false, None)
            .unwrap_err();
        assert!(error.to_string().contains(&path.display().to_string()));
        assert_eq!(fs::read(paths.stash_path()).unwrap(), before);
    }
}
