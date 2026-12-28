//! Single source of truth for Grok Build (formerly Cursor) filesystem layout,
//! app/CLI binary discovery, `.cmd` shim unwrapping, and Zero-Interference guards.

use flock_core::paths::{
    cursor_home, cursor_user_data_dir, extra_cli_bin_dirs, grok_home,
    is_forbidden_write_path_with_roots, is_grok_forbidden_write_path_with_roots, user_home_dir,
};
use flock_installer::InstallerPaths;
use std::collections::HashSet;
use std::ffi::OsString;
use std::path::{Path, PathBuf};

/// Canonical Flock harness identifier for Grok Build (formerly Cursor).
pub const GROK_HARNESS_ID: &str = "grok";

/// Canonical Flock peer & SessionGraph source identifier for Grok Build.
pub const GROK_PEER_ID: &str = "grok";

/// Canonical human-friendly display name for Grok Build.
pub const GROK_DISPLAY_NAME: &str = "Grok Build";

/// Canonical standalone Grok Build / Cursor Agent CLI binary name (`agent`).
pub const GROK_CLI_BINARY: &str = "agent";

/// Supported CLI binary names in discovery priority order.
pub const GROK_CLI_BINARY_ALIASES: &[&str] = &["agent", "cursor-agent", "grok-build", "cursor"];

/// macOS bundle identifier for Grok Build / Cursor desktop app.
pub const GROK_MACOS_BUNDLE_ID: &str = "com.todesktop.230313mzl4w4u92";

/// Resolved filesystem layout rooted at `$HOME`, `$CURSOR_CONFIG_DIR` / `$XDG_CONFIG_HOME/cursor`
/// / `~/.cursor`, `$GROK_HOME` / `~/.grok`, and `Cursor` desktop user data directory.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GrokLayout {
    pub home_dir: PathBuf,
    pub cursor_dir: PathBuf,
    pub grok_home: PathBuf,
    pub user_data_dir: PathBuf,
}

impl GrokLayout {
    /// Resolves layout from environment variables (`CURSOR_CONFIG_DIR`, `XDG_CONFIG_HOME`,
    /// `GROK_HOME`, `APPDATA`, `HOME`/`USERPROFILE`).
    pub fn from_env() -> Self {
        let home_dir = user_home_dir();
        let cursor_dir = match std::env::var_os("CURSOR_CONFIG_DIR").filter(|v| !v.is_empty()) {
            Some(raw) => expand_tilde_os(&raw, &home_dir),
            None => cursor_home(),
        };
        let grok_dir = match std::env::var_os("GROK_HOME").filter(|v| !v.is_empty()) {
            Some(raw) => expand_tilde_os(&raw, &home_dir),
            None => grok_home(),
        };
        let user_data_dir = cursor_user_data_dir();

        Self {
            home_dir,
            cursor_dir,
            grok_home: grok_dir,
            user_data_dir,
        }
    }

    /// Constructs a hermetic layout with explicit `(home_dir, cursor_dir)` roots.
    pub fn from_roots(home_dir: impl Into<PathBuf>, cursor_dir: impl Into<PathBuf>) -> Self {
        let home_dir = home_dir.into();
        let cursor_dir = expand_tilde_path(&cursor_dir.into(), &home_dir);
        let grok_home = home_dir.join(".grok");
        let user_data_dir = resolve_cursor_user_data_dir(&home_dir, false);
        Self {
            home_dir,
            cursor_dir,
            grok_home,
            user_data_dir,
        }
    }

    /// Constructs a hermetic layout with explicit `(home_dir, cursor_dir, grok_home, user_data_dir)`.
    pub fn from_roots_full(
        home_dir: impl Into<PathBuf>,
        cursor_dir: impl Into<PathBuf>,
        grok_home: impl Into<PathBuf>,
        user_data_dir: impl Into<PathBuf>,
    ) -> Self {
        let home_dir = home_dir.into();
        let cursor_dir = expand_tilde_path(&cursor_dir.into(), &home_dir);
        let grok_home = expand_tilde_path(&grok_home.into(), &home_dir);
        let user_data_dir = expand_tilde_path(&user_data_dir.into(), &home_dir);
        Self {
            home_dir,
            cursor_dir,
            grok_home,
            user_data_dir,
        }
    }

