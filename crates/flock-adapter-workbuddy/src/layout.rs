//! Single source of truth for WorkBuddy (Domestic) & WorkBuddy AI (International)
//! filesystem layouts, `.app` / Windows bundle discovery, built-in `codebuddy` CLI launcher
//! resolution, `ACC_PRODUCT_CONFIG_PATH` snapshot selection, and Zero-Interference guards.

use flock_core::paths::{
    is_forbidden_write_path_with_roots, is_workbuddy_forbidden_write_path_with_roots,
    user_home_dir, workbuddy_ai_home, workbuddy_home,
};
use flock_core::{HarnessKind, HarnessTarget};
use flock_installer::InstallerPaths;
use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

/// Canonical Flock harness & peer IDs for the 4 WorkBuddy peers.
pub const WORKBUDDY_HARNESS_ID: &str = "workbuddy";
pub const WORKBUDDY_CLI_HARNESS_ID: &str = "workbuddy_cli";
pub const WORKBUDDY_AI_HARNESS_ID: &str = "workbuddy_ai";
pub const WORKBUDDY_AI_CLI_HARNESS_ID: &str = "workbuddy_ai_cli";

/// Built-in CLI binary / script name inside the WorkBuddy app bundle.
pub const WORKBUDDY_CLI_BINARY: &str = "codebuddy";

/// macOS bundle identifiers for WorkBuddy (Domestic) and WorkBuddy AI (International).
pub const WORKBUDDY_MACOS_BUNDLE_ID: &str = "com.tencent.workbuddy.mac";
pub const WORKBUDDY_AI_MACOS_BUNDLE_ID: &str = "com.workbuddy.workbuddy-ai";

/// Relative path from `<AppResources>` to the unpacked CLI entry script.
pub const WORKBUDDY_CLI_SCRIPT_REL: &str = "app.asar.unpacked/cli/bin/codebuddy";

/// Relative path from `<AppResources>` to the fallback `product.json` config.
pub const WORKBUDDY_PRODUCT_CONFIG_REL: &str = "app.asar.unpacked/cli/product.json";

/// Product distribution variant (`~/.workbuddy` vs `~/.workbuddy-ai`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum WorkBuddyVariant {
    Domestic,
    International,
}

impl WorkBuddyVariant {
    pub const fn home_dir_name(self) -> &'static str {
        match self {
            Self::Domestic => ".workbuddy",
            Self::International => ".workbuddy-ai",
        }
    }

    pub const fn home_env_var(self) -> &'static str {
        match self {
            Self::Domestic => "WORKBUDDY_HOME",
            Self::International => "WORKBUDDY_AI_HOME",
        }
    }

    pub const fn app_bundle_name(self) -> &'static str {
        match self {
            Self::Domestic => "WorkBuddy.app",
            Self::International => "WorkBuddy AI.app",
        }
    }

    pub const fn windows_app_dir_name(self) -> &'static str {
        match self {
            Self::Domestic => "WorkBuddy",
            Self::International => "WorkBuddy AI",
        }
    }

    pub const fn windows_exe_name(self) -> &'static str {
        match self {
            Self::Domestic => "WorkBuddy.exe",
            Self::International => "WorkBuddy AI.exe",
        }
    }

    pub const fn bundle_id(self) -> &'static str {
        match self {
            Self::Domestic => WORKBUDDY_MACOS_BUNDLE_ID,
            Self::International => WORKBUDDY_AI_MACOS_BUNDLE_ID,
        }
    }

    /// SessionGraph `source_id` (`"workbuddy"` or `"workbuddy_ai"`).
    pub const fn source_id(self) -> &'static str {
        match self {
            Self::Domestic => WORKBUDDY_HARNESS_ID,
            Self::International => WORKBUDDY_AI_HARNESS_ID,
        }
    }

    /// Key in `StashState.adapters` used to coordinate co-located App+CLI apply/rollback.
    pub const fn shared_stash_key(self) -> &'static str {
        match self {
            Self::Domestic => WORKBUDDY_HARNESS_ID,
            Self::International => WORKBUDDY_AI_HARNESS_ID,
        }
    }

    pub const fn display_name(self) -> &'static str {
        match self {
            Self::Domestic => "WorkBuddy",
            Self::International => "WorkBuddy AI",
        }
    }

    pub const fn app_peer(self) -> WorkBuddyPeer {
        match self {
            Self::Domestic => WorkBuddyPeer::WorkBuddy,
            Self::International => WorkBuddyPeer::WorkBuddyAi,
        }
    }

    pub const fn cli_peer(self) -> WorkBuddyPeer {
        match self {
            Self::Domestic => WorkBuddyPeer::WorkBuddyCli,
            Self::International => WorkBuddyPeer::WorkBuddyAiCli,
        }
    }
}

