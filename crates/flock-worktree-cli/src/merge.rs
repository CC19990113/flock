use flock_worktree::git::{CheckoutGuard, MergeStrategy, merge_checked};
use flock_worktree::{Result, WorktreeError, WorktreeMergeResult};
use std::path::Path;

pub fn merge_with_strategy(
    worktree_path: &Path,
    target: Option<&str>,
    strategy: &str,
    guard: &CheckoutGuard,
) -> Result<WorktreeMergeResult> {
    let mode = match strategy.trim().to_ascii_lowercase().as_str() {
        "merge" | "" => MergeStrategy::Merge,
        "ff" | "ff-only" | "ff_only" => MergeStrategy::FastForward,
        "squash" => MergeStrategy::Squash,
        other => {
            return Err(WorktreeError::InvalidRef(format!(
                "unsupported merge strategy {other:?}. Expected merge, squash, or ff"
            )));
        }
    };
    merge_checked(worktree_path, target, mode, guard)
}