    /// Constructs a layout aligned with [`InstallerPaths`].
    ///
    /// In hermetic sandbox mode (`paths.path_env.is_none()`), this ALWAYS roots `cursor_dir`,
    /// `grok_home`, and `user_data_dir` inside `paths.home_dir` so host env vars
    /// (`CURSOR_CONFIG_DIR`, `XDG_CONFIG_HOME`, `GROK_HOME`, `APPDATA`) never leak into tests.
    pub fn from_installer_paths(paths: &InstallerPaths) -> Self {
        let use_env = paths.path_env.is_some();
        let cursor_dir = if use_env {
            if let Some(raw) = std::env::var_os("CURSOR_CONFIG_DIR").filter(|v| !v.is_empty()) {
                expand_tilde_os(&raw, &paths.home_dir)
            } else if let Some(xdg) = std::env::var_os("XDG_CONFIG_HOME").filter(|v| !v.is_empty())
            {
                expand_tilde_os(&xdg, &paths.home_dir).join("cursor")
            } else {
                paths.home_dir.join(".cursor")
            }
        } else {
            paths.home_dir.join(".cursor")
        };

        let grok_dir = if use_env {
            std::env::var_os("GROK_HOME")
                .filter(|v| !v.is_empty())
                .map(|raw| expand_tilde_os(&raw, &paths.home_dir))
                .unwrap_or_else(|| paths.home_dir.join(".grok"))
        } else {
            paths.home_dir.join(".grok")
        };

        let user_data_dir = resolve_cursor_user_data_dir(&paths.home_dir, use_env);

        Self {
            home_dir: paths.home_dir.clone(),
            cursor_dir,
            grok_home: grok_dir,
            user_data_dir,
        }
    }

    /// Shared Grok Build / Cursor MCP config (`<cursor_dir>/mcp.json`).
    ///
    /// Zero-Interference Redline: Flock ONLY touches `mcpServers.flock` (and `mcpServers.<id>`
    /// during explicit MCP asset adoption/rollback).
    pub fn mcp_json_path(&self) -> PathBuf {
        self.cursor_dir.join("mcp.json")
    }

    /// Grok Build / Cursor CLI configuration (`<cursor_dir>/cli-config.json`).
    ///
    /// Zero-Interference Redline: [`Self::is_forbidden_path`] continues to block generic/asset
    /// writes to `cli-config.json`. Only [`crate::GrokInstallerAdapter`] may surgically patch
    /// `permissions.allow` via its strict allowlist Zero-Interference guard, leaving `authInfo`,
    /// `model`, `selectedModel`, `approvalMode`, `network`, `privacyCache`, and `permissions.deny`
    /// untouched.
    pub fn cli_config_path(&self) -> PathBuf {
        self.cursor_dir.join("cli-config.json")
    }

    /// Canonical writable Grok Build / Cursor user skills directory (`<cursor_dir>/skills`).
    pub fn skills_dir(&self) -> PathBuf {
        self.cursor_dir.join("skills")
    }

    /// Built-in Cursor skills directory (`<cursor_dir>/skills-cursor`), NEVER managed by Flock.
    pub fn builtin_skills_dir(&self) -> PathBuf {
        self.cursor_dir.join("skills-cursor")
    }

    /// Project transcripts root (`<cursor_dir>/projects`).
    pub fn projects_dir(&self) -> PathBuf {
        self.cursor_dir.join("projects")
    }

    /// ACP CLI sessions directory (`<cursor_dir>/acp-sessions`).
    pub fn acp_sessions_dir(&self) -> PathBuf {
        self.cursor_dir.join("acp-sessions")
    }

    /// CLI chats directory (`<cursor_dir>/chats`).
    pub fn chats_dir(&self) -> PathBuf {
        self.cursor_dir.join("chats")
    }

    /// Desktop `User/globalStorage` directory.
    pub fn global_storage_dir(&self) -> PathBuf {
        self.user_data_dir.join("User").join("globalStorage")
    }

