//! Single source of truth for CodeBuddy (`CodeBuddy CN` + `CodeBuddy` International,
//! Desktop App + CLI) filesystem layout, parameterized 4-peer model, dynamic `--cli`
//! capability probe, `.cmd` shim unwrapping, and Zero-Interference guards.

use flock_core::paths::{
    codebuddy_cn_home, codebuddy_extension_data_dir, codebuddy_home, extra_cli_bin_dirs,
    is_codebuddy_forbidden_write_path_with_roots, is_forbidden_write_path,
    is_forbidden_write_path_with_roots, user_home_dir,
};
use flock_core::{HarnessKind, HarnessTarget};
use flock_installer::{HarnessDescriptor, HarnessIntegrationKind, InstallerPaths};
use std::collections::HashSet;
use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

/// Unified SessionGraph source identifier shared across all 4 CodeBuddy peers.
pub const CODEBUDDY_SESSIONGRAPH_SOURCE_ID: &str = "codebuddy";

/// Unified SessionGraph display name shared across all 4 CodeBuddy peers.
pub const CODEBUDDY_SESSIONGRAPH_DISPLAY_NAME: &str = "CodeBuddy";

/// Canonical Domestic CodeBuddy CN CLI binary name (`buddycn`).
pub const CODEBUDDY_CN_CLI_BINARY: &str = "buddycn";

/// Canonical International CodeBuddy CLI binary name (`buddy`).
pub const CODEBUDDY_CLI_BINARY: &str = "buddy";

/// Supported International CodeBuddy CLI binary aliases in discovery priority order.
pub const CODEBUDDY_CLI_BINARY_ALIASES: &[&str] = &["buddy", "codebuddy", "cbc"];

/// macOS bundle identifier for CodeBuddy CN Desktop IDE (`CodeBuddy CN.app`).
pub const CODEBUDDY_CN_MACOS_BUNDLE_ID: &str = "com.tencent.codebuddycn";

/// macOS bundle identifier for CodeBuddy International Desktop IDE (`CodeBuddy.app`).
pub const CODEBUDDY_MACOS_BUNDLE_ID: &str = "com.tencent.codebuddy";

const CLI_PROBE_TIMEOUT: Duration = Duration::from_secs(5);

/// Regional edition of CodeBuddy.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CodeBuddyVariant {
    Cn,
    International,
}

impl CodeBuddyVariant {
    pub const fn app_bundle_name(self) -> &'static str {
        match self {
            Self::Cn => "CodeBuddy CN.app",
            Self::International => "CodeBuddy.app",
        }
    }

    pub const fn app_data_folder_name(self) -> &'static str {
        match self {
            Self::Cn => "CodeBuddy CN",
            Self::International => "CodeBuddy",
        }
    }

    pub const fn macos_bundle_id(self) -> &'static str {
        match self {
            Self::Cn => CODEBUDDY_CN_MACOS_BUNDLE_ID,
            Self::International => CODEBUDDY_MACOS_BUNDLE_ID,
        }
    }
}

/// Surface channel for a CodeBuddy peer (Desktop App vs CLI).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CodeBuddyChannel {
    App,
    Cli,
}

/// Parameterized peer identity covering all 4 CodeBuddy peers (`Variant` x `Channel`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CodeBuddyPeer {
    CodeBuddyCn,
    CodeBuddyCnCli,
    CodeBuddy,
    CodeBuddyCli,
}

impl CodeBuddyPeer {
    /// All 4 CodeBuddy peers in canonical registry order.
    pub const ALL: [CodeBuddyPeer; 4] = [
        Self::CodeBuddyCn,
        Self::CodeBuddyCnCli,
        Self::CodeBuddy,
        Self::CodeBuddyCli,
    ];

    pub const fn from_variant_channel(
        variant: CodeBuddyVariant,
        channel: CodeBuddyChannel,
    ) -> Self {
        match (variant, channel) {
            (CodeBuddyVariant::Cn, CodeBuddyChannel::App) => Self::CodeBuddyCn,
            (CodeBuddyVariant::Cn, CodeBuddyChannel::Cli) => Self::CodeBuddyCnCli,
            (CodeBuddyVariant::International, CodeBuddyChannel::App) => Self::CodeBuddy,
            (CodeBuddyVariant::International, CodeBuddyChannel::Cli) => Self::CodeBuddyCli,
        }
    }

    pub const fn variant(self) -> CodeBuddyVariant {
        match self {
            Self::CodeBuddyCn | Self::CodeBuddyCnCli => CodeBuddyVariant::Cn,
            Self::CodeBuddy | Self::CodeBuddyCli => CodeBuddyVariant::International,
        }
    }

