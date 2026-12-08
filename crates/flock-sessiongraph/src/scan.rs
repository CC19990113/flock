//! Source scanner trait and built-in scanners for DSH and Codex logs.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde_json::Value;

use crate::antigravity::AntigravityScanner;
use crate::claude::ClaudeScanner;
use crate::codex::{codex_fallback_id, parse_codex_log};
use crate::flock_rooms::FlockRoomsScanner;
use crate::gemini::GeminiScanner;
use crate::opencode::OpenCodeScanner;
use crate::parse::{parse_session_log, ParseLimits, ParsedSession};
use crate::work_record::{WorkRecordRequest, WorkRecordResult};
use crate::{Result as SessionGraphResult, SessionGraphConfig};

/// Directory name fallback reported for Codex sessions.
const CODEX_WORKSPACE_DIR: &str = "codex";

/// Payload carried by a discovered session so parsing can run in parallel.
#[derive(Debug, Clone)]
pub enum DiscoveredPayload {
    /// File on disk read during `parse`.
    File(PathBuf),
    /// Codex rollout file paired with shared title lookup table.
    CodexFile {
        path: PathBuf,
        titles: Arc<HashMap<String, String>>,
        is_plain_jsonl: bool,
    },
    /// Flock room stored in `$FLOCK_HOME/flock.db`.
    FlockRoom {
        db_path: PathBuf,
        room_id: String,
    },
    /// OpenCode session stored in `opencode.db`.
    OpenCodeSession {
        db_path: PathBuf,
        session_id: String,
    },
    /// Pre-parsed session produced directly by a custom scanner.
    Preparsed(ParsedSession),
}

/// One discovered session candidate from any [`SessionSourceScanner`].
#[derive(Debug, Clone)]
pub struct DiscoveredSession {
    /// Source identifier (`"dsh"`, `"codex"`, `"antigravity"`, `"claude"`, `"opencode"`, `"gemini"`, `"flock_rooms"`).
    pub source: &'static str,
    /// Stable source key used for incremental change detection and removal.
    pub source_path: String,
    /// Directory containing the session log (or parent dir for DB-backed sources).
    pub session_dir: PathBuf,
    /// Primary file path on disk.
    pub file_path: PathBuf,
    /// Workspace fallback if the parsed log omits `cwd`.
    pub workspace_fallback: String,
    /// Session id fallback if the parsed log omits an explicit id.
    pub id_fallback: String,
    /// Modification time / version watermark in epoch milliseconds.
    pub mtime: i64,
    /// Size / content watermark in bytes.
    pub size: i64,
    /// Source-specific payload used during parsing.
    pub payload: DiscoveredPayload,
}

/// Extensible trait for discovering and parsing sessions from a harness or message store.
pub trait SessionSourceScanner: Send + Sync {
    /// Short identifier stored in `session.source` (e.g. `"dsh"`, `"codex"`, `"antigravity"`, `"claude"`, `"opencode"`, `"gemini"`, `"flock_rooms"`).
    fn source_id(&self) -> &'static str;

    /// Human-friendly display name for setup/discovery UI.
    fn display_name(&self) -> &'static str {
        self.source_id()
    }

    /// Configured root path for this source, if any.
    fn root_path(&self, _config: &SessionGraphConfig) -> Option<PathBuf> {
        None
    }

    /// Discover available sessions from this source under `config`.
    fn scan(&self, config: &SessionGraphConfig) -> Vec<DiscoveredSession>;

    /// Parse one discovered session into normalized entries.
    fn parse(
        &self,
        discovered: &DiscoveredSession,
        limits: &ParseLimits,
    ) -> Result<ParsedSession, String>;

    /// Locate an unindexed session's primary log file on disk for `session_id`, if any.
    fn locate_session_log(&self, _config: &SessionGraphConfig, _session_id: &str) -> Option<PathBuf> {
        None
    }

    /// Extract a per-turn [`WorkRecordResult`] directly from `source_path`, returning `Ok(None)`
    /// to fall back to built-in parsers.
    fn extract_work_record(
        &self,
        _source_path: &Path,
        _req: &WorkRecordRequest,
    ) -> SessionGraphResult<Option<WorkRecordResult>> {
        Ok(None)
    }
}

