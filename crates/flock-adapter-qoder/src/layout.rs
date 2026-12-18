//! Single source of truth for Qoder (`Qoder.app` / `QoderCN.app` + headless `qoder` / `qodercli` /
//! `qoderclicn` CLI) filesystem layout, app/CLI discovery, Windows `.cmd`/`.bat` shim unwrapping,
//! and Zero-Interference guards.

use flock_core::paths::{
    extra_cli_bin_dirs, is_forbidden_write_path, is_forbidden_write_path_with_roots,
    is_qoder_forbidden_write_path_with_roots, user_home_dir,
};
use flock_installer::InstallerPaths;
use std::collections::HashSet;
use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};

/// Canonical Flock harness identifier for Qoder.
pub const QODER_HARNESS_ID: &str = "qoder";

/// Canonical Flock peer identifier for Qoder.
pub const QODER_PEER_ID: &str = "qoder";

/// Canonical human-friendly display name for Qoder.
pub const QODER_DISPLAY_NAME: &str = "Qoder";

/// Canonical Qoder CLI binary name.
pub const QODER_CLI_BINARY: &str = "qoder";

/// Supported Qoder CLI binary names in discovery priority order.
pub const QODER_CLI_BINARY_ALIASES: &[&str] = &["qoder", "qodercli", "qoderclicn"];

/// Canonical SessionGraph source identifier for Qoder.
pub const QODER_SESSIONGRAPH_SOURCE_ID: &str = "qoder";

/// Canonical SessionGraph display name for Qoder.
pub const QODER_SESSIONGRAPH_DISPLAY_NAME: &str = "Qoder";

/// macOS bundle identifiers for Qoder IDE, Qoder Desktop Workspace, and Qoder CN.
pub const QODER_MACOS_BUNDLE_IDS: &[&str] = &[
    "com.qoder.qoder",
    "com.qoder.app",
    "com.aliyun.lingma.ide",
];

const QODER_DESKTOP_SENSITIVE_ENTRIES: &[&str] = &[
    "cookies",
    "cookies-journal",
    "local storage",
    "session storage",
    "indexeddb",
    "network",
    "cache",
    "code cache",
    "gpucache",
    "trust tokens",
    "network persistent state",
];

/// Resolved headless Qoder CLI execution command.
///
/// Prefers standalone `qoder`/`qodercli`/`qoderclicn` binary first, then falls back to
/// `Qoder.app` / `QoderCN.app`'s bundled `qoder-worker-runtime.obf.mjs` executed via
/// `ELECTRON_RUN_AS_NODE=1 <executable> <worker_mjs>`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum QoderCliCommand {
    Standalone {
        executable: PathBuf,
    },
    BundledElectron {
        executable: PathBuf,
        worker_mjs: PathBuf,
    },
}

impl QoderCliCommand {
    pub fn executable(&self) -> &Path {
        match self {
            Self::Standalone { executable } | Self::BundledElectron { executable, .. } => executable,
        }
    }

    pub fn is_bundled(&self) -> bool {
        matches!(self, Self::BundledElectron { .. })
    }
}

/// Resolved filesystem layout rooted at `$HOME`, `$QODER_CONFIG_DIR` / `$QODER_HOME` / `~/.qoder`
/// (with graceful fallback to `~/.qoder-cn` when `~/.qoder` is absent and CN artifacts or
/// `qoderclicn` are present), `$FLOCK_HOME`, and optional desktop app bundle (`Qoder.app` /
/// `QoderCN.app` / `Qoder.exe`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QoderLayout {
    pub home_dir: PathBuf,
    pub qoder_home: PathBuf,
    pub qoder_cn_home: PathBuf,
    pub flock_home: PathBuf,
    pub app_bundle_dir: Option<PathBuf>,
    pub cli_path_override: Option<PathBuf>,
}