    pub const fn channel(self) -> CodeBuddyChannel {
        match self {
            Self::CodeBuddyCn | Self::CodeBuddy => CodeBuddyChannel::App,
            Self::CodeBuddyCnCli | Self::CodeBuddyCli => CodeBuddyChannel::Cli,
        }
    }

    pub const fn is_cli(self) -> bool {
        matches!(self.channel(), CodeBuddyChannel::Cli)
    }

    pub const fn is_app(self) -> bool {
        matches!(self.channel(), CodeBuddyChannel::App)
    }

    pub const fn supports_gui(self) -> bool {
        self.is_app()
    }

    pub const fn supports_cli(self) -> bool {
        self.is_cli()
    }

    pub const fn peer_id(self) -> &'static str {
        match self {
            Self::CodeBuddyCn => "codebuddy_cn",
            Self::CodeBuddyCnCli => "codebuddy_cn_cli",
            Self::CodeBuddy => "codebuddy",
            Self::CodeBuddyCli => "codebuddy_cli",
        }
    }

    pub const fn display_name(self) -> &'static str {
        match self {
            Self::CodeBuddyCn => "CodeBuddy CN",
            Self::CodeBuddyCnCli => "CodeBuddy CN CLI",
            Self::CodeBuddy => "CodeBuddy",
            Self::CodeBuddyCli => "CodeBuddy CLI",
        }
    }

    pub const fn harness_kind(self) -> HarnessKind {
        match self {
            Self::CodeBuddyCn => HarnessKind::CodeBuddyCn,
            Self::CodeBuddyCnCli => HarnessKind::CodeBuddyCnCli,
            Self::CodeBuddy => HarnessKind::CodeBuddy,
            Self::CodeBuddyCli => HarnessKind::CodeBuddyCli,
        }
    }

    pub const fn harness_target(self) -> HarnessTarget {
        match self {
            Self::CodeBuddyCn => HarnessTarget::CodeBuddyCn,
            Self::CodeBuddyCnCli => HarnessTarget::CodeBuddyCnCli,
            Self::CodeBuddy => HarnessTarget::CodeBuddy,
            Self::CodeBuddyCli => HarnessTarget::CodeBuddyCli,
        }
    }

    pub const fn cli_binary(self) -> Option<&'static str> {
        match self {
            Self::CodeBuddyCn | Self::CodeBuddy => None,
            Self::CodeBuddyCnCli => Some(CODEBUDDY_CN_CLI_BINARY),
            Self::CodeBuddyCli => Some(CODEBUDDY_CLI_BINARY),
        }
    }

    pub const fn cli_binary_aliases(self) -> &'static [&'static str] {
        match self {
            Self::CodeBuddyCn | Self::CodeBuddy => &[],
            Self::CodeBuddyCnCli => &[CODEBUDDY_CN_CLI_BINARY],
            Self::CodeBuddyCli => CODEBUDDY_CLI_BINARY_ALIASES,
        }
    }

    /// Returns the paired CLI peer for an App peer (or `self` if already CLI).
    pub const fn sibling_cli_peer(self) -> Self {
        match self {
            Self::CodeBuddyCn | Self::CodeBuddyCnCli => Self::CodeBuddyCnCli,
            Self::CodeBuddy | Self::CodeBuddyCli => Self::CodeBuddyCli,
        }
    }

    pub const fn harness_descriptor(self) -> HarnessDescriptor {
        HarnessDescriptor {
            id: self.peer_id(),
            peer_id: self.peer_id(),
            name: self.display_name(),
            target: self.harness_target(),
            cli_binary: self.cli_binary(),
            cli_binary_aliases: self.cli_binary_aliases(),
            supports_gui: self.supports_gui(),
            supports_cli: self.supports_cli(),
            integration: HarnessIntegrationKind::ExternalAdapter,
        }
    }

    pub fn from_peer_id(id: &str) -> Option<Self> {
        match id.trim() {
            "codebuddy_cn" => Some(Self::CodeBuddyCn),
            "codebuddy_cn_cli" => Some(Self::CodeBuddyCnCli),
            "codebuddy" => Some(Self::CodeBuddy),
            "codebuddy_cli" => Some(Self::CodeBuddyCli),
            _ => None,
        }
    }

    pub const fn from_harness_kind(kind: HarnessKind) -> Option<Self> {
        match kind {
            HarnessKind::CodeBuddyCn => Some(Self::CodeBuddyCn),
            HarnessKind::CodeBuddyCnCli => Some(Self::CodeBuddyCnCli),
            HarnessKind::CodeBuddy => Some(Self::CodeBuddy),
            HarnessKind::CodeBuddyCli => Some(Self::CodeBuddyCli),
            _ => None,
        }
    }

    pub const fn from_harness_target(target: HarnessTarget) -> Option<Self> {
        match target {
            HarnessTarget::CodeBuddyCn => Some(Self::CodeBuddyCn),
            HarnessTarget::CodeBuddyCnCli => Some(Self::CodeBuddyCnCli),
            HarnessTarget::CodeBuddy => Some(Self::CodeBuddy),
            HarnessTarget::CodeBuddyCli => Some(Self::CodeBuddyCli),
            _ => None,
        }
    }
}

