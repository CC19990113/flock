//! Single source of truth for ChatGPT / OpenAI Codex filesystem layout, binary/app/MSIX/WSL
//! discovery, `.cmd` shim unwrapping, and Zero-Interference guards.

use flock_core::paths::{
    codex_home, extra_cli_bin_dirs, is_forbidden_write_path, is_forbidden_write_path_with_roots,
    user_home_dir,
};
use flock_installer::InstallerPaths;
use std::collections::HashSet;
use std::ffi::OsString;
use std::path::{Path, PathBuf};

/// Canonical Flock harness identifier for ChatGPT / Codex CLI.
pub const CHATGPT_HARNESS_ID: &str = "chatgpt";

/// Canonical Flock peer & SessionGraph source identifier for ChatGPT / Codex CLI.
pub const CHATGPT_PEER_ID: &str = "chatgpt";

/// Backwards-compatible alias for [`CHATGPT_HARNESS_ID`].
pub const CODEX_HARNESS_ID: &str = CHATGPT_HARNESS_ID;

/// Backwards-compatible alias for [`CHATGPT_PEER_ID`].
pub const CODEX_PEER_ID: &str = CHATGPT_PEER_ID;

/// Canonical primary Codex CLI binary name (`codex`).
pub const CODEX_CLI_BINARY: &str = "codex";

/// Fallback CLI binary name (`chatgpt`).
pub const CHATGPT_CLI_BINARY: &str = "chatgpt";

/// Resolved filesystem layout rooted at `$HOME` and `$CODEX_HOME`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CodexLayout {
    pub home_dir: PathBuf,
    pub codex_home: PathBuf,
}

impl CodexLayout {
    /// Resolves layout from environment variables (`CODEX_HOME`, `HOME`/`USERPROFILE`/`HOMEDRIVE+HOMEPATH`),
    /// expanding leading `~/` or `~\` safely against the resolved home directory.
    pub fn from_env() -> Self {
        let home_dir = user_home_dir();
        let codex_home = match std::env::var_os("CODEX_HOME").filter(|v| !v.is_empty()) {
            Some(raw) => expand_tilde_os(&raw, &home_dir),
            None => codex_home(),
        };
        Self {
            home_dir,
            codex_home,
        }
    }

    /// Constructs a hermetic layout with explicit `(home_dir, codex_home)` roots.
    pub fn from_roots(home_dir: impl Into<PathBuf>, codex_home: impl Into<PathBuf>) -> Self {
        let home_dir = home_dir.into();
        let codex_home = expand_tilde_path(&codex_home.into(), &home_dir);
        Self {
            home_dir,
            codex_home,
        }
    }

    /// Constructs a layout from `codex_home`, deriving `home_dir` from its parent.
    pub fn from_codex_home(codex_home: impl Into<PathBuf>) -> Self {
        let codex_home = codex_home.into();
        let home_dir = codex_home
            .parent()
            .map(Path::to_path_buf)
            .unwrap_or_else(|| codex_home.clone());
        Self {
            home_dir,
            codex_home,
        }
    }

    /// Constructs a layout aligned with [`InstallerPaths`].
    ///
    /// In hermetic sandbox mode (`paths.path_env.is_none()`), this ALWAYS roots `codex_home` at
    /// `<paths.home_dir>/.codex` so host `$CODEX_HOME` env vars never leak into sandbox tests.
    pub fn from_installer_paths(paths: &InstallerPaths) -> Self {
        let codex_home = if paths.path_env.is_some()
            && let Some(raw) = std::env::var_os("CODEX_HOME").filter(|v| !v.is_empty())
        {
            expand_tilde_os(&raw, &paths.home_dir)
        } else {
            paths.home_dir.join(".codex")
        };
        Self {
            home_dir: paths.home_dir.clone(),
            codex_home,
        }
    }

    /// Codex TOML config file (`$CODEX_HOME/config.toml`).
    ///
    /// Zero-Interference Redline: Flock ONLY touches `[mcp_servers.flock]` (and `[mcp_servers.<id>]`
    /// during explicit MCP asset adoption/rollback) via `toml_edit`; model, provider, auth, and
    /// preset fields are NEVER modified.
    pub fn config_path(&self) -> PathBuf {
        self.codex_home.join("config.toml")
    }