impl QoderLayout {
    /// Resolves layout from environment variables (`QODER_CONFIG_DIR`, `QODER_HOME`,
    /// `QODERCN_CONFIG_DIR`, `QODERCLI_PATH`, `FLOCK_HOME`, `HOME`/`USERPROFILE`).
    ///
    /// Gracefully falls back to `~/.qoder-cn` ONLY when neither `QODER_CONFIG_DIR` nor
    /// `QODER_HOME` is explicitly set, `~/.qoder` does not exist, and either `qoderclicn` is
    /// matched or `~/.qoder-cn` exists.
    pub fn from_env() -> Self {
        let home_dir = user_home_dir();
        let flock_home = flock_core::paths::flock_home();
        let qoder_cn_home = std::env::var_os("QODERCN_CONFIG_DIR")
            .filter(|v| !v.is_empty())
            .map(|raw| expand_tilde_os(&raw, &home_dir))
            .unwrap_or_else(|| home_dir.join(".qoder-cn"));
        let cli_path_override = std::env::var_os("QODERCLI_PATH")
            .filter(|v| !v.is_empty())
            .map(|raw| expand_tilde_os(&raw, &home_dir));
        let app_bundle_dir = find_system_qoder_app(&home_dir);

        let explicit_dir = std::env::var_os("QODER_CONFIG_DIR")
            .filter(|v| !v.is_empty())
            .or_else(|| std::env::var_os("QODER_HOME").filter(|v| !v.is_empty()))
            .map(|raw| expand_tilde_os(&raw, &home_dir));

        let default_qoder = home_dir.join(".qoder");
        let path_env = std::env::var("PATH").ok();
        let extra = extra_cli_bin_dirs(&home_dir);
        let qoder_home = match explicit_dir {
            Some(dir) => dir,
            None => {
                let probe_layout = Self {
                    home_dir: home_dir.clone(),
                    qoder_home: default_qoder.clone(),
                    qoder_cn_home: qoder_cn_home.clone(),
                    flock_home: flock_home.clone(),
                    app_bundle_dir: app_bundle_dir.clone(),
                    cli_path_override: cli_path_override.clone(),
                };
                let matched_cn = probe_layout
                    .find_cli(path_env.as_deref(), &extra, true)
                    .is_some_and(|p| is_qoder_cn_binary(&p));
                resolve_default_or_cn_home(default_qoder, &qoder_cn_home, matched_cn)
            }
        };

        Self {
            home_dir,
            qoder_home,
            qoder_cn_home,
            flock_home,
            app_bundle_dir,
            cli_path_override,
        }
    }

    /// Constructs a hermetic layout with explicit `(home_dir, qoder_home)` roots.
    ///
    /// When `qoder_home` equals `<home_dir>/.qoder` and does not exist on disk while
    /// `<home_dir>/.qoder-cn` exists, gracefully falls back to `<home_dir>/.qoder-cn`.
    pub fn from_roots(home_dir: impl Into<PathBuf>, qoder_home: impl Into<PathBuf>) -> Self {
        let home_dir = home_dir.into();
        let raw_qoder_home = expand_tilde_path(&qoder_home.into(), &home_dir);
        let qoder_cn_home = home_dir.join(".qoder-cn");
        let default_qoder = home_dir.join(".qoder");
        let resolved_qoder_home = if raw_qoder_home == default_qoder {
            resolve_default_or_cn_home(raw_qoder_home, &qoder_cn_home, false)
        } else {
            raw_qoder_home
        };
        let flock_home = home_dir.join(".config").join("flock");
        Self {
            home_dir,
            qoder_home: resolved_qoder_home,
            qoder_cn_home,
            flock_home,
            app_bundle_dir: None,
            cli_path_override: None,
        }
    }

    /// Constructs a hermetic layout with explicit roots and optional overrides.
    pub fn from_roots_full(
        home_dir: impl Into<PathBuf>,
        qoder_home: impl Into<PathBuf>,
        flock_home: impl Into<PathBuf>,
        app_bundle_dir: Option<PathBuf>,
        cli_path_override: Option<PathBuf>,
    ) -> Self {
        let home_dir = home_dir.into();
        let qoder_home = expand_tilde_path(&qoder_home.into(), &home_dir);
        let qoder_cn_home = home_dir.join(".qoder-cn");
        let flock_home = expand_tilde_path(&flock_home.into(), &home_dir);
        let cli_path_override = cli_path_override.map(|p| expand_tilde_path(&p, &home_dir));
        Self {
            home_dir,
            qoder_home,
            qoder_cn_home,
            flock_home,
            app_bundle_dir,
            cli_path_override,
        }
    }

