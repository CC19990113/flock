//! Single source of truth for Kimi Code CLI (`MoonshotAI/kimi-code`) filesystem layout,
//! CLI discovery (standalone, Homebrew, npm/nvm/fnm/volta/bun, Windows `.cmd` shim unwrapping),
//! read-only legacy `~/.kimi/` fallback paths, and Zero-Interference guards.

use flock_core::paths::{
    extra_cli_bin_dirs, is_forbidden_write_path_with_roots,
    is_kimi_forbidden_write_path_with_roots, kimi_home, user_home_dir,
};
use flock_installer::InstallerPaths;
use std::collections::HashSet;
use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};

/// Canonical Flock harness identifier for Kimi Code.
pub const KIMI_HARNESS_ID: &str = "kimi";

/// Canonical Flock peer identifier for Kimi Code.
pub const KIMI_PEER_ID: &str = "kimi";

/// Canonical human-friendly display name for Kimi Code.
pub const KIMI_DISPLAY_NAME: &str = "Kimi Code";

/// Canonical Kimi Code CLI binary name.
pub const KIMI_CLI_BINARY: &str = "kimi";

/// Supported CLI binary names in discovery priority order.
pub const KIMI_CLI_BINARY_ALIASES: &[&str] = &["kimi"];

/// Canonical SessionGraph source identifier for Kimi Code.
pub const KIMI_SESSIONGRAPH_SOURCE_ID: &str = "kimi";

/// Canonical SessionGraph display name for Kimi Code.
pub const KIMI_SESSIONGRAPH_DISPLAY_NAME: &str = "Kimi Code";

/// Resolved filesystem layout rooted at `$HOME`, `$KIMI_CODE_HOME` / `$KIMI_HOME` / `~/.kimi-code`,
/// read-only legacy `~/.kimi`, and `$FLOCK_HOME`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KimiLayout {
    pub home_dir: PathBuf,
    pub kimi_home: PathBuf,
    pub legacy_kimi_home: PathBuf,
    pub flock_home: PathBuf,
}

impl KimiLayout {
    /// Resolves layout from environment variables (`KIMI_CODE_HOME`, `KIMI_HOME`, `FLOCK_HOME`,
    /// `HOME`/`USERPROFILE`).
    pub fn from_env() -> Self {
        let home_dir = user_home_dir();
        let kimi_dir = std::env::var_os("KIMI_CODE_HOME")
            .filter(|v| !v.is_empty())
            .or_else(|| std::env::var_os("KIMI_HOME").filter(|v| !v.is_empty()))
            .map(|raw| expand_tilde_os(&raw, &home_dir))
            .unwrap_or_else(kimi_home);
        let legacy_kimi_home = home_dir.join(".kimi");
        let flock_dir = flock_core::paths::flock_home();
        Self {
            home_dir,
            kimi_home: kimi_dir,
            legacy_kimi_home,
            flock_home: flock_dir,
        }
    }

    /// Constructs a hermetic layout with explicit `(home_dir, kimi_home)` roots.
    pub fn from_roots(home_dir: impl Into<PathBuf>, kimi_home: impl Into<PathBuf>) -> Self {
        let home_dir = home_dir.into();
        let kimi_home = expand_tilde_path(&kimi_home.into(), &home_dir);
        let legacy_kimi_home = home_dir.join(".kimi");
        let flock_home = home_dir.join(".config").join("flock");
        Self {
            home_dir,
            kimi_home,
            legacy_kimi_home,
            flock_home,
        }
    }

    /// Constructs a hermetic layout with explicit `(home_dir, kimi_home, legacy_kimi_home, flock_home)`.
    pub fn from_roots_full(
        home_dir: impl Into<PathBuf>,
        kimi_home: impl Into<PathBuf>,
        legacy_kimi_home: impl Into<PathBuf>,
        flock_home: impl Into<PathBuf>,
    ) -> Self {
        let home_dir = home_dir.into();
        let kimi_home = expand_tilde_path(&kimi_home.into(), &home_dir);
        let legacy_kimi_home = expand_tilde_path(&legacy_kimi_home.into(), &home_dir);
        let flock_home = expand_tilde_path(&flock_home.into(), &home_dir);
        Self {
            home_dir,
            kimi_home,
            legacy_kimi_home,
            flock_home,
        }
    }

