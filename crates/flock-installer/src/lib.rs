pub mod apply;
pub mod detect;
pub mod doctor;
pub mod guard;
pub mod paths;
pub mod stash;

pub use apply::{apply_with_paths, rollback_with_paths};
pub use detect::detect_with_paths;
pub use doctor::doctor_with_paths;
pub use flock_core::{
    ApplyPlan, ApplyResult, DoctorCheck, DoctorReport, FlockError, HarnessDetection,
    HarnessTarget, Result,
};
pub use guard::{
    FLOCK_BLOCK_END, FLOCK_BLOCK_START, FLOCK_DSH_PATCH_LINE, build_patched_cordis_bytes,
    build_unpatched_cordis_bytes, canonical_flock_block, has_flock_block, strip_flock_block_bytes,
    verify_zero_interference,
};
pub use paths::{InstallerPaths, resolve_repo_root};
pub use stash::{AntigravityStash, DshDesktopStash, StashState};

/// Detects Antigravity, DSH Desktop, and Phase 2 read-only harnesses using environment roots.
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

/// Runs diagnostic checks for Flock harness integrations using environment roots.
pub fn doctor() -> Result<DoctorReport> {
    doctor_with_paths(&InstallerPaths::from_env())
}