    /// Constructs a layout aligned with [`InstallerPaths`].
    ///
    /// In hermetic sandbox mode (`paths.path_env.is_none()`), this NEVER reads host environment
    /// variables (`QODER_CONFIG_DIR`, `QODER_HOME`, `QODERCLI_PATH`) or host `.app` bundles,
    /// rooting strictly inside `paths.home_dir`.
    pub fn from_installer_paths(paths: &InstallerPaths) -> Self {
        let use_env = paths.path_env.is_some();
        let qoder_cn_home = if use_env {
            std::env::var_os("QODERCN_CONFIG_DIR")
                .filter(|v| !v.is_empty())
                .map(|raw| expand_tilde_os(&raw, &paths.home_dir))
                .unwrap_or_else(|| paths.home_dir.join(".qoder-cn"))
        } else {
            paths.home_dir.join(".qoder-cn")
        };
        let cli_path_override = if use_env {
            std::env::var_os("QODERCLI_PATH")
                .filter(|v| !v.is_empty())
                .map(|raw| expand_tilde_os(&raw, &paths.home_dir))
        } else {
            None
        };
        let app_bundle_dir = if use_env && paths.probe_processes {
            find_system_qoder_app(&paths.home_dir)
        } else {
            None
        };

        let explicit_dir = if use_env {
            std::env::var_os("QODER_CONFIG_DIR")
                .filter(|v| !v.is_empty())
                .or_else(|| std::env::var_os("QODER_HOME").filter(|v| !v.is_empty()))
                .map(|raw| expand_tilde_os(&raw, &paths.home_dir))
        } else {
            None
        };

        let default_qoder = paths.home_dir.join(".qoder");
        let qoder_home = match explicit_dir {
            Some(dir) => dir,
            None => {
                let probe_layout = Self {
                    home_dir: paths.home_dir.clone(),
                    qoder_home: default_qoder.clone(),
                    qoder_cn_home: qoder_cn_home.clone(),
                    flock_home: paths.flock_home.clone(),
                    app_bundle_dir: app_bundle_dir.clone(),
                    cli_path_override: cli_path_override.clone(),
                };
                let matched_cn = probe_layout
                    .find_cli(paths.path_env.as_deref(), &paths.extra_bin_dirs, use_env)
                    .is_some_and(|p| is_qoder_cn_binary(&p));
                resolve_default_or_cn_home(default_qoder, &qoder_cn_home, matched_cn)
            }
        };

        Self {
            home_dir: paths.home_dir.clone(),
            qoder_home,
            qoder_cn_home,
            flock_home: paths.flock_home.clone(),
            app_bundle_dir,
            cli_path_override,
        }
    }

    /// Qoder user settings file (`<qoder_home>/settings.json`).
    ///
    /// Zero-Interference Redline: Flock ONLY manages `mcpServers.flock` (and `mcpServers.<id>`
    /// during explicit MCP asset adoption/rollback). `model`, `general`, `permissions`, `hooks`,
    /// `enabledPlugins`, `agents`, and sibling `mcpServers.*` are NEVER touched.
    pub fn settings_path(&self) -> PathBuf {
        self.qoder_home.join("settings.json")
    }

    /// Qoder IDE/plugin shared-client MCP config (`<qoder_home>/shared_client/mcp.json`).
    pub fn shared_client_mcp_path(&self) -> PathBuf {
        self.qoder_home.join("shared_client").join("mcp.json")
    }

    /// Qoder CLI project JSONL transcripts root (`<qoder_home>/projects`).
    pub fn projects_dir(&self) -> PathBuf {
        self.qoder_home.join("projects")
    }

    /// Returns all distinct Qoder project transcript roots (`<qoder_home>/projects`, plus
    /// `<qoder_cn_home>/projects` when distinct) for read-only SessionGraph scanning.
    pub fn all_projects_dirs(&self) -> Vec<PathBuf> {
        let mut dirs = vec![self.projects_dir()];
        let cn_projects = self.qoder_cn_home.join("projects");
        if canonical_or_self(&cn_projects) != canonical_or_self(&dirs[0]) {
            dirs.push(cn_projects);
        }
        dirs
    }

    /// Returns all distinct Qoder home roots (`qoder_home` plus `qoder_cn_home` when distinct).
    pub fn all_qoder_homes(&self) -> Vec<PathBuf> {
        let mut homes = vec![self.qoder_home.clone()];
        if canonical_or_self(&self.qoder_cn_home) != canonical_or_self(&self.qoder_home) {
            homes.push(self.qoder_cn_home.clone());
        }
        homes
    }

    /// Canonical writable Qoder user skills directory (`<qoder_home>/skills`).
    pub fn skills_dir(&self) -> PathBuf {
        self.qoder_home.join("skills")
    }

    /// Qoder user commands directory (`<qoder_home>/commands`).
    pub fn commands_dir(&self) -> PathBuf {
        self.qoder_home.join("commands")
    }

    /// Qoder user rules directory (`<qoder_home>/rules`).
    pub fn rules_dir(&self) -> PathBuf {
        self.qoder_home.join("rules")
    }

    /// Qoder user subagents directory (`<qoder_home>/agents`).
    pub fn agents_dir(&self) -> PathBuf {
        self.qoder_home.join("agents")
    }

    /// Qoder auth credentials file (`<qoder_home>/credentials/auth.json`, strictly forbidden).
    pub fn credentials_auth_path(&self) -> PathBuf {
        self.qoder_home.join("credentials").join("auth.json")
    }