/// Execution mode for a WorkBuddy peer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum WorkBuddyMode {
    App,
    Cli,
}

/// Parameterized descriptor selector for all 4 WorkBuddy peers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum WorkBuddyPeer {
    WorkBuddy,
    WorkBuddyCli,
    WorkBuddyAi,
    WorkBuddyAiCli,
}

impl WorkBuddyPeer {
    pub const ALL: [Self; 4] = [
        Self::WorkBuddy,
        Self::WorkBuddyCli,
        Self::WorkBuddyAi,
        Self::WorkBuddyAiCli,
    ];

    pub const fn variant(self) -> WorkBuddyVariant {
        match self {
            Self::WorkBuddy | Self::WorkBuddyCli => WorkBuddyVariant::Domestic,
            Self::WorkBuddyAi | Self::WorkBuddyAiCli => WorkBuddyVariant::International,
        }
    }

    pub const fn mode(self) -> WorkBuddyMode {
        match self {
            Self::WorkBuddy | Self::WorkBuddyAi => WorkBuddyMode::App,
            Self::WorkBuddyCli | Self::WorkBuddyAiCli => WorkBuddyMode::Cli,
        }
    }

    pub const fn id(self) -> &'static str {
        match self {
            Self::WorkBuddy => WORKBUDDY_HARNESS_ID,
            Self::WorkBuddyCli => WORKBUDDY_CLI_HARNESS_ID,
            Self::WorkBuddyAi => WORKBUDDY_AI_HARNESS_ID,
            Self::WorkBuddyAiCli => WORKBUDDY_AI_CLI_HARNESS_ID,
        }
    }

    pub const fn peer_id(self) -> &'static str {
        self.id()
    }

    pub const fn display_name(self) -> &'static str {
        match self {
            Self::WorkBuddy => "WorkBuddy",
            Self::WorkBuddyCli => "WorkBuddy CLI",
            Self::WorkBuddyAi => "WorkBuddy AI",
            Self::WorkBuddyAiCli => "WorkBuddy AI CLI",
        }
    }

    pub const fn harness_target(self) -> HarnessTarget {
        match self {
            Self::WorkBuddy => HarnessTarget::WorkBuddy,
            Self::WorkBuddyCli => HarnessTarget::WorkBuddyCli,
            Self::WorkBuddyAi => HarnessTarget::WorkBuddyAi,
            Self::WorkBuddyAiCli => HarnessTarget::WorkBuddyAiCli,
        }
    }

    pub const fn harness_kind(self) -> HarnessKind {
        match self {
            Self::WorkBuddy => HarnessKind::WorkBuddy,
            Self::WorkBuddyCli => HarnessKind::WorkBuddyCli,
            Self::WorkBuddyAi => HarnessKind::WorkBuddyAi,
            Self::WorkBuddyAiCli => HarnessKind::WorkBuddyAiCli,
        }
    }

    pub const fn supports_gui(self) -> bool {
        matches!(self.mode(), WorkBuddyMode::App)
    }

    pub const fn supports_cli(self) -> bool {
        matches!(self.mode(), WorkBuddyMode::Cli)
    }

    pub const fn cli_binary(self) -> Option<&'static str> {
        match self.mode() {
            WorkBuddyMode::App => None,
            WorkBuddyMode::Cli => Some(WORKBUDDY_CLI_BINARY),
        }
    }

    pub const fn cli_binary_aliases(self) -> &'static [&'static str] {
        match self.mode() {
            WorkBuddyMode::App => &[],
            WorkBuddyMode::Cli => &[WORKBUDDY_CLI_BINARY],
        }
    }

    pub const fn sibling_cli(self) -> Self {
        self.variant().cli_peer()
    }

    pub const fn sibling_app(self) -> Self {
        self.variant().app_peer()
    }

    pub const fn from_target(target: HarnessTarget) -> Option<Self> {
        match target {
            HarnessTarget::WorkBuddy => Some(Self::WorkBuddy),
            HarnessTarget::WorkBuddyCli => Some(Self::WorkBuddyCli),
            HarnessTarget::WorkBuddyAi => Some(Self::WorkBuddyAi),
            HarnessTarget::WorkBuddyAiCli => Some(Self::WorkBuddyAiCli),
            _ => None,
        }
    }

    pub fn from_id(id: &str) -> Option<Self> {
        match id {
            WORKBUDDY_HARNESS_ID => Some(Self::WorkBuddy),
            WORKBUDDY_CLI_HARNESS_ID => Some(Self::WorkBuddyCli),
            WORKBUDDY_AI_HARNESS_ID => Some(Self::WorkBuddyAi),
            WORKBUDDY_AI_CLI_HARNESS_ID => Some(Self::WorkBuddyAiCli),
            _ => None,
        }
    }
}