    /// Constructs a hermetic layout from `kimi_home`, deriving `home_dir` from its parent.
    pub fn from_kimi_home(kimi_home_dir: impl Into<PathBuf>) -> Self {
        let kimi_home = kimi_home_dir.into();
        let home_dir = kimi_home
            .parent()
            .map(Path::to_path_buf)
            .unwrap_or_else(|| kimi_home.clone());
        Self::from_roots(home_dir, kimi_home)
    }

    /// Constructs a layout aligned with [`InstallerPaths`].
    ///
    /// In hermetic sandbox mode (`paths.path_env.is_none()`), this ALWAYS roots `kimi_home`
    /// under `paths.home_dir/.kimi-code` so host environment variables (`KIMI_CODE_HOME` /
    /// `KIMI_HOME`) never leak into tests.
    pub fn from_installer_paths(paths: &InstallerPaths) -> Self {
        let use_env = paths.path_env.is_some();
        let kimi_dir = if use_env {
            std::env::var_os("KIMI_CODE_HOME")
                .filter(|v| !v.is_empty())
                .or_else(|| std::env::var_os("KIMI_HOME").filter(|v| !v.is_empty()))
                .map(|raw| expand_tilde_os(&raw, &paths.home_dir))
                .unwrap_or_else(|| paths.home_dir.join(".kimi-code"))
        } else {
            paths.home_dir.join(".kimi-code")
        };

        Self {
            home_dir: paths.home_dir.clone(),
            kimi_home: kimi_dir,
            legacy_kimi_home: paths.home_dir.join(".kimi"),
            flock_home: paths.flock_home.clone(),
        }
    }

    /// Kimi Code user MCP configuration (`<kimi_home>/mcp.json`).
    ///
    /// Zero-Interference Redline: Flock ONLY manages `mcpServers.flock` (and explicit
    /// MCP asset adoption/rollback entries under `mcpServers.*`).
    pub fn mcp_json_path(&self) -> PathBuf {
        self.kimi_home.join("mcp.json")
    }

    /// Kimi Code main TOML config (`<kimi_home>/config.toml`, strictly forbidden for writes).
    pub fn config_toml_path(&self) -> PathBuf {
        self.kimi_home.join("config.toml")
    }

    /// Kimi Code TUI preferences (`<kimi_home>/tui.toml`, strictly forbidden for writes).
    pub fn tui_toml_path(&self) -> PathBuf {
        self.kimi_home.join("tui.toml")
    }

    /// Kimi Code credentials directory (`<kimi_home>/credentials`, strictly forbidden for writes).
    pub fn credentials_dir(&self) -> PathBuf {
        self.kimi_home.join("credentials")
    }

    /// Canonical writable Kimi Code user skills directory (`<kimi_home>/skills`).
    ///
    /// Zero-Interference: never points to shared `~/.agents/skills/`.
    pub fn skills_dir(&self) -> PathBuf {
        self.kimi_home.join("skills")
    }

    /// Optional read-only legacy `kimi-cli` skills directory (`~/.kimi/skills`).
    pub fn legacy_skills_dir(&self) -> PathBuf {
        self.legacy_kimi_home.join("skills")
    }

    /// Kimi Code standalone CLI bin directory (`<kimi_home>/bin`).
    pub fn bin_dir(&self) -> PathBuf {
        self.kimi_home.join("bin")
    }

    /// Kimi Code global session index (`<kimi_home>/session_index.jsonl`, strictly read-only).
    pub fn session_index_path(&self) -> PathBuf {
        self.kimi_home.join("session_index.jsonl")
    }

    /// Kimi Code sessions directory (`<kimi_home>/sessions`, strictly read-only).
    pub fn sessions_dir(&self) -> PathBuf {
        self.kimi_home.join("sessions")
    }

    /// Optional read-only legacy `kimi-cli` sessions directory (`~/.kimi/sessions`).
    pub fn legacy_sessions_dir(&self) -> PathBuf {
        self.legacy_kimi_home.join("sessions")
    }

    /// Returns `true` when Kimi Code (`~/.kimi-code` / `$KIMI_CODE_HOME`) data directory exists.
    ///
    /// Strict anti-false-positive: does NOT return `true` merely because home directory exists.
    pub fn has_kimi_data_dir(&self) -> bool {
        self.kimi_home.is_dir()
            || self.mcp_json_path().is_file()
            || self.config_toml_path().is_file()
            || self.sessions_dir().is_dir()
            || self.session_index_path().is_file()
    }

