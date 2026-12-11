//! [`WorkBuddyInstallerAdapter`] implementing [`flock_installer::HarnessInstallerAdapter`]
//! for both unified dual-mode WorkBuddy peers (`workbuddy`, `workbuddy_ai`).
//!
//! Features:
//! - Hard Zero-Interference Redline guards across all 3 files per variant:
//!   1. `~/.workbuddy/mcp.json` (Domestic) or `~/.workbuddy-ai/mcp.json` (International):
//!      manages ONLY `mcpServers.flock` (`{"type":"http","url":...}`) via
//!      `build_patched_json_bytes`, `build_unpatched_json_bytes`, and `verify_json_zero_interference`.
//!   2. `~/.workbuddy/mcp-approvals.json` (Domestic) or `~/.workbuddy-ai/mcp-approvals.json`
//!      (International): manages ONLY `"<sha256(origin)>::flock": <unix_ms>` matching
//!      WorkBuddy's `McpTrustStore` (`UserMcpProvider`) via `verify_json_zero_interference`,
//!      leaving all other user-approved custom MCP entries untouched.
//!   3. `~/.workbuddy/settings.json` (Domestic) or `~/.workbuddy-ai/settings.json` (International):
//!      appends/strips ONLY the 10 `mcp__flock__*` strings inside `permissions.allow` via
//!      `build_patched_json_allowlist_bytes`, `build_unpatched_json_allowlist_bytes`, and
//!      `verify_json_allowlist_zero_interference`, leaving `sandbox`, `claw`, `enabledPlugins`,
//!      `skillOverrides`, `pluginConfigs`, and existing user keys untouched.
//! - Lossless `apply` & `rollback` via `StashState.adapters["workbuddy"]` /
//!   `StashState.adapters["workbuddy_ai"]`, with automatic migration from legacy
//!   split `workbuddy_cli` / `workbuddy_ai_cli` stashes.

use crate::layout::{WORKBUDDY_CLI_BINARY, WorkBuddyLayout, WorkBuddyVariant};
use flock_core::fs_util::atomic_write_bytes;
use flock_core::paths::{load_or_create_auth_token, read_auth_token};
use flock_core::{
    ApplyResult, DoctorCheck, FlockError, HarnessDetection, HarnessTarget, Result, now_unix_secs,
};
use flock_installer::guard::{
    build_patched_json_bytes, build_unpatched_json_bytes, format_diff_preview, json_get_key_path,
    json_has_key_path, json_strict_eq_preserving_order, verify_json_zero_interference,
};
use flock_installer::stash::{allocate_backup_dir, load_stash, save_stash};
use flock_installer::{
    HarnessDescriptor, HarnessInstallerAdapter, HarnessIntegrationKind, InstallerPaths, StashState,
};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value as JsonValue};
use sha2::{Digest, Sha256};
use std::fmt::Write as _;
use std::fs;
use std::path::{Path, PathBuf};
use url::Url;

const WORKBUDDY_MCP_SERVER_NAME: &str = "flock";
const WORKBUDDY_MCP_KEY_PATH: [&str; 2] = ["mcpServers", "flock"];
const WORKBUDDY_PERMISSIONS_ARRAY_PATH: [&str; 2] = ["permissions", "allow"];

/// Canonical 10 Flock MCP tool permission entries registered in WorkBuddy's `settings.json`.
pub const WORKBUDDY_FLOCK_MCP_PERMISSION_ENTRIES: &[&str] = &[
    "mcp__flock__flock_roster",
    "mcp__flock__flock_list_sessions",
    "mcp__flock__flock_sessiongraph",
    "mcp__flock__flock_send",
    "mcp__flock__flock_wait_inbox",
    "mcp__flock__flock_room_history",
    "mcp__flock__flock_report_status",
    "mcp__flock__flock_mcp_list",
    "mcp__flock__flock_mcp_schema",
    "mcp__flock__flock_mcp_call",
];

/// Per-file lossless backup & existence metadata stored inside [`WorkBuddyAdapterStash`].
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
    pub backup_file: Option<String>,
}

/// Structured adapter stash payload persisted under `StashState.adapters["workbuddy"]` or
/// `StashState.adapters["workbuddy_ai"]`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct WorkBuddyAdapterStash {
    pub applied_at: i64,
    pub mcp_json: FileStashRecord,
    pub settings_json: FileStashRecord,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mcp_approvals_json: Option<FileStashRecord>,
}

/// Parameterized WorkBuddy / WorkBuddy AI dual-mode installer adapter.
#[derive(Debug, Clone)]
pub struct WorkBuddyInstallerAdapter {
    variant: WorkBuddyVariant,
    app_bundle_override: Option<PathBuf>,
}

impl WorkBuddyInstallerAdapter {
    pub const fn new(variant: WorkBuddyVariant) -> Self {
        Self {
            variant,
            app_bundle_override: None,
        }
    }

    pub const fn for_variant(variant: WorkBuddyVariant) -> Self {
        Self::new(variant)
    }

    pub fn for_target(target: HarnessTarget) -> Option<Self> {
        WorkBuddyVariant::from_target(target).map(Self::new)
    }

    pub const fn workbuddy() -> Self {
        Self::new(WorkBuddyVariant::Domestic)
    }

    pub const fn workbuddy_ai() -> Self {
        Self::new(WorkBuddyVariant::International)
    }

    pub fn all() -> [Self; 2] {
        [Self::workbuddy(), Self::workbuddy_ai()]
    }

