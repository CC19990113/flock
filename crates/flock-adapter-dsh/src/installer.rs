//! [`DshInstallerAdapter`] implementing [`flock_installer::HarnessInstallerAdapter`].
//!
//! Features:
//! - Hard Zero-Interference Redline path guards (`DshLayout::is_forbidden_path`).
//! - Pre-flight verification that `adapters/dsh-plugin-flock` has both `package.json` and
//!   compiled `lib/host.js` (with actionable `pnpm --dir adapters/dsh-plugin-flock build` hint).
//! - Clean symlink/junction lifecycle preserving and restoring any pre-Flock `prior_symlink_target`.
//! - Byte-exact fenced `cordis.patch.yml` patching with `verify_zero_interference`, semantic
//!   `flock_block_contains_plugin` verification, and atomic writes.
//! - Comprehensive `doctor` diagnostics including source build readiness, symlink target drift,
//!   fence integrity, semantic plugin check, and partial-install mismatch detection.

use crate::layout::{DSH_HARNESS_ID, DSH_PEER_ID, DSH_PLUGIN_NAME, DshLayout};
use flock_core::fs_util::{
    atomic_write_bytes, create_dir_link, is_link_or_junction, remove_dir_link,
};
use flock_core::{
    ApplyResult, DoctorCheck, FlockError, HarnessDetection, HarnessTarget, Result, now_unix_secs,
};
use flock_installer::guard::format_diff_preview;
use flock_installer::stash::{allocate_backup_dir, load_stash, save_stash};
use flock_installer::{
    DshDesktopStash, HarnessDescriptor, HarnessInstallerAdapter, HarnessIntegrationKind,
    InstallerPaths, StashState, build_patched_cordis_bytes, build_unpatched_cordis_bytes,
    canonical_flock_block, flock_block_contains_plugin, has_flock_block, strip_flock_block_bytes,
    verify_zero_interference,
};
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

/// Structured adapter stash payload persisted under `StashState.adapters["dsh_desktop"]`
/// and mirrored into legacy `StashState.dsh_desktop`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct DshAdapterStash {
    pub applied_at: i64,
    pub symlink_path: String,
    pub symlink_target: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prior_symlink_target: Option<String>,
    #[serde(default)]
    pub symlink_managed: Option<bool>,
    pub cordis_patch_path: String,
    pub cordis_existed: bool,
    pub cordis_had_trailing_newline: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub backup_dir: Option<String>,
}

/// Self-contained DeepSeek Harness Desktop installer adapter.
#[derive(Debug, Default, Clone, Copy)]
pub struct DshInstallerAdapter;

impl DshInstallerAdapter {
    pub const fn new() -> Self {
        Self
    }

    pub const fn harness_descriptor() -> HarnessDescriptor {
        HarnessDescriptor {
            id: DSH_HARNESS_ID,
            peer_id: DSH_PEER_ID,
            name: "DeepSeek Harness Desktop",
            target: HarnessTarget::DshDesktop,
            cli_binary: None,
            cli_binary_aliases: &[],
            supports_gui: true,
            supports_cli: false,
            integration: HarnessIntegrationKind::DshDesktopCordis,
        }
    }
}

fn ensure_writable_dsh_targets(
    layout: &DshLayout,
    link_path: &Path,
    cordis_path: &Path,
) -> Result<()> {
    if layout.is_forbidden_symlink_slot(link_path) {
        return Err(FlockError::PermissionDenied(format!(
            "Refusing to modify forbidden path: {}",
            link_path.display()
        )));
    }
    if layout.is_forbidden_path(cordis_path) {
        return Err(FlockError::PermissionDenied(format!(
            "Refusing to modify forbidden path: {}",
            cordis_path.display()
        )));
    }
    Ok(())
}