/// Result of probing whether a CodeBuddy CLI binary supports headless `--cli` / `-p stream-json`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CodeBuddyCliCapability {
    /// IDE app wrapper (`buddycn`, newer `buddy`, `code`) that accepts `--cli -- -p ...`.
    IdeWrapperWithCliFlag,
    /// Standalone CLI (`codebuddy`, `cbc`, etc.) that accepts `-p --output-format stream-json` directly.
    StandaloneDirectCli,
    /// Older IDE app wrapper (e.g. `CodeBuddy.app` 1.106.1 `buddy`) that lacks headless `--cli` / `-p`.
    UnsupportedIdeWrapper,
}

impl CodeBuddyCliCapability {
    pub const fn supports_headless(self) -> bool {
        !matches!(self, Self::UnsupportedIdeWrapper)
    }
}

/// Shared CodeBuddy extension data layer (`~/.codebuddy/`) and per-edition IDE shell roots.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CodeBuddyLayout {
    pub home_dir: PathBuf,
    pub codebuddy_home: PathBuf,
    pub codebuddy_cn_home: PathBuf,
    pub app_data_dir_cn: PathBuf,
    pub app_data_dir_intl: PathBuf,
    pub ext_data_dir: PathBuf,
}

impl CodeBuddyLayout {
    /// Resolves layout from environment variables (`CODEBUDDY_HOME`, `CODEBUDDY_CN_HOME`,
    /// `APPDATA`, `XDG_CONFIG_HOME`, `HOME`/`USERPROFILE`).
    pub fn from_env() -> Self {
        let home_dir = user_home_dir();
        let cb_home = match std::env::var_os("CODEBUDDY_HOME").filter(|v| !v.is_empty()) {
            Some(raw) => expand_tilde_os(&raw, &home_dir),
            None => codebuddy_home(),
        };
        let cb_cn_home = match std::env::var_os("CODEBUDDY_CN_HOME").filter(|v| !v.is_empty()) {
            Some(raw) => expand_tilde_os(&raw, &home_dir),
            None => codebuddy_cn_home(),
        };
        let app_data_dir_cn = resolve_app_support_dir(&home_dir, "CodeBuddy CN", true);
        let app_data_dir_intl = resolve_app_support_dir(&home_dir, "CodeBuddy", true);
        let ext_data_dir = codebuddy_extension_data_dir();

        Self {
            home_dir,
            codebuddy_home: cb_home,
            codebuddy_cn_home: cb_cn_home,
            app_data_dir_cn,
            app_data_dir_intl,
            ext_data_dir,
        }
    }

    /// Constructs a hermetic layout with explicit `(home_dir, codebuddy_home, codebuddy_cn_home)` roots.
    pub fn from_roots(
        home_dir: impl Into<PathBuf>,
        codebuddy_home_dir: impl Into<PathBuf>,
        codebuddy_cn_home_dir: impl Into<PathBuf>,
    ) -> Self {
        let home_dir = home_dir.into();
        let codebuddy_home = expand_tilde_path(&codebuddy_home_dir.into(), &home_dir);
        let codebuddy_cn_home = expand_tilde_path(&codebuddy_cn_home_dir.into(), &home_dir);
        let app_data_dir_cn = resolve_app_support_dir(&home_dir, "CodeBuddy CN", false);
        let app_data_dir_intl = resolve_app_support_dir(&home_dir, "CodeBuddy", false);
        let ext_data_dir = resolve_app_support_dir(&home_dir, "CodeBuddyExtension", false);
        Self {
            home_dir,
            codebuddy_home,
            codebuddy_cn_home,
            app_data_dir_cn,
            app_data_dir_intl,
            ext_data_dir,
        }
    }

    /// Constructs a hermetic layout from `codebuddy_home`, deriving `home_dir` from its parent.
    pub fn from_codebuddy_home(codebuddy_home_dir: impl Into<PathBuf>) -> Self {
        let codebuddy_home = codebuddy_home_dir.into();
        let home_dir = codebuddy_home
            .parent()
            .map(Path::to_path_buf)
            .unwrap_or_else(|| codebuddy_home.clone());
        let codebuddy_cn_home = home_dir.join(".codebuddycn");
        Self::from_roots(home_dir, codebuddy_home, codebuddy_cn_home)
    }

