use serde::{Deserialize, Serialize};

/// Default per-file limit for workspace projection (10 MiB).
pub const DEFAULT_PROJECTION_MAX_FILE_BYTES: u64 = 10 * 1024 * 1024;
/// Default single-projection size limit (200 MiB).
pub const DEFAULT_PROJECTION_MAX_BYTES: u64 = 200 * 1024 * 1024;
/// Default combined sandboxes + blob cache disk limit (2 GiB).
pub const DEFAULT_PROJECTION_MAX_TOTAL_BYTES: u64 = 2 * 1024 * 1024 * 1024;
/// Default maximum file count per projection manifest.
pub const DEFAULT_PROJECTION_MAX_FILE_COUNT: u64 = 20_000;
/// Default idle sandbox TTL after origin ack or last activity (24 hours).
pub const DEFAULT_PROJECTION_SANDBOX_TTL_SECS: u64 = 86_400;

/// Schema version for [`WorkspaceManifest`].
pub const WORKSPACE_MANIFEST_SCHEMA_VERSION: u32 = 1;

/// Lightweight handle attached to Goal tasks and federation dispatch requests.
/// Never carries raw file contents or remote host filesystem paths.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProjectionRef {
    pub projection_id: String,
    pub base_revision: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProjectionRole {
    Origin,
    Worker,
}