    /// Active rollout sessions directory (`$CODEX_HOME/sessions`).
    pub fn sessions_dir(&self) -> PathBuf {
        self.codex_home.join("sessions")
    }

    /// Archived rollout sessions directory (`$CODEX_HOME/archived_sessions`).
    pub fn archived_sessions_dir(&self) -> PathBuf {
        self.codex_home.join("archived_sessions")
    }

    /// Codex thread title index (`$CODEX_HOME/session_index.jsonl`).
    pub fn session_index_path(&self) -> PathBuf {
        self.codex_home.join("session_index.jsonl")
    }

    /// Canonical writable Codex skills directory (`$CODEX_HOME/skills`).
    /// Note: `$CODEX_HOME/skills/.system` is internal to Codex and never managed/adopted.
    pub fn skills_dir(&self) -> PathBuf {
        self.codex_home.join("skills")
    }

    /// User auth credentials file (`$CODEX_HOME/auth.json`).
    /// Zero-Interference Redline: Flock NEVER reads or writes this file.
    pub fn auth_json_path(&self) -> PathBuf {
        self.codex_home.join("auth.json")
    }

    /// Codex Desktop global state (`$CODEX_HOME/.codex-global-state.json`).
    /// Zero-Interference Redline: Flock NEVER writes to this file.
    pub fn global_state_path(&self) -> PathBuf {
        self.codex_home.join(".codex-global-state.json")
    }

    /// Returns `true` when Codex data artifacts exist under `$CODEX_HOME`.
    pub fn has_codex_data_dir(&self) -> bool {
        self.codex_home.is_dir()
            || self.config_path().is_file()
            || self.sessions_dir().is_dir()
            || self.archived_sessions_dir().is_dir()
            || self.session_index_path().is_file()
            || self.skills_dir().is_dir()
    }

    /// Hard Zero-Interference Redline check against this layout's roots.
    ///
    /// Rejects:
    /// - Any macOS `*.app` / `*.app/...` bundle path
    /// - `$CODEX_HOME/auth.json` and `<home_dir>/.codex/auth.json`
    /// - `$CODEX_HOME/.codex-global-state.json`
    /// - `$CODEX_HOME/state_*.sqlite*` (including `-wal`/`-shm`/`-journal`)
    /// - `~/.gemini/config/config.json` and `$DSH_HOME/profiles/*/cordis.yml`
    pub fn is_forbidden_path(&self, path: &Path) -> bool {
        let gemini_home = self.home_dir.join(".gemini");
        let dsh_home = self.home_dir.join(".dsh");
        if is_forbidden_write_path_with_roots(path, &self.home_dir, &gemini_home, &dsh_home) {
            return true;
        }
        is_codex_forbidden_write_path(path, &self.home_dir, &self.codex_home)
    }

    /// Standard search directories for the `codex` CLI binary across macOS, Linux, and Windows.
    ///
    /// On macOS, prioritizes `/Applications/ChatGPT.app/Contents/Resources/codex-cli/bin` and
    /// `~/Applications/ChatGPT.app/Contents/Resources/codex-cli/bin` before `Codex.app` and
    /// standard package-manager bin dirs.
    pub fn codex_bin_search_dirs(&self) -> Vec<PathBuf> {
        let mut dirs = Vec::new();

        #[cfg(target_os = "macos")]
        {
            dirs.push(PathBuf::from(
                "/Applications/ChatGPT.app/Contents/Resources/codex-cli/bin",
            ));
            dirs.push(
                self.home_dir
                    .join("Applications")
                    .join("ChatGPT.app")
                    .join("Contents")
                    .join("Resources")
                    .join("codex-cli")
                    .join("bin"),
            );
            dirs.push(PathBuf::from("/Applications/Codex.app/Contents/Resources"));
            dirs.push(
                self.home_dir
                    .join("Applications")
                    .join("Codex.app")
                    .join("Contents")
                    .join("Resources"),
            );
        }

        #[cfg(target_os = "windows")]
        {
            if let Some(local) = std::env::var_os("LOCALAPPDATA").filter(|v| !v.is_empty()) {
                let local = PathBuf::from(local);
                dirs.push(
                    local
                        .join("Programs")
                        .join("ChatGPT")
                        .join("resources")
                        .join("codex-cli")
                        .join("bin"),
                );
                dirs.push(local.join("Programs").join("ChatGPT"));
            }
            let msix_pkgs = windows_msix_packages_from_reg();
            dirs.extend(collect_msix_package_sub_dirs(
                &msix_pkgs,
                "OpenAI.ChatGPT",
                &["app", "resources", "codex-cli", "bin"],
            ));
            dirs.extend(collect_msix_package_sub_dirs(
                &msix_pkgs,
                "OpenAI.ChatGPT",
                &["app", "resources"],
            ));
            dirs.extend(collect_msix_package_sub_dirs(
                &msix_pkgs,
                "OpenAI.ChatGPT",
                &["app"],
            ));

            dirs.extend(collect_msix_package_sub_dirs(
                &msix_pkgs,
                "OpenAI.Codex_",
                &["app", "resources"],
            ));
            dirs.extend(collect_msix_package_sub_dirs(
                &msix_pkgs,
                "OpenAI.Codex_",
                &["app"],
            ));
        }

        dirs.extend(extra_cli_bin_dirs(&self.home_dir));
        dirs
    }

