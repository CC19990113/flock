//! [`QoderInstallerAdapter`] implementing [`flock_installer::HarnessInstallerAdapter`].
//!
//! Features:
//! - Hard Zero-Interference Redline guard:
//!   Manages ONLY `mcpServers.flock` inside `<qoder_home>/settings.json` via
//!   `build_patched_json_bytes`, `build_unpatched_json_bytes`, and
//!   `verify_json_zero_interference`, leaving `model`, `general`, `permissions`, `hooks`,
//!   `enabledPlugins`, `agents`, sibling `mcpServers.*`, `credentials/auth.json`,
//!   `shared_client/cache/machine_token.json`, and `shared_client/cache/db/local.db` 100% untouched.
//! - Writes canonical Qoder Streamable HTTP MCP schema with `type: "http"`, `url`, `headers`
//!   (`Authorization: Bearer <token>`), and `alwaysAllow` (managed Flock MCP tool names).
//! - Strict anti-false-positive `detect` (`installed = true` ONLY when CLI, Desktop App, or
//!   `~/.qoder`/`~/.qoder-cn` actually exists) with drift flags (`url_drift`, `type_drift`,
//!   `token_stale`, `permissions_drift`).
//! - Lossless `apply` & `rollback` via `StashState.adapters["qoder"]`.
//! - Comprehensive `doctor` diagnostics covering CLI/App install, MCP config & drift,
//!   JSON Zero-Interference round-trip validation, and stash consistency.

use crate::layout::{
    QODER_CLI_BINARY, QODER_CLI_BINARY_ALIASES, QODER_DISPLAY_NAME, QODER_HARNESS_ID,
    QODER_PEER_ID, QoderLayout,
};
use flock_core::fs_util::atomic_write_bytes;
use flock_core::paths::{flock_base_url, load_or_create_auth_token, read_auth_token};
use flock_core::{
    ApplyResult, DoctorCheck, FlockError, HarnessDetection, HarnessTarget, Result, now_unix_secs,
};
use flock_installer::guard::{
    build_patched_json_bytes, build_unpatched_json_bytes, format_json_mcp_preview, json_get_key_path,
    json_has_key_path, json_strict_eq_preserving_order, verify_json_zero_interference,
};
use flock_installer::stash::{allocate_backup_dir, load_stash, save_stash};
use flock_installer::{
    HarnessDescriptor, HarnessInstallerAdapter, HarnessIntegrationKind, InstallerPaths, StashState,
};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value as JsonValue};
use std::fs;
use std::path::Path;

/// Canonical JSON key path managed inside `<qoder_home>/settings.json`.
pub const QODER_MCP_KEY_PATH: [&str; 2] = ["mcpServers", "flock"];

/// Canonical Flock MCP tool names pre-approved inside `mcpServers.flock.alwaysAllow`.
pub const QODER_FLOCK_MCP_TOOLS: &[&str] = &[
    "flock_roster",
    "flock_list_sessions",
    "flock_sessiongraph",
    "flock_memory",
    "flock_send",
    "flock_wait_inbox",
    "flock_room_history",
    "flock_report_status",
    "flock_mcp_list",
    "flock_mcp_schema",
    "flock_mcp_call",
    "flock_goal",
];

#[test]
fn installer_and_headless_cli_allow_memory() {
    assert!(QODER_FLOCK_MCP_TOOLS.contains(&"flock_memory"));
    let cli_tools = QODER_FLOCK_MCP_TOOLS
        .iter()
        .map(|tool| format!("mcp__flock__{tool}"))
        .collect::<Vec<_>>();
    assert_eq!(crate::QODER_FLOCK_MCP_ALLOWED_TOOLS, cli_tools.join(","));
}

/// Structured adapter stash payload persisted under `StashState.adapters["qoder"]`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct QoderAdapterStash {
    pub applied_at: i64,
    pub config_path: String,
    pub existed_before: bool,
    pub parent_existed_before: bool,
    #[serde(default)]
    pub mcp_servers_existed_before: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub backup_file: Option<String>,
}