impl HarnessInstallerAdapter for DshInstallerAdapter {
    fn id(&self) -> &'static str {
        DSH_HARNESS_ID
    }

    fn descriptor(&self) -> HarnessDescriptor {
        Self::harness_descriptor()
    }

    fn detect(&self, paths: &InstallerPaths) -> Result<HarnessDetection> {
        let layout = DshLayout::from_installer_paths(paths);
        let desc = Self::harness_descriptor();

        let app_path = match paths.dsh_app.as_deref() {
            Some(override_p) => layout.find_app_bundle(Some(override_p)).or_else(|| {
                if paths.probe_processes {
                    layout.find_app_bundle(None)
                } else {
                    None
                }
            }),
            None if paths.probe_processes => layout.find_app_bundle(None),
            None => None,
        };
        let app_exists = app_path.is_some();

        let profile_dir = layout.profile_dir();
        let profile_exists = profile_dir.is_dir();
        let installed = profile_exists || app_exists;

        let link_path = layout.node_modules_link();
        let symlink_meta = fs::symlink_metadata(&link_path).ok();
        let is_link = symlink_meta.as_ref().is_some_and(is_link_or_junction);
        let symlink_resolves = is_link && link_path.exists();
        let symlink_has_pkg = symlink_resolves && link_path.join("package.json").is_file();
        let symlink_has_host = symlink_resolves && link_path.join("lib").join("host.js").is_file();
        let symlink_ok = symlink_has_pkg && symlink_has_host;

        let cordis_path = layout.cordis_patch_path();
        let cordis_ok = fs::read(&cordis_path)
            .map(|bytes| flock_block_contains_plugin(&bytes, DSH_PLUGIN_NAME))
            .unwrap_or(false);

        let applied = symlink_ok && cordis_ok;

        let running_gui = if paths.probe_processes {
            classify_dsh_processes(&snapshot_processes())
        } else {
            false
        };

        let details = format!(
            "profile_dir={} (exists={}), symlink_ok={} (pkg={}, host_js={}), cordis_patch_fenced={}, app_bundle={}",
            profile_dir.display(),
            profile_exists,
            symlink_ok,
            symlink_has_pkg,
            symlink_has_host,
            cordis_ok,
            app_exists
        );

        Ok(HarnessDetection {
            id: desc.id.to_string(),
            name: desc.name.to_string(),
            installed,
            applied,
            running: running_gui,
            running_gui,
            running_cli: false,
            supports_gui: true,
            supports_cli: false,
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
        let layout = DshLayout::from_installer_paths(paths);
        let src = paths.dsh_adapter_src()?;
        if !src.is_dir() || !src.join("package.json").is_file() {
            return Err(FlockError::NotFound(format!(
                "DSH adapter package.json not found at {}",
                src.display()
            )));
        }
        let host_js = src.join("lib").join("host.js");
        if !host_js.is_file() {
            return Err(FlockError::InvalidRequest(format!(
                "DSH adapter is not built (missing {}); run `pnpm --dir adapters/dsh-plugin-flock build` first",
                host_js.display()
            )));
        }

        let profile_dir = layout.profile_dir();
        if !profile_dir.is_dir() {
            return Err(FlockError::NotFound(format!(
                "DSH Desktop profile directory not found at {}",
                profile_dir.display()
            )));
        }

        let link_path = layout.node_modules_link();
        let cordis_path = layout.cordis_patch_path();
        ensure_writable_dsh_targets(&layout, &link_path, &cordis_path)?;

        let existing_link_meta = fs::symlink_metadata(&link_path).ok();
        if let Some(ref meta) = existing_link_meta
            && !is_link_or_junction(meta)
        {
            return Err(FlockError::InvalidRequest(format!(
                "refusing to replace non-symlink path at {}",
                link_path.display()
            )));
        }

        let symlink_matches = is_link_to(&link_path, &src);
        let cordis_existed = cordis_path.exists();
        let original_bytes = if cordis_existed {
            fs::read(&cordis_path)?
        } else {
            Vec::new()
        };

        let proposed_bytes = build_patched_cordis_bytes(&original_bytes)?;
        let cordis_changed = proposed_bytes != original_bytes;
        let symlink_changed = !symlink_matches;

        if !symlink_changed && !cordis_changed {
            let diff_preview = if dry_run {
                format!(
                    "# Applied symlink:\n{} -> {}\n\n# Applied block in {}:\n{}",
                    link_path.display(),
                    src.display(),
                    cordis_path.display(),
                    canonical_flock_block().trim_end()
                )
            } else {
                String::new()
            };
            return Ok(ApplyResult {
                target: HarnessTarget::DshDesktop,
                dry_run,
                changed: false,
                diff_preview,
                backup_path: None,
                needs_restart: false,
                message: "DSH Desktop Flock integration is already up to date.".to_string(),
            });
        }

        let mut diff_parts = Vec::new();
        if symlink_changed {
            diff_parts.push(format!(
                "--- /dev/null\n+++ {}\n+symlink -> {}",
                link_path.display(),
                src.display()
            ));
        }
        if cordis_changed {
            diff_parts.push(format_diff_preview(
                "cordis.patch.yml",
                &original_bytes,
                &proposed_bytes,
            ));
        }
        let diff_preview = diff_parts.join("\n");

        if dry_run {
            return Ok(ApplyResult {
                target: HarnessTarget::DshDesktop,
                dry_run: true,
                changed: true,
                diff_preview,
                backup_path: None,
                needs_restart: true,
                message: format!(
                    "Dry-run: would symlink {} and append flock-managed block to {}",
                    link_path.display(),
                    cordis_path.display()
                ),
            });
        }

        // Re-verify zero interference immediately before any write.
        verify_zero_interference(&original_bytes, &proposed_bytes)?;

        let mut stash = load_stash(paths)?;
        let prior_stash = read_adapter_stash(&stash);

        // Record any pre-existing symlink target BEFORE replacing the link.
        let captured_prior_symlink = if symlink_changed && existing_link_meta.is_some() {
            Some(read_link_target_string(&link_path).ok_or_else(|| {
                FlockError::InvalidRequest("cannot preserve prior DSH link target".into())
            })?)
        } else {
            None
        };

        let backup_root = match shared_backup {
            Some(dir) => dir.to_path_buf(),
            None => allocate_backup_dir(paths)?,
        };
        let mut this_apply_backup: Option<String> = None;
        if cordis_changed && cordis_existed {
            let cordis_backup = backup_root.join("cordis.patch.yml");
            atomic_write_bytes(&cordis_backup, &original_bytes, Some(&cordis_path), false)?;
            this_apply_backup = Some(backup_root.display().to_string());
        }

        if symlink_changed {
            if let Some(parent) = link_path.parent() {
                fs::create_dir_all(parent)?;
            }
            install_link(
                &src,
                &link_path,
                captured_prior_symlink.as_deref().map(Path::new),
            )?;
        }

        if cordis_changed {
            atomic_write_bytes(
                &cordis_path,
                &proposed_bytes,
                cordis_existed.then_some(cordis_path.as_path()),
                false,
            )?;
        }

        // Preserve original pre-Flock metadata (`cordis_existed`, `cordis_had_trailing_newline`,
        // `backup_dir`, and `prior_symlink_target`) across subsequent re-applies.
        let symlink_managed = symlink_changed
            || prior_stash
                .as_ref()
                .is_some_and(|prev| prev.symlink_managed.unwrap_or(true));
        let (orig_existed, orig_trailing_nl, recorded_backup, recorded_prior_symlink) =
            match prior_stash {
                Some(prev) => (
                    prev.cordis_existed,
                    prev.cordis_had_trailing_newline,
                    prev.backup_dir.or_else(|| this_apply_backup.clone()),
                    if prev.symlink_managed == Some(false) {
                        captured_prior_symlink
                    } else {
                        prev.prior_symlink_target
                    },
                ),
                None => (
                    cordis_existed,
                    original_bytes.is_empty() || original_bytes.ends_with(b"\n"),
                    this_apply_backup.clone(),
                    captured_prior_symlink,
                ),
            };

        let now = now_unix_secs();
        let adapter_stash = DshAdapterStash {
            applied_at: now,
            symlink_path: link_path.display().to_string(),
            symlink_target: src.display().to_string(),
            prior_symlink_target: recorded_prior_symlink,
            symlink_managed: Some(symlink_managed),
            cordis_patch_path: cordis_path.display().to_string(),
            cordis_existed: orig_existed,
            cordis_had_trailing_newline: orig_trailing_nl,
            backup_dir: recorded_backup.clone(),
        };
        stash.adapters.insert(
            DSH_HARNESS_ID.to_string(),
            serde_json::to_value(&adapter_stash)?,
        );
        // Mirror into legacy `stash.dsh_desktop` for backward compatibility.
        stash.dsh_desktop = Some(DshDesktopStash {
            applied_at: now,
            symlink_path: adapter_stash.symlink_path.clone(),
            symlink_target: adapter_stash.symlink_target.clone(),
            cordis_patch_path: adapter_stash.cordis_patch_path.clone(),
            cordis_existed: orig_existed,
            cordis_had_trailing_newline: orig_trailing_nl,
            backup_dir: recorded_backup,
        });
        save_stash(paths, &stash)?;
        cleanup_empty_dir(&backup_root);

        Ok(ApplyResult {
            target: HarnessTarget::DshDesktop,
            dry_run: false,
            changed: true,
            diff_preview,
            backup_path: this_apply_backup,
            needs_restart: true,
            message: format!(
                "Applied DSH Desktop Flock symlink and fenced block in {}. Restart DeepSeek Harness Desktop to load the plugin.",
                cordis_path.display()
            ),
        })
    }

    fn rollback(
        &self,
        paths: &InstallerPaths,
        dry_run: bool,
        shared_backup: Option<&Path>,
    ) -> Result<ApplyResult> {
        let layout = DshLayout::from_installer_paths(paths);
        let link_path = layout.node_modules_link();
        let cordis_path = layout.cordis_patch_path();
        ensure_writable_dsh_targets(&layout, &link_path, &cordis_path)?;

        let mut stash = load_stash(paths)?;
        let prior_stash = read_adapter_stash(&stash);

        let prior_symlink_target = prior_stash
            .as_ref()
            .and_then(|s| s.prior_symlink_target.as_deref())
            .filter(|s| !s.trim().is_empty())
            .map(PathBuf::from);
        let symlink_changed = owns_link(&link_path, prior_stash.as_ref());

        let current_bytes = if cordis_path.exists() {
            fs::read(&cordis_path)?
        } else {
            Vec::new()
        };
        let has_block = has_flock_block(&current_bytes);

        if !symlink_changed && !has_block && prior_stash.is_none() {
            return Ok(ApplyResult {
                target: HarnessTarget::DshDesktop,
                dry_run,
                changed: false,
                diff_preview: String::new(),
                backup_path: None,
                needs_restart: false,
                message: "DSH Desktop Flock integration is not applied; nothing to roll back."
                    .to_string(),
            });
        }

        let had_trailing_nl = prior_stash.as_ref().map(|s| s.cordis_had_trailing_newline);
        let restored_bytes = if has_block {
            build_unpatched_cordis_bytes(&current_bytes, had_trailing_nl)?
        } else {
            current_bytes.clone()
        };
        let cordis_changed = restored_bytes != current_bytes;

        let mut diff_parts = Vec::new();
        if symlink_changed {
            if let Some(ref prior_target) = prior_symlink_target {
                diff_parts.push(format!(
                    "--- {}\n+++ {}\n+symlink -> {}",
                    link_path.display(),
                    link_path.display(),
                    prior_target.display()
                ));
            } else {
                diff_parts.push(format!(
                    "--- {}\n+++ /dev/null\n-symlink",
                    link_path.display()
                ));
            }
        }
        if cordis_changed {
            diff_parts.push(format_diff_preview(
                "cordis.patch.yml",
                &current_bytes,
                &restored_bytes,
            ));
        }
        let diff_preview = diff_parts.join("\n");
        let changed = symlink_changed || cordis_changed || prior_stash.is_some();

        if dry_run {
            return Ok(ApplyResult {
                target: HarnessTarget::DshDesktop,
                dry_run: true,
                changed,
                diff_preview,
                backup_path: None,
                needs_restart: symlink_changed || cordis_changed,
                message: format!(
                    "Dry-run: would roll back DSH Desktop symlink and flock-managed block in {}",
                    cordis_path.display()
                ),
            });
        }

        let backup_root = match shared_backup {
            Some(dir) => dir.to_path_buf(),
            None => allocate_backup_dir(paths)?,
        };
        let mut backup_record = None;
        if cordis_changed && cordis_path.exists() {
            let cordis_backup = backup_root.join("cordis.patch.yml.pre-rollback");
            atomic_write_bytes(&cordis_backup, &current_bytes, Some(&cordis_path), false)?;
            backup_record = Some(backup_root.display().to_string());
        }

        if symlink_changed {
            if !owns_link(&link_path, prior_stash.as_ref()) {
                return Err(FlockError::InvalidRequest(
                    "DSH link changed during rollback".into(),
                ));
            }
            if let Some(ref prior_target) = prior_symlink_target {
                let current = prior_stash.as_ref().map(|s| Path::new(&s.symlink_target));
                install_link(prior_target, &link_path, current)?;
            } else {
                remove_dir_link(&link_path)?;
            }
        }

        if cordis_changed {
            let should_delete = prior_stash.as_ref().is_some_and(|s| !s.cordis_existed)
                && restored_bytes.is_empty();
            if should_delete {
                fs::remove_file(&cordis_path)?;
            } else {
                atomic_write_bytes(&cordis_path, &restored_bytes, Some(&cordis_path), false)?;
            }
        }

        stash.adapters.remove(DSH_HARNESS_ID);
        stash.dsh_desktop = None;
        save_stash(paths, &stash)?;
        cleanup_empty_dir(&backup_root);

        Ok(ApplyResult {
            target: HarnessTarget::DshDesktop,
            dry_run: false,
            changed,
            diff_preview,
            backup_path: backup_record,
            needs_restart: symlink_changed || cordis_changed,
            message: format!(
                "Rolled back DSH Desktop Flock integration at {}.",
                cordis_path.display()
            ),
        })
    }

    fn doctor(&self, paths: &InstallerPaths) -> Result<Vec<DoctorCheck>> {
        let layout = DshLayout::from_installer_paths(paths);
        let mut checks = Vec::new();

        // 1. Source adapter readiness (`package.json` + compiled `lib/host.js`)
        let expected_src = paths.dsh_adapter_src().ok();
        match expected_src.as_deref() {
            Some(src) => {
                let has_pkg = src.join("package.json").is_file();
                let has_host = src.join("lib").join("host.js").is_file();
                let (ok, msg) = if !src.is_dir() || !has_pkg {
                    (
                        false,
                        format!(
                            "DSH source adapter missing package.json at {}",
                            src.display()
                        ),
                    )
                } else if !has_host {
                    (
                        false,
                        format!(
                            "DSH source adapter at {} is not built (missing lib/host.js); run `pnpm --dir adapters/dsh-plugin-flock build`",
                            src.display()
                        ),
                    )
                } else {
                    (
                        true,
                        format!("DSH source adapter ready at {}", src.display()),
                    )
                };
                checks.push(DoctorCheck {
                    name: "dsh_source_adapter".to_string(),
                    ok,
                    message: msg,
                    target: Some(DSH_HARNESS_ID.to_string()),
                });
            }
            None => {
                checks.push(DoctorCheck {
                    name: "dsh_source_adapter".to_string(),
                    ok: false,
                    message: "DSH source adapter root could not be resolved (set FLOCK_REPO_ROOT)"
                        .to_string(),
                    target: Some(DSH_HARNESS_ID.to_string()),
                });
            }
        }

        // 2. Symlink health, target drift, and compiled `lib/host.js`
        let profile_dir = layout.profile_dir();
        let link_path = layout.node_modules_link();
        let mut symlink_present = false;

        if profile_dir.is_dir() {
            let link_meta = fs::symlink_metadata(&link_path).ok();
            let is_link = link_meta.as_ref().is_some_and(is_link_or_junction);
            let link_resolves = is_link && link_path.exists();
            let built_exists = link_resolves && link_path.join("lib").join("host.js").is_file();
            symlink_present = is_link;

            let (ok, msg) = if link_meta.is_none() {
                (
                    true,
                    format!("DSH symlink not applied at {}", link_path.display()),
                )
            } else if !is_link {
                (
                    false,
                    format!(
                        "{} exists but is not a symlink or junction; remove it and run `flock apply dsh`",
                        link_path.display()
                    ),
                )
            } else if !link_resolves {
                (
                    false,
                    format!(
                        "broken DSH symlink at {}; run `flock apply dsh`",
                        link_path.display()
                    ),
                )
            } else if !built_exists {
                (
                    false,
                    format!(
                        "DSH symlink at {} points to an unbuilt adapter (missing lib/host.js); run `pnpm --dir adapters/dsh-plugin-flock build`",
                        link_path.display()
                    ),
                )
            } else if let Some(ref src) = expected_src
                && !is_link_to(&link_path, src)
            {
                (
                    false,
                    format!(
                        "DSH symlink at {} drifted from expected source {}; run `flock apply dsh`",
                        link_path.display(),
                        src.display()
                    ),
                )
            } else {
                (
                    true,
                    format!(
                        "DSH symlink valid at {} (lib/host.js built=true)",
                        link_path.display()
                    ),
                )
            };
            checks.push(DoctorCheck {
                name: "dsh_symlink".to_string(),
                ok,
                message: msg,
                target: Some(DSH_HARNESS_ID.to_string()),
            });
        } else {
            checks.push(DoctorCheck {
                name: "dsh_symlink".to_string(),
                ok: true,
                message: format!(
                    "DSH Desktop profile not present at {}",
                    profile_dir.display()
                ),
                target: Some(DSH_HARNESS_ID.to_string()),
            });
        }

        // 3. `cordis.patch.yml` fence integrity + semantic `dsh-plugin-flock` check
        let cordis_path = layout.cordis_patch_path();
        let mut cordis_fenced = false;
        if cordis_path.is_file() {
            match fs::read(&cordis_path) {
                Ok(bytes) => match strip_flock_block_bytes(&bytes) {
                    Ok(_) => {
                        let has_fence = has_flock_block(&bytes);
                        let contains_plugin = flock_block_contains_plugin(&bytes, DSH_PLUGIN_NAME);
                        cordis_fenced = has_fence && contains_plugin;
                        if has_fence && !contains_plugin {
                            checks.push(DoctorCheck {
                                name: "dsh_cordis_patch".to_string(),
                                ok: false,
                                message: format!(
                                    "{} has a flock-managed fence but is missing `{DSH_PLUGIN_NAME}`; run `flock apply dsh`",
                                    cordis_path.display()
                                ),
                                target: Some(DSH_HARNESS_ID.to_string()),
                            });
                        } else {
                            checks.push(DoctorCheck {
                                name: "dsh_cordis_patch".to_string(),
                                ok: true,
                                message: format!(
                                    "{} fence integrity valid (flock_applied={})",
                                    cordis_path.display(),
                                    cordis_fenced
                                ),
                                target: Some(DSH_HARNESS_ID.to_string()),
                            });
                        }
                    }
                    Err(e) => {
                        checks.push(DoctorCheck {
                            name: "dsh_cordis_patch".to_string(),
                            ok: false,
                            message: format!(
                                "{} has malformed flock fence: {e}; repair or run `flock apply dsh`",
                                cordis_path.display()
                            ),
                            target: Some(DSH_HARNESS_ID.to_string()),
                        });
                    }
                },
                Err(e) => {
                    checks.push(DoctorCheck {
                        name: "dsh_cordis_patch".to_string(),
                        ok: false,
                        message: format!("failed to read {}: {e}", cordis_path.display()),
                        target: Some(DSH_HARNESS_ID.to_string()),
                    });
                }
            }
        } else {
            checks.push(DoctorCheck {
                name: "dsh_cordis_patch".to_string(),
                ok: true,
                message: format!("cordis.patch.yml not present at {}", cordis_path.display()),
                target: Some(DSH_HARNESS_ID.to_string()),
            });
        }

        // 4. Partial-install mismatch detection (`symlink_present != cordis_fenced`)
        if symlink_present != cordis_fenced {
            checks.push(DoctorCheck {
                name: "dsh_partial_install".to_string(),
                ok: false,
                message: format!(
                    "Partial DSH Desktop installation detected (symlink_present={symlink_present}, cordis_fenced={cordis_fenced}); run `flock apply dsh` to repair or `flock rollback dsh` to clean up"
                ),
                target: Some(DSH_HARNESS_ID.to_string()),
            });
        }

        Ok(checks)
    }
}

/// Classifies whether an active DeepSeek Harness Desktop GUI process is running.
///
/// Excludes background headless/daemon invocations passing `--no-open` and helper processes.
pub fn classify_dsh_processes(process_args: &[String]) -> bool {
    for args in process_args {
        let lower = args.to_ascii_lowercase();
        // Windows `tasklist` bare executable image name.
        if !args.contains('/') && !args.contains('\\') && lower == "deepseek harness.exe" {
            return true;
        }
        // Windows full command line path.
        if lower.contains("deepseek harness.exe") && !lower.contains("--no-open") {
            return true;
        }
        // macOS app bundle main executable (`--no-open` background profiles excluded).
        if args.contains("DeepSeek Harness.app/Contents/MacOS/DeepSeek Harness")
            && !args.contains("--no-open")
        {
            return true;
        }
    }
    false
}

fn read_adapter_stash(stash: &StashState) -> Option<DshAdapterStash> {
    if let Some(val) = stash.adapters.get(DSH_HARNESS_ID)
        && let Ok(parsed) = serde_json::from_value::<DshAdapterStash>(val.clone())
    {
        return Some(parsed);
    }
    stash.dsh_desktop.as_ref().map(|legacy| DshAdapterStash {
        applied_at: legacy.applied_at,
        symlink_path: legacy.symlink_path.clone(),
        symlink_target: legacy.symlink_target.clone(),
        prior_symlink_target: None,
        symlink_managed: None,
        cordis_patch_path: legacy.cordis_patch_path.clone(),
        cordis_existed: legacy.cordis_existed,
        cordis_had_trailing_newline: legacy.cordis_had_trailing_newline,
        backup_dir: legacy.backup_dir.clone(),
    })
}

fn read_link_target_string(link: &Path) -> Option<String> {
    let raw = fs::read_link(link).ok()?;
    #[cfg(windows)]
    let raw = strip_windows_verbatim_prefix(&raw);
    raw.to_str().map(str::to_owned)
}

fn owns_link(path: &Path, stash: Option<&DshAdapterStash>) -> bool {
    stash.is_some_and(|s| {
        s.symlink_managed.unwrap_or(true)
            && path == Path::new(&s.symlink_path)
            && read_link_target_string(path).is_some_and(|target| target == s.symlink_target)
    })
}

fn install_link(target: &Path, path: &Path, previous: Option<&Path>) -> Result<()> {
    let Some(previous) = previous else {
        create_dir_link(target, path)?;
        return Ok(());
    };
    if read_link_target_string(path).as_deref().map(Path::new) != Some(previous) {
        return Err(FlockError::InvalidRequest(
            "DSH link changed during replacement".into(),
        ));
    }
    #[cfg(unix)]
    {
        // Keep the old entry intact until the new (possibly dangling) link is ready.
        let temp = path.with_file_name(format!(".flock-link-{}", uuid::Uuid::new_v4()));
        std::os::unix::fs::symlink(target, &temp)?;
        if let Err(err) = fs::rename(&temp, path) {
            let _ = fs::remove_file(temp);
            return Err(err.into());
        }
    }
    #[cfg(not(unix))]
    {
        remove_dir_link(path)?;
        if let Err(err) = create_dir_link(target, path) {
            create_dir_link(previous, path)?;
            return Err(err.into());
        }
    }
    Ok(())
}

/// Checks whether `link` is a symlink or Windows directory junction resolving to `expected_target`.
///
/// Uses canonical path comparison with Windows `\\?\` verbatim prefix normalization so
/// `mklink /J` junctions compare cleanly against normal paths.
pub fn is_link_to(link: &Path, expected_target: &Path) -> bool {
    let Ok(meta) = fs::symlink_metadata(link) else {
        return false;
    };
    if !is_link_or_junction(&meta) {
        return false;
    }

    if let (Ok(link_canon), Ok(target_canon)) =
        (fs::canonicalize(link), fs::canonicalize(expected_target))
    {
        return normalize_canonical_for_cmp(&link_canon)
            == normalize_canonical_for_cmp(&target_canon);
    }

    if let Ok(raw_target) = fs::read_link(link) {
        let resolved = if raw_target.is_absolute() {
            raw_target
        } else if let Some(parent) = link.parent() {
            parent.join(raw_target)
        } else {
            raw_target
        };
        return normalize_canonical_for_cmp(&resolved)
            == normalize_canonical_for_cmp(expected_target);
    }

    false
}

fn strip_windows_verbatim_prefix(path: &Path) -> PathBuf {
    let s = path.to_string_lossy();
    if let Some(stripped) = s.strip_prefix(r"\\?\UNC\") {
        return PathBuf::from(format!(r"\\{stripped}"));
    }
    if let Some(stripped) = s.strip_prefix(r"\\?\") {
        return PathBuf::from(stripped);
    }
    path.to_path_buf()
}

fn normalize_canonical_for_cmp(path: &Path) -> String {
    let stripped = strip_windows_verbatim_prefix(path);
    let mut s = stripped.to_string_lossy().replace('\\', "/");
    while s.len() > 1 && s.ends_with('/') {
        s.pop();
    }
    if cfg!(any(windows, target_os = "macos")) {
        s.to_ascii_lowercase()
    } else {
        s
    }
}

fn cleanup_empty_dir(dir: &Path) {
    if let Ok(mut it) = fs::read_dir(dir)
        && it.next().is_none()
    {
        let _ = fs::remove_dir(dir);
    }
}

fn snapshot_processes() -> Vec<String> {
    #[cfg(unix)]
    {
        let Ok(out) = Command::new("ps").args(["-eo", "args="]).output() else {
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
        let Ok(out) = Command::new("tasklist")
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

#[cfg(all(test, unix))]
mod link_tests {
    use super::*;

    #[test]
    fn prior_dangling_link_keeps_literal_relative_target() {
        let dir = tempfile::tempdir().unwrap();
        let link = dir.path().join("plugin");
        std::os::unix::fs::symlink("../missing", &link).unwrap();
        assert_eq!(
            read_link_target_string(&link).as_deref(),
            Some("../missing")
        );
    }

    #[test]
    fn rollback_only_owns_unchanged_installed_link() {
        let dir = tempfile::tempdir().unwrap();
        let link = dir.path().join("plugin");
        let mut record = DshAdapterStash {
            applied_at: 0,
            symlink_path: link.display().to_string(),
            symlink_target: "installed".into(),
            symlink_managed: Some(false),
            prior_symlink_target: None,
            cordis_patch_path: String::new(),
            cordis_existed: false,
            cordis_had_trailing_newline: false,
            backup_dir: None,
        };
        std::os::unix::fs::symlink("installed", &link).unwrap();
        assert!(!owns_link(&link, None));
        assert!(!owns_link(&link, Some(&record)));
        record.symlink_managed = Some(true);
        assert!(owns_link(&link, Some(&record)));
        install_link(Path::new("../user"), &link, Some(Path::new("installed"))).unwrap();
        assert!(!owns_link(&link, Some(&record)));
        assert!(install_link(Path::new("bad\0target"), &link, Some(Path::new("../user"))).is_err());
        assert_eq!(fs::read_link(&link).unwrap(), Path::new("../user"));
    }
}
