//! [`ClaudeInstallerAdapter`] implementing [`flock_installer::HarnessInstallerAdapter`].
//!
//! Features:
//! - Hard Zero-Interference Redline guards across all 3 managed files:
//!   1. `~/.claude.json` (`mcpServers.flock`): Streamable HTTP MCP config for Claude Code CLI,
//!      mutated via `build_patched_json_bytes` + `verify_json_zero_interference`.
//!   2. `claude_desktop_config.json` (`mcpServers.flock`): Stdio MCP bridge config (`node` +
//!      `flock-mcp-bridge.mjs --peer claude`) for Claude Desktop (`Claude.app`), mutated via
//!      `build_patched_json_bytes` + `verify_json_zero_interference`.
//!   3. `~/.claude/settings.json` (`permissions.allow`): Appends ONLY the managed `mcp__flock__*`
//!      tool strings via `build_patched_json_allowlist_bytes` +
//!      `verify_json_allowlist_zero_interference`. NEVER touches `env` (e.g. DeepSeek/provider
//!      overrides), `theme`, `model`, `enabledPlugins`, or existing permissions.
//! - Accurate `detect` (no false positives on absent directories; reports `token_stale=true`,
//!   `url_drift=true`, `desktop_drift=true`, `permissions_drift=true`, and GUI/CLI process states).
//! - Lossless `apply` & `rollback` via `StashState.adapters["claude"]` across all 3 files.
//! - Comprehensive `doctor` diagnostics covering CLI/App install, all 3 JSON configs, bridge
//!   script readiness, zero-interference round-trips, and stash consistency.

use crate::layout::{
    CLAUDE_CLI_BINARY, CLAUDE_HARNESS_ID, CLAUDE_PEER_ID, ClaudeLayout, find_binary_in_dirs,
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

const CLAUDE_MCP_KEY_PATH: [&str; 2] = ["mcpServers", "flock"];
const CLAUDE_PERMISSIONS_ARRAY_PATH: [&str; 2] = ["permissions", "allow"];

const EMBEDDED_FLOCK_MCP_BRIDGE_MJS: &str =
    include_str!("../../../adapters/antigravity-flock/scripts/flock-mcp-bridge.mjs");

/// Canonical Flock MCP tool permission entries registered in Claude Code's
/// `~/.claude/settings.json` (`permissions.allow`).
pub const CLAUDE_FLOCK_MCP_PERMISSION_ENTRIES: &[&str] = &[
    "mcp__flock__flock_roster",
    "mcp__flock__flock_list_sessions",
    "mcp__flock__flock_sessiongraph",
    "mcp__flock__flock_memory",
    "mcp__flock__flock_send",
    "mcp__flock__flock_wait_inbox",
    "mcp__flock__flock_room_history",
    "mcp__flock__flock_report_status",
    "mcp__flock__flock_mcp_list",
    "mcp__flock__flock_mcp_schema",
    "mcp__flock__flock_mcp_call",
    "mcp__flock__flock_goal",
];

#[test]
fn installer_and_headless_cli_allow_memory() {
    assert!(CLAUDE_FLOCK_MCP_PERMISSION_ENTRIES.contains(&"mcp__flock__flock_memory"));
    assert_eq!(
        crate::CLAUDE_FLOCK_MCP_ALLOWED_TOOLS,
        CLAUDE_FLOCK_MCP_PERMISSION_ENTRIES.join(",")
    );
}

/// Per-file lossless backup & existence metadata stored inside [`ClaudeAdapterStash`].
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct FileStashRecord {
    pub path: String,
    pub existed_before: bool,
    pub parent_existed_before: bool,
    #[serde(default)]
    pub container_existed_before: bool,
    #[serde(default)]
    pub leaf_container_existed_before: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub added_permissions: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub backup_file: Option<String>,
}

/// Structured adapter stash payload persisted under `StashState.adapters["claude"]`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ClaudeAdapterStash {
    pub applied_at: i64,
    pub claude_json: FileStashRecord,
    pub desktop_config: FileStashRecord,
    pub settings_json: FileStashRecord,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bridge_script_path: Option<String>,
    #[serde(default)]
    pub bridge_created: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bridge_backup: Option<String>,
}

/// Self-contained Claude (Claude.app + Claude Code CLI) installer adapter.
#[derive(Debug, Default, Clone, Copy)]
pub struct ClaudeInstallerAdapter;

impl ClaudeInstallerAdapter {
    pub const fn new() -> Self {
        Self
    }

    pub const fn harness_descriptor() -> HarnessDescriptor {
        HarnessDescriptor {
            id: CLAUDE_HARNESS_ID,
            peer_id: CLAUDE_PEER_ID,
            name: "Claude",
            target: HarnessTarget::Claude,
            cli_binary: Some(CLAUDE_CLI_BINARY),
            cli_binary_aliases: &[CLAUDE_CLI_BINARY],
            supports_gui: true,
            supports_cli: true,
            integration: HarnessIntegrationKind::ExternalAdapter,
        }
    }
}