    /// Constructs a layout aligned with [`InstallerPaths`].
    ///
    /// In hermetic sandbox mode (`paths.path_env.is_none()`), host env vars (`CODEBUDDY_HOME`,
    /// `CODEBUDDY_CN_HOME`, `APPDATA`, `XDG_CONFIG_HOME`) are ignored so tests stay isolated.
    pub fn from_installer_paths(paths: &InstallerPaths) -> Self {
        let use_env = paths.path_env.is_some();
        let cb_home = if use_env {
            std::env::var_os("CODEBUDDY_HOME")
                .filter(|v| !v.is_empty())
                .map(|raw| expand_tilde_os(&raw, &paths.home_dir))
                .unwrap_or_else(|| paths.home_dir.join(".codebuddy"))
        } else {
            paths.home_dir.join(".codebuddy")
        };
        let cb_cn_home = if use_env {
            std::env::var_os("CODEBUDDY_CN_HOME")
                .filter(|v| !v.is_empty())
                .map(|raw| expand_tilde_os(&raw, &paths.home_dir))
                .unwrap_or_else(|| paths.home_dir.join(".codebuddycn"))
        } else {
            paths.home_dir.join(".codebuddycn")
        };

        Self {
            home_dir: paths.home_dir.clone(),
            codebuddy_home: cb_home,
            codebuddy_cn_home: cb_cn_home,
            app_data_dir_cn: resolve_app_support_dir(&paths.home_dir, "CodeBuddy CN", use_env),
            app_data_dir_intl: resolve_app_support_dir(&paths.home_dir, "CodeBuddy", use_env),
            ext_data_dir: resolve_app_support_dir(&paths.home_dir, "CodeBuddyExtension", use_env),
        }
    }

    /// Shared MCP config across all 4 CodeBuddy peers (`~/.codebuddy/mcp.json`).
    pub fn mcp_json_path(&self) -> PathBuf {
        self.codebuddy_home.join("mcp.json")
    }

    /// Shared permissions/settings file across all 4 CodeBuddy peers (`~/.codebuddy/settings.json`).
    pub fn settings_path(&self) -> PathBuf {
        self.codebuddy_home.join("settings.json")
    }

    /// Shared canonical writable skills directory (`~/.codebuddy/skills`).
    pub fn skills_dir(&self) -> PathBuf {
        self.codebuddy_home.join("skills")
    }

    /// Shared SQLite conversation database (`~/.codebuddy/codebuddy.db`), strictly read-only.
    pub fn db_path(&self) -> PathBuf {
        self.codebuddy_home.join("codebuddy.db")
    }

    /// Shared JSONL transcripts directory (`~/.codebuddy/projects`).
    pub fn projects_dir(&self) -> PathBuf {
        self.codebuddy_home.join("projects")
    }

    /// Shared IDE CLI symlink directory (`~/.codebuddy/bin`).
    pub fn bin_dir(&self) -> PathBuf {
        self.codebuddy_home.join("bin")
    }

    /// IDE shell runs directory (`~/.codebuddycn/ide-runs` for CN, `~/.codebuddy/ide-runs` for Intl).
    pub fn ide_runs_dir(&self, variant: CodeBuddyVariant) -> PathBuf {
        match variant {
            CodeBuddyVariant::Cn => self.codebuddy_cn_home.join("ide-runs"),
            CodeBuddyVariant::International => self.codebuddy_home.join("ide-runs"),
        }
    }

    pub fn app_data_dir(&self, variant: CodeBuddyVariant) -> &Path {
        match variant {
            CodeBuddyVariant::Cn => &self.app_data_dir_cn,
            CodeBuddyVariant::International => &self.app_data_dir_intl,
        }
    }

    /// Returns `true` when edition-specific Desktop App shell directories exist on disk.
    pub fn has_app_shell_dir(&self, variant: CodeBuddyVariant) -> bool {
        match variant {
            CodeBuddyVariant::Cn => {
                self.codebuddy_cn_home.is_dir() || self.app_data_dir_cn.is_dir()
            }
            CodeBuddyVariant::International => self.app_data_dir_intl.is_dir(),
        }
    }

