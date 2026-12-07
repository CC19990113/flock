use crate::detect::detect_with_paths;
use crate::guard::{
    CLAUDE_FLOCK_MCP_PERMISSION_ENTRIES, build_patched_cordis_bytes,
    build_patched_json_allowlist_bytes, build_patched_json_bytes, build_patched_toml_bytes,
    build_unpatched_cordis_bytes, build_unpatched_json_allowlist_bytes, build_unpatched_json_bytes,
    build_unpatched_toml_bytes, canonical_flock_block, format_diff_preview, has_flock_block,
    json_array_contains_any, json_get_key_path, json_has_key_path, toml_has_table_path,
    verify_json_allowlist_zero_interference, verify_json_zero_interference,
    verify_toml_zero_interference, verify_zero_interference,
};
use crate::paths::InstallerPaths;
use crate::registry::{HARNESS_REGISTRY, HarnessDescriptor, HarnessIntegrationKind};
use crate::stash::{
    AntigravityStash, CompanionSettingsStash, ConfigFileStash, DshDesktopStash,
    allocate_backup_dir, atomic_write_bytes, load_stash, save_stash,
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

fn apply_descriptor(
    paths: &InstallerPaths,
    desc: &HarnessDescriptor,
    dry_run: bool,
    shared_backup: Option<&Path>,
) -> Result<ApplyResult> {
    match desc.integration {
        HarnessIntegrationKind::AntigravityPlugin => apply_antigravity(paths, dry_run, shared_backup),
        HarnessIntegrationKind::DshDesktopCordis => apply_dsh_desktop(paths, dry_run, shared_backup),
        HarnessIntegrationKind::JsonMcpConfig { .. }
        | HarnessIntegrationKind::TomlMcpConfig { .. } => {
            apply_config_harness(paths, desc, dry_run, shared_backup)
        }
    }
}

fn rollback_descriptor(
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
        HarnessIntegrationKind::JsonMcpConfig { .. }
        | HarnessIntegrationKind::TomlMcpConfig { .. } => {
            rollback_config_harness(paths, desc, dry_run, shared_backup)
        }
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

fn combine_results(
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

struct ClaudeCompanionApplyPlan {
    settings_path: PathBuf,
    existed_before: bool,
    parent_existed_before: bool,
    array_existed_before: bool,
    original_bytes: Vec<u8>,
    proposed_bytes: Vec<u8>,
    changed: bool,
}

fn prepare_claude_companion_apply(paths: &InstallerPaths) -> Result<ClaudeCompanionApplyPlan> {
    let settings_path = paths.claude_settings_path();
    let existed_before = settings_path.is_file();
    let original_bytes = if existed_before {
        fs::read(&settings_path)?
    } else {
        Vec::new()
    };
    let parent_existed_before =
        existed_before && json_has_key_path(&original_bytes, &["permissions"]);
    let array_existed_before =
        existed_before && json_has_key_path(&original_bytes, &["permissions", "allow"]);
    let proposed_bytes = build_patched_json_allowlist_bytes(
        &original_bytes,
        &["permissions", "allow"],
        CLAUDE_FLOCK_MCP_PERMISSION_ENTRIES,
    )?;
    let changed = !(existed_before && proposed_bytes == original_bytes);
    Ok(ClaudeCompanionApplyPlan {
        settings_path,
        existed_before,
        parent_existed_before,
        array_existed_before,
        original_bytes,
        proposed_bytes,
        changed,
    })
}

fn join_non_empty_diffs(parts: &[String]) -> String {
    parts
        .iter()
        .filter(|s| !s.is_empty())
        .cloned()
        .collect::<Vec<_>>()
        .join("\n")
}

fn apply_config_harness(
    paths: &InstallerPaths,
    desc: &HarnessDescriptor,
    dry_run: bool,
    shared_backup: Option<&Path>,
) -> Result<ApplyResult> {
    let config_path = desc.config_path(paths).ok_or_else(|| {
        FlockError::Internal(format!("harness `{}` has no config_path", desc.id))
    })?;

    // Hard Zero-Interference Redline: never touch Antigravity's ~/.gemini/config/config.json.
    let forbidden_agy_config = paths.gemini_home.join("config").join("config.json");
    if config_path == forbidden_agy_config {
        return Err(FlockError::InvalidRequest(format!(
            "refusing to write forbidden Antigravity config path {}",
            config_path.display()
        )));
    }

    let existed_before = config_path.is_file();
    let original_bytes = if existed_before {
        fs::read(&config_path)?
    } else {
        Vec::new()
    };

    let token = if dry_run {
        read_auth_token(&paths.flock_home).unwrap_or_else(|| "<generated-on-apply>".to_string())
    } else {
        load_or_create_auth_token(&paths.flock_home)?
    };

    let (proposed_bytes, parent_existed_before) = match desc.integration {
        HarnessIntegrationKind::JsonMcpConfig { key_path, .. } => {
            let entry = desc.build_json_entry(&token).ok_or_else(|| {
                FlockError::Internal(format!("failed to build JSON entry for {}", desc.id))
            })?;
            let parent_existed = existed_before
                && key_path.len() >= 2
                && json_has_key_path(&original_bytes, &key_path[..key_path.len() - 1]);
            let proposed = build_patched_json_bytes(&original_bytes, key_path, entry)?;
            (proposed, parent_existed)
        }
        HarnessIntegrationKind::TomlMcpConfig { table_path, .. } => {
            let entries = desc.build_toml_entries(&token).ok_or_else(|| {
                FlockError::Internal(format!("failed to build TOML entries for {}", desc.id))
            })?;
            let parent_existed = existed_before
                && table_path.len() >= 2
                && toml_has_table_path(&original_bytes, &table_path[..table_path.len() - 1]);
            let proposed = build_patched_toml_bytes(&original_bytes, table_path, &entries)?;
            (proposed, parent_existed)
        }
        _ => {
            return Err(FlockError::Internal(format!(
                "apply_config_harness called for non-config harness {}",
                desc.id
            )));
        }
    };

    let config_changed = !(existed_before && proposed_bytes == original_bytes);
    let companion = if desc.target == HarnessTarget::ClaudeCode {
        Some(prepare_claude_companion_apply(paths)?)
    } else {
        None
    };
    let companion_changed = companion.as_ref().is_some_and(|c| c.changed);

    if !config_changed && !companion_changed {
        let diff_preview = if dry_run {
            format_applied_config_preview(
                desc,
                &config_path,
                &original_bytes,
                companion.as_ref(),
            )
        } else {
            String::new()
        };
        return Ok(ApplyResult {
            target: desc.target,
            dry_run,
            changed: false,
            diff_preview,
            backup_path: None,
            needs_restart: false,
            message: format!("{} Flock MCP config is already up to date.", desc.name),
        });
    }

    let label = config_path
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or(desc.id);
    let config_diff = if config_changed {
        format_diff_preview(label, &original_bytes, &proposed_bytes)
    } else {
        String::new()
    };
    let companion_diff = companion
        .as_ref()
        .filter(|c| c.changed)
        .map(|c| format_diff_preview("settings.json", &c.original_bytes, &c.proposed_bytes))
        .unwrap_or_default();
    let diff_preview = join_non_empty_diffs(&[config_diff, companion_diff]);

    if dry_run {
        let msg = match (&companion, config_changed, companion_changed) {
            (Some(c), true, true) => format!(
                "Dry-run: would register Flock MCP server in {} and allow mcp__flock__* tools in {}",
                config_path.display(),
                c.settings_path.display()
            ),
            (Some(c), false, true) => format!(
                "Dry-run: would allow mcp__flock__* tools in {}",
                c.settings_path.display()
            ),
            _ => format!(
                "Dry-run: would register Flock MCP server in {}",
                config_path.display()
            ),
        };
        return Ok(ApplyResult {
            target: desc.target,
            dry_run: true,
            changed: true,
            diff_preview,
            backup_path: None,
            needs_restart: false,
            message: msg,
        });
    }

    // Re-verify Zero-Interference immediately before any disk write.
    if config_changed {
        match desc.integration {
            HarnessIntegrationKind::JsonMcpConfig { key_path, .. } => {
                verify_json_zero_interference(&original_bytes, &proposed_bytes, key_path)?;
            }
            HarnessIntegrationKind::TomlMcpConfig { table_path, .. } => {
                verify_toml_zero_interference(&original_bytes, &proposed_bytes, table_path)?;
            }
            _ => {}
        }
    }
    if let Some(ref c) = companion
        && c.changed
    {
        verify_json_allowlist_zero_interference(
            &c.original_bytes,
            &c.proposed_bytes,
            &["permissions", "allow"],
            CLAUDE_FLOCK_MCP_PERMISSION_ENTRIES,
        )?;
    }

    let backup_root = match shared_backup {
        Some(dir) => dir.to_path_buf(),
        None => allocate_backup_dir(paths)?,
    };

    let mut current_backup_file: Option<String> = None;
    if config_changed {
        if existed_before {
            let backup_file = backup_root.join(format!("{}-{label}", desc.id));
            atomic_write_bytes(&backup_file, &original_bytes, Some(&config_path))?;
            current_backup_file = Some(backup_file.display().to_string());
        }
        atomic_write_bytes(
            &config_path,
            &proposed_bytes,
            existed_before.then_some(config_path.as_path()),
        )?;
    }

    let mut current_settings_backup_file: Option<String> = None;
    if let Some(ref c) = companion
        && c.changed
    {
        if c.existed_before {
            let backup_file = backup_root.join("claude-settings.json");
            atomic_write_bytes(&backup_file, &c.original_bytes, Some(&c.settings_path))?;
            current_settings_backup_file = Some(backup_file.display().to_string());
        }
        atomic_write_bytes(
            &c.settings_path,
            &c.proposed_bytes,
            c.existed_before.then_some(c.settings_path.as_path()),
        )?;
    }

    let mut stash = load_stash(paths)?;
    let prev = stash.config_harnesses.get(desc.id).cloned();
    let (orig_existed, orig_parent_existed, orig_backup_file) = match &prev {
        Some(p) => (
            p.existed_before,
            p.parent_key_existed_before,
            p.backup_file.clone().or(current_backup_file.clone()),
        ),
        None => (
            existed_before,
            parent_existed_before,
            current_backup_file.clone(),
        ),
    };

    let companion_stash = companion.map(|c| {
        if let Some(prev_c) = prev.as_ref().and_then(|p| p.companion_settings.as_ref()) {
            CompanionSettingsStash {
                settings_path: prev_c.settings_path.clone(),
                existed_before: prev_c.existed_before,
                parent_existed_before: prev_c.parent_existed_before,
                array_existed_before: prev_c.array_existed_before,
                backup_file: prev_c
                    .backup_file
                    .clone()
                    .or(current_settings_backup_file.clone()),
            }
        } else {
            CompanionSettingsStash {
                settings_path: c.settings_path.display().to_string(),
                existed_before: c.existed_before,
                parent_existed_before: c.parent_existed_before,
                array_existed_before: c.array_existed_before,
                backup_file: current_settings_backup_file.clone(),
            }
        }
    });

    stash.version = stash.version.max(2);
    stash.config_harnesses.insert(
        desc.id.to_string(),
        ConfigFileStash {
            applied_at: now_unix_secs(),
            harness_id: desc.id.to_string(),
            config_path: config_path.display().to_string(),
            existed_before: orig_existed,
            parent_key_existed_before: orig_parent_existed,
            backup_file: orig_backup_file,
            companion_settings: companion_stash,
        },
    );
    save_stash(paths, &stash)?;
    cleanup_empty_dir(&backup_root);

    let msg = match (config_changed, companion_changed) {
        (true, true) => format!(
            "Registered Flock MCP server for {} in {} and allowed mcp__flock__* tools in {}.",
            desc.name,
            config_path.display(),
            paths.claude_settings_path().display()
        ),
        (false, true) => format!(
            "Allowed mcp__flock__* tools for {} in {}.",
            desc.name,
            paths.claude_settings_path().display()
        ),
        _ => format!(
            "Registered Flock MCP server for {} in {}.",
            desc.name,
            config_path.display()
        ),
    };

    Ok(ApplyResult {
        target: desc.target,
        dry_run: false,
        changed: true,
        diff_preview,
        backup_path: current_backup_file.or(current_settings_backup_file),
        needs_restart: false,
        message: msg,
    })
}

enum RollbackPlan {
    DeleteFile,
    WriteBytes { bytes: Vec<u8>, restored_from_backup: bool },
}

fn plan_description(
    plan: &Option<RollbackPlan>,
    path: &Path,
    label: &str,
    current_bytes: &[u8],
    entry_label: &str,
) -> (bool, String, &'static str) {
    match plan {
        None => (false, String::new(), "no changes needed"),
        Some(RollbackPlan::DeleteFile) => (
            true,
            format!(
                "--- {}\n+++ /dev/null\n{}",
                path.display(),
                format_diff_preview(label, current_bytes, b"")
            ),
            "removed newly created config file",
        ),
        Some(RollbackPlan::WriteBytes {
            bytes,
            restored_from_backup,
        }) => {
            let changed = bytes != current_bytes;
            let diff = format_diff_preview(label, current_bytes, bytes);
            let msg = if *restored_from_backup {
                "restored byte-exact pre-Flock backup"
            } else if entry_label == "allowlist" {
                "removed Flock mcp__flock__* allow entries while preserving user settings"
            } else {
                "removed Flock MCP entry while preserving post-apply user edits"
            };
            (changed, diff, msg)
        }
    }
}

fn execute_rollback_plan(
    plan: &Option<RollbackPlan>,
    path: &Path,
    current_bytes: &[u8],
) -> Result<()> {
    match plan {
        None => Ok(()),
        Some(RollbackPlan::DeleteFile) => {
            if path.exists() {
                fs::remove_file(path)?;
            }
            Ok(())
        }
        Some(RollbackPlan::WriteBytes { bytes, .. }) => {
            if bytes != current_bytes {
                atomic_write_bytes(path, bytes, Some(path))?;
            }
            Ok(())
        }
    }
}

fn plan_claude_companion_rollback(
    paths: &InstallerPaths,
    companion_stashed: Option<&CompanionSettingsStash>,
) -> Result<(PathBuf, bool, Vec<u8>, Option<RollbackPlan>)> {
    let settings_path = companion_stashed
        .map(|c| PathBuf::from(&c.settings_path))
        .unwrap_or_else(|| paths.claude_settings_path());
    let settings_exists = settings_path.is_file();
    let current_bytes = if settings_exists {
        fs::read(&settings_path)?
    } else {
        Vec::new()
    };
    let has_entries = settings_exists
        && json_array_contains_any(
            &current_bytes,
            &["permissions", "allow"],
            CLAUDE_FLOCK_MCP_PERMISSION_ENTRIES,
        );
    if !settings_exists || !has_entries {
        return Ok((settings_path, settings_exists, current_bytes, None));
    }

    let prune_empty_array = companion_stashed
        .map(|c| !c.array_existed_before)
        .unwrap_or(true);
    let prune_empty_parent = companion_stashed
        .map(|c| !c.parent_existed_before)
        .unwrap_or(true);
    let (stripped_bytes, stripped_is_empty) = build_unpatched_json_allowlist_bytes(
        &current_bytes,
        &["permissions", "allow"],
        CLAUDE_FLOCK_MCP_PERMISSION_ENTRIES,
        prune_empty_array,
        prune_empty_parent,
    )?;

    let plan = if companion_stashed.is_some_and(|c| !c.existed_before) && stripped_is_empty {
        Some(RollbackPlan::DeleteFile)
    } else if let Some(c) = companion_stashed
        && c.existed_before
        && let Some(ref backup_path_str) = c.backup_file
        && let Ok(backup_bytes) = fs::read(backup_path_str)
        && verify_json_allowlist_zero_interference(
            &backup_bytes,
            &current_bytes,
            &["permissions", "allow"],
            CLAUDE_FLOCK_MCP_PERMISSION_ENTRIES,
        )
        .is_ok()
    {
        Some(RollbackPlan::WriteBytes {
            bytes: backup_bytes,
            restored_from_backup: true,
        })
    } else {
        Some(RollbackPlan::WriteBytes {
            bytes: stripped_bytes,
            restored_from_backup: false,
        })
    };

    Ok((settings_path, settings_exists, current_bytes, plan))
}

fn rollback_config_harness(
    paths: &InstallerPaths,
    desc: &HarnessDescriptor,
    dry_run: bool,
    shared_backup: Option<&Path>,
) -> Result<ApplyResult> {
    let mut stash = load_stash(paths)?;
    let stashed = stash.config_harnesses.get(desc.id).cloned();

    let config_path = stashed
        .as_ref()
        .map(|s| PathBuf::from(&s.config_path))
        .or_else(|| desc.config_path(paths))
        .ok_or_else(|| {
            FlockError::Internal(format!("harness `{}` has no config_path", desc.id))
        })?;

    let file_exists = config_path.is_file();
    let current_bytes = if file_exists {
        fs::read(&config_path)?
    } else {
        Vec::new()
    };

    let has_entry = file_exists
        && match desc.integration {
            HarnessIntegrationKind::JsonMcpConfig { key_path, .. } => {
                json_has_key_path(&current_bytes, key_path)
            }
            HarnessIntegrationKind::TomlMcpConfig { table_path, .. } => {
                toml_has_table_path(&current_bytes, table_path)
            }
            _ => false,
        };

    let companion = if desc.target == HarnessTarget::ClaudeCode {
        Some(plan_claude_companion_rollback(
            paths,
            stashed.as_ref().and_then(|s| s.companion_settings.as_ref()),
        )?)
    } else {
        None
    };
    let companion_has_plan = companion.as_ref().is_some_and(|(_, _, _, p)| p.is_some());

    if !has_entry && !companion_has_plan && stashed.is_none() {
        return Ok(ApplyResult {
            target: desc.target,
            dry_run,
            changed: false,
            diff_preview: String::new(),
            backup_path: None,
            needs_restart: false,
            message: format!(
                "{} Flock MCP config is not applied; nothing to roll back.",
                desc.name
            ),
        });
    }

    let prune_empty_parent = stashed
        .as_ref()
        .map(|s| !s.parent_key_existed_before)
        .unwrap_or(true);

    let (stripped_bytes, stripped_is_empty) = if has_entry {
        match desc.integration {
            HarnessIntegrationKind::JsonMcpConfig { key_path, .. } => {
                build_unpatched_json_bytes(&current_bytes, key_path, prune_empty_parent)?
            }
            HarnessIntegrationKind::TomlMcpConfig { table_path, .. } => {
                build_unpatched_toml_bytes(&current_bytes, table_path, prune_empty_parent)?
            }
            _ => (current_bytes.clone(), false),
        }
    } else {
        (current_bytes.clone(), current_bytes.is_empty())
    };

    // Choose rollback plan:
    // 1. If Flock created the file and user did not add other settings, delete it.
    // 2. If file existed before AND current file has no user edits outside Flock's entry,
    //    restore the pre-Flock backup byte-for-byte.
    // 3. Otherwise (user edited file after apply), write cleanly stripped bytes so user edits stay intact.
    let plan = if !file_exists {
        None
    } else if stashed.as_ref().is_some_and(|s| !s.existed_before) && stripped_is_empty {
        Some(RollbackPlan::DeleteFile)
    } else if let Some(ref s) = stashed
        && s.existed_before
        && let Some(ref backup_path_str) = s.backup_file
        && let Ok(backup_bytes) = fs::read(backup_path_str)
        && matches_pre_flock_backup(desc, &backup_bytes, &current_bytes)
    {
        Some(RollbackPlan::WriteBytes {
            bytes: backup_bytes,
            restored_from_backup: true,
        })
    } else if has_entry {
        Some(RollbackPlan::WriteBytes {
            bytes: stripped_bytes,
            restored_from_backup: false,
        })
    } else {
        None
    };

    let label = config_path
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or(desc.id);

    let (primary_changed, primary_diff, primary_action_desc) =
        plan_description(&plan, &config_path, label, &current_bytes, "mcp");
    let (settings_changed, settings_diff, settings_action_desc) = match &companion {
        Some((spath, _, scurrent, splan)) => {
            plan_description(splan, spath, "settings.json", scurrent, "allowlist")
        }
        None => (false, String::new(), "no changes needed"),
    };

    let changed = primary_changed || settings_changed;
    let diff_preview = join_non_empty_diffs(&[primary_diff, settings_diff]);
    let action_desc = if primary_changed && settings_changed {
        format!("{primary_action_desc}; settings.json: {settings_action_desc}")
    } else if primary_changed {
        primary_action_desc.to_string()
    } else if settings_changed {
        format!("settings.json: {settings_action_desc}")
    } else {
        "cleared stale stash metadata".to_string()
    };

    if dry_run {
        return Ok(ApplyResult {
            target: desc.target,
            dry_run: true,
            changed: changed || stashed.is_some(),
            diff_preview,
            backup_path: None,
            needs_restart: false,
            message: format!(
                "Dry-run: would roll back {} at {} ({action_desc}).",
                desc.name,
                config_path.display()
            ),
        });
    }

    let backup_root = match shared_backup {
        Some(dir) => dir.to_path_buf(),
        None => allocate_backup_dir(paths)?,
    };
    let mut rollback_backup = None;
    if primary_changed && file_exists {
        let pre_rb = backup_root.join(format!("{}-{label}.pre-rollback", desc.id));
        atomic_write_bytes(&pre_rb, &current_bytes, Some(&config_path))?;
        rollback_backup = Some(pre_rb.display().to_string());
    }
    if settings_changed
        && let Some((ref spath, sexists, ref scurrent, _)) = companion
        && sexists
    {
        let pre_rb = backup_root.join("claude-settings.json.pre-rollback");
        atomic_write_bytes(&pre_rb, scurrent, Some(spath))?;
        if rollback_backup.is_none() {
            rollback_backup = Some(pre_rb.display().to_string());
        }
    }

    execute_rollback_plan(&plan, &config_path, &current_bytes)?;
    if let Some((ref spath, _, ref scurrent, ref splan)) = companion {
        execute_rollback_plan(splan, spath, scurrent)?;
    }

    stash.config_harnesses.remove(desc.id);
    save_stash(paths, &stash)?;
    cleanup_empty_dir(&backup_root);

    Ok(ApplyResult {
        target: desc.target,
        dry_run: false,
        changed: changed || stashed.is_some(),
        diff_preview,
        backup_path: rollback_backup,
        needs_restart: false,
        message: format!(
            "Rolled back {} at {} ({action_desc}).",
            desc.name,
            config_path.display()
        ),
    })
}

fn matches_pre_flock_backup(
    desc: &HarnessDescriptor,
    backup_bytes: &[u8],
    current_bytes: &[u8],
) -> bool {
    match desc.integration {
        HarnessIntegrationKind::JsonMcpConfig { key_path, .. } => {
            verify_json_zero_interference(backup_bytes, current_bytes, key_path).is_ok()
        }
        HarnessIntegrationKind::TomlMcpConfig { table_path, .. } => {
            verify_toml_zero_interference(backup_bytes, current_bytes, table_path).is_ok()
        }
        _ => false,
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
    let mut src_files = collect_dir_files(&src)?;
    let mcp_rel = PathBuf::from("mcp_config.json");
    if let Some(raw_mcp) = src_files.get(&mcp_rel).cloned() {
        let token = if dry_run {
            read_auth_token(&paths.flock_home)
                .unwrap_or_else(|| "<generated-on-apply>".to_string())
        } else {
            load_or_create_auth_token(&paths.flock_home)?
        };
        let tokenized = inject_token_into_mcp_config(&raw_mcp, &token)?;
        src_files.insert(mcp_rel, tokenized);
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
        fs::remove_dir_all(&dest)?;
    }
    copy_dir_files(&src_files, &dest)?;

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

    if !dest.exists() && stash.antigravity.is_none() {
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

    let dest_files = if dest.exists() {
        collect_dir_files(&dest)?
    } else {
        BTreeMap::new()
    };
    let diff_preview = build_dir_diff_preview(&dest, &dest_files, &BTreeMap::new());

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
    if dest.exists() {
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
    if let Some(url_val) = val.pointer_mut("/mcpServers/flock/url") {
        let base = url_val
            .as_str()
            .unwrap_or("http://127.0.0.1:47200/mcp?peer=antigravity");
        let new_url = if base.contains("token=") {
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

fn collect_dir_files(root: &Path) -> Result<BTreeMap<PathBuf, Vec<u8>>> {
    let mut map = BTreeMap::new();
    collect_recursive(root, root, &mut map)?;
    Ok(map)
}

fn collect_recursive(
    base: &Path,
    dir: &Path,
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
        let meta = fs::metadata(&path)?;
        if meta.is_dir() {
            collect_recursive(base, &path, out)?;
        } else if meta.is_file() {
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

fn build_nested_json(key_path: &[&str], leaf: serde_json::Value) -> serde_json::Value {
    let mut current = leaf;
    for &seg in key_path.iter().rev() {
        let mut map = serde_json::Map::new();
        map.insert(seg.to_string(), current);
        current = serde_json::Value::Object(map);
    }
    current
}

fn format_applied_config_preview(
    desc: &HarnessDescriptor,
    config_path: &Path,
    original_bytes: &[u8],
    companion: Option<&ClaudeCompanionApplyPlan>,
) -> String {
    let mut sections = Vec::new();
    match desc.integration {
        HarnessIntegrationKind::JsonMcpConfig { key_path, .. } => {
            if let Ok(val) = serde_json::from_slice::<serde_json::Value>(original_bytes)
                && let Some(entry) = json_get_key_path(&val, key_path)
            {
                let wrapped = build_nested_json(key_path, entry.clone());
                if let Ok(pretty) = serde_json::to_string_pretty(&wrapped) {
                    sections.push(format!(
                        "# Applied config in {} ({}):\n{pretty}",
                        config_path.display(),
                        key_path.join(".")
                    ));
                }
            }
        }
        HarnessIntegrationKind::TomlMcpConfig { table_path, .. } => {
            if let Ok(raw_str) = std::str::from_utf8(original_bytes)
                && let Ok(doc) = raw_str.parse::<toml_edit::DocumentMut>()
            {
                let mut cur: Option<&toml_edit::Item> = Some(doc.as_item());
                for &seg in table_path {
                    cur = cur.and_then(|item| item.as_table_like()?.get(seg));
                }
                if let Some(table_item) = cur {
                    let mut out_doc = toml_edit::DocumentMut::new();
                    let mut target_table = out_doc.as_table_mut();
                    for &seg in &table_path[..table_path.len().saturating_sub(1)] {
                        target_table.insert(seg, toml_edit::Item::Table(toml_edit::Table::new()));
                        target_table = target_table[seg].as_table_mut().expect("inserted table");
                    }
                    if let Some(&leaf_key) = table_path.last() {
                        target_table.insert(leaf_key, table_item.clone());
                    }
                    sections.push(format!(
                        "# Applied config in {} ([{}]):\n{}",
                        config_path.display(),
                        table_path.join("."),
                        out_doc.to_string().trim_end()
                    ));
                }
            }
        }
        _ => {}
    }

    if let Some(comp) = companion
        && let Ok(val) = serde_json::from_slice::<serde_json::Value>(&comp.original_bytes)
        && let Some(arr) = json_get_key_path(&val, &["permissions", "allow"])
            .and_then(serde_json::Value::as_array)
    {
        let matched: Vec<serde_json::Value> = arr
            .iter()
            .filter(|item| {
                item.as_str()
                    .is_some_and(|s| CLAUDE_FLOCK_MCP_PERMISSION_ENTRIES.contains(&s))
            })
            .cloned()
            .collect();
        if !matched.is_empty() {
            let wrapped = build_nested_json(
                &["permissions", "allow"],
                serde_json::Value::Array(matched),
            );
            if let Ok(pretty) = serde_json::to_string_pretty(&wrapped) {
                sections.push(format!(
                    "# Applied permissions in {} (permissions.allow):\n{pretty}",
                    comp.settings_path.display()
                ));
            }
        }
    }

    sections.join("\n\n")
}

fn format_applied_dir_preview(dest_root: &Path, files: &BTreeMap<PathBuf, Vec<u8>>) -> String {
    let mut lines = vec![format!(
        "# Installed Antigravity Flock plugin in {} ({} files):",
        dest_root.display(),
        files.len()
    )];
    for (rel, bytes) in files {
        lines.push(format!("  {} ({} bytes)", dest_root.join(rel).display(), bytes.len()));
    }
    if let Some(mcp_bytes) = files.get(Path::new("mcp_config.json")) {
        let mcp_text = String::from_utf8_lossy(mcp_bytes);
        lines.push(format!("\n# mcp_config.json:\n{}", mcp_text.trim_end()));
    }
    lines.join("\n")
}

fn build_dir_diff_preview(
    dest_root: &Path,
    before: &BTreeMap<PathBuf, Vec<u8>>,
    after: &BTreeMap<PathBuf, Vec<u8>>,
) -> String {
    let mut lines = Vec::new();
    for (rel, bytes) in after {
        let path_display = dest_root.join(rel).display().to_string();
        match before.get(rel) {
            None => lines.push(format!("+ {path_display} ({} bytes)", bytes.len())),
            Some(old) if old != bytes => lines.push(format!(
                "~ {path_display} ({} -> {} bytes)",
                old.len(),
                bytes.len()
            )),
            Some(_) => {}
        }
    }
    for (rel, bytes) in before {
        if !after.contains_key(rel) {
            let path_display = dest_root.join(rel).display().to_string();
            lines.push(format!("- {path_display} ({} bytes)", bytes.len()));
        }
    }
    let mcp_rel = Path::new("mcp_config.json");
    if let Some(mcp_bytes) = after.get(mcp_rel).or_else(|| before.get(mcp_rel)) {
        let mcp_text = String::from_utf8_lossy(mcp_bytes);
        lines.push(format!("\n# mcp_config.json:\n{}", mcp_text.trim_end()));
    }
    lines.join("\n")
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
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(src, dst)?;
        Ok(())
    }
    #[cfg(windows)]
    {
        if std::os::windows::fs::symlink_dir(src, dst).is_ok() {
            return Ok(());
        }
        use std::os::windows::process::CommandExt;
        let status = std::process::Command::new("cmd")
            .args(["/C", "mklink", "/J"])
            .arg(dst)
            .arg(src)
            .creation_flags(0x0800_0000)
            .status()?;
        if status.success() {
            Ok(())
        } else {
            Err(FlockError::Internal(format!(
                "failed to create Windows directory junction {} -> {}",
                dst.display(),
                src.display()
            )))
        }
    }
    #[cfg(not(any(unix, windows)))]
    {
        let _ = (src, dst);
        Err(FlockError::Internal(
            "symlinks are not supported on this platform".to_string(),
        ))
    }
}

fn remove_symlink(path: &Path) -> std::io::Result<()> {
    #[cfg(windows)]
    {
        fs::remove_dir(path).or_else(|_| fs::remove_file(path))
    }
    #[cfg(not(windows))]
    {
        fs::remove_file(path)
    }
}

fn cleanup_empty_dir(dir: &Path) {
    if let Ok(mut entries) = fs::read_dir(dir)
        && entries.next().is_none()
    {
        let _ = fs::remove_dir(dir);
    }
}
