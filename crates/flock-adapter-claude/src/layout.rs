//! Single source of truth for Claude (Claude.app + Claude Code CLI) filesystem layout,
//! binary/app/MSIX/VSCode/WSL discovery, `.cmd` shim unwrapping, and Zero-Interference guards.

use flock_core::paths::{
    extra_cli_bin_dirs, is_forbidden_write_path, is_forbidden_write_path_with_roots,
    user_home_dir,
};
use flock_installer::InstallerPaths;
use std::collections::HashSet;
use std::ffi::OsString;
use std::path::{Path, PathBuf};

/// Canonical Flock harness identifier for Claude (App + Code CLI).
pub const CLAUDE_HARNESS_ID: &str = "claude";

/// Canonical Flock peer & SessionGraph source identifier for Claude.
pub const CLAUDE_PEER_ID: &str = "claude";

/// Canonical Claude Code CLI binary name (`claude`).
pub const CLAUDE_CLI_BINARY: &str = "claude";

/// macOS bundle identifier for Claude Desktop (`Claude.app`).
pub const CLAUDE_MACOS_BUNDLE_ID: &str = "com.anthropic.claudefordesktop";

const CLAUDE_DESKTOP_SENSITIVE_ENTRIES: &[&str] = &[
    "cookies",
    "cookies-journal",
    "local storage",
    "session storage",
    "indexeddb",
    "network",
    "cache",
    "code cache",
    "gpucache",
    "shared dictionary",
    "service worker",
    "blob_storage",
    "transportsecurity",
    "trust tokens",
    "webstorage",
    "dips",
    "sharedstorage",
];

/// Resolved filesystem layout rooted at `$HOME`, `$CLAUDE_CONFIG_DIR` / `~/.claude`,
/// `~/.claude.json`, and `claude_desktop_config.json`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClaudeLayout {
    pub home_dir: PathBuf,
    pub claude_home: PathBuf,
    pub claude_json_path: PathBuf,
    pub desktop_config_path: PathBuf,
}

impl ClaudeLayout {
    /// Resolves layout from environment variables (`CLAUDE_CONFIG_DIR`, `HOME`/`USERPROFILE`,
    /// `APPDATA`, `XDG_CONFIG_HOME`), expanding leading `~/` or `~\` safely against `home_dir`.
    pub fn from_env() -> Self {
        let home_dir = user_home_dir();
        let override_dir = std::env::var_os("CLAUDE_CONFIG_DIR")
            .filter(|v| !v.is_empty())
            .map(|raw| expand_tilde_os(&raw, &home_dir));

        let (claude_home, claude_json_path) = match override_dir {
            Some(dir) => {
                let json = dir.join(".claude.json");
                (dir, json)
            }
            None => (home_dir.join(".claude"), home_dir.join(".claude.json")),
        };

        let desktop_config_path = resolve_desktop_config_path(&home_dir, true);

        Self {
            home_dir,
            claude_home,
            claude_json_path,
            desktop_config_path,
        }
    }

    /// Constructs a hermetic layout with explicit `(home_dir, claude_home)` roots.
    pub fn from_roots(home_dir: impl Into<PathBuf>, claude_home: impl Into<PathBuf>) -> Self {
        let home_dir = home_dir.into();
        let claude_home = expand_tilde_path(&claude_home.into(), &home_dir);
        let default_claude = home_dir.join(".claude");
        let claude_json_path = if claude_home == default_claude {
            home_dir.join(".claude.json")
        } else {
            claude_home.join(".claude.json")
        };
        let desktop_config_path = resolve_desktop_config_path(&home_dir, false);
        Self {
            home_dir,
            claude_home,
            claude_json_path,
            desktop_config_path,
        }
    }

    /// Constructs a layout from `claude_home`, deriving `home_dir` from its parent.
    pub fn from_claude_home(claude_home: impl Into<PathBuf>) -> Self {
        let claude_home = claude_home.into();
        let home_dir = claude_home
            .parent()
            .map(Path::to_path_buf)
            .unwrap_or_else(|| claude_home.clone());
        Self::from_roots(home_dir, claude_home)
    }

