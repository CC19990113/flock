use crate::detect::detect_with_paths;
use crate::guard::{
    build_patched_cordis_bytes, build_unpatched_cordis_bytes, canonical_flock_block,
    format_diff_preview, format_dir_preview_lines, has_flock_block, verify_zero_interference,
};
use crate::paths::InstallerPaths;
use crate::registry::{HARNESS_REGISTRY, HarnessDescriptor, HarnessIntegrationKind};
use crate::stash::{
    AntigravityStash, DshDesktopStash, allocate_backup_dir, atomic_write_bytes, load_stash,
    save_stash,
};
use flock_core::paths::{load_or_create_auth_token, now_unix_secs, read_auth_token};
use flock_core::{ApplyResult, FlockError, HarnessTarget, Result};
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

/// Applies Flock harness integrations for `target`.
/// When `dry_run` is true, computes and returns the diff preview without mutating disk.
pub fn apply_with_paths(
    paths: &InstallerPaths,
    target: HarnessTarget,
    dry_run: bool,
) -> Result<ApplyResult> {
    if target == HarnessTarget::All {
        return apply_all(paths, dry_run);
    }
    let desc = HarnessDescriptor::find_by_target(target).ok_or_else(|| {
        FlockError::InvalidRequest(format!("unsupported harness target: {target}"))
    })?;
    apply_descriptor(paths, desc, dry_run, None)
}

/// Rolls back Flock harness integrations for `target`, restoring exact pre-Flock state.
pub fn rollback_with_paths(
    paths: &InstallerPaths,
    target: HarnessTarget,
    dry_run: bool,
) -> Result<ApplyResult> {
    if target == HarnessTarget::All {
        return rollback_all(paths, dry_run);
    }
    let desc = HarnessDescriptor::find_by_target(target).ok_or_else(|| {
        FlockError::InvalidRequest(format!("unsupported harness target: {target}"))
    })?;
    rollback_descriptor(paths, desc, dry_run, None)
}

pub(crate) fn apply_descriptor(
    paths: &InstallerPaths,
    desc: &HarnessDescriptor,
    dry_run: bool,
    shared_backup: Option<&Path>,
) -> Result<ApplyResult> {
    match desc.integration {
        HarnessIntegrationKind::AntigravityPlugin => {
            apply_antigravity(paths, dry_run, shared_backup)
        }
        HarnessIntegrationKind::DshDesktopCordis => {
            apply_dsh_desktop(paths, dry_run, shared_backup)
        }
        HarnessIntegrationKind::ExternalAdapter => Err(FlockError::InvalidRequest(format!(
            "harness `{}` requires its external installer adapter to be registered",
            desc.id
        ))),
    }
}

pub(crate) fn rollback_descriptor(
    paths: &InstallerPaths,
    desc: &HarnessDescriptor,
    dry_run: bool,
    shared_backup: Option<&Path>,
) -> Result<ApplyResult> {
    match desc.integration {
        HarnessIntegrationKind::AntigravityPlugin => {
            rollback_antigravity(paths, dry_run, shared_backup)
        }
        HarnessIntegrationKind::DshDesktopCordis => {
            rollback_dsh_desktop(paths, dry_run, shared_backup)
        }
        HarnessIntegrationKind::ExternalAdapter => Err(FlockError::InvalidRequest(format!(
            "harness `{}` requires its external installer adapter to be registered",
            desc.id
        ))),
    }
}