    /// Hard Zero-Interference Redline check against this layout's roots.
    ///
    /// Rejects:
    /// - Any macOS `*.app` / `*.app/...` bundle path
    /// - `~/.gemini/config/config.json`, `$DSH_HOME/sessiongraph/index.db*`, `$DSH_HOME/profiles/*/cordis.yml`
    /// - `codebuddy.db*`, `ide-acp/`, `ide-runs/`, `CodeBuddyExtension/**`, `*/Data/Public/auth`
    pub fn is_forbidden_path(&self, path: &Path) -> bool {
        let gemini_home = self.home_dir.join(".gemini");
        let dsh_home = self.home_dir.join(".dsh");
        if is_forbidden_write_path_with_roots(path, &self.home_dir, &gemini_home, &dsh_home) {
            return true;
        }
        if is_codebuddy_forbidden_write_path_with_roots(
            path,
            &self.home_dir,
            &self.codebuddy_home,
            &self.codebuddy_cn_home,
        ) {
            return true;
        }
        let case_insensitive = cfg!(any(windows, target_os = "macos"));
        let cand_lex = normalize_cmp_path(path, case_insensitive);
        let cand_canon = normalize_cmp_path(&canonicalize_best_effort(path), case_insensitive);
        let extra_forbidden = [
            self.ext_data_dir.clone(),
            self.app_data_dir_cn
                .join("Data")
                .join("Public")
                .join("auth"),
            self.app_data_dir_intl
                .join("Data")
                .join("Public")
                .join("auth"),
        ];
        for root in &extra_forbidden {
            let root_lex = normalize_cmp_path(root, case_insensitive);
            let root_canon = normalize_cmp_path(&canonicalize_best_effort(root), case_insensitive);
            if path_at_or_under(&cand_lex, &root_lex)
                || path_at_or_under(&cand_canon, &root_lex)
                || path_at_or_under(&cand_lex, &root_canon)
                || path_at_or_under(&cand_canon, &root_canon)
            {
                return true;
            }
        }
        false
    }

    /// Standard Desktop App bundle/executable candidates for the given CodeBuddy variant.
    pub fn app_bundle_candidates(&self, variant: CodeBuddyVariant) -> Vec<PathBuf> {
        let mut out = Vec::new();
        #[cfg(target_os = "macos")]
        {
            let app_name = variant.app_bundle_name();
            out.push(PathBuf::from("/Applications").join(app_name));
            out.push(self.home_dir.join("Applications").join(app_name));
        }
        #[cfg(target_os = "windows")]
        {
            let folder = variant.app_data_folder_name();
            let exe_name = format!("{folder}.exe");
            let slug = match variant {
                CodeBuddyVariant::Cn => "codebuddy-cn",
                CodeBuddyVariant::International => "codebuddy",
            };
            if let Some(local) = std::env::var_os("LOCALAPPDATA").filter(|v| !v.is_empty()) {
                let local = PathBuf::from(local);
                out.push(local.join("Programs").join(folder).join(&exe_name));
                out.push(local.join("Programs").join(slug).join(&exe_name));
                out.push(local.join(folder).join(&exe_name));
            }
            if let Some(pf) = std::env::var_os("ProgramFiles").filter(|v| !v.is_empty()) {
                let pf = PathBuf::from(pf);
                out.push(pf.join(folder).join(&exe_name));
            }
        }
        #[cfg(not(any(target_os = "macos", target_os = "windows")))]
        {
            let slug = match variant {
                CodeBuddyVariant::Cn => "codebuddy-cn",
                CodeBuddyVariant::International => "codebuddy",
            };
            out.push(PathBuf::from("/opt").join(slug).join(slug));
            out.push(self.home_dir.join(".local").join("share").join(slug));
        }
        out
    }

    /// Finds an installed CodeBuddy Desktop App bundle/executable on disk.
    pub fn find_app_bundle(
        &self,
        variant: CodeBuddyVariant,
        explicit_override: Option<&Path>,
    ) -> Option<PathBuf> {
        if let Some(explicit) = explicit_override {
            if explicit.exists() {
                return Some(explicit.to_path_buf());
            }
            #[cfg(target_os = "macos")]
            {
                let app_name = variant.app_bundle_name();
                if explicit == Path::new("/Applications").join(app_name) {
                    let user_app = self.home_dir.join("Applications").join(app_name);
                    if user_app.exists() {
                        return Some(user_app);
                    }
                }
            }
            return None;
        }
        self.app_bundle_candidates(variant)
            .into_iter()
            .find(|p| p.exists())
    }

    /// Standard CLI search directories (`~/.codebuddy/bin`, `~/.local/bin`, Homebrew, npm global, etc.).
    pub fn cli_bin_search_dirs(&self) -> Vec<PathBuf> {
        let mut dirs = vec![
            self.bin_dir(),
            self.home_dir.join(".codebuddy").join("bin"),
            self.home_dir.join(".local").join("bin"),
        ];

        #[cfg(target_os = "macos")]
        {
            dirs.push(PathBuf::from("/usr/local/bin"));
            dirs.push(PathBuf::from("/opt/homebrew/bin"));
        }

        #[cfg(target_os = "windows")]
        {
            if let Some(local) = std::env::var_os("LOCALAPPDATA").filter(|v| !v.is_empty()) {
                let local = PathBuf::from(local);
                dirs.push(local.join("Programs").join("codebuddy"));
                dirs.push(local.join("Programs").join("CodeBuddy"));
                dirs.push(local.join("Programs").join("CodeBuddy CN"));
            }
        }

        #[cfg(not(any(target_os = "macos", target_os = "windows")))]
        {
            dirs.push(PathBuf::from("/usr/local/bin"));
            dirs.push(PathBuf::from("/usr/bin"));
        }

        dirs.extend(extra_cli_bin_dirs(&self.home_dir));
        dirs
    }