/// Resolved built-in CLI launcher inside `WorkBuddy.app` / `WorkBuddy AI.app` (or Windows install dir).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkBuddyCliLauncher {
    pub executable: PathBuf,
    pub cli_script: PathBuf,
    pub resources_dir: PathBuf,
    pub is_electron: bool,
}

/// Resolved filesystem layout for a WorkBuddy variant (`~/.workbuddy` or `~/.workbuddy-ai`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkBuddyLayout {
    pub variant: WorkBuddyVariant,
    pub home_dir: PathBuf,
    pub workbuddy_home: PathBuf,
    pub app_bundle_override: Option<PathBuf>,
}

impl WorkBuddyLayout {
    /// Resolves layout from environment variables (`WORKBUDDY_HOME` / `WORKBUDDY_AI_HOME`, `HOME`/`USERPROFILE`).
    pub fn from_env(variant: WorkBuddyVariant) -> Self {
        let home_dir = user_home_dir();
        let wb_home = match std::env::var_os(variant.home_env_var()).filter(|v| !v.is_empty()) {
            Some(raw) => expand_tilde_os(&raw, &home_dir),
            None => match variant {
                WorkBuddyVariant::Domestic => workbuddy_home(),
                WorkBuddyVariant::International => workbuddy_ai_home(),
            },
        };
        Self {
            variant,
            home_dir,
            workbuddy_home: wb_home,
            app_bundle_override: None,
        }
    }

    /// Constructs a hermetic layout with explicit `(variant, home_dir, workbuddy_home)` roots.
    pub fn from_roots(
        variant: WorkBuddyVariant,
        home_dir: impl Into<PathBuf>,
        workbuddy_home_dir: impl Into<PathBuf>,
    ) -> Self {
        let home_dir = home_dir.into();
        let workbuddy_home = expand_tilde_path(&workbuddy_home_dir.into(), &home_dir);
        Self {
            variant,
            home_dir,
            workbuddy_home,
            app_bundle_override: None,
        }
    }

    /// Constructs a layout aligned with [`InstallerPaths`].
    ///
    /// In hermetic sandbox mode (`paths.path_env.is_none()`), this ALWAYS roots `workbuddy_home`
    /// at `<paths.home_dir>/.workbuddy` or `<paths.home_dir>/.workbuddy-ai` so host env vars
    /// never leak into tests.
    pub fn from_installer_paths(variant: WorkBuddyVariant, paths: &InstallerPaths) -> Self {
        let use_env = paths.path_env.is_some();
        let wb_home = if use_env {
            std::env::var_os(variant.home_env_var())
                .filter(|v| !v.is_empty())
                .map(|raw| expand_tilde_os(&raw, &paths.home_dir))
                .unwrap_or_else(|| paths.home_dir.join(variant.home_dir_name()))
        } else {
            paths.home_dir.join(variant.home_dir_name())
        };
        Self {
            variant,
            home_dir: paths.home_dir.clone(),
            workbuddy_home: wb_home,
            app_bundle_override: None,
        }
    }

    pub fn with_app_bundle_override(mut self, app_bundle: Option<PathBuf>) -> Self {
        self.app_bundle_override = app_bundle;
        self
    }