    /// Hard Zero-Interference Redline check against this layout's roots.
    ///
    /// Strictly rejects:
    /// - `<kimi_home>/config.toml`, `<kimi_home>/tui.toml`, `<kimi_home>/credentials/**`
    /// - `~/.kimi/config.toml`, `~/.kimi/tui.toml`, `~/.kimi/credentials/**`, `~/.kimi/mcp-oauth/**`
    /// - Any macOS `.app` bundle (including Kimi Code Desktop `.app`)
    /// - All global Flock redlines (`~/.gemini/config/config.json`, `$DSH_HOME/sessiongraph/index.db*`, etc.)
    pub fn is_forbidden_path(&self, path: &Path) -> bool {
        let gemini_home = self.home_dir.join(".gemini");
        let dsh_home = self.home_dir.join(".dsh");
        if is_forbidden_write_path_with_roots(path, &self.home_dir, &gemini_home, &dsh_home) {
            return true;
        }
        is_kimi_forbidden_write_path_with_roots(path, &self.home_dir, &self.kimi_home)
    }

    /// Standard Kimi Code CLI search directories across macOS, Linux, and Windows.
    ///
    /// Probes:
    /// - `<kimi_home>/bin` & `~/.kimi-code/bin` (official standalone installer)
    /// - `/opt/homebrew/bin` & `/usr/local/bin` (Homebrew / system)
    /// - npm global / nvm / fnm / volta / bun (`~/.npm-global/bin`, `~/.volta/bin`, `~/.bun/bin`,
    ///   `~/.fnm/aliases/default/bin`, `~/.nvm/versions/node/*/bin`)
    /// - `~/.local/bin` (uv / pipx fallback)
    /// - Windows `%USERPROFILE%\.kimi-code\bin`, `%APPDATA%\npm`, plus `extra_cli_bin_dirs`
    pub fn cli_bin_search_dirs(&self) -> Vec<PathBuf> {
        let mut dirs = vec![
            self.bin_dir(),
            self.home_dir.join(".kimi-code").join("bin"),
        ];

        #[cfg(target_os = "macos")]
        {
            dirs.push(PathBuf::from("/opt/homebrew/bin"));
            dirs.push(PathBuf::from("/usr/local/bin"));
        }

        #[cfg(not(any(target_os = "macos", windows)))]
        {
            dirs.push(PathBuf::from("/usr/local/bin"));
            dirs.push(PathBuf::from("/usr/bin"));
        }

        #[cfg(windows)]
        {
            if let Some(appdata) = std::env::var_os("APPDATA").filter(|v| !v.is_empty()) {
                dirs.push(PathBuf::from(appdata).join("npm"));
            }
        }

        // Common Node / JS / user package-manager bin locations (npm global, nvm, fnm, volta, bun)
        dirs.push(self.home_dir.join(".npm-global").join("bin"));
        dirs.push(self.home_dir.join(".volta").join("bin"));
        dirs.push(self.home_dir.join(".bun").join("bin"));
        dirs.push(
            self.home_dir
                .join(".fnm")
                .join("aliases")
                .join("default")
                .join("bin"),
        );
        #[cfg(target_os = "macos")]
        {
            dirs.push(
                self.home_dir
                    .join("Library")
                    .join("Application Support")
                    .join("fnm")
                    .join("aliases")
                    .join("default")
                    .join("bin"),
            );
        }
        if let Some(nvm_bin) = std::env::var_os("NVM_BIN").filter(|v| !v.is_empty()) {
            dirs.push(PathBuf::from(nvm_bin));
        }
        collect_nvm_node_bin_dirs(&self.home_dir, &mut dirs);

        // User local bin (uv / pipx / standalone fallback)
        dirs.push(self.home_dir.join(".local").join("bin"));

        dirs.extend(extra_cli_bin_dirs(&self.home_dir));
        dirs
    }

    /// Probes for the `kimi` CLI binary across `path_env`, `extra_bin_dirs`, and (when
    /// `include_system_dirs` is `true`) [`Self::cli_bin_search_dirs`].
    pub fn find_cli(
        &self,
        path_env: Option<&OsString>,
        extra_bin_dirs: &[PathBuf],
        include_system_dirs: bool,
    ) -> Option<PathBuf> {
        let mut search_dirs = Vec::new();
        if let Some(path_val) = path_env {
            search_dirs.extend(std::env::split_paths(path_val));
        }
        search_dirs.extend(extra_bin_dirs.iter().cloned());
        if include_system_dirs {
            search_dirs.extend(self.cli_bin_search_dirs());
        }

        find_binary_in_dirs(&search_dirs, KIMI_CLI_BINARY_ALIASES)
    }

