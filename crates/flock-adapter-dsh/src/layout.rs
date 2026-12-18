//! Single source of truth for DeepSeek Harness (DSH) Desktop filesystem layout,
//! app discovery, on-disk encoding/decoding, and Zero-Interference guards.

use flock_core::paths::{
    dsh_home, is_forbidden_symlink_slot_with_roots, is_forbidden_write_path,
    is_forbidden_write_path_with_roots, user_home_dir,
};
use flock_installer::InstallerPaths;
use std::path::{Path, PathBuf};

/// Canonical Flock harness identifier for DeepSeek Harness Desktop.
pub const DSH_HARNESS_ID: &str = "dsh_desktop";

/// Canonical Flock peer & SessionGraph source identifier for DSH Desktop.
pub const DSH_PEER_ID: &str = "dsh";

/// Canonical Cordis plugin package name for Flock's DSH adapter.
pub const DSH_PLUGIN_NAME: &str = "dsh-plugin-flock";

/// Canonical DSH Desktop profile name under `$DSH_HOME/profiles/`.
pub const DSH_PROFILE_DESKTOP: &str = "desktop";

/// Resolved filesystem layout rooted at `$HOME` and `$DSH_HOME`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DshLayout {
    pub home_dir: PathBuf,
    pub dsh_home: PathBuf,
}

impl DshLayout {
    /// Resolves layout from environment variables (`DSH_HOME`, `HOME`/`USERPROFILE`).
    pub fn from_env() -> Self {
        Self {
            home_dir: user_home_dir(),
            dsh_home: dsh_home(),
        }
    }

    /// Constructs a hermetic layout with explicit `(home_dir, dsh_home)` roots.
    pub fn from_roots(home_dir: impl Into<PathBuf>, dsh_home: impl Into<PathBuf>) -> Self {
        Self {
            home_dir: home_dir.into(),
            dsh_home: dsh_home.into(),
        }
    }

    /// Constructs a layout from `dsh_home`, deriving `home_dir` from its parent.
    pub fn from_dsh_home(dsh_home: impl Into<PathBuf>) -> Self {
        let dsh_home = dsh_home.into();
        let home_dir = dsh_home
            .parent()
            .map(Path::to_path_buf)
            .unwrap_or_else(|| dsh_home.clone());
        Self { home_dir, dsh_home }
    }

    /// Constructs a layout aligned with [`InstallerPaths`].
    pub fn from_installer_paths(paths: &InstallerPaths) -> Self {
        Self {
            home_dir: paths.home_dir.clone(),
            dsh_home: paths.dsh_home.clone(),
        }
    }

    /// DSH Desktop profile directory (`$DSH_HOME/profiles/desktop`).
    pub fn profile_dir(&self) -> PathBuf {
        self.dsh_home.join("profiles").join(DSH_PROFILE_DESKTOP)
    }

    /// Cordis plugin symlink inside the desktop profile's `node_modules`
    /// (`$DSH_HOME/profiles/desktop/node_modules/dsh-plugin-flock`).
    pub fn node_modules_link(&self) -> PathBuf {
        self.profile_dir()
            .join("node_modules")
            .join(DSH_PLUGIN_NAME)
    }

    /// DSH Desktop Cordis patch file (`$DSH_HOME/profiles/desktop/cordis.patch.yml`).
    pub fn cordis_patch_path(&self) -> PathBuf {
        self.profile_dir().join("cordis.patch.yml")
    }

    /// User-owned root Cordis config (`$DSH_HOME/profiles/desktop/cordis.yml`).
    /// Zero-Interference Redline: Flock NEVER writes to this file.
    pub fn cordis_root_path(&self) -> PathBuf {
        self.profile_dir().join("cordis.yml")
    }

    /// DSH session logs root (`$DSH_HOME/sessions`).
    pub fn sessions_dir(&self) -> PathBuf {
        self.dsh_home.join("sessions")
    }

    /// DSH's own SessionGraph index database (`$DSH_HOME/sessiongraph/index.db`).
    /// Zero-Interference Redline: Flock NEVER writes to this database.
    pub fn dsh_sessiongraph_index_path(&self) -> PathBuf {
        self.dsh_home.join("sessiongraph").join("index.db")
    }