    /// Resolves the `codex` CLI executable path across `path_env`, `extra_bin_dirs`,
    /// and (when `include_system_dirs` is true) standard platform & MSIX locations.
    /// Probes `"codex"` first across all search dirs, falling back to `"chatgpt"`.
    pub fn find_codex_binary(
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
            search_dirs.extend(self.codex_bin_search_dirs());
        }
        find_binary_in_dirs(CODEX_CLI_BINARY, &search_dirs, cfg!(windows))
            .or_else(|| find_binary_in_dirs(CHATGPT_CLI_BINARY, &search_dirs, cfg!(windows)))
    }

    /// Standard ChatGPT / Codex Desktop `.app` / MSIX executable candidates (for installation detection).
    pub fn app_bundle_candidates(&self) -> Vec<PathBuf> {
        let mut out = Vec::new();
        #[cfg(target_os = "macos")]
        {
            out.push(PathBuf::from("/Applications/ChatGPT.app"));
            out.push(self.home_dir.join("Applications").join("ChatGPT.app"));
            out.push(PathBuf::from("/Applications/Codex.app"));
            out.push(self.home_dir.join("Applications").join("Codex.app"));
        }
        #[cfg(target_os = "windows")]
        {
            let msix_pkgs = windows_msix_packages_from_reg();
            for app_dir in collect_msix_package_sub_dirs(&msix_pkgs, "OpenAI.ChatGPT", &["app"]) {
                out.push(app_dir.join("ChatGPT.exe"));
            }
            if let Some(local) = std::env::var_os("LOCALAPPDATA").filter(|v| !v.is_empty()) {
                let local = PathBuf::from(local);
                out.push(local.join("Programs").join("ChatGPT").join("ChatGPT.exe"));
                out.push(local.join("Microsoft").join("WindowsApps").join("codex.exe"));
            }
            for app_dir in collect_msix_package_sub_dirs(&msix_pkgs, "OpenAI.Codex_", &["app"]) {
                out.push(app_dir.join("Codex.exe"));
            }
        }
        out
    }

    /// Finds an installed ChatGPT / Codex bundle/executable if present on disk.
    pub fn find_app_bundle(&self, explicit_override: Option<&Path>) -> Option<PathBuf> {
        if let Some(explicit) = explicit_override {
            if explicit.exists() {
                return Some(explicit.to_path_buf());
            }
            #[cfg(target_os = "macos")]
            if explicit == Path::new("/Applications/ChatGPT.app") {
                let user_app = self.home_dir.join("Applications").join("ChatGPT.app");
                if user_app.exists() {
                    return Some(user_app);
                }
            } else if explicit == Path::new("/Applications/Codex.app") {
                let user_app = self.home_dir.join("Applications").join("Codex.app");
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

/// Environment-rooted Zero-Interference forbidden write path check for Codex & Flock.
pub fn is_forbidden_path(path: &Path) -> bool {
    let home = user_home_dir();
    let codex = codex_home();
    is_forbidden_write_path(path) || is_codex_forbidden_write_path(path, &home, &codex)
}

fn is_codex_forbidden_write_path(path: &Path, home_dir: &Path, codex_home_dir: &Path) -> bool {
    let case_insensitive = cfg!(any(windows, target_os = "macos"));
    let cand = normalize_cmp_path(path, case_insensitive);

    // Reject auth.json and .codex-global-state.json under either codex_home or ~/.codex.
    let roots = [codex_home_dir.to_path_buf(), home_dir.join(".codex")];
    for root in &roots {
        for forbidden_name in ["auth.json", ".codex-global-state.json"] {
            let target = normalize_cmp_path(&root.join(forbidden_name), case_insensitive);
            if cand == target {
                return true;
            }
        }
        // Reject state_*.sqlite and its SQLite sidecars (-wal, -shm, -journal).
        let root_cmp = normalize_cmp_path(root, case_insensitive);
        if let Some(rel) = cand.strip_prefix(&format!("{root_cmp}/"))
            && !rel.contains('/')
            && rel.starts_with("state_")
            && (rel.ends_with(".sqlite")
                || rel.ends_with(".sqlite-wal")
                || rel.ends_with(".sqlite-shm")
                || rel.ends_with(".sqlite-journal"))
        {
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

/// Validates that `id` is a safe Codex session identifier (rejects traversal/separators/NUL).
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

/// Returns whether `path` is an absolute filesystem workspace path.
///
/// This accepts POSIX paths, drive-letter paths, standard UNC paths, and the
/// Windows verbatim forms (`\\?\C:\...` and `\\?\UNC\server\share\...`).
pub fn is_absolute_workspace(path: &str) -> bool {
    let trimmed = path.trim();
    if trimmed.starts_with('\\') && !trimmed.starts_with(r"\\") {
        return false;
    }
    let normalized = workspace_slashes(trimmed);
    if let Some(unc) = normalized.strip_prefix("//") {
        return unc.split_once('/').is_some_and(|(host, rest)| {
            !matches!(host, "" | "." | ".." | "?")
                && !matches!(rest.split('/').next(), Some("" | "." | ".."))
        });
    }
    normalized.starts_with('/')
        || matches!(
            normalized.as_bytes(),
            [b'a'..=b'z' | b'A'..=b'Z', b':', b'/', ..]
        )
}

fn workspace_slashes(path: &str) -> String {
    let mut normalized = path.trim().replace('\\', "/");
    if normalized
        .get(..8)
        .is_some_and(|p| p.eq_ignore_ascii_case("//?/unc/"))
    {
        normalized.replace_range(..8, "//");
    } else if normalized.starts_with("//?/") {
        normalized.replace_range(..4, "");
    } else if normalized.starts_with("///") {
        // Exactly two leading slashes identify a UNC path.
        normalized.replace_range(
            ..normalized.len() - normalized.trim_start_matches('/').len(),
            "/",
        );
    }
    normalized
}

/// Comparison key shared by discovery and runtime routing. Keep the leading
/// double slash of UNC paths and distinguish drive roots from relative drives.
pub fn normalize_workspace_key(path: &str) -> String {
    let mut normalized = workspace_slashes(path);
    if normalized.starts_with('/') && !normalized.starts_with("//") {
        let mut key = String::from("/");
        for part in normalized.split('/').filter(|p| !p.is_empty() && *p != ".") {
            if key.len() > 1 {
                key.push('/');
            }
            key.push_str(part);
        }
        normalized = key;
    }
    let root = if normalized.as_bytes().get(1..3) == Some(b":/") {
        3
    } else {
        1
    };
    while normalized.len() > root && normalized.ends_with('/') {
        normalized.pop();
    }
    if cfg!(windows) {
        normalized = normalized.to_lowercase();
    }
    normalized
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
// Windows Store MSIX (`OpenAI.Codex_*`) Discovery
// ============================================================================

/// Extracts a numeric version sort key from an MSIX `PackageFullName` like
/// `OpenAI.Codex_26.1201.5006.0_x64__abc`.
pub fn msix_package_version_key(package_full_name: &str, prefix: &str) -> Vec<u64> {
    let rest = package_full_name.get(prefix.len()..).unwrap_or("");
    let version_part = rest.split('_').next().unwrap_or("");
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
            // Format: `PackageRootFolder    REG_SZ    C:\Program Files\WindowsApps\...`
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
fn windows_msix_packages_from_reg() -> Vec<(String, PathBuf)> {
    use std::os::windows::process::CommandExt;
    use std::process::{Command, Stdio};

    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    query_msix_packages(|args| {
        let output = Command::new("reg")
            .args(args)
            .stdin(Stdio::null())
            .stderr(Stdio::null())
            .creation_flags(CREATE_NO_WINDOW)
            .output()
            .ok()?;
        output
            .status
            .success()
            .then(|| String::from_utf8_lossy(&output.stdout).into_owned())
    })
}

// One shallow listing for both products, followed by a value lookup only
// for matching package keys. Recursing into all installed apps is very slow.
#[cfg(any(windows, test))]
fn query_msix_packages(mut query: impl FnMut(&[&str]) -> Option<String>) -> Vec<(String, PathBuf)> {
    const REG_PATH: &str = r"HKCU\Software\Classes\Local Settings\Software\Microsoft\Windows\CurrentVersion\AppModel\Repository\Packages";
    let Some(listing) = query(&["query", REG_PATH]) else {
        return Vec::new();
    };
    let mut packages = Vec::new();
    for key in listing
        .lines()
        .map(str::trim)
        .filter(|s| s.starts_with("HKEY_"))
    {
        let Some((_, name)) = key.rsplit_once('\\') else {
            continue;
        };
        if (name.starts_with("OpenAI.ChatGPT") || name.starts_with("OpenAI.Codex_"))
            && let Some(value) = query(&["query", key, "/v", "PackageRootFolder"])
        {
            packages.extend(parse_reg_query_msix_packages(&value, name));
        }
    }
    packages
}

#[test]
fn msix_queries_only_matching_package_roots_without_recursion() {
    let mut calls = 0;
    let packages = query_msix_packages(|args| {
        calls += 1;
        match args {
            ["query", root] if root.ends_with(r"\Repository\Packages") => Some(
                "HKEY_CURRENT_USER\\Other\nHKEY_CURRENT_USER\\OpenAI.CodexPrimaryRuntime.v1\n\
                 HKEY_CURRENT_USER\\OpenAI.Codex_2\nHKEY_CURRENT_USER\\OpenAI.ChatGPT_3"
                    .into(),
            ),
            ["query", key, "/v", "PackageRootFolder"] if key.ends_with("Codex_2") => None,
            ["query", key, "/v", "PackageRootFolder"] if key.ends_with("ChatGPT_3") => Some(
                format!("{key}\n  PackageRootFolder REG_SZ C:\\Program Files\\Example"),
            ),
            _ => panic!("unexpected registry query"),
        }
    });
    assert_eq!(calls, 3);
    assert_eq!(
        packages,
        [(
            "OpenAI.ChatGPT_3".into(),
            PathBuf::from(r"C:\Program Files\Example")
        )]
    );
}

// ============================================================================
// WSL `.codex` Probe Helpers
// ============================================================================

/// Parses `wsl.exe --list --running --quiet` stdout, handling both UTF-16LE (with or
/// without BOM, as Windows `wsl.exe` emits by default) and UTF-8.
pub fn parse_wsl_list_output(raw: &[u8]) -> Vec<String> {
    let text = if raw.starts_with(&[0xFF, 0xFE]) {
        let u16s: Vec<u16> = raw[2..]
            .as_chunks::<2>()
            .0
            .iter()
            .copied()
            .map(u16::from_le_bytes)
            .collect();
        String::from_utf16_lossy(&u16s)
    } else if raw.len() >= 2
        && raw.len().is_multiple_of(2)
        && raw.iter().skip(1).step_by(2).any(|&b| b == 0)
    {
        let u16s: Vec<u16> = raw
            .as_chunks::<2>()
            .0
            .iter()
            .copied()
            .map(u16::from_le_bytes)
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
    configured_root.starts_with(&home) && !configured_root.starts_with(std::env::temp_dir())
}

/// Discovers `<wsl_home>/.codex` directories inside already-running WSL distributions without
/// waking stopped VMs. Returns empty on non-Windows hosts or when WSL is absent/idle.
pub fn running_wsl_codex_homes() -> Vec<PathBuf> {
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

        let mut codex_homes = Vec::new();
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
                let codex_dir = entry.path().join(".codex");
                if codex_dir.is_dir() {
                    codex_homes.push(codex_dir);
                }
            }
        }
        codex_homes
    }
}
