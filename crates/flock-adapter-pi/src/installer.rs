//! [`PiInstallerAdapter`] implementing [`flock_installer::HarnessInstallerAdapter`].
//!
//! Features:
//! - Hard Zero-Interference Redline guard:
//!   Manages ONLY `mcpServers.flock` inside `<agent_dir>/mcp.json` (`~/.pi/agent/mcp.json`) via
//!   `build_patched_json_bytes`, `build_unpatched_json_bytes`, and
//!   `verify_json_zero_interference`, leaving all sibling `mcpServers.*`, `auth.json`,
//!   `settings.json`, `models-store.json`, `models.json`, `install/`, `~/.agents/skills/`,
//!   and project-local `.pi/mcp.json` 100% untouched.
//! - Writes canonical Pi MCP schema with CRITICAL `"exposure": "direct"` so `mcp__flock__*`
//!   tools are exposed directly instead of hidden behind codemode:
//!   `{"url": "http://127.0.0.1:47200/mcp?peer=pi", "headers": {"Authorization": "Bearer <token>"}, "exposure": "direct"}`.
//! - Strict anti-false-positive `detect()` (`installed = true` ONLY when `pi` binary or
//!   `<agent_dir>` exists), with drift detection for `url`, `token`, `exposure`, and disabled state.
//! - Lossless `apply` & `rollback` via `StashState.adapters["pi"]`.

use crate::layout::{
    PI_CLI_BINARY, PI_CLI_BINARY_ALIASES, PI_DISPLAY_NAME, PI_HARNESS_ID, PI_PEER_ID, PiLayout,
};
use flock_core::fs_util::atomic_write_bytes;
use flock_core::paths::{DEFAULT_FLOCK_ADDR, load_or_create_auth_token, read_auth_token};
use flock_core::{
    ApplyResult, DoctorCheck, FlockError, HarnessDetection, HarnessTarget, Result, now_unix_secs,
};
use flock_installer::guard::{
    build_patched_json_bytes, build_unpatched_json_bytes, format_json_path_preview,
    json_get_key_path, json_has_key_path, json_strict_eq_preserving_order,
    verify_json_zero_interference,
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

/// Canonical JSON key path managed inside `<agent_dir>/mcp.json`.
pub const PI_MCP_KEY_PATH: [&str; 2] = ["mcpServers", "flock"];

/// Structured adapter stash payload persisted under `StashState.adapters["pi"]`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PiAdapterStash {
    pub applied_at: i64,
    pub config_path: String,
    pub existed_before: bool,
    pub parent_existed_before: bool,
    #[serde(default)]
    pub mcp_servers_existed_before: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub backup_file: Option<String>,
}

/// Self-contained Pi coding agent CLI JSON MCP installer adapter.
#[derive(Debug, Default, Clone, Copy)]
pub struct PiInstallerAdapter;

impl PiInstallerAdapter {
    pub const fn new() -> Self {
        Self
    }

    pub const fn harness_descriptor() -> HarnessDescriptor {
        HarnessDescriptor {
            id: PI_HARNESS_ID,
            peer_id: PI_PEER_ID,
            name: PI_DISPLAY_NAME,
            target: HarnessTarget::Pi,
            cli_binary: Some(PI_CLI_BINARY),
            cli_binary_aliases: PI_CLI_BINARY_ALIASES,
            supports_gui: false,
            supports_cli: true,
            integration: HarnessIntegrationKind::ExternalAdapter,
        }
    }
}

/// Builds the Flock Hub Streamable HTTP MCP URL for Pi (`http://127.0.0.1:47200/mcp?peer=pi`).
///
/// Auth token is sent via the `Authorization: Bearer <token>` HTTP header inside `mcp.json`.
pub fn pi_mcp_url() -> String {
    format!("http://{DEFAULT_FLOCK_ADDR}/mcp?peer={PI_PEER_ID}")
}

/// Builds the canonical Pi MCP server object with `"exposure": "direct"`:
/// `{"url": "<mcp_url>", "headers": {"Authorization": "Bearer <token>"}, "exposure": "direct"}`.
pub fn build_pi_mcp_entry(mcp_url: &str, token: &str) -> JsonValue {
    let mut headers = Map::new();
    headers.insert(
        "Authorization".to_string(),
        JsonValue::String(format!("Bearer {token}")),
    );
    let mut map = Map::new();
    map.insert("url".to_string(), JsonValue::String(mcp_url.to_string()));
    map.insert("headers".to_string(), JsonValue::Object(headers));
    map.insert(
        "exposure".to_string(),
        JsonValue::String("direct".to_string()),
    );
    JsonValue::Object(map)
}