/// Return the default built-in scanners: `dsh`, `codex`, `antigravity`, `claude`, `opencode`, `gemini`, `flock_rooms`.
pub fn default_scanners() -> Vec<Box<dyn SessionSourceScanner>> {
    vec![
        Box::new(DshScanner),
        Box::new(CodexScanner),
        Box::new(AntigravityScanner),
        Box::new(ClaudeScanner),
        Box::new(OpenCodeScanner),
        Box::new(GeminiScanner),
        Box::new(FlockRoomsScanner),
    ]
}

/// Build the default built-in scanner list with one scanner replaced (matching `source_id`)
/// or appended if not present.
pub fn default_scanners_with_override(
    custom: Box<dyn SessionSourceScanner>,
) -> Vec<Box<dyn SessionSourceScanner>> {
    let mut scanners = default_scanners();
    let target_id = custom.source_id();
    if let Some(slot) = scanners.iter_mut().find(|s| s.source_id() == target_id) {
        *slot = custom;
    } else {
        scanners.push(custom);
    }
    scanners
}

/// Discover sessions across an arbitrary caller-supplied slice of [`SessionSourceScanner`]s.
pub fn scan_with_scanners(
    config: &SessionGraphConfig,
    scanners: &[Box<dyn SessionSourceScanner>],
) -> Vec<DiscoveredSession> {
    let mut out = Vec::new();
    for scanner in scanners {
        out.extend(scanner.scan(config));
    }
    out
}

/// Built-in scanner for DSH zstd JSONL session logs (`$DSH_HOME/sessions`).
#[derive(Debug, Default, Clone, Copy)]
pub struct DshScanner;

impl SessionSourceScanner for DshScanner {
    fn source_id(&self) -> &'static str {
        "dsh"
    }

    fn display_name(&self) -> &'static str {
        "DSH Desktop"
    }

    fn root_path(&self, config: &SessionGraphConfig) -> Option<PathBuf> {
        config.dsh_sessions_root.clone()
    }

    fn scan(&self, config: &SessionGraphConfig) -> Vec<DiscoveredSession> {
        let Some(root) = config.dsh_sessions_root.as_deref() else {
            return Vec::new();
        };
        scan_dsh_sessions(root)
    }

    fn parse(
        &self,
        discovered: &DiscoveredSession,
        limits: &ParseLimits,
    ) -> Result<ParsedSession, String> {
        let buffer = fs::read(&discovered.file_path)
            .map_err(|error| format!("read {}: {error}", discovered.file_path.display()))?;
        let mut parsed = parse_session_log(&buffer, &discovered.id_fallback, limits)?;
        if parsed.cwd.is_empty() {
            parsed.cwd = discovered.workspace_fallback.clone();
        }
        Ok(parsed)
    }
}

/// Built-in scanner for Codex rollout logs (`~/.codex`).
#[derive(Debug, Default, Clone, Copy)]
pub struct CodexScanner;

