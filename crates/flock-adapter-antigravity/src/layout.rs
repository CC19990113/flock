//! Single source of truth for Antigravity filesystem layout, binary/app discovery,
//! and Zero-Interference path policies.

use flock_core::paths::{
    gemini_home, is_forbidden_config_path, is_forbidden_config_path_with_roots, user_home_dir,
};
use flock_installer::InstallerPaths;
use serde::Deserialize;
use std::fmt;
use std::path::{Path, PathBuf};

/// The three Antigravity `<app_data_dir>` subdirectories under `$GEMINI_HOME`:
/// - `antigravity` (Antigravity 2.0 Desktop App)
/// - `antigravity-cli` (`agy` CLI)
/// - `antigravity-ide` (Antigravity IDE)
pub const APP_DATA_DIR_NAMES: [&str; 3] = ["antigravity", "antigravity-cli", "antigravity-ide"];

/// Canonical Antigravity harness & peer identifier.
pub const ANTIGRAVITY_PEER_ID: &str = "antigravity";

/// Canonical Antigravity CLI binary name.
pub const AGY_CLI_BINARY: &str = "agy";

/// Candidate Antigravity Language Server daemon endpoint discovered from
/// `<app_data_dir>/daemon/hub_<port>.json` (CSRF token redacted in `Debug`).
#[derive(Clone, PartialEq, Eq)]
pub struct DaemonHubCandidate {
    pub path: PathBuf,
    pub http_port: u16,
    pub csrf_token: String,
    pub pid: Option<u32>,
    pub ls_version: Option<String>,
    pub subclient_type: Option<String>,
    pub modified_ms: u128,
}

impl fmt::Debug for DaemonHubCandidate {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DaemonHubCandidate")
            .field("path", &self.path)
            .field("http_port", &self.http_port)
            .field("csrf_token", &"[REDACTED]")
            .field("pid", &self.pid)
            .field("ls_version", &self.ls_version)
            .field("subclient_type", &self.subclient_type)
            .field("modified_ms", &self.modified_ms)
            .finish()
    }
}

#[derive(Deserialize)]
struct RawDaemonHubFile {
    #[serde(rename = "httpPort", default)]
    http_port: u16,
    #[serde(rename = "csrfToken", default)]
    csrf_token: String,
    #[serde(default)]
    pid: Option<u32>,
    #[serde(rename = "lsVersion", default)]
    ls_version: Option<String>,
    #[serde(rename = "subclientType", default)]
    subclient_type: Option<String>,
}

/// Resolved filesystem layout rooted at `$HOME` and `$GEMINI_HOME`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AntigravityLayout {
    pub home_dir: PathBuf,
    pub gemini_home: PathBuf,
}

impl AntigravityLayout {
    /// Resolves layout from environment variables (`GEMINI_HOME`, `HOME`/`USERPROFILE`).
    pub fn from_env() -> Self {
        Self {
            home_dir: user_home_dir(),
            gemini_home: gemini_home(),
        }
    }

    /// Constructs a hermetic layout with explicit roots (ideal for tests & sandboxes).
    pub fn from_roots(home_dir: impl Into<PathBuf>, gemini_home: impl Into<PathBuf>) -> Self {
        Self {
            home_dir: home_dir.into(),
            gemini_home: gemini_home.into(),
        }
    }

    /// Constructs a layout from a `gemini_home` root, deriving `home_dir` from its parent.
    pub fn from_gemini_home(gemini_home: impl Into<PathBuf>) -> Self {
        let gemini_home = gemini_home.into();
        let home_dir = gemini_home
            .parent()
            .map(Path::to_path_buf)
            .unwrap_or_else(|| gemini_home.clone());
        Self {
            home_dir,
            gemini_home,
        }
    }

    /// Constructs a layout aligned with [`InstallerPaths`].
    pub fn from_installer_paths(paths: &InstallerPaths) -> Self {
        Self {
            home_dir: paths.home_dir.clone(),
            gemini_home: paths.gemini_home.clone(),
        }
    }

