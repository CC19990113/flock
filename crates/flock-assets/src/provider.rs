use crate::paths::{AssetPaths, McpScanTarget, SkillScanTarget};
use crate::types::McpTransport;
use serde_json::Value as JsonValue;
use std::path::PathBuf;

/// Pluggable asset-discovery boundary for a single AI harness.
///
/// External adapter crates (such as `flock-adapter-antigravity`) implement this trait and
/// register it on [`AssetPaths`] so their MCP/Skill scan targets, canonical skill directory,
/// and host-bound non-portable filters live inside the adapter instead of `flock-assets`.
pub trait HarnessAssetProvider: Send + Sync {
    /// Canonical peer/harness ID (e.g. `"antigravity"`, `"dsh"`, `"claude"`).
    fn peer_id(&self) -> &'static str;

    /// Returns all MCP configuration scan targets owned by this harness.
    fn mcp_targets(&self, paths: &AssetPaths) -> Vec<McpScanTarget>;

    /// Returns all Skill directories to scan for this harness.
    fn skill_targets(&self, paths: &AssetPaths) -> Vec<SkillScanTarget>;

    /// Returns the single canonical writable directory where Flock creates skill symlinks for
    /// this harness (NEVER `~/.agents/skills/`).
    fn canonical_skill_dir(&self, paths: &AssetPaths) -> Option<PathBuf>;

    /// Returns `true` if the given MCP entry is host-bound / non-portable for this harness and
    /// must be excluded from discovery and proxy takeover.
    fn is_host_bound_mcp(
        &self,
        _transport: &McpTransport,
        _raw_json: Option<&JsonValue>,
    ) -> bool {
        false
    }
}