fn apply_all(paths: &InstallerPaths, dry_run: bool) -> Result<ApplyResult> {
    let detections = detect_with_paths(paths)?;

    let shared_backup = if dry_run {
        None
    } else {
        Some(allocate_backup_dir(paths)?)
    };

    let mut per_harness: Vec<(&'static str, Option<ApplyResult>)> =
        Vec::with_capacity(HARNESS_REGISTRY.len());

    for desc in HARNESS_REGISTRY {
        let installed = detections
            .iter()
            .find(|d| d.id == desc.id)
            .is_some_and(|d| d.installed);
        if installed {
            let res = apply_descriptor(paths, desc, dry_run, shared_backup.as_deref())?;
            per_harness.push((desc.id, Some(res)));
        } else {
            per_harness.push((desc.id, None));
        }
    }

    if let Some(ref dir) = shared_backup {
        cleanup_empty_dir(dir);
    }

    Ok(combine_results(
        HarnessTarget::All,
        dry_run,
        per_harness,
        "apply",
    ))
}

fn rollback_all(paths: &InstallerPaths, dry_run: bool) -> Result<ApplyResult> {
    let shared_backup = if dry_run {
        None
    } else {
        Some(allocate_backup_dir(paths)?)
    };

    let mut per_harness: Vec<(&'static str, Option<ApplyResult>)> =
        Vec::with_capacity(HARNESS_REGISTRY.len());

    for desc in HARNESS_REGISTRY {
        if desc.integration == HarnessIntegrationKind::ExternalAdapter {
            per_harness.push((desc.id, None));
            continue;
        }
        let res = rollback_descriptor(paths, desc, dry_run, shared_backup.as_deref())?;
        per_harness.push((desc.id, Some(res)));
    }

    if let Some(ref dir) = shared_backup {
        cleanup_empty_dir(dir);
    }

    Ok(combine_results(
        HarnessTarget::All,
        dry_run,
        per_harness,
        "rollback",
    ))
}

pub(crate) fn combine_results(
    target: HarnessTarget,
    dry_run: bool,
    results: Vec<(&'static str, Option<ApplyResult>)>,
    op: &str,
) -> ApplyResult {
    let mut diffs = Vec::new();
    let mut msgs = Vec::new();
    let mut changed = false;
    let mut needs_restart = false;
    let mut backup_path = None;

    for (id, res) in results {
        if let Some(r) = res {
            changed |= r.changed;
            needs_restart |= r.needs_restart;
            if backup_path.is_none() {
                backup_path = r.backup_path.clone();
            }
            if !r.diff_preview.is_empty() {
                diffs.push(r.diff_preview);
            }
            msgs.push(format!("{id}: {}", r.message));
        } else {
            msgs.push(format!("{id}: not detected, skipped {op}"));
        }
    }

    ApplyResult {
        target,
        dry_run,
        changed,
        diff_preview: diffs.join("\n"),
        backup_path,
        needs_restart,
        message: msgs.join("; "),
    }
}

fn apply_antigravity(
    paths: &InstallerPaths,
    dry_run: bool,
    shared_backup: Option<&Path>,
) -> Result<ApplyResult> {
    let src = paths.antigravity_adapter_src()?;
    if !src.is_dir() || !src.join("plugin.json").is_file() {
        return Err(FlockError::NotFound(format!(
            "Antigravity adapter source not found at {}",
            src.display()
        )));
    }

    let dest = paths.antigravity_plugin_dest();
    if let Ok(meta) = fs::symlink_metadata(&dest) {
        if crate::detect::is_link_or_junction(&meta) {
            return Err(FlockError::InvalidRequest(format!(
                "refusing to replace symlink or junction at {}",
                dest.display()
            )));
        }
        if !meta.is_dir() {
            return Err(FlockError::InvalidRequest(format!(
                "refusing to replace non-directory path at {}",
                dest.display()
            )));
        }
    }
    let mut src_files = collect_dir_files(&src)?;
    validate_sidecar_manifests(&src_files)?;
    let mcp_rel = PathBuf::from("mcp_config.json");
    if let Some(raw_mcp) = src_files.get(&mcp_rel).cloned() {
        let token = if dry_run {
            read_auth_token(&paths.flock_home)
                .unwrap_or_else(|| "<generated-on-apply>".to_string())
        } else {
            load_or_create_auth_token(&paths.flock_home)?
        };
        let is_stdio = serde_json::from_slice::<serde_json::Value>(&raw_mcp)
            .ok()
            .and_then(|v| {
                v.pointer("/mcpServers/flock/command")
                    .and_then(|c| c.as_str())
                    .map(|s| !s.trim().is_empty())
            })
            .unwrap_or(false);
        let prepared = if is_stdio {
            let mut val: serde_json::Value = serde_json::from_slice(&raw_mcp)?;
            if let Some(args) = val
                .pointer_mut("/mcpServers/flock/args")
                .and_then(|a| a.as_array_mut())
                && let Some(first) = args.first_mut()
                && first
                    .as_str()
                    .is_some_and(|s| s.trim().ends_with("flock-mcp-bridge.mjs"))
            {
                *first = serde_json::Value::String(
                    dest.join("scripts")
                        .join("flock-mcp-bridge.mjs")
                        .to_string_lossy()
                        .into_owned(),
                );
            }
            let mut out = serde_json::to_vec_pretty(&val)?;
            out.push(b'\n');
            out
        } else {
            inject_token_into_mcp_config(&raw_mcp, &token)?
        };
        src_files.insert(mcp_rel, prepared);
    }
    let dest_files = if dest.exists() {
        collect_dir_files(&dest)?
    } else {
        BTreeMap::new()
    };

    if src_files == dest_files {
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
                "Dry-run: would install Antigravity Flock plugin to {}",
                dest.display()
            ),
        });
    }

    let mut stash = load_stash(paths)?;
    let mut prior_backup_dir: Option<String> = None;
    let backup_root = match shared_backup {
        Some(dir) => dir.to_path_buf(),
        None => allocate_backup_dir(paths)?,
    };

    if dest.exists() {
        let agy_backup = backup_root.join("antigravity-flock");
        copy_dir_files(&dest_files, &agy_backup)?;
        prior_backup_dir = Some(agy_backup.display().to_string());
    }
    swap_plugin_dir_atomically(&dest, &src_files)?;

    let recorded_backup = stash
        .antigravity
        .as_ref()
        .and_then(|s| s.backup_dir.clone())
        .or(prior_backup_dir.clone());

    stash.antigravity = Some(AntigravityStash {
        applied_at: now_unix_secs(),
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
        backup_path: prior_backup_dir,
        needs_restart: false,
        message: format!(
            "Installed Antigravity Flock plugin into {} (config.json and mcp_config.json untouched).",
            dest.display()
        ),
    })
}

