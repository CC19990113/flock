use crate::filter::validate_safe_id;
use flock_core::{FlockError, Result};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

/// Resolves an isolated sandbox directory strictly inside `sandboxes_root` using validated IDs.
/// Remote callers can never pass arbitrary filesystem paths.
pub fn resolve_sandbox_path(
    sandboxes_root: &Path,
    origin_node_id: &str,
    projection_id: &str,
) -> Result<PathBuf> {
    let origin = validate_safe_id(origin_node_id, "origin_node_id")?;
    let proj = validate_safe_id(projection_id, "projection_id")?;
    fs::create_dir_all(sandboxes_root).map_err(|e| {
        FlockError::Internal(format!(
            "failed to create sandboxes root '{}': {e}",
            sandboxes_root.display()
        ))
    })?;
    let canonical_root = fs::canonicalize(sandboxes_root).map_err(|e| {
        FlockError::Internal(format!(
            "failed to canonicalize sandboxes root '{}': {e}",
            sandboxes_root.display()
        ))
    })?;
    let candidate = canonical_root.join(&origin).join(&proj);
    // Reject symlinked origin/proj directories if they already exist.
    for check in [canonical_root.join(&origin), candidate.clone()] {
        if let Ok(meta) = fs::symlink_metadata(&check) {
            if meta.file_type().is_symlink() {
                return Err(FlockError::PermissionDenied(format!(
                    "symlink sandbox path rejected: '{}'",
                    check.display()
                )));
            }
        }
    }
    if candidate.exists() {
        let canonical = fs::canonicalize(&candidate).map_err(|e| {
            FlockError::Internal(format!(
                "failed to canonicalize sandbox '{}': {e}",
                candidate.display()
            ))
        })?;
        if !canonical.starts_with(&canonical_root) || canonical == canonical_root {
            return Err(FlockError::PermissionDenied(format!(
                "sandbox path escaped root: '{}'",
                canonical.display()
            )));
        }
        return Ok(canonical);
    }
    Ok(candidate)
}

/// Initializes a synthetic local `.git` baseline commit inside `sandbox_dir` so remote agents
/// can run `git status` / `git diff` conveniently. Never reads host git config or hooks.
/// NOTE: Returned projection diffs are ALWAYS computed from raw manifests, never from `git diff`.
pub fn init_sandbox_git_baseline(sandbox_dir: &Path, revision: &str) -> Result<()> {
    if sandbox_dir.join(".git").is_dir() {
        return Ok(());
    }
    let null_hooks = if cfg!(windows) { "NUL" } else { "/dev/null" };
    let run_git = |args: &[&str]| -> Result<()> {
        let mut cmd = Command::new("git");
        cmd.current_dir(sandbox_dir)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_NOGLOBAL", "1")
            .env("GIT_CONFIG_GLOBAL", null_hooks)
            .env("GIT_TERMINAL_PROMPT", "0")
            .args(args);
        let output = cmd.output().map_err(|e| {
            FlockError::Internal(format!("git invocation failed in sandbox: {e}"))
        })?;
        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            return Err(FlockError::Internal(format!(
                "git {:?} failed in sandbox: {}",
                args,
                stderr.trim()
            )));
        }
        Ok(())
    };

    run_git(&["init", "-q"])?;
    run_git(&["config", "core.hooksPath", null_hooks])?;
    run_git(&["config", "core.autocrlf", "false"])?;
    run_git(&["config", "user.name", "Flock Sandbox"])?;
    run_git(&["config", "user.email", "sandbox@flock.local"])?;
    run_git(&["add", "-A"])?;
    let msg = format!("flock projection base ({revision})");
    let _ = run_git(&["commit", "-q", "--allow-empty", "-m", &msg]);
    Ok(())
}

/// Safely removes a sandbox directory after proving it is strictly contained inside `sandboxes_root`.
pub fn remove_sandbox_dir(sandboxes_root: &Path, target: &Path) -> Result<bool> {
    if !target.exists() {
        return Ok(false);
    }
    let canonical_root = fs::canonicalize(sandboxes_root).map_err(|e| {
        FlockError::Internal(format!(
            "failed to canonicalize sandboxes root '{}': {e}",
            sandboxes_root.display()
        ))
    })?;
    let meta = fs::symlink_metadata(target).map_err(|e| {
        FlockError::Internal(format!("failed to stat sandbox '{}': {e}", target.display()))
    })?;
    if meta.file_type().is_symlink() {
        return Err(FlockError::PermissionDenied(format!(
            "refusing to delete symlink sandbox path '{}'",
            target.display()
        )));
    }
    let canonical_target = fs::canonicalize(target).map_err(|e| {
        FlockError::Internal(format!(
            "failed to canonicalize sandbox '{}': {e}",
            target.display()
        ))
    })?;
    if !canonical_target.starts_with(&canonical_root) || canonical_target == canonical_root {
        return Err(FlockError::PermissionDenied(format!(
            "refusing to delete path outside sandbox root: '{}'",
            canonical_target.display()
        )));
    }
    fs::remove_dir_all(&canonical_target).map_err(|e| {
        FlockError::Internal(format!(
            "failed to remove sandbox '{}': {e}",
            canonical_target.display()
        ))
    })?;
    // Best-effort remove empty parent `<origin_node_id>` folder.
    if let Some(parent) = canonical_target.parent() {
        if parent != canonical_root {
            let _ = fs::remove_dir(parent);
        }
    }
    Ok(true)
}