    /// Desktop `User/workspaceStorage` directory.
    pub fn workspace_storage_dir(&self) -> PathBuf {
        self.user_data_dir.join("User").join("workspaceStorage")
    }

    /// Desktop `User/globalStorage/state.vscdb` path (strictly read-only when scanned).
    pub fn global_state_db_path(&self) -> PathBuf {
        self.global_storage_dir().join("state.vscdb")
    }

    /// Returns `true` when Grok Build / Cursor config or data directories exist on disk.
    pub fn has_grok_data_dir(&self) -> bool {
        self.cursor_dir.is_dir()
            || self.grok_home.is_dir()
            || self.user_data_dir.is_dir()
            || self.mcp_json_path().is_file()
            || self.cli_config_path().is_file()
            || self.projects_dir().is_dir()
            || self.skills_dir().is_dir()
            || self.acp_sessions_dir().is_dir()
            || self.chats_dir().is_dir()
    }

    /// Hard Zero-Interference Redline check against this layout's roots.
    ///
    /// Blocks:
    /// - Core Flock redlines (`~/.gemini/config/config.json`, `$DSH_HOME/sessiongraph/index.db*`,
    ///   `$DSH_HOME/profiles/*/cordis.yml`, `*.app/Contents/*`)
    /// - `<cursor_dir>`/`~/.cursor`: `auth.json`, `cli-config.json`, `argv.json`,
    ///   `agent-cli-state.json`, `statsig-cache.json`, `acp-sessions/**`, `chats/**`,
    ///   `ai-tracking/**`, `projects/*/mcp-{auth,approvals,disabled}.json`
    /// - `<grok_home>`/`~/.grok`: `managed_config.toml`, `requirements.toml`,
    ///   `trace-credentials.json`
    /// - `<user_data_dir>`: `User/globalStorage/state.vscdb*`,
    ///   `User/workspaceStorage/*/state.vscdb*`, `Cookies*`, `Trust Tokens*`,
    ///   `Network Persistent State`
    pub fn is_forbidden_path(&self, path: &Path) -> bool {
        let gemini_home = self.home_dir.join(".gemini");
        let dsh_home = self.home_dir.join(".dsh");
        if is_forbidden_write_path_with_roots(path, &self.home_dir, &gemini_home, &dsh_home) {
            return true;
        }
        if is_grok_forbidden_write_path_with_roots(
            path,
            &self.home_dir,
            &self.cursor_dir,
            &self.grok_home,
        ) {
            return true;
        }
        is_user_data_forbidden(path, &self.user_data_dir)
    }