    /// Shared MCP config file (`~/.workbuddy/mcp.json` or `~/.workbuddy-ai/mcp.json`).
    pub fn mcp_json_path(&self) -> PathBuf {
        self.workbuddy_home.join("mcp.json")
    }

    /// Shared settings file (`~/.workbuddy/settings.json` or `~/.workbuddy-ai/settings.json`).
    pub fn settings_path(&self) -> PathBuf {
        self.workbuddy_home.join("settings.json")
    }

    /// Canonical writable skills directory (`~/.workbuddy/skills` or `~/.workbuddy-ai/skills`).
    pub fn skills_dir(&self) -> PathBuf {
        self.workbuddy_home.join("skills")
    }

    /// Project transcripts root (`~/.workbuddy/projects` or `~/.workbuddy-ai/projects`).
    pub fn projects_dir(&self) -> PathBuf {
        self.workbuddy_home.join("projects")
    }

    /// Session SQLite database path (`~/.workbuddy/workbuddy.db` or `~/.workbuddy-ai/workbuddy.db`).
    /// Strictly read-only when scanned by Flock.
    pub fn workbuddy_db_path(&self) -> PathBuf {
        self.workbuddy_home.join("workbuddy.db")
    }

    /// Product snapshot directory (`~/.workbuddy[-ai]/product-snapshots`).
    pub fn product_snapshots_dir(&self) -> PathBuf {
        self.workbuddy_home.join("product-snapshots")
    }

    /// Returns `true` when WorkBuddy config or data directories exist on disk.
    pub fn has_workbuddy_data_dir(&self) -> bool {
        self.workbuddy_home.is_dir()
            || self.mcp_json_path().is_file()
            || self.settings_path().is_file()
            || self.skills_dir().is_dir()
            || self.projects_dir().is_dir()
            || self.workbuddy_db_path().is_file()
    }

    /// Hard Zero-Interference Redline write-path check against this layout's roots.
    ///
    /// Blocks:
    /// - Core Flock redlines (`~/.gemini/config/config.json`, `$DSH_HOME/sessiongraph/index.db*`,
    ///   `$DSH_HOME/profiles/*/cordis.yml`, `*.app/Contents/*`)
    /// - WorkBuddy / WorkBuddy AI auth, keyblob, device IDs, security, local_storage, storage,
    ///   wbipc, `models.json`, and `workbuddy.db*`
    /// - `CodeBuddyExtension/` auth/state files
    pub fn is_forbidden_path(&self, path: &Path) -> bool {
        let gemini_home = self.home_dir.join(".gemini");
        let dsh_home = self.home_dir.join(".dsh");
        if is_forbidden_write_path_with_roots(path, &self.home_dir, &gemini_home, &dsh_home) {
            return true;
        }
        let (wb_home, wb_ai_home) = match self.variant {
            WorkBuddyVariant::Domestic => (
                self.workbuddy_home.clone(),
                self.home_dir.join(".workbuddy-ai"),
            ),
            WorkBuddyVariant::International => (
                self.home_dir.join(".workbuddy"),
                self.workbuddy_home.clone(),
            ),
        };
        if is_workbuddy_forbidden_write_path_with_roots(
            path,
            &self.home_dir,
            &wb_home,
            &wb_ai_home,
        ) {
            return true;
        }
        is_codebuddy_extension_path(path)
    }

    /// Standard WorkBuddy / WorkBuddy AI desktop app bundle / executable candidates.
    pub fn app_bundle_candidates(&self) -> Vec<PathBuf> {
        let mut out = Vec::new();
        if let Some(ref ov) = self.app_bundle_override {
            out.push(ov.clone());
        }
        #[cfg(target_os = "macos")]
        {
            out.push(PathBuf::from("/Applications").join(self.variant.app_bundle_name()));
            out.push(
                self.home_dir
                    .join("Applications")
                    .join(self.variant.app_bundle_name()),
            );
        }
        #[cfg(target_os = "windows")]
        {
            let dir = self.variant.windows_app_dir_name();
            let exe = self.variant.windows_exe_name();
            if let Some(local) = std::env::var_os("LOCALAPPDATA").filter(|v| !v.is_empty()) {
                let local = PathBuf::from(local);
                out.push(local.join("Programs").join(dir).join(exe));
                out.push(local.join(dir).join(exe));
            }
            if let Some(pf) = std::env::var_os("ProgramFiles").filter(|v| !v.is_empty()) {
                out.push(PathBuf::from(pf).join(dir).join(exe));
            }
        }
        out
    }

