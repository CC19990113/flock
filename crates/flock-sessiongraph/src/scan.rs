//! Source scanner trait and built-in scanners for DSH, Antigravity, and Flock rooms.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::{Error, ErrorKind, Read};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use crate::antigravity::AntigravityScanner;
use crate::flock_rooms::FlockRoomsScanner;
use crate::parse::{parse_session_log, ParseLimits, ParsedSession};
use crate::path_identity::{canonical_sessiongraph_source, PathIdentity};
use crate::work_record::{WorkRecordRequest, WorkRecordResult};
use crate::{Result as SessionGraphResult, SessionGraphConfig};

/// Health classification for a source scan.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub enum ScanHealth {
    Ok,
    Healthy,
    Empty,
    /// A legacy scanner cannot confirm that discovery was complete.
    Unverified,
    RootMissing,
    PermissionDenied,
    SharingViolation,
    Disconnected,
    MetadataFailed,
    Partial,
    IoError,
}

impl ScanHealth {
    pub fn is_healthy(self) -> bool {
        matches!(self, Self::Ok | Self::Healthy)
    }
}

/// A non-fatal or fatal issue observed while scanning.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct ScanIssue {
    pub path: PathBuf,
    pub health: ScanHealth,
    pub message: String,
}

/// Scan results with a single collection shared by generic and session callers.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct ScanOutcome<T> {
    pub items: Vec<T>,
    pub health: ScanHealth,
    pub issues: Vec<ScanIssue>,
    pub root: Option<PathBuf>,
}

impl<T> ScanOutcome<T> {
    pub fn from_parts(items: Vec<T>, issues: Vec<ScanIssue>, root: Option<PathBuf>) -> Self {
        let health = match issues.first() {
            None if items.is_empty() => ScanHealth::Empty,
            None => ScanHealth::Ok,
            Some(first) if items.is_empty() && issues.iter().all(|i| i.health == first.health) => {
                first.health
            }
            Some(_) => ScanHealth::Partial,
        };
        Self {
            items,
            health,
            issues,
            root,
        }
    }

    /// Only a complete scan in the same scope can establish that a previous key disappeared.
    pub fn is_complete(&self) -> bool {
        self.issues.is_empty() && (self.health.is_healthy() || self.health == ScanHealth::Empty)
    }

    pub(crate) fn unconfigured() -> Self {
        let issue = ScanIssue {
            path: PathBuf::new(),
            health: ScanHealth::RootMissing,
            message: "source root is not configured".to_owned(),
        };
        Self::from_parts(Vec::new(), vec![issue], None)
    }
}

impl ScanOutcome<DiscoveredSession> {
    pub fn sessions(&self) -> &[DiscoveredSession] {
        &self.items
    }
}

/// Interpret Windows sharing and network errors before their coarser ErrorKind.
pub fn classify_scan_error(error: &Error) -> ScanHealth {
    #[cfg(windows)]
    match error.raw_os_error() {
        Some(32 | 33) => return ScanHealth::SharingViolation,
        Some(53 | 64 | 65 | 67 | 121 | 1167 | 1231 | 2250) => return ScanHealth::Disconnected,
        _ => {}
    }
    match error.kind() {
        ErrorKind::PermissionDenied => ScanHealth::PermissionDenied,
        ErrorKind::NotFound => ScanHealth::RootMissing,
        ErrorKind::BrokenPipe
        | ErrorKind::ConnectionAborted
        | ErrorKind::ConnectionReset
        | ErrorKind::NotConnected
        | ErrorKind::UnexpectedEof
        | ErrorKind::NetworkUnreachable
        | ErrorKind::HostUnreachable
        | ErrorKind::NetworkDown
        | ErrorKind::TimedOut => ScanHealth::Disconnected,
        _ => ScanHealth::IoError,
    }
}

impl ScanIssue {
    pub(crate) fn io(path: &Path, error: Error) -> Self {
        Self {
            path: path.to_owned(),
            health: classify_scan_error(&error),
            message: error.to_string(),
        }
    }

    pub(crate) fn metadata(path: &Path, error: Error) -> Self {
        let mut issue = Self::io(path, error);
        if matches!(issue.health, ScanHealth::IoError | ScanHealth::RootMissing) {
            issue.health = ScanHealth::MetadataFailed;
        }
        issue
    }
}

/// A single portable file name, including Windows device aliases with extensions.
pub fn is_safe_source_segment(value: &str) -> bool {
    if value.is_empty()
        || value.ends_with(['.', ' '])
        || value.chars().any(|ch| {
            ch.is_control() || matches!(ch, '\u{2028}' | '\u{2029}') || "/\\:*?\"<>|".contains(ch)
        })
    {
        return false;
    }
    let stem = value
        .split('.')
        .next()
        .unwrap_or_default()
        .trim_end()
        .to_ascii_uppercase();
    !matches!(
        stem.as_str(),
        "CON" | "PRN" | "AUX" | "NUL" | "CLOCK$" | "CONIN$" | "CONOUT$"
    ) && !["COM", "LPT"].iter().any(|prefix| {
        stem.strip_prefix(prefix).is_some_and(|n| {
            matches!(
                n,
                "0" | "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9" | "¹" | "²" | "³"
            )
        })
    })
}

/// Untrusted workspace names and transcript arguments must not trigger
/// UNC/device lookups or traverse parents when probing for a repository.
pub fn is_local_workspace_hint(raw: &str) -> bool {
    let bytes = raw.as_bytes();
    let tail = match bytes {
        [drive, b':', b'\\' | b'/', ..] if drive.is_ascii_alphabetic() => &raw[3..],
        [b'/', b'/' | b'\\', ..] => return false,
        [b'/', ..] => &raw[1..],
        _ => return false,
    };
    tail.split(['/', '\\'])
        .all(|name| name.is_empty() || name == "." || is_safe_source_segment(name))
}

