pub mod adapter;
pub mod apply;
pub mod detect;
pub mod doctor;
pub mod guard;
pub mod paths;
pub mod registry;
pub mod stash;

pub use adapter::{BuiltinInstallerAdapter, HarnessInstallerAdapter, InstallerAdapterRegistry};
pub use apply::{apply_with_paths, rollback_with_paths};
pub use detect::detect_with_paths;
pub use doctor::doctor_with_paths;
pub use flock_core::{
    ApplyPlan, ApplyResult, DoctorCheck, DoctorReport, FlockError, HarnessDetection,
    HarnessTarget, Result,
};
pub use guard::{
    CLAUDE_FLOCK_MCP_PERMISSION_ENTRIES, FLOCK_BLOCK_END, FLOCK_BLOCK_START, FLOCK_DSH_PATCH_LINE,
    build_patched_cordis_bytes, build_patched_json_allowlist_bytes, build_patched_json_bytes,
    build_patched_toml_bytes, build_unpatched_cordis_bytes, build_unpatched_json_allowlist_bytes,
    build_unpatched_json_bytes, build_unpatched_toml_bytes, canonical_flock_block,
    flock_block_contains_plugin, has_flock_block, json_array_contains_all, json_array_contains_any,
    json_get_key_path, json_has_key_path, json_strict_eq_preserving_order, strip_flock_block_bytes,
    toml_get_string, toml_has_table_path, verify_json_allowlist_zero_interference,
    verify_json_zero_interference, verify_toml_zero_interference, verify_zero_interference,
};
pub use paths::{InstallerPaths, resolve_repo_root};
pub use registry::{HARNESS_REGISTRY, HarnessDescriptor, HarnessIntegrationKind};
pub use stash::{
    AntigravityStash, CompanionSettingsStash, ConfigFileStash, DshDesktopStash, StashState,
};

/// Detects all 6 Flock harnesses using environment roots.
pub fn detect() -> Result<Vec<HarnessDetection>> {
    detect_with_paths(&InstallerPaths::from_env())
}

/// Applies Flock adapter integrations for `target` using environment roots.
pub fn apply(target: HarnessTarget, dry_run: bool) -> Result<ApplyResult> {
    apply_with_paths(&InstallerPaths::from_env(), target, dry_run)
}

/// Rolls back Flock adapter integrations for `target` using environment roots.
pub fn rollback(target: HarnessTarget, dry_run: bool) -> Result<ApplyResult> {
    rollback_with_paths(&InstallerPaths::from_env(), target, dry_run)
}

/// Runs diagnostic checks for all Flock harness integrations using environment roots.
pub fn doctor() -> Result<DoctorReport> {
    doctor_with_paths(&InstallerPaths::from_env())
}