impl HarnessInstallerAdapter for ClaudeInstallerAdapter {
    fn id(&self) -> &'static str {
        CLAUDE_HARNESS_ID
    }

    fn descriptor(&self) -> HarnessDescriptor {
        Self::harness_descriptor()
    }

    fn detect(&self, paths: &InstallerPaths) -> Result<HarnessDetection> {
        let layout = ClaudeLayout::from_installer_paths(paths);
        let desc = Self::harness_descriptor();

        let include_system_dirs = paths.path_env.is_some();
        let bin_path = layout.find_claude_binary(
            paths.path_env.as_deref(),
            &paths.extra_bin_dirs,
            include_system_dirs,
        );
        let app_exists = paths.probe_processes && layout.find_app_bundle(None).is_some();
        let data_exists = layout.has_claude_data_dir();

        // Never falsely report installed when neither Claude data/configs, CLI binary, nor Claude.app exist.
        let installed = data_exists || bin_path.is_some() || app_exists;

        let current_token = read_auth_token(&paths.flock_home);
        let claude_json_path = layout.claude_json_path();
        let desktop_config_path = layout.desktop_config_path();
        let settings_path = layout.settings_path();

        let cli_inspect = inspect_claude_json_config(claude_json_path, current_token.as_deref());
        let desktop_inspect = inspect_claude_desktop_config(desktop_config_path, paths);
        let perms_ok = inspect_claude_settings_permissions(&settings_path);

        let cli_applied = cli_inspect.has_entry && cli_inspect.url_valid && cli_inspect.token_synced;
        let desktop_applied = desktop_inspect.has_entry && desktop_inspect.bridge_valid;
        let applied = cli_applied && desktop_applied && perms_ok;

        let (proc_gui, proc_cli) = if paths.probe_processes {
            classify_claude_processes(&snapshot_processes())
        } else {
            (false, false)
        };
        let running_gui = desc.supports_gui && proc_gui;
        let running_cli = desc.supports_cli && (bin_path.is_some() || proc_cli);

        let mut details = format!(
            "claude_home={} (exists={}), claude_json={} (applied={}), desktop_config={} (applied={}), settings={} (perms={}), app_bundle={}",
            layout.claude_home.display(),
            data_exists,
            claude_json_path.display(),
            cli_applied,
            desktop_config_path.display(),
            desktop_applied,
            settings_path.display(),
            perms_ok,
            app_exists
        );
        if cli_inspect.has_entry && !cli_inspect.token_synced {
            details.push_str(", token_stale=true");
        }
        if cli_inspect.has_entry && !cli_inspect.url_valid {
            details.push_str(", url_drift=true");
        }
        if desktop_inspect.has_entry && !desktop_inspect.bridge_valid {
            details.push_str(", desktop_drift=true");
        }
        if settings_path.is_file() && !perms_ok {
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
        let layout = ClaudeLayout::from_installer_paths(paths);
        let desc = Self::harness_descriptor();

        let claude_json_path = layout.claude_json_path().to_path_buf();
        let desktop_config_path = layout.desktop_config_path().to_path_buf();
        let settings_path = layout.settings_path();

        for target in [&claude_json_path, &desktop_config_path, &settings_path] {
            if layout.is_forbidden_path(target) {
                return Err(FlockError::PermissionDenied(format!(
                    "Refusing to modify forbidden path: {}",
                    target.display()
                )));
            }
        }

        let token = if dry_run {
            read_auth_token(&paths.flock_home).unwrap_or_else(|| "<generated-on-apply>".to_string())
        } else {
            load_or_create_auth_token(&paths.flock_home)?
        };

        // 1. Prepare ~/.claude.json (`mcpServers.flock` -> HTTP MCP)
        let cli_plan = prepare_json_object_patch(
            &claude_json_path,
            ".claude.json",
            &CLAUDE_MCP_KEY_PATH,
            build_claude_cli_mcp_entry(&desc.mcp_url(&token)),
        )?;

        // 2. Prepare bridge script & `claude_desktop_config.json` (`mcpServers.flock` -> stdio bridge)
        let bridge_path = bridge_script_path(paths);
        let desired_bridge_bytes = resolve_bridge_script_bytes(paths);
        check_bridge_path(&bridge_path)?;
        let bridge_existed = bridge_path.is_file();
        let bridge_needs_write = !bridge_existed
            || fs::read(&bridge_path).ok().as_deref() != Some(desired_bridge_bytes.as_slice());

        let node_cmd = resolve_node_command(paths);
        let desktop_entry = build_claude_desktop_mcp_entry(paths, &node_cmd, &bridge_path);
        let desktop_plan = prepare_json_object_patch(
            &desktop_config_path,
            "claude_desktop_config.json",
            &CLAUDE_MCP_KEY_PATH,
            desktop_entry,
        )?;

        // 3. Prepare ~/.claude/settings.json (`permissions.allow` -> managed mcp__flock__* entries)
        let settings_plan = prepare_json_allowlist_patch(
            &settings_path,
            "settings.json",
            &CLAUDE_PERMISSIONS_ARRAY_PATH,
            CLAUDE_FLOCK_MCP_PERMISSION_ENTRIES,
        )?;

        let any_changed = cli_plan.changed
            || desktop_plan.changed
            || settings_plan.changed
            || bridge_needs_write;

        if !any_changed {
            return Ok(ApplyResult {
                target: HarnessTarget::Claude,
                dry_run,
                changed: false,
                diff_preview: String::new(),
                backup_path: None,
                needs_restart: false,
                message: "Claude (Claude.app + Claude Code CLI) Flock integration is already up to date.".to_string(),
            });
        }

        let diff_preview = join_non_empty_diffs(&[
            cli_plan.diff_preview.clone(),
            desktop_plan.diff_preview.clone(),
            settings_plan.diff_preview.clone(),
        ]);

        if dry_run {
            return Ok(ApplyResult {
                target: HarnessTarget::Claude,
                dry_run: true,
                changed: true,
                diff_preview,
                backup_path: None,
                needs_restart: false,
                message: format!(
                    "Dry-run: would configure mcpServers.flock in {} and {}, and pre-authorize {} mcp__flock__* tools in {}",
                    claude_json_path.display(),
                    desktop_config_path.display(),
                    CLAUDE_FLOCK_MCP_PERMISSION_ENTRIES.len(),
                    settings_path.display()
                ),
            });
        }

        // Re-verify all Zero-Interference guards immediately before touching disk.
        if cli_plan.changed {
            verify_json_zero_interference(
                &cli_plan.original_bytes,
                &cli_plan.proposed_bytes,
                &CLAUDE_MCP_KEY_PATH,
            )?;
        }
        if desktop_plan.changed {
            verify_json_zero_interference(
                &desktop_plan.original_bytes,
                &desktop_plan.proposed_bytes,
                &CLAUDE_MCP_KEY_PATH,
            )?;
        }
        if settings_plan.changed {
            verify_json_allowlist_zero_interference(
                &settings_plan.original_bytes,
                &settings_plan.proposed_bytes,
                &CLAUDE_PERMISSIONS_ARRAY_PATH,
                CLAUDE_FLOCK_MCP_PERMISSION_ENTRIES,
            )?;
        }

        let mut stash = load_stash(paths)?;
        let prior_stash = read_adapter_stash(&stash);
        let backup_root = match shared_backup {
            Some(dir) => dir.to_path_buf(),
            None => allocate_backup_dir(paths)?,
        };

        let mut first_backup: Option<String> = None;
        let mut bridge_backup = prior_stash.as_ref().and_then(|s| s.bridge_backup.clone());
        let bridge_created = prior_stash
            .as_ref()
            .map_or(!bridge_existed, |s| s.bridge_created);
        if bridge_needs_write && bridge_existed && !bridge_created && bridge_backup.is_none() {
            bridge_backup = Some(backup_bridge(&bridge_path, &backup_root)?);
            first_backup = bridge_backup.clone();
        }
        let cli_backup =
            commit_json_plan(&cli_plan, &backup_root, "claude.json", &mut first_backup)?;
        let desktop_backup = commit_json_plan(
            &desktop_plan,
            &backup_root,
            "claude_desktop_config.json",
            &mut first_backup,
        )?;
        let settings_backup = commit_json_plan(
            &settings_plan,
            &backup_root,
            "claude-settings.json",
            &mut first_backup,
        )?;

        if bridge_needs_write {
            write_executable_script(&bridge_path, &desired_bridge_bytes)?;
        }

        let new_stash = match prior_stash {
            Some(prev) => ClaudeAdapterStash {
                applied_at: now_unix_secs(),
                claude_json: merge_stash_record(prev.claude_json, &cli_plan, cli_backup),
                desktop_config: merge_stash_record(
                    prev.desktop_config,
                    &desktop_plan,
                    desktop_backup,
                ),
                settings_json: merge_stash_record(
                    prev.settings_json,
                    &settings_plan,
                    settings_backup,
                ),
                bridge_script_path: Some(bridge_path.display().to_string()),
                bridge_created,
                bridge_backup,
            },
            None => ClaudeAdapterStash {
                applied_at: now_unix_secs(),
                claude_json: new_stash_record(&cli_plan, cli_backup),
                desktop_config: new_stash_record(&desktop_plan, desktop_backup),
                settings_json: new_stash_record(&settings_plan, settings_backup),
                bridge_script_path: Some(bridge_path.display().to_string()),
                bridge_created,
                bridge_backup,
            },
        };
        write_adapter_stash(&mut stash, Some(new_stash))?;
        save_stash(paths, &stash)?;
        cleanup_empty_dir(&backup_root);

        Ok(ApplyResult {
            target: HarnessTarget::Claude,
            dry_run: false,
            changed: true,
            diff_preview,
            backup_path: first_backup,
            needs_restart: false,
            message: format!(
                "Configured Claude MCP in {} & {} and pre-authorized {} mcp__flock__* tools in {} (env/model/theme/plugins untouched).",
                claude_json_path.display(),
                desktop_config_path.display(),
                CLAUDE_FLOCK_MCP_PERMISSION_ENTRIES.len(),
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
        let layout = ClaudeLayout::from_installer_paths(paths);
        let claude_json_path = layout.claude_json_path().to_path_buf();
        let desktop_config_path = layout.desktop_config_path().to_path_buf();
        let settings_path = layout.settings_path();

        for target in [&claude_json_path, &desktop_config_path, &settings_path] {
            if layout.is_forbidden_path(target) {
                return Err(FlockError::PermissionDenied(format!(
                    "Refusing to modify forbidden path: {}",
                    target.display()
                )));
            }
        }

        let mut stash = load_stash(paths)?;
        let prior_stash = read_adapter_stash(&stash);

        let cli_rb = prepare_json_object_rollback(
            &claude_json_path,
            ".claude.json",
            &CLAUDE_MCP_KEY_PATH,
            prior_stash.as_ref().map(|s| &s.claude_json),
        )?;
        let desktop_rb = prepare_json_object_rollback(
            &desktop_config_path,
            "claude_desktop_config.json",
            &CLAUDE_MCP_KEY_PATH,
            prior_stash.as_ref().map(|s| &s.desktop_config),
        )?;
        let settings_rb = prepare_json_allowlist_rollback(
            &settings_path,
            "settings.json",
            &CLAUDE_PERMISSIONS_ARRAY_PATH,
            CLAUDE_FLOCK_MCP_PERMISSION_ENTRIES,
            prior_stash.as_ref().map(|s| &s.settings_json),
        )?;

        let bridge_path = bridge_script_path(paths);
        let bridge_change = prior_stash
            .as_ref()
            .filter(|s| s.bridge_created || s.bridge_backup.is_some())
            .filter(|s| {
                s.bridge_script_path.as_deref().map(Path::new) == Some(bridge_path.as_path())
            });
        let bridge_to_restore = if let Some(record) = bridge_change {
            check_bridge_path(&bridge_path)?;
            if bridge_path.is_file()
                && fs::read(&bridge_path)? != resolve_bridge_script_bytes(paths)
            {
                return Err(FlockError::InvalidRequest(
                    "bridge script differs from installed version".into(),
                ));
            }
            record.bridge_backup.as_deref().map(PathBuf::from)
        } else {
            None
        };
        let bridge_to_remove =
            bridge_change.is_some_and(|s| s.bridge_created) && bridge_path.is_file();
        if let Some(backup) = &bridge_to_restore {
            fs::metadata(backup)?;
        }

        let any_changed = cli_rb.changed
            || desktop_rb.changed
            || settings_rb.changed
            || bridge_to_remove
            || bridge_to_restore.is_some();

        if !any_changed && prior_stash.is_none() {
            return Ok(ApplyResult {
                target: HarnessTarget::Claude,
                dry_run,
                changed: false,
                diff_preview: String::new(),
                backup_path: None,
                needs_restart: false,
                message: "Claude Flock integration is not applied; nothing to roll back.".to_string(),
            });
        }

        let diff_preview = join_non_empty_diffs(&[
            cli_rb.diff_preview.clone(),
            desktop_rb.diff_preview.clone(),
            settings_rb.diff_preview.clone(),
        ]);

        if dry_run {
            return Ok(ApplyResult {
                target: HarnessTarget::Claude,
                dry_run: true,
                changed: any_changed || prior_stash.is_some(),
                diff_preview,
                backup_path: None,
                needs_restart: false,
                message: format!(
                    "Dry-run: would roll back Flock entries from {}, {}, and {}",
                    claude_json_path.display(),
                    desktop_config_path.display(),
                    settings_path.display()
                ),
            });
        }

        let mut rollback_backup: Option<String> = None;
        if cli_rb.changed || desktop_rb.changed || settings_rb.changed {
            let backup_root = match shared_backup {
                Some(dir) => dir.to_path_buf(),
                None => allocate_backup_dir(paths)?,
            };
            commit_json_rollback(&cli_rb, &backup_root, "claude.json.pre-rollback", &mut rollback_backup)?;
            commit_json_rollback(
                &desktop_rb,
                &backup_root,
                "claude_desktop_config.json.pre-rollback",
                &mut rollback_backup,
            )?;
            commit_json_rollback(
                &settings_rb,
                &backup_root,
                "claude-settings.json.pre-rollback",
                &mut rollback_backup,
            )?;
            cleanup_empty_dir(&backup_root);
        }

        if let Some(backup) = bridge_to_restore {
            restore_bridge(&bridge_path, &backup)?;
        } else if bridge_to_remove {
            fs::remove_file(&bridge_path)?;
            if let Some(parent) = bridge_path.parent() {
                cleanup_empty_dir(parent);
            }
        }

        if prior_stash.is_some() {
            write_adapter_stash(&mut stash, None)?;
            save_stash(paths, &stash)?;
        }

        Ok(ApplyResult {
            target: HarnessTarget::Claude,
            dry_run: false,
            changed: any_changed || prior_stash.is_some(),
            diff_preview,
            backup_path: rollback_backup,
            needs_restart: false,
            message: format!(
                "Rolled back Flock integration from {}, {}, and {}.",
                claude_json_path.display(),
                desktop_config_path.display(),
                settings_path.display()
            ),
        })
    }

    fn doctor(&self, paths: &InstallerPaths) -> Result<Vec<DoctorCheck>> {
        let layout = ClaudeLayout::from_installer_paths(paths);
        let mut checks = Vec::new();

        let include_system_dirs = paths.path_env.is_some();
        let bin_path = layout.find_claude_binary(
            paths.path_env.as_deref(),
            &paths.extra_bin_dirs,
            include_system_dirs,
        );
        let app_bundle = layout.find_app_bundle(None);
        let data_exists = layout.has_claude_data_dir();
        let installed = data_exists || bin_path.is_some() || app_bundle.is_some();

        checks.push(DoctorCheck {
            name: "claude_install".to_string(),
            ok: installed,
            message: if installed {
                format!(
                    "Claude detected (claude_home={}, bin={}, app={})",
                    layout.claude_home.display(),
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
                    "Claude not detected (neither {}, `claude` binary, nor Claude.app found)",
                    layout.claude_home.display()
                )
            },
            target: Some(CLAUDE_HARNESS_ID.to_string()),
        });

        let current_token = read_auth_token(&paths.flock_home);
        let claude_json_path = layout.claude_json_path();
        let cli_check = check_claude_json_doctor(claude_json_path, current_token.as_deref(), installed);
        let cli_has_entry = cli_check.1;
        checks.push(cli_check.0);

        let desktop_config_path = layout.desktop_config_path();
        let desktop_check = check_claude_desktop_doctor(desktop_config_path, paths, installed);
        let desktop_has_entry = desktop_check.1;
        checks.push(desktop_check.0);

        let settings_path = layout.settings_path();
        let settings_check = check_claude_settings_doctor(&settings_path, installed);
        let settings_has_entries = settings_check.1;
        checks.push(settings_check.0);

        let stash = load_stash(paths)?;
        let stashed = read_adapter_stash(&stash).is_some();
        let stash_consistent =
            !stashed || (cli_has_entry && desktop_has_entry && settings_has_entries);
        checks.push(DoctorCheck {
            name: "claude_stash_consistency".to_string(),
            ok: stash_consistent,
            message: if stash_consistent {
                "Claude stash state matches .claude.json, claude_desktop_config.json, and settings.json"
                    .to_string()
            } else {
                "Stash records Claude as applied, but one or more Flock entries were removed from config files"
                    .to_string()
            },
            target: Some(CLAUDE_HARNESS_ID.to_string()),
        });

        Ok(checks)
    }
}

// ============================================================================
// Config Inspection & Doctor Helpers
// ============================================================================

#[derive(Debug, Default)]
struct ClaudeCliMcpInspect {
    has_entry: bool,
    url_valid: bool,
    token_synced: bool,
}

fn inspect_claude_json_config(path: &Path, expected_token: Option<&str>) -> ClaudeCliMcpInspect {
    let Ok(bytes) = fs::read(path) else {
        return ClaudeCliMcpInspect::default();
    };
    inspect_claude_json_bytes(&bytes, expected_token)
}

fn inspect_claude_json_bytes(bytes: &[u8], expected_token: Option<&str>) -> ClaudeCliMcpInspect {
    let Ok(val) = serde_json::from_slice::<JsonValue>(bytes) else {
        return ClaudeCliMcpInspect::default();
    };
    let Some(entry) = json_get_key_path(&val, &CLAUDE_MCP_KEY_PATH) else {
        return ClaudeCliMcpInspect::default();
    };
    let Some(obj) = entry.as_object() else {
        return ClaudeCliMcpInspect {
            has_entry: true,
            url_valid: false,
            token_synced: false,
        };
    };

    let type_ok = obj
        .get("type")
        .and_then(JsonValue::as_str)
        .is_none_or(|t| t == "http");
    let Some(url) = obj.get("url").and_then(JsonValue::as_str) else {
        return ClaudeCliMcpInspect {
            has_entry: true,
            url_valid: false,
            token_synced: false,
        };
    };

    let url_valid = type_ok
        && url.contains("/mcp")
        && extract_query_param(url, "peer").is_some_and(|p| p == CLAUDE_PEER_ID);
    let token_synced = match expected_token {
        Some(expected) => extract_query_param(url, "token").is_some_and(|tok| tok == expected),
        None => false,
    };

    ClaudeCliMcpInspect {
        has_entry: true,
        url_valid,
        token_synced,
    }
}

#[derive(Debug, Default)]
struct ClaudeDesktopMcpInspect {
    has_entry: bool,
    bridge_valid: bool,
    bridge_script_exists: bool,
}

fn inspect_claude_desktop_config(path: &Path, paths: &InstallerPaths) -> ClaudeDesktopMcpInspect {
    let Ok(bytes) = fs::read(path) else {
        return ClaudeDesktopMcpInspect::default();
    };
    inspect_claude_desktop_bytes(&bytes, paths)
}

fn inspect_claude_desktop_bytes(bytes: &[u8], paths: &InstallerPaths) -> ClaudeDesktopMcpInspect {
    let Ok(val) = serde_json::from_slice::<JsonValue>(bytes) else {
        return ClaudeDesktopMcpInspect::default();
    };
    let Some(entry) = json_get_key_path(&val, &CLAUDE_MCP_KEY_PATH) else {
        return ClaudeDesktopMcpInspect::default();
    };
    let Some(obj) = entry.as_object() else {
        return ClaudeDesktopMcpInspect {
            has_entry: true,
            ..Default::default()
        };
    };

    // Claude Desktop requires stdio (`command` + `args`), NOT bare HTTP `url`.
    let has_cmd = obj
        .get("command")
        .and_then(JsonValue::as_str)
        .is_some_and(|s| !s.trim().is_empty());
    let args: Vec<&str> = obj
        .get("args")
        .and_then(JsonValue::as_array)
        .map(|arr| arr.iter().filter_map(JsonValue::as_str).collect())
        .unwrap_or_default();

    let bridge_arg = args.first().copied().unwrap_or("");
    let points_to_bridge = bridge_arg.ends_with("flock-mcp-bridge.mjs");
    let has_peer_claude = args
        .windows(2)
        .any(|w| w[0] == "--peer" && w[1] == CLAUDE_PEER_ID);
    let bridge_script_exists = !bridge_arg.is_empty() && Path::new(bridge_arg).is_file();

    let expected_default_home = paths.home_dir.join(".config").join("flock");
    let env_ok = if paths.flock_home != expected_default_home {
        obj.get("env")
            .and_then(JsonValue::as_object)
            .and_then(|e| e.get("FLOCK_HOME"))
            .and_then(JsonValue::as_str)
            .is_some_and(|s| s == paths.flock_home.to_string_lossy())
    } else {
        true
    };

    ClaudeDesktopMcpInspect {
        has_entry: true,
        bridge_valid: has_cmd && points_to_bridge && has_peer_claude && bridge_script_exists && env_ok,
        bridge_script_exists,
    }
}

fn inspect_claude_settings_permissions(path: &Path) -> bool {
    let Ok(bytes) = fs::read(path) else {
        return false;
    };
    json_array_contains_all(
        &bytes,
        &CLAUDE_PERMISSIONS_ARRAY_PATH,
        CLAUDE_FLOCK_MCP_PERMISSION_ENTRIES,
    )
}

fn check_claude_json_doctor(
    path: &Path,
    expected_token: Option<&str>,
    installed: bool,
) -> (DoctorCheck, bool) {
    if !path.is_file() {
        return (
            DoctorCheck {
                name: "claude_json_config".to_string(),
                ok: !installed,
                message: format!(
                    "Claude Code config not found at {} (run `flock apply claude`)",
                    path.display()
                ),
                target: Some(CLAUDE_HARNESS_ID.to_string()),
            },
            false,
        );
    }

    let Ok(bytes) = fs::read(path) else {
        return (
            DoctorCheck {
                name: "claude_json_config".to_string(),
                ok: false,
                message: format!("Failed to read {}", path.display()),
                target: Some(CLAUDE_HARNESS_ID.to_string()),
            },
            false,
        );
    };

    let zi_ok = build_unpatched_json_bytes(&bytes, &CLAUDE_MCP_KEY_PATH, false).is_ok();
    let inspect = inspect_claude_json_bytes(&bytes, expected_token);
    let ok = zi_ok && inspect.has_entry && inspect.url_valid && inspect.token_synced;

    let msg = if ok {
        format!(
            "mcpServers.flock registered with valid peer=claude HTTP URL and synced auth token in {}",
            path.display()
        )
    } else if !zi_ok {
        format!(
            "Invalid JSON or zero-interference check failed in {}",
            path.display()
        )
    } else if !inspect.has_entry {
        format!(
            "Missing mcpServers.flock in {} (run `flock apply claude`)",
            path.display()
        )
    } else if !inspect.url_valid {
        format!(
            "mcpServers.flock has invalid type/url (expected HTTP peer=claude) in {}",
            path.display()
        )
    } else {
        format!(
            "mcpServers.flock token_stale=true vs auth.token in {} (re-run `flock apply claude`)",
            path.display()
        )
    };

    (
        DoctorCheck {
            name: "claude_json_config".to_string(),
            ok,
            message: msg,
            target: Some(CLAUDE_HARNESS_ID.to_string()),
        },
        inspect.has_entry,
    )
}

fn check_claude_desktop_doctor(
    path: &Path,
    paths: &InstallerPaths,
    installed: bool,
) -> (DoctorCheck, bool) {
    if !path.is_file() {
        return (
            DoctorCheck {
                name: "claude_desktop_config".to_string(),
                ok: !installed,
                message: format!(
                    "Claude Desktop config not found at {} (run `flock apply claude`)",
                    path.display()
                ),
                target: Some(CLAUDE_HARNESS_ID.to_string()),
            },
            false,
        );
    }

    let Ok(bytes) = fs::read(path) else {
        return (
            DoctorCheck {
                name: "claude_desktop_config".to_string(),
                ok: false,
                message: format!("Failed to read {}", path.display()),
                target: Some(CLAUDE_HARNESS_ID.to_string()),
            },
            false,
        );
    };

    let zi_ok = build_unpatched_json_bytes(&bytes, &CLAUDE_MCP_KEY_PATH, false).is_ok();
    let inspect = inspect_claude_desktop_bytes(&bytes, paths);
    let ok = zi_ok && inspect.has_entry && inspect.bridge_valid;

    let msg = if ok {
        format!(
            "mcpServers.flock registered via stdio bridge (--peer claude) in {}",
            path.display()
        )
    } else if !zi_ok {
        format!(
            "Invalid JSON or zero-interference check failed in {}",
            path.display()
        )
    } else if !inspect.has_entry {
        format!(
            "Missing mcpServers.flock in {} (run `flock apply claude`)",
            path.display()
        )
    } else if !inspect.bridge_script_exists {
        format!(
            "mcpServers.flock stdio bridge script missing on disk for {} (re-run `flock apply claude`)",
            path.display()
        )
    } else {
        format!(
            "mcpServers.flock desktop_drift=true (expected stdio bridge --peer claude) in {}",
            path.display()
        )
    };

    (
        DoctorCheck {
            name: "claude_desktop_config".to_string(),
            ok,
            message: msg,
            target: Some(CLAUDE_HARNESS_ID.to_string()),
        },
        inspect.has_entry,
    )
}

fn check_claude_settings_doctor(path: &Path, installed: bool) -> (DoctorCheck, bool) {
    if !path.is_file() {
        return (
            DoctorCheck {
                name: "claude_settings_permissions".to_string(),
                ok: !installed,
                message: format!(
                    "Claude settings.json not found at {} (run `flock apply claude`)",
                    path.display()
                ),
                target: Some(CLAUDE_HARNESS_ID.to_string()),
            },
            false,
        );
    }

    let Ok(bytes) = fs::read(path) else {
        return (
            DoctorCheck {
                name: "claude_settings_permissions".to_string(),
                ok: false,
                message: format!("Failed to read {}", path.display()),
                target: Some(CLAUDE_HARNESS_ID.to_string()),
            },
            false,
        );
    };

    let zi_ok = build_unpatched_json_allowlist_bytes(
        &bytes,
        &CLAUDE_PERMISSIONS_ARRAY_PATH,
        CLAUDE_FLOCK_MCP_PERMISSION_ENTRIES,
        false,
        false,
    )
    .is_ok();
    let has_all = json_array_contains_all(
        &bytes,
        &CLAUDE_PERMISSIONS_ARRAY_PATH,
        CLAUDE_FLOCK_MCP_PERMISSION_ENTRIES,
    );
    let has_any = json_array_contains_any(
        &bytes,
        &CLAUDE_PERMISSIONS_ARRAY_PATH,
        CLAUDE_FLOCK_MCP_PERMISSION_ENTRIES,
    );
    let ok = zi_ok && has_all;

    let msg = if ok {
        format!(
            "permissions_allowed=true (all {} mcp__flock__* tools pre-authorized, env untouched) in {}",
            CLAUDE_FLOCK_MCP_PERMISSION_ENTRIES.len(),
            path.display()
        )
    } else if !zi_ok {
        format!(
            "Invalid JSON or allowlist zero-interference check failed in {}",
            path.display()
        )
    } else {
        format!(
            "permissions_drift=true (missing one or more of {} mcp__flock__* entries) in {} (run `flock apply claude`)",
            CLAUDE_FLOCK_MCP_PERMISSION_ENTRIES.len(),
            path.display()
        )
    };

    (
        DoctorCheck {
            name: "claude_settings_permissions".to_string(),
            ok,
            message: msg,
            target: Some(CLAUDE_HARNESS_ID.to_string()),
        },
        has_any,
    )
}

// ============================================================================
// MCP Entry & Bridge Helpers
// ============================================================================

fn build_claude_cli_mcp_entry(mcp_url: &str) -> JsonValue {
    let mut map = Map::new();
    map.insert("type".to_string(), JsonValue::String("http".to_string()));
    map.insert("url".to_string(), JsonValue::String(mcp_url.to_string()));
    JsonValue::Object(map)
}

fn bridge_script_path(paths: &InstallerPaths) -> PathBuf {
    paths.flock_home.join("bin").join("flock-mcp-bridge.mjs")
}

fn resolve_bridge_script_bytes(paths: &InstallerPaths) -> Vec<u8> {
    if let Ok(src) = paths.antigravity_adapter_src() {
        let candidate = src.join("scripts").join("flock-mcp-bridge.mjs");
        if let Ok(bytes) = fs::read(&candidate)
            && !bytes.is_empty()
        {
            return bytes;
        }
    }
    EMBEDDED_FLOCK_MCP_BRIDGE_MJS.as_bytes().to_vec()
}

fn resolve_node_command(paths: &InstallerPaths) -> String {
    if paths.path_env.is_some() {
        let mut dirs = Vec::new();
        if let Some(ref p) = paths.path_env {
            dirs.extend(std::env::split_paths(p));
        }
        dirs.extend(paths.extra_bin_dirs.iter().cloned());
        if let Some(node_bin) = find_binary_in_dirs("node", &dirs, cfg!(windows)) {
            return node_bin.to_string_lossy().into_owned();
        }
    }
    "node".to_string()
}

fn build_claude_desktop_mcp_entry(
    paths: &InstallerPaths,
    node_cmd: &str,
    bridge_path: &Path,
) -> JsonValue {
    let mut map = Map::new();
    map.insert(
        "command".to_string(),
        JsonValue::String(node_cmd.to_string()),
    );
    map.insert(
        "args".to_string(),
        JsonValue::Array(vec![
            JsonValue::String(bridge_path.to_string_lossy().into_owned()),
            JsonValue::String("--peer".to_string()),
            JsonValue::String(CLAUDE_PEER_ID.to_string()),
        ]),
    );
    let default_flock_home = paths.home_dir.join(".config").join("flock");
    if paths.flock_home != default_flock_home {
        let mut env_map = Map::new();
        env_map.insert(
            "FLOCK_HOME".to_string(),
            JsonValue::String(paths.flock_home.to_string_lossy().into_owned()),
        );
        map.insert("env".to_string(), JsonValue::Object(env_map));
    }
    JsonValue::Object(map)
}

fn check_bridge_path(path: &Path) -> Result<()> {
    match fs::symlink_metadata(path) {
        Ok(meta) if !meta.is_file() => Err(FlockError::InvalidRequest(
            "refusing non-regular bridge path".into(),
        )),
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e.into()),
        _ => Ok(()),
    }
}

fn backup_bridge(path: &Path, root: &Path) -> Result<String> {
    let backup = root.join("flock-mcp-bridge.mjs.original");
    atomic_write_bytes(&backup, &fs::read(path)?, Some(path), false)?;
    Ok(backup.display().to_string())
}

fn restore_bridge(path: &Path, backup: &Path) -> Result<()> {
    check_bridge_path(path)?;
    atomic_write_bytes(path, &fs::read(backup)?, Some(backup), false)?;
    Ok(())
}

fn write_executable_script(path: &Path, bytes: &[u8]) -> Result<()> {
    atomic_write_bytes(path, bytes, None, false)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(0o755))?;
    }
    Ok(())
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
    added_permissions: Option<Vec<String>>,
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
        added_permissions: None,
        changed,
        diff_preview,
    })
}

