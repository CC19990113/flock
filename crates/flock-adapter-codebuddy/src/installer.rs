//! [`CodeBuddyInstallerAdapter`] implementing [`flock_installer::HarnessInstallerAdapter`]
//! across both unified dual-mode CodeBuddy peers (`codebuddy_cn`, `codebuddy`).
//!
//! Features:
//! - Hard Zero-Interference Redline guards across the 2 shared extension files under
//!   `~/.codebuddy/`:
//!   1. `~/.codebuddy/mcp.json` (`mcpServers.flock`): Streamable HTTP MCP config mutated via
//!      `build_patched_json_bytes` + `verify_json_zero_interference`.
//!   2. `~/.codebuddy/settings.json` (`permissions.allow`): Appends ONLY the managed `mcp__flock__*`
//!      tool strings via `build_patched_json_allowlist_bytes` +
//!      `verify_json_allowlist_zero_interference`. NEVER touches `env`, `language`,
//!      `enabledPlugins`, `enableModelOptimization`, `http.proxySupport`, or user permissions.
//! - Shared 2-peer stash coordination under `StashState.adapters["codebuddy"]`:
//!   - Rolling back one peer while the sibling remains applied leaves `mcpServers.flock` and
//!     `permissions.allow` intact (updating `peer=` in the MCP URL to the remaining sibling if
//!     needed).
//!   - Rolling back the LAST applied peer restores exact original bytes (or removes newly created
//!     empty files and empty parent directories).
//! - Dynamic `--cli` capability probe diagnostics in `detect` & `doctor`: older `CodeBuddy.app`
//!   `1.106.1` `buddy` is still marked `installed = true` when present, while surfacing
//!   `cli_headless=false` cleanly.

use crate::layout::{
    CodeBuddyCliCapability, CodeBuddyLayout, CodeBuddyVariant, probe_cli_capability_with_dirs,
};
use flock_core::fs_util::atomic_write_bytes;
use flock_core::paths::{flock_base_url, load_or_create_auth_token, read_auth_token};
use flock_core::{
    ApplyResult, DoctorCheck, FlockError, HarnessDetection, Result, now_unix_secs,
};
use flock_installer::guard::{
    build_patched_json_bytes, build_unpatched_json_bytes, format_allowlist_preview,
    format_json_path_preview, json_get_key_path, json_has_key_path, json_strict_eq_preserving_order,
    verify_json_zero_interference,
};
use flock_installer::stash::{allocate_backup_dir, load_stash, save_stash};
use flock_installer::{
    HarnessDescriptor, HarnessInstallerAdapter, InstallerPaths, StashState,
};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value as JsonValue};
use std::fs;
use std::path::{Path, PathBuf};

const CODEBUDDY_SHARED_STASH_KEY: &str = "codebuddy";
const CODEBUDDY_MCP_KEY_PATH: [&str; 2] = ["mcpServers", "flock"];
const CODEBUDDY_PERMISSIONS_ARRAY_PATH: [&str; 2] = ["permissions", "allow"];

/// Canonical Flock MCP tool permission entries registered in `~/.codebuddy/settings.json`
/// (`permissions.allow`).
pub const CODEBUDDY_FLOCK_MCP_PERMISSION_ENTRIES: &[&str] = &[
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
    assert!(CODEBUDDY_FLOCK_MCP_PERMISSION_ENTRIES.contains(&"mcp__flock__flock_memory"));
    assert_eq!(
        crate::CODEBUDDY_FLOCK_MCP_ALLOWED_TOOLS,
        CODEBUDDY_FLOCK_MCP_PERMISSION_ENTRIES.join(",")
    );
}

/// Per-file lossless backup & existence metadata stored inside [`CodeBuddySharedStash`].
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

/// Shared stash payload persisted under `StashState.adapters["codebuddy"]` across both peers.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct CodeBuddySharedStash {
    pub applied_at: i64,
    #[serde(default)]
    pub applied_peers: Vec<String>,
    pub mcp_json: FileStashRecord,
    pub settings_json: FileStashRecord,
}

/// Self-contained parameterized installer adapter for both unified CodeBuddy peers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CodeBuddyInstallerAdapter {
    variant: CodeBuddyVariant,
}

impl CodeBuddyInstallerAdapter {
    pub const fn new(variant: CodeBuddyVariant) -> Self {
        Self { variant }
    }

    pub const fn cn() -> Self {
        Self::new(CodeBuddyVariant::Cn)
    }

    /// Returns supported CodeBuddy installer adapters in canonical registry order.
    pub const fn all() -> [Self; 1] {
        [Self::cn()]
    }

    pub const fn variant(&self) -> CodeBuddyVariant {
        self.variant
    }
}