    /// Constructs a layout aligned with [`InstallerPaths`].
    ///
    /// In hermetic sandbox mode (`paths.path_env.is_none()`), this ALWAYS roots `claude_home` at
    /// `<paths.home_dir>/.claude`, `~/.claude.json` at `<paths.home_dir>/.claude.json`, and
    /// `claude_desktop_config.json` inside `<paths.home_dir>` so host env vars (`CLAUDE_CONFIG_DIR`,
    /// `APPDATA`, `XDG_CONFIG_HOME`) never leak into sandbox tests.
    pub fn from_installer_paths(paths: &InstallerPaths) -> Self {
        let use_env = paths.path_env.is_some();
        let override_dir = if use_env {
            std::env::var_os("CLAUDE_CONFIG_DIR")
                .filter(|v| !v.is_empty())
                .map(|raw| expand_tilde_os(&raw, &paths.home_dir))
        } else {
            None
        };

        let (claude_home, claude_json_path) = match override_dir {
            Some(dir) => {
                let json = dir.join(".claude.json");
                (dir, json)
            }
            None => (
                paths.home_dir.join(".claude"),
                paths.home_dir.join(".claude.json"),
            ),
        };

        let desktop_config_path = resolve_desktop_config_path(&paths.home_dir, use_env);
        Self {
            home_dir: paths.home_dir.clone(),
            claude_home,
            claude_json_path,
            desktop_config_path,
        }
    }

    /// Claude Code user MCP config (`~/.claude.json`, or `$CLAUDE_CONFIG_DIR/.claude.json`).
    ///
    /// Zero-Interference Redline: Flock ONLY touches `mcpServers.flock` (and `mcpServers.<id>`
    /// during explicit MCP asset adoption/rollback).
    pub fn claude_json_path(&self) -> &Path {
        &self.claude_json_path
    }

    /// Claude Code global settings file (`$CLAUDE_CONFIG_DIR/settings.json` / `~/.claude/settings.json`).
    ///
    /// Zero-Interference Redline: Flock ONLY appends/strips the 9 `mcp__flock__*` strings inside
    /// `permissions.allow`. `env` (e.g. custom DeepSeek/provider overrides), `theme`, `model`,
    /// `enabledPlugins`, and other permissions are NEVER modified.
    pub fn settings_path(&self) -> PathBuf {
        self.claude_home.join("settings.json")
    }

    /// Claude Desktop App MCP config (`claude_desktop_config.json`).
    ///
    /// Zero-Interference Redline: Flock ONLY touches `mcpServers.flock` (and `mcpServers.<id>`
    /// during explicit MCP asset adoption/rollback).
    pub fn desktop_config_path(&self) -> &Path {
        &self.desktop_config_path
    }

    /// Claude Desktop App data directory (parent of `claude_desktop_config.json`).
    pub fn desktop_data_dir(&self) -> Option<PathBuf> {
        self.desktop_config_path.parent().map(Path::to_path_buf)
    }

    /// Claude Code JSONL project transcripts root (`$CLAUDE_CONFIG_DIR/projects` / `~/.claude/projects`).
    pub fn projects_dir(&self) -> PathBuf {
        self.claude_home.join("projects")
    }

    /// Canonical writable Claude skills directory (`$CLAUDE_CONFIG_DIR/skills` / `~/.claude/skills`).
    pub fn skills_dir(&self) -> PathBuf {
        self.claude_home.join("skills")
    }

    /// Claude security state directory (`~/.claude/security`).
    /// Zero-Interference Redline: Flock NEVER reads or writes inside this path.
    pub fn security_dir(&self) -> PathBuf {
        self.claude_home.join("security")
    }

    /// Returns `true` when Claude Code or Claude Desktop config/data artifacts exist on disk.
    pub fn has_claude_data_dir(&self) -> bool {
        self.claude_home.is_dir()
            || self.claude_json_path.is_file()
            || self.settings_path().is_file()
            || self.projects_dir().is_dir()
            || self.skills_dir().is_dir()
            || self.desktop_config_path.is_file()
    }

