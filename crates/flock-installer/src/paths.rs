use flock_core::paths::{
    dsh_home, extra_cli_bin_dirs, flock_home, gemini_home, opencode_config_dir, user_home_dir,
};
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
    pub claude_config_dir: Option<PathBuf>,
    pub codex_home: Option<PathBuf>,
    pub opencode_config_dir: Option<PathBuf>,
    pub extra_bin_dirs: Vec<PathBuf>,
    pub repo_root: Option<PathBuf>,
    pub antigravity_app: Option<PathBuf>,
    pub dsh_app: Option<PathBuf>,
    pub probe_processes: bool,
    pub path_env: Option<String>,
}

impl InstallerPaths {
    /// Builds [`InstallerPaths`] from `FLOCK_HOME`, `DSH_HOME`, `GEMINI_HOME`,
    /// `CLAUDE_CONFIG_DIR`, `CODEX_HOME`, `OPENCODE_CONFIG_DIR`,
    /// `FLOCK_REPO_ROOT`, `USERPROFILE`/`HOME`, and `PATH`.
    pub fn from_env() -> Self {
        let home_dir = user_home_dir();
        let extra_bin_dirs = extra_cli_bin_dirs(&home_dir);
        Self {
            home_dir,
            flock_home: flock_home(),
            dsh_home: dsh_home(),
            gemini_home: gemini_home(),
            claude_config_dir: std::env::var_os("CLAUDE_CONFIG_DIR")
                .filter(|v| !v.is_empty())
                .map(PathBuf::from),
            codex_home: std::env::var_os("CODEX_HOME")
                .filter(|v| !v.is_empty())
                .map(PathBuf::from),
            opencode_config_dir: Some(opencode_config_dir()),
            extra_bin_dirs,
            repo_root: resolve_repo_root(),
            antigravity_app: {
                #[cfg(target_os = "macos")]
                {
                    Some(PathBuf::from("/Applications/Antigravity.app"))
                }
                #[cfg(target_os = "windows")]
                {
                    resolve_windows_app_exe(&[
                        &["Programs", "Antigravity", "Antigravity.exe"],
                        &["Antigravity", "Antigravity.exe"],
                    ])
                    .or_else(|| {
                        let pf = PathBuf::from(r"C:\Program Files\Antigravity\Antigravity.exe");
                        pf.is_file().then_some(pf)
                    })
                }
                #[cfg(not(any(target_os = "macos", target_os = "windows")))]
                {
                    None
                }
            },
            dsh_app: {
                #[cfg(target_os = "macos")]
                {
                    Some(PathBuf::from("/Applications/DeepSeek Harness.app"))
                }
                #[cfg(target_os = "windows")]
                {
                    resolve_windows_app_exe(&[
                        &["Programs", "DeepSeek Harness", "DeepSeek Harness.exe"],
                        &["DeepSeek Harness", "DeepSeek Harness.exe"],
                    ])
                }
                #[cfg(not(any(target_os = "macos", target_os = "windows")))]
                {
                    None
                }
            },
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
            claude_config_dir: None,
            codex_home: None,
            opencode_config_dir: None,
            extra_bin_dirs: Vec::new(),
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

    pub fn claude_dir(&self) -> PathBuf {
        self.claude_config_dir
            .clone()
            .unwrap_or_else(|| self.home_dir.join(".claude"))
    }

    pub fn claude_config_path(&self) -> PathBuf {
        if let Some(dir) = &self.claude_config_dir {
            return dir.join(".claude.json");
        }
        self.home_dir.join(".claude.json")
    }

    pub fn codex_dir(&self) -> PathBuf {
        self.codex_home
            .clone()
            .unwrap_or_else(|| self.home_dir.join(".codex"))
    }

    pub fn codex_config_path(&self) -> PathBuf {
        self.codex_dir().join("config.toml")
    }

    pub fn opencode_dir(&self) -> PathBuf {
        self.opencode_config_dir
            .clone()
            .unwrap_or_else(|| self.home_dir.join(".config").join("opencode"))
    }

    /// Resolves OpenCode's JSON config path.
    /// Prefers `opencode.json` if it exists; falls back to `opencode.jsonc` ONLY if
    /// `opencode.json` does not exist AND `opencode.jsonc` parses cleanly as pure JSON
    /// (so user comments in `.jsonc` are never stripped); otherwise targets `opencode.json`.
    pub fn opencode_config_path(&self) -> PathBuf {
        let dir = self.opencode_dir();
        let json_path = dir.join("opencode.json");
        if json_path.exists() {
            return json_path;
        }
        let jsonc_path = dir.join("opencode.jsonc");
        if jsonc_path.is_file()
            && std::fs::read(&jsonc_path)
                .ok()
                .and_then(|bytes| serde_json::from_slice::<serde_json::Value>(&bytes).ok())
                .is_some()
        {
            return jsonc_path;
        }
        json_path
    }

    pub fn gemini_cli_dir(&self) -> PathBuf {
        self.gemini_home.join("antigravity-cli")
    }

    /// Gemini CLI user settings file (`~/.gemini/settings.json`).
    /// Zero-Interference Redline: NEVER touches `~/.gemini/config/config.json` (Antigravity's config).
    pub fn gemini_settings_path(&self) -> PathBuf {
        self.gemini_home.join("settings.json")
    }
}

fn has_adapters_dir(dir: &Path) -> bool {
    dir.join("adapters").join("antigravity-flock").is_dir()
        || dir.join("adapters").join("dsh-plugin-flock").is_dir()
}

/// Resolves a directory containing `adapters/{antigravity-flock,dsh-plugin-flock}`
/// from an executable path (either a repo checkout or a macOS `Flock.app/Contents/Resources` bundle).
pub fn resolve_adapters_root_from_exe(exe: &Path) -> Option<PathBuf> {
    for ancestor in exe.ancestors() {
        if has_adapters_dir(ancestor) {
            return Some(ancestor.to_path_buf());
        }
        let resources = ancestor.join("Resources");
        if has_adapters_dir(&resources) {
            return Some(resources);
        }
        let resources_lower = ancestor.join("resources");
        if has_adapters_dir(&resources_lower) {
            return Some(resources_lower);
        }
    }
    None
}

#[cfg(target_os = "windows")]
fn resolve_windows_app_exe(rel_candidates: &[&[&str]]) -> Option<PathBuf> {
    let local_appdata = std::env::var_os("LOCALAPPDATA").filter(|v| !v.is_empty())?;
    let base = PathBuf::from(local_appdata);
    for parts in rel_candidates {
        let mut candidate = base.clone();
        for part in *parts {
            candidate.push(part);
        }
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    None
}

/// Resolves the Flock source repository or bundled resources root from `FLOCK_REPO_ROOT`,
/// current working directory ancestors, current executable bundle/ancestors, or `CARGO_MANIFEST_DIR`.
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
        if let Some(root) = resolve_adapters_root_from_exe(&exe) {
            return Some(root);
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

#[cfg(target_os = "windows")]
fn resolve_windows_app_exe(rel_candidates: &[&[&str]]) -> Option<PathBuf> {
    let local_appdata = std::env::var_os("LOCALAPPDATA").filter(|v| !v.is_empty())?;
    let base = PathBuf::from(local_appdata);
    for parts in rel_candidates {
        let mut candidate = base.clone();
        for part in *parts {
            candidate.push(part);
        }
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    None
}
