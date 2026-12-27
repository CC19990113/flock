//! Source scanner trait and built-in scanners for DSH, Antigravity, and Flock rooms.

use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use crate::antigravity::AntigravityScanner;
use crate::flock_rooms::FlockRoomsScanner;
use crate::parse::{parse_session_log, ParseLimits, ParsedSession};
use crate::work_record::{WorkRecordRequest, WorkRecordResult};
use crate::{Result as SessionGraphResult, SessionGraphConfig};

/// Payload carried by a discovered session so parsing can run in parallel.
#[derive(Debug, Clone)]
pub enum DiscoveredPayload {
    /// File on disk read during `parse`.
    File(PathBuf),
    /// Flock room stored in `$FLOCK_HOME/flock.db`.
    FlockRoom {
        db_path: PathBuf,
        room_id: String,
    },
    /// Pre-parsed session produced directly by a custom scanner.
    Preparsed(ParsedSession),
}

/// One discovered session candidate from any [`SessionSourceScanner`].
#[derive(Debug, Clone)]
pub struct DiscoveredSession {
    /// Source identifier (`"dsh"`, `"antigravity"`, `"flock_rooms"`).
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

/// One registered/known workspace discovered by a [`SessionSourceScanner`] (even before any session exists).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiscoveredWorkspace {
    pub source: &'static str,
    pub workspace: String,
    pub name: Option<String>,
    pub updated_at: i64,
}

/// Extensible trait for discovering and parsing sessions from a harness or message store.
pub trait SessionSourceScanner: Send + Sync {
    /// Short identifier stored in `session.source` (e.g. `"dsh"`, `"antigravity"`, `"flock_rooms"`).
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

    /// Discover registered/known workspaces from this source (e.g. IDE project registries)
    /// even if no conversation log exists yet.
    fn scan_workspaces(&self, _config: &SessionGraphConfig) -> Vec<DiscoveredWorkspace> {
        Vec::new()
    }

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

    fn read_raw_event(
        &self,
        _source_path: &Path,
        _seq: i64,
    ) -> SessionGraphResult<Option<serde_json::Value>> {
        Ok(None)
    }
}

/// Return the default built-in scanners: `dsh`, `antigravity`, `flock_rooms`.
pub fn default_scanners() -> Vec<Box<dyn SessionSourceScanner>> {
    vec![
        Box::new(DshScanner),
        Box::new(AntigravityScanner),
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

    #[test]
    fn recognises_only_versioned_dsh_logs() {
        assert_eq!(log_version("session.v4.jsonl.zstd"), Some(4));
        assert_eq!(log_version("session.v3.jsonl.zstd"), Some(3));
        assert_eq!(log_version("session.lock"), None);
    }
}