fn rollback_antigravity(
    paths: &InstallerPaths,
    dry_run: bool,
    shared_backup: Option<&Path>,
) -> Result<ApplyResult> {
    let dest = paths.antigravity_plugin_dest();
    let mut stash = load_stash(paths)?;

    let dest_meta = fs::symlink_metadata(&dest).ok();
    let dest_is_link = dest_meta
        .as_ref()
        .is_some_and(crate::detect::is_link_or_junction);
    if dest_meta.is_none() && stash.antigravity.is_none() {
        return Ok(ApplyResult {
            target: HarnessTarget::Antigravity,
            dry_run,
            changed: false,
            diff_preview: String::new(),
            backup_path: None,
            needs_restart: false,
            message: "Antigravity Flock plugin is not installed; nothing to roll back.".to_string(),
        });
    }

    let dest_files = if dest_is_link {
        BTreeMap::new()
    } else if dest.exists() {
        collect_dir_files(&dest)?
    } else {
        BTreeMap::new()
    };
    let diff_preview = if dest_is_link {
        format!("--- {}\n+++ /dev/null\n-symlink", dest.display())
    } else {
        build_dir_diff_preview(&dest, &dest_files, &BTreeMap::new())
    };

    if dry_run {
        return Ok(ApplyResult {
            target: HarnessTarget::Antigravity,
            dry_run: true,
            changed: true,
            diff_preview,
            backup_path: None,
            needs_restart: false,
            message: format!(
                "Dry-run: would remove Antigravity Flock plugin at {}",
                dest.display()
            ),
        });
    }

    let backup_root = match shared_backup {
        Some(dir) => dir.to_path_buf(),
        None => allocate_backup_dir(paths)?,
    };

    let mut rollback_backup = None;
    if dest_is_link {
        remove_symlink(&dest)?;
    } else if dest.exists() {
        let agy_backup = backup_root.join("antigravity-flock-rollback");
        copy_dir_files(&dest_files, &agy_backup)?;
        rollback_backup = Some(agy_backup.display().to_string());
        fs::remove_dir_all(&dest)?;
    }

    stash.antigravity = None;
    save_stash(paths, &stash)?;
    cleanup_empty_dir(&backup_root);

    Ok(ApplyResult {
        target: HarnessTarget::Antigravity,
        dry_run: false,
        changed: true,
        diff_preview,
        backup_path: rollback_backup,
        needs_restart: false,
        message: format!(
            "Removed Antigravity Flock plugin from {}.",
            dest.display()
        ),
    })
}