    /// App-bundled CLI wrapper directories (`CodeBuddy*.app/Contents/Resources/app/bin`).
    pub fn app_bundled_bin_dirs(&self, variant: CodeBuddyVariant) -> Vec<PathBuf> {
        let mut dirs = Vec::new();
        #[cfg(target_os = "macos")]
        {
            for app in self.app_bundle_candidates(variant) {
                dirs.push(app.join("Contents").join("Resources").join("app").join("bin"));
            }
        }
        #[cfg(target_os = "windows")]
        {
            for exe in self.app_bundle_candidates(variant) {
                if let Some(parent) = exe.parent() {
                    dirs.push(parent.join("resources").join("app").join("bin"));
                }
            }
        }
        dirs
    }

    /// Resolves the CLI executable path for `variant`:
    /// - `Cn` (`codebuddy_cn_cli`): searches `buddycn` in `path_env`, `extra_bin_dirs`, and (when
    ///   `include_system_dirs` is true) `cli_bin_search_dirs()` + `app_bundled_bin_dirs(Cn)` (`buddycn` / `code`).
    /// - `International` (`codebuddy_cli`): searches `buddy`, `codebuddy`, `cbc` in `path_env`,
    ///   `extra_bin_dirs`, and (when `include_system_dirs` is true) `cli_bin_search_dirs()` +
    ///   `app_bundled_bin_dirs(International)` (`buddy` / `code`).
    pub fn find_cli_binary(
        &self,
        variant: CodeBuddyVariant,
        path_env: Option<&str>,
        extra_bin_dirs: &[PathBuf],
        include_system_dirs: bool,
    ) -> Option<PathBuf> {
        let mut primary_dirs = Vec::new();
        if let Some(p) = path_env {
            primary_dirs.extend(std::env::split_paths(p));
        }
        primary_dirs.extend(extra_bin_dirs.iter().cloned());
        if include_system_dirs {
            primary_dirs.extend(self.cli_bin_search_dirs());
        }

        let aliases: &[&str] = match variant {
            CodeBuddyVariant::Cn => &[CODEBUDDY_CN_CLI_BINARY],
            CodeBuddyVariant::International => CODEBUDDY_CLI_BINARY_ALIASES,
        };
        for bin in aliases {
            if let Some(found) = find_binary_in_dirs(bin, &primary_dirs, cfg!(windows)) {
                return Some(found);
            }
        }

        if include_system_dirs {
            let bundled_dirs = self.app_bundled_bin_dirs(variant);
            let bundled_names: &[&str] = match variant {
                CodeBuddyVariant::Cn => &[CODEBUDDY_CN_CLI_BINARY, "code"],
                CodeBuddyVariant::International => &[CODEBUDDY_CLI_BINARY, "code"],
            };
            for bin in bundled_names {
                if let Some(found) = find_binary_in_dirs(bin, &bundled_dirs, cfg!(windows)) {
                    return Some(found);
                }
            }
        }

        None
    }

    /// Combined search directories used for Windows `.cmd`/`.bat` shim unwrapping (`node` lookup).
    pub fn all_bin_search_dirs(&self, variant: CodeBuddyVariant) -> Vec<PathBuf> {
        let mut dirs = self.cli_bin_search_dirs();
        dirs.extend(self.app_bundled_bin_dirs(variant));
        dirs
    }
}

/// Probes whether `bin_path` supports headless `--cli -- -p ...`, standalone `-p ...`, or is an
/// older IDE wrapper (`CodeBuddy.app` 1.106.1 `buddy`) lacking headless `--cli`.
pub fn probe_cli_capability(bin_path: &Path) -> CodeBuddyCliCapability {
    probe_cli_capability_with_dirs(bin_path, &[])
}

/// Probes CLI capability, using `search_dirs` when unwrapping `.cmd`/`.bat` shims on Windows.
pub fn probe_cli_capability_with_dirs(
    bin_path: &Path,
    search_dirs: &[PathBuf],
) -> CodeBuddyCliCapability {
    // 1. Fast static check on `<app>/Contents/Resources/app/out/cli.js` (or `resources/app/out/cli.js`)
    if let Some(cli_js) = resolve_app_cli_js_path(bin_path)
        && let Ok(bytes) = fs::read(&cli_js)
    {
        return if bytes_contains_subslice(&bytes, b"--cli") {
            CodeBuddyCliCapability::IdeWrapperWithCliFlag
        } else {
            CodeBuddyCliCapability::UnsupportedIdeWrapper
        };
    }

    // 2. Probe `<bin> --help` with bounded timeout so a hanging binary never blocks Flock.
    if let Some((ok, help_text)) = run_help_probe(bin_path, search_dirs, CLI_PROBE_TIMEOUT)
        && let Some(cap) = classify_help_output(&help_text, ok)
    {
        return cap;
    }

    // 3. Fallback heuristic by binary stem when `--help` is unavailable (e.g. minimal stub scripts).
    fallback_capability_by_stem(bin_path)
}