/// Check the source root and each child before descending. Checking only the
/// leaf would follow a junction in an intermediate directory. Recheck cached
/// paths at read time because a scan can predate a directory replacement.
pub fn source_metadata(path: &Path, parents: usize) -> std::io::Result<fs::Metadata> {
    fn checked(path: &Path) -> std::io::Result<fs::Metadata> {
        let meta = fs::symlink_metadata(path)?;
        #[cfg(windows)]
        let linked = {
            use std::os::windows::fs::MetadataExt;
            meta.file_attributes() & 0x400 != 0
        };
        #[cfg(not(windows))]
        let linked = meta.is_symlink();
        if linked || !(meta.is_file() || meta.is_dir()) {
            return Err(Error::new(
                ErrorKind::InvalidData,
                "linked or special source path",
            ));
        }
        Ok(meta)
    }

    let ancestors: Vec<_> = path.ancestors().skip(1).take(parents).collect();
    for parent in ancestors.into_iter().rev() {
        if !parent.as_os_str().is_empty() {
            checked(parent)?;
        }
    }
    checked(path)
}

/// Only open regular files after checking the source directory chain.
pub fn source_file_metadata(path: &Path, parents: usize) -> std::io::Result<fs::Metadata> {
    let metadata = source_metadata(path, parents)?;
    if !metadata.is_file() {
        return Err(Error::new(
            ErrorKind::InvalidData,
            "expected a regular source file",
        ));
    }
    Ok(metadata)
}

/// A DSH log is nested below the root, workspace and session directories.
pub fn dsh_log_metadata(path: &Path) -> std::io::Result<fs::Metadata> {
    source_file_metadata(path, 3)
}

pub(crate) fn source_log_is_file(source: &str, path: &Path) -> bool {
    let meta = match source {
        "antigravity" => crate::antigravity::transcript_metadata(path),
        "dsh" => dsh_log_metadata(path),
        _ => return path.is_file(),
    };
    meta.is_ok()
}

/// Keep directory enumeration and entry metadata failures visible to both scanners.
pub(crate) fn scan_entries(
    dir: &Path,
    keep: fn(&fs::FileType) -> bool,
    issues: &mut Vec<ScanIssue>,
) -> Vec<fs::DirEntry> {
    let entries = match source_metadata(dir, 0).and_then(|_| fs::read_dir(dir)) {
        Ok(entries) => entries,
        Err(e) => {
            issues.push(ScanIssue::io(dir, e));
            return Vec::new();
        }
    };
    let mut found = Vec::new();
    for result in entries {
        match result {
            Ok(entry) => match source_metadata(&entry.path(), 0) {
                Ok(meta) if keep(&meta.file_type()) => found.push(entry),
                Ok(_) => {}
                Err(e) => issues.push(ScanIssue::metadata(&entry.path(), e)),
            },
            Err(e) => issues.push(ScanIssue::io(dir, e)),
        }
    }
    found
}