fn missing_permissions(bytes: &[u8], path: &[&str], managed: &[&str]) -> Result<Vec<String>> {
    let original = parse_json_object(bytes, "settings")?;
    let entries = json_get_key_path(&original, path).and_then(JsonValue::as_array);
    Ok(managed
        .iter()
        .filter(|entry| !entries.is_some_and(|a| a.iter().any(|v| v.as_str() == Some(**entry))))
        .map(|entry| (*entry).to_owned())
        .collect())
}

fn prepare_json_allowlist_patch(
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

    let added_permissions = missing_permissions(&original_bytes, array_path, managed_entries)?;
    let proposed_bytes =
        build_patched_json_allowlist_bytes(&original_bytes, array_path, managed_entries)?;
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
        added_permissions: Some(added_permissions),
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

fn new_stash_record(plan: &JsonPatchPlan, backup_file: Option<String>) -> FileStashRecord {
    FileStashRecord {
        path: plan.path.display().to_string(),
        existed_before: plan.existed_before,
        parent_existed_before: plan.parent_existed_before,
        container_existed_before: plan.container_existed_before,
        leaf_container_existed_before: plan.leaf_container_existed_before,
        added_permissions: plan.added_permissions.clone(),
        backup_file,
    }
}

fn merge_stash_record(
    prev: FileStashRecord,
    plan: &JsonPatchPlan,
    new_backup: Option<String>,
) -> FileStashRecord {
    FileStashRecord {
        path: plan.path.display().to_string(),
        existed_before: prev.existed_before,
        parent_existed_before: prev.parent_existed_before,
        container_existed_before: prev.container_existed_before,
        leaf_container_existed_before: prev.leaf_container_existed_before,
        added_permissions: prev.added_permissions.map(|mut owned| {
            for entry in plan.added_permissions.iter().flatten() {
                if !owned.contains(entry) {
                    owned.push(entry.clone());
                }
            }
            owned
        }),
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

fn prepare_json_object_rollback(
    path: &Path,
    label: &str,
    key_path: &[&str],
    stash: Option<&FileStashRecord>,
) -> Result<JsonRollbackPlan> {
    if !path.is_file() {
        return Ok(JsonRollbackPlan {
            path: path.to_path_buf(),
            current_bytes: Vec::new(),
            restored_bytes: Vec::new(),
            remove_created_file: false,
            remove_empty_parent: false,
            changed: false,
            diff_preview: String::new(),
        });
    }

    let current_bytes = fs::read(path)?;
    let has_entry = json_has_key_path(&current_bytes, key_path);
    if !has_entry && stash.is_none() {
        return Ok(JsonRollbackPlan {
            path: path.to_path_buf(),
            current_bytes,
            restored_bytes: Vec::new(),
            remove_created_file: false,
            remove_empty_parent: false,
            changed: false,
            diff_preview: String::new(),
        });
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

fn prepare_json_allowlist_rollback(
    path: &Path,
    label: &str,
    array_path: &[&str],
    managed_entries: &[&str],
    stash: Option<&FileStashRecord>,
) -> Result<JsonRollbackPlan> {
    if !path.is_file() {
        return Ok(JsonRollbackPlan {
            path: path.to_path_buf(),
            current_bytes: Vec::new(),
            restored_bytes: Vec::new(),
            remove_created_file: false,
            remove_empty_parent: false,
            changed: false,
            diff_preview: String::new(),
        });
    }

    let current_bytes = fs::read(path)?;
    // Legacy records can establish ownership from the pre-install backup.
    let owned = match stash {
        Some(FileStashRecord {
            added_permissions: Some(added),
            ..
        }) => added.clone(),
        Some(record) if !record.existed_before => {
            missing_permissions(&[], array_path, managed_entries)?
        }
        Some(record) => record
            .backup_file
            .as_ref()
            .and_then(|p| fs::read(p).ok())
            .and_then(|bytes| missing_permissions(&bytes, array_path, managed_entries).ok())
            .unwrap_or_default(),
        None => Vec::new(),
    };
    let entries: Vec<_> = managed_entries
        .iter()
        .copied()
        .filter(|entry| owned.iter().any(|s| s == entry))
        .collect();
    let managed_entries = entries.as_slice();
    let has_managed = json_array_contains_any(&current_bytes, array_path, managed_entries);
    if !has_managed && stash.is_none() {
        return Ok(JsonRollbackPlan {
            path: path.to_path_buf(),
            current_bytes,
            restored_bytes: Vec::new(),
            remove_created_file: false,
            remove_empty_parent: false,
            changed: false,
            diff_preview: String::new(),
        });
    }

    let prune_array = stash.is_none_or(|s| !s.leaf_container_existed_before);
    let prune_parent = stash.is_none_or(|s| !s.container_existed_before);
    let (stripped_bytes, is_empty_doc) = build_unpatched_json_allowlist_bytes(
        &current_bytes,
        array_path,
        managed_entries,
        prune_array,
        prune_parent,
    )?;

    let remove_created_file = stash.is_some_and(|s| !s.existed_before) && is_empty_doc;
    let remove_empty_parent = stash.is_some_and(|s| !s.parent_existed_before);

    let restored_bytes = if remove_created_file {
        Vec::new()
    } else if let Some(backup_bytes) = stash
        .filter(|s| s.existed_before)
        .and_then(|s| s.backup_file.as_deref())
        .and_then(|p| fs::read(p).ok())
        && verify_json_allowlist_zero_interference(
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
        format_allowlist_preview(label, &current_bytes, &restored_bytes, managed_entries)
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

fn cleanup_empty_dir(dir: &Path) {
    if fs::read_dir(dir)
        .ok()
        .is_some_and(|mut it| it.next().is_none())
    {
        let _ = fs::remove_dir(dir);
    }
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
// JSON Allowlist Zero-Interference Engine (`serde_json` with `preserve_order`)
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

/// HARD JSON ALLOWLIST ZERO-INTERFERENCE GUARD:
/// Strips ONLY `managed_entries` strings from the JSON array at `array_path` in both
/// `original_bytes` and `proposed_bytes` (pruning newly-created empty `allow`/`permissions`
/// containers ONLY when absent in `original_bytes`), and asserts strict JSON tree + key-order
/// equality on every other key, value, and user array entry.
pub fn verify_json_allowlist_zero_interference(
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

    let mut orig_val = parse_json_object(original_bytes, "original JSON settings")?;
    let mut prop_val = parse_json_object(proposed_bytes, "proposed JSON settings")?;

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
            "zero-interference guard rejected JSON settings write: non-flock keys/values, user allowlist entries, or key order differ outside `{}`",
            array_path.join(".")
        )));
    }

    Ok(())
}

/// Produces the proposed JSON settings bytes with `managed_entries` appended to the array at
/// `array_path` (preserving `env`, `theme`, `model`, `enabledPlugins`, user entries, and key order),
/// and validates through [`verify_json_allowlist_zero_interference`].
pub fn build_patched_json_allowlist_bytes(
    original_bytes: &[u8],
    array_path: &[&str],
    managed_entries: &[&str],
) -> Result<Vec<u8>> {
    if array_path.is_empty() {
        return Err(FlockError::InvalidRequest(
            "array_path must not be empty".to_string(),
        ));
    }

    let mut val = parse_json_object(original_bytes, "existing JSON settings")?;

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
            FlockError::InvalidRequest(format!("JSON settings parent `{seg}` is not an object"))
        })?;
        if !obj.contains_key(seg) {
            obj.insert(seg.to_string(), JsonValue::Object(Map::new()));
        }
        cur = obj.get_mut(seg).ok_or_else(|| {
            FlockError::Internal(format!("failed to navigate JSON settings segment `{seg}`"))
        })?;
        if !cur.is_object() {
            return Err(FlockError::InvalidRequest(format!(
                "JSON settings key `{seg}` exists but is not an object; refusing to overwrite"
            )));
        }
    }

    let leaf = array_path[array_path.len() - 1];
    let leaf_parent = cur.as_object_mut().ok_or_else(|| {
        FlockError::InvalidRequest(format!("JSON settings parent for `{leaf}` is not an object"))
    })?;
    if !leaf_parent.contains_key(leaf) {
        leaf_parent.insert(leaf.to_string(), JsonValue::Array(Vec::new()));
    }
    let arr = leaf_parent
        .get_mut(leaf)
        .and_then(JsonValue::as_array_mut)
        .ok_or_else(|| {
            FlockError::InvalidRequest(format!(
                "JSON settings key `{leaf}` exists but is not an array; refusing to overwrite"
            ))
        })?;

    for &entry in managed_entries {
        if !arr.iter().any(|item| item.as_str() == Some(entry)) {
            arr.push(JsonValue::String(entry.to_string()));
        }
    }

    let mut proposed = serde_json::to_vec_pretty(&val)?;
    proposed.push(b'\n');

    verify_json_allowlist_zero_interference(original_bytes, &proposed, array_path, managed_entries)?;
    Ok(proposed)
}

/// Removes ONLY `managed_entries` from the JSON array at `array_path` in `current_bytes`,
/// preserving all user entries, keys, and order, returning `(restored_bytes, is_empty_object)`.
pub fn build_unpatched_json_allowlist_bytes(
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

    let mut val = parse_json_object(current_bytes, "current JSON settings")?;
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

    verify_json_allowlist_zero_interference(&restored, current_bytes, array_path, managed_entries)?;
    Ok((restored, is_empty))
}

// ============================================================================
// Stash & Process Classification Helpers
// ============================================================================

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

fn read_adapter_stash(stash: &StashState) -> Option<ClaudeAdapterStash> {
    stash
        .adapters
        .get(CLAUDE_HARNESS_ID)
        .and_then(|v| serde_json::from_value::<ClaudeAdapterStash>(v.clone()).ok())
}

fn write_adapter_stash(stash: &mut StashState, entry: Option<ClaudeAdapterStash>) -> Result<()> {
    match entry {
        Some(val) => {
            stash
                .adapters
                .insert(CLAUDE_HARNESS_ID.to_string(), serde_json::to_value(val)?);
        }
        None => {
            stash.adapters.remove(CLAUDE_HARNESS_ID);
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

/// Classifies running Claude Desktop GUI and Claude Code CLI processes `(running_gui, running_cli)`
/// from raw process command lines.
pub fn classify_claude_processes(processes: &[String]) -> (bool, bool) {
    let mut gui = false;
    let mut cli = false;

    for args in processes {
        let lower = args.to_ascii_lowercase();
        if !args.contains('/') && !args.contains('\\') && lower.ends_with(".exe") {
            if lower == "claude.exe" {
                // On Windows, `tasklist` image name `claude.exe` may represent either CLI or App.
                // Check path-qualified entries below when available; treat bare `claude.exe` as CLI.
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

        if (args.contains("Claude.app/Contents/MacOS/Claude")
            || lower.ends_with("/claude.app/contents/macos/claude")
            || lower.contains(r"\anthropicclaude\claude.exe")
            || lower.contains(r"\programs\claude\claude.exe"))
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
            if base == "claude" || base == "claude.exe" {
                cli = true;
            }
        }
    }

    (gui, cli)
}

#[cfg(test)]
mod ownership_tests {
    use super::*;

    #[test]
    fn rollback_preserves_preexisting_permissions_after_user_edits() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.json");
        let entries = &["existing", "added"];
        fs::write(&path, br#"{"permissions":{"allow":["existing"]}}"#).unwrap();
        let plan = prepare_json_allowlist_patch(
            &path,
            "settings",
            &CLAUDE_PERMISSIONS_ARRAY_PATH,
            entries,
        )
        .unwrap();
        let backup = commit_json_plan(&plan, dir.path(), "before", &mut None).unwrap();
        let record = new_stash_record(&plan, backup);
        fs::write(
            &path,
            br#"{"permissions":{"allow":["existing","added","custom"]},"theme":"dark"}"#,
        )
        .unwrap();
        let mut legacy = record.clone();
        legacy.added_permissions = None;
        for state in [record, legacy] {
            let rb = prepare_json_allowlist_rollback(
                &path,
                "settings",
                &CLAUDE_PERMISSIONS_ARRAY_PATH,
                entries,
                Some(&state),
            )
            .unwrap();
            let restored: JsonValue = serde_json::from_slice(&rb.restored_bytes).unwrap();
            assert_eq!(
                restored["permissions"]["allow"],
                serde_json::json!(["existing", "custom"])
            );
            assert_eq!(restored["theme"], "dark");
        }
    }

    #[test]
    fn bridge_backup_round_trip() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("bridge.mjs");
        fs::write(&path, b"original").unwrap();
        let backup = backup_bridge(&path, dir.path()).unwrap();
        write_executable_script(&path, b"installed").unwrap();
        restore_bridge(&path, Path::new(&backup)).unwrap();
        assert_eq!(fs::read(&path).unwrap(), b"original");
    }
}