/// Self-contained Qoder JSON MCP installer adapter.
#[derive(Debug, Default, Clone, Copy)]
pub struct QoderInstallerAdapter;

impl QoderInstallerAdapter {
    pub const fn new() -> Self {
        Self
    }

    pub const fn harness_descriptor() -> HarnessDescriptor {
        HarnessDescriptor {
            id: QODER_HARNESS_ID,
            peer_id: QODER_PEER_ID,
            name: QODER_DISPLAY_NAME,
            target: HarnessTarget::Qoder,
            cli_binary: Some(QODER_CLI_BINARY),
            cli_binary_aliases: QODER_CLI_BINARY_ALIASES,
            supports_gui: true,
            supports_cli: true,
            integration: HarnessIntegrationKind::ExternalAdapter,
        }
    }
}

/// Builds the Flock Hub Streamable HTTP MCP URL for Qoder with peer & token wired in.
pub fn qoder_mcp_url(_: &str) -> String {
     format!("{}/mcp?peer={QODER_PEER_ID}", flock_base_url())
 }

/// Builds the canonical Qoder `mcpServers.flock` JSON object:
/// `{"type": "http", "url": "<mcp_url>", "headers": {"Authorization": "Bearer <token>"}, "alwaysAllow": [...]}`.
pub fn build_qoder_mcp_entry(mcp_url: &str, token: &str) -> JsonValue {
    let mut headers = Map::new();
    headers.insert(
        "Authorization".to_string(),
        JsonValue::String(format!("Bearer {token}")),
    );

    let always_allow = QODER_FLOCK_MCP_TOOLS
        .iter()
        .map(|name| JsonValue::String((*name).to_string()))
        .collect();

    let mut map = Map::new();
    map.insert("type".to_string(), JsonValue::String("http".to_string()));
    map.insert("url".to_string(), JsonValue::String(mcp_url.to_string()));
    map.insert("headers".to_string(), JsonValue::Object(headers));
    map.insert("alwaysAllow".to_string(), JsonValue::Array(always_allow));
    JsonValue::Object(map)
}