    /// Combined search directories used for Windows `.cmd`/`.bat` shim unwrapping (`node` lookup).
    pub fn shim_search_dirs(&self, path_env: Option<&OsString>) -> Vec<PathBuf> {
        let mut dirs = Vec::new();
        if let Some(p) = path_env {
            dirs.extend(std::env::split_paths(p));
        }
        dirs.extend(self.cli_bin_search_dirs());
        dirs
    }
}

fn collect_nvm_node_bin_dirs(home_dir: &Path, out: &mut Vec<PathBuf>) {
    let nvm_versions = home_dir.join(".nvm").join("versions").join("node");
    let Ok(entries) = fs::read_dir(&nvm_versions) else {
        return;
    };
    let mut bins: Vec<PathBuf> = entries
        .flatten()
        .map(|e| e.path().join("bin"))
        .filter(|p| p.is_dir())
        .collect();
    // Reverse lexical order so newer versions (e.g. v22 > v20 > v18) are preferred first.
    bins.sort();
    bins.reverse();
    out.extend(bins);
}

/// Expands leading `~`, `~/...`, or `~\...` against `home_dir`.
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

fn expand_tilde_os(raw: &std::ffi::OsStr, home_dir: &Path) -> PathBuf {
    match raw.to_str() {
        Some(s) => expand_tilde_with_home(s, home_dir),
        None => PathBuf::from(raw),
    }
}

fn expand_tilde_path(path: &Path, home_dir: &Path) -> PathBuf {
    match path.to_str() {
        Some(s) if s == "~" || s.starts_with("~/") || s.starts_with("~\\") => {
            expand_tilde_with_home(s, home_dir)
        }
        _ => path.to_path_buf(),
    }
}

/// Checks whether `path` is an existing executable file (Unix `+x` or Windows regular file).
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

/// Returns `true` if `path` is a Windows `.cmd` or `.bat` batch wrapper (case-insensitive).
pub fn is_windows_batch_file(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("cmd") || e.eq_ignore_ascii_case("bat"))
}

/// Searches `dirs` for the first matching executable binary from `names` (Windows extension priority).
pub fn find_binary_in_dirs(dirs: &[PathBuf], names: &[&str]) -> Option<PathBuf> {
    find_binary_in_dirs_mode(dirs, names, cfg!(windows))
}

/// Platform-parameterized binary search (useful for cross-platform unit tests).
pub fn find_binary_in_dirs_mode(
    dirs: &[PathBuf],
    names: &[&str],
    windows_mode: bool,
) -> Option<PathBuf> {
    let mut seen = HashSet::new();
    for dir in dirs {
        if dir.as_os_str().is_empty() || !seen.insert(dir.clone()) {
            continue;
        }
        for name in names {
            if windows_mode {
                let has_ext = Path::new(name).extension().is_some();
                if !has_ext {
                    for ext in ["exe", "cmd", "bat", "com"] {
                        let cand = dir.join(format!("{name}.{ext}"));
                        if cand.is_file() {
                            return Some(cand);
                        }
                    }
                }
                let cand = dir.join(name);
                if cand.is_file() {
                    return Some(cand);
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

/// Unwraps a Windows `.cmd`/`.bat` shim (e.g. `%APPDATA%\npm\kimi.cmd`) directly to a native
/// executable (`node.exe <script>` or `<target>.exe`) so multiline prompts are never truncated
/// or corrupted by `cmd.exe`.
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
            find_binary_in_dirs_mode(search_dirs, &["node"], windows_mode)?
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

/// Validates a Kimi Code session ID to prevent path traversal, directory separators, and NUL bytes.
pub fn validate_session_id(session_id: &str) -> bool {
    let s = session_id.trim();
    if s.is_empty() || s.len() > 200 || s == "." || s == ".." {
        return false;
    }
    !s.contains('/')
        && !s.contains('\\')
        && !s.contains('\0')
        && !s.contains("..")
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
}

/// Standalone Zero-Interference forbidden-path check for Kimi Code relative to `(home_dir, kimi_home)`.
pub fn is_forbidden_path(path: &Path, home_dir: &Path, kimi_home_dir: &Path) -> bool {
    KimiLayout::from_roots(home_dir, kimi_home_dir).is_forbidden_path(path)
}