    /// Standard standalone CLI search directories across macOS, Linux, and Windows.
    ///
    /// Covers `~/.local/bin`, `<cursor_dir>/bin`, `~/.cursor/bin`, `/usr/local/bin`,
    /// `/opt/homebrew/bin`, Windows `%LOCALAPPDATA%` agent locations, and `extra_cli_bin_dirs`.
    pub fn cli_bin_search_dirs(&self) -> Vec<PathBuf> {
        let mut dirs = vec![
            self.home_dir.join(".local").join("bin"),
            self.cursor_dir.join("bin"),
            self.home_dir.join(".cursor").join("bin"),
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
                dirs.push(local.join("Programs").join("cursor-agent"));
                dirs.push(local.join("cursor-agent"));
                dirs.push(local.join("Programs").join("grok-build"));
                dirs.push(local.join("Programs").join("cursor"));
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

    /// App-bundled CLI wrapper directories (`Grok Build.app/Contents/Resources/app/bin`,
    /// `Cursor.app/Contents/Resources/app/bin`, and Windows app `resources/app/bin`).
    pub fn app_bundled_bin_dirs(&self) -> Vec<PathBuf> {
        let mut dirs = Vec::new();
        #[cfg(target_os = "macos")]
        {
            for app in self.app_bundle_candidates() {
                dirs.push(app.join("Contents").join("Resources").join("app").join("bin"));
            }
        }
        #[cfg(target_os = "windows")]
        {
            for exe in self.app_bundle_candidates() {
                if let Some(parent) = exe.parent() {
                    dirs.push(parent.join("resources").join("app").join("bin"));
                }
            }
        }
        dirs
    }

    /// Standard Grok Build / Cursor desktop app bundle / executable candidates.
    pub fn app_bundle_candidates(&self) -> Vec<PathBuf> {
        let mut out = Vec::new();
        #[cfg(target_os = "macos")]
        {
            out.push(PathBuf::from("/Applications/Grok Build.app"));
            out.push(self.home_dir.join("Applications").join("Grok Build.app"));
            out.push(PathBuf::from("/Applications/Cursor.app"));
            out.push(self.home_dir.join("Applications").join("Cursor.app"));
        }
        #[cfg(target_os = "windows")]
        {
            if let Some(local) = std::env::var_os("LOCALAPPDATA").filter(|v| !v.is_empty()) {
                let local = PathBuf::from(local);
                out.push(local.join("Programs").join("grok-build").join("Grok Build.exe"));
                out.push(local.join("Programs").join("Grok Build").join("Grok Build.exe"));
                out.push(local.join("GrokBuild").join("Grok Build.exe"));
                out.push(local.join("Programs").join("cursor").join("Cursor.exe"));
                out.push(local.join("Cursor").join("Cursor.exe"));
            }
            if let Some(pf) = std::env::var_os("ProgramFiles").filter(|v| !v.is_empty()) {
                let pf = PathBuf::from(pf);
                out.push(pf.join("Grok Build").join("Grok Build.exe"));
                out.push(pf.join("Cursor").join("Cursor.exe"));
            }
        }
        out
    }

    /// Finds an installed Grok Build / Cursor desktop bundle or executable on disk.
    pub fn find_app_bundle(&self, explicit_override: Option<&Path>) -> Option<PathBuf> {
        if let Some(explicit) = explicit_override {
            if explicit.exists() {
                return Some(explicit.to_path_buf());
            }
            #[cfg(target_os = "macos")]
            if explicit == Path::new("/Applications/Grok Build.app") {
                let user_app = self.home_dir.join("Applications").join("Grok Build.app");
                if user_app.exists() {
                    return Some(user_app);
                }
            } else if explicit == Path::new("/Applications/Cursor.app") {
                let user_app = self.home_dir.join("Applications").join("Cursor.app");
                if user_app.exists() {
                    return Some(user_app);
                }
            }
            return None;
        }
        self.app_bundle_candidates()
            .into_iter()
            .find(|p| p.exists())
    }

    /// Resolves the Grok Build / Cursor agent CLI executable path.
    ///
    /// Priority:
    /// 1. Standalone `agent` / `cursor-agent` in `path_env`, `extra_bin_dirs`, and (when
    ///    `include_system_dirs` is true) `cli_bin_search_dirs()` (e.g. `~/.local/bin/agent`,
    ///    `~/.local/bin/cursor-agent`, `~/.cursor/bin/{agent,cursor-agent}`).
    /// 2. App-bundled wrapper `grok-build` / `cursor` in `path_env`, `extra_bin_dirs`, and (when
    ///    `include_system_dirs` is true) `app_bundled_bin_dirs()` (e.g.
    ///    `Grok Build.app/Contents/Resources/app/bin/{grok-build,cursor}`).
    pub fn find_grok_binary(
        &self,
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

        for bin in ["agent", "cursor-agent"] {
            if let Some(found) = find_binary_in_dirs(bin, &primary_dirs, cfg!(windows)) {
                return Some(found);
            }
        }

        let mut wrapper_dirs = primary_dirs;
        if include_system_dirs {
            wrapper_dirs.extend(self.app_bundled_bin_dirs());
        }
        for bin in ["grok-build", "cursor"] {
            if let Some(found) = find_binary_in_dirs(bin, &wrapper_dirs, cfg!(windows)) {
                return Some(found);
            }
        }
        None
    }

    /// Combined search directories used for Windows `.cmd`/`.bat` shim unwrapping (`node` lookup).
    pub fn all_bin_search_dirs(&self) -> Vec<PathBuf> {
        let mut dirs = self.cli_bin_search_dirs();
        dirs.extend(self.app_bundled_bin_dirs());
        dirs
    }
}

/// Returns `true` when `bin_path` is an IDE wrapper (`grok-build` / `cursor` / `code`) that
/// requires the `"agent"` subcommand before `-p`, rather than a direct `agent` / `cursor-agent` binary.
pub fn is_app_wrapper_binary(bin_path: &Path) -> bool {
    let stem = bin_path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    matches!(stem.as_str(), "grok-build" | "cursor" | "code")
}

fn resolve_cursor_user_data_dir(home_dir: &Path, use_env: bool) -> PathBuf {
    #[cfg(target_os = "macos")]
    {
        let _ = use_env;
        home_dir
            .join("Library")
            .join("Application Support")
            .join("Cursor")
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
            .join("Cursor")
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
            .join("Cursor")
    }
}

/// Environment-rooted Zero-Interference forbidden write path check for Grok Build / Cursor & Flock.
pub fn is_forbidden_path(path: &Path) -> bool {
    GrokLayout::from_env().is_forbidden_path(path)
}

fn is_user_data_forbidden(path: &Path, user_data_dir: &Path) -> bool {
    let case_insensitive = cfg!(any(windows, target_os = "macos"));
    let cand = normalize_cmp_path(path, case_insensitive);
    let ud = normalize_cmp_path(user_data_dir, case_insensitive);
    let Some(rel) = cand.strip_prefix(&format!("{ud}/")) else {
        return false;
    };
    let lower = rel.to_ascii_lowercase();
    if (lower.starts_with("cookies")
        || lower.starts_with("trust tokens")
        || lower == "network persistent state")
        && !lower.contains('/')
    {
        return true;
    }
    if let Some(gs_file) = lower.strip_prefix("user/globalstorage/") {
        return !gs_file.contains('/') && gs_file.starts_with("state.vscdb");
    }
    if let Some(ws_rest) = lower.strip_prefix("user/workspacestorage/")
        && let Some((hash, file)) = ws_rest.split_once('/')
    {
        return !hash.is_empty() && !file.contains('/') && file.starts_with("state.vscdb");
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
    let resolved = std::fs::canonicalize(&lex).unwrap_or(lex);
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

/// Validates that `id` is a safe Grok Build / Cursor session identifier (rejects traversal/separators/NUL).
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
///
/// When `windows_mode` is true, probes `.exe`, `.cmd`, `.bat`, `.com` (skipping extensionless
/// POSIX shims that cannot be executed natively on Windows).
pub fn find_binary_in_dirs(
    binary_name: &str,
    dirs: &[PathBuf],
    windows_mode: bool,
) -> Option<PathBuf> {
    let mut seen = HashSet::new();
    for dir in dirs {
        if dir.as_os_str().is_empty() || !seen.insert(dir.clone()) {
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
    let Ok(meta) = std::fs::metadata(path) else {
        return false;
    };
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        meta.is_file() && meta.permissions().mode() & 0o111 != 0
    }
    #[cfg(not(unix))]
    {
        meta.is_file()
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
/// `<target>.exe`) so BatBadBut (`\r`/`\n` rejection in batch arguments) never blocks multiline prompts.
pub fn unwrap_windows_cmd_shim(
    cmd_path: &Path,
    search_dirs: &[PathBuf],
    windows_mode: bool,
) -> Option<(PathBuf, Vec<String>)> {
    let cmd_dir = cmd_path.parent()?;
    let bytes = std::fs::read(cmd_path).ok()?;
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

#[cfg(test)]
mod search_tests {
    use super::*;

    #[test]
    fn empty_path_component_does_not_search_current_directory() {
        let dir = tempfile::tempdir_in(".").unwrap();
        let relative = PathBuf::from(dir.path().file_name().unwrap()).join("agent");
        std::fs::write(relative.with_extension("exe"), []).unwrap();
        assert_eq!(
            find_binary_in_dirs(relative.to_str().unwrap(), &[PathBuf::new()], true),
            None
        );
    }
}