    /// Optional DSH global MCP JSON config (`$DSH_HOME/mcp.json`).
    pub fn global_mcp_path(&self) -> PathBuf {
        self.dsh_home.join("mcp.json")
    }

    /// Optional DSH desktop profile MCP JSON config (`$DSH_HOME/profiles/desktop/mcp.json`).
    pub fn profile_mcp_path(&self) -> PathBuf {
        self.profile_dir().join("mcp.json")
    }

    /// Canonical writable DSH skills directory (`$DSH_HOME/skills`).
    /// Zero-Interference Redline: NEVER writes symlinks into `~/.agents/skills/`.
    pub fn canonical_skills_dir(&self) -> PathBuf {
        self.dsh_home.join("skills")
    }

    /// Standard DeepSeek Harness Desktop bundle / executable candidate paths on macOS & Windows.
    pub fn app_bundle_candidates(&self) -> Vec<PathBuf> {
        let mut out = Vec::new();
        #[cfg(target_os = "macos")]
        {
            out.push(PathBuf::from("/Applications/DeepSeek Harness.app"));
            out.push(
                self.home_dir
                    .join("Applications")
                    .join("DeepSeek Harness.app"),
            );
        }
        #[cfg(target_os = "windows")]
        {
            if let Some(local) = std::env::var_os("LOCALAPPDATA").filter(|v| !v.is_empty()) {
                let local = PathBuf::from(local);
                out.push(
                    local
                        .join("Programs")
                        .join("DeepSeek Harness")
                        .join("DeepSeek Harness.exe"),
                );
                out.push(
                    local
                        .join("DeepSeek Harness")
                        .join("DeepSeek Harness.exe"),
                );
            }
            if let Some(pf) = std::env::var_os("ProgramFiles").filter(|v| !v.is_empty()) {
                out.push(
                    PathBuf::from(pf)
                        .join("DeepSeek Harness")
                        .join("DeepSeek Harness.exe"),
                );
            } else {
                out.push(PathBuf::from(
                    r"C:\Program Files\DeepSeek Harness\DeepSeek Harness.exe",
                ));
            }
        }
        out
    }