    /// Returns all 3 `<app_data_dir>` roots:
    /// `$GEMINI_HOME/antigravity`, `$GEMINI_HOME/antigravity-cli`, `$GEMINI_HOME/antigravity-ide`.
    pub fn app_data_dirs(&self) -> Vec<PathBuf> {
        APP_DATA_DIR_NAMES
            .iter()
            .map(|name| self.gemini_home.join(name))
            .collect()
    }

    /// Returns all 3 `<app_data_dir>/brain` directories.
    pub fn brain_dirs(&self) -> Vec<PathBuf> {
        self.app_data_dirs()
            .into_iter()
            .map(|dir| dir.join("brain"))
            .collect()
    }

    /// Returns all 3 `<app_data_dir>/conversation_summaries.db` paths.
    pub fn summaries_db_paths(&self) -> Vec<PathBuf> {
        self.app_data_dirs()
            .into_iter()
            .map(|dir| dir.join("conversation_summaries.db"))
            .collect()
    }

    /// Returns all 3 `<app_data_dir>/daemon` directories where Antigravity writes
    /// live `hub_<port>.json` discovery files.
    pub fn daemon_dirs(&self) -> Vec<PathBuf> {
        self.app_data_dirs()
            .into_iter()
            .map(|dir| dir.join("daemon"))
            .collect()
    }

    /// Scans all `<app_data_dir>/daemon/hub_*.json` discovery files (read-only),
    /// ordered with primary `"hub"` entries first and newest modification time first.
    pub fn discover_daemon_hub_candidates(&self) -> Vec<DaemonHubCandidate> {
        let mut out = Vec::new();
        for dir in self.daemon_dirs() {
            let Ok(entries) = std::fs::read_dir(&dir) else {
                continue;
            };
            for entry in entries.flatten() {
                let path = entry.path();
                let Some(file_name) = path.file_name().and_then(|n| n.to_str()) else {
                    continue;
                };
                let lower = file_name.to_ascii_lowercase();
                if !lower.starts_with("hub_") || !lower.ends_with(".json") {
                    continue;
                }
                let Ok(meta) = entry.metadata() else {
                    continue;
                };
                if !meta.is_file() {
                    continue;
                }
                let Ok(raw) = std::fs::read_to_string(&path) else {
                    continue;
                };
                let Ok(parsed) = serde_json::from_str::<RawDaemonHubFile>(&raw) else {
                    continue;
                };
                let csrf = parsed.csrf_token.trim().to_string();
                if parsed.http_port == 0 || csrf.is_empty() {
                    continue;
                }
                let modified_ms = meta
                    .modified()
                    .ok()
                    .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                    .map(|d| d.as_millis())
                    .unwrap_or(0);
                out.push(DaemonHubCandidate {
                    path,
                    http_port: parsed.http_port,
                    csrf_token: csrf,
                    pid: parsed.pid,
                    ls_version: parsed
                        .ls_version
                        .map(|s| s.trim().to_string())
                        .filter(|s| !s.is_empty()),
                    subclient_type: parsed
                        .subclient_type
                        .map(|s| s.trim().to_string())
                        .filter(|s| !s.is_empty()),
                    modified_ms,
                });
            }
        }

        out.sort_by(|a, b| {
            let a_primary = a
                .subclient_type
                .as_deref()
                .is_none_or(|t| t.eq_ignore_ascii_case("hub"));
            let b_primary = b
                .subclient_type
                .as_deref()
                .is_none_or(|t| t.eq_ignore_ascii_case("hub"));
            b_primary
                .cmp(&a_primary)
                .then_with(|| b.modified_ms.cmp(&a.modified_ms))
                .then_with(|| a.http_port.cmp(&b.http_port))
        });
        out
    }

    /// Global Antigravity MCP config (`$GEMINI_HOME/config/mcp_config.json`), shared by App/CLI/IDE.
    pub fn global_mcp_config_path(&self) -> PathBuf {
        self.gemini_home.join("config").join("mcp_config.json")
    }