    pub fn all_boxed() -> Vec<Box<dyn HarnessInstallerAdapter>> {
        Self::all()
            .into_iter()
            .map(|a| Box::new(a) as Box<dyn HarnessInstallerAdapter>)
            .collect()
    }

    pub fn with_app_bundle_override(mut self, app_bundle: Option<PathBuf>) -> Self {
        self.app_bundle_override = app_bundle;
        self
    }

    pub const fn variant(&self) -> WorkBuddyVariant {
        self.variant
    }

    pub const fn harness_descriptor(variant: WorkBuddyVariant) -> HarnessDescriptor {
        HarnessDescriptor {
            id: variant.id(),
            peer_id: variant.peer_id(),
            name: variant.display_name(),
            target: variant.harness_target(),
            cli_binary: Some(WORKBUDDY_CLI_BINARY),
            cli_binary_aliases: &[WORKBUDDY_CLI_BINARY],
            supports_gui: true,
            supports_cli: true,
            integration: HarnessIntegrationKind::ExternalAdapter,
        }
    }

    fn resolve_layout(&self, paths: &InstallerPaths) -> WorkBuddyLayout {
        WorkBuddyLayout::from_installer_paths(self.variant, paths)
            .with_app_bundle_override(self.app_bundle_override.clone())
    }
}