/// Payload carried by a discovered session so parsing can run in parallel.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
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
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct DiscoveredSession {
    /// Source identifier (`"dsh"`, `"antigravity"`, `"flock_rooms"`).
    #[serde(deserialize_with = "crate::wire_source")]
    pub source: crate::ScannerLabel,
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
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct DiscoveredWorkspace {
    #[serde(deserialize_with = "crate::wire_source")]
    pub source: crate::ScannerLabel,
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

    /// A legacy Vec cannot distinguish an empty store from swallowed I/O errors.
    /// Override this method to report completeness and enable deletion reconciliation.
    fn scan_with_health(&self, config: &SessionGraphConfig) -> ScanOutcome<DiscoveredSession> {
        let root = self.root_path(config);
        // A scanner may have additional stores outside its primary root.
        let items = self.scan(config);
        if let Some(path) = &root
            && let Err(error) = source_metadata(path, 0)
        {
            return ScanOutcome::from_parts(items, vec![ScanIssue::io(path, error)], root);
        }
        ScanOutcome {
            items,
            health: ScanHealth::Unverified,
            issues: Vec::new(),
            root,
        }
    }

    /// Reconcile optional roots against the snapshot held by the index writer.
    /// Scanners must not reacquire the index lock during this call.
    fn scan_for_index(
        &self,
        config: &SessionGraphConfig,
        _previous: Option<&crate::write::ExistingIndex>,
    ) -> ScanOutcome<DiscoveredSession> {
        self.scan_with_health(config)
    }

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

/// Preserve per-source health: an unavailable source must never look like an empty one.
pub fn scan_with_health(
    config: &SessionGraphConfig,
    scanners: &[Box<dyn SessionSourceScanner>],
) -> Vec<(&'static str, ScanOutcome<DiscoveredSession>)> {
    scanners
        .iter()
        .map(|scanner| (scanner.source_id(), scanner.scan_with_health(config)))
        .collect()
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
        let outcome = self.scan_with_health(config);
        // The legacy indexer looks up source_path verbatim. Preserve a unique
        // Windows separator spelling without changing file_path or the comparison key.
        #[cfg(windows)]
        if !outcome.items.is_empty()
            && let Some(previous) = legacy_dsh_index_paths(config)
        {
            let mut items = outcome.items;
            preserve_dsh_index_keys(&mut items, previous);
            return items;
        }
        outcome.items
    }

    fn scan_with_health(&self, config: &SessionGraphConfig) -> ScanOutcome<DiscoveredSession> {
        config
            .dsh_sessions_root
            .as_deref()
            .map(scan_dsh_sessions_with_health)
            .unwrap_or_else(ScanOutcome::unconfigured)
    }

    fn parse(
        &self,
        discovered: &DiscoveredSession,
        limits: &ParseLimits,
    ) -> Result<ParsedSession, String> {
        let buffer = dsh_log_metadata(&discovered.file_path)
            .and_then(|_| fs::read(&discovered.file_path))
            .map_err(|error| format!("read {}: {error}", discovered.file_path.display()))?;
        let mut parsed = parse_session_log(&buffer, &discovered.id_fallback, limits)?;
        if parsed.cwd.is_empty() {
            parsed.cwd = discovered.workspace_fallback.clone();
        }
        Ok(parsed)
    }
}

/// Best-effort compatibility for the old exact-string indexer. A read-only SQLite
/// connection alone can create WAL sidecars. Only use immutable mode while holding
/// a nonblocking Windows shared file lock on a clean, local index.
#[cfg(windows)]
fn legacy_dsh_index_paths(config: &SessionGraphConfig) -> Option<Vec<String>> {
    use rusqlite::{Connection, OpenFlags};
    use std::os::windows::fs::OpenOptionsExt;
    use std::path::{Component, Prefix};

    let path = &config.index_path;
    let Component::Prefix(prefix) = path.components().next()? else {
        return None;
    };
    if !matches!(prefix.kind(), Prefix::Disk(_) | Prefix::VerbatimDisk(_))
        || !path.is_absolute()
        || config.flock_db_path.as_ref().is_some_and(|db| {
            crate::path_identity::same_path(&db.to_string_lossy(), &path.to_string_lossy())
        })
    {
        return None;
    }
    crate::ensure_safe_index_path(path, config.dsh_sessions_root.as_deref()).ok()?;
    if !path.symlink_metadata().ok()?.is_file() {
        return None;
    }
    let path = path.canonicalize().ok()?;
    let name = path.to_str()?;
    let local = name.strip_prefix(r"\\?\").unwrap_or(name);
    // A junction can resolve a local drive path to a UNC or volume path.
    if !matches!(
        local.as_bytes(),
        [b'A'..=b'Z' | b'a'..=b'z', b':', b'\\', ..]
    ) {
        return None;
    }

    // Allow readers and writers to open the file, but prevent path replacement
    // during the lookup. Abandon the hint if a writer already holds a lock.
    const FILE_SHARE_READ_WRITE: u32 = 0x01 | 0x02;
    let guard = fs::File::options()
        .read(true)
        .share_mode(FILE_SHARE_READ_WRITE)
        .open(&path)
        .ok()?;
    guard.try_lock_shared().ok()?;
    for suffix in ["-wal", "-journal"] {
        if Path::new(&format!("{name}{suffix}")).try_exists().ok()? {
            return None;
        }
    }
    let escaped = local
        .replace('\\', "/")
        .replace('%', "%25")
        .replace('?', "%3F")
        .replace('#', "%23");
    let conn = Connection::open_with_flags(
        format!("file:/{escaped}?immutable=1"),
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_URI,
    )
    .ok()?;
    conn.busy_timeout(std::time::Duration::ZERO).ok()?;
    let version = crate::write::read_schema_version(&conn)?;
    if !crate::write::is_supported_schema_version(version) {
        return None;
    }
    let mut stmt = conn
        .prepare("SELECT source_path FROM session WHERE source = 'dsh'")
        .ok()?;
    let rows = stmt.query_map([], |row| row.get(0)).ok()?;
    rows.collect::<rusqlite::Result<Vec<String>>>().ok()
}

/// Health-aware callers receive native paths and can reconcile against their own snapshot.
#[cfg(any(windows, test))]
fn preserve_dsh_index_keys(items: &mut [DiscoveredSession], keys: Vec<String>) {
    let previous: BTreeSet<_> = keys.into_iter().collect();
    if items
        .iter()
        .all(|item| previous.contains(&item.source_path))
    {
        return;
    }
    let old = previous.iter().map(|key| ("dsh", key));
    let plan = reconcile_legacy_source_paths(old, items.iter());
    let mut by_new: BTreeMap<_, _> = plan
        .migrations
        .into_iter()
        .filter(|(old, new)| Path::new(&old.source_path) == Path::new(&new.source_path))
        .map(|(old, new)| (new.source_path, old.source_path))
        .collect();
    for item in items {
        if !previous.contains(&item.source_path)
            && let Some(key) = by_new.remove(&item.source_path)
        {
            item.source_path = key;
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
    scan_dsh_sessions_with_health(sessions_root).items
}

/// Scan DSH logs while retaining failures at every directory level.
pub fn scan_dsh_sessions_with_health(sessions_root: &Path) -> ScanOutcome<DiscoveredSession> {
    let mut issues = Vec::new();
    let mut found = Vec::new();
    for workspace in scan_entries(sessions_root, fs::FileType::is_dir, &mut issues) {
        let workspace_dir = workspace.file_name().to_string_lossy().into_owned();
        for session in scan_entries(&workspace.path(), fs::FileType::is_dir, &mut issues) {
            let session_dir = session.path();
            let Some((file_path, _version)) = pick_dsh_log_file(&session_dir, &mut issues) else {
                continue;
            };
            let metadata = match dsh_log_metadata(&file_path) {
                Ok(metadata) => metadata,
                Err(error) => {
                    issues.push(ScanIssue::metadata(&file_path, error));
                    continue;
                }
            };
            let mtime = scan_mtime(&file_path, &metadata, &mut issues);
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
                mtime,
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
    ScanOutcome::from_parts(found, issues, Some(sessions_root.to_owned()))
}

fn pick_dsh_log_file(session_dir: &Path, issues: &mut Vec<ScanIssue>) -> Option<(PathBuf, u32)> {
    let mut chosen: Option<(PathBuf, u32)> = None;
    for entry in scan_entries(session_dir, fs::FileType::is_file, issues) {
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

pub(crate) fn scan_mtime(path: &Path, metadata: &fs::Metadata, issues: &mut Vec<ScanIssue>) -> i64 {
    match metadata.modified() {
        Ok(time) => epoch_millis(time),
        Err(error) => {
            issues.push(ScanIssue::metadata(path, error));
            0
        }
    }
}

/// Modification time in epoch milliseconds, or 0 if unavailable.
pub(crate) fn mtime_millis(metadata: &fs::Metadata) -> i64 {
    metadata.modified().map(epoch_millis).unwrap_or(0)
}

fn epoch_nanos(time: SystemTime) -> i128 {
    match time.duration_since(UNIX_EPOCH) {
        Ok(d) => d.as_nanos() as i128,
        Err(e) => -(e.duration().as_nanos() as i128),
    }
}

fn epoch_millis(time: SystemTime) -> i64 {
    (epoch_nanos(time) / 1_000_000).clamp(i64::MIN as i128, i64::MAX as i128) as i64
}

/// Streaming MurmurHash3 x64 128, seed zero. Only used for change detection.
#[derive(Default)]
struct ContentHasher {
    h1: u64,
    h2: u64,
    len: u64,
    tail: [u8; 16],
}

impl ContentHasher {
    fn mix(block: &[u8; 16]) -> (u64, u64) {
        const C1: u64 = 0x87c3_7b91_1142_53d5;
        const C2: u64 = 0x4cf5_ad43_2745_937f;
        let a = u64::from_le_bytes(block[..8].try_into().unwrap());
        let b = u64::from_le_bytes(block[8..].try_into().unwrap());
        (
            a.wrapping_mul(C1).rotate_left(31).wrapping_mul(C2),
            b.wrapping_mul(C2).rotate_left(33).wrapping_mul(C1),
        )
    }

    fn block(&mut self, block: &[u8; 16]) {
        let (a, b) = Self::mix(block);
        self.h1 = (self.h1 ^ a)
            .rotate_left(27)
            .wrapping_add(self.h2)
            .wrapping_mul(5)
            .wrapping_add(0x52dc_e729);
        self.h2 = (self.h2 ^ b)
            .rotate_left(31)
            .wrapping_add(self.h1)
            .wrapping_mul(5)
            .wrapping_add(0x3849_5ab5);
    }

    fn update(&mut self, mut data: &[u8]) {
        let offset = (self.len % 16) as usize;
        self.len += data.len() as u64;
        if offset != 0 {
            let n = (16 - offset).min(data.len());
            self.tail[offset..offset + n].copy_from_slice(&data[..n]);
            if offset + n < 16 {
                return;
            }
            let block = std::mem::take(&mut self.tail);
            self.block(&block);
            data = &data[n..];
        }
        let (blocks, tail) = data.as_chunks::<16>();
        for block in blocks {
            self.block(block);
        }
        self.tail[..tail.len()].copy_from_slice(tail);
    }

    fn finish(self) -> [u8; 16] {
        fn avalanche(mut x: u64) -> u64 {
            x = (x ^ (x >> 33)).wrapping_mul(0xff51_afd7_ed55_8ccd);
            x = (x ^ (x >> 33)).wrapping_mul(0xc4ce_b9fe_1a85_ec53);
            x ^ (x >> 33)
        }
        let (a, b) = Self::mix(&self.tail);
        let mut h1 = self.h1 ^ a ^ self.len;
        let mut h2 = self.h2 ^ b ^ self.len;
        h1 = h1.wrapping_add(h2);
        h2 = h2.wrapping_add(h1);
        h2 = avalanche(h2);
        h1 = avalanche(h1).wrapping_add(h2);
        h2 = h2.wrapping_add(h1);
        let mut result = [0; 16];
        result[..8].copy_from_slice(&h1.to_le_bytes());
        result[8..].copy_from_slice(&h2.to_le_bytes());
        result
    }
}

/// Stable, non-cryptographic 128-bit content fingerprint, in little-endian lane order.
pub fn content_hash_128(bytes: &[u8]) -> [u8; 16] {
    let mut hasher = ContentHasher::default();
    hasher.update(bytes);
    hasher.finish()
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FileFingerprint {
    pub content_hash_128: [u8; 16],
    pub modified_ms: i64,
    /// Signed epoch nanoseconds, including the whole seconds.
    pub modified_ns: i128,
    pub size: u64,
}

/// Read through one file handle and reject an observable concurrent modification.
pub fn file_fingerprint(path: &Path) -> std::io::Result<FileFingerprint> {
    let mut file = fs::File::open(path)?;
    let before = file.metadata()?;
    let modified = before.modified()?;
    let mut hasher = ContentHasher::default();
    let mut buffer = [0u8; 32 * 1024];
    loop {
        match file.read(&mut buffer) {
            Ok(0) => break,
            Ok(n) => hasher.update(&buffer[..n]),
            Err(e) if e.kind() == ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        }
    }
    let after = file.metadata()?;
    if before.len() != hasher.len || after.len() != hasher.len || modified != after.modified()? {
        return Err(Error::other("file changed during fingerprinting"));
    }
    Ok(FileFingerprint {
        content_hash_128: hasher.finish(),
        modified_ms: epoch_millis(modified),
        modified_ns: epoch_nanos(modified),
        size: after.len(),
    })
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FileSetFingerprint {
    /// Complete membership, sorted by canonical path.
    pub files: BTreeMap<String, FileFingerprint>,
    pub digest: [u8; 16],
}

/// Include length-delimited path keys, sizes, mtimes and contents in a stable digest.
/// Missing required files and ambiguous paths are errors, never silently dropped.
pub fn file_set_fingerprint<P: AsRef<Path>>(
    paths: impl IntoIterator<Item = P>,
) -> std::io::Result<FileSetFingerprint> {
    file_set_fingerprint_with(paths, |_| Ok(()))
}

pub(crate) fn file_set_fingerprint_with<P: AsRef<Path>>(
    paths: impl IntoIterator<Item = P>,
    validate: impl Fn(&Path) -> std::io::Result<()>,
) -> std::io::Result<FileSetFingerprint> {
    let mut files = BTreeMap::new();
    for path in paths {
        let path = path.as_ref();
        let id = path
            .to_str()
            .and_then(PathIdentity::parse)
            .ok_or_else(|| Error::new(ErrorKind::InvalidInput, "invalid fingerprint path"))?;
        validate(path)?;
        let fp = file_fingerprint(path)?;
        if let Some(previous) = files.get(id.canonical_key()) {
            if previous != &fp {
                return Err(Error::new(
                    ErrorKind::InvalidData,
                    "conflicting canonical paths",
                ));
            }
        } else {
            files.insert(id.canonical_key().to_owned(), fp);
        }
    }
    let mut hasher = ContentHasher::default();
    for (key, fp) in &files {
        hasher.update(&(key.len() as u64).to_le_bytes());
        hasher.update(key.as_bytes());
        hasher.update(&fp.size.to_le_bytes());
        hasher.update(&fp.modified_ns.to_le_bytes());
        hasher.update(&fp.content_hash_128);
    }
    Ok(FileSetFingerprint {
        files,
        digest: hasher.finish(),
    })
}

/// Only the built-in file scanners know the full set of inputs to their parsers.
/// Other adapters supply their own version and size watermarks.
pub(crate) fn session_fingerprint(
    item: &DiscoveredSession,
) -> std::io::Result<Option<FileSetFingerprint>> {
    let DiscoveredPayload::File(path) = &item.payload else {
        return Ok(None);
    };
    match item.source {
        "antigravity" => crate::antigravity::antigravity_transcript_fingerprint(path).map(Some),
        "dsh" => file_set_fingerprint_with([path], |p| dsh_log_metadata(p).map(|_| ())).map(Some),
        _ => Ok(None),
    }
}

/// Original source and path, suitable for looking up the exact row in the old index.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct SourcePath {
    pub source: String,
    pub source_path: String,
}

impl<S: Into<String>, P: Into<String>> From<(S, P)> for SourcePath {
    fn from((source, path): (S, P)) -> Self {
        Self {
            source: source.into(),
            source_path: path.into(),
        }
    }
}

impl From<&crate::write::ExistingSession> for SourcePath {
    fn from(row: &crate::write::ExistingSession) -> Self {
        (&row.source, &row.source_path).into()
    }
}

impl From<&DiscoveredSession> for SourcePath {
    fn from(item: &DiscoveredSession) -> Self {
        (item.source, &item.source_path).into()
    }
}

/// Comparison key for an index row. Preserve opaque database IDs exactly, even on
/// Windows. Pass the original source_path to storage and event readers.
pub fn source_key(source: &str, path: &str) -> Option<(&'static str, String)> {
    let source = canonical_sessiongraph_source(source)?;
    if path.contains('\0') {
        return None;
    }
    let valid_id = |s: &str| !matches!(s.trim(), "" | "." | "..") && !s.contains(['/', '\\']);
    if let Some(id) = path.strip_prefix(crate::flock_rooms::FLOCK_ROOM_SOURCE_PREFIX) {
        return (source == "flock_rooms" && valid_id(id)).then(|| (source, path.to_owned()));
    }
    if let Some(id) = path.strip_prefix("codebuddy-db://conversations/") {
        return (source == "codebuddy" && valid_id(id)).then(|| (source, path.to_owned()));
    }
    if let Some(route) = path.strip_prefix("cursor-vscdb://") {
        let valid = route.strip_prefix("global/").is_some_and(valid_id)
            || route
                .strip_prefix("workspace/")
                .and_then(|s| s.split_once('/'))
                .is_some_and(|(ws, id)| valid_id(ws) && valid_id(id));
        return (source == "grok" && valid).then(|| (source, path.to_owned()));
    }
    if source == "zcode" {
        let (db, id) = path.rsplit_once('#')?;
        let key = PathIdentity::parse(db)?;
        return valid_id(id).then(|| (source, format!("{}#{id}", key.canonical_key())));
    }
    Some((
        source,
        PathIdentity::parse(path)?.canonical_key().to_owned(),
    ))
}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct SourcePathConflict {
    pub legacy: BTreeSet<SourcePath>,
    pub discovered: BTreeSet<SourcePath>,
}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct SourcePathReconciliation {
    pub exact: BTreeSet<SourcePath>,
    /// One-to-one canonical matches, keyed by the legacy spelling.
    pub migrations: BTreeMap<SourcePath, SourcePath>,
    /// Ambiguous canonical groups, including any exact match within the group.
    pub conflicts: Vec<SourcePathConflict>,
    pub deleted: BTreeSet<SourcePath>,
    /// Unknown, malformed or occupied keys to preserve for manual reconciliation.
    pub unresolved: BTreeSet<SourcePath>,
}

/// Compare complete snapshots of the same source scope, without mutating the index.
/// Pass e.g. existing.sessions.values() and discovered.iter(), or (source, path) pairs.
/// Never apply deletions for an incomplete, failed, disabled or filtered scan.
pub fn reconcile_legacy_source_paths<L: Into<SourcePath>, D: Into<SourcePath>>(
    legacy: impl IntoIterator<Item = L>,
    discovered: impl IntoIterator<Item = D>,
) -> SourcePathReconciliation {
    let mut result = SourcePathReconciliation::default();
    let mut groups = BTreeMap::<_, SourcePathConflict>::new();
    let mut occupied = BTreeSet::new();
    let mut invalid = BTreeSet::new();
    let mut incomplete_sources = BTreeSet::new();
    for item in discovered {
        let row = item.into();
        // The SQL writer also matches exact source_path across source families.
        occupied.insert(row.source_path.clone());
        if let Some(key) = source_key(&row.source, &row.source_path) {
            occupied.insert(key.1.clone());
            groups.entry(key).or_default().discovered.insert(row);
        } else {
            if let Some(source) = canonical_sessiongraph_source(&row.source) {
                incomplete_sources.insert(source);
            } else if let Some(path) = PathIdentity::parse(&row.source_path) {
                occupied.insert(path.canonical_key().to_owned());
            }
            invalid.insert(row);
        }
    }
    for item in legacy {
        let row = item.into();
        if let Some(key) = source_key(&row.source, &row.source_path) {
            groups.entry(key).or_default().legacy.insert(row);
        } else if invalid.contains(&row) {
            result.exact.insert(row);
        } else {
            result.unresolved.insert(row);
        }
    }
    for ((source, path), group) in groups {
        if group.legacy.is_empty() {
            continue;
        }
        result
            .exact
            .extend(group.legacy.intersection(&group.discovered).cloned());
        if group.discovered.is_empty() {
            // The backing index is keyed only by source_path. Never prune a key
            // occupied by a different source, or infer absence from invalid input.
            if occupied.contains(&path)
                || incomplete_sources.contains(source)
                || group
                    .legacy
                    .iter()
                    .any(|row| occupied.contains(&row.source_path))
            {
                result.unresolved.extend(group.legacy);
            } else {
                result.deleted.extend(group.legacy);
            }
        } else if group.legacy.len() != 1 || group.discovered.len() != 1 {
            result.conflicts.push(group);
        } else if group.legacy != group.discovered {
            result
                .migrations
                .extend(group.legacy.into_iter().zip(group.discovered));
        }
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missing_root_and_empty_scan_are_distinct() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("sessions");
        let missing = scan_dsh_sessions_with_health(&root);
        assert_eq!(missing.health, ScanHealth::RootMissing);
        assert_eq!(missing.issues[0].path, root);
        assert!(scan_dsh_sessions(&root).is_empty());
        fs::create_dir(&root).unwrap();
        let empty = scan_dsh_sessions_with_health(&root);
        assert_eq!(empty.health, ScanHealth::Empty);
        assert!(empty.is_complete());
        assert!(!missing.is_complete());
        assert!(empty.issues.is_empty());
        assert!(empty.sessions().is_empty());
    }

    #[test]
    fn reports_health_per_source_and_preserves_legacy_discovery() {
        let tmp = tempfile::tempdir().unwrap();
        let mut config = SessionGraphConfig::isolated(tmp.path().join("index"));
        assert_eq!(
            DshScanner.scan_with_health(&config).health,
            ScanHealth::RootMissing
        );
        config.dsh_sessions_root = Some(tmp.path().to_owned());
        config.antigravity_root = Some(tmp.path().join("missing"));
        let dir = tmp.path().join("workspace/session");
        fs::create_dir_all(&dir).unwrap();
        for name in [
            "session.v4.jsonl.zstd",
            "session.v11.jsonl.zstd",
            "session.lock",
        ] {
            fs::write(dir.join(name), b"log").unwrap();
        }
        let reports = scan_with_health(
            &config,
            &[Box::new(DshScanner), Box::new(AntigravityScanner)],
        );
        let (source, outcome) = &reports[0];
        assert_eq!(*source, "dsh");
        assert!(outcome.health.is_healthy());
        assert_eq!(outcome.sessions().len(), 1);
        assert_eq!(
            outcome.items[0].file_path,
            dir.join("session.v11.jsonl.zstd")
        );
        assert_eq!(
            DshScanner.scan(&config)[0].source_path,
            outcome.items[0].source_path
        );
        assert_eq!(reports[1].1.health, ScanHealth::RootMissing);
    }

    #[test]
    fn classifies_failures_and_preserves_partial_results() {
        #[cfg(windows)]
        for code in [32, 33] {
            assert_eq!(
                classify_scan_error(&Error::from_raw_os_error(code)),
                ScanHealth::SharingViolation
            );
        }
        #[cfg(windows)]
        for code in [53, 64, 121, 1167] {
            assert_eq!(
                classify_scan_error(&Error::from_raw_os_error(code)),
                ScanHealth::Disconnected
            );
        }
        for (kind, health) in [
            (ErrorKind::PermissionDenied, ScanHealth::PermissionDenied),
            (ErrorKind::NotFound, ScanHealth::RootMissing),
            (ErrorKind::NotConnected, ScanHealth::Disconnected),
            (ErrorKind::BrokenPipe, ScanHealth::Disconnected),
            (ErrorKind::InvalidInput, ScanHealth::IoError),
        ] {
            assert_eq!(classify_scan_error(&Error::from(kind)), health);
        }
        let issue = ScanIssue::metadata(Path::new("log"), Error::from(ErrorKind::NotFound));
        assert_eq!(issue.health, ScanHealth::MetadataFailed);
        let partial = ScanOutcome::from_parts(vec![1], vec![issue], None);
        assert_eq!(partial.health, ScanHealth::Partial);
        assert_eq!(partial.items, [1]);
    }

    #[test]
    #[cfg(windows)]
    fn locked_file_reports_real_windows_sharing_violation() {
        use std::os::windows::fs::OpenOptionsExt;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("locked");
        let _held = fs::File::options()
            .create_new(true)
            .write(true)
            .share_mode(0)
            .open(&path)
            .unwrap();
        let error = file_fingerprint(&path).unwrap_err();
        assert_eq!(classify_scan_error(&error), ScanHealth::SharingViolation);
    }

    #[test]
    fn content_hash_is_stable_across_chunk_boundaries_and_mixes_both_lanes() {
        let hash = content_hash_128(b"foo");
        assert_eq!(
            hash,
            [97, 69, 245, 1, 87, 134, 113, 226, 135, 125, 186, 43, 228, 135, 175, 126]
        );
        let mut bytes: Vec<u8> = (0..=254).collect();
        let whole = content_hash_128(&bytes);
        for n in 1..=35 {
            let mut h = ContentHasher::default();
            for chunk in bytes.chunks(n) {
                h.update(chunk);
            }
            assert_eq!(h.finish(), whole, "chunk size {n}");
        }
        bytes[128] ^= 1;
        let other = content_hash_128(&bytes);
        for (a, b) in whole.chunks(8).zip(other.chunks(8)) {
            let changed: u32 = a.iter().zip(b).map(|(x, y)| (x ^ y).count_ones()).sum();
            assert!(changed > 16);
        }
    }

    #[test]
    fn fingerprints_detect_same_size_and_same_mtime_edits() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("log");
        fs::write(&path, b"one").unwrap();
        let time = fs::metadata(&path).unwrap().modified().unwrap();
        let before = file_fingerprint(&path).unwrap();
        fs::write(&path, b"two").unwrap();
        fs::File::options()
            .write(true)
            .open(&path)
            .unwrap()
            .set_modified(time)
            .unwrap();
        let after = file_fingerprint(&path).unwrap();
        assert_eq!(before.size, after.size);
        assert_eq!(before.modified_ms, after.modified_ms);
        assert_eq!(before.modified_ns, after.modified_ns);
        assert_eq!(after.content_hash_128, content_hash_128(b"two"));
        assert_ne!(before.content_hash_128, after.content_hash_128);
    }

    #[test]
    fn nanoseconds_are_not_rounded_to_milliseconds() {
        use std::time::Duration;
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("log");
        let file = fs::File::create(&path).unwrap();
        let time = UNIX_EPOCH + Duration::new(1_700_000_000, 123_456_700);
        file.set_modified(time).unwrap();
        drop(file);
        let fp = file_fingerprint(&path).unwrap();
        let observed = fs::metadata(&path).unwrap().modified().unwrap();
        assert_eq!(
            fp.modified_ns,
            observed.duration_since(UNIX_EPOCH).unwrap().as_nanos() as i128
        );
        assert_eq!(fp.modified_ms as i128, fp.modified_ns / 1_000_000);
        let before = file_set_fingerprint([&path]).unwrap();
        fs::File::options()
            .write(true)
            .open(&path)
            .unwrap()
            .set_modified(time + Duration::from_micros(100))
            .unwrap();
        let after = file_set_fingerprint([&path]).unwrap();
        let changed = after.files.values().next().unwrap();
        // Some temp volumes only store whole milliseconds.
        if changed.modified_ns != fp.modified_ns && changed.modified_ms == fp.modified_ms {
            assert_eq!(changed.content_hash_128, fp.content_hash_128);
            assert_ne!(before.digest, after.digest);
        }
        assert_eq!(epoch_nanos(time), 1_700_000_000_123_456_700);
        assert_eq!(epoch_nanos(UNIX_EPOCH - Duration::from_nanos(500)), -500);
    }

    #[test]
    fn file_set_is_order_independent_and_includes_paths_and_contents() {
        let tmp = tempfile::tempdir().unwrap();
        let a = tmp.path().join("a");
        let b = tmp.path().join("b");
        let c = tmp.path().join("c");
        fs::write(&a, b"one").unwrap();
        fs::write(&b, b"two").unwrap();
        let both = file_set_fingerprint([&a, &b]).unwrap();
        assert_eq!(both, file_set_fingerprint([&b, &a, &a]).unwrap());
        assert_eq!(both.files.len(), 2);
        assert_ne!(both.digest, file_set_fingerprint([&a]).unwrap().digest);
        fs::rename(&b, &c).unwrap();
        assert!(file_set_fingerprint([&a, &b]).is_err());
        let renamed = file_set_fingerprint([&a, &c]).unwrap();
        assert_ne!(renamed.digest, both.digest);
        fs::write(&c, b"new").unwrap();
        assert_ne!(
            renamed.digest,
            file_set_fingerprint([&a, &c]).unwrap().digest
        );
    }

    #[test]
    fn reconcile_legacy_source_paths_separates_exact_migrations_conflicts_and_deletions() {
        let old = [
            ("dsh", "/one"),
            ("dsh", "/gone"),
            ("codex-cli", r"\\?\C:\Work\log"),
            ("agy", "file://Server/share/dir"),
            ("antigravity", "//server/share/dir"),
            ("kimi", "/case"),
            ("claude", "file:///%FF"),
        ];
        let new = [
            ("dsh", "/one"),
            ("chatgpt", "c:/work/./LOG/"),
            ("antigravity", "//server/share/dir"),
            ("kimi", "/Case"),
        ];
        let plan = reconcile_legacy_source_paths(old, new);
        assert_eq!(plan.exact, BTreeSet::from([old[0].into(), old[4].into()]));
        assert_eq!(
            plan.migrations,
            BTreeMap::from([(old[2].into(), new[1].into())])
        );
        assert_eq!(plan.conflicts.len(), 1);
        assert_eq!(
            plan.conflicts[0].legacy,
            BTreeSet::from([old[3].into(), old[4].into()])
        );
        assert_eq!(plan.deleted, BTreeSet::from([old[1].into(), old[5].into()]));
        assert_eq!(plan.unresolved, BTreeSet::from([old[6].into()]));
    }

    #[test]
    fn reconciliation_never_guesses_across_sources_or_ambiguous_spellings() {
        let old = [
            ("dsh", "D:/a"),
            ("claude", "C:/b"),
            ("rooms", "flock-room://Room"),
            ("zai", r"C:\Db#Item"),
            ("zai", r"C:\Db#Other"),
        ];
        let new = [
            ("dsh", "D:/A"),
            ("dsh", "d:/a"),
            ("kimi", "c:/B"),
            ("flock_rooms", "flock-room://Room"),
            ("zcode", "c:/db#Item"),
            ("zcode", "c:/db#other"),
        ];
        let plan = reconcile_legacy_source_paths(old, new);
        assert_eq!(plan.conflicts[0].discovered.len(), 2);
        assert!(plan.unresolved.contains(&old[1].into()));
        assert_eq!(plan.migrations.len(), 2);
        assert_eq!(plan.deleted, BTreeSet::from([old[4].into()]));
    }

    #[cfg(windows)]
    #[test]
    fn dsh_legacy_probe_avoids_forbidden_or_locked_indexes_and_side_effects() {
        use rusqlite::Connection;
        use std::time::{Duration, Instant};

        let temp = tempfile::tempdir().unwrap();
        let sessions = temp.path().join("sessions");
        let dir = sessions.join("project/session");
        fs::create_dir_all(&dir).unwrap();
        let name = "session.v4.jsonl.zstd";
        fs::write(dir.join(name), b"one").unwrap();
        let native = scan_dsh_sessions(&sessions).remove(0).source_path;
        let legacy = format!("{}/./{name}", dir.display());
        let mut config = SessionGraphConfig::isolated(temp.path().join("索引 #100%.db"));
        config.dsh_sessions_root = Some(sessions);
        let scan = |cfg: &SessionGraphConfig| DshScanner.scan(cfg).remove(0).source_path;
        assert_eq!(scan(&config), native);
        assert!(!config.index_path.exists());

        let conn = Connection::open(&config.index_path).unwrap();
        conn.execute_batch(
            "CREATE TABLE meta (key TEXT PRIMARY KEY, value TEXT);
            INSERT INTO meta VALUES ('schema_version','4');
            CREATE TABLE session (id, source, workspace, source_path, source_mtime, source_size);",
        )
        .unwrap();
        conn.execute(
            "INSERT INTO session VALUES ('one','dsh','project',?1,1,3)",
            [&legacy],
        )
        .unwrap();
        assert_eq!(scan(&config), legacy);
        assert_eq!(
            DshScanner.scan_with_health(&config).items[0].source_path,
            native
        );
        conn.execute_batch("BEGIN EXCLUSIVE").unwrap();
        let start = Instant::now();
        assert_eq!(scan(&config), native);
        let elapsed = start.elapsed();
        conn.execute_batch("ROLLBACK").unwrap();

        conn.execute_batch("PRAGMA journal_mode=WAL;").unwrap();
        drop(conn);
        let siblings = || {
            fs::read_dir(temp.path())
                .unwrap()
                .map(|e| e.unwrap().file_name())
                .collect::<BTreeSet<_>>()
        };
        let before = siblings();
        assert_eq!(scan(&config), legacy);
        let side_effects = siblings() != before;
        config.flock_db_path = Some(config.index_path.clone());
        assert_eq!(scan(&config), native);
        config.flock_db_path = None;
        let conn = Connection::open(&config.index_path).unwrap();
        conn.execute("INSERT INTO meta VALUES ('test','1')", [])
            .unwrap();
        assert_eq!(scan(&config), native);
        drop(conn);
        let forbidden = temp.path().join("sessiongraph/index.db");
        fs::create_dir_all(forbidden.parent().unwrap()).unwrap();
        fs::copy(&config.index_path, &forbidden).unwrap();
        config.index_path = forbidden;
        let reused_forbidden = scan(&config) != native;
        assert!(
            elapsed < Duration::from_secs(2) && !side_effects && !reused_forbidden,
            "lock wait {elapsed:?}, changed siblings {side_effects}, read forbidden keys {reused_forbidden}"
        );
    }

    #[test]
    fn legacy_dsh_keys_require_one_unambiguous_match_and_preserve_native_file_path() {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().join("project/session");
        fs::create_dir_all(&dir).unwrap();
        let name = "session.v4.jsonl.zstd";
        fs::write(dir.join(name), b"one").unwrap();
        let mut items = scan_dsh_sessions(root.path());
        let file = items[0].file_path.clone();
        let native = items[0].source_path.clone();
        let legacy = format!("{}/./{name}", dir.display());
        preserve_dsh_index_keys(&mut items, vec![legacy.clone()]);
        assert_eq!(items[0].source_path, legacy);
        assert_eq!(items[0].file_path, file);
        let alternate = format!("{}//{name}", dir.display());
        let mut fresh = scan_dsh_sessions(root.path());
        preserve_dsh_index_keys(&mut fresh, vec![legacy, alternate]);
        assert_eq!(fresh[0].source_path, native);
    }

    #[test]
    fn source_keys_preserve_virtual_ids_and_normalize_only_file_components() {
        for (source, path) in [
            ("grok", "cursor-vscdb://global/Item"),
            ("grok", "cursor-vscdb://workspace/MyWorkspace/Item"),
            ("flock_rooms", "flock-room://MyRoom"),
            ("codebuddy", "codebuddy-db://conversations/Item"),
        ] {
            assert_eq!(source_key(source, path), Some((source, path.to_owned())));
            assert_ne!(
                source_key(source, path),
                source_key(source, &path.to_lowercase())
            );
        }
        assert_eq!(
            source_key("xai", "file:///C:/Logs/Item.jsonl"),
            source_key("grok", r"c:\logs\item.jsonl")
        );
        assert_eq!(
            source_key("zai", r"C:\Dir#part\Db#Session"),
            Some(("zcode", "c:/dir#part/db#Session".to_owned()))
        );
        let old = [
            ("grok", "cursor-vscdb://global/Item"),
            ("zcode", "C:/db#Item"),
            ("grok", "live://Item"),
        ];
        assert!(source_key("zai", "C:/db").is_none());
        let malformed = [("grok", "cursor-vscdb://workspace/ws/"), ("zai", "C:/db#")];
        let plan = reconcile_legacy_source_paths(old, malformed);
        assert!(plan.deleted.is_empty());
        assert_eq!(plan.unresolved.len(), 3);
    }

    #[test]
    fn exact_storage_key_is_occupied_even_if_source_specific_case_rules_differ() {
        let key = r"C:\Db#Item";
        let plan = reconcile_legacy_source_paths([("zcode", key)], [("grok", key)]);
        assert!(plan.deleted.is_empty());
        assert!(plan.unresolved.contains(&("zcode", key).into()));
    }

    #[test]
    fn legacy_multi_root_scan_keeps_secondary_results_when_primary_is_missing() {
        struct LegacyScanner(PathBuf);
        impl SessionSourceScanner for LegacyScanner {
            fn source_id(&self) -> &'static str {
                "secondary"
            }
            fn root_path(&self, _: &SessionGraphConfig) -> Option<PathBuf> {
                Some(self.0.join("missing"))
            }
            fn scan(&self, _: &SessionGraphConfig) -> Vec<DiscoveredSession> {
                scan_dsh_sessions(&self.0)
            }
            fn parse(
                &self,
                _: &DiscoveredSession,
                _: &ParseLimits,
            ) -> Result<ParsedSession, String> {
                unreachable!()
            }
        }
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path().join("project/session");
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("session.v4.jsonl.zstd"), b"one").unwrap();
        let config = SessionGraphConfig::isolated(temp.path().join("index"));
        let report = LegacyScanner(temp.path().to_owned()).scan_with_health(&config);
        assert_eq!(report.items.len(), 1);
        assert_eq!(report.health, ScanHealth::Partial);
        assert_eq!(report.issues[0].health, ScanHealth::RootMissing);
    }

    #[test]
    fn unreadable_room_schema_is_not_an_authoritative_empty_scan() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("rooms.db");
        fs::write(&path, b"invalid database").unwrap();
        let mut config = SessionGraphConfig::isolated(temp.path().join("index"));
        config.flock_db_path = Some(path);
        let report = FlockRoomsScanner.scan_with_health(&config);
        assert!(report.items.is_empty());
        assert_eq!(report.health, ScanHealth::IoError);
        assert_eq!(report.issues.len(), 1);
        assert!(!report.is_complete());
    }

    #[test]
    fn invalid_discovery_only_blocks_pruning_the_affected_scope() {
        let old = [("dsh", "/keep"), ("claude", "/gone"), ("kimi", "C:/a")];
        let new = [("dsh-desktop", "file:///%FF"), ("unknown", "c:/A")];
        let plan = reconcile_legacy_source_paths(old, new);
        assert_eq!(
            plan.unresolved,
            BTreeSet::from([old[0].into(), old[2].into()])
        );
        assert_eq!(plan.deleted, BTreeSet::from([old[1].into()]));
    }

    #[test]
    fn recognises_only_versioned_dsh_logs() {
        assert_eq!(log_version("session.v4.jsonl.zstd"), Some(4));
        assert_eq!(log_version("session.v3.jsonl.zstd"), Some(3));
        assert_eq!(log_version("session.lock"), None);
    }

    #[test]
    fn pi_source_aliases_normalize_and_reconcile() {
        for alias in [
            "pi",
            "pi-code",
            "pi_code",
            "pi-agent",
            "pi_agent",
            "pi-coding-agent",
            "pi_coding_agent",
        ] {
            assert_eq!(
                source_key(alias, "/Users/dev/.pi/agent/sessions/--Users-dev--/s.jsonl"),
                Some((
                    "pi",
                    "/Users/dev/.pi/agent/sessions/--Users-dev--/s.jsonl".to_owned()
                ))
            );
        }
        let old = [("pi-coding-agent", r"\\?\C:\Work\s.jsonl")];
        let new = [("pi", "c:/work/./s.jsonl")];
        let plan = reconcile_legacy_source_paths(old, new);
        assert_eq!(
            plan.migrations,
            BTreeMap::from([(old[0].into(), new[0].into())])
        );
    }
}