    /// Legacy Antigravity MCP config (`$GEMINI_HOME/antigravity/mcp_config.json`).
    pub fn legacy_mcp_config_path(&self) -> PathBuf {
        self.gemini_home.join("antigravity").join("mcp_config.json")
    }

    /// Global plugins root (`$GEMINI_HOME/config/plugins`).
    pub fn plugins_dir(&self) -> PathBuf {
        self.gemini_home.join("config").join("plugins")
    }

    /// Antigravity `migrated-settings` plugin directory (`$GEMINI_HOME/config/plugins/migrated-settings`).
    pub fn migrated_settings_dir(&self) -> PathBuf {
        self.plugins_dir().join("migrated-settings")
    }

    /// Destination directory where Flock's Antigravity plugin is installed (`$GEMINI_HOME/config/plugins/flock`).
    pub fn plugin_dest_dir(&self) -> PathBuf {
        self.plugins_dir().join("flock")
    }

    /// Canonical writable global skills directory (`$GEMINI_HOME/config/skills`).
    pub fn canonical_skills_dir(&self) -> PathBuf {
        self.gemini_home.join("config").join("skills")
    }

    /// Antigravity projects metadata directory (`$GEMINI_HOME/config/projects`).
    pub fn projects_dir(&self) -> PathBuf {
        self.gemini_home.join("config").join("projects")
    }

    /// Antigravity forbidden config file (`$GEMINI_HOME/config/config.json`).
    pub fn forbidden_config_path(&self) -> PathBuf {
        self.gemini_home.join("config").join("config.json")
    }

    /// Returns `true` if `path` matches a Zero-Interference forbidden path (e.g. `config.json`)
    /// resolved against this layout's `home_dir` and `gemini_home`.
    pub fn is_forbidden_path(&self, path: &Path) -> bool {
        is_forbidden_config_path_with_roots(path, &self.home_dir, &self.gemini_home)
    }

    /// Returns `true` if at least one of the 3 Antigravity `<app_data_dir>` directories exists.
    pub fn has_antigravity_data_dir(&self) -> bool {
        self.app_data_dirs().into_iter().any(|dir| dir.is_dir())
    }

    /// Returns the expected `transcript.jsonl` path inside a specific `brain_root`,
    /// rejecting unsafe `session_id` values.
    pub fn transcript_path_in(brain_root: &Path, session_id: &str) -> Option<PathBuf> {
        if !validate_session_id(session_id) {
            return None;
        }
        Some(
            brain_root
                .join(session_id.trim())
                .join(".system_generated")
                .join("logs")
                .join("transcript.jsonl"),
        )
    }

    /// Returns the sibling `transcript_full.jsonl` path for a given `transcript.jsonl` path.
    pub fn transcript_full_path_for(transcript_path: &Path) -> PathBuf {
        transcript_path
            .parent()
            .map(|p| p.join("transcript_full.jsonl"))
            .unwrap_or_else(|| PathBuf::from("transcript_full.jsonl"))
    }

    /// Searches all 3 `<app_data_dir>/brain` roots for an existing `transcript.jsonl` for `session_id`.
    /// When present in multiple roots, prefers the one with the latest modification time.
    pub fn locate_transcript(&self, session_id: &str) -> Option<PathBuf> {
        if !validate_session_id(session_id) {
            return None;
        }
        let mut best: Option<(PathBuf, u128)> = None;
        for brain in self.brain_dirs() {
            let Some(candidate) = Self::transcript_path_in(&brain, session_id) else {
                continue;
            };
            let Ok(meta) = std::fs::metadata(&candidate) else {
                continue;
            };
            if !meta.is_file() {
                continue;
            }
            let mtime = meta
                .modified()
                .ok()
                .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                .map(|d| d.as_millis())
                .unwrap_or(0);
            if best.as_ref().is_none_or(|(_, best_t)| mtime >= *best_t) {
                best = Some((candidate, mtime));
            }
        }
        best.map(|(path, _)| path)
    }