impl ProjectionRole {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Origin => "origin",
            Self::Worker => "worker",
        }
    }

    pub fn from_db_str(s: &str) -> Self {
        match s {
            "worker" => Self::Worker,
            _ => Self::Origin,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProjectionStatus {
    Preparing,
    Syncing,
    Ready,
    Running,
    DiffPending,
    Applied,
    Conflict,
    Expired,
    Cancelled,
    Failed,
}

impl ProjectionStatus {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Preparing => "preparing",
            Self::Syncing => "syncing",
            Self::Ready => "ready",
            Self::Running => "running",
            Self::DiffPending => "diff_pending",
            Self::Applied => "applied",
            Self::Conflict => "conflict",
            Self::Expired => "expired",
            Self::Cancelled => "cancelled",
            Self::Failed => "failed",
        }
    }

    pub fn from_db_str(s: &str) -> Self {
        match s {
            "preparing" => Self::Preparing,
            "syncing" => Self::Syncing,
            "ready" => Self::Ready,
            "running" => Self::Running,
            "diff_pending" => Self::DiffPending,
            "applied" => Self::Applied,
            "conflict" => Self::Conflict,
            "expired" => Self::Expired,
            "cancelled" => Self::Cancelled,
            "failed" => Self::Failed,
            _ => Self::Preparing,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ManifestEntryKind {
    Regular,
    Tombstone,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ManifestEntry {
    /// Forward-slash normalized relative path within the projection root.
    pub path: String,
    pub kind: ManifestEntryKind,
    /// Hex BLAKE3 digest for regular files; `None` for tombstones.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub blake3: Option<String>,
    /// Uncompressed raw byte length (`0` for tombstones).
    #[serde(default)]
    pub size: u64,
    /// POSIX executable bit only (uid/gid/mtime/xattr are excluded).
    #[serde(default)]
    pub executable: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkspaceManifest {
    pub schema_version: u32,
    pub projection_id: String,
    pub revision: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_revision: Option<String>,
    pub tree_hash: String,
    pub total_files: u64,
    pub total_bytes: u64,
    pub entries: Vec<ManifestEntry>,
    pub created_at: i64,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ManifestDiffSummary {
    pub added: Vec<String>,
    pub modified: Vec<String>,
    pub deleted: Vec<String>,
    pub missing_blobs: Vec<String>,
    pub eol_only_hints: Vec<String>,
    #[serde(default)]
    pub renamed_zero_copy: Vec<String>,
}

/// Redacted secret-scan hit (never includes the secret literal itself).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SecretScanFinding {
    pub path: String,
    pub line: usize,
    pub rule: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SkippedEntryInfo {
    pub path: String,
    pub reason: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProjectionPreviewResult {
    pub projection_id: String,
    pub workspace_path: String,
    pub total_files: u64,
    pub total_bytes: u64,
    pub denied_count: usize,
    pub skipped_count: usize,
    #[serde(default)]
    pub skipped_samples: Vec<SkippedEntryInfo>,
    #[serde(default)]
    pub secret_findings: Vec<SecretScanFinding>,
    pub requires_confirmation: bool,
    pub tree_hash: String,
    #[serde(default)]
    pub sample_paths: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProjectionFileDiff {
    pub path: String,
    /// `"added" | "modified" | "deleted"`
    pub change: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unified_diff: Option<String>,
    #[serde(default)]
    pub eol_only: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProjectionApplyConflict {
    pub path: String,
    pub reason: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_hash: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub local_hash: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remote_hash: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProjectionApplyResult {
    pub projection_id: String,
    pub revision: String,
    pub applied: bool,
    pub written_files: usize,
    pub deleted_files: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub backup_dir: Option<String>,
    #[serde(default)]
    pub conflicts: Vec<ProjectionApplyConflict>,
    #[serde(default)]
    pub diffs: Vec<ProjectionFileDiff>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkspaceProjectionRecord {
    pub id: String,
    pub role: ProjectionRole,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub peer_hub_id: Option<String>,
    pub origin_node_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub origin_workspace: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sandbox_path: Option<String>,
    pub status: ProjectionStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_revision: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub head_revision: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub candidate_revision: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_manifest_json: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub candidate_manifest_json: Option<String>,
    #[serde(default)]
    pub file_count: u64,
    #[serde(default)]
    pub size_bytes: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub conflict_summary_json: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_backup_dir: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_error: Option<String>,
    #[serde(default)]
    pub confirmed: bool,
    pub created_at: i64,
    pub updated_at: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub origin_acked_at: Option<i64>,
}

/// Lightweight summary view of [`WorkspaceProjectionRecord`] omitting raw manifest JSON blobs
/// (safe for MCP `status` and list APIs without blowing up LLM context).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkspaceProjectionSummary {
    pub id: String,
    pub role: ProjectionRole,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub peer_hub_id: Option<String>,
    pub origin_node_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub origin_workspace: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sandbox_path: Option<String>,
    pub status: ProjectionStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_revision: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub head_revision: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub candidate_revision: Option<String>,
    pub has_base_manifest: bool,
    pub has_candidate_manifest: bool,
    #[serde(default)]
    pub file_count: u64,
    #[serde(default)]
    pub size_bytes: u64,
    #[serde(default)]
    pub has_conflicts: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_backup_dir: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_error: Option<String>,
    #[serde(default)]
    pub confirmed: bool,
    pub created_at: i64,
    pub updated_at: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub origin_acked_at: Option<i64>,
}

impl From<&WorkspaceProjectionRecord> for WorkspaceProjectionSummary {
    fn from(r: &WorkspaceProjectionRecord) -> Self {
        Self {
            id: r.id.clone(),
            role: r.role,
            peer_hub_id: r.peer_hub_id.clone(),
            origin_node_id: r.origin_node_id.clone(),
            origin_workspace: r.origin_workspace.clone(),
            sandbox_path: r.sandbox_path.clone(),
            status: r.status,
            base_revision: r.base_revision.clone(),
            head_revision: r.head_revision.clone(),
            candidate_revision: r.candidate_revision.clone(),
            has_base_manifest: r.base_manifest_json.is_some(),
            has_candidate_manifest: r.candidate_manifest_json.is_some(),
            file_count: r.file_count,
            size_bytes: r.size_bytes,
            has_conflicts: r
                .conflict_summary_json
                .as_deref()
                .is_some_and(|s| s != "[]" && !s.trim().is_empty()),
            last_backup_dir: r.last_backup_dir.clone(),
            last_error: r.last_error.clone(),
            confirmed: r.confirmed,
            created_at: r.created_at,
            updated_at: r.updated_at,
            expires_at: r.expires_at,
            origin_acked_at: r.origin_acked_at,
        }
    }
}

/// Summary view of a single projection's on-disk location and usage for Desktop UI / CLI.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProjectionStorageItem {
    pub projection_id: String,
    pub role: ProjectionRole,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub peer_hub_id: Option<String>,
    pub origin_node_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub origin_workspace: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub local_path: Option<String>,
    pub path_exists: bool,
    pub file_count: u64,
    pub size_bytes: u64,
    pub status: ProjectionStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_revision: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub head_revision: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub candidate_revision: Option<String>,
    #[serde(default)]
    pub has_conflicts: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_backup_dir: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_error: Option<String>,
    pub updated_at: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub origin_acked_at: Option<i64>,
}

/// Aggregate disk usage across all sandboxes and the shared BLAKE3 blob cache.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProjectionStorageSummary {
    pub root_path: String,
    pub blob_cache_path: String,
    pub blob_cache_bytes: u64,
    pub total_sandbox_bytes: u64,
    pub total_bytes: u64,
    pub quota_total_bytes: u64,
    pub items: Vec<ProjectionStorageItem>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SeedManifestResponse {
    pub projection_id: String,
    pub current_head_revision: Option<String>,
    pub missing_blobs: Vec<String>,
    pub needs_full_archive: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SeedCommitRequest {
    pub manifest: WorkspaceManifest,
    #[serde(default)]
    pub expected_head_revision: Option<String>,
    #[serde(default)]
    pub init_git_baseline: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SeedCommitResponse {
    pub projection_id: String,
    pub revision: String,
    pub file_count: u64,
    pub size_bytes: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CandidateManifestResponse {
    pub projection_id: String,
    pub base_revision: Option<String>,
    pub manifest: WorkspaceManifest,
    pub diff: ManifestDiffSummary,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProjectionAckRequest {
    #[serde(default)]
    pub revision: Option<String>,
    /// When set, worker atomically promotes its matching candidate manifest to base/head
    /// so subsequent incremental seeds & Goal tasks share the same revision chain.
    #[serde(default)]
    pub promote_revision: Option<String>,
    /// Only releases the single-writer lock when `holder_task_id` matches the active holder.
    #[serde(default)]
    pub holder_task_id: Option<String>,
    #[serde(default)]
    pub release_lock: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProjectionGcResult {
    pub deleted_sandboxes: Vec<String>,
    pub removed_blobs: usize,
    pub reclaimed_bytes: u64,
}