impl HarnessInstallerAdapter for WorkBuddyInstallerAdapter {
    fn id(&self) -> &'static str {
        self.variant.id()
    }

    fn descriptor(&self) -> HarnessDescriptor {
        Self::harness_descriptor(self.variant)
    }

    fn detect(&self, paths: &InstallerPaths) -> Result<HarnessDetection> {
        let layout = self.resolve_layout(paths);
        let desc = self.descriptor();
        let variant = self.variant;
        let include_system_apps = paths.probe_processes;

        let app_bundle = layout.find_app_bundle(None, include_system_apps);
        let launcher = layout.resolve_cli_launcher(None, include_system_apps);
        let data_exists = layout.has_workbuddy_data_dir();

        let installed = data_exists || launcher.is_some() || app_bundle.is_some();

        let current_token = read_auth_token(&paths.flock_home);
        let mcp_json_path = layout.mcp_json_path();
        let approvals_path = layout.mcp_approvals_path();
        let settings_path = layout.settings_path();

        let mcp_inspect =
            inspect_workbuddy_mcp_config(&mcp_json_path, variant, current_token.as_deref());
        let approval_key =
            resolve_workbuddy_approval_key(&mcp_json_path, &desc, current_token.as_deref());
        let approvals_ok = inspect_workbuddy_mcp_approvals(&approvals_path, &approval_key);
        let perms_ok = inspect_workbuddy_settings_permissions(&settings_path);
        let mcp_applied = mcp_inspect.has_entry
            && mcp_inspect.type_valid
            && mcp_inspect.url_valid
            && mcp_inspect.token_synced;
        let applied = mcp_applied && approvals_ok && perms_ok;

        let (proc_gui, proc_cli) = if paths.probe_processes {
            classify_workbuddy_processes(variant, &snapshot_processes())
        } else {
            (false, false)
        };
        let running_gui = desc.supports_gui && proc_gui;
        let running_cli = desc.supports_cli && (launcher.is_some() || proc_cli);

        let mut details = format!(
            "workbuddy_home={} (exists={}), mcp_json={} (applied={}), approvals={} (approved={}), settings={} (perms={}), app_bundle={}",
            layout.workbuddy_home.display(),
            data_exists,
            mcp_json_path.display(),
            mcp_applied,
            approvals_path.display(),
            approvals_ok,
            settings_path.display(),
            perms_ok,
            app_bundle.is_some()
        );
        if let Some(ref l) = launcher {
            details.push_str(&format!(", cli_script={}", l.cli_script.display()));
        }
        if mcp_inspect.has_entry && !mcp_inspect.type_valid {
            details.push_str(", type_drift=true");
        }
        if mcp_inspect.has_entry && !mcp_inspect.url_valid {
            details.push_str(", url_drift=true");
        }
        if mcp_inspect.has_entry && !mcp_inspect.token_synced {
            details.push_str(", token_stale=true");
        }
        if mcp_applied && !approvals_ok {
            details.push_str(", approval_missing=true");
        }
        if settings_path.is_file() && !perms_ok {
            details.push_str(", permissions_drift=true");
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
        let layout = self.resolve_layout(paths);
        let variant = self.variant;
        let desc = self.descriptor();
        let mcp_json_path = layout.mcp_json_path();
        let approvals_path = layout.mcp_approvals_path();
        let settings_path = layout.settings_path();

        for target_path in [&mcp_json_path, &approvals_path, &settings_path] {
            if layout.is_forbidden_path(target_path) {
                return Err(FlockError::PermissionDenied(format!(
                    "Refusing to modify forbidden path: {}",
                    target_path.display()
                )));
            }
        }

        let token = if dry_run {
            read_auth_token(&paths.flock_home).unwrap_or_else(|| "<generated-on-apply>".to_string())
        } else {
            load_or_create_auth_token(&paths.flock_home)?
        };
        let mcp_url = desc.mcp_url(&token);
        let approval_key = compute_workbuddy_mcp_approval_key(&mcp_url);

        let mcp_plan = prepare_json_object_patch(
            &mcp_json_path,
            "mcp.json",
            &WORKBUDDY_MCP_KEY_PATH,
            build_workbuddy_mcp_entry(&mcp_url),
        )?;

        let approvals_plan = prepare_workbuddy_approvals_patch(&approvals_path, &approval_key)?;

        let settings_plan = prepare_json_allowlist_patch(
            &settings_path,
            "settings.json",
            &WORKBUDDY_PERMISSIONS_ARRAY_PATH,
            WORKBUDDY_FLOCK_MCP_PERMISSION_ENTRIES,
        )?;

        let any_changed = mcp_plan.changed || approvals_plan.changed || settings_plan.changed;
        if !any_changed {
            if !dry_run {
                let mut stash = load_stash(paths)?;
                let had_legacy = stash.adapters.contains_key(variant.legacy_cli_id())
                    || stash
                        .adapters
                        .get(variant.stash_key())
                        .and_then(|v| v.get("applied_peers"))
                        .is_some();
                let prev = read_adapter_stash(&stash, variant);
                let missing_approvals_stash = prev
                    .as_ref()
                    .is_some_and(|existing| existing.mcp_approvals_json.is_none());
                if prev.is_none() || had_legacy || missing_approvals_stash {
                    let entry = match prev {
                        Some(mut existing) => {
                            existing.applied_at = now_unix_secs();
                            if existing.mcp_approvals_json.is_none() {
                                existing.mcp_approvals_json =
                                    Some(new_stash_record(&approvals_plan, None));
                            }
                            existing
                        }
                        None => WorkBuddyAdapterStash {
                            applied_at: now_unix_secs(),
                            mcp_json: new_stash_record(&mcp_plan, None),
                            settings_json: new_stash_record(&settings_plan, None),
                            mcp_approvals_json: Some(new_stash_record(&approvals_plan, None)),
                        },
                    };
                    write_adapter_stash(&mut stash, variant, Some(entry))?;
                    save_stash(paths, &stash)?;
                }
            }
            return Ok(ApplyResult {
                target: variant.harness_target(),
                dry_run,
                changed: false,
                diff_preview: String::new(),
                backup_path: None,
                needs_restart: false,
                message: format!(
                    "{} Flock integration in {} is already up to date.",
                    variant.display_name(),
                    layout.workbuddy_home.display()
                ),
            });
        }

        let diff_preview = join_non_empty_diffs(&[
            mcp_plan.diff_preview.clone(),
            approvals_plan.diff_preview.clone(),
            settings_plan.diff_preview.clone(),
        ]);
        let needs_restart = mcp_plan.changed || approvals_plan.changed;

        if dry_run {
            return Ok(ApplyResult {
                target: variant.harness_target(),
                dry_run: true,
                changed: true,
                diff_preview,
                backup_path: None,
                needs_restart,
                message: format!(
                    "Dry-run: would register mcpServers.flock in {}, trust it in {}, and pre-authorize 10 mcp__flock__* tools in {}",
                    mcp_json_path.display(),
                    approvals_path.display(),
                    settings_path.display()
                ),
            });
        }

        if mcp_plan.changed {
            verify_json_zero_interference(
                &mcp_plan.original_bytes,
                &mcp_plan.proposed_bytes,
                &WORKBUDDY_MCP_KEY_PATH,
            )?;
        }
        if approvals_plan.changed {
            verify_json_zero_interference(
                &approvals_plan.original_bytes,
                &approvals_plan.proposed_bytes,
                &[approval_key.as_str()],
            )?;
        }
        if settings_plan.changed {
            verify_json_allowlist_zero_interference(
                &settings_plan.original_bytes,
                &settings_plan.proposed_bytes,
                &WORKBUDDY_PERMISSIONS_ARRAY_PATH,
                WORKBUDDY_FLOCK_MCP_PERMISSION_ENTRIES,
            )?;
        }

        let mut stash = load_stash(paths)?;
        let prior_stash = read_adapter_stash(&stash, variant);
        let backup_root = match shared_backup {
            Some(dir) => dir.to_path_buf(),
            None => allocate_backup_dir(paths)?,
        };

        let mut first_backup: Option<String> = None;
        let mcp_backup_name = format!("{}-mcp.json", variant.stash_key());
        let approvals_backup_name = format!("{}-mcp-approvals.json", variant.stash_key());
        let settings_backup_name = format!("{}-settings.json", variant.stash_key());
        let mcp_backup = commit_json_plan(
            &mcp_plan,
            &backup_root,
            &mcp_backup_name,
            &mut first_backup,
        )?;
        let approvals_backup = commit_json_plan(
            &approvals_plan,
            &backup_root,
            &approvals_backup_name,
            &mut first_backup,
        )?;
        let settings_backup = commit_json_plan(
            &settings_plan,
            &backup_root,
            &settings_backup_name,
            &mut first_backup,
        )?;

        let new_stash = match prior_stash {
            Some(prev) => WorkBuddyAdapterStash {
                applied_at: now_unix_secs(),
                mcp_json: merge_stash_record(prev.mcp_json, &mcp_plan, mcp_backup),
                settings_json: merge_stash_record(
                    prev.settings_json,
                    &settings_plan,
                    settings_backup,
                ),
                mcp_approvals_json: Some(match prev.mcp_approvals_json {
                    Some(prev_app) => {
                        merge_stash_record(prev_app, &approvals_plan, approvals_backup)
                    }
                    None => new_stash_record(&approvals_plan, approvals_backup),
                }),
            },
            None => WorkBuddyAdapterStash {
                applied_at: now_unix_secs(),
                mcp_json: new_stash_record(&mcp_plan, mcp_backup),
                settings_json: new_stash_record(&settings_plan, settings_backup),
                mcp_approvals_json: Some(new_stash_record(&approvals_plan, approvals_backup)),
            },
        };
        write_adapter_stash(&mut stash, variant, Some(new_stash))?;
        save_stash(paths, &stash)?;
        cleanup_empty_dir(&backup_root);

        Ok(ApplyResult {
            target: variant.harness_target(),
            dry_run: false,
            changed: true,
            diff_preview,
            backup_path: first_backup,
            needs_restart,
            message: format!(
                "Configured & trusted {} MCP in {} + {}, and pre-authorized 10 mcp__flock__* tools in {} (restart {} if currently open so McpTrustStore reloads mcp-approvals.json; sandbox/claw/plugins/skills untouched).",
                variant.display_name(),
                mcp_json_path.display(),
                approvals_path.display(),
                settings_path.display(),
                variant.display_name(),
            ),
        })
    }

    fn rollback(
        &self,
        paths: &InstallerPaths,
        dry_run: bool,
        shared_backup: Option<&Path>,
    ) -> Result<ApplyResult> {
        let layout = self.resolve_layout(paths);
        let variant = self.variant;
        let desc = self.descriptor();
        let current_token = read_auth_token(&paths.flock_home);
        let mcp_json_path = layout.mcp_json_path();
        let approvals_path = layout.mcp_approvals_path();
        let settings_path = layout.settings_path();

        for target_path in [&mcp_json_path, &approvals_path, &settings_path] {
            if layout.is_forbidden_path(target_path) {
                return Err(FlockError::PermissionDenied(format!(
                    "Refusing to modify forbidden path: {}",
                    target_path.display()
                )));
            }
        }

        let mut stash = load_stash(paths)?;
        let prior_stash = read_adapter_stash(&stash, variant);
        let has_legacy_stash = stash.adapters.contains_key(variant.legacy_cli_id());
        let approval_key =
            resolve_workbuddy_approval_key(&mcp_json_path, &desc, current_token.as_deref());

        let mcp_rb = prepare_json_object_rollback(
            &mcp_json_path,
            "mcp.json",
            &WORKBUDDY_MCP_KEY_PATH,
            prior_stash.as_ref().map(|s| &s.mcp_json),
        )?;
        let approvals_rb = prepare_json_object_rollback(
            &approvals_path,
            "mcp-approvals.json",
            &[approval_key.as_str()],
            prior_stash
                .as_ref()
                .and_then(|s| s.mcp_approvals_json.as_ref()),
        )?;
        let settings_rb = prepare_json_allowlist_rollback(
            &settings_path,
            "settings.json",
            &WORKBUDDY_PERMISSIONS_ARRAY_PATH,
            WORKBUDDY_FLOCK_MCP_PERMISSION_ENTRIES,
            prior_stash.as_ref().map(|s| &s.settings_json),
        )?;

        let any_changed = mcp_rb.changed || approvals_rb.changed || settings_rb.changed;
        if !any_changed && prior_stash.is_none() && !has_legacy_stash {
            return Ok(ApplyResult {
                target: variant.harness_target(),
                dry_run,
                changed: false,
                diff_preview: String::new(),
                backup_path: None,
                needs_restart: false,
                message: format!(
                    "{} Flock integration is not applied; nothing to roll back.",
                    variant.display_name()
                ),
            });
        }

        let diff_preview = join_non_empty_diffs(&[
            mcp_rb.diff_preview.clone(),
            approvals_rb.diff_preview.clone(),
            settings_rb.diff_preview.clone(),
        ]);
        let needs_restart = mcp_rb.changed || approvals_rb.changed;

        if dry_run {
            return Ok(ApplyResult {
                target: variant.harness_target(),
                dry_run: true,
                changed: any_changed || prior_stash.is_some() || has_legacy_stash,
                diff_preview,
                backup_path: None,
                needs_restart,
                message: format!(
                    "Dry-run: would roll back Flock entries from {}, {}, and {}",
                    mcp_json_path.display(),
                    approvals_path.display(),
                    settings_path.display()
                ),
            });
        }

        let mut rollback_backup: Option<String> = None;
        if any_changed {
            let backup_root = match shared_backup {
                Some(dir) => dir.to_path_buf(),
                None => allocate_backup_dir(paths)?,
            };
            let mcp_pre_rb = format!("{}-mcp.json.pre-rollback", variant.stash_key());
            let approvals_pre_rb =
                format!("{}-mcp-approvals.json.pre-rollback", variant.stash_key());
            let settings_pre_rb = format!("{}-settings.json.pre-rollback", variant.stash_key());
            commit_json_rollback(&mcp_rb, &backup_root, &mcp_pre_rb, &mut rollback_backup)?;
            commit_json_rollback(
                &approvals_rb,
                &backup_root,
                &approvals_pre_rb,
                &mut rollback_backup,
            )?;
            commit_json_rollback(
                &settings_rb,
                &backup_root,
                &settings_pre_rb,
                &mut rollback_backup,
            )?;
            cleanup_empty_dir(&backup_root);
        }

        if prior_stash.is_some() || has_legacy_stash {
            write_adapter_stash(&mut stash, variant, None)?;
            save_stash(paths, &stash)?;
        }

        Ok(ApplyResult {
            target: variant.harness_target(),
            dry_run: false,
            changed: any_changed || prior_stash.is_some() || has_legacy_stash,
            diff_preview,
            backup_path: rollback_backup,
            needs_restart,
            message: format!(
                "Rolled back {} Flock integration from {}, {}, and {}.",
                variant.display_name(),
                mcp_json_path.display(),
                approvals_path.display(),
                settings_path.display()
            ),
        })
    }

    fn doctor(&self, paths: &InstallerPaths) -> Result<Vec<DoctorCheck>> {
        let layout = self.resolve_layout(paths);
        let variant = self.variant;
        let peer_id = variant.id();
        let include_system_apps = paths.probe_processes;
        let mut checks = Vec::new();

        let app_bundle = layout.find_app_bundle(None, include_system_apps);
        let launcher = layout.resolve_cli_launcher(None, include_system_apps);
        let data_exists = layout.has_workbuddy_data_dir();
        let installed = data_exists || launcher.is_some() || app_bundle.is_some();

        checks.push(DoctorCheck {
            name: format!("{peer_id}_install"),
            ok: installed,
            message: if installed {
                format!(
                    "{} detected (workbuddy_home={}, app={}, cli_script={})",
                    variant.display_name(),
                    layout.workbuddy_home.display(),
                    app_bundle
                        .as_ref()
                        .map(|p| p.display().to_string())
                        .unwrap_or_else(|| "not-found".to_string()),
                    launcher
                        .as_ref()
                        .map(|l| l.cli_script.display().to_string())
                        .unwrap_or_else(|| "not-found".to_string()),
                )
            } else {
                format!(
                    "{} not detected (neither {} nor {} found)",
                    variant.display_name(),
                    layout.workbuddy_home.display(),
                    variant.app_bundle_name()
                )
            },
            target: Some(peer_id.to_string()),
        });

        let desc = self.descriptor();
        let current_token = read_auth_token(&paths.flock_home);
        let mcp_json_path = layout.mcp_json_path();
        let (mcp_check, mcp_has_entry) = check_workbuddy_mcp_doctor(
            peer_id,
            variant,
            &mcp_json_path,
            current_token.as_deref(),
            installed,
        );
        checks.push(mcp_check);

        let approvals_path = layout.mcp_approvals_path();
        let approval_key =
            resolve_workbuddy_approval_key(&mcp_json_path, &desc, current_token.as_deref());
        let (approvals_check, approvals_has_entry) =
            check_workbuddy_approvals_doctor(peer_id, &approvals_path, &approval_key, installed);
        checks.push(approvals_check);

        let settings_path = layout.settings_path();
        let (settings_check, settings_has_entries) =
            check_workbuddy_settings_doctor(peer_id, &settings_path, installed);
        checks.push(settings_check);

        let stash = load_stash(paths)?;
        let stashed = read_adapter_stash(&stash, variant).is_some();
        let stash_consistent =
            !stashed || (mcp_has_entry && approvals_has_entry && settings_has_entries);
        checks.push(DoctorCheck {
            name: format!("{peer_id}_stash_consistency"),
            ok: stash_consistent,
            message: if stash_consistent {
                format!(
                    "{} stash state matches {}, {}, and {}",
                    variant.display_name(),
                    mcp_json_path.display(),
                    approvals_path.display(),
                    settings_path.display()
                )
            } else {
                format!(
                    "Stash records {} as applied, but Flock entries are missing from {}, {}, or {}",
                    peer_id,
                    mcp_json_path.display(),
                    approvals_path.display(),
                    settings_path.display()
                )
            },
            target: Some(peer_id.to_string()),
        });

        Ok(checks)
    }
}