    /// Finds an installed WorkBuddy / WorkBuddy AI desktop bundle or executable on disk.
    pub fn find_app_bundle(
        &self,
        explicit_override: Option<&Path>,
        include_system_apps: bool,
    ) -> Option<PathBuf> {
        if let Some(explicit) = explicit_override.or(self.app_bundle_override.as_deref()) {
            if explicit.exists() {
                return Some(explicit.to_path_buf());
            }
            #[cfg(target_os = "macos")]
            {
                let sys_path = PathBuf::from("/Applications").join(self.variant.app_bundle_name());
                if explicit == sys_path {
                    let user_app = self
                        .home_dir
                        .join("Applications")
                        .join(self.variant.app_bundle_name());
                    if user_app.exists() {
                        return Some(user_app);
                    }
                }
            }
            return None;
        }
        if !include_system_apps {
            let user_app = self
                .home_dir
                .join("Applications")
                .join(self.variant.app_bundle_name());
            return user_app.exists().then_some(user_app);
        }
        self.app_bundle_candidates().into_iter().find(|p| p.exists())
    }

    /// Resolves the built-in CLI launcher (`Electron` + `cli/bin/codebuddy` on macOS, or
    /// `node.exe` / `<App>.exe` + `resources/app.asar.unpacked/cli/bin/codebuddy` on Windows).
    pub fn resolve_cli_launcher(
        &self,
        explicit_override: Option<&Path>,
        include_system_apps: bool,
    ) -> Option<WorkBuddyCliLauncher> {
        let mut candidates = Vec::new();
        if let Some(explicit) = explicit_override.or(self.app_bundle_override.as_deref()) {
            candidates.push(explicit.to_path_buf());
        } else {
            let user_app = self
                .home_dir
                .join("Applications")
                .join(self.variant.app_bundle_name());
            if user_app.exists() {
                candidates.push(user_app);
            }
            if include_system_apps {
                candidates.extend(self.app_bundle_candidates());
            }
        }

        for candidate in candidates {
            if let Some(launcher) = launcher_from_app_path(&candidate) {
                return Some(launcher);
            }
        }
        None
    }

    /// Resolves `ACC_PRODUCT_CONFIG_PATH`: newest
    /// `<workbuddy_home>/product-snapshots/acc-product-config-v3-*.json`, falling back to
    /// `<resources_dir>/app.asar.unpacked/cli/product.json`.
    pub fn resolve_acc_product_config_path(&self, resources_dir: Option<&Path>) -> Option<PathBuf> {
        if let Some(newest) = find_newest_product_snapshot(&self.product_snapshots_dir()) {
            return Some(newest);
        }
        if let Some(res_dir) = resources_dir {
            let fallback = res_dir.join(WORKBUDDY_PRODUCT_CONFIG_REL);
            if fallback.is_file() {
                return Some(fallback);
            }
        }
        None
    }
}

fn find_newest_product_snapshot(dir: &Path) -> Option<PathBuf> {
    let entries = fs::read_dir(dir).ok()?;
    let mut best: Option<(u128, String, PathBuf)> = None;

    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_file() {
            continue;
        }
        let name = entry.file_name().to_string_lossy().into_owned();
        if !name.starts_with("acc-product-config-v3-") || !name.ends_with(".json") {
            continue;
        }
        let mtime_nanos = fs::metadata(&path)
            .ok()
            .and_then(|m| m.modified().ok())
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            .map(|d| d.as_nanos())
            .unwrap_or(0);

        let replace = match &best {
            None => true,
            Some((best_mtime, best_name, _)) => {
                (mtime_nanos, &name) > (*best_mtime, best_name)
            }
        };
        if replace {
            best = Some((mtime_nanos, name, path));
        }
    }

    best.map(|(_, _, p)| p)
}

