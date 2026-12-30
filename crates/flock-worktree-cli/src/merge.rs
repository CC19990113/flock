use flock_worktree::{Result, WorktreeError, WorktreeMergeResult};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};

fn git_cmd(dir: &Path) -> Command {
    let mut cmd = Command::new("git");
    cmd.current_dir(dir).env("GIT_TERMINAL_PROMPT", "0");
    for var in [
        "GIT_DIR",
        "GIT_WORK_TREE",
        "GIT_COMMON_DIR",
        "GIT_INDEX_FILE",
        "GIT_PREFIX",
    ] {
        cmd.env_remove(var);
    }
    cmd
}

fn git_out(dir: &Path, args: &[&str]) -> Result<String> {
    let out = git_cmd(dir).args(args).output()?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr);
        let stdout = String::from_utf8_lossy(&out.stdout);
        return Err(WorktreeError::Git {
            command: args.first().copied().unwrap_or("git").to_string(),
            path: dir.to_path_buf(),
            message: format!("{} {} ({})", stderr.trim(), stdout.trim(), out.status),
        });
    }
    Ok(String::from_utf8_lossy(&out.stdout)
        .trim_end_matches('\n')
        .to_string())
}

fn parse_worktree_branches(repo_dir: &Path) -> Result<Vec<(PathBuf, Option<String>)>> {
    let raw = git_out(repo_dir, &["worktree", "list", "--porcelain"])?;
    let mut result = Vec::new();
    let mut current_path: Option<PathBuf> = None;
    let mut current_branch: Option<String> = None;

    for line in raw.lines() {
        if let Some(rest) = line.strip_prefix("worktree ") {
            if let Some(path) = current_path.take() {
                result.push((path, current_branch.take()));
            }
            current_path = Some(PathBuf::from(rest));
            current_branch = None;
        } else if let Some(rest) = line.strip_prefix("branch refs/heads/") {
            current_branch = Some(rest.to_string());
        } else if line.is_empty() {
            if let Some(path) = current_path.take() {
                result.push((path, current_branch.take()));
            }
        }
    }
    if let Some(path) = current_path.take() {
        result.push((path, current_branch.take()));
    }
    Ok(result)
}

fn is_dirty(dir: &Path) -> Result<bool> {
    let status = git_out(dir, &["status", "--porcelain"])?;
    Ok(!status.trim().is_empty())
}

fn run_squash_at(target_dir: &Path, source_branch: &str, into_branch: &str) -> Result<WorktreeMergeResult> {
    if is_dirty(target_dir)? {
        return Err(WorktreeError::Dirty(target_dir.to_path_buf()));
    }
    let merge_res = git_cmd(target_dir)
        .args(["merge", "--squash", "--end-of-options", source_branch])
        .output()?;
    if !merge_res.status.success() {
        let _ = git_cmd(target_dir).args(["reset", "--merge"]).output();
        let stderr = String::from_utf8_lossy(&merge_res.stderr);
        let stdout = String::from_utf8_lossy(&merge_res.stdout);
        return Err(WorktreeError::Git {
            command: "merge".to_string(),
            path: target_dir.to_path_buf(),
            message: format!("{} {} ({})", stderr.trim(), stdout.trim(), merge_res.status),
        });
    }

    let staged = git_out(target_dir, &["diff", "--cached", "--name-only"])?;
    if staged.trim().is_empty() {
        let head_oid = git_out(target_dir, &["rev-parse", "HEAD"])?;
        return Ok(WorktreeMergeResult {
            merged: true,
            into_branch: into_branch.to_string(),
            head_oid,
            message: format!("already up to date with {source_branch}"),
        });
    }

    let commit_msg = format!("Squash merge branch '{source_branch}' into {into_branch}");
    git_out(target_dir, &["commit", "-m", &commit_msg])?;
    let head_oid = git_out(target_dir, &["rev-parse", "HEAD"])?;
    Ok(WorktreeMergeResult {
        merged: true,
        into_branch: into_branch.to_string(),
        head_oid,
        message: format!("squash-merged {source_branch} into {into_branch}"),
    })
}

/// Squash-merge `worktree_path`'s current branch into `into_branch`.
/// Uses the target branch's existing linked checkout if active, or creates a
/// temporary detached/attached linked checkout so the primary worktree is never switched.
pub fn squash_merge_worktree(worktree_path: &Path, into_branch: &str) -> Result<WorktreeMergeResult> {
    if into_branch.is_empty() || into_branch.starts_with('-') || into_branch.contains('\0') {
        return Err(WorktreeError::InvalidRef(into_branch.to_string()));
    }
    let dir = worktree_path.canonicalize()?;
    git_out(
        &dir,
        &["check-ref-format", "--branch", into_branch],
    )?;
    let source_branch = git_out(&dir, &["branch", "--show-current"])?;
    if source_branch.is_empty() || source_branch == into_branch {
        return Err(WorktreeError::InvalidRef(source_branch));
    }
    git_out(
        &dir,
        &[
            "rev-parse",
            "--verify",
            "--end-of-options",
            &format!("refs/heads/{into_branch}^{{commit}}"),
        ],
    )?;

    let entries = parse_worktree_branches(&dir)?;
    if let Some((target_path, _)) = entries
        .iter()
        .find(|(_, b)| b.as_deref() == Some(into_branch))
    {
        return run_squash_at(target_path, &source_branch, into_branch);
    }

    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let seq = COUNTER.fetch_add(1, Ordering::Relaxed);
    let tmp_dir = std::env::temp_dir().join(format!(
        "flock-wt-squash-{}-{seq}",
        std::process::id()
    ));
    let tmp_str = tmp_dir
        .to_str()
        .ok_or_else(|| WorktreeError::InvalidPath(tmp_dir.clone()))?;

    git_out(&dir, &["worktree", "add", tmp_str, into_branch])?;
    let outcome = run_squash_at(&tmp_dir, &source_branch, into_branch);
    let cleanup = git_out(&dir, &["worktree", "remove", "--force", tmp_str]);
    match (outcome, cleanup) {
        (Ok(res), Ok(_)) => Ok(res),
        (Err(cause), Ok(_)) => Err(cause),
        (Ok(_), Err(clean_err)) => Err(clean_err),
        (Err(cause), Err(clean_err)) => Err(WorktreeError::Cleanup {
            cause: Box::new(cause),
            cleanup: Box::new(clean_err),
        }),
    }
}

pub fn merge_with_strategy(
    worktree_path: &Path,
    into_branch: &str,
    strategy: &str,
) -> Result<WorktreeMergeResult> {
    match strategy.trim().to_ascii_lowercase().as_str() {
        "merge" | "" => flock_worktree::merge_worktree(worktree_path, into_branch, false),
        "ff" | "ff-only" | "ff_only" => {
            flock_worktree::merge_worktree(worktree_path, into_branch, true)
        }
        "squash" => squash_merge_worktree(worktree_path, into_branch),
        other => Err(WorktreeError::InvalidRef(format!(
            "unsupported merge strategy {other:?}; expected merge, squash, or ff"
        ))),
    }
}