    /// Qoder shared client machine token (`<qoder_home>/shared_client/cache/machine_token.json`,
    /// strictly forbidden).
    pub fn machine_token_path(&self) -> PathBuf {
        self.qoder_home
            .join("shared_client")
            .join("cache")
            .join("machine_token.json")
    }

    /// Qoder shared client cache SQLite DB (`<qoder_home>/shared_client/cache/db/local.db`,
    /// strictly forbidden to write).
    pub fn local_db_path(&self) -> PathBuf {
        self.qoder_home
            .join("shared_client")
            .join("cache")
            .join("db")
            .join("local.db")
    }

    /// Returns `true` ONLY when real Qoder config or data directories exist on disk
    /// (anti-false-positive check).
    pub fn has_qoder_data_dir(&self) -> bool {
        self.qoder_home.is_dir()
            || self.settings_path().is_file()
            || self.projects_dir().is_dir()
            || self.skills_dir().is_dir()
            || self.qoder_cn_home.is_dir()
    }

    /// Returns `true` when a Qoder.app / QoderCN.app / Qoder.exe bundle exists on disk.
    pub fn has_app_bundle(&self) -> bool {
        self.app_bundle_dir
            .as_deref()
            .is_some_and(app_root_exists)
    }

    /// Finds an installed Qoder desktop app bundle if present on disk.
    pub fn find_app_bundle(&self, explicit_override: Option<&Path>) -> Option<PathBuf> {
        if let Some(explicit) = explicit_override {
            return app_root_exists(explicit).then(|| explicit.to_path_buf());
        }
        self.app_bundle_dir
            .as_ref()
            .filter(|p| app_root_exists(p))
            .cloned()
    }

    /// Hard Zero-Interference Redline check against this layout's roots.
    ///
    /// Delegates to `flock_core::paths::is_qoder_forbidden_write_path_with_roots` and
    /// `flock_core::paths::is_forbidden_write_path_with_roots`, plus local checks for
    /// `qoder_cn_home`, credentials, shared-client tokens/DBs, `.app` bundles, and desktop
    /// browser/auth storage.
    pub fn is_forbidden_path(&self, path: &Path) -> bool {
        let gemini_home = self.home_dir.join(".gemini");
        let dsh_home = self.home_dir.join(".dsh");
        if is_forbidden_write_path_with_roots(path, &self.home_dir, &gemini_home, &dsh_home) {
            return true;
        }
        if is_qoder_forbidden_write_path_with_roots(path, &self.home_dir, &self.qoder_home) {
            return true;
        }
        if is_qoder_forbidden_write_path_with_roots(path, &self.home_dir, &self.qoder_cn_home) {
            return true;
        }
        is_qoder_local_forbidden_path(path, &self.home_dir, &self.qoder_home, &self.qoder_cn_home)
    }

    /// Standard search directories for the Qoder CLI binary across macOS, Linux, and Windows.
    ///
    /// Covers `~/.local/bin`, `/opt/homebrew/bin`, `/usr/local/bin`, nvm/fnm/volta/npm/pnpm/bun,
    /// Windows `%LOCALAPPDATA%` / `%USERPROFILE%\.local\bin` / `%APPDATA%\npm`, and
    /// `flock_core::paths::extra_cli_bin_dirs`.
    pub fn cli_bin_search_dirs(&self) -> Vec<PathBuf> {
        let mut dirs = vec![
            self.home_dir.join(".local").join("bin"),
            self.qoder_home.join("entry"),
            self.qoder_home.join("bin"),
        ];

        #[cfg(target_os = "macos")]
        {
            dirs.push(PathBuf::from("/opt/homebrew/bin"));
            dirs.push(PathBuf::from("/usr/local/bin"));
            dirs.push(
                self.home_dir
                    .join("Library")
                    .join("Application Support")
                    .join("fnm")
                    .join("aliases")
                    .join("default")
                    .join("bin"),
            );
            dirs.push(self.home_dir.join("Library").join("pnpm"));
        }

        #[cfg(not(any(target_os = "macos", windows)))]
        {
            dirs.push(PathBuf::from("/usr/local/bin"));
            dirs.push(PathBuf::from("/usr/bin"));
        }

        #[cfg(windows)]
        {
            if let Some(local) = std::env::var_os("LOCALAPPDATA").filter(|v| !v.is_empty()) {
                let la = PathBuf::from(local);
                dirs.push(la.join("Programs").join("Qoder"));
                dirs.push(la.join("Qoder"));
                dirs.push(la.join("Programs").join("QoderCN"));
                dirs.push(la.join("QoderCN"));
                dirs.push(la.join("pnpm"));
            }
            if let Some(appdata) = std::env::var_os("APPDATA").filter(|v| !v.is_empty()) {
                let ad = PathBuf::from(appdata);
                dirs.push(ad.join("npm"));
                dirs.push(ad.join("pnpm"));
            }
        }

        // Cross-platform Node/JS runtime manager directories (nvm, fnm, volta, npm, pnpm, bun).
        dirs.extend(collect_nvm_node_bin_dirs(&self.home_dir));
        dirs.push(
            self.home_dir
                .join(".fnm")
                .join("aliases")
                .join("default")
                .join("bin"),
        );
        dirs.push(
            self.home_dir
                .join(".local")
                .join("share")
                .join("fnm")
                .join("aliases")
                .join("default")
                .join("bin"),
        );
        dirs.push(self.home_dir.join(".volta").join("bin"));
        dirs.push(self.home_dir.join(".npm-global").join("bin"));
        dirs.push(self.home_dir.join(".npm").join("bin"));
        dirs.push(self.home_dir.join(".local").join("share").join("pnpm"));
        dirs.push(self.home_dir.join(".bun").join("bin"));

        dirs.extend(extra_cli_bin_dirs(&self.home_dir));
        dirs
    }

