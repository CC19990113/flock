//! Git worktrees with copy-on-write checkout and optional build artifacts.
use serde::{Deserialize, Serialize};

use std::path::PathBuf;

pub mod config;
pub mod conflicts;
pub mod cow;
pub mod git;

pub use config::{WorktreeConfig, validate_name};
pub use git::{create_worktree, gc_worktrees, inspect_worktree, merge_worktree, remove_worktree};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WorktreeCowBackend {
    ApfsClonefile,
    LinuxReflink,
    WindowsBlockClone,
    FallbackCopy,
}

/// Sums file and link sizes, excluding directory metadata. Unix physical
/// sizes use allocated blocks, which may count shared extents more than once.
/// Savings estimate sparse space, not exclusive ownership of CoW blocks.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorktreeDiskUsage {
    pub logical_bytes: u64,
    pub physical_bytes: u64,
    pub estimated_saved_bytes: u64,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WorktreeArtifactMode {
    #[default]
    Cow,
    Symlink,
    /// Record the source directory for a consumer that can share it directly.
    Shared,
    Skip,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
/// CoW records describe the copy. Explicit links and shared paths describe
/// the source. Skips and automatic NTFS junctions record zero to avoid walking
/// the source. Full checkout totals never follow links.
pub struct WorktreeArtifactRecord {
    pub rel_path: String,
    pub mode: WorktreeArtifactMode,
    pub logical_bytes: u64,
    pub physical_bytes: u64,
}

#[derive(Debug, thiserror::Error)]
pub enum WorktreeError {
    #[error("worktree {0:?} repository, path, branch or HEAD changed, or checkout is locked")]
    Changed(PathBuf),
    #[error("worktree {0:?} has commits not merged into its base")]
    Unmerged(PathBuf),
    #[error("refusing to remove primary or unregistered worktree {0:?}")]
    NotLinked(PathBuf),
    #[error("worktree {0:?} has uncommitted changes, untracked files or a pending merge")]
    Dirty(PathBuf),
    #[error("git {command} failed in {path:?}: {message}")]
    Git {
        command: String,
        path: PathBuf,
        message: String,
    },
    #[error("invalid branch or base reference {0:?}")]
    InvalidRef(String),
    #[error("invalid worktree metadata: {0}")]
    Metadata(#[from] serde_json::Error),
    #[error("worktree operation failed: {cause}. Cleanup failed: {cleanup}")]
    Cleanup {
        cause: Box<WorktreeError>,
        cleanup: Box<WorktreeError>,
    },
    #[error("invalid worktree name {0:?}")]
    InvalidName(String),
    #[error("unsafe or invalid path {0:?}")]
    InvalidPath(PathBuf),
    #[error("invalid .flock-worktree.toml: {0}")]
    Config(#[from] toml::de::Error),
    #[error("filesystem error: {0}")]
    Io(#[from] std::io::Error),
}

pub type Result<T> = std::result::Result<T, WorktreeError>;

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CreateWorktreeRequest {
    pub repo_root: PathBuf,
    pub name: String,
    pub branch: Option<String>,
    pub base_ref: Option<String>,
    pub path: Option<PathBuf>,
    #[serde(default)]
    pub sparse_paths: Vec<String>,
    pub artifact_mode: Option<WorktreeArtifactMode>,
    #[serde(default)]
    pub no_artifacts: bool,
    pub ttl_secs: Option<u64>,
    pub room_id: Option<String>,
    pub goal_id: Option<String>,
    pub session_id: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorktreeInfo {
    pub repo_root: PathBuf,
    pub name: String,
    pub path: PathBuf,
    pub branch: String,
    /// HEAD is resolved to the original branch (or detached commit) at creation.
    pub base_ref: String,
    /// Immutable source commit and optional local integration branch.
    #[serde(default)]
    pub base_oid: Option<String>,
    #[serde(default)]
    pub merge_target: Option<String>,
    #[serde(default)]
    pub managed_id: Option<String>,
    /// The least efficient backend used by the clones. A pure Git checkout
    /// without filesystem clones reports FallbackCopy.
    pub cow_backend: WorktreeCowBackend,
    pub sparse_paths: Vec<String>,
    pub artifacts: Vec<WorktreeArtifactRecord>,
    pub disk: WorktreeDiskUsage,
    /// Unix seconds, used with ttl_secs by garbage collection.
    pub created_at: u64,
    pub ttl_secs: Option<u64>,
    pub room_id: Option<String>,
    pub goal_id: Option<String>,
    pub session_id: Option<String>,
}

pub type CreateWorktreeResult = WorktreeInfo;

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorktreeInspect {
    pub exists: bool,
    pub dirty: bool,
    pub current_branch: Option<String>,
    pub head_oid: Option<String>,
    pub is_merged: bool,
    pub disk: WorktreeDiskUsage,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorktreeMergeRequest {
    pub into_branch: String,
    pub ff_only: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorktreeMergeResult {
    pub merged: bool,
    pub into_branch: String,
    pub head_oid: String,
    pub message: String,
}

#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorktreeRemoveOptions {
    pub force: bool,
    pub keep_branch: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorktreeRemoveResult {
    pub removed: bool,
    pub path: PathBuf,
    pub branch: Option<String>,
    pub branch_deleted: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorktreeGcRequest {
    pub repo_root: Option<PathBuf>,
    pub dry_run: bool,
    pub ttl_secs: Option<u64>,
    pub merged_only: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorktreeGcSkipped {
    pub path: PathBuf,
    pub reason: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorktreeGcResult {
    pub dry_run: bool,
    pub removed: Vec<PathBuf>,
    pub would_remove: Vec<PathBuf>,
    pub skipped: Vec<WorktreeGcSkipped>,
    pub pruned: bool,
}