impl SessionSourceScanner for CodexScanner {
    fn source_id(&self) -> &'static str {
        "codex"
    }

    fn display_name(&self) -> &'static str {
        "OpenAI Codex"
    }

    fn root_path(&self, config: &SessionGraphConfig) -> Option<PathBuf> {
        config.codex_root.clone()
    }

    fn scan(&self, config: &SessionGraphConfig) -> Vec<DiscoveredSession> {
        let Some(root) = config.codex_root.as_deref() else {
            return Vec::new();
        };
        let mut found = scan_codex_sessions(root);
        if should_probe_wsl(root) {
            let mut seen: HashSet<String> = found.iter().map(|s| s.source_path.clone()).collect();
            for wsl_home in running_wsl_home_dirs() {
                let wsl_codex = wsl_home.join(".codex");
                for item in scan_codex_sessions(&wsl_codex) {
                    if seen.insert(item.source_path.clone()) {
                        found.push(item);
                    }
                }
            }
        }
        found
    }

    fn parse(
        &self,
        discovered: &DiscoveredSession,
        limits: &ParseLimits,
    ) -> Result<ParsedSession, String> {
        match &discovered.payload {
            DiscoveredPayload::CodexFile {
                path,
                titles,
                is_plain_jsonl,
            } => {
                let buffer =
                    fs::read(path).map_err(|error| format!("read {}: {error}", path.display()))?;
                parse_codex_log(
                    &buffer,
                    &discovered.id_fallback,
                    limits,
                    titles,
                    *is_plain_jsonl,
                )
            }
            _ => Err("invalid payload for codex scanner".to_owned()),
        }
    }
}

/// `session.v4.jsonl.zstd` -> `Some(4)`.
pub(crate) fn log_version(name: &str) -> Option<u32> {
    let rest = name.strip_prefix("session.v")?;
    let digits = rest.strip_suffix(".jsonl.zstd")?;
    if digits.is_empty() || !digits.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    digits.parse().ok()
}

/// Scan `<sessions_root>/<escaped-cwd>/<session-dir>/session.v<N>.jsonl.zstd`.
pub fn scan_dsh_sessions(sessions_root: &Path) -> Vec<DiscoveredSession> {
    let workspaces = match fs::read_dir(sessions_root) {
        Ok(entries) => entries,
        Err(error) if error.kind() == ErrorKind::NotFound => return Vec::new(),
        Err(_) => return Vec::new(),
    };

    let mut found = Vec::new();
    for workspace in workspaces.flatten() {
        let is_dir = workspace.file_type().map(|kind| kind.is_dir()).unwrap_or(false);
        if !is_dir {
            continue;
        }
        let workspace_path = workspace.path();
        let workspace_dir = workspace.file_name().to_string_lossy().into_owned();
        let sessions = match fs::read_dir(&workspace_path) {
            Ok(entries) => entries,
            Err(_) => continue,
        };

        for session in sessions.flatten() {
            let is_dir = session.file_type().map(|kind| kind.is_dir()).unwrap_or(false);
            if !is_dir {
                continue;
            }
            let session_dir = session.path();
            let Some((file_path, _version)) = pick_dsh_log_file(&session_dir) else {
                continue;
            };
            let metadata = match fs::metadata(&file_path) {
                Ok(metadata) => metadata,
                Err(_) => continue,
            };
            let id_fallback = session_dir
                .file_name()
                .map(|name| name.to_string_lossy().into_owned())
                .unwrap_or_default();
            found.push(DiscoveredSession {
                source: "dsh",
                source_path: file_path.to_string_lossy().into_owned(),
                session_dir,
                file_path: file_path.clone(),
                workspace_fallback: workspace_dir.clone(),
                id_fallback,
                mtime: mtime_millis(&metadata),
                size: metadata.len() as i64,
                payload: DiscoveredPayload::File(file_path),
            });
        }
    }

    found.sort_by(|left, right| {
        left.workspace_fallback
            .cmp(&right.workspace_fallback)
            .then_with(|| left.session_dir.cmp(&right.session_dir))
    });
    found
}

fn pick_dsh_log_file(session_dir: &Path) -> Option<(PathBuf, u32)> {
    let entries = fs::read_dir(session_dir).ok()?;
    let mut chosen: Option<(PathBuf, u32)> = None;
    for entry in entries.flatten() {
        let is_file = entry.file_type().map(|kind| kind.is_file()).unwrap_or(false);
        if !is_file {
            continue;
        }
        let name = entry.file_name().to_string_lossy().into_owned();
        let Some(version) = log_version(&name) else {
            continue;
        };
        if chosen.as_ref().is_none_or(|(_, best)| version > *best) {
            chosen = Some((entry.path(), version));
        }
    }
    chosen
}