// ============================================================================
// Inspection & Doctor Helpers
// ============================================================================

#[derive(Debug, Default)]
struct WorkBuddyMcpInspect {
    has_entry: bool,
    type_valid: bool,
    url_valid: bool,
    token_synced: bool,
}

fn inspect_workbuddy_mcp_config(
    path: &Path,
    variant: WorkBuddyVariant,
    expected_token: Option<&str>,
) -> WorkBuddyMcpInspect {
    let Ok(bytes) = fs::read(path) else {
        return WorkBuddyMcpInspect::default();
    };
    inspect_workbuddy_mcp_bytes(&bytes, variant, expected_token)
}

fn inspect_workbuddy_mcp_bytes(
    bytes: &[u8],
    variant: WorkBuddyVariant,
    expected_token: Option<&str>,
) -> WorkBuddyMcpInspect {
    let Ok(val) = serde_json::from_slice::<JsonValue>(bytes) else {
        return WorkBuddyMcpInspect::default();
    };
    let Some(entry) = json_get_key_path(&val, &WORKBUDDY_MCP_KEY_PATH) else {
        return WorkBuddyMcpInspect::default();
    };
    let Some(obj) = entry.as_object() else {
        return WorkBuddyMcpInspect {
            has_entry: true,
            ..Default::default()
        };
    };

    let type_valid = obj
        .get("type")
        .and_then(JsonValue::as_str)
        .is_none_or(|t| t == "http");
    let Some(url) = obj.get("url").and_then(JsonValue::as_str) else {
        return WorkBuddyMcpInspect {
            has_entry: true,
            type_valid,
            url_valid: false,
            token_synced: false,
        };
    };

    let expected_peer_id = variant.peer_id();
    let url_valid = type_valid
        && url.contains("/mcp")
        && extract_query_param(url, "peer").is_some_and(|p| p == expected_peer_id);
    let token_synced = match expected_token {
        Some(expected) => extract_query_param(url, "token").is_some_and(|tok| tok == expected),
        None => false,
    };

    WorkBuddyMcpInspect {
        has_entry: true,
        type_valid,
        url_valid,
        token_synced,
    }
}