fn apply_dsh_desktop(
    paths: &InstallerPaths,
    dry_run: bool,
    shared_backup: Option<&Path>,
) -> Result<ApplyResult> {
    let src = paths.dsh_adapter_src()?;
    if !src.is_dir() {
        return Err(FlockError::NotFound(format!(
            "DSH adapter directory not found at {}",
            src.display()
        )));
    }

    let profile_dir = paths.dsh_profile_dir();
    if !profile_dir.is_dir() {
        return Err(FlockError::NotFound(format!(
            "DSH Desktop profile directory not found at {}",
            profile_dir.display()
        )));
    }

    let link_path = paths.dsh_node_modules_link();
    if let Ok(meta) = fs::symlink_metadata(&link_path)
        && !crate::detect::is_link_or_junction(&meta)
    {
        return Err(FlockError::InvalidRequest(format!(
            "refusing to replace non-symlink path at {}",
            link_path.display()
        )));
    }

    let symlink_matches = is_symlink_to(&link_path, &src);
    let cordis_path = paths.dsh_cordis_patch_path();
    if let Ok(meta) = fs::symlink_metadata(&cordis_path) {
        if crate::detect::is_link_or_junction(&meta) {
            return Err(FlockError::InvalidRequest(format!(
                "refusing to patch symlink or junction at {}",
                cordis_path.display()
            )));
        }
        if !meta.is_file() {
            return Err(FlockError::InvalidRequest(format!(
                "refusing to patch non-file path at {}",
                cordis_path.display()
            )));
        }
    }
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

    let backup_root = match shared_backup {
        Some(dir) => dir.to_path_buf(),
        None => allocate_backup_dir(paths)?,
    };
    let mut backup_record = None;
    if cordis_existed {
        let cordis_backup = backup_root.join("cordis.patch.yml");
        atomic_write_bytes(&cordis_backup, &original_bytes, Some(&cordis_path))?;
        backup_record = Some(backup_root.display().to_string());
    }

    if symlink_changed {
        if let Some(parent) = link_path.parent() {
            fs::create_dir_all(parent)?;
        }
        if fs::symlink_metadata(&link_path).is_ok() {
            remove_symlink(&link_path)?;
        }
        create_symlink(&src, &link_path)?;
    }

    if cordis_changed {
        atomic_write_bytes(
            &cordis_path,
            &proposed_bytes,
            cordis_existed.then_some(cordis_path.as_path()),
        )?;
    }

    let mut stash = load_stash(paths)?;
    let (orig_existed, orig_trailing_nl) = match &stash.dsh_desktop {
        Some(prev) => (prev.cordis_existed, prev.cordis_had_trailing_newline),
        None => (
            cordis_existed,
            original_bytes.is_empty() || original_bytes.ends_with(b"\n"),
        ),
    };
    stash.dsh_desktop = Some(DshDesktopStash {
        applied_at: now_unix_secs(),
        symlink_path: link_path.display().to_string(),
        symlink_target: src.display().to_string(),
        cordis_patch_path: cordis_path.display().to_string(),
        cordis_existed: orig_existed,
        cordis_had_trailing_newline: orig_trailing_nl,
        backup_dir: backup_record.clone(),
    });
    save_stash(paths, &stash)?;
    cleanup_empty_dir(&backup_root);

    Ok(ApplyResult {
        target: HarnessTarget::DshDesktop,
        dry_run: false,
        changed: true,
        diff_preview,
        backup_path: backup_record,
        needs_restart: true,
        message: format!(
            "Applied DSH Desktop Flock symlink and fenced block in {}. Restart DeepSeek Harness Desktop to load the plugin.",
            cordis_path.display()
        ),
    })
}