fn is_codex_rollout(name: &str) -> Option<bool> {
    if !name.starts_with("rollout-") {
        return None;
    }
    if name.ends_with(".jsonl.zst") {
        Some(false)
    } else if name.ends_with(".jsonl") {
        Some(true)
    } else {
        None
    }
}

/// Scan `<codex_root>/archived_sessions/` and `<codex_root>/sessions/<yyyy>/<mm>/<dd>/`.
pub fn scan_codex_sessions(codex_root: &Path) -> Vec<DiscoveredSession> {
    let mut raw_files = Vec::new();
    collect_codex_logs(&codex_root.join("archived_sessions"), 0, &mut raw_files);
    collect_codex_logs(&codex_root.join("sessions"), 3, &mut raw_files);

    if raw_files.is_empty() {
        return Vec::new();
    }

    let titles = Arc::new(read_codex_titles(codex_root));
    let mut found: Vec<DiscoveredSession> = raw_files
        .into_iter()
        .map(|(session_dir, file_path, mtime, size, is_plain_jsonl)| {
            let id_fallback = codex_fallback_id(&file_path);
            DiscoveredSession {
                source: "codex",
                source_path: file_path.to_string_lossy().into_owned(),
                session_dir,
                file_path: file_path.clone(),
                workspace_fallback: CODEX_WORKSPACE_DIR.to_owned(),
                id_fallback,
                mtime,
                size,
                payload: DiscoveredPayload::CodexFile {
                    path: file_path,
                    titles: Arc::clone(&titles),
                    is_plain_jsonl,
                },
            }
        })
        .collect();
    found.sort_by(|left, right| left.file_path.cmp(&right.file_path));
    found
}

fn collect_codex_logs(
    directory: &Path,
    depth: u32,
    out: &mut Vec<(PathBuf, PathBuf, i64, i64, bool)>,
) {
    let entries = match fs::read_dir(directory) {
        Ok(entries) => entries,
        Err(_) => return,
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let Ok(file_type) = entry.file_type() else {
            continue;
        };
        if file_type.is_dir() {
            if depth > 0 {
                collect_codex_logs(&path, depth - 1, out);
            }
            continue;
        }
        if !file_type.is_file() {
            continue;
        }
        let Some(is_plain) = is_codex_rollout(&entry.file_name().to_string_lossy()) else {
            continue;
        };
        let Ok(metadata) = fs::metadata(&path) else {
            continue;
        };
        out.push((
            directory.to_path_buf(),
            path,
            mtime_millis(&metadata),
            metadata.len() as i64,
            is_plain,
        ));
    }
}

/// Read Codex's thread-name index (`<codex_root>/session_index.jsonl`).
pub fn read_codex_titles(codex_root: &Path) -> HashMap<String, String> {
    let mut titles = HashMap::new();
    let Ok(text) = fs::read_to_string(codex_root.join("session_index.jsonl")) else {
        return titles;
    };
    for line in text.split('\n') {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let Ok(record) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        if !record.is_object() {
            continue;
        }
        let Some(id) = record.get("id").and_then(Value::as_str) else {
            continue;
        };
        let Some(title) = record.get("thread_name").and_then(Value::as_str) else {
            continue;
        };
        if title.trim().is_empty() {
            continue;
        }
        titles.insert(id.to_owned(), title.to_owned());
    }
    titles
}