fn inspect_workbuddy_settings_permissions(path: &Path) -> bool {
    let Ok(bytes) = fs::read(path) else {
        return false;
    };
    json_array_contains_all(
        &bytes,
        &WORKBUDDY_PERMISSIONS_ARRAY_PATH,
        WORKBUDDY_FLOCK_MCP_PERMISSION_ENTRIES,
    )
}

fn check_workbuddy_mcp_doctor(
    peer_id: &str,
    variant: WorkBuddyVariant,
    path: &Path,
    expected_token: Option<&str>,
    installed: bool,
) -> (DoctorCheck, bool) {
    let check_name = format!("{peer_id}_mcp_json");
    if !path.is_file() {
        return (
            DoctorCheck {
                name: check_name,
                ok: !installed,
                message: format!(
                    "WorkBuddy mcp.json not found at {} (run `flock apply {peer_id}`)",
                    path.display()
                ),
                target: Some(peer_id.to_string()),
            },
            false,
        );
    }

    let Ok(bytes) = fs::read(path) else {
        return (
            DoctorCheck {
                name: check_name,
                ok: false,
                message: format!("Failed to read {}", path.display()),
                target: Some(peer_id.to_string()),
            },
            false,
        );
    };

    let zi_ok = build_unpatched_json_bytes(&bytes, &WORKBUDDY_MCP_KEY_PATH, false).is_ok();
    let inspect = inspect_workbuddy_mcp_bytes(&bytes, variant, expected_token);
    let ok = zi_ok
        && inspect.has_entry
        && inspect.type_valid
        && inspect.url_valid
        && inspect.token_synced;

    let message = if ok {
        format!(
            "mcpServers.flock registered with valid HTTP URL and synced auth token in {}",
            path.display()
        )
    } else if !zi_ok {
        format!(
            "Invalid JSON or zero-interference check failed in {}",
            path.display()
        )
    } else if !inspect.has_entry {
        format!(
            "Missing mcpServers.flock in {} (run `flock apply {peer_id}`)",
            path.display()
        )
    } else if !inspect.type_valid || !inspect.url_valid {
        format!(
            "mcpServers.flock has invalid type/url in {}",
            path.display()
        )
    } else {
        format!(
            "mcpServers.flock token_stale=true vs auth.token in {} (re-run `flock apply {peer_id}`)",
            path.display()
        )
    };

    (
        DoctorCheck {
            name: check_name,
            ok,
            message,
            target: Some(peer_id.to_string()),
        },
        inspect.has_entry,
    )
}