    /// Default transcript path under the primary App brain directory (`antigravity/brain`).
    pub fn default_transcript_path(&self, session_id: &str) -> Option<PathBuf> {
        let primary = self.gemini_home.join("antigravity").join("brain");
        Self::transcript_path_in(&primary, session_id)
    }

    /// Standard search directories for the `agy` CLI binary across macOS, Linux, and Windows.
    pub fn agy_bin_search_dirs(&self) -> Vec<PathBuf> {
        let mut dirs = Vec::new();
        // Per-data-dir bin folders inside $GEMINI_HOME
        for app_dir in self.app_data_dirs() {
            dirs.push(app_dir.join("bin"));
        }

        #[cfg(target_os = "macos")]
        {
            dirs.push(self.home_dir.join(".local").join("bin"));
            dirs.push(PathBuf::from("/usr/local/bin"));
            dirs.push(PathBuf::from("/opt/homebrew/bin"));
            dirs.push(PathBuf::from(
                "/Applications/Antigravity.app/Contents/Resources/app/bin",
            ));
            dirs.push(PathBuf::from(
                "/Applications/Antigravity.app/Contents/MacOS",
            ));
            dirs.push(
                self.home_dir
                    .join("Applications")
                    .join("Antigravity.app")
                    .join("Contents")
                    .join("Resources")
                    .join("app")
                    .join("bin"),
            );
            dirs.push(
                self.home_dir
                    .join("Applications")
                    .join("Antigravity.app")
                    .join("Contents")
                    .join("MacOS"),
            );
            dirs.push(self.home_dir.join(".bun").join("bin"));
            dirs.push(self.home_dir.join(".cargo").join("bin"));
        }

        #[cfg(target_os = "windows")]
        {
            dirs.push(self.home_dir.join(".local").join("bin"));
            if let Some(local) = std::env::var_os("LOCALAPPDATA").filter(|v| !v.is_empty()) {
                let local = PathBuf::from(local);
                dirs.push(local.join("Programs").join("Antigravity").join("bin"));
                dirs.push(local.join("Programs").join("Antigravity"));
                dirs.push(local.join("Antigravity").join("bin"));
                dirs.push(local.join("Antigravity"));
                dirs.push(local.join("Microsoft").join("WinGet").join("Links"));
                dirs.push(local.join("Microsoft").join("WindowsApps"));
            }
            if let Some(pf) = std::env::var_os("ProgramFiles").filter(|v| !v.is_empty()) {
                let pf = PathBuf::from(pf);
                dirs.push(pf.join("Antigravity").join("bin"));
                dirs.push(pf.join("Antigravity"));
            }
            if let Some(appdata) = std::env::var_os("APPDATA").filter(|v| !v.is_empty()) {
                let appdata = PathBuf::from(appdata);
                dirs.push(appdata.join("npm"));
                dirs.push(appdata.join("pnpm"));
            }
            dirs.push(self.home_dir.join("scoop").join("shims"));
            dirs.push(self.home_dir.join(".bun").join("bin"));
            dirs.push(self.home_dir.join(".cargo").join("bin"));
        }

        #[cfg(not(any(target_os = "macos", target_os = "windows")))]
        {
            dirs.push(self.home_dir.join(".local").join("bin"));
            dirs.push(PathBuf::from("/usr/local/bin"));
            dirs.push(PathBuf::from("/usr/bin"));
            dirs.push(PathBuf::from("/opt/antigravity/bin"));
            dirs.push(self.home_dir.join(".bun").join("bin"));
            dirs.push(self.home_dir.join(".cargo").join("bin"));
        }

        dirs
    }