    /// Resolves the Qoder CLI executable path across `$QODERCLI_PATH` (`cli_path_override`),
    /// `path_env`, `extra_bin_dirs`, and (when `include_system_dirs` is `true`) standard platform
    /// and Node/JS version-manager directories.
    pub fn find_cli(
        &self,
        path_env: Option<&str>,
        extra_bin_dirs: &[PathBuf],
        include_system_dirs: bool,
    ) -> Option<PathBuf> {
        if let Some(ref override_path) = self.cli_path_override {
            if is_executable_file(override_path) {
                return Some(override_path.clone());
            }
            if override_path.is_dir()
                && let Some(found) = find_binary_in_dirs(
                    std::slice::from_ref(override_path),
                    QODER_CLI_BINARY_ALIASES,
                    cfg!(windows),
                )
            {
                return Some(found);
            }
        }

        let mut search_dirs = Vec::new();
        if let Some(p) = path_env {
            search_dirs.extend(std::env::split_paths(p));
        }
        search_dirs.extend(extra_bin_dirs.iter().cloned());
        if include_system_dirs {
            search_dirs.extend(self.cli_bin_search_dirs());
        }

        find_binary_in_dirs(&search_dirs, QODER_CLI_BINARY_ALIASES, cfg!(windows))
    }

    /// Discovers bundled `Qoder.app` / `QoderCN.app` resources (`executable`, `qoder-worker-runtime.obf.mjs`).
    pub fn find_app_bundle_resources(&self) -> Option<(PathBuf, PathBuf)> {
        if let Some(ref custom) = self.app_bundle_dir
            && let Some(res) = resolve_bundle_resources_from_root(custom)
        {
            return Some(res);
        }
        None
    }

    /// Finds the best available headless Qoder CLI command (`Standalone` first, then `BundledElectron`).
    pub fn find_qoder_cli(
        &self,
        path_env: Option<&str>,
        extra_bin_dirs: &[PathBuf],
        include_system_dirs: bool,
    ) -> Option<QoderCliCommand> {
        if let Some(executable) = self.find_cli(path_env, extra_bin_dirs, include_system_dirs) {
            return Some(QoderCliCommand::Standalone { executable });
        }
        if include_system_dirs
            && let Some((executable, worker_mjs)) = self.find_app_bundle_resources()
        {
            return Some(QoderCliCommand::BundledElectron {
                executable,
                worker_mjs,
            });
        }
        None
    }
}

fn resolve_bundle_resources_from_root(root: &Path) -> Option<(PathBuf, PathBuf)> {
    const WORKER_REL: &str =
        "app.asar.unpacked/node_modules/@qoder-ai/qoder-agent-sdk/dist/_worker/qoder-worker-runtime.obf.mjs";
    if root
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("app"))
    {
        let contents = root.join("Contents");
        let worker = contents.join("Resources").join(WORKER_REL);
        if !worker.is_file() {
            return None;
        }
        for exe_name in ["Qoder", "QoderCN"] {
            let exe = contents.join("MacOS").join(exe_name);
            if is_executable_file(&exe) {
                return Some((exe, worker));
            }
        }
        return None;
    }

    let base_dir = if root.is_file() { root.parent()? } else { root };
    let worker = base_dir.join("resources").join(WORKER_REL);
    if !worker.is_file() {
        return None;
    }
    if root.is_file() {
        return Some((root.to_path_buf(), worker));
    }
    for exe_name in ["Qoder.exe", "QoderCN.exe"] {
        let exe = base_dir.join(exe_name);
        if exe.is_file() {
            return Some((exe, worker));
        }
    }
    None
}