/// Parses `wsl.exe --list --running --quiet` stdout, handling both UTF-16LE (with or
/// without BOM, as Windows `wsl.exe` emits by default) and UTF-8.
#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) fn parse_wsl_list_output(raw: &[u8]) -> Vec<String> {
    let text = if raw.starts_with(&[0xFF, 0xFE]) {
        let u16s: Vec<u16> = raw[2..]
            .chunks_exact(2)
            .map(|c| u16::from_le_bytes([c[0], c[1]]))
            .collect();
        String::from_utf16_lossy(&u16s)
    } else if raw.len() >= 2 && raw.len() % 2 == 0 && raw.iter().skip(1).step_by(2).any(|&b| b == 0)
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
pub(crate) fn should_probe_wsl(configured_root: &Path) -> bool {
    if !cfg!(windows) {
        return false;
    }
    let Some(home) = crate::default_user_home() else {
        return false;
    };
    configured_root.starts_with(&home)
}

/// Discovers `/home/<user>` directories inside already-running WSL distributions without
/// waking stopped VMs. Returns empty on non-Windows hosts or when WSL is absent/idle.
pub(crate) fn running_wsl_home_dirs() -> Vec<PathBuf> {
    #[cfg(not(windows))]
    {
        Vec::new()
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        use std::process::{Command, Stdio};

        let Ok(output) = Command::new("wsl.exe")
            .args(["--list", "--running", "--quiet"])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .creation_flags(0x0800_0000)
            .output()
        else {
            return Vec::new();
        };
        if !output.status.success() {
            return Vec::new();
        }

        let mut homes = Vec::new();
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
            let Ok(entries) = fs::read_dir(&home_root) else {
                continue;
            };
            for entry in entries.flatten() {
                let is_dir = entry.file_type().map(|t| t.is_dir()).unwrap_or(false);
                if !is_dir {
                    continue;
                }
                if entry.file_name().to_string_lossy() == "lost+found" {
                    continue;
                }
                homes.push(entry.path());
            }
        }
        homes
    }
}

/// Modification time in epoch milliseconds, or 0 if unavailable.
pub(crate) fn mtime_millis(metadata: &fs::Metadata) -> i64 {
    metadata
        .modified()
        .ok()
        .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|duration| duration.as_millis() as i64)
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    fn touch(path: &Path) {
        fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
        fs::write(path, b"x").expect("write");
    }

    #[test]
    fn recognises_only_versioned_dsh_logs() {
        assert_eq!(log_version("session.v4.jsonl.zstd"), Some(4));
        assert_eq!(log_version("session.v3.jsonl.zstd"), Some(3));
        assert_eq!(log_version("session.lock"), None);
    }

    #[test]
    fn scans_codex_rollouts_from_both_stores() {
        let tmp = TempDir::new().expect("tempdir");
        let root = tmp.path().join("codex");
        touch(&root.join("archived_sessions/rollout-a.jsonl.zst"));
        touch(&root.join("sessions/2026/03/27/rollout-b.jsonl.zst"));
        touch(&root.join("sessions/2026/03/27/28/rollout-deep.jsonl.zst"));

        let found = scan_codex_sessions(&root);
        assert_eq!(found.len(), 2);
        assert_eq!(found[0].source, "codex");
    }

    #[test]
    fn parses_wsl_list_output_utf16le_and_utf8() {
        // UTF-16LE with BOM
        let mut with_bom = vec![0xFFu8, 0xFEu8];
        for unit in "Ubuntu-24.04\r\nDebian\r\n\r\n".encode_utf16() {
            with_bom.extend_from_slice(&unit.to_le_bytes());
        }
        assert_eq!(
            parse_wsl_list_output(&with_bom),
            vec!["Ubuntu-24.04", "Debian"]
        );

        // UTF-16LE without BOM
        let mut no_bom = Vec::new();
        for unit in "Ubuntu\r\n".encode_utf16() {
            no_bom.extend_from_slice(&unit.to_le_bytes());
        }
        assert_eq!(parse_wsl_list_output(&no_bom), vec!["Ubuntu"]);

        // Plain UTF-8
        assert_eq!(
            parse_wsl_list_output(b"Ubuntu\n  Arch  \n\n"),
            vec!["Ubuntu", "Arch"]
        );
    }
}