impl HarnessInstallerAdapter for QoderInstallerAdapter {
    fn id(&self) -> &'static str {
        QODER_HARNESS_ID
    }

    fn descriptor(&self) -> HarnessDescriptor {
        Self::harness_descriptor()
    }

    fn detect(&self, paths: &InstallerPaths) -> Result<HarnessDetection> {
        let layout = QoderLayout::from_installer_paths(paths);
        let desc = Self::harness_descriptor();

        let include_system_dirs = paths.path_env.is_some();
        let cli_cmd = layout.find_qoder_cli(
            paths.path_env.as_deref(),
            &paths.extra_bin_dirs,
            include_system_dirs,
        );
        let cli_bin = cli_cmd.as_ref().map(|c| c.executable().to_path_buf());
        let app_exists = paths.probe_processes && layout.has_app_bundle();
        let data_exists = layout.has_qoder_data_dir();

        // Anti-false-positive: installed ONLY if CLI, Desktop App, or ~/.qoder / ~/.qoder-cn exists.
        let installed = data_exists || cli_cmd.is_some() || app_exists;

        let settings_path = layout.settings_path();
        let current_token = read_auth_token(&paths.flock_home);
        let inspect = inspect_qoder_mcp_config(&settings_path, current_token.as_deref());
        let applied = inspect.has_entry
            && !inspect.disabled
            && inspect.type_valid
            && inspect.url_valid
            && inspect.token_synced
            && inspect.permissions_valid;

        let (proc_gui, proc_cli) = if paths.probe_processes {
            classify_qoder_processes(&snapshot_processes())
        } else {
            (false, false)
        };
        let running_gui = desc.supports_gui && proc_gui;
        let running_cli = desc.supports_cli && (cli_cmd.is_some() || proc_cli);

        let mut details = format!(
            "qoder_home={} (exists={}), settings={} (applied={}), app_bundle={}",
            layout.qoder_home.display(),
            data_exists,
            settings_path.display(),
            applied,
            app_exists
        );
        if inspect.has_entry && inspect.disabled {
            details.push_str(", disabled=true");
        }
        if inspect.has_entry && !inspect.type_valid {
            details.push_str(", type_drift=true");
        }
        if inspect.has_entry && !inspect.url_valid {
            details.push_str(", url_drift=true");
        }
        if inspect.has_entry && !inspect.token_synced {
            details.push_str(", token_stale=true");
        }
        if inspect.has_entry && !inspect.permissions_valid {
            details.push_str(", permissions_drift=true");
        }
        if let Some(ref bin) = cli_bin {
            details.push_str(&format!(", cli={}", bin.display()));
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
        let layout = QoderLayout::from_installer_paths(paths);
        let desc = Self::harness_descriptor();
        let settings_path = layout.settings_path();

        if layout.is_forbidden_path(&settings_path) {
            return Err(FlockError::PermissionDenied(format!(
                "Refusing to modify forbidden path: {}",
                settings_path.display()
            )));
        }

        let token = if dry_run {
            read_auth_token(&paths.flock_home).unwrap_or_else(|| "<generated-on-apply>".to_string())
        } else {
            load_or_create_auth_token(&paths.flock_home)?
        };

        let entry = build_qoder_mcp_entry(&desc.mcp_url(&token), &token);
        let plan =
            prepare_json_object_patch(&settings_path, "settings.json", &QODER_MCP_KEY_PATH, entry)?;

        if !plan.changed {
            return Ok(ApplyResult {
                target: HarnessTarget::Qoder,
                dry_run,
                changed: false,
                diff_preview: String::new(),
                backup_path: None,
                needs_restart: false,
                message: "Qoder Flock MCP config is already up to date.".to_string(),
            });
        }

        if dry_run {
            return Ok(ApplyResult {
                target: HarnessTarget::Qoder,
                dry_run: true,
                changed: true,
                diff_preview: plan.diff_preview,
                backup_path: None,
                needs_restart: false,
                message: format!(
                    "Dry-run: would register mcpServers.flock in {}",
                    settings_path.display()
                ),
            });
        }

        verify_json_zero_interference(
            &plan.original_bytes,
            &plan.proposed_bytes,
            &QODER_MCP_KEY_PATH,
        )?;

        let mut stash = load_stash(paths)?;
        let prior_stash = read_adapter_stash(&stash);
        let backup_root = match shared_backup {
            Some(dir) => dir.to_path_buf(),
            None => allocate_backup_dir(paths)?,
        };

        let backup_file = if plan.existed_before {
            let b_path = backup_root.join("qoder-settings.json");
            atomic_write_bytes(&b_path, &plan.original_bytes, None, false)?;
            Some(b_path.display().to_string())
        } else {
            None
        };

        atomic_write_bytes(&settings_path, &plan.proposed_bytes, None, false)?;

        let new_stash = match prior_stash {
            Some(prev) => QoderAdapterStash {
                applied_at: now_unix_secs(),
                config_path: settings_path.display().to_string(),
                existed_before: prev.existed_before,
                parent_existed_before: prev.parent_existed_before,
                mcp_servers_existed_before: prev.mcp_servers_existed_before,
                backup_file: prev.backup_file.or_else(|| backup_file.clone()),
            },
            None => QoderAdapterStash {
                applied_at: now_unix_secs(),
                config_path: settings_path.display().to_string(),
                existed_before: plan.existed_before,
                parent_existed_before: plan.parent_existed_before,
                mcp_servers_existed_before: plan.mcp_servers_existed_before,
                backup_file: backup_file.clone(),
            },
        };
        write_adapter_stash(&mut stash, Some(new_stash))?;
        save_stash(paths, &stash)?;
        cleanup_empty_dir(&backup_root);

        Ok(ApplyResult {
            target: HarnessTarget::Qoder,
            dry_run: false,
            changed: true,
            diff_preview: plan.diff_preview,
            backup_path: backup_file,
            needs_restart: false,
            message: format!(
                "Registered mcpServers.flock in {} (sibling MCP servers & Qoder settings untouched).",
                settings_path.display()
            ),
        })
    }

    fn rollback(
        &self,
        paths: &InstallerPaths,
        dry_run: bool,
        shared_backup: Option<&Path>,
    ) -> Result<ApplyResult> {
        let layout = QoderLayout::from_installer_paths(paths);
        let mut stash = load_stash(paths)?;
        let prior_stash = read_adapter_stash(&stash);

        // Prefer the exact path recorded in stash if available (e.g. if ~/.qoder was later created
        // after applying to ~/.qoder-cn), otherwise fall back to layout.settings_path().
        let settings_path = prior_stash
            .as_ref()
            .map(|s| Path::new(&s.config_path).to_path_buf())
            .filter(|p| !matches!(p.try_exists(), Ok(false)) || !layout.settings_path().is_file())
            .unwrap_or_else(|| layout.settings_path());

        if layout.is_forbidden_path(&settings_path) {
            return Err(FlockError::PermissionDenied(format!(
                "Refusing to modify forbidden path: {}",
                settings_path.display()
            )));
        }

        let rb = prepare_qoder_rollback(&settings_path, prior_stash.as_ref())?;
        if !rb.changed && prior_stash.is_none() {
            return Ok(ApplyResult {
                target: HarnessTarget::Qoder,
                dry_run,
                changed: false,
                diff_preview: String::new(),
                backup_path: None,
                needs_restart: false,
                message: "Qoder Flock MCP config is not applied; nothing to roll back.".to_string(),
            });
        }

        if dry_run {
            return Ok(ApplyResult {
                target: HarnessTarget::Qoder,
                dry_run: true,
                changed: rb.changed || prior_stash.is_some(),
                diff_preview: rb.diff_preview,
                backup_path: None,
                needs_restart: false,
                message: format!(
                    "Dry-run: would roll back mcpServers.flock from {}",
                    settings_path.display()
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
                let b_path = backup_root.join("qoder-settings.json.pre-rollback");
                atomic_write_bytes(&b_path, &rb.current_bytes, None, false)?;
                backup_path = Some(b_path.display().to_string());
            }
            if rb.delete_file {
                remove_rollback_file(&settings_path)?;
                if rb.remove_parent_if_empty
                    && let Some(parent) = settings_path.parent()
                {
                    cleanup_empty_dir(parent);
                }
            } else {
                atomic_write_bytes(&settings_path, &rb.restored_bytes, None, false)?;
            }
            cleanup_empty_dir(&backup_root);
        }

        if prior_stash.is_some() {
            write_adapter_stash(&mut stash, None)?;
            save_stash(paths, &stash)?;
        }

        Ok(ApplyResult {
            target: HarnessTarget::Qoder,
            dry_run: false,
            changed: rb.changed || prior_stash.is_some(),
            diff_preview: rb.diff_preview,
            backup_path,
            needs_restart: false,
            message: format!(
                "Rolled back mcpServers.flock cleanly from {}.",
                settings_path.display()
            ),
        })
    }

    fn doctor(&self, paths: &InstallerPaths) -> Result<Vec<DoctorCheck>> {
        let layout = QoderLayout::from_installer_paths(paths);
        let detection = self.detect(paths)?;
        let settings_path = layout.settings_path();
        let current_token = read_auth_token(&paths.flock_home);
        let inspect = inspect_qoder_mcp_config(&settings_path, current_token.as_deref());
        let stash = load_stash(paths)?;
        let adapter_stash = read_adapter_stash(&stash);

        let mut checks = Vec::new();

        checks.push(DoctorCheck {
            name: "qoder_install".to_string(),
            ok: true,
            message: if detection.installed {
                format!(
                    "Qoder detected (qoder_home={}, cli={}, app_bundle={})",
                    layout.qoder_home.display(),
                    detection.running_cli,
                    layout.has_app_bundle()
                )
            } else {
                format!(
                    "Qoder not detected on this host (qoder_home={})",
                    layout.qoder_home.display()
                )
            },
            target: Some(QODER_HARNESS_ID.to_string()),
        });

        let mcp_ok = !detection.installed
            || (inspect.has_entry
                && !inspect.disabled
                && inspect.type_valid
                && inspect.url_valid
                && inspect.token_synced
                && inspect.permissions_valid);
        let mcp_msg = if !detection.installed {
            "Qoder not installed; skipping mcpServers.flock sync check".to_string()
        } else if mcp_ok {
            format!(
                "Qoder mcpServers.flock synced in {} (type=http, auth synced, {} alwaysAllow tools)",
                settings_path.display(),
                QODER_FLOCK_MCP_TOOLS.len()
            )
        } else {
            format!(
                "Qoder mcpServers.flock missing or drifted in {} (has_entry={}, disabled={}, type_valid={}, url_valid={}, token_synced={}, permissions_valid={}; run `flock apply --target qoder`)",
                settings_path.display(),
                inspect.has_entry,
                inspect.disabled,
                inspect.type_valid,
                inspect.url_valid,
                inspect.token_synced,
                inspect.permissions_valid
            )
        };
        checks.push(DoctorCheck {
            name: "qoder_mcp_config".to_string(),
            ok: mcp_ok,
            message: mcp_msg,
            target: Some(QODER_HARNESS_ID.to_string()),
        });

        let zi_ok = if settings_path.is_file() {
            fs::read(&settings_path)
                .ok()
                .and_then(|bytes| build_unpatched_json_bytes(&bytes, &QODER_MCP_KEY_PATH, false).ok())
                .is_some()
        } else {
            true
        };
        checks.push(DoctorCheck {
            name: "qoder_zero_interference".to_string(),
            ok: zi_ok,
            message: if zi_ok {
                "Qoder settings.json parses cleanly and preserves all non-Flock keys".to_string()
            } else {
                format!(
                    "Qoder settings.json at {} failed JSON Zero-Interference validation",
                    settings_path.display()
                )
            },
            target: Some(QODER_HARNESS_ID.to_string()),
        });

        checks.push(DoctorCheck {
            name: "qoder_stash_consistency".to_string(),
            ok: true,
            message: match adapter_stash {
                Some(s) => format!(
                    "Qoder stash recorded for {} (existed_before={})",
                    s.config_path, s.existed_before
                ),
                None => "No Qoder adapter stash present".to_string(),
            },
            target: Some(QODER_HARNESS_ID.to_string()),
        });

        Ok(checks)
    }
}

#[derive(Debug, Clone, Copy, Default)]
struct QoderMcpInspect {
    has_entry: bool,
    disabled: bool,
    type_valid: bool,
    url_valid: bool,
    token_synced: bool,
    permissions_valid: bool,
}

fn inspect_qoder_mcp_config(path: &Path, expected_token: Option<&str>) -> QoderMcpInspect {
    let Ok(bytes) = fs::read(path) else {
        return QoderMcpInspect::default();
    };
    let Ok(val) = serde_json::from_slice::<JsonValue>(&bytes) else {
        return QoderMcpInspect::default();
    };
    let Some(entry) = json_get_key_path(&val, &QODER_MCP_KEY_PATH) else {
        return QoderMcpInspect::default();
    };
    let Some(obj) = entry.as_object() else {
        return QoderMcpInspect {
            has_entry: true,
            ..Default::default()
        };
    };

    let disabled = obj.get("disabled").and_then(JsonValue::as_bool) == Some(true);
    let type_valid = obj
        .get("type")
        .and_then(JsonValue::as_str)
        .is_some_and(|t| t == "http");

    let permissions_valid = obj
        .get("alwaysAllow")
        .and_then(JsonValue::as_array)
        .is_some_and(|arr| {
            QODER_FLOCK_MCP_TOOLS
                .iter()
                .all(|req| arr.iter().any(|v| v.as_str() == Some(*req)))
        });

    let Some(url) = obj.get("url").and_then(JsonValue::as_str) else {
        return QoderMcpInspect {
            has_entry: true,
            disabled,
            type_valid,
            url_valid: false,
            token_synced: false,
            permissions_valid,
        };
    };

    let url_valid = url.contains("/mcp")
        && extract_query_param(url, "peer").is_some_and(|p| p == QODER_PEER_ID);

    let header_token = obj
        .get("headers")
        .and_then(JsonValue::as_object)
        .and_then(|headers| {
            headers
                .iter()
                .find(|(k, _)| k.eq_ignore_ascii_case("authorization"))
                .and_then(|(_, v)| v.as_str())
        })
        .and_then(|raw| raw.strip_prefix("Bearer ").or_else(|| raw.strip_prefix("bearer ")));

    let query_token = extract_query_param(url, "token");

    let token_synced = match expected_token {
        Some(expected) => {
            let header_ok = header_token.is_some_and(|tok| tok == expected);
            let query_ok = query_token.is_none_or(|tok| tok == expected);
            // Require Authorization Bearer header to match expected token, and if query token is
            // present it must also match expected token (prevents partial stale drift).
            header_ok && query_ok
        }
        None => true,
    };

    QoderMcpInspect {
        has_entry: true,
        disabled,
        type_valid,
        url_valid,
        token_synced,
        permissions_valid,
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
    mcp_servers_existed_before: bool,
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
    let mcp_servers_existed_before =
        existed_before && json_has_key_path(&original_bytes, &["mcpServers"]);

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
        format_json_mcp_preview(
            label,
            &original_bytes,
            &proposed_bytes,
            key_path,
            Some(("alwaysAllow", QODER_FLOCK_MCP_TOOLS)),
        )
    } else {
        String::new()
    };

    Ok(JsonPatchPlan {
        existed_before,
        parent_existed_before,
        mcp_servers_existed_before,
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

fn prepare_qoder_rollback(
    path: &Path,
    stash: Option<&QoderAdapterStash>,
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
    let prune_parents = stash.is_none_or(|s| !s.mcp_servers_existed_before);
    let (restored_bytes, is_empty_obj) =
        build_unpatched_json_bytes(&current_bytes, &QODER_MCP_KEY_PATH, prune_parents)?;

    let changed = restored_bytes != current_bytes;
    let delete_file = is_empty_obj && stash.is_some_and(|s| !s.existed_before);
    let remove_parent_if_empty = delete_file && stash.is_some_and(|s| !s.parent_existed_before);
    let diff_preview = if delete_file {
        format_json_mcp_preview(
            "settings.json",
            &current_bytes,
            b"",
            &QODER_MCP_KEY_PATH,
            Some(("alwaysAllow", QODER_FLOCK_MCP_TOOLS)),
        )
    } else if changed {
        format_json_mcp_preview(
            "settings.json",
            &current_bytes,
            &restored_bytes,
            &QODER_MCP_KEY_PATH,
            Some(("alwaysAllow", QODER_FLOCK_MCP_TOOLS)),
        )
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

fn read_adapter_stash(stash: &StashState) -> Option<QoderAdapterStash> {
    stash
        .adapters
        .get(QODER_HARNESS_ID)
        .and_then(|v| serde_json::from_value(v.clone()).ok())
}

fn write_adapter_stash(stash: &mut StashState, val: Option<QoderAdapterStash>) -> Result<()> {
    match val {
        Some(v) => {
            stash
                .adapters
                .insert(QODER_HARNESS_ID.to_string(), serde_json::to_value(v)?);
        }
        None => {
            stash.adapters.remove(QODER_HARNESS_ID);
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
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        let Ok(out) = std::process::Command::new("tasklist")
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
                (!image.is_empty()).then(|| image.to_string())
            })
            .collect()
    }
    #[cfg(not(any(unix, windows)))]
    {
        Vec::new()
    }
}

/// Classifies running Qoder GUI and CLI processes `(running_gui, running_cli)`.
pub fn classify_qoder_processes(processes: &[String]) -> (bool, bool) {
    let mut gui = false;
    let mut cli = false;

    for args in processes {
        let lower = args.to_ascii_lowercase();
        if !args.contains('/') && !args.contains('\\') && lower.ends_with(".exe") {
            if matches!(lower.as_str(), "qoder.exe" | "qodercn.exe") {
                gui = true;
            } else if matches!(lower.as_str(), "qodercli.exe" | "qoderclicn.exe") {
                cli = true;
            }
            continue;
        }
        if lower.contains("crashpad_handler")
            || lower.contains("flock-desktop")
            || lower.contains("flock daemon")
            || lower.contains("session-db-doctor")
        {
            continue;
        }

        if (lower.contains("qoder.app/contents/macos/qoder")
            || lower.contains("qodercn.app/contents/macos/qodercn"))
            && !lower.contains(" helper")
        {
            gui = true;
            continue;
        }

        if lower.contains(".app/contents/") {
            continue;
        }

        let mut parts = args.split_whitespace();
        let Some(tok0) = parts.next() else {
            continue;
        };
        let base = basename_lower(tok0);
        if matches!(
            base.as_str(),
            "qoder"
                | "qoder.exe"
                | "qodercli"
                | "qodercli.exe"
                | "qoderclicn"
                | "qoderclicn.exe"
        ) {
            cli = true;
            continue;
        }

        if matches!(base.as_str(), "node" | "node.exe" | "bun" | "deno")
            && let Some(script_tok) = parts.find(|t| !t.starts_with('-'))
        {
            let norm = script_tok
                .trim_matches(|c| c == '"' || c == '\'')
                .replace('\\', "/")
                .to_ascii_lowercase();
            let script_base = basename_lower(script_tok);
            if matches!(script_base.as_str(), "qoder" | "qodercli" | "qoderclicn")
                || norm.contains("/@qoder-ai/qodercli/")
                || norm.contains("/@qodercn-ai/qoderclicn/")
            {
                cli = true;
            }
        }
    }

    (gui, cli)
}

fn basename_lower(token: &str) -> String {
    let trimmed = token.trim_matches(|c| c == '"' || c == '\'');
    let name = trimmed.rsplit(['/', '\\']).next().unwrap_or(trimmed);
    name.to_ascii_lowercase()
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
        let path = QoderLayout::from_installer_paths(&paths).settings_path();
        fs::create_dir_all(&path).unwrap();
        let mut stash = load_stash(&paths).unwrap();
        stash.adapters.insert(
            QODER_HARNESS_ID.to_string(),
            serde_json::json!({
                "applied_at": 0,
                "config_path": path,
                "existed_before": false,
                "parent_existed_before": true
            }),
        );
        save_stash(&paths, &stash).unwrap();
        let before = fs::read(paths.stash_path()).unwrap();
        let error = QoderInstallerAdapter::new()
            .rollback(&paths, false, None)
            .unwrap_err();
        assert!(error.to_string().contains(&path.display().to_string()));
        assert_eq!(fs::read(paths.stash_path()).unwrap(), before);
    }
}