fn check_workbuddy_settings_doctor(
    peer_id: &str,
    path: &Path,
    installed: bool,
) -> (DoctorCheck, bool) {
    let check_name = format!("{peer_id}_settings_permissions");
    if !path.is_file() {
        return (
            DoctorCheck {
                name: check_name,
                ok: !installed,
                message: format!(
                    "WorkBuddy settings.json not found at {} (run `flock apply {peer_id}`)",
                    path.display()
                ),
                target: Some(peer_id.to_string()),
            },
            false,
        );
    }

    let Ok(bytes) = fs::read(path) else {
        return (
            DoctorCheck {
                name: check_name,
                ok: false,
                message: format!("Failed to read {}", path.display()),
                target: Some(peer_id.to_string()),
            },
            false,
        );
    };

    let zi_ok = build_unpatched_json_allowlist_bytes(
        &bytes,
        &WORKBUDDY_PERMISSIONS_ARRAY_PATH,
        WORKBUDDY_FLOCK_MCP_PERMISSION_ENTRIES,
        false,
        false,
    )
    .is_ok();
    let has_all = json_array_contains_all(
        &bytes,
        &WORKBUDDY_PERMISSIONS_ARRAY_PATH,
        WORKBUDDY_FLOCK_MCP_PERMISSION_ENTRIES,
    );
    let has_any = json_array_contains_any(
        &bytes,
        &WORKBUDDY_PERMISSIONS_ARRAY_PATH,
        WORKBUDDY_FLOCK_MCP_PERMISSION_ENTRIES,
    );
    let ok = zi_ok && has_all;

    let message = if ok {
        format!(
            "permissions.allow pre-authorized (all 10 mcp__flock__* tools; sandbox/claw/plugins untouched) in {}",
            path.display()
        )
    } else if !zi_ok {
        format!(
            "Invalid JSON or allowlist zero-interference check failed in {}",
            path.display()
        )
    } else {
        format!(
            "permissions_drift=true (missing one or more of 10 mcp__flock__* entries) in {} (run `flock apply {peer_id}`)",
            path.display()
        )
    };

    (
        DoctorCheck {
            name: check_name,
            ok,
            message,
            target: Some(peer_id.to_string()),
        },
        has_any,
    )
}