    /// Hard Zero-Interference Redline check against this layout's roots.
    ///
    /// Rejects:
    /// - Any macOS `*.app` / `*.app/...` bundle path
    /// - `~/.gemini/config/config.json`, `$DSH_HOME/sessiongraph/index.db*`, `$DSH_HOME/profiles/*/cordis.yml`
    /// - `~/.claude/security` (and `$CLAUDE_CONFIG_DIR/security`), `.credentials.json`, `credentials.json`
    /// - Claude Desktop sensitive browser/session storage (`Cookies`, `Local Storage`, `Session Storage`,
    ///   `IndexedDB`, `Network`, `Cache`, etc.) under `desktop_data_dir`
    pub fn is_forbidden_path(&self, path: &Path) -> bool {
        let gemini_home = self.home_dir.join(".gemini");
        let dsh_home = self.home_dir.join(".dsh");
        if is_forbidden_write_path_with_roots(path, &self.home_dir, &gemini_home, &dsh_home) {
            return true;
        }
        is_claude_forbidden_write_path(
            path,
            &self.home_dir,
            &self.claude_home,
            self.desktop_data_dir().as_deref(),
        )
    }

    /// Standard search directories for the `claude` CLI binary across macOS, Linux, and Windows.
    ///
    /// Covers `~/.local/bin`, `/usr/local/bin`, `/opt/homebrew/bin`, `~/.claude/local`,
    /// Windows `%LOCALAPPDATA%\Programs\claude-code`, `%LOCALAPPDATA%\AnthropicClaude`,
    /// VS Code Claude Code extension native binaries (`anthropic.claude-code-*`), and `extra_cli_bin_dirs`.
    pub fn claude_bin_search_dirs(&self) -> Vec<PathBuf> {
        let mut dirs = Vec::new();

        #[cfg(target_os = "macos")]
        {
            dirs.push(self.home_dir.join(".local").join("bin"));
            dirs.push(PathBuf::from("/usr/local/bin"));
            dirs.push(PathBuf::from("/opt/homebrew/bin"));
            dirs.push(self.home_dir.join(".claude").join("local"));
        }

        #[cfg(target_os = "windows")]
        {
            dirs.push(self.home_dir.join(".local").join("bin"));
            if let Some(local) = std::env::var_os("LOCALAPPDATA").filter(|v| !v.is_empty()) {
                let local = PathBuf::from(local);
                dirs.push(local.join("Programs").join("claude-code"));
                dirs.push(local.join("AnthropicClaude"));
                dirs.push(local.join("Programs").join("Claude"));
            }
            dirs.push(self.home_dir.join(".claude").join("local"));
        }

        #[cfg(not(any(target_os = "macos", target_os = "windows")))]
        {
            dirs.push(self.home_dir.join(".local").join("bin"));
            dirs.push(PathBuf::from("/usr/local/bin"));
            dirs.push(PathBuf::from("/usr/bin"));
            dirs.push(self.home_dir.join(".claude").join("local"));
        }

        dirs.extend(extra_cli_bin_dirs(&self.home_dir));
        dirs.extend(collect_vscode_claude_extension_bin_dirs(&self.home_dir));
        dirs
    }

    /// Resolves the `claude` CLI executable path across `path_env`, `extra_bin_dirs`,
    /// and (when `include_system_dirs` is true) standard platform & VS Code native locations.
    pub fn find_claude_binary(
        &self,
        path_env: Option<&str>,
        extra_bin_dirs: &[PathBuf],
        include_system_dirs: bool,
    ) -> Option<PathBuf> {
        let mut search_dirs = Vec::new();
        if let Some(p) = path_env {
            search_dirs.extend(std::env::split_paths(p));
        }
        search_dirs.extend(extra_bin_dirs.iter().cloned());
        if include_system_dirs {
            search_dirs.extend(self.claude_bin_search_dirs());
        }
        find_binary_in_dirs(CLAUDE_CLI_BINARY, &search_dirs, cfg!(windows))
    }