fn launcher_from_app_path(app_path: &Path) -> Option<WorkBuddyCliLauncher> {
    if !app_path.exists() {
        return None;
    }

    // 1. macOS `.app` bundle layout: `<App.app>/Contents/MacOS/Electron` + `Contents/Resources/app.asar.unpacked/cli/bin/codebuddy`
    let contents_dir = app_path.join("Contents");
    if contents_dir.is_dir() {
        let resources_dir = contents_dir.join("Resources");
        let cli_script = resources_dir.join(WORKBUDDY_CLI_SCRIPT_REL);
        let electron = contents_dir.join("MacOS").join("Electron");
        if cli_script.is_file() && is_executable_file(&electron) {
            return Some(WorkBuddyCliLauncher {
                executable: electron,
                cli_script,
                resources_dir,
                is_electron: true,
            });
        }
    }

    // 2. Windows / unpacked directory layout: `<AppDir>/WorkBuddy.exe` (or `node.exe`) + `resources/app.asar.unpacked/cli/bin/codebuddy`
    let app_dir = if app_path.is_file() {
        app_path.parent()?
    } else {
        app_path
    };
    let resources_dir = app_dir.join("resources");
    let cli_script = resources_dir.join(WORKBUDDY_CLI_SCRIPT_REL);
    if cli_script.is_file() {
        let node_exe = app_dir.join("node.exe");
        if is_executable_file(&node_exe) {
            return Some(WorkBuddyCliLauncher {
                executable: node_exe,
                cli_script,
                resources_dir,
                is_electron: false,
            });
        }
        if app_path.is_file() && is_executable_file(app_path) {
            return Some(WorkBuddyCliLauncher {
                executable: app_path.to_path_buf(),
                cli_script,
                resources_dir,
                is_electron: true,
            });
        }
        for exe_name in ["WorkBuddy.exe", "WorkBuddy AI.exe", "Electron"] {
            let candidate = app_dir.join(exe_name);
            if is_executable_file(&candidate) {
                return Some(WorkBuddyCliLauncher {
                    executable: candidate,
                    cli_script,
                    resources_dir,
                    is_electron: true,
                });
            }
        }
    }

    None
}

fn is_codebuddy_extension_path(path: &Path) -> bool {
    let norm = path.to_string_lossy().replace('\\', "/").to_ascii_lowercase();
    norm.contains("/codebuddyextension/") || norm.ends_with("/codebuddyextension")
}

/// Validates that a session ID is safe for path construction (rejects traversal/separators).
pub fn validate_session_id(session_id: &str) -> bool {
    let trimmed = session_id.trim();
    !trimmed.is_empty()
        && trimmed != "."
        && trimmed != ".."
        && !trimmed.contains('/')
        && !trimmed.contains('\\')
        && !trimmed.contains("..")
        && !trimmed.contains(':')
        && !trimmed.contains('\0')
        && !trimmed.chars().any(char::is_control)
}

/// Resolves `$HOME` / `$USERPROFILE` from the environment.
pub fn resolve_home_dir_from_env() -> PathBuf {
    user_home_dir()
}

/// Expands leading `~/` or `~\` against `home_dir`.
pub fn expand_tilde_with_home(raw: &str, home_dir: &Path) -> PathBuf {
    if raw == "~" {
        return home_dir.to_path_buf();
    }
    if let Some(rest) = raw.strip_prefix("~/").or_else(|| raw.strip_prefix("~\\")) {
        return home_dir.join(rest);
    }
    PathBuf::from(raw)
}

fn expand_tilde_path(path: &Path, home_dir: &Path) -> PathBuf {
    match path.to_str() {
        Some(s) => expand_tilde_with_home(s, home_dir),
        None => path.to_path_buf(),
    }
}

fn expand_tilde_os(raw: &OsString, home_dir: &Path) -> PathBuf {
    match raw.to_str() {
        Some(s) => expand_tilde_with_home(s, home_dir),
        None => PathBuf::from(raw),
    }
}

/// Checks whether `path` is a runnable file (executable bit on Unix, existing file on Windows).
pub fn is_executable_file(path: &Path) -> bool {
    let Ok(meta) = fs::metadata(path) else {
        return false;
    };
    if !meta.is_file() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        meta.permissions().mode() & 0o111 != 0
    }
    #[cfg(not(unix))]
    {
        true
    }
}