    /// Finds an installed DeepSeek Harness Desktop bundle or executable.
    ///
    /// When `explicit_override` is `Some`, checks it first (and on macOS also checks
    /// `~/Applications/DeepSeek Harness.app` when the override is the default system
    /// `/Applications/DeepSeek Harness.app`, and on Windows also checks `%ProgramFiles%`
    /// fallback if the override does not exist).
    pub fn find_app_bundle(&self, explicit_override: Option<&Path>) -> Option<PathBuf> {
        if let Some(explicit) = explicit_override {
            if explicit.exists() {
                return Some(explicit.to_path_buf());
            }
            #[cfg(target_os = "macos")]
            if explicit == Path::new("/Applications/DeepSeek Harness.app") {
                let user_app = self
                    .home_dir
                    .join("Applications")
                    .join("DeepSeek Harness.app");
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

    /// Hard Zero-Interference Redline check against this layout's roots.
    ///
    /// Rejects:
    /// - Any macOS `*.app` / `*.app/...` bundle path
    /// - `$DSH_HOME/sessiongraph/index.db` (and `-wal`/`-shm`/`-journal` sidecars)
    /// - `$DSH_HOME/profiles/*/cordis.yml` (permits `cordis.patch.yml` for the installer's fenced guard)
    /// - `~/.gemini/config/config.json`
    pub fn is_forbidden_path(&self, path: &Path) -> bool {
        let gemini_home = self.home_dir.join(".gemini");
        is_forbidden_write_path_with_roots(path, &self.home_dir, &gemini_home, &self.dsh_home)
    }

    /// Non-following Zero-Interference Redline check for a symlink or Windows junction slot
    /// against this layout's roots.
    pub fn is_forbidden_symlink_slot(&self, path: &Path) -> bool {
        let gemini_home = self.home_dir.join(".gemini");
        is_forbidden_symlink_slot_with_roots(path, &self.home_dir, &gemini_home, &self.dsh_home)
    }
}

/// Environment-rooted Zero-Interference forbidden write path check.
pub fn is_forbidden_path(path: &Path) -> bool {
    is_forbidden_write_path(path)
}

/// Validates that `id` is a safe DSH session identifier.
///
/// Rejects empty/whitespace strings, `.`, `..`, `/`, `\`, `..` substrings, and NUL bytes.
/// Explicitly **allows `:`** because real DSH session IDs (e.g. `lark-link:dm:oc_...:0`)
/// contain colons that are encoded as `~003A` on disk.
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

/// Encodes a DSH session ID into its on-disk directory segment name.
///
/// Matches DSH's `encodeSegment`: keeps ASCII `[A-Za-z0-9._-]` verbatim and encodes every
/// other UTF-16 code unit as `~XXXX` uppercase hex (e.g. `:` -> `~003A`).
pub fn encode_dsh_session_dir_name(id: &str) -> String {
    let mut out = String::with_capacity(id.len());
    for unit in id.encode_utf16() {
        let is_safe = matches!(
            unit,
            0x30..=0x39 // 0-9
            | 0x41..=0x5A // A-Z
            | 0x61..=0x7A // a-z
            | 0x2E // .
            | 0x5F // _
            | 0x2D // -
        );
        if is_safe {
            out.push(unit as u8 as char);
        } else {
            use std::fmt::Write;
            let _ = write!(&mut out, "~{unit:04X}");
        }
    }
    out
}

/// Decodes `~XXXX` uppercase/lowercase UTF-16 hex escape sequences in a DSH directory segment.
pub fn decode_dsh_escapes(encoded: &str) -> String {
    let bytes = encoded.as_bytes();
    let mut utf16_units: Vec<u16> = Vec::with_capacity(encoded.len());
    let mut i = 0;

    while i < bytes.len() {
        if bytes[i] == b'~' && i + 5 <= bytes.len() {
            if let Ok(hex_str) = std::str::from_utf8(&bytes[i + 1..i + 5]) {
                if hex_str.bytes().all(|b| b.is_ascii_hexdigit()) {
                    if let Ok(code_unit) = u16::from_str_radix(hex_str, 16) {
                        utf16_units.push(code_unit);
                        i += 5;
                        continue;
                    }
                }
            }
        }
        // Decode one UTF-8 scalar and append its UTF-16 code units.
        let ch = encoded[i..].chars().next().expect("valid utf-8 boundary");
        let mut buf = [0u16; 2];
        utf16_units.extend_from_slice(ch.encode_utf16(&mut buf));
        i += ch.len_utf8();
    }

    String::from_utf16_lossy(&utf16_units)
}

/// Decodes a DSH workspace directory name under `$DSH_HOME/sessions/<projectKey>/`.
///
/// - Returns `None` for empty names and `_no-cwd`.
/// - For `--...--` encoded paths (e.g. `--Users-admin-www-flock--` or `--C~003A-Users-dev--`),
///   strips the outer `--` markers, converts path separators `-` to `/`, decodes `~XXXX` UTF-16
///   hex escapes, and prepends `/` for Unix paths (leaving Windows drive paths like `C:/...`
///   without a leading slash).
/// - For non-wrapped directory names, decodes any `~XXXX` escapes and returns the result.
pub fn decode_dsh_workspace_dir(name: &str) -> Option<String> {
    let trimmed = name.trim();
    if trimmed.is_empty() || trimmed == "_no-cwd" {
        return None;
    }

    if let Some(inner) = trimmed
        .strip_prefix("--")
        .and_then(|s| s.strip_suffix("--"))
    {
        if inner.is_empty() {
            return None;
        }
        // Convert separator dashes BEFORE decoding `~XXXX` so an escaped literal `-` (`~002D`)
        // is preserved cleanly while path separators become `/`.
        let with_slashes = inner.replace('-', "/");
        let decoded = decode_dsh_escapes(&with_slashes);
        if decoded.is_empty() {
            return None;
        }
        // Windows drive-letter path (e.g. `C:/Users/dev`) should not get a leading `/`.
        let bytes = decoded.as_bytes();
        let is_windows_drive = bytes.len() >= 2
            && bytes[0].is_ascii_alphabetic()
            && bytes[1] == b':';
        if is_windows_drive || decoded.starts_with('/') {
            return Some(decoded);
        }
        return Some(format!("/{decoded}"));
    }

    let decoded = decode_dsh_escapes(trimmed);
    (!decoded.is_empty()).then_some(decoded)
}
