use flock_core::paths::{dsh_home, flock_home, gemini_home, user_home_dir};
use flock_core::{FlockError, Result};
use std::path::{Path, PathBuf};

/// Resolved filesystem roots for the installer.
/// Every path can be overridden via environment variables or constructed directly
/// via [`InstallerPaths::for_sandbox`] for hermetic tests.
#[derive(Debug, Clone)]
pub struct InstallerPaths {
    pub home_dir: PathBuf,
    pub flock_home: PathBuf,
    pub dsh_home: PathBuf,
    pub gemini_home: PathBuf,
    pub repo_root: Option<PathBuf>,
    pub antigravity_app: Option<PathBuf>,
    pub dsh_app: Option<PathBuf>,
    pub probe_processes: bool,
    pub path_env: Option<String>,
}

impl InstallerPaths {
    /// Builds [`InstallerPaths`] from `FLOCK_HOME`, `DSH_HOME`, `GEMINI_HOME`,
    /// `FLOCK_REPO_ROOT`, `HOME`, and `PATH`.
    pub fn from_env() -> Self {
        Self {
            home_dir: user_home_dir(),
            flock_home: flock_home(),
            dsh_home: dsh_home(),
            gemini_home: gemini_home(),
            repo_root: resolve_repo_root(),
            antigravity_app: Some(PathBuf::from("/Applications/Antigravity.app")),
            dsh_app: Some(PathBuf::from("/Applications/DeepSeek Harness.app")),
            probe_processes: true,
            path_env: std::env::var("PATH").ok(),
        }
    }

    /// Builds completely isolated sandbox paths (no `.app` or `PATH` or process probing).
    pub fn for_sandbox(
        home_dir: PathBuf,
        flock_home: PathBuf,
        dsh_home: PathBuf,
        gemini_home: PathBuf,
        repo_root: PathBuf,
    ) -> Self {
        Self {
            home_dir,
            flock_home,
            dsh_home,
            gemini_home,
            repo_root: Some(repo_root),
            antigravity_app: None,
            dsh_app: None,
            probe_processes: false,
            path_env: None,
        }
    }

    pub fn stash_path(&self) -> PathBuf {
        self.flock_home.join("stash.json")
    }

    pub fn backups_dir(&self) -> PathBuf {
        self.flock_home.join("backups")
    }

    pub fn antigravity_plugin_dest(&self) -> PathBuf {
        self.gemini_home.join("config").join("plugins").join("flock")
    }

    pub fn antigravity_adapter_src(&self) -> Result<PathBuf> {
        let root = self.repo_root.as_ref().ok_or_else(|| {
            FlockError::NotFound(
                "FLOCK_REPO_ROOT is not set and repository adapters directory could not be found"
                    .to_string(),
            )
        })?;
        Ok(root.join("adapters").join("antigravity-flock"))
    }

    pub fn dsh_profile_dir(&self) -> PathBuf {
        self.dsh_home.join("profiles").join("desktop")
    }

    pub fn dsh_node_modules_link(&self) -> PathBuf {
        self.dsh_profile_dir()
            .join("node_modules")
            .join("dsh-plugin-flock")
    }

    pub fn dsh_cordis_patch_path(&self) -> PathBuf {
        self.dsh_profile_dir().join("cordis.patch.yml")
    }

    pub fn dsh_adapter_src(&self) -> Result<PathBuf> {
        let root = self.repo_root.as_ref().ok_or_else(|| {
            FlockError::NotFound(
                "FLOCK_REPO_ROOT is not set and repository adapters directory could not be found"
                    .to_string(),
            )
        })?;
        Ok(root.join("adapters").join("dsh-plugin-flock"))
    }
}

fn has_adapters_dir(dir: &Path) -> bool {
    dir.join("adapters").join("antigravity-flock").is_dir()
        || dir.join("adapters").join("dsh-plugin-flock").is_dir()
}

/// Resolves the Flock source repository root from `FLOCK_REPO_ROOT`, current working
/// directory ancestors, current executable ancestors, or `CARGO_MANIFEST_DIR`.
pub fn resolve_repo_root() -> Option<PathBuf> {
    if let Some(val) = std::env::var_os("FLOCK_REPO_ROOT").filter(|v| !v.is_empty()) {
        return Some(PathBuf::from(val));
    }

    if let Ok(cwd) = std::env::current_dir() {
        for ancestor in cwd.ancestors() {
            if has_adapters_dir(ancestor) {
                return Some(ancestor.to_path_buf());
            }
        }
    }

    if let Ok(exe) = std::env::current_exe() {
        for ancestor in exe.ancestors() {
            if has_adapters_dir(ancestor) {
                return Some(ancestor.to_path_buf());
            }
        }
    }

    let manifest_root = Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(|p| p.parent());
    if let Some(root) = manifest_root
        && has_adapters_dir(root)
    {
        return Some(root.to_path_buf());
    }

    None
}