    /// Standard Claude Desktop `.app` / executable candidates (for installation detection).
    pub fn app_bundle_candidates(&self) -> Vec<PathBuf> {
        let mut out = Vec::new();
        #[cfg(target_os = "macos")]
        {
            out.push(PathBuf::from("/Applications/Claude.app"));
            out.push(self.home_dir.join("Applications").join("Claude.app"));
        }
        #[cfg(target_os = "windows")]
        {
            if let Some(local) = std::env::var_os("LOCALAPPDATA").filter(|v| !v.is_empty()) {
                let local = PathBuf::from(local);
                out.push(local.join("AnthropicClaude").join("Claude.exe"));
                out.push(local.join("Programs").join("Claude").join("Claude.exe"));
            }
            let msix_pkgs = windows_msix_packages_from_reg("Claude_");
            for app_dir in collect_msix_package_sub_dirs(&msix_pkgs, "Claude_", &["app"]) {
                out.push(app_dir.join("Claude.exe"));
            }
            let anthropic_pkgs = windows_msix_packages_from_reg("Anthropic.Claude");
            for app_dir in
                collect_msix_package_sub_dirs(&anthropic_pkgs, "Anthropic.Claude", &["app"])
            {
                out.push(app_dir.join("Claude.exe"));
            }
        }
        out
    }