impl HarnessInstallerAdapter for PiInstallerAdapter {
    fn id(&self) -> &'static str {
        PI_HARNESS_ID
    }

    fn descriptor(&self) -> HarnessDescriptor {
        Self::harness_descriptor()
    }

    fn detect(&self, paths: &InstallerPaths) -> Result<HarnessDetection> {
        let layout = PiLayout::from_installer_paths(paths);
        let desc = Self::harness_descriptor();

        let include_system_dirs = paths.path_env.is_some();
        let path_os = paths.path_env.as_ref().map(OsString::from);
        let cli_path =
            layout.find_cli(path_os.as_ref(), &paths.extra_bin_dirs, include_system_dirs);
        let data_exists = layout.has_pi_data_dir();

        // Strict anti-false-positive: installed ONLY when `pi` binary or `~/.pi/agent` exists.
        let installed = data_exists || cli_path.is_some();

        let config_path = layout.mcp_json_path();
        let current_token = read_auth_token(&paths.flock_home);
        let inspect = inspect_pi_mcp_config(&config_path, current_token.as_deref());
        let applied = inspect.has_entry
            && inspect.url_valid
            && inspect.token_synced
            && inspect.exposure_valid
            && inspect.enabled_valid;

        let (proc_gui, proc_cli) = if paths.probe_processes {
            classify_pi_processes(&snapshot_processes())
        } else {
            (false, false)
        };
        let running_gui = desc.supports_gui && proc_gui;
        let running_cli = desc.supports_cli && (cli_path.is_some() || proc_cli);

        let mut details = format!(
            "pi_agent_dir={} (exists={}), mcp_json={} (applied={})",
            layout.agent_dir.display(),
            data_exists,
            config_path.display(),
            applied
        );
        if inspect.has_entry && !inspect.exposure_valid {
            details.push_str(", exposure_drift=true");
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
        if let Some(ref bin) = cli_path {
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
        let layout = PiLayout::from_installer_paths(paths);
        let config_path = layout.mcp_json_path();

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

        let entry = build_pi_mcp_entry(&pi_mcp_url(), &token);
        let plan = prepare_json_object_patch(&config_path, "mcp.json", &PI_MCP_KEY_PATH, entry)?;

        if !plan.changed {
            return Ok(ApplyResult {
                target: HarnessTarget::Pi,
                dry_run,
                changed: false,
                diff_preview: String::new(),
                backup_path: None,
                needs_restart: false,
                message: "Pi Flock MCP config is already up to date.".to_string(),
            });
        }

        if dry_run {
            return Ok(ApplyResult {
                target: HarnessTarget::Pi,
                dry_run: true,
                changed: true,
                diff_preview: plan.diff_preview,
                backup_path: None,
                needs_restart: false,
                message: format!(
                    "Dry-run: would register mcpServers.flock in {}",
                    config_path.display()
                ),
            });
        }

        verify_json_zero_interference(&plan.original_bytes, &plan.proposed_bytes, &PI_MCP_KEY_PATH)?;

        let mut stash = load_stash(paths)?;
        let prior_stash = read_adapter_stash(&stash);
        let backup_root = match shared_backup {
            Some(dir) => dir.to_path_buf(),
            None => allocate_backup_dir(paths)?,
        };

        let backup_file = if plan.existed_before {
            let b_path = backup_root.join("pi-mcp.json");
            atomic_write_bytes(&b_path, &plan.original_bytes, None, false)?;
            Some(b_path.display().to_string())
        } else {
            None
        };

        atomic_write_bytes(&config_path, &plan.proposed_bytes, None, false)?;

        let new_stash = match prior_stash {
            Some(prev) => PiAdapterStash {
                applied_at: now_unix_secs(),
                config_path: config_path.display().to_string(),
                existed_before: prev.existed_before,
                parent_existed_before: prev.parent_existed_before,
                mcp_servers_existed_before: prev.mcp_servers_existed_before,
                backup_file: prev.backup_file.or_else(|| backup_file.clone()),
            },
            None => PiAdapterStash {
                applied_at: now_unix_secs(),
                config_path: config_path.display().to_string(),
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
            target: HarnessTarget::Pi,
            dry_run: false,
            changed: true,
            diff_preview: plan.diff_preview,
            backup_path: backup_file,
            needs_restart: false,
            message: format!(
                "Registered mcpServers.flock (exposure=direct) in {} (sibling MCP servers & auth.json/settings.json/models*.json/install untouched).",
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
        let layout = PiLayout::from_installer_paths(paths);
        let config_path = layout.mcp_json_path();

        if layout.is_forbidden_path(&config_path) {
            return Err(FlockError::PermissionDenied(format!(
                "Refusing to modify forbidden path: {}",
                config_path.display()
            )));
        }

        let mut stash = load_stash(paths)?;
        let prior_stash = read_adapter_stash(&stash);

        let rb = prepare_pi_rollback(&config_path, prior_stash.as_ref())?;
        if !rb.changed && prior_stash.is_none() {
            return Ok(ApplyResult {
                target: HarnessTarget::Pi,
                dry_run,
                changed: false,
                diff_preview: String::new(),
                backup_path: None,
                needs_restart: false,
                message: "Pi Flock MCP config is not applied; nothing to roll back.".to_string(),
            });
        }

        if dry_run {
            return Ok(ApplyResult {
                target: HarnessTarget::Pi,
                dry_run: true,
                changed: rb.changed || prior_stash.is_some(),
                diff_preview: rb.diff_preview,
                backup_path: None,
                needs_restart: false,
                message: format!(
                    "Dry-run: would roll back mcpServers.flock from {}",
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
                let b_path = backup_root.join("pi-mcp.json.pre-rollback");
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
            target: HarnessTarget::Pi,
            dry_run: false,
            changed: rb.changed || prior_stash.is_some(),
            diff_preview: rb.diff_preview,
            backup_path,
            needs_restart: false,
            message: format!(
                "Rolled back mcpServers.flock cleanly from {}.",
                config_path.display()
            ),
        })
    }

    fn doctor(&self, paths: &InstallerPaths) -> Result<Vec<DoctorCheck>> {
        let layout = PiLayout::from_installer_paths(paths);
        let detection = self.detect(paths)?;
        let config_path = layout.mcp_json_path();
        let current_token = read_auth_token(&paths.flock_home);
        let inspect = inspect_pi_mcp_config(&config_path, current_token.as_deref());
        let stash = load_stash(paths)?;
        let adapter_stash = read_adapter_stash(&stash);

        let mut checks = Vec::new();

        checks.push(DoctorCheck {
            name: "pi_install".to_string(),
            ok: true,
            message: if detection.installed {
                format!(
                    "Pi detected (agent_dir={}, cli={})",
                    layout.agent_dir.display(),
                    detection.running_cli
                )
            } else {
                format!(
                    "Pi not detected on this host (agent_dir={})",
                    layout.agent_dir.display()
                )
            },
            target: Some(PI_HARNESS_ID.to_string()),
        });

        let mcp_ok = !detection.installed
            || (inspect.has_entry
                && inspect.url_valid
                && inspect.token_synced
                && inspect.exposure_valid
                && inspect.enabled_valid);
        let mcp_msg = if !detection.installed {
            "Pi not installed; skipping mcpServers.flock sync check".to_string()
        } else if mcp_ok {
            format!(
                "Pi mcpServers.flock synced in {} (exposure=direct, Authorization Bearer token synced)",
                config_path.display()
            )
        } else {
            format!(
                "Pi mcpServers.flock missing or drifted in {} (has_entry={}, url_valid={}, token_synced={}, exposure_valid={}, enabled_valid={}; run `flock apply --target pi`)",
                config_path.display(),
                inspect.has_entry,
                inspect.url_valid,
                inspect.token_synced,
                inspect.exposure_valid,
                inspect.enabled_valid
            )
        };
        checks.push(DoctorCheck {
            name: "pi_mcp_config".to_string(),
            ok: mcp_ok,
            message: mcp_msg,
            target: Some(PI_HARNESS_ID.to_string()),
        });

        let zi_ok = if config_path.is_file() {
            fs::read(&config_path)
                .ok()
                .and_then(|bytes| {
                    let (stripped, _) =
                        build_unpatched_json_bytes(&bytes, &PI_MCP_KEY_PATH, false).ok()?;
                    verify_json_zero_interference(&stripped, &bytes, &PI_MCP_KEY_PATH).ok()
                })
                .is_some()
        } else {
            true
        };
        checks.push(DoctorCheck {
            name: "pi_zero_interference".to_string(),
            ok: zi_ok,
            message: if zi_ok {
                "Pi mcp.json parses cleanly and preserves all non-Flock keys (auth.json/settings.json/models*.json/install forbidden & untouched)"
                    .to_string()
            } else {
                format!(
                    "Pi mcp.json at {} failed JSON Zero-Interference validation",
                    config_path.display()
                )
            },
            target: Some(PI_HARNESS_ID.to_string()),
        });

        checks.push(DoctorCheck {
            name: "pi_stash_consistency".to_string(),
            ok: true,
            message: match adapter_stash {
                Some(s) => format!(
                    "Pi stash recorded for {} (existed_before={})",
                    s.config_path, s.existed_before
                ),
                None => "No Pi adapter stash present".to_string(),
            },
            target: Some(PI_HARNESS_ID.to_string()),
        });

        Ok(checks)
    }
}

#[derive(Debug, Clone, Copy, Default)]
struct PiMcpInspect {
    has_entry: bool,
    url_valid: bool,
    token_synced: bool,
    exposure_valid: bool,
    enabled_valid: bool,
}

fn inspect_pi_mcp_config(path: &Path, expected_token: Option<&str>) -> PiMcpInspect {
    let Ok(bytes) = fs::read(path) else {
        return PiMcpInspect::default();
    };
    let Ok(val) = serde_json::from_slice::<JsonValue>(&bytes) else {
        return PiMcpInspect::default();
    };
    let Some(entry) = json_get_key_path(&val, &PI_MCP_KEY_PATH) else {
        return PiMcpInspect::default();
    };
    let Some(obj) = entry.as_object() else {
        return PiMcpInspect {
            has_entry: true,
            ..Default::default()
        };
    };

    // CRITICAL: require `"exposure": "direct"` because Pi defaults to `"codemode"`.
    let exposure_valid = obj
        .get("exposure")
        .and_then(JsonValue::as_str)
        .is_some_and(|e| e == "direct");
    let enabled_valid = obj.get("enabled").and_then(JsonValue::as_bool) != Some(false)
        && obj.get("disabled").and_then(JsonValue::as_bool) != Some(true);

    let Some(url) = obj.get("url").and_then(JsonValue::as_str) else {
        return PiMcpInspect {
            has_entry: true,
            url_valid: false,
            token_synced: false,
            exposure_valid,
            enabled_valid,
        };
    };

    let url_valid = url.contains("/mcp")
        && extract_query_param(url, "peer").is_some_and(|p| p == PI_PEER_ID);

    let token_synced = match expected_token {
        Some(expected) => {
            let header_matches = extract_bearer_header_token(obj).is_some_and(|tok| tok == expected);
            let query_matches =
                extract_query_param(url, "token").is_some_and(|tok| tok == expected);
            header_matches || query_matches
        }
        None => true,
    };

    PiMcpInspect {
        has_entry: true,
        url_valid,
        token_synced,
        exposure_valid,
        enabled_valid,
    }
}

fn extract_bearer_header_token(obj: &Map<String, JsonValue>) -> Option<&str> {
    let headers = obj.get("headers")?.as_object()?;
    let raw = headers
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case("authorization"))
        .and_then(|(_, v)| v.as_str())?
        .trim();
    let (scheme, rest) = raw.split_at_checked(7)?;
    if !scheme.eq_ignore_ascii_case("bearer ") {
        return None;
    }
    let token = rest.trim();
    (!token.is_empty()).then_some(token)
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
        format_json_path_preview(label, &original_bytes, &proposed_bytes, key_path)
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

fn prepare_pi_rollback(path: &Path, stash: Option<&PiAdapterStash>) -> Result<JsonRollbackPlan> {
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
        build_unpatched_json_bytes(&current_bytes, &PI_MCP_KEY_PATH, prune_parents)?;

    let changed = restored_bytes != current_bytes;
    let delete_file = is_empty_obj && stash.is_some_and(|s| !s.existed_before);
    let remove_parent_if_empty = delete_file && stash.is_some_and(|s| !s.parent_existed_before);
    let diff_preview = if delete_file {
        format_json_path_preview("mcp.json", &current_bytes, b"", &PI_MCP_KEY_PATH)
    } else if changed {
        format_json_path_preview("mcp.json", &current_bytes, &restored_bytes, &PI_MCP_KEY_PATH)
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

fn read_adapter_stash(stash: &StashState) -> Option<PiAdapterStash> {
    stash
        .adapters
        .get(PI_HARNESS_ID)
        .and_then(|v| serde_json::from_value(v.clone()).ok())
}

fn write_adapter_stash(stash: &mut StashState, val: Option<PiAdapterStash>) -> Result<()> {
    match val {
        Some(v) => {
            stash
                .adapters
                .insert(PI_HARNESS_ID.to_string(), serde_json::to_value(v)?);
        }
        None => {
            stash.adapters.remove(PI_HARNESS_ID);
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
        let Ok(out) = std::process::Command::new("tasklist")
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

/// Classifies running Pi processes `(running_gui, running_cli)`.
pub fn classify_pi_processes(processes: &[String]) -> (bool, bool) {
    let mut cli = false;

    for args in processes {
        let lower = args.to_ascii_lowercase();
        if lower.contains("crashpad_handler")
            || lower.contains("flock-desktop")
            || lower.contains("flock daemon")
            || lower.contains(".app/contents/")
        {
            continue;
        }
        if !args.contains('/') && !args.contains('\\') && lower.ends_with(".exe") {
            if lower == "pi.exe" {
                cli = true;
            }
            continue;
        }

        let mut parts = args.split_whitespace();
        let Some(tok0) = parts.next() else {
            continue;
        };
        let base = tok0
            .trim_matches(|c| c == '"' || c == '\'')
            .rsplit(['/', '\\'])
            .next()
            .unwrap_or(tok0)
            .to_ascii_lowercase();
        if matches!(base.as_str(), "pi" | "pi.exe") {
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
            let script_base = norm.rsplit('/').next().unwrap_or(&norm);
            if script_base == "pi"
                || norm.contains("@earendil-works/pi-coding-agent")
                || norm.ends_with("/.pi/agent/bin/pi")
                || norm.contains("/.pi/agent/install/")
            {
                cli = true;
            }
        }
    }

    (false, cli)
}

#[cfg(test)]
mod header_tests {
    use super::*;

    #[test]
    fn malformed_multibyte_scheme_is_ignored() {
        for raw in ["中文测", "🙂🙂"] {
            let entry = serde_json::json!({"headers": {"Authorization": raw}});
            assert_eq!(
                extract_bearer_header_token(entry.as_object().unwrap()),
                None
            );
        }
    }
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
        let path = PiLayout::from_installer_paths(&paths).mcp_json_path();
        fs::create_dir_all(&path).unwrap();
        let mut stash = load_stash(&paths).unwrap();
        stash.adapters.insert(
            PI_HARNESS_ID.to_string(),
            serde_json::json!({
                "applied_at": 0,
                "config_path": path,
                "existed_before": false,
                "parent_existed_before": true
            }),
        );
        save_stash(&paths, &stash).unwrap();
        let before = fs::read(paths.stash_path()).unwrap();
        let error = PiInstallerAdapter::new()
            .rollback(&paths, false, None)
            .unwrap_err();
        assert!(error.to_string().contains(&path.display().to_string()));
        assert_eq!(fs::read(paths.stash_path()).unwrap(), before);
    }

    #[test]
    fn build_entry_sets_exposure_direct_and_detects_exposure_drift() {
        let entry = build_pi_mcp_entry(&pi_mcp_url(), "tok-123");
        assert_eq!(
            entry,
            serde_json::json!({
                "url": "http://127.0.0.1:47200/mcp?peer=pi",
                "headers": {
                    "Authorization": "Bearer tok-123"
                },
                "exposure": "direct"
            })
        );

        let dir = tempfile::tempdir().unwrap();
        let home = dir.path();
        let paths = InstallerPaths::for_sandbox(
            home.into(),
            home.join("flock"),
            home.join("dsh"),
            home.join("gemini"),
            home.join("repo"),
        );
        fs::create_dir_all(&paths.flock_home).unwrap();
        fs::write(paths.flock_home.join("auth.token"), "tok-123\n").unwrap();
        let layout = PiLayout::from_installer_paths(&paths);
        fs::create_dir_all(&layout.agent_dir).unwrap();
        fs::write(
            layout.mcp_json_path(),
            serde_json::to_vec_pretty(&serde_json::json!({
                "mcpServers": {
                    "flock": {
                        "url": "http://127.0.0.1:47200/mcp?peer=pi",
                        "headers": { "Authorization": "Bearer tok-123" },
                        "exposure": "codemode"
                    }
                }
            }))
            .unwrap(),
        )
        .unwrap();

        let det = PiInstallerAdapter::new().detect(&paths).unwrap();
        assert!(det.installed);
        assert!(!det.applied);
        assert!(det.details.contains("exposure_drift=true"));

        let applied = PiInstallerAdapter::new().apply(&paths, false, None).unwrap();
        assert!(applied.changed);
        let det_after = PiInstallerAdapter::new().detect(&paths).unwrap();
        assert!(det_after.applied);
    }
}