fn rollback_dsh_desktop(
    paths: &InstallerPaths,
    dry_run: bool,
    shared_backup: Option<&Path>,
) -> Result<ApplyResult> {
    let link_path = paths.dsh_node_modules_link();
    let cordis_path = paths.dsh_cordis_patch_path();
    let mut stash = load_stash(paths)?;

    let symlink_exists = fs::symlink_metadata(&link_path)
        .ok()
        .is_some_and(|m| crate::detect::is_link_or_junction(&m));

    let current_bytes = if cordis_path.exists() {
        fs::read(&cordis_path)?
    } else {
        Vec::new()
    };
    let has_block = has_flock_block(&current_bytes);

    if !symlink_exists && !has_block && stash.dsh_desktop.is_none() {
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

    let had_trailing_nl = stash
        .dsh_desktop
        .as_ref()
        .map(|s| s.cordis_had_trailing_newline);
    let restored_bytes = if has_block {
        build_unpatched_cordis_bytes(&current_bytes, had_trailing_nl)?
    } else {
        current_bytes.clone()
    };
    let cordis_changed = restored_bytes != current_bytes;

    let mut diff_parts = Vec::new();
    if symlink_exists {
        diff_parts.push(format!(
            "--- {}\n+++ /dev/null\n-symlink",
            link_path.display()
        ));
    }
    if cordis_changed {
        diff_parts.push(format_diff_preview(
            "cordis.patch.yml",
            &current_bytes,
            &restored_bytes,
        ));
    }
    let diff_preview = diff_parts.join("\n");

    if dry_run {
        return Ok(ApplyResult {
            target: HarnessTarget::DshDesktop,
            dry_run: true,
            changed: symlink_exists || cordis_changed,
            diff_preview,
            backup_path: None,
            needs_restart: symlink_exists || cordis_changed,
            message: format!(
                "Dry-run: would remove DSH Desktop symlink and flock-managed block from {}",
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
        atomic_write_bytes(&cordis_backup, &current_bytes, Some(&cordis_path))?;
        backup_record = Some(backup_root.display().to_string());
    }

    if symlink_exists {
        remove_symlink(&link_path)?;
    }

    if cordis_changed {
        let should_delete = stash
            .dsh_desktop
            .as_ref()
            .is_some_and(|s| !s.cordis_existed)
            && restored_bytes.is_empty();
        if should_delete {
            fs::remove_file(&cordis_path)?;
        } else {
            atomic_write_bytes(&cordis_path, &restored_bytes, Some(&cordis_path))?;
        }
    }

    stash.dsh_desktop = None;
    save_stash(paths, &stash)?;
    cleanup_empty_dir(&backup_root);

    Ok(ApplyResult {
        target: HarnessTarget::DshDesktop,
        dry_run: false,
        changed: symlink_exists || cordis_changed,
        diff_preview,
        backup_path: backup_record,
        needs_restart: symlink_exists || cordis_changed,
        message: format!(
            "Rolled back DSH Desktop Flock integration at {}.",
            cordis_path.display()
        ),
    })
}

fn inject_token_into_mcp_config(raw: &[u8], token: &str) -> Result<Vec<u8>> {
    let mut val: serde_json::Value = serde_json::from_slice(raw)?;
    if !val.is_object() {
        return Err(FlockError::InvalidRequest(
            "expected top-level JSON object in mcp_config.json".to_string(),
        ));
    }
    if let Some(url_val) = val.pointer_mut("/mcpServers/flock/url") {
        let base = url_val.as_str().ok_or_else(|| {
            FlockError::InvalidRequest(
                "expected string at /mcpServers/flock/url in mcp_config.json".to_string(),
            )
        })?;
        let new_url = if let Some(replaced) = fill_empty_token_param(base, token) {
            replaced
        } else if base.contains("token=") {
            base.to_string()
        } else if base.contains('?') {
            format!("{base}&token={token}")
        } else {
            format!("{base}?token={token}")
        };
        *url_val = serde_json::Value::String(new_url);
    }
    let mut out = serde_json::to_vec_pretty(&val)?;
    out.push(b'\n');
    Ok(out)
}

fn fill_empty_token_param(url: &str, token: &str) -> Option<String> {
    let (base, query) = url.split_once('?')?;
    let mut changed = false;
    let mut parts = Vec::new();
    for pair in query.split('&') {
        if let Some(val) = pair.strip_prefix("token=")
            && val.is_empty()
        {
            parts.push(format!("token={token}"));
            changed = true;
        } else {
            parts.push(pair.to_string());
        }
    }
    changed.then(|| format!("{base}?{}", parts.join("&")))
}

pub(crate) fn validate_sidecar_manifests(files: &BTreeMap<PathBuf, Vec<u8>>) -> Result<()> {
    for (rel, bytes) in files {
        let mut comps = rel.components();
        let (Some(first), Some(sidecar_name), Some(file_name), None) =
            (comps.next(), comps.next(), comps.next(), comps.next())
        else {
            continue;
        };
        if first.as_os_str() != "sidecars" || file_name.as_os_str() != "sidecar.json" {
            continue;
        }
        let sidecar_dir = Path::new("sidecars").join(sidecar_name.as_os_str());
        validate_one_sidecar_manifest(rel, bytes, |script_name| {
            let candidate = sidecar_dir.join(script_name);
            files.contains_key(&candidate)
        })?;
    }
    Ok(())
}

pub(crate) fn validate_sidecar_manifests_on_disk(plugin_dir: &Path) -> Result<usize> {
    let sidecars_root = plugin_dir.join("sidecars");
    if !sidecars_root.is_dir() {
        return Ok(0);
    }
    let canon_root = fs::canonicalize(&sidecars_root)?;
    let mut validated = 0usize;
    for entry in fs::read_dir(&sidecars_root)? {
        let entry = entry?;
        let sidecar_dir = entry.path();
        let meta = fs::symlink_metadata(&sidecar_dir)?;
        if crate::detect::is_link_or_junction(&meta) {
            return Err(FlockError::InvalidRequest(format!(
                "sidecar directory must not be a symlink or junction: {}",
                sidecar_dir.display()
            )));
        }
        if !meta.is_dir() {
            continue;
        }
        let manifest_path = sidecar_dir.join("sidecar.json");
        let manifest_meta = match fs::symlink_metadata(&manifest_path) {
            Ok(m) => m,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Err(e) => return Err(e.into()),
        };
        if crate::detect::is_link_or_junction(&manifest_meta) || !manifest_meta.is_file() {
            return Err(FlockError::InvalidRequest(format!(
                "sidecar manifest is not a regular file: {}",
                manifest_path.display()
            )));
        }
        let bytes = fs::read(&manifest_path)?;
        let canon_sidecar = fs::canonicalize(&sidecar_dir)?;
        if !canon_sidecar.starts_with(&canon_root) {
            return Err(FlockError::InvalidRequest(format!(
                "sidecar directory escapes plugin root: {}",
                sidecar_dir.display()
            )));
        }
        validate_one_sidecar_manifest(&manifest_path, &bytes, |script_name| {
            let script_path = sidecar_dir.join(script_name);
            let Ok(sm) = fs::symlink_metadata(&script_path) else {
                return false;
            };
            if crate::detect::is_link_or_junction(&sm) || !sm.is_file() {
                return false;
            }
            fs::canonicalize(&script_path)
                .ok()
                .is_some_and(|c| c.starts_with(&canon_sidecar))
        })?;
        validated += 1;
    }
    Ok(validated)
}

fn validate_one_sidecar_manifest(
    label: &Path,
    bytes: &[u8],
    script_exists: impl Fn(&str) -> bool,
) -> Result<()> {
    let val: serde_json::Value = serde_json::from_slice(bytes).map_err(|e| {
        FlockError::InvalidRequest(format!(
            "invalid sidecar manifest {}: {e}",
            label.display()
        ))
    })?;
    let obj = val.as_object().ok_or_else(|| {
        FlockError::InvalidRequest(format!(
            "sidecar manifest {} must be a JSON object",
            label.display()
        ))
    })?;
    let command = obj
        .get("command")
        .and_then(serde_json::Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            FlockError::InvalidRequest(format!(
                "sidecar manifest {} missing non-empty string `command`",
                label.display()
            ))
        })?;
    let _ = command;
    if let Some(args_val) = obj.get("args") {
        let args = args_val.as_array().ok_or_else(|| {
            FlockError::InvalidRequest(format!(
                "sidecar manifest {} field `args` must be an array of strings",
                label.display()
            ))
        })?;
        for arg in args {
            let s = arg.as_str().ok_or_else(|| {
                FlockError::InvalidRequest(format!(
                    "sidecar manifest {} contains non-string entry in `args`",
                    label.display()
                ))
            })?;
            if s.starts_with('-') {
                continue;
            }
            let lower = s.to_ascii_lowercase();
            let looks_like_script =
                lower.ends_with(".mjs") || lower.ends_with(".js") || lower.ends_with(".cjs");
            if !looks_like_script {
                continue;
            }
            let rel_script = s.strip_prefix("./").unwrap_or(s);
            let script_path = Path::new(rel_script);
            let has_parent_ref = script_path
                .components()
                .any(|c| matches!(c, std::path::Component::ParentDir));
            if script_path.is_absolute() || has_parent_ref || rel_script.contains('\\') {
                return Err(FlockError::InvalidRequest(format!(
                    "sidecar manifest {} script argument `{s}` escapes sidecar directory",
                    label.display()
                )));
            }
            if !script_exists(rel_script) {
                return Err(FlockError::InvalidRequest(format!(
                    "sidecar manifest {} references missing script `{s}`",
                    label.display()
                )));
            }
        }
    }
    Ok(())
}

fn swap_plugin_dir_atomically(dest: &Path, src_files: &BTreeMap<PathBuf, Vec<u8>>) -> Result<()> {
    let parent = dest.parent().ok_or_else(|| {
        FlockError::InvalidRequest(format!("destination has no parent: {}", dest.display()))
    })?;
    fs::create_dir_all(parent)?;
    let name = dest
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("flock");
    let pid = std::process::id();
    let ts = chrono::Utc::now().timestamp_nanos_opt().unwrap_or(0);
    let stage_dir = parent.join(format!(".{name}.flock-stage-{pid}-{ts}"));
    let old_dir = parent.join(format!(".{name}.flock-old-{pid}-{ts}"));

    if let Err(err) = copy_dir_files(src_files, &stage_dir) {
        let _ = fs::remove_dir_all(&stage_dir);
        return Err(err);
    }

    let had_old = dest.exists();
    if had_old && let Err(err) = fs::rename(dest, &old_dir) {
        let _ = fs::remove_dir_all(&stage_dir);
        return Err(err.into());
    }

    if let Err(err) = fs::rename(&stage_dir, dest) {
        if had_old {
            let _ = fs::rename(&old_dir, dest);
        }
        let _ = fs::remove_dir_all(&stage_dir);
        return Err(err.into());
    }

    if had_old {
        let _ = fs::remove_dir_all(&old_dir);
    }
    Ok(())
}

fn collect_dir_files(root: &Path) -> Result<BTreeMap<PathBuf, Vec<u8>>> {
    let mut map = BTreeMap::new();
    let canon_root = fs::canonicalize(root)?;
    let mut visited_dirs = std::collections::HashSet::new();
    visited_dirs.insert(canon_root.clone());
    collect_recursive(root, &canon_root, root, &mut visited_dirs, &mut map)?;
    Ok(map)
}

fn collect_recursive(
    base: &Path,
    canon_base: &Path,
    dir: &Path,
    visited_dirs: &mut std::collections::HashSet<PathBuf>,
    out: &mut BTreeMap<PathBuf, Vec<u8>>,
) -> Result<()> {
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let name = entry.file_name();
        let name_str = name.to_string_lossy();
        if name_str == ".DS_Store" || name_str == ".git" || name_str == "node_modules" {
            continue;
        }
        let path = entry.path();
        let sym_meta = fs::symlink_metadata(&path)?;
        if crate::detect::is_link_or_junction(&sym_meta) {
            let canon_target = fs::canonicalize(&path).map_err(|e| {
                FlockError::InvalidRequest(format!(
                    "broken symlink or junction inside plugin directory {}: {e}",
                    path.display()
                ))
            })?;
            if !canon_target.starts_with(canon_base) {
                return Err(FlockError::InvalidRequest(format!(
                    "refusing to follow symlink or junction escaping plugin directory: {}",
                    path.display()
                )));
            }
            if canon_target.is_dir() {
                if !visited_dirs.insert(canon_target) {
                    continue;
                }
                collect_recursive(base, canon_base, &path, visited_dirs, out)?;
            } else if canon_target.is_file() {
                let rel = path
                    .strip_prefix(base)
                    .map_err(|e| FlockError::Internal(e.to_string()))?
                    .to_path_buf();
                out.insert(rel, fs::read(&path)?);
            }
            continue;
        }
        if sym_meta.is_dir() {
            let canon_dir = fs::canonicalize(&path)?;
            if !canon_dir.starts_with(canon_base) {
                return Err(FlockError::InvalidRequest(format!(
                    "directory escapes plugin root: {}",
                    path.display()
                )));
            }
            if visited_dirs.insert(canon_dir) {
                collect_recursive(base, canon_base, &path, visited_dirs, out)?;
            }
        } else if sym_meta.is_file() {
            let rel = path
                .strip_prefix(base)
                .map_err(|e| FlockError::Internal(e.to_string()))?
                .to_path_buf();
            out.insert(rel, fs::read(&path)?);
        }
    }
    Ok(())
}

fn copy_dir_files(files: &BTreeMap<PathBuf, Vec<u8>>, dest: &Path) -> Result<()> {
    fs::create_dir_all(dest)?;
    for (rel, bytes) in files {
        let target = dest.join(rel);
        atomic_write_bytes(&target, bytes, None)?;
    }
    Ok(())
}

fn is_priority_plugin_file(rel: &Path) -> bool {
    matches!(
        rel.file_name().and_then(|n| n.to_str()),
        Some("mcp_config.json" | "hooks.json" | "plugin.json" | "AGENTS.md" | "SKILL.md")
    )
}

fn format_applied_dir_preview(dest_root: &Path, files: &BTreeMap<PathBuf, Vec<u8>>) -> String {
    let header = format!(
        "# Installed Antigravity Flock plugin in {} ({} files):",
        dest_root.display(),
        files.len()
    );
    let mut prioritized = Vec::new();
    let mut others = Vec::new();
    for (rel, bytes) in files {
        let line = format!("  {} ({} bytes)", dest_root.join(rel).display(), bytes.len());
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
    before: &BTreeMap<PathBuf, Vec<u8>>,
    after: &BTreeMap<PathBuf, Vec<u8>>,
) -> String {
    let mut prioritized = Vec::new();
    let mut others = Vec::new();
    for (rel, bytes) in after {
        let path_display = dest_root.join(rel).display().to_string();
        let line = match before.get(rel) {
            None => Some(format!("+ {path_display} ({} bytes)", bytes.len())),
            Some(old) if old != bytes => Some(format!(
                "~ {path_display} ({} -> {} bytes)",
                old.len(),
                bytes.len()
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
    for (rel, bytes) in before {
        if !after.contains_key(rel) {
            let path_display = dest_root.join(rel).display().to_string();
            let line = format!("- {path_display} ({} bytes)", bytes.len());
            if is_priority_plugin_file(rel) {
                prioritized.push(line);
            } else {
                others.push(line);
            }
        }
    }
    format_dir_preview_lines(None, prioritized, others)
}

fn is_symlink_to(link_path: &Path, expected_target: &Path) -> bool {
    let Ok(meta) = fs::symlink_metadata(link_path) else {
        return false;
    };
    if !crate::detect::is_link_or_junction(&meta) {
        return false;
    }
    if fs::read_link(link_path)
        .ok()
        .is_some_and(|raw| raw == expected_target)
    {
        return true;
    }
    match (fs::canonicalize(link_path), fs::canonicalize(expected_target)) {
        (Ok(a), Ok(b)) => a == b,
        _ => false,
    }
}

fn create_symlink(src: &Path, dst: &Path) -> Result<()> {
    flock_core::fs_util::create_dir_link(src, dst)
}

fn remove_symlink(path: &Path) -> std::io::Result<()> {
    flock_core::fs_util::remove_dir_link(path)
}

pub(crate) fn cleanup_empty_dir(dir: &Path) {
    if let Ok(mut entries) = fs::read_dir(dir)
        && entries.next().is_none()
    {
        let _ = fs::remove_dir(dir);
    }
}