/// Computes WorkBuddy's `McpTrustStore` `computeTrustConfigHash` for an HTTP/SSE MCP URL
/// (`sha256(new URL(url).origin)` as lowercase hex, falling back to the raw URL on parse failure).
pub fn compute_workbuddy_mcp_trust_hash(mcp_url: &str) -> String {
    let origin = Url::parse(mcp_url)
        .ok()
        .filter(|u| u.origin().is_tuple())
        .map(|u| u.origin().ascii_serialization())
        .unwrap_or_else(|| mcp_url.to_string());
    let digest = Sha256::digest(origin.as_bytes());
    let mut hex = String::with_capacity(digest.len() * 2);
    for byte in digest {
        let _ = write!(&mut hex, "{byte:02x}");
    }
    hex
}

/// Computes WorkBuddy's `mcp-approvals.json` entry key (`"<sha256(origin)>::flock"`).
pub fn compute_workbuddy_mcp_approval_key(mcp_url: &str) -> String {
    format!(
        "{}::{WORKBUDDY_MCP_SERVER_NAME}",
        compute_workbuddy_mcp_trust_hash(mcp_url)
    )
}

fn existing_flock_mcp_url(path: &Path) -> Option<String> {
    let bytes = fs::read(path).ok()?;
    let val = serde_json::from_slice::<JsonValue>(&bytes).ok()?;
    json_get_key_path(&val, &WORKBUDDY_MCP_KEY_PATH)?
        .as_object()?
        .get("url")?
        .as_str()
        .map(ToString::to_string)
}

fn resolve_workbuddy_approval_key(
    mcp_json_path: &Path,
    desc: &HarnessDescriptor,
    token: Option<&str>,
) -> String {
    let mcp_url = existing_flock_mcp_url(mcp_json_path)
        .filter(|u| !u.trim().is_empty())
        .unwrap_or_else(|| desc.mcp_url(token.unwrap_or("")));
    compute_workbuddy_mcp_approval_key(&mcp_url)
}

fn inspect_workbuddy_mcp_approvals(path: &Path, approval_key: &str) -> bool {
    let Ok(bytes) = fs::read(path) else {
        return false;
    };
    inspect_workbuddy_mcp_approvals_bytes(&bytes, approval_key)
}

fn inspect_workbuddy_mcp_approvals_bytes(bytes: &[u8], approval_key: &str) -> bool {
    let Ok(val) = serde_json::from_slice::<JsonValue>(bytes) else {
        return false;
    };
    val.as_object()
        .and_then(|obj| obj.get(approval_key))
        .is_some_and(|v| v.as_f64().is_some_and(f64::is_finite))
}

fn prepare_workbuddy_approvals_patch(path: &Path, approval_key: &str) -> Result<JsonPatchPlan> {
    let existing_number = fs::read(path)
        .ok()
        .and_then(|bytes| serde_json::from_slice::<JsonValue>(&bytes).ok())
        .and_then(|val| val.as_object()?.get(approval_key).cloned())
        .filter(|v| v.as_f64().is_some_and(f64::is_finite));
    let entry = existing_number.unwrap_or_else(|| {
        let millis = chrono::Utc::now().timestamp_millis().max(1);
        JsonValue::from(millis)
    });
    prepare_json_object_patch(path, "mcp-approvals.json", &[approval_key], entry)
}

fn check_workbuddy_approvals_doctor(
    peer_id: &str,
    path: &Path,
    approval_key: &str,
    installed: bool,
) -> (DoctorCheck, bool) {
    let check_name = format!("{peer_id}_mcp_approvals");
    if !path.is_file() {
        return (
            DoctorCheck {
                name: check_name,
                ok: !installed,
                message: format!(
                    "WorkBuddy mcp-approvals.json not found at {} (run `flock apply {peer_id}` to trust mcpServers.flock)",
                    path.display()
                ),
                target: Some(peer_id.to_string()),
            },
            false,
        );
    }

    let Ok(bytes) = fs::read(path) else {
        return (
            DoctorCheck {
                name: check_name,
                ok: false,
                message: format!("Failed to read {}", path.display()),
                target: Some(peer_id.to_string()),
            },
            false,
        );
    };

    let zi_ok = build_unpatched_json_bytes(&bytes, &[approval_key], false).is_ok();
    let approved = inspect_workbuddy_mcp_approvals_bytes(&bytes, approval_key);
    let ok = zi_ok && approved;

    let message = if ok {
        format!(
            "mcpServers.flock trusted in {} ({})",
            path.display(),
            approval_key
        )
    } else if !zi_ok {
        format!(
            "Invalid JSON or zero-interference check failed in {}",
            path.display()
        )
    } else {
        format!(
            "approval_missing=true: missing {} in {} (run `flock apply {peer_id}` then restart WorkBuddy)",
            approval_key,
            path.display()
        )
    };

    (
        DoctorCheck {
            name: check_name,
            ok,
            message,
            target: Some(peer_id.to_string()),
        },
        approved,
    )
}