fn resolve_app_cli_js_path(bin_path: &Path) -> Option<PathBuf> {
    let candidates = [
        fs::canonicalize(bin_path).ok(),
        Some(bin_path.to_path_buf()),
    ];
    for cand in candidates.into_iter().flatten() {
        let Some(bin_dir) = cand.parent() else {
            continue;
        };
        if bin_dir.file_name().and_then(|s| s.to_str()) == Some("bin")
            && let Some(app_dir) = bin_dir.parent()
        {
            let cli_js = app_dir.join("out").join("cli.js");
            if cli_js.is_file() {
                return Some(cli_js);
            }
        }
    }
    None
}

fn bytes_contains_subslice(haystack: &[u8], needle: &[u8]) -> bool {
    if needle.is_empty() {
        return true;
    }
    haystack.windows(needle.len()).any(|w| w == needle)
}

fn classify_help_output(help_text: &str, exited_ok: bool) -> Option<CodeBuddyCliCapability> {
    let trimmed = help_text.trim();
    if trimmed.is_empty() {
        return None;
    }
    let has_cli_flag = trimmed.contains("--cli");
    let has_output_format = trimmed.contains("--output-format");
    let has_print_flag = trimmed.contains("-p ")
        || trimmed.contains("-p,")
        || trimmed.contains("--print");

    if has_cli_flag && (has_output_format || has_print_flag || trimmed.contains("CodeBuddy IDE CLI"))
    {
        return Some(CodeBuddyCliCapability::IdeWrapperWithCliFlag);
    }
    if has_output_format && has_print_flag {
        return Some(CodeBuddyCliCapability::StandaloneDirectCli);
    }
    if exited_ok && (trimmed.contains("Usage:") || trimmed.contains("Options") || trimmed.contains("Subcommands")) {
        return Some(CodeBuddyCliCapability::UnsupportedIdeWrapper);
    }
    None
}

fn fallback_capability_by_stem(bin_path: &Path) -> CodeBuddyCliCapability {
    let stem = bin_path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    match stem.as_str() {
        "codebuddy" | "cbc" => CodeBuddyCliCapability::StandaloneDirectCli,
        "buddycn" => CodeBuddyCliCapability::IdeWrapperWithCliFlag,
        _ => CodeBuddyCliCapability::UnsupportedIdeWrapper,
    }
}

fn run_help_probe(
    bin_path: &Path,
    search_dirs: &[PathBuf],
    timeout: Duration,
) -> Option<(bool, String)> {
    let is_batch = is_windows_batch_file(bin_path);
    let unwrapped = if is_batch {
        unwrap_windows_cmd_shim(bin_path, search_dirs, cfg!(windows))
    } else {
        None
    };

    let (program, mut args) = match unwrapped {
        Some((prog, prefix_args)) => (prog, prefix_args),
        None => (bin_path.to_path_buf(), Vec::new()),
    };
    args.push("--help".to_string());

    let mut cmd = Command::new(&program);
    cmd.args(&args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }

    let mut child = cmd.spawn().ok()?;
    let stdout_pipe = child.stdout.take();
    let stderr_pipe = child.stderr.take();

    let stdout_handle = std::thread::spawn(move || {
        use std::io::Read;
        let mut buf = Vec::new();
        if let Some(r) = stdout_pipe {
            let _ = r.take(128 * 1024).read_to_end(&mut buf);
        }
        buf
    });
    let stderr_handle = std::thread::spawn(move || {
        use std::io::Read;
        let mut buf = Vec::new();
        if let Some(r) = stderr_pipe {
            let _ = r.take(128 * 1024).read_to_end(&mut buf);
        }
        buf
    });

    let deadline = Instant::now() + timeout;
    let status = loop {
        match child.try_wait() {
            Ok(Some(st)) => break Some(st),
            Ok(None) => {
                if Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    break None;
                }
                std::thread::sleep(Duration::from_millis(20));
            }
            Err(_) => break None,
        }
    };

    let status = status?;
    let stdout_bytes = stdout_handle.join().unwrap_or_default();
    let stderr_bytes = stderr_handle.join().unwrap_or_default();
    let mut combined = String::from_utf8_lossy(&stdout_bytes).into_owned();
    if !stderr_bytes.is_empty() {
        if !combined.is_empty() {
            combined.push('\n');
        }
        combined.push_str(&String::from_utf8_lossy(&stderr_bytes));
    }
    Some((status.success(), combined))
}