    /// Standard Desktop App bundle / executable paths on macOS & Windows.
    pub fn app_bundle_candidates(&self) -> Vec<PathBuf> {
        let mut out = Vec::new();
        #[cfg(target_os = "macos")]
        {
            out.push(PathBuf::from("/Applications/Antigravity.app"));
            out.push(self.home_dir.join("Applications").join("Antigravity.app"));
        }
        #[cfg(target_os = "windows")]
        {
            if let Some(local) = std::env::var_os("LOCALAPPDATA").filter(|v| !v.is_empty()) {
                let local = PathBuf::from(local);
                out.push(
                    local
                        .join("Programs")
                        .join("Antigravity")
                        .join("Antigravity.exe"),
                );
                out.push(local.join("Antigravity").join("Antigravity.exe"));
            }
            out.push(PathBuf::from(
                r"C:\Program Files\Antigravity\Antigravity.exe",
            ));
        }
        out
    }

    /// Finds an installed Antigravity desktop app bundle/executable.
    /// When `explicit_override` is `Some`, checks it first (plus `~/Applications/Antigravity.app`
    /// on macOS when `explicit_override` is the system `/Applications/Antigravity.app`).
    pub fn find_app_bundle(&self, explicit_override: Option<&Path>) -> Option<PathBuf> {
        if let Some(explicit) = explicit_override {
            if explicit.exists() {
                return Some(explicit.to_path_buf());
            }
            #[cfg(target_os = "macos")]
            if explicit == Path::new("/Applications/Antigravity.app") {
                let user_app = self.home_dir.join("Applications").join("Antigravity.app");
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

    /// Resolves the `agy` CLI executable from `path_env`, `extra_dirs`, and optionally
    /// standard Antigravity search directories (`include_system_dirs`).
    pub fn find_agy_binary(
        &self,
        path_env: Option<&str>,
        extra_dirs: &[PathBuf],
        include_system_dirs: bool,
    ) -> Option<PathBuf> {
        let mut dirs: Vec<PathBuf> = Vec::new();
        if let Some(raw_path) = path_env {
            dirs.extend(std::env::split_paths(raw_path));
        }
        dirs.extend(extra_dirs.iter().cloned());
        if include_system_dirs {
            dirs.extend(self.agy_bin_search_dirs());
        } else {
            // Even in hermetic sandbox mode, check per-gemini_home app data bin dirs.
            for app_dir in self.app_data_dirs() {
                dirs.push(app_dir.join("bin"));
            }
        }
        find_executable_in_dirs(AGY_CLI_BINARY, &dirs)
    }
}

/// Checks whether `path` is a Zero-Interference forbidden config file (such as
/// `~/.gemini/config/config.json`) using environment roots.
pub fn is_forbidden_path(path: &Path) -> bool {
    is_forbidden_config_path(path)
}

/// Validates that a conversation/session ID is safe to embed in a filesystem path and pass as
/// an unquoted CLI argument: ASCII allowlist `^[A-Za-z0-9._:-]+$`, length `1..=128`, and no
/// traversal-shaped `.` / `..` / `..` substring forms. Whitespace is never trimmed or accepted.
pub fn validate_session_id(id: &str) -> bool {
    const MAX_SESSION_ID_BYTES: usize = 128;

    !id.is_empty()
        && id.len() <= MAX_SESSION_ID_BYTES
        && id != "."
        && id != ".."
        && !id.contains("..")
        && id.bytes().all(|b| {
            b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b':' | b'-')
        })
}

fn find_executable_in_dirs(bin_name: &str, dirs: &[PathBuf]) -> Option<PathBuf> {
    #[cfg(windows)]
    let candidates: Vec<String> = {
        let lower = bin_name.to_ascii_lowercase();
        if lower.ends_with(".exe") || lower.ends_with(".cmd") || lower.ends_with(".bat") {
            vec![bin_name.to_string()]
        } else {
            vec![
                format!("{bin_name}.exe"),
                format!("{bin_name}.cmd"),
                format!("{bin_name}.bat"),
                bin_name.to_string(),
            ]
        }
    };
    #[cfg(not(windows))]
    let candidates: Vec<String> = vec![bin_name.to_string()];

    for dir in dirs {
        for cand in &candidates {
            let full = dir.join(cand);
            if is_executable_file(&full) {
                return Some(full);
            }
        }
    }
    None
}

fn is_executable_file(path: &Path) -> bool {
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