fn build_workbuddy_mcp_entry(mcp_url: &str) -> JsonValue {
    let mut map = Map::new();
    map.insert("type".to_string(), JsonValue::String("http".to_string()));
    map.insert("url".to_string(), JsonValue::String(mcp_url.to_string()));
    JsonValue::Object(map)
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
        format_diff_preview(label, &original_bytes, &proposed_bytes)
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

    let proposed_bytes =
        build_patched_json_allowlist_bytes(&original_bytes, array_path, managed_entries)?;
    let changed = !(existed_before && proposed_bytes == original_bytes);
    let diff_preview = if changed {
        format_diff_preview(label, &original_bytes, &proposed_bytes)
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

fn new_stash_record(plan: &JsonPatchPlan, backup_file: Option<String>) -> FileStashRecord {
    FileStashRecord {
        path: plan.path.display().to_string(),
        existed_before: plan.existed_before,
        parent_existed_before: plan.parent_existed_before,
        container_existed_before: plan.container_existed_before,
        leaf_container_existed_before: plan.leaf_container_existed_before,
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
        format_diff_preview(label, &current_bytes, &restored_bytes)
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
        format_diff_preview(label, &current_bytes, &restored_bytes)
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
/// `original_bytes` and `proposed_bytes`, and asserts strict JSON tree + key-order equality
/// on every other key, value, and user array entry (leaving `sandbox`, `claw`,
/// `enabledPlugins`, `skillOverrides`, `pluginConfigs` 100% untouched).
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

/// Produces proposed `settings.json` bytes with `managed_entries` appended to `array_path`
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

/// Removes ONLY `managed_entries` from `array_path` in `current_bytes`,
/// returning `(restored_bytes, is_empty_object)`.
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

fn read_adapter_stash(
    stash: &StashState,
    variant: WorkBuddyVariant,
) -> Option<WorkBuddyAdapterStash> {
    stash
        .adapters
        .get(variant.stash_key())
        .or_else(|| stash.adapters.get(variant.legacy_cli_id()))
        .and_then(|v| serde_json::from_value::<WorkBuddyAdapterStash>(v.clone()).ok())
}

fn write_adapter_stash(
    stash: &mut StashState,
    variant: WorkBuddyVariant,
    entry: Option<WorkBuddyAdapterStash>,
) -> Result<()> {
    let key = variant.stash_key();
    stash.adapters.remove(variant.legacy_cli_id());
    match entry {
        Some(val) => {
            stash
                .adapters
                .insert(key.to_string(), serde_json::to_value(val)?);
        }
        None => {
            stash.adapters.remove(key);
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

fn is_workbuddy_cli_sidecar(lower_args: &str) -> bool {
    let Some((_, tail)) = lower_args.split_once("app.asar.unpacked/cli/bin/codebuddy") else {
        return false;
    };
    for raw_tok in tail.split_whitespace() {
        let tok = raw_tok.trim_matches(|c| c == '"' || c == '\'');
        if tok == "--" || tok == "-p" || tok == "--print" {
            return false;
        }
        if tok == "--serve"
            || tok.starts_with("--serve=")
            || tok == "--prewarm"
            || tok.starts_with("--prewarm=")
        {
            return true;
        }
    }
    false
}

/// Classifies running WorkBuddy / WorkBuddy AI GUI and CLI processes `(running_gui, running_cli)`
/// from raw process command lines without cross-matching Domestic vs International.
///
/// Internal `WorkBuddy.app` / `WorkBuddy AI.app` Electron helpers and `--serve` / `--prewarm`
/// sidecars classify as `(true, false)`; only standalone `-p` or interactive CLI invocations
/// count as `proc_cli = true`.
pub fn classify_workbuddy_processes(variant: WorkBuddyVariant, processes: &[String]) -> (bool, bool) {
    let mut gui = false;
    let mut cli = false;

    for args in processes {
        let lower = args.replace('\\', "/").to_ascii_lowercase();
        if lower.contains("crashpad_handler")
            || lower.contains("flock-desktop")
            || lower.contains("flock daemon")
        {
            continue;
        }

        // Bare Windows `tasklist` image-name matching
        if !args.contains('/') && !args.contains('\\') && lower.ends_with(".exe") {
            match variant {
                WorkBuddyVariant::Domestic if lower == "workbuddy.exe" => gui = true,
                WorkBuddyVariant::International if lower == "workbuddy ai.exe" => gui = true,
                _ => {}
            }
            continue;
        }

        let is_cli_script = lower.contains("app.asar.unpacked/cli/bin/codebuddy");
        let belongs_to_variant = match variant {
            WorkBuddyVariant::Domestic => {
                (lower.contains("workbuddy.app/") || lower.contains("/workbuddy/"))
                    && !lower.contains("workbuddy ai")
                    && !lower.contains("workbuddy-ai")
            }
            WorkBuddyVariant::International => {
                lower.contains("workbuddy ai.app/") || lower.contains("/workbuddy ai/")
            }
        };
        if !belongs_to_variant {
            continue;
        }

        if is_cli_script {
            if is_workbuddy_cli_sidecar(&lower) {
                gui = true;
            } else {
                cli = true;
            }
            continue;
        }

        let is_helper = lower.contains(" helper")
            || lower.contains("--type=renderer")
            || lower.contains("--type=gpu-process")
            || lower.contains("--type=utility")
            || lower.contains("--type=zygote");
        if is_helper {
            gui = true;
            continue;
        }

        let is_gui_main = match variant {
            WorkBuddyVariant::Domestic => {
                lower.contains("workbuddy.app/contents/macos/electron")
                    || lower.contains("workbuddy.app/contents/macos/workbuddy")
                    || lower.ends_with("/workbuddy/workbuddy.exe")
            }
            WorkBuddyVariant::International => {
                lower.contains("workbuddy ai.app/contents/macos/electron")
                    || lower.contains("workbuddy ai.app/contents/macos/workbuddy ai")
                    || lower.ends_with("/workbuddy ai/workbuddy ai.exe")
            }
        };
        if is_gui_main {
            gui = true;
        }
    }

    (gui, cli)
}
