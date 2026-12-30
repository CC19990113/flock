use flock_worktree::git::squash_merge_worktree;
use flock_worktree::{Result, WorktreeError, WorktreeMergeResult};
use std::path::Path;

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