impl HarnessInstallerAdapter for CodeBuddyInstallerAdapter {
    fn id(&self) -> &'static str {
        self.variant.peer_id()
    }

    fn descriptor(&self) -> HarnessDescriptor {
        self.variant.harness_descriptor()
    }

    fn detect(&self, paths: &InstallerPaths) -> Result<HarnessDetection> {
        let layout = CodeBuddyLayout::from_installer_paths(paths);
        let desc = self.variant.harness_descriptor();
        let variant = self.variant;

        let include_system_dirs = paths.path_env.is_some();
        let bin_path = layout.find_cli_binary(
            variant,
            paths.path_env.as_deref(),
            &paths.extra_bin_dirs,
            include_system_dirs,
        );
        let app_exists = paths.probe_processes && layout.find_app_bundle(variant, None).is_some();
        let app_shell_exists = layout.has_app_shell_dir(variant);

        let installed = bin_path.is_some() || app_exists || app_shell_exists;

        let cli_cap = bin_path.as_deref().map(|bin| {
            let mut dirs = Vec::new();
            if let Some(ref p) = paths.path_env {
                dirs.extend(std::env::split_paths(p));
            }
            dirs.extend(paths.extra_bin_dirs.iter().cloned());
            if include_system_dirs {
                dirs.extend(layout.all_bin_search_dirs(variant));
            }
            probe_cli_capability_with_dirs(bin, &dirs)
        });
        let cli_headless_available = cli_cap.is_some_and(CodeBuddyCliCapability::supports_headless);

        let current_token = read_auth_token(&paths.flock_home);
        let mcp_json_path = layout.mcp_json_path();
        let settings_path = layout.settings_path();

        let stash = load_stash(paths)?;
        let shared_stash = read_shared_stash(&stash);
        let enrolled_in_stash = shared_stash
            .as_ref()
            .is_none_or(|s| {
                s.applied_peers.is_empty()
                    || s.applied_peers.iter().any(|p| p == self.variant.peer_id())
            });

        let mcp_inspect = inspect_codebuddy_mcp_config(&mcp_json_path, current_token.as_deref());
        let perms_ok = inspect_codebuddy_settings_permissions(&settings_path);

        let peer_url_ok = if shared_stash
            .as_ref()
            .is_some_and(|s| !s.applied_peers.is_empty())
        {
            mcp_inspect.peer_is_codebuddy
        } else {
            mcp_inspect.peer_id.as_deref() == Some(self.variant.peer_id())
        };
        let mcp_applied = mcp_inspect.has_entry
            && !mcp_inspect.disabled
            && mcp_inspect.type_valid
            && peer_url_ok
            && mcp_inspect.token_synced;
        let applied = enrolled_in_stash && mcp_applied && perms_ok;

        let (proc_gui, proc_cli) = if paths.probe_processes {
            classify_codebuddy_processes(&snapshot_processes(), variant)
        } else {
            (false, false)
        };
        let running_gui = desc.supports_gui && proc_gui;
        let running_cli = desc.supports_cli && (cli_headless_available || proc_cli);

        let mut details = format!(
            "codebuddy_home={} (exists={}), mcp_json={} (applied={}), settings={} (perms={}), app_bundle={}",
            layout.codebuddy_home.display(),
            layout.codebuddy_home.is_dir(),
            mcp_json_path.display(),
            mcp_applied,
            settings_path.display(),
            perms_ok,
            app_exists
        );
        if !enrolled_in_stash {
            details.push_str(", sibling_applied=true");
        }
        if mcp_inspect.has_entry && !mcp_inspect.type_valid {
            details.push_str(", type_drift=true");
        }
        if mcp_inspect.has_entry && !peer_url_ok {
            details.push_str(", url_drift=true");
        }
        if mcp_inspect.has_entry && !mcp_inspect.token_synced {
            details.push_str(", token_stale=true");
        }
        if settings_path.is_file() && !perms_ok {
            details.push_str(", permissions_drift=true");
        }
        if let Some(ref bin) = bin_path {
            details.push_str(&format!(", bin={}", bin.display()));
        }
        if let Some(cap) = cli_cap {
            details.push_str(&format!(", cli_headless={}", cap.supports_headless()));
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
        let layout = CodeBuddyLayout::from_installer_paths(paths);
        let mcp_json_path = layout.mcp_json_path();
        let settings_path = layout.settings_path();

        for target in [&mcp_json_path, &settings_path] {
            if layout.is_forbidden_path(target) {
                return Err(FlockError::PermissionDenied(format!(
                    "Refusing to modify forbidden path: {}",
                    target.display()
                )));
            }
        }

        let mut stash = load_stash(paths)?;
        let prior_stash = read_shared_stash(&stash);

        let token = if dry_run {
            read_auth_token(&paths.flock_home).unwrap_or_else(|| "<generated-on-apply>".to_string())
        } else {
            load_or_create_auth_token(&paths.flock_home)?
        };

        // Choose which peer ID appears in `mcpServers.flock.url` using deterministic priority:
        // `codebuddy_cn` > `codebuddy`.
        // This ensures `flock apply all` (which visits `codebuddy` last) never overwrites
        // CN identity with international `codebuddy` when CN is applied.
        let effective_url_peer = choose_effective_mcp_peer(self.variant, prior_stash.as_ref());
        let mcp_entry = configured_mcp_entry(effective_url_peer, &token);

        let mcp_plan = prepare_json_object_patch(
            &mcp_json_path,
            "mcp.json",
            &CODEBUDDY_MCP_KEY_PATH,
            mcp_entry,
        )?;
        let settings_plan = prepare_json_allowlist_patch(
            &settings_path,
            "settings.json",
            &CODEBUDDY_PERMISSIONS_ARRAY_PATH,
            CODEBUDDY_FLOCK_MCP_PERMISSION_ENTRIES,
        )?;

        let peer_already_enrolled = prior_stash
            .as_ref()
            .is_some_and(|s| s.applied_peers.iter().any(|p| p == self.variant.peer_id()));
        let any_changed = mcp_plan.changed || settings_plan.changed || !peer_already_enrolled;

        if !any_changed {
            return Ok(ApplyResult {
                target: self.variant.harness_target(),
                dry_run,
                changed: false,
                diff_preview: String::new(),
                backup_path: None,
                needs_restart: false,
                message: format!(
                    "{} Flock integration is already up to date.",
                    self.variant.display_name()
                ),
            });
        }

        let diff_preview = join_non_empty_diffs(&[
            mcp_plan.diff_preview.clone(),
            settings_plan.diff_preview.clone(),
        ]);

        if dry_run {
            return Ok(ApplyResult {
                target: self.variant.harness_target(),
                dry_run: true,
                changed: true,
                diff_preview,
                backup_path: None,
                needs_restart: false,
                message: format!(
                    "Dry-run: would configure mcpServers.flock in {} and pre-authorize {} mcp__flock__* tools in {} for {}",
                    mcp_json_path.display(),
                    CODEBUDDY_FLOCK_MCP_PERMISSION_ENTRIES.len(),
                    settings_path.display(),
                    self.variant.display_name()
                ),
            });
        }

        // Re-verify all Zero-Interference guards immediately before touching disk.
        if mcp_plan.changed {
            verify_json_zero_interference(
                &mcp_plan.original_bytes,
                &mcp_plan.proposed_bytes,
                &CODEBUDDY_MCP_KEY_PATH,
            )?;
        }
        if settings_plan.changed {
            verify_json_allowlist_zero_interference(
                &settings_plan.original_bytes,
                &settings_plan.proposed_bytes,
                &CODEBUDDY_PERMISSIONS_ARRAY_PATH,
                CODEBUDDY_FLOCK_MCP_PERMISSION_ENTRIES,
            )?;
        }

        let mut first_backup: Option<String> = None;
        let mut mcp_backup: Option<String> = None;
        let mut settings_backup: Option<String> = None;
        if mcp_plan.changed || settings_plan.changed {
            let backup_root = match shared_backup {
                Some(dir) => dir.to_path_buf(),
                None => allocate_backup_dir(paths)?,
            };
            mcp_backup = commit_json_plan(
                &mcp_plan,
                &backup_root,
                "codebuddy-mcp.json",
                &mut first_backup,
            )?;
            settings_backup = commit_json_plan(
                &settings_plan,
                &backup_root,
                "codebuddy-settings.json",
                &mut first_backup,
            )?;
            cleanup_empty_dir(&backup_root);
        }

        let new_stash = match prior_stash {
            Some(mut prev) => {
                if !prev
                    .applied_peers
                    .iter()
                    .any(|p| p == self.variant.peer_id())
                {
                    prev.applied_peers.push(self.variant.peer_id().to_string());
                }
                CodeBuddySharedStash {
                    applied_at: now_unix_secs(),
                    applied_peers: prev.applied_peers,
                    mcp_json: merge_stash_record(prev.mcp_json, &mcp_plan, mcp_backup),
                    settings_json: merge_stash_record(
                        prev.settings_json,
                        &settings_plan,
                        settings_backup,
                    ),
                }
            }
            None => CodeBuddySharedStash {
                applied_at: now_unix_secs(),
                applied_peers: vec![self.variant.peer_id().to_string()],
                mcp_json: new_stash_record(&mcp_plan, mcp_backup),
                settings_json: new_stash_record(&settings_plan, settings_backup),
            },
        };
        write_shared_stash(&mut stash, Some(new_stash))?;
        save_stash(paths, &stash)?;

        Ok(ApplyResult {
            target: self.variant.harness_target(),
            dry_run: false,
            changed: true,
            diff_preview,
            backup_path: first_backup,
            needs_restart: false,
            message: format!(
                "Configured {} MCP in {} and pre-authorized {} mcp__flock__* tools in {} (env/language/plugins untouched).",
                self.variant.display_name(),
                mcp_json_path.display(),
                CODEBUDDY_FLOCK_MCP_PERMISSION_ENTRIES.len(),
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
        let layout = CodeBuddyLayout::from_installer_paths(paths);
        let mcp_json_path = layout.mcp_json_path();
        let settings_path = layout.settings_path();

        for target in [&mcp_json_path, &settings_path] {
            if layout.is_forbidden_path(target) {
                return Err(FlockError::PermissionDenied(format!(
                    "Refusing to modify forbidden path: {}",
                    target.display()
                )));
            }
        }

        let mut stash = load_stash(paths)?;
        let prior_stash = read_shared_stash(&stash);

        // Check sibling peer coordination when shared stash tracks enrolled peers.
        if let Some(ref shared) = prior_stash {
            let my_id = self.variant.peer_id();
            let is_enrolled = shared.applied_peers.iter().any(|p| p == my_id);

            if !is_enrolled && !shared.applied_peers.is_empty() {
                return Ok(ApplyResult {
                    target: self.variant.harness_target(),
                    dry_run,
                    changed: false,
                    diff_preview: String::new(),
                    backup_path: None,
                    needs_restart: false,
                    message: format!(
                        "{} is not applied (sibling CodeBuddy peer(s) remain active: {}); nothing to roll back.",
                        self.variant.display_name(),
                        shared.applied_peers.join(", ")
                    ),
                });
            }

            let remaining_peers: Vec<String> = shared
                .applied_peers
                .iter()
                .filter(|p| p.as_str() != my_id)
                .cloned()
                .collect();

            if !remaining_peers.is_empty() {
                // Keep shared mcpServers.flock and settings.json permissions intact for remaining sibling!
                let preferred_sibling = pick_preferred_sibling(&remaining_peers);
                let token = read_auth_token(&paths.flock_home);
                let current_inspect =
                    inspect_codebuddy_mcp_config(&mcp_json_path, token.as_deref());
                let needs_url_reassign = current_inspect
                    .peer_id
                    .as_deref()
                    .and_then(normalize_legacy_codebuddy_variant)
                    == Some(self.variant)
                    && preferred_sibling.is_some();

                let mut url_patch: Option<JsonPatchPlan> = None;
                if needs_url_reassign
                    && let (Some(next_peer), Some(tok)) = (preferred_sibling, token.as_deref())
                {
                    let plan = prepare_json_object_patch(
                        &mcp_json_path,
                        "mcp.json",
                        &CODEBUDDY_MCP_KEY_PATH,
                        configured_mcp_entry(next_peer, tok),
                    )?;
                    if plan.changed {
                        verify_json_zero_interference(
                            &plan.original_bytes,
                            &plan.proposed_bytes,
                            &CODEBUDDY_MCP_KEY_PATH,
                        )?;
                        url_patch = Some(plan);
                    }
                }

                let diff_preview = url_patch
                    .as_ref()
                    .map(|p| p.diff_preview.clone())
                    .unwrap_or_default();

                if dry_run {
                    return Ok(ApplyResult {
                        target: self.variant.harness_target(),
                        dry_run: true,
                        changed: true,
                        diff_preview,
                        backup_path: None,
                        needs_restart: false,
                        message: format!(
                            "Dry-run: would unenroll {} while keeping shared CodeBuddy MCP/permissions intact for sibling peer(s): {}",
                            self.variant.display_name(),
                            remaining_peers.join(", ")
                        ),
                    });
                }

                let mut rollback_backup = None;
                if let Some(ref plan) = url_patch {
                    let backup_root = match shared_backup {
                        Some(dir) => dir.to_path_buf(),
                        None => allocate_backup_dir(paths)?,
                    };
                    let _ = commit_json_plan(
                        plan,
                        &backup_root,
                        "codebuddy-mcp.json.pre-sibling-switch",
                        &mut rollback_backup,
                    )?;
                    cleanup_empty_dir(&backup_root);
                }

                let mut updated = shared.clone();
                updated.applied_peers = remaining_peers.clone();
                write_shared_stash(&mut stash, Some(updated))?;
                save_stash(paths, &stash)?;

                return Ok(ApplyResult {
                    target: self.variant.harness_target(),
                    dry_run: false,
                    changed: true,
                    diff_preview,
                    backup_path: rollback_backup,
                    needs_restart: false,
                    message: format!(
                        "Unenrolled {}; kept shared CodeBuddy MCP and permissions intact for sibling peer(s): {}.",
                        self.variant.display_name(),
                        remaining_peers.join(", ")
                    ),
                });
            }
        }

        // Last applied peer (or un-stashed cleanup): perform full lossless rollback of both files.
        let mcp_rb = prepare_json_object_rollback(
            &mcp_json_path,
            "mcp.json",
            &CODEBUDDY_MCP_KEY_PATH,
            prior_stash.as_ref().map(|s| &s.mcp_json),
        )?;
        let settings_rb = prepare_json_allowlist_rollback(
            &settings_path,
            "settings.json",
            &CODEBUDDY_PERMISSIONS_ARRAY_PATH,
            CODEBUDDY_FLOCK_MCP_PERMISSION_ENTRIES,
            prior_stash.as_ref().map(|s| &s.settings_json),
        )?;

        let any_changed = mcp_rb.changed || settings_rb.changed;
        if !any_changed && prior_stash.is_none() {
            return Ok(ApplyResult {
                target: self.variant.harness_target(),
                dry_run,
                changed: false,
                diff_preview: String::new(),
                backup_path: None,
                needs_restart: false,
                message: format!(
                    "{} Flock integration is not applied; nothing to roll back.",
                    self.variant.display_name()
                ),
            });
        }

        let diff_preview = join_non_empty_diffs(&[
            mcp_rb.diff_preview.clone(),
            settings_rb.diff_preview.clone(),
        ]);

        if dry_run {
            return Ok(ApplyResult {
                target: self.variant.harness_target(),
                dry_run: true,
                changed: any_changed || prior_stash.is_some(),
                diff_preview,
                backup_path: None,
                needs_restart: false,
                message: format!(
                    "Dry-run: would roll back Flock entries from {} and {}",
                    mcp_json_path.display(),
                    settings_path.display()
                ),
            });
        }

        let mut rollback_backup: Option<String> = None;
        if mcp_rb.changed || settings_rb.changed {
            let backup_root = match shared_backup {
                Some(dir) => dir.to_path_buf(),
                None => allocate_backup_dir(paths)?,
            };
            commit_json_rollback(
                &mcp_rb,
                &backup_root,
                "codebuddy-mcp.json.pre-rollback",
                &mut rollback_backup,
            )?;
            commit_json_rollback(
                &settings_rb,
                &backup_root,
                "codebuddy-settings.json.pre-rollback",
                &mut rollback_backup,
            )?;
            cleanup_empty_dir(&backup_root);
        }

        if prior_stash.is_some() {
            write_shared_stash(&mut stash, None)?;
            save_stash(paths, &stash)?;
        }

        Ok(ApplyResult {
            target: self.variant.harness_target(),
            dry_run: false,
            changed: any_changed || prior_stash.is_some(),
            diff_preview,
            backup_path: rollback_backup,
            needs_restart: false,
            message: format!(
                "Rolled back Flock integration from {} and {}.",
                mcp_json_path.display(),
                settings_path.display()
            ),
        })
    }

    fn doctor(&self, paths: &InstallerPaths) -> Result<Vec<DoctorCheck>> {
        let layout = CodeBuddyLayout::from_installer_paths(paths);
        let variant = self.variant;
        let peer_id = self.variant.peer_id();
        let mut checks = Vec::new();

        let include_system_dirs = paths.path_env.is_some();
        let bin_path = layout.find_cli_binary(
            variant,
            paths.path_env.as_deref(),
            &paths.extra_bin_dirs,
            include_system_dirs,
        );
        let app_bundle = layout.find_app_bundle(variant, None);
        let app_shell_exists = layout.has_app_shell_dir(variant);
        let installed = bin_path.is_some() || app_bundle.is_some() || app_shell_exists;

        let cli_cap = bin_path.as_deref().map(|bin| {
            let mut dirs = Vec::new();
            if let Some(ref p) = paths.path_env {
                dirs.extend(std::env::split_paths(p));
            }
            dirs.extend(paths.extra_bin_dirs.iter().cloned());
            if include_system_dirs {
                dirs.extend(layout.all_bin_search_dirs(variant));
            }
            probe_cli_capability_with_dirs(bin, &dirs)
        });

        let install_msg = if installed {
            let cap_note = match cli_cap {
                Some(CodeBuddyCliCapability::IdeWrapperWithCliFlag) => {
                    "headless --cli supported"
                }
                Some(CodeBuddyCliCapability::StandaloneDirectCli) => {
                    "standalone -p CLI supported"
                }
                Some(CodeBuddyCliCapability::UnsupportedIdeWrapper) => {
                    "legacy IDE wrapper lacks headless --cli (upgrade app or install standalone codebuddy/cbc)"
                }
                None => "cli not found",
            };
            format!(
                "{} detected (app={}, shell={}, bin={}, {})",
                self.variant.display_name(),
                app_bundle
                    .as_ref()
                    .map(|p| p.display().to_string())
                    .unwrap_or_else(|| "not-found".to_string()),
                layout.app_data_dir(variant).display(),
                bin_path
                    .as_ref()
                    .map(|p| p.display().to_string())
                    .unwrap_or_else(|| "not-found".to_string()),
                cap_note
            )
        } else {
            format!("{} not detected on this host", self.variant.display_name())
        };

        checks.push(DoctorCheck {
            name: format!("{peer_id}_install"),
            ok: true,
            message: install_msg,
            target: Some(peer_id.to_string()),
        });

        let current_token = read_auth_token(&paths.flock_home);
        let mcp_json_path = layout.mcp_json_path();
        let mcp_check = check_codebuddy_mcp_doctor(
            &mcp_json_path,
            peer_id,
            current_token.as_deref(),
            installed,
        );
        let mcp_has_entry = mcp_check.1;
        checks.push(mcp_check.0);

        let settings_path = layout.settings_path();
        let settings_check = check_codebuddy_settings_doctor(&settings_path, peer_id, installed);
        let settings_has_entries = settings_check.1;
        checks.push(settings_check.0);

        let stash = load_stash(paths)?;
        let shared_stash = read_shared_stash(&stash);
        let peer_stashed = shared_stash
            .as_ref()
            .is_some_and(|s| s.applied_peers.iter().any(|p| p == peer_id));
        let stash_consistent = !peer_stashed || (mcp_has_entry && settings_has_entries);
        checks.push(DoctorCheck {
            name: format!("{peer_id}_stash_consistency"),
            ok: stash_consistent,
            message: if stash_consistent {
                format!("{peer_id} shared stash matches mcp.json and settings.json")
            } else {
                format!(
                    "Shared CodeBuddy stash records {peer_id} as applied, but Flock entries are missing from mcp.json or settings.json"
                )
            },
            target: Some(peer_id.to_string()),
        });

        Ok(checks)
    }
}

// ============================================================================
// Sibling Coordination & URL Helpers
// ============================================================================

const fn mcp_peer_priority(variant: CodeBuddyVariant) -> u8 {
    match variant {
        CodeBuddyVariant::Cn => 0,
    }
}

fn normalize_legacy_codebuddy_variant(id: &str) -> Option<CodeBuddyVariant> {
    match id.trim() {
        "codebuddy_cn" | "codebuddy_cn_cli" => Some(CodeBuddyVariant::Cn),
        _ => None,
    }
}

fn choose_effective_mcp_peer(
    current: CodeBuddyVariant,
    prior_stash: Option<&CodeBuddySharedStash>,
) -> CodeBuddyVariant {
    let mut best = current;
    if let Some(shared) = prior_stash {
        for id in &shared.applied_peers {
            if let Some(peer) = normalize_legacy_codebuddy_variant(id)
                && mcp_peer_priority(peer) < mcp_peer_priority(best)
            {
                best = peer;
            }
        }
    }
    best
}

fn pick_preferred_sibling(peers: &[String]) -> Option<CodeBuddyVariant> {
    peers
        .iter()
        .filter_map(|id| normalize_legacy_codebuddy_variant(id))
        .min_by_key(|p| mcp_peer_priority(*p))
}

pub fn codebuddy_mcp_url(variant: CodeBuddyVariant, _: &str) -> String {
     format!("{}/mcp?peer={}", flock_base_url(), variant.peer_id())
 }

pub fn build_codebuddy_mcp_entry(mcp_url: &str) -> JsonValue {
    let mut map = Map::new();
    map.insert("type".to_string(), JsonValue::String("http".to_string()));
    map.insert("url".to_string(), JsonValue::String(mcp_url.to_string()));
    JsonValue::Object(map)
}

pub(crate) fn configured_mcp_entry(variant: CodeBuddyVariant, token: &str) -> JsonValue {
     let url = codebuddy_mcp_url(variant, token);
     let mut entry = build_codebuddy_mcp_entry(&url);
     if let JsonValue::Object(map) = &mut entry {
         let mut headers = Map::new();
        headers.insert(
            "Authorization".to_string(),
            JsonValue::String(format!("Bearer {token}")),
        );
        map.insert("headers".to_string(), JsonValue::Object(headers));
     }
     entry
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

// ============================================================================
// Inspection & Doctor Helpers
// ============================================================================

#[derive(Debug, Default)]
struct CodeBuddyMcpInspect {
    has_entry: bool,
    disabled: bool,
    type_valid: bool,
    peer_id: Option<String>,
    peer_is_codebuddy: bool,
    peer_is_codebuddy_or_legacy: bool,
    token_synced: bool,
}

/// Returns `true` when `path` (`~/.codebuddy/mcp.json`) already has an active, enabled,
/// token-synced `mcpServers.flock` entry so `codebuddy-ide-host-mcp-proxy` will load it.
pub(crate) fn is_shared_mcp_flock_active(path: &Path, expected_token: Option<&str>) -> bool {
    let inspect = inspect_codebuddy_mcp_config(path, expected_token);
    inspect.has_entry
        && !inspect.disabled
        && inspect.type_valid
        && inspect.peer_is_codebuddy_or_legacy
        && inspect.token_synced
}

fn inspect_codebuddy_mcp_config(path: &Path, expected_token: Option<&str>) -> CodeBuddyMcpInspect {
    let Ok(bytes) = fs::read(path) else {
        return CodeBuddyMcpInspect::default();
    };
    inspect_codebuddy_mcp_bytes(&bytes, expected_token)
}

fn inspect_codebuddy_mcp_bytes(bytes: &[u8], expected_token: Option<&str>) -> CodeBuddyMcpInspect {
    let Ok(val) = serde_json::from_slice::<JsonValue>(bytes) else {
        return CodeBuddyMcpInspect::default();
    };
    let Some(entry) = json_get_key_path(&val, &CODEBUDDY_MCP_KEY_PATH) else {
        return CodeBuddyMcpInspect::default();
    };
    let Some(obj) = entry.as_object() else {
        return CodeBuddyMcpInspect {
            has_entry: true,
            ..Default::default()
        };
    };

    let disabled = obj
        .get("disabled")
        .and_then(JsonValue::as_bool)
        .unwrap_or(false);
    let type_valid = obj
        .get("type")
        .and_then(JsonValue::as_str)
        .is_some_and(|t| t == "http");
    let Some(url) = obj.get("url").and_then(JsonValue::as_str) else {
        return CodeBuddyMcpInspect {
            has_entry: true,
            disabled,
            type_valid,
            ..Default::default()
        };
    };

    let peer_param = url
        .contains("/mcp")
        .then(|| extract_query_param(url, "peer"))
        .flatten();
    let peer_is_codebuddy = peer_param
        .as_deref()
        .is_some_and(|p| CodeBuddyVariant::from_peer_id(p).is_some());
    let peer_is_codebuddy_or_legacy = peer_param
        .as_deref()
        .is_some_and(|p| normalize_legacy_codebuddy_variant(p).is_some());
    let token_synced = match expected_token {
        Some(expected) => match extract_bearer_header_token(obj) {
             Some(value) => value == expected,
             None => extract_query_param(url, "token").is_some_and(|tok| tok == expected),
         },
        None => false,
    };

    CodeBuddyMcpInspect {
        has_entry: true,
        disabled,
        type_valid,
        peer_id: peer_param,
        peer_is_codebuddy,
        peer_is_codebuddy_or_legacy,
        token_synced,
    }
}

fn inspect_codebuddy_settings_permissions(path: &Path) -> bool {
    let Ok(bytes) = fs::read(path) else {
        return false;
    };
    json_array_contains_all(
        &bytes,
        &CODEBUDDY_PERMISSIONS_ARRAY_PATH,
        CODEBUDDY_FLOCK_MCP_PERMISSION_ENTRIES,
    )
}

fn check_codebuddy_mcp_doctor(
    path: &Path,
    peer_id: &str,
    expected_token: Option<&str>,
    installed: bool,
) -> (DoctorCheck, bool) {
    if !path.is_file() {
        return (
            DoctorCheck {
                name: format!("{peer_id}_mcp_json"),
                ok: !installed,
                message: format!(
                    "CodeBuddy mcp.json not found at {} (run `flock apply {peer_id}`)",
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
                name: format!("{peer_id}_mcp_json"),
                ok: false,
                message: format!("Failed to read {}", path.display()),
                target: Some(peer_id.to_string()),
            },
            false,
        );
    };

    let zi_ok = build_unpatched_json_bytes(&bytes, &CODEBUDDY_MCP_KEY_PATH, false).is_ok();
    let inspect = inspect_codebuddy_mcp_bytes(&bytes, expected_token);
    let ok = zi_ok
        && inspect.has_entry
        && !inspect.disabled
        && inspect.type_valid
        && inspect.peer_is_codebuddy
        && inspect.token_synced;

    let msg = if ok {
        format!(
            "mcpServers.flock registered with valid http URL and synced auth token in {}",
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
    } else if inspect.disabled {
        format!(
            "mcpServers.flock is disabled in {} (remove \"disabled\": true or re-apply)",
            path.display()
        )
    } else if !inspect.type_valid || !inspect.peer_is_codebuddy {
        format!(
            "mcpServers.flock has invalid type/url (expected type=http & CodeBuddy peer) in {}",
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
            name: format!("{peer_id}_mcp_json"),
            ok,
            message: msg,
            target: Some(peer_id.to_string()),
        },
        inspect.has_entry,
    )
}

fn check_codebuddy_settings_doctor(
    path: &Path,
    peer_id: &str,
    installed: bool,
) -> (DoctorCheck, bool) {
    if !path.is_file() {
        return (
            DoctorCheck {
                name: format!("{peer_id}_settings_permissions"),
                ok: !installed,
                message: format!(
                    "CodeBuddy settings.json not found at {} (run `flock apply {peer_id}`)",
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
                name: format!("{peer_id}_settings_permissions"),
                ok: false,
                message: format!("Failed to read {}", path.display()),
                target: Some(peer_id.to_string()),
            },
            false,
        );
    };

    let zi_ok = build_unpatched_json_allowlist_bytes(
        &bytes,
        &CODEBUDDY_PERMISSIONS_ARRAY_PATH,
        CODEBUDDY_FLOCK_MCP_PERMISSION_ENTRIES,
        false,
        false,
    )
    .is_ok();
    let has_all = json_array_contains_all(
        &bytes,
        &CODEBUDDY_PERMISSIONS_ARRAY_PATH,
        CODEBUDDY_FLOCK_MCP_PERMISSION_ENTRIES,
    );
    let has_any = json_array_contains_any(
        &bytes,
        &CODEBUDDY_PERMISSIONS_ARRAY_PATH,
        CODEBUDDY_FLOCK_MCP_PERMISSION_ENTRIES,
    );
    let ok = zi_ok && has_all;

    let msg = if ok {
        format!(
            "permissions_allowed=true (all {} mcp__flock__* tools pre-authorized, env/language/plugins untouched) in {}",
            CODEBUDDY_FLOCK_MCP_PERMISSION_ENTRIES.len(),
            path.display()
        )
    } else if !zi_ok {
        format!(
            "Invalid JSON or allowlist zero-interference check failed in {}",
            path.display()
        )
    } else {
        format!(
            "permissions_drift=true (missing one or more of {} mcp__flock__* entries) in {} (run `flock apply {peer_id}`)",
            CODEBUDDY_FLOCK_MCP_PERMISSION_ENTRIES.len(),
            path.display()
        )
    };

    (
        DoctorCheck {
            name: format!("{peer_id}_settings_permissions"),
            ok,
            message: msg,
            target: Some(peer_id.to_string()),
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
/// `original_bytes` and `proposed_bytes`, and asserts strict JSON tree + key-order equality
/// on every other key (`env`, `language`, `enabledPlugins`, `enableModelOptimization`,
/// `http.proxySupport`, etc.), value, and user array entry.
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

/// Produces proposed JSON settings bytes with `managed_entries` appended to `array_path`,
/// preserving all unrelated keys (`env`, `language`, `enabledPlugins`, `enableModelOptimization`,
/// `http.proxySupport`, etc.) and key ordering, validated through
/// [`verify_json_allowlist_zero_interference`].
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
                "JSON settings key `{}` exists but is not an array; refusing to overwrite",
                array_path.join(".")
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

/// Strips ONLY `managed_entries` from the JSON array at `array_path` for rollback,
/// returning `(restored_bytes, is_empty_object)`.
pub fn build_unpatched_json_allowlist_bytes(
    current_bytes: &[u8],
    array_path: &[&str],
    managed_entries: &[&str],
    prune_empty_array: bool,
    prune_empty_parents: bool,
) -> Result<(Vec<u8>, bool)> {
    if array_path.is_empty() {
        return Err(FlockError::InvalidRequest(
            "array_path must not be empty".to_string(),
        ));
    }

    let mut val = parse_json_object(current_bytes, "current JSON settings")?;
    if !json_array_contains_any(current_bytes, array_path, managed_entries) {
        let is_empty = val.as_object().is_some_and(|m| m.is_empty());
        return Ok((current_bytes.to_vec(), is_empty));
    }

    let mut prune_parents = vec![prune_empty_parents; array_path.len()];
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
// Stash & Process Helpers
// ============================================================================

fn read_shared_stash(stash: &StashState) -> Option<CodeBuddySharedStash> {
    let mut parsed = stash
        .adapters
        .get(CODEBUDDY_SHARED_STASH_KEY)
        .and_then(|v| serde_json::from_value::<CodeBuddySharedStash>(v.clone()).ok())?;
    let mut normalized = Vec::with_capacity(parsed.applied_peers.len());
    for raw in &parsed.applied_peers {
        let mapped = normalize_legacy_codebuddy_variant(raw)
            .map(|v| v.peer_id().to_string())
            .unwrap_or_else(|| raw.clone());
        if !normalized.contains(&mapped) {
            normalized.push(mapped);
        }
    }
    parsed.applied_peers = normalized;
    Some(parsed)
}

fn write_shared_stash(stash: &mut StashState, val: Option<CodeBuddySharedStash>) -> Result<()> {
    match val {
        Some(v) => {
            stash
                .adapters
                .insert(CODEBUDDY_SHARED_STASH_KEY.to_string(), serde_json::to_value(v)?);
        }
        None => {
            stash.adapters.remove(CODEBUDDY_SHARED_STASH_KEY);
        }
    }
    Ok(())
}

fn extract_query_param(url: &str, key: &str) -> Option<String> {
    let (_, query) = url.split_once('?')?;
    for pair in query.split('&') {
        let (k, v) = pair.split_once('=')?;
        if k == key {
            return Some(v.to_string());
        }
    }
    None
}

/// Classifies running OS processes (`(tty, args)`) into `(gui_running, cli_running)`
/// for the specified CodeBuddy variant (`Cn` vs `International`).
///
/// `CodeBuddy CN.app` / `CodeBuddy.app` GUI and Electron/extensionHost processes classify as
/// `(true, false)`; only standalone `--cli` or `codebuddy -p` / `cbc` CLI processes classify
/// as `cli_running = true`.
pub fn classify_codebuddy_processes(
    entries: &[(String, String)],
    variant: CodeBuddyVariant,
) -> (bool, bool) {
    let mut gui = false;
    let mut cli = false;
    for (tty, args) in entries {
        let lower = args.to_ascii_lowercase();
        if lower.contains("flock")
            || lower.contains("workbuddy")
            || lower.contains("crashpad_handler")
        {
            continue;
        }
        let matches_cn = lower.contains("codebuddy cn.app")
            || lower.contains("codebuddy_cn")
            || lower.contains("codebuddy-cn")
            || lower.contains("codebuddy cn.exe")
            || lower.contains("codebuddy cn helper")
            || has_cli_token(&lower, "buddycn");
        let matches_variant = match variant {
            CodeBuddyVariant::Cn => matches_cn,
        };
        if !matches_variant {
            continue;
        }

        let has_cli_flag = has_flag_token(&lower, "--cli");
        let has_print_flag = has_flag_token(&lower, "-p") || has_flag_token(&lower, "--print");
        let is_electron_or_helper = lower.contains("--type=")
            || lower.contains("extensionhost")
            || lower.contains("extension-host")
            || lower.contains("--ms-enable-electron-run-as-node")
            || lower.contains(" helper")
            || lower.contains("--serve")
            || lower.contains("--prewarm")
            || lower.contains("codebuddy-ide-host-mcp-proxy");
        let is_gui_bundle = lower.contains("codebuddy cn.app")
            || lower.contains("codebuddy.app")
            || lower.contains("codebuddy cn.exe")
            || lower.contains(r"\programs\codebuddy\codebuddy.exe")
            || lower.contains(r"\codebuddy\codebuddy.exe")
            || lower.contains("/opt/codebuddy-cn/")
            || lower.contains("/opt/codebuddy/");

        if (is_gui_bundle || is_electron_or_helper) && !has_cli_flag {
            gui = true;
        } else if !is_electron_or_helper
            && (has_cli_flag
                || has_cli_token(&lower, "cbc")
                || (has_cli_token(&lower, "codebuddy")
                    && !is_gui_bundle
                    && (has_print_flag || !tty_is_detached(tty))))
        {
            cli = true;
        }
    }
    (gui, cli)
}

fn has_flag_token(lower_args: &str, flag: &str) -> bool {
    lower_args
        .split_whitespace()
        .any(|tok| tok.trim_matches(|c| c == '"' || c == '\'') == flag)
}

fn has_cli_token(lower_args: &str, name: &str) -> bool {
    lower_args.split_whitespace().any(|tok| {
        let clean = tok.trim_matches(|c| c == '"' || c == '\'');
        let file = clean.rsplit(['/', '\\']).next().unwrap_or("");
        let stem = file
            .strip_suffix(".exe")
            .or_else(|| file.strip_suffix(".cmd"))
            .or_else(|| file.strip_suffix(".bat"))
            .unwrap_or(file);
        stem == name
    })
}

fn tty_is_detached(tty: &str) -> bool {
    let t = tty.trim();
    t.is_empty() || t == "?" || t == "??"
}

fn snapshot_processes() -> Vec<(String, String)> {
    #[cfg(unix)]
    {
        let Ok(out) = std::process::Command::new("ps")
            .args(["-eo", "tty=,args="])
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
                let trimmed = line.trim_start();
                if trimmed.is_empty() {
                    return None;
                }
                let (tty, rest) = match trimmed.find(char::is_whitespace) {
                    Some(idx) => (&trimmed[..idx], trimmed[idx..].trim_start()),
                    None => (trimmed, ""),
                };
                (!rest.is_empty()).then(|| (tty.to_string(), rest.to_string()))
            })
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
                let image = &inner[..end];
                (!image.is_empty()).then(|| ("?".to_string(), image.to_string()))
            })
            .collect()
    }
    #[cfg(not(any(unix, windows)))]
    {
        Vec::new()
    }
}