    /// Finds an installed Claude Desktop bundle/executable if present on disk.
    pub fn find_app_bundle(&self, explicit_override: Option<&Path>) -> Option<PathBuf> {
        if let Some(explicit) = explicit_override {
            if explicit.exists() {
                return Some(explicit.to_path_buf());
            }
            #[cfg(target_os = "macos")]
            if explicit == Path::new("/Applications/Claude.app") {
                let user_app = self.home_dir.join("Applications").join("Claude.app");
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
}

fn resolve_desktop_config_path(home_dir: &Path, use_env: bool) -> PathBuf {
    #[cfg(target_os = "macos")]
    {
        let _ = use_env;
        home_dir
            .join("Library")
            .join("Application Support")
            .join("Claude")
            .join("claude_desktop_config.json")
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
            .join("Claude")
            .join("claude_desktop_config.json")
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
            .join("Claude")
            .join("claude_desktop_config.json")
    }
}

/// Environment-rooted Zero-Interference forbidden write path check for Claude & Flock.
pub fn is_forbidden_path(path: &Path) -> bool {
    let layout = ClaudeLayout::from_env();
    is_forbidden_write_path(path)
        || is_claude_forbidden_write_path(
            path,
            &layout.home_dir,
            &layout.claude_home,
            layout.desktop_data_dir().as_deref(),
        )
}

fn is_claude_forbidden_write_path(
    path: &Path,
    home_dir: &Path,
    claude_home: &Path,
    desktop_data_dir: Option<&Path>,
) -> bool {
    let case_insensitive = cfg!(any(windows, target_os = "macos"));
    let cand = normalize_cmp_path(path, case_insensitive);

    // 1. `~/.claude/security` subtree and credential files under claude_home / ~/.claude
    let claude_roots = [claude_home.to_path_buf(), home_dir.join(".claude")];
    for root in &claude_roots {
        let sec = normalize_cmp_path(&root.join("security"), case_insensitive);
        if cand == sec || cand.starts_with(&format!("{sec}/")) {
            return true;
        }
        for cred in [".credentials.json", "credentials.json"] {
            let target = normalize_cmp_path(&root.join(cred), case_insensitive);
            if cand == target {
                return true;
            }
        }
    }

    // 2. Claude Desktop sensitive browser/auth storage directories & files
    let mut desktop_dirs = Vec::new();
    if let Some(d) = desktop_data_dir {
        desktop_dirs.push(d.to_path_buf());
    }
    desktop_dirs.push(
        home_dir
            .join("Library")
            .join("Application Support")
            .join("Claude"),
    );
    desktop_dirs.push(home_dir.join("AppData").join("Roaming").join("Claude"));
    desktop_dirs.push(home_dir.join(".config").join("Claude"));

    for dir in &desktop_dirs {
        let dir_cmp = normalize_cmp_path(dir, case_insensitive);
        let Some(rel) = cand.strip_prefix(&format!("{dir_cmp}/")) else {
            continue;
        };
        let first_seg = rel.split('/').next().unwrap_or("");
        let first_lower = first_seg.to_ascii_lowercase();
        if CLAUDE_DESKTOP_SENSITIVE_ENTRIES.contains(&first_lower.as_str()) {
            return true;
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

/// Discovers VS Code Claude Code extension `native-binary` directories
/// (`<home_dir>/.vscode/extensions/anthropic.claude-code-*/resources/native-binary`),
/// sorted newest-version-first.
pub fn collect_vscode_claude_extension_bin_dirs(home_dir: &Path) -> Vec<PathBuf> {
    let vscode_exts = home_dir.join(".vscode").join("extensions");
    let Ok(entries) = std::fs::read_dir(&vscode_exts) else {
        return Vec::new();
    };
    let mut ext_dirs: Vec<(Vec<u64>, String, PathBuf)> = entries
        .flatten()
        .filter_map(|e| {
            let name = e.file_name().to_string_lossy().into_owned();
            if !name.starts_with("anthropic.claude-code-") {
                return None;
            }
            let native = e.path().join("resources").join("native-binary");
            if !native.is_dir() {
                return None;
            }
            let ver_key = msix_package_version_key(&name, "anthropic.claude-code-");
            Some((ver_key, name, native))
        })
        .collect();
    ext_dirs.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| b.1.cmp(&a.1)));
    ext_dirs.into_iter().map(|(_, _, p)| p).collect()
}

/// Resolves a cross-platform home directory from explicit env values
/// (`USERPROFILE` -> `HOMEDRIVE+HOMEPATH` -> `HOME` on Windows; `HOME` -> `USERPROFILE` -> `HOMEDRIVE+HOMEPATH` on Unix).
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

/// Validates that `id` is a safe Claude session identifier (rejects traversal/separators/NUL).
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
/// When `windows_mode` is true, probes `.exe`, `.cmd`, `.bat`, `.com` (intentionally skipping
/// extensionless npm POSIX shims that cannot be executed natively on Windows).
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
    let Ok(meta) = std::fs::metadata(path) else {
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

    // Check Node (.js/.mjs/.cjs) shims first so `IF EXIST "%dp0%\node.exe"` never shadows the script.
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

// ============================================================================
// Windows Store MSIX / Version Key Discovery
// ============================================================================

/// Extracts a numeric version sort key from a versioned package/directory name.
pub fn msix_package_version_key(package_full_name: &str, prefix: &str) -> Vec<u64> {
    let rest = package_full_name.get(prefix.len()..).unwrap_or("");
    let version_part = rest.split(['_', '-']).next().unwrap_or("");
    let nums: Vec<u64> = version_part
        .split('.')
        .filter_map(|seg| seg.parse::<u64>().ok())
        .collect();
    if nums.is_empty() { vec![0] } else { nums }
}

/// Filters `packages` by `prefix`, sorts newest-version-first, and appends `rel_segments`
/// returning only existing subdirectories.
pub fn collect_msix_package_sub_dirs(
    packages: &[(String, PathBuf)],
    prefix: &str,
    rel_segments: &[&str],
) -> Vec<PathBuf> {
    let mut matching: Vec<(&str, &PathBuf, Vec<u64>)> = packages
        .iter()
        .filter(|(name, _)| name.starts_with(prefix))
        .map(|(name, root)| (name.as_str(), root, msix_package_version_key(name, prefix)))
        .collect();
    matching.sort_by(|a, b| b.2.cmp(&a.2).then_with(|| b.0.cmp(a.0)));
    matching
        .into_iter()
        .filter_map(|(_, root, _)| {
            let mut sub = root.clone();
            for seg in rel_segments {
                sub.push(seg);
            }
            sub.is_dir().then_some(sub)
        })
        .collect()
}

/// Parses `reg.exe query` output for MSIX `PackageRootFolder` values matching `prefix`.
pub fn parse_reg_query_msix_packages(output: &str, prefix: &str) -> Vec<(String, PathBuf)> {
    let mut out = Vec::new();
    let mut current_pkg: Option<String> = None;

    for raw_line in output.lines() {
        let line = raw_line.trim();
        if line.is_empty() {
            continue;
        }
        if line.starts_with("HKEY_") {
            let pkg_name = line.rsplit('\\').next().unwrap_or("");
            current_pkg = pkg_name
                .starts_with(prefix)
                .then(|| pkg_name.to_string());
            continue;
        }
        if let Some(ref pkg_name) = current_pkg
            && let Some(rest) = line.strip_prefix("PackageRootFolder")
        {
            let rest = rest.trim_start();
            let path_str = rest
                .split_once("REG_EXPAND_SZ")
                .or_else(|| rest.split_once("REG_SZ"))
                .map(|(_, val)| val.trim())
                .unwrap_or("");
            if !path_str.is_empty() {
                out.push((pkg_name.clone(), PathBuf::from(path_str)));
            }
        }
    }
    out
}

#[cfg(windows)]
fn windows_msix_packages_from_reg(prefix: &str) -> Vec<(String, PathBuf)> {
    use std::os::windows::process::CommandExt;
    use std::process::{Command, Stdio};

    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    const REG_PATH: &str =
        r"HKCU\Software\Classes\Local Settings\Software\Microsoft\Windows\CurrentVersion\AppModel\Repository\Packages";

    let Ok(output) = Command::new("reg")
        .args(["query", REG_PATH, "/s", "/v", "PackageRootFolder"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .creation_flags(CREATE_NO_WINDOW)
        .output()
    else {
        return Vec::new();
    };
    if !output.status.success() {
        return Vec::new();
    }
    parse_reg_query_msix_packages(&String::from_utf8_lossy(&output.stdout), prefix)
}

// ============================================================================
// WSL `.claude` Probe Helpers
// ============================================================================

/// Parses `wsl.exe --list --running --quiet` stdout, handling both UTF-16LE (with or
/// without BOM, as Windows `wsl.exe` emits by default) and UTF-8.
pub fn parse_wsl_list_output(raw: &[u8]) -> Vec<String> {
    let text = if raw.starts_with(&[0xFF, 0xFE]) {
        let u16s: Vec<u16> = raw[2..]
            .chunks_exact(2)
            .map(|c| u16::from_le_bytes([c[0], c[1]]))
            .collect();
        String::from_utf16_lossy(&u16s)
    } else if raw.len() >= 2
        && raw.len().is_multiple_of(2)
        && raw.iter().skip(1).step_by(2).any(|&b| b == 0)
    {
        let u16s: Vec<u16> = raw
            .chunks_exact(2)
            .map(|c| u16::from_le_bytes([c[0], c[1]]))
            .collect();
        String::from_utf16_lossy(&u16s)
    } else {
        String::from_utf8_lossy(raw).into_owned()
    };

    text.lines()
        .map(|line| line.trim_matches(|c: char| c.is_whitespace() || c == '\0'))
        .filter(|line| !line.is_empty())
        .map(str::to_owned)
        .collect()
}

/// Only probe running WSL distros on Windows when `configured_root` points inside the real
/// user home directory, keeping isolated/TempDir tests completely hermetic.
pub fn should_probe_wsl(configured_root: &Path) -> bool {
    if !cfg!(windows) {
        return false;
    }
    let home = user_home_dir();
    if home == Path::new(".") {
        return false;
    }
    configured_root.starts_with(&home)
}

/// Discovers `<wsl_home>/.claude` directories inside already-running WSL distributions without
/// waking stopped VMs. Returns empty on non-Windows hosts or when WSL is absent/idle.
pub fn running_wsl_claude_homes() -> Vec<PathBuf> {
    #[cfg(not(windows))]
    {
        Vec::new()
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        use std::process::{Command, Stdio};

        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        let Ok(output) = Command::new("wsl.exe")
            .args(["--list", "--running", "--quiet"])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .creation_flags(CREATE_NO_WINDOW)
            .output()
        else {
            return Vec::new();
        };
        if !output.status.success() {
            return Vec::new();
        }

        let mut claude_homes = Vec::new();
        for distro in parse_wsl_list_output(&output.stdout) {
            let unc_localhost = PathBuf::from(format!(r"\\wsl.localhost\{distro}\home"));
            let home_root = if unc_localhost.is_dir() {
                unc_localhost
            } else {
                let unc_legacy = PathBuf::from(format!(r"\\wsl$\{distro}\home"));
                if unc_legacy.is_dir() {
                    unc_legacy
                } else {
                    continue;
                }
            };
            let Ok(entries) = std::fs::read_dir(&home_root) else {
                continue;
            };
            for entry in entries.flatten() {
                let is_dir = entry.file_type().map(|t| t.is_dir()).unwrap_or(false);
                if !is_dir || entry.file_name().to_string_lossy() == "lost+found" {
                    continue;
                }
                let claude_dir = entry.path().join(".claude");
                if claude_dir.is_dir() {
                    claude_homes.push(claude_dir);
                }
            }
        }
        claude_homes
    }
}