fn resolve_default_or_cn_home(
    default_qoder: PathBuf,
    qoder_cn_home: &Path,
    matched_cn_cli: bool,
) -> PathBuf {
    if !default_qoder.exists() && (matched_cn_cli || qoder_cn_home.exists()) {
        qoder_cn_home.to_path_buf()
    } else {
        default_qoder
    }
}

fn is_qoder_cn_binary(path: &Path) -> bool {
    path.file_stem()
        .and_then(|s| s.to_str())
        .is_some_and(|stem| stem.eq_ignore_ascii_case("qoderclicn"))
}

fn app_root_exists(path: &Path) -> bool {
    path.is_dir() || path.is_file()
}

fn canonical_or_self(path: &Path) -> PathBuf {
    fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
}

fn find_system_qoder_app(home_dir: &Path) -> Option<PathBuf> {
    #[cfg(target_os = "macos")]
    {
        let candidates = [
            PathBuf::from("/Applications/Qoder.app"),
            home_dir.join("Applications").join("Qoder.app"),
            PathBuf::from("/Applications/QoderCN.app"),
            home_dir.join("Applications").join("QoderCN.app"),
        ];
        candidates.into_iter().find(|p| p.is_dir())
    }
    #[cfg(windows)]
    {
        let mut candidates = Vec::new();
        if let Some(local) = std::env::var_os("LOCALAPPDATA").filter(|v| !v.is_empty()) {
            let la = PathBuf::from(local);
            candidates.push(la.join("Programs").join("Qoder").join("Qoder.exe"));
            candidates.push(la.join("Qoder").join("Qoder.exe"));
            candidates.push(la.join("Programs").join("QoderCN").join("QoderCN.exe"));
            candidates.push(la.join("QoderCN").join("QoderCN.exe"));
        }
        if let Some(pf) = std::env::var_os("ProgramFiles").filter(|v| !v.is_empty()) {
            let pf = PathBuf::from(pf);
            candidates.push(pf.join("Qoder").join("Qoder.exe"));
            candidates.push(pf.join("QoderCN").join("QoderCN.exe"));
        }
        let _ = home_dir;
        candidates.into_iter().find(|p| p.is_file())
    }
    #[cfg(not(any(target_os = "macos", windows)))]
    {
        let _ = home_dir;
        None
    }
}

/// Discovers `<home_dir>/.nvm/versions/node/*/bin` directories sorted newest-version-first.
pub fn collect_nvm_node_bin_dirs(home_dir: &Path) -> Vec<PathBuf> {
    let nvm_root = home_dir.join(".nvm").join("versions").join("node");
    let Ok(entries) = fs::read_dir(&nvm_root) else {
        return Vec::new();
    };
    let mut dirs: Vec<(Vec<u64>, String, PathBuf)> = entries
        .flatten()
        .filter_map(|e| {
            let name = e.file_name().to_string_lossy().into_owned();
            let bin = e.path().join("bin");
            if !bin.is_dir() {
                return None;
            }
            let ver = parse_semver_key(&name);
            Some((ver, name, bin))
        })
        .collect();
    dirs.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| b.1.cmp(&a.1)));
    dirs.into_iter().map(|(_, _, p)| p).collect()
}

fn parse_semver_key(raw: &str) -> Vec<u64> {
    let stripped = raw.trim().trim_start_matches(['v', 'V']);
    let nums: Vec<u64> = stripped
        .split('.')
        .filter_map(|seg| seg.parse::<u64>().ok())
        .collect();
    if nums.is_empty() { vec![0] } else { nums }
}