fn resolve_app_support_dir(home_dir: &Path, folder_name: &str, use_env: bool) -> PathBuf {
    #[cfg(target_os = "macos")]
    {
        let _ = use_env;
        home_dir
            .join("Library")
            .join("Application Support")
            .join(folder_name)
    }
    #[cfg(target_os = "windows")]
    {
        let appdata = if use_env {
            std::env::var_os("APPDATA")
                .filter(|v| !v.is_empty())
                .map(PathBuf::from)
        } else {
            None
        };
        appdata
            .unwrap_or_else(|| home_dir.join("AppData").join("Roaming"))
            .join(folder_name)
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    {
        let xdg = if use_env {
            std::env::var_os("XDG_CONFIG_HOME")
                .filter(|v| !v.is_empty())
                .map(|raw| expand_tilde_os(&raw, home_dir))
        } else {
            None
        };
        xdg.unwrap_or_else(|| home_dir.join(".config"))
            .join(folder_name)
    }
}

/// Environment-rooted Zero-Interference forbidden write path check for CodeBuddy & Flock.
pub fn is_forbidden_path(path: &Path) -> bool {
    is_forbidden_write_path(path) || CodeBuddyLayout::from_env().is_forbidden_path(path)
}

fn path_at_or_under(cand: &str, root: &str) -> bool {
    cand == root || cand.starts_with(&format!("{root}/"))
}

fn canonicalize_best_effort(path: &Path) -> PathBuf {
    if let Ok(c) = fs::canonicalize(path) {
        return c;
    }
    let mut tail: Vec<OsString> = Vec::new();
    let mut cur = path;
    while let Some(name) = cur.file_name() {
        tail.push(name.to_os_string());
        let Some(parent) = cur.parent() else {
            break;
        };
        if let Ok(mut resolved) = fs::canonicalize(parent) {
            for seg in tail.into_iter().rev() {
                resolved.push(seg);
            }
            return resolved;
        }
        cur = parent;
    }
    path.to_path_buf()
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
    let mut s = lex.to_string_lossy().replace('\\', "/");
    while s.len() > 1 && s.ends_with('/') {
        s.pop();
    }
    if case_insensitive {
        s.to_ascii_lowercase()
    } else {
        s
    }
}

/// Resolves a cross-platform home directory from explicit env values.
pub fn resolve_home_dir_from_env(
    windows_mode: bool,
    home: Option<OsString>,
    userprofile: Option<OsString>,
    homedrive: Option<OsString>,
    homepath: Option<OsString>,
) -> PathBuf {
    let home = home.filter(|v| !v.is_empty());
    let userprofile = userprofile.filter(|v| !v.is_empty());
    let homedrive = homedrive.filter(|v| !v.is_empty());
    let homepath = homepath.filter(|v| !v.is_empty());

    let drive_path = match (homedrive, homepath) {
        (Some(drive), Some(path)) => {
            let mut combined = drive;
            combined.push(path);
            Some(PathBuf::from(combined))
        }
        _ => None,
    };

    if windows_mode {
        if let Some(val) = userprofile {
            return PathBuf::from(val);
        }
        if let Some(combined) = drive_path {
            return combined;
        }
        if let Some(val) = home {
            return PathBuf::from(val);
        }
    } else {
        if let Some(val) = home {
            return PathBuf::from(val);
        }
        if let Some(val) = userprofile {
            return PathBuf::from(val);
        }
        if let Some(combined) = drive_path {
            return combined;
        }
    }
    PathBuf::from(".")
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

/// Validates that `id` is a safe CodeBuddy session identifier (rejects traversal/separators/NUL).
pub fn validate_session_id(id: &str) -> bool {
    let trimmed = id.trim();
    !trimmed.is_empty()
        && trimmed != "."
        && trimmed != ".."
        && !trimmed.contains('/')
        && !trimmed.contains('\\')
        && !trimmed.contains('\0')
        && !trimmed.contains("..")
}

/// Searches `dirs` in order for `binary_name`.
pub fn find_binary_in_dirs(
    binary_name: &str,
    dirs: &[PathBuf],
    windows_mode: bool,
) -> Option<PathBuf> {
    let mut seen = HashSet::new();
    for dir in dirs {
        if !seen.insert(dir.clone()) {
            continue;
        }
        if windows_mode {
            for ext in [".exe", ".cmd", ".bat", ".com"] {
                let candidate = dir.join(format!("{binary_name}{ext}"));
                if candidate.is_file() {
                    return Some(candidate);
                }
            }
        } else {
            let candidate = dir.join(binary_name);
            if is_executable_file(&candidate) {
                return Some(candidate);
            }
        }
    }
    None
}

/// Returns `true` if `path` is a regular executable file.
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
/// `<target>.exe`) so multiline prompts are never truncated or rejected by `cmd.exe`.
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
            find_binary_in_dirs("node", search_dirs, windows_mode)?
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