fn is_qoder_local_forbidden_path(
    path: &Path,
    home_dir: &Path,
    qoder_home: &Path,
    qoder_cn_home: &Path,
) -> bool {
    let case_insensitive = cfg!(any(windows, target_os = "macos"));
    let cand = normalize_cmp_path(path, case_insensitive);

    // Explicitly block any `.app` bundle path regardless of platform.
    if cand.split('/').any(|seg| {
        let bytes = seg.as_bytes();
        bytes.len() > 4 && bytes[bytes.len() - 4..].eq_ignore_ascii_case(b".app")
    }) {
        return true;
    }

    let roots = [
        qoder_home.to_path_buf(),
        qoder_cn_home.to_path_buf(),
        home_dir.join(".qoder"),
        home_dir.join(".qoder-cn"),
    ];
    for root in &roots {
        let cred_dir = normalize_cmp_path(&root.join("credentials"), case_insensitive);
        if cand == cred_dir || cand.starts_with(&format!("{cred_dir}/")) {
            return true;
        }
        let shared_bin = normalize_cmp_path(&root.join("shared_client").join("bin"), case_insensitive);
        if cand == shared_bin || cand.starts_with(&format!("{shared_bin}/")) {
            return true;
        }
        let machine_token = normalize_cmp_path(
            &root
                .join("shared_client")
                .join("cache")
                .join("machine_token.json"),
            case_insensitive,
        );
        if cand == machine_token {
            return true;
        }
        let db_dir = normalize_cmp_path(
            &root.join("shared_client").join("cache").join("db"),
            case_insensitive,
        );
        if let Some(file) = cand.strip_prefix(&format!("{db_dir}/"))
            && !file.contains('/')
            && file.to_ascii_lowercase().starts_with("local.db")
        {
            return true;
        }
        for lock_file in [".auth.json.lock", ".shared-login.json.lock"] {
            let lock_path = normalize_cmp_path(&root.join(lock_file), case_insensitive);
            if cand == lock_path {
                return true;
            }
        }
    }

    // Desktop IDE browser/auth storage under Application Support / AppData / .config.
    for app_name in ["Qoder", "QoderCN"] {
        let app_dirs = [
            home_dir
                .join("Library")
                .join("Application Support")
                .join(app_name),
            home_dir.join("AppData").join("Roaming").join(app_name),
            home_dir.join(".config").join(app_name),
        ];
        for dir in &app_dirs {
            let dir_cmp = normalize_cmp_path(dir, case_insensitive);
            let Some(rel) = cand.strip_prefix(&format!("{dir_cmp}/")) else {
                continue;
            };
            let first_seg = rel.split('/').next().unwrap_or("").to_ascii_lowercase();
            if QODER_DESKTOP_SENSITIVE_ENTRIES.contains(&first_seg.as_str()) {
                return true;
            }
        }
    }

    false
}

fn normalize_cmp_path(path: &Path, case_insensitive: bool) -> String {
    use std::path::Component;
    let mut lex = PathBuf::new();
    for comp in path.components() {
        match comp {
            Component::CurDir => {}
            Component::ParentDir => {
                if !lex.pop() {
                    lex.push(comp.as_os_str());
                }
            }
            other => lex.push(other.as_os_str()),
        }
    }
    let resolved = fs::canonicalize(&lex).unwrap_or(lex);
    let mut s = resolved.to_string_lossy().replace('\\', "/");
    while s.len() > 1 && s.ends_with('/') {
        s.pop();
    }
    if case_insensitive {
        s.to_ascii_lowercase()
    } else {
        s
    }
}

/// Environment-rooted Zero-Interference forbidden write path check for Qoder & Flock.
pub fn is_forbidden_path(path: &Path) -> bool {
    let layout = QoderLayout::from_env();
    is_forbidden_write_path(path) || layout.is_forbidden_path(path)
}

/// Expands a leading `~`, `~/...`, or `~\...` safely against `home_dir`.
pub fn expand_tilde_with_home(raw: &str, home_dir: &Path) -> PathBuf {
    let trimmed = raw.trim();
    if trimmed == "~" {
        return home_dir.to_path_buf();
    }
    if let Some(rest) = trimmed
        .strip_prefix("~/")
        .or_else(|| trimmed.strip_prefix("~\\"))
    {
        let mut out = home_dir.to_path_buf();
        for seg in rest.split(['/', '\\']) {
            if !seg.is_empty() && seg != "." {
                out.push(seg);
            }
        }
        return out;
    }
    PathBuf::from(trimmed)
}

fn expand_tilde_path(path: &Path, home_dir: &Path) -> PathBuf {
    match path.to_str() {
        Some(s) if s == "~" || s.starts_with("~/") || s.starts_with("~\\") => {
            expand_tilde_with_home(s, home_dir)
        }
        _ => path.to_path_buf(),
    }
}

fn expand_tilde_os(raw: &OsString, home_dir: &Path) -> PathBuf {
    match raw.to_str() {
        Some(s) => expand_tilde_with_home(s, home_dir),
        None => PathBuf::from(raw),
    }
}

/// Validates that `id` is a safe Qoder session identifier (rejects path traversal/separators/NUL).
pub fn validate_session_id(id: &str) -> bool {
    let trimmed = id.trim();
    !trimmed.is_empty()
        && trimmed.len() <= 200
        && trimmed != "."
        && trimmed != ".."
        && !trimmed.contains('/')
        && !trimmed.contains('\\')
        && !trimmed.contains('\0')
        && !trimmed.contains("..")
}

/// Returns `true` if `path` is an existing regular executable file.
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

/// Returns `true` if `path` has a `.cmd` or `.bat` extension (case-insensitive).
pub fn is_windows_batch_file(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|ext| ext.eq_ignore_ascii_case("cmd") || ext.eq_ignore_ascii_case("bat"))
}

/// Searches `dirs` in priority order for any binary in `names`.
///
/// When `windows_mode` is `true`, probes `.exe`, `.cmd`, `.bat`, `.com` (skipping extensionless
/// POSIX shims that cannot be executed natively on Windows).
pub fn find_binary_in_dirs(
    dirs: &[PathBuf],
    names: &[&str],
    windows_mode: bool,
) -> Option<PathBuf> {
    let mut seen = HashSet::new();
    let unique_dirs: Vec<&PathBuf> = dirs
        .iter()
        .filter(|d| !d.as_os_str().is_empty() && seen.insert((*d).clone()))
        .collect();

    for name in names {
        for dir in &unique_dirs {
            if windows_mode {
                let has_ext = Path::new(name).extension().is_some();
                if has_ext {
                    let cand = dir.join(name);
                    if cand.is_file() {
                        return Some(cand);
                    }
                } else {
                    for ext in [".exe", ".cmd", ".bat", ".com"] {
                        let cand = dir.join(format!("{name}{ext}"));
                        if cand.is_file() {
                            return Some(cand);
                        }
                    }
                }
            } else {
                let cand = dir.join(name);
                if is_executable_file(&cand) {
                    return Some(cand);
                }
            }
        }
    }
    None
}

fn collect_cmd_tokens(content: &str) -> Vec<&str> {
    let mut tokens = Vec::new();
    let mut rest = content;
    while let Some(start) = rest.find('"') {
        let after = &rest[start + 1..];
        if let Some(end) = after.find('"') {
            tokens.push(&after[..end]);
            rest = &after[end + 1..];
        } else {
            break;
        }
    }
    tokens.extend(content.split_whitespace());
    tokens
}

fn resolve_dp0_target(
    cmd_dir: &Path,
    tokens: &[&str],
    extensions: &[&str],
    skip_file_names: &[&str],
) -> Option<PathBuf> {
    for tok in tokens {
        let clean = tok.trim_matches('"').trim();
        let lower = clean.to_ascii_lowercase();
        if !extensions.iter().any(|ext| lower.ends_with(ext)) {
            continue;
        }
        let rel = if let Some(idx) = lower.find("%dp0%") {
            &clean[idx + 5..]
        } else if let Some(idx) = lower.find("%~dp0") {
            &clean[idx + 5..]
        } else {
            continue;
        };

        let mut candidate = cmd_dir.to_path_buf();
        for seg in rel.split(['\\', '/']) {
            match seg {
                "" | "." => {}
                ".." => {
                    candidate.pop();
                }
                other => candidate.push(other),
            }
        }
        if candidate.is_file() {
            let skipped = candidate
                .file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|name| {
                    skip_file_names
                        .iter()
                        .any(|skip| name.eq_ignore_ascii_case(skip))
                });
            if !skipped {
                return Some(candidate);
            }
        }
    }
    None
}

/// Unwraps a Windows `.cmd`/`.bat` shim directly to a native executable (`node.exe <script>` or
/// `<target>.exe`) so BatBadBut (`\r`/`\n` rejection in batch arguments) never blocks multiline
/// prompts (aligned with `flock-adapter-claude`).
pub fn unwrap_windows_cmd_shim(
    cmd_path: &Path,
    search_dirs: &[PathBuf],
    windows_mode: bool,
) -> Option<(PathBuf, Vec<String>)> {
    let cmd_dir = cmd_path.parent()?;
    let bytes = fs::read(cmd_path).ok()?;
    let limit = bytes.len().min(32 * 1024);
    let content = String::from_utf8_lossy(&bytes[..limit]);
    let tokens = collect_cmd_tokens(&content);

    if content.to_ascii_lowercase().contains("node")
        && let Some(script) = resolve_dp0_target(cmd_dir, &tokens, &[".js", ".mjs", ".cjs"], &[])
    {
        let local_node = cmd_dir.join(if windows_mode { "node.exe" } else { "node" });
        let node_bin = if (windows_mode && local_node.is_file())
            || (!windows_mode && is_executable_file(&local_node))
        {
            local_node
        } else {
            find_binary_in_dirs(search_dirs, &["node"], windows_mode)?
        };
        return Some((node_bin, vec![script.to_string_lossy().into_owned()]));
    }

    let exe = resolve_dp0_target(
        cmd_dir,
        &tokens,
        &[".exe", ".com"],
        &["node.exe", "node.com"],
    )?;
    Some((exe, Vec::new()))
}
