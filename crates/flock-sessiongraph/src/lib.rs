//! Pure Rust multi-source session indexing and Chinese-bigram BM25 search engine for Flock.
//!
//! Indexes sessions from:
//! - `dsh` (`$DSH_HOME/sessions`, multi-frame zstd JSONL)
//! - `antigravity` (`$GEMINI_HOME/antigravity/brain/*/.system_generated/logs/transcript.jsonl`)
//! - `flock_rooms` (read-only `$FLOCK_HOME/flock.db` room titles & participating session-ID links)
//!
//! Always writes ONLY to the configured `index_path` (default `$FLOCK_HOME/sessiongraph.db`).

use std::collections::{HashMap, HashSet};
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use rayon::prelude::*;
use serde::{Deserialize, Serialize};

pub mod antigravity;
pub mod decode;
pub mod digest;
pub mod embed;
pub mod flock_rooms;
pub mod parse;
pub mod path_identity;
pub mod query;
pub mod redact;
pub mod scan;
pub mod tokenize;
pub mod vault;
pub mod work_record;
pub mod write;

pub use antigravity::AntigravityScanner;
pub use embed::{HashedCharNgramEmbedder, LocalEmbedder, StaticWordTableEmbedder};
pub use flock_rooms::{FlockRoomsScanner, try_scan_flock_rooms};
pub use parse::{ParseLimits, ParsedEntry, ParsedSession};
pub use query::{
    HybridDigestHit, HybridDigestSearchResult, SessionPageRequest, build_session_start_context,
    memory_details, memory_evidence, memory_index, memory_timeline, session_page,
};
pub use scan::{
    DiscoveredPayload, DiscoveredSession, DiscoveredWorkspace, DshScanner, FileSetFingerprint,
    ScanHealth, ScanIssue, ScanOutcome, SessionSourceScanner, default_scanners,
    default_scanners_with_override, file_set_fingerprint, scan_with_health, scan_with_scanners,
    source_key,
};
pub use work_record::{
    WorkRecordRequest, WorkRecordResult, WorkRecordStep, WorkStepKind,
    read_work_record_with_config, read_work_record_with_scanners,
};

pub use write::{
    IndexState, PruneStats, QuickCheckResult, SCHEMA_VERSION, db_quick_check, index_state,
    normalize_source_key, prune_older_than, sync_vault, vacuum_and_checkpoint,
};

/// Default cap on stored message text, in UTF-16 code units.
pub const DEFAULT_MAX_ENTRY_CHARS: usize = 4_000;
/// Default cap on stored tool-invocation text, in UTF-16 code units.
pub const DEFAULT_TOOL_CALL_CHARS: usize = 2_000;
/// Default cap on one log file, in bytes.
pub const DEFAULT_MAX_FILE_BYTES: u64 = 64 * 1024 * 1024;
/// Default bounded Rayon worker thread count.
pub const DEFAULT_NUM_THREADS: usize = 2;
/// Longest failure reason kept in [`IndexReport`].
const MAX_REASON_CHARS: usize = 200;

/// Errors returned by [`SessionGraphEngine`].
#[derive(Debug, thiserror::Error)]
pub enum SessionGraphError {
    #[error("SESSIONGRAPH_INVALID_REQUEST: {0}")]
    InvalidRequest(String),
    #[error("SESSIONGRAPH_NOT_FOUND: {0}")]
    NotFound(String),
    #[error("SESSIONGRAPH_CORRUPT: {0}")]
    Corrupt(String),
    #[error("{prefix}{0}", prefix = if .0.starts_with("SESSIONGRAPH_") { "" } else { "SESSIONGRAPH_IO: " })]
    Io(String),
}

impl SessionGraphError {
    /// Machine-readable error code (`SESSIONGRAPH_*`).
    pub fn code(&self) -> &'static str {
        match self {
            Self::InvalidRequest(_) => "SESSIONGRAPH_INVALID_REQUEST",
            Self::NotFound(_) => "SESSIONGRAPH_NOT_FOUND",
            Self::Corrupt(_) => "SESSIONGRAPH_CORRUPT",
            Self::Io(msg) if msg.starts_with("SESSIONGRAPH_UNSUPPORTED_NEWER:") => {
                "SESSIONGRAPH_UNSUPPORTED_NEWER"
            }
            Self::Io(msg) if msg.starts_with("SESSIONGRAPH_BUSY:") => "SESSIONGRAPH_BUSY",
            Self::Io(_) => "SESSIONGRAPH_IO",
        }
    }
}

// Hub adapters exhaustively match the four public error variants. Preserve
// their API while carrying the storage-specific code through Io(String).
impl From<IndexState> for SessionGraphError {
    fn from(state: IndexState) -> Self {
        match state {
            IndexState::Corrupt(message) => Self::Corrupt(message),
            IndexState::NotFound => Self::NotFound("no session index".to_owned()),
            other => Self::Io(other.to_string()),
        }
    }
}

pub type Result<T> = std::result::Result<T, SessionGraphError>;

/// Configuration for [`SessionGraphEngine`].
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionGraphConfig {
    /// SQLite index path to write and query (default `$FLOCK_HOME/sessiongraph.db`).
    pub index_path: PathBuf,
    /// DSH sessions directory (`$DSH_HOME/sessions`).
    pub dsh_sessions_root: Option<PathBuf>,
    /// Antigravity brain directory (`$GEMINI_HOME/antigravity/brain`).
    pub antigravity_root: Option<PathBuf>,
    /// Committed Flock SQLite database path, opened strictly read-only.
    pub flock_db_path: Option<PathBuf>,
    /// Memory stays under the profile even when the room database moves.
    #[serde(default)]
    pub memory_root: Option<PathBuf>,
    /// Bounded Rayon worker threads for parsing (`1..=4`, default `2`).
    pub num_threads: usize,
    /// Maximum message text stored whole (default `4000`).
    pub max_entry_chars: usize,
    /// Maximum tool-call text stored whole (default `2000`).
    pub tool_call_chars: usize,
    /// Maximum source log file size in bytes (default `64 MiB`).
    pub max_file_bytes: u64,
}

impl Default for SessionGraphConfig {
    fn default() -> Self {
        Self::for_flock_home(&flock_core::flock_home())
    }
}

impl SessionGraphConfig {
    fn for_flock_home(flock_home: &Path) -> Self {
        Self {
            index_path: flock_home.join("sessiongraph.db"),
            dsh_sessions_root: Some(default_dsh_home().join("sessions")),
            antigravity_root: Some(default_gemini_home().join("antigravity").join("brain")),
            // Disable room scans on a damaged manifest. A retained backup in
            // the old location may contain stale conversations.
            flock_db_path: flock_core::database_path_for_home(flock_home).ok(),
            memory_root: Some(flock_home.join("memory")),
            num_threads: DEFAULT_NUM_THREADS,
            max_entry_chars: DEFAULT_MAX_ENTRY_CHARS,
            tool_call_chars: DEFAULT_TOOL_CALL_CHARS,
            max_file_bytes: DEFAULT_MAX_FILE_BYTES,
        }
    }

    /// Create a config targeting `index_path` with default source roots.
    pub fn with_index_path(index_path: impl Into<PathBuf>) -> Self {
        Self {
            index_path: index_path.into(),
            ..Self::default()
        }
    }

    // Follow the configured Flock home. Isolated engines have no implicit sources.
    fn vault_root(&self) -> Option<PathBuf> {
        self.memory_root.clone()
    }

    /// Create an isolated config targeting `index_path` with all source roots disabled.
    pub fn isolated(index_path: impl Into<PathBuf>) -> Self {
        Self {
            index_path: index_path.into(),
            dsh_sessions_root: None,
            antigravity_root: None,
            flock_db_path: None,
            memory_root: None,
            num_threads: DEFAULT_NUM_THREADS,
            max_entry_chars: DEFAULT_MAX_ENTRY_CHARS,
            tool_call_chars: DEFAULT_TOOL_CALL_CHARS,
            max_file_bytes: DEFAULT_MAX_FILE_BYTES,
        }
    }
}

/// Request options for one index run.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct IndexRequest {
    /// Rebuild every session into `<index_path>.tmp` and atomically rename into place.
    #[serde(default)]
    pub force: bool,
    /// Index only sessions whose workspace matches (exact, or prefix without trailing `/`).
    pub workspace_filter: Option<String>,
    /// Index only sessions whose id matches (exact or prefix).
    pub session_filter: Option<String>,
    /// Optional subset of source ids to scan (e.g. `["dsh", "flock_rooms"]`).
    pub sources: Option<Vec<String>>,
}

/// One session source that could not be parsed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FailedSession {
    pub path: String,
    pub reason: String,
}

/// Summary of what one index run did.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct IndexReport {
    pub index_path: String,
    pub added: u32,
    pub updated: u32,
    pub skipped: u32,
    pub removed: u32,
    pub discovered: u32,
    pub failed: Vec<FailedSession>,
    pub entries: u32,
    pub sessions: u32,
    pub workspaces: u32,
    pub bytes: u64,
    pub elapsed_ms: u64,
}

/// Lightweight read-only discovery summary for one configured source.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DiscoveredSourceInfo {
    pub source: String,
    pub display_name: String,
    pub root_path: String,
    pub available: bool,
    pub session_count: usize,
    pub total_bytes: u64,
    pub workspaces_sample: Vec<String>,
}

/// Per-source progress counters emitted during [`SessionGraphEngine::index_with_progress`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SourceProgress {
    pub source: String,
    pub discovered: usize,
    pub processed: usize,
    pub entries: usize,
    pub status: String,
}

/// Streaming progress payload emitted during [`SessionGraphEngine::index_with_progress`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct IndexProgress {
    pub phase: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub phase_progress: Option<u8>,
    pub current_source: Option<String>,
    pub current_workspace: Option<String>,
    pub current_session_id: Option<String>,
    pub total_sessions: usize,
    pub processed_sessions: usize,
    pub entries_indexed: usize,
    pub elapsed_ms: u64,
    pub per_source: Vec<SourceProgress>,
    pub recent_item: Option<String>,
}

#[derive(Debug, Clone)]
struct SourceScanDiagnostics {
    health: ScanHealth,
    issues: Vec<ScanIssue>,
    discovered: usize,
    successful_sessions: usize,
}

impl SourceScanDiagnostics {
    fn is_degraded(&self) -> bool {
        !self.issues.is_empty() || !self.health.is_healthy() && self.health != ScanHealth::Empty
    }

    fn record_processing_issue(&mut self, path: &str, message: String) {
        let health = if self.discovered > 0 {
            ScanHealth::Partial
        } else {
            ScanHealth::IoError
        };
        if self.health.is_healthy() || self.health == ScanHealth::Empty {
            self.health = health;
        }
        self.issues.push(ScanIssue {
            path: PathBuf::from(path),
            health: ScanHealth::IoError,
            message,
        });
    }

    fn display(&self, source: &str) -> String {
        let details = self
            .issues
            .iter()
            .map(|issue| {
                let path = if issue.path.as_os_str().is_empty() {
                    "<source>".to_owned()
                } else {
                    issue.path.display().to_string()
                };
                format!("{path} [{:?}]: {}", issue.health, issue.message)
            })
            .collect::<Vec<_>>();
        let detail = if details.is_empty() {
            "scanner did not verify scan completeness".to_owned()
        } else {
            details.join("; ")
        };
        format!("{source} ({:?}): {detail}", self.health)
    }

    fn progress_status(&self, source: &str, normal: &str) -> String {
        if !self.is_degraded() {
            return normal.to_owned();
        }
        let status = format!("degraded({:?}): {}", self.health, self.display(source));
        status.chars().take(240).collect()
    }
}

/// Unified query request supporting all sessiongraph operations:
/// `search` (default), `recall`, `session`, `event`, `trace`, `timeline`, `workspaces`, `status`, `touched`, `index`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionGraphQuery {
    pub operation: Option<String>,
    #[serde(default)]
    pub mode: Option<String>,
    pub query: Option<String>,
    #[serde(alias = "session_id")]
    pub session_id: Option<String>,
    pub seq: Option<i64>,
    #[serde(default, alias = "around_seq")]
    pub around_seq: Option<i64>,
    #[serde(default, alias = "start_seq")]
    pub start_seq: Option<i64>,
    #[serde(default, alias = "end_seq")]
    pub end_seq: Option<i64>,
    #[serde(default, alias = "window_turns")]
    pub window_turns: Option<usize>,
    #[serde(default, alias = "fold_tools")]
    pub fold_tools: Option<bool>,
    #[serde(default, alias = "max_chars")]
    pub max_chars: Option<usize>,
    pub limit: Option<usize>,
    pub offset: Option<usize>,
    #[serde(alias = "window_before")]
    pub window_before: Option<usize>,
    #[serde(alias = "window_after")]
    pub window_after: Option<usize>,
    pub depth: Option<usize>,
    pub workspace: Option<String>,
    pub source: Option<String>,
    pub since: Option<i64>,
    pub until: Option<i64>,
    pub kinds: Option<Vec<String>>,
    #[serde(alias = "dedupe_by_session")]
    pub dedupe_by_session: Option<bool>,
    #[serde(alias = "max_snippet_chars")]
    pub max_snippet_chars: Option<usize>,
    pub force: Option<bool>,
    #[serde(default, alias = "has_errors")]
    pub has_errors: Option<bool>,
    #[serde(default)]
    pub file: Option<String>,
    #[serde(default, alias = "before_seq")]
    pub before_seq: Option<i64>,
}

/// Bounded, multi-source session indexer and query engine.
pub struct SessionGraphEngine {
    config: SessionGraphConfig,
    scanners: Vec<Box<dyn SessionSourceScanner>>,
    embedder: Box<dyn LocalEmbedder>,
    pool: rayon::ThreadPool,
    num_threads: usize,
    index_lock: Mutex<()>,
    vec_cache: Arc<RwLock<Option<query::CachedDigestVectors>>>,
}

impl SessionGraphEngine {
    /// Construct a new engine using the default built-in scanners (`dsh`, `antigravity`, `flock_rooms`).
    pub fn new(config: SessionGraphConfig) -> Self {
        Self::with_scanners(config, default_scanners())
    }

    /// Construct an engine with an explicit list of [`SessionSourceScanner`] implementations.
    pub fn with_scanners(
        config: SessionGraphConfig,
        scanners: Vec<Box<dyn SessionSourceScanner>>,
    ) -> Self {
        let num_threads = effective_threads(config.num_threads);
        let pool = rayon::ThreadPoolBuilder::new()
            .num_threads(num_threads)
            .thread_name(|idx| format!("flock-sg-{idx}"))
            .build()
            .expect("build bounded rayon thread pool");
        Self {
            config,
            scanners,
            embedder: Box::new(HashedCharNgramEmbedder::default()),
            pool,
            num_threads,
            index_lock: Mutex::new(()),
            vec_cache: Arc::new(RwLock::new(None)),
        }
    }

    /// Override the pluggable [`LocalEmbedder`] used for indexing and hybrid search.
    pub fn with_embedder(mut self, embedder: Box<dyn LocalEmbedder>) -> Self {
        self.embedder = embedder;
        self
    }

    /// Read-only access to the active [`LocalEmbedder`].
    pub fn embedder(&self) -> &dyn LocalEmbedder {
        self.embedder.as_ref()
    }

    /// Read-only access to the engine configuration.
    pub fn config(&self) -> &SessionGraphConfig {
        &self.config
    }

    /// Path to the SessionGraph SQLite index database file.
    pub fn index_path(&self) -> &Path {
        &self.config.index_path
    }

    /// Read-only access to the registered source scanners.
    pub fn scanners(&self) -> &[Box<dyn SessionSourceScanner>] {
        &self.scanners
    }

    /// Replaces any registered scanner with the same `source_id`, or appends `scanner`.
    pub fn replace_scanner(&mut self, scanner: Box<dyn SessionSourceScanner>) {
        let target_id = scanner.source_id();
        if let Some(slot) = self
            .scanners
            .iter_mut()
            .find(|s| s.source_id() == target_id)
        {
            *slot = scanner;
        } else {
            self.scanners.push(scanner);
        }
    }

    /// Actual bounded Rayon worker thread count (`1..=4`).
    pub fn num_threads(&self) -> usize {
        self.num_threads
    }

    /// Fast read-only disk discovery across all registered scanners without decompressing/parsing
    /// file contents or writing SQLite.
    pub fn discover(&self) -> Vec<DiscoveredSourceInfo> {
        self.scanners
            .iter()
            .map(|scanner| {
                let source = scanner.source_id().to_owned();
                let display_name = scanner.display_name().to_owned();
                let root = scanner.root_path(&self.config);
                let root_path = root
                    .as_ref()
                    .map(|p| p.to_string_lossy().into_owned())
                    .unwrap_or_default();
                let root_exists = root.as_ref().is_some_and(|p| p.exists());
                let outcome = scanner.scan_with_health(&self.config);
                let items = outcome.items;
                let session_count = items.len();
                let available = (root_exists && outcome.issues.is_empty()) || session_count > 0;

                let total_bytes = if source == "flock_rooms" {
                    if session_count > 0 {
                        root.as_ref()
                            .and_then(|p| std::fs::metadata(p).ok())
                            .map(|m| m.len())
                            .unwrap_or(0)
                    } else {
                        0
                    }
                } else {
                    items.iter().map(|i| i.size.max(0) as u64).sum()
                };

                let mut seen_ws = HashSet::new();
                let mut workspaces_sample = Vec::new();
                for item in &items {
                    let ws = item.workspace_fallback.trim();
                    if !ws.is_empty() && seen_ws.insert(ws.to_owned()) {
                        workspaces_sample.push(ws.to_owned());
                        if workspaces_sample.len() >= 5 {
                            break;
                        }
                    }
                }

                DiscoveredSourceInfo {
                    source,
                    display_name,
                    root_path,
                    available,
                    session_count,
                    total_bytes,
                    workspaces_sample,
                }
            })
            .collect()
    }

    /// Scan configured sources, parse changed/new sessions on the bounded pool, and write the SQLite index.
    pub fn index(&self, opts: IndexRequest) -> Result<IndexReport> {
        self.index_with_progress(opts, |_| {})
    }

    /// Scan configured sources, parse changed/new sessions on the bounded pool, and emit throttled
    /// [`IndexProgress`] updates across `"discovering"`, `"parsing"`, `"writing"`, and `"done"` phases.
    pub fn index_with_progress<F>(&self, opts: IndexRequest, on_progress: F) -> Result<IndexReport>
    where
        F: Fn(IndexProgress) + Send + Sync,
    {
        self.index_with_vault(opts, self.config.vault_root().as_deref(), on_progress)
    }

    /// Index with the caller's actual memory directory, even when the index
    /// lives elsewhere or session source discovery is disabled.
    pub fn index_with_vault<F>(
        &self,
        opts: IndexRequest,
        vault_root: Option<&Path>,
        on_progress: F,
    ) -> Result<IndexReport>
    where
        F: Fn(IndexProgress) + Send + Sync,
    {
        let _guard = self
            .index_lock
            .lock()
            .map_err(|_| SessionGraphError::Io("index mutex poisoned".to_owned()))?;
        let started = Instant::now();

        ensure_safe_index_path(
            &self.config.index_path,
            self.config.dsh_sessions_root.as_deref(),
        )?;

        let limits = ParseLimits {
            max_entry_chars: self.config.max_entry_chars.max(1),
            tool_call_chars: self.config.tool_call_chars.max(1),
        };
        let max_file_bytes = self.config.max_file_bytes.max(1);

        let source_allowlist: Option<HashSet<&str>> = opts
            .sources
            .as_ref()
            .map(|list| list.iter().map(String::as_str).collect());

        if let Some(allow) = &source_allowlist {
            if allow.is_empty() {
                return Err(SessionGraphError::InvalidRequest(
                    "empty source list".to_owned(),
                ));
            }
            for source in allow {
                if source.trim().is_empty()
                    || source.trim() != *source
                    || !self
                        .scanners
                        .iter()
                        .any(|scanner| scanner.source_id() == *source)
                {
                    return Err(SessionGraphError::InvalidRequest(format!(
                        "unknown session source {source:?}"
                    )));
                }
            }
        }
        let index_existed = self.config.index_path.exists();
        let writer = write::WriterLock::acquire(&self.config.index_path)?;
        let previous_state = writer.previous()?;
        let previous = previous_state
            .as_ref()
            .filter(|state| state.schema_version == SCHEMA_VERSION)
            .map(|state| &state.sessions);
        let force = opts.force || previous.is_none();
        let previous_fingerprints = writer.fingerprints()?;
        let mut fingerprints = HashMap::new();

        let mut active_scanners: HashMap<&'static str, &dyn SessionSourceScanner> = HashMap::new();
        let mut active_list: Vec<&dyn SessionSourceScanner> = Vec::new();
        for scanner in &self.scanners {
            let sid = scanner.source_id();
            if let Some(ref allow) = source_allowlist
                && !allow.contains(sid)
            {
                continue;
            }
            active_scanners.insert(sid, scanner.as_ref());
            active_list.push(scanner.as_ref());
        }

        let mut per_source_meta: Vec<SourceProgress> = active_list
            .iter()
            .map(|s| SourceProgress {
                source: s.source_id().to_owned(),
                discovered: 0,
                processed: 0,
                entries: 0,
                status: "pending".to_owned(),
            })
            .collect();
        let source_index_map: HashMap<&'static str, usize> = active_list
            .iter()
            .enumerate()
            .map(|(i, s)| (s.source_id(), i))
            .collect();

        let ws_scoped = opts.workspace_filter.is_some()
            || opts.session_filter.is_some()
            || opts.sources.is_some();
        let mut discovered_items: Vec<DiscoveredSession> = Vec::new();
        let mut discovered_workspaces: Vec<DiscoveredWorkspace> = Vec::new();
        let mut workspace_sources: Vec<&'static str> = Vec::new();
        let mut failed: Vec<FailedSession> = Vec::new();
        let mut complete = HashSet::new();
        let mut source_diagnostics: HashMap<String, SourceScanDiagnostics> = HashMap::new();
        let empty_previous = write::ExistingIndex::new();
        let previous_sessions = match previous_state.as_ref() {
            Some(state) => Some(&state.sessions),
            None if !index_existed => Some(&empty_previous),
            None => None,
        };
        for (idx, scanner) in active_list.iter().enumerate() {
            let sid = scanner.source_id();
            if !ws_scoped {
                discovered_workspaces.extend(scanner.scan_workspaces(&self.config));
            }
            per_source_meta[idx].status = "scanning".to_owned();
            on_progress(IndexProgress {
                phase: "discovering".to_owned(),
                phase_progress: None,
                current_source: Some(sid.to_owned()),
                current_workspace: None,
                current_session_id: None,
                total_sessions: discovered_items.len(),
                processed_sessions: 0,
                entries_indexed: 0,
                elapsed_ms: started.elapsed().as_millis() as u64,
                per_source: per_source_meta.clone(),
                recent_item: None,
            });

            let outcome = scanner.scan_for_index(&self.config, previous_sessions);
            // A disabled built-in with no indexed rows has nothing to reconcile.
            // Never suppress a missing configured root or a source with old data.
            let disabled = match sid {
                "dsh" => self.config.dsh_sessions_root.is_none(),
                "antigravity" => self.config.antigravity_root.is_none(),
                "flock_rooms" => self.config.flock_db_path.is_none(),
                _ => false,
            };
            if disabled
                && outcome.health == ScanHealth::RootMissing
                && outcome.root.is_none()
                && outcome.items.is_empty()
                && scanner.root_path(&self.config).is_none()
                && !previous_sessions.is_some_and(|rows| rows.values().any(|row| row.source == sid))
            {
                per_source_meta[idx].status = "done".to_owned();
                continue;
            }
            let outcome_complete = outcome.is_complete();
            let mut diagnostics = SourceScanDiagnostics {
                health: outcome.health,
                issues: outcome.issues.clone(),
                discovered: outcome.items.len(),
                successful_sessions: 0,
            };
            if outcome_complete {
                complete.insert(sid);
            } else {
                if diagnostics.issues.is_empty() {
                    diagnostics.issues.push(ScanIssue {
                        path: scanner.root_path(&self.config).unwrap_or_default(),
                        health: outcome.health,
                        message: "scanner reported an incomplete scan without an issue detail"
                            .to_owned(),
                    });
                }
                for issue in &diagnostics.issues {
                    let path = if issue.path.as_os_str().is_empty() {
                        sid.to_owned()
                    } else {
                        issue.path.display().to_string()
                    };
                    failed.push(FailedSession {
                        path,
                        reason: truncate_reason(&format!("{sid} ({:?}): {}", issue.health, issue.message)),
                    });
                }
            }
            let items = outcome.items;
            let scanned_len = items.len();
            diagnostics.discovered = scanned_len;
            source_diagnostics.insert(sid.to_owned(), diagnostics.clone());
            per_source_meta[idx].discovered = scanned_len;
            per_source_meta[idx].status = if items.is_empty() {
                diagnostics.progress_status(sid, "done")
            } else {
                diagnostics.progress_status(sid, "parsing")
            };
            discovered_items.extend(items);

            on_progress(IndexProgress {
                phase: "discovering".to_owned(),
                phase_progress: None,
                current_source: Some(sid.to_owned()),
                current_workspace: None,
                current_session_id: None,
                total_sessions: discovered_items.len(),
                processed_sessions: 0,
                entries_indexed: 0,
                elapsed_ms: started.elapsed().as_millis() as u64,
                per_source: per_source_meta.clone(),
                recent_item: Some(format!("[scan] {} · {} sessions", sid, scanned_len)),
            });
        }

        let discovered_count = discovered_items.len();
        let scoped = opts.workspace_filter.is_some()
            || opts.session_filter.is_some()
            || opts.sources.is_some();

        let mut seen: HashSet<String> = HashSet::with_capacity(discovered_items.len());
        let mut pending: Vec<&DiscoveredSession> = Vec::new();
        let mut skipped = 0u32;

        for item in &discovered_items {
            let key = write::session_key(item.source, &item.source_path);
            if !seen.insert(key.clone()) {
                skipped += 1;
                continue;
            }
            if item.size > 0
                && (item.size as u64) > max_file_bytes
                && matches!(item.payload, DiscoveredPayload::File(_))
            {
                let reason = format!(
                    "session log is {} bytes, over maxFileBytes ({})",
                    item.size, max_file_bytes
                );
                if let Some(diagnostics) = source_diagnostics.get_mut(item.source) {
                    diagnostics.record_processing_issue(&item.source_path, reason.clone());
                }
                complete.remove(item.source);
                failed.push(FailedSession {
                    path: item.source_path.clone(),
                    reason: truncate_reason(&format!("{}: {reason}", item.source)),
                });
                continue;
            }
            let existing = previous.and_then(|rows| rows.get(&key));
            let same_files = match scan::session_fingerprint(item) {
                Ok(Some(fp)) => {
                    let prefix = if item.source == "antigravity" {
                        antigravity::INDEX_PREFIX
                    } else {
                        ""
                    };
                    let digest = format!("{prefix}{:032x}", u128::from_be_bytes(fp.digest));
                    let matches = existing.and_then(|row| previous_fingerprints.get(&row.id))
                        == Some(&digest);
                    fingerprints.insert(key, digest);
                    matches
                }
                Ok(None) => true,
                Err(error) => {
                    complete.remove(item.source);
                    if let Some(diagnostics) = source_diagnostics.get_mut(item.source) {
                        diagnostics.record_processing_issue(&item.source_path, error.to_string());
                    }
                    failed.push(FailedSession {
                        path: item.source_path.clone(),
                        reason: truncate_reason(&format!("{}: {error}", item.source)),
                    });
                    continue;
                }
            };
            let unchanged = same_files
                && existing.is_some_and(|row| {
                    row.source == item.source && row.mtime == item.mtime && row.size == item.size
                });
            if unchanged && !force {
                if let Some(row) = existing
                    && scoped
                    && !in_scope(&opts, &row.workspace, &row.id)
                {
                    continue;
                }
                skipped += 1;
                continue;
            }
            pending.push(item);
        }

        let total_pending = pending.len();
        let processed_total = AtomicUsize::new(0);
        let entries_total = AtomicUsize::new(0);
        let per_source_processed: Vec<AtomicUsize> = (0..active_list.len())
            .map(|_| AtomicUsize::new(0))
            .collect();
        let per_source_entries: Vec<AtomicUsize> = (0..active_list.len())
            .map(|_| AtomicUsize::new(0))
            .collect();
        let emit_throttle = Mutex::new((Instant::now(), 0usize));

        let outcomes: Vec<std::result::Result<ParsedSession, String>> = self.pool.install(|| {
            pending
                .par_iter()
                .map(|item| {
                    let result = if let DiscoveredPayload::Preparsed(ref session) = item.payload {
                        Ok(session.clone())
                    } else {
                        let scanner = active_scanners.get(item.source).ok_or_else(|| {
                            format!("no scanner registered for source \"{}\"", item.source)
                        })?;
                        scanner.parse(item, &limits)
                    };

                    let entry_count = result.as_ref().map(|s| s.entries.len()).unwrap_or(0);
                    let processed_now = processed_total.fetch_add(1, Ordering::Relaxed) + 1;
                    let entries_now =
                        entries_total.fetch_add(entry_count, Ordering::Relaxed) + entry_count;
                    if let Some(&src_idx) = source_index_map.get(item.source) {
                        per_source_processed[src_idx].fetch_add(1, Ordering::Relaxed);
                        per_source_entries[src_idx].fetch_add(entry_count, Ordering::Relaxed);
                    }

                    let should_emit = if let Ok(mut state) = emit_throttle.lock() {
                        state.1 += 1;
                        if processed_now == 1
                            || processed_now == total_pending
                            || state.1 >= 4
                            || state.0.elapsed() >= Duration::from_millis(60)
                        {
                            state.0 = Instant::now();
                            state.1 = 0;
                            true
                        } else {
                            false
                        }
                    } else {
                        false
                    };

                    if should_emit {
                        let (ws_full, sid) = match &result {
                            Ok(s) => (
                                if s.cwd.is_empty() {
                                    item.workspace_fallback.as_str()
                                } else {
                                    s.cwd.as_str()
                                },
                                s.id.as_str(),
                            ),
                            Err(_) => (item.workspace_fallback.as_str(), item.id_fallback.as_str()),
                        };
                        let ws_short = workspace_short_label(ws_full);
                        let recent = format!("[{}] {} · {}", item.source, ws_short, sid);
                        let snapshot: Vec<SourceProgress> = per_source_meta
                            .iter()
                            .enumerate()
                            .map(|(i, base)| {
                                let proc_i = per_source_processed[i].load(Ordering::Relaxed);
                                let ent_i = per_source_entries[i].load(Ordering::Relaxed);
                                SourceProgress {
                                    source: base.source.clone(),
                                    discovered: base.discovered,
                                    processed: proc_i,
                                    entries: ent_i,
                                    status: base.status.clone(),
                                }
                            })
                            .collect();
                        on_progress(IndexProgress {
                            phase: "parsing".to_owned(),
                            phase_progress: None,
                            current_source: Some(item.source.to_owned()),
                            current_workspace: Some(ws_full.to_owned()),
                            current_session_id: Some(sid.to_owned()),
                            total_sessions: total_pending,
                            processed_sessions: processed_now,
                            entries_indexed: entries_now,
                            elapsed_ms: started.elapsed().as_millis() as u64,
                            per_source: snapshot,
                            recent_item: Some(recent),
                        });
                    }

                    result
                })
                .collect()
        });

        let mut candidates: Vec<write::IndexedSession> = Vec::new();
        let mut by_id: HashMap<String, usize> = HashMap::new();
        for (item, outcome) in pending.iter().zip(outcomes) {
            let mut session = match outcome {
                Ok(session) => session,
                Err(reason) => {
                    complete.remove(item.source);
                    if let Some(diagnostics) = source_diagnostics.get_mut(item.source) {
                        diagnostics.record_processing_issue(&item.source_path, reason.clone());
                    }
                    failed.push(FailedSession {
                        path: item.source_path.clone(),
                        reason: truncate_reason(&format!("{}: {reason}", item.source)),
                    });
                    continue;
                }
            };
            if session.cwd.is_empty() && !item.workspace_fallback.is_empty() {
                session.cwd = item.workspace_fallback.clone();
            }
            if scoped && !in_scope(&opts, &session.cwd, &session.id) {
                continue;
            }
            if !session.id.trim().is_empty()
                && let Some(diagnostics) = source_diagnostics.get_mut(item.source)
            {
                diagnostics.successful_sessions += 1;
            }
            match by_id.get(&session.id).copied() {
                Some(index) => {
                    if session.last_at >= candidates[index].session.last_at {
                        candidates[index] = write::IndexedSession {
                            session,
                            source: item.source,
                            source_path: item.source_path.clone(),
                            mtime: item.mtime,
                            size: item.size,
                        };
                    }
                    skipped += 1;
                }
                None => {
                    by_id.insert(session.id.clone(), candidates.len());
                    candidates.push(write::IndexedSession {
                        session,
                        source: item.source,
                        source_path: item.source_path.clone(),
                        mtime: item.mtime,
                        size: item.size,
                    });
                }
            }
        }

        let mut added = 0u32;
        let mut updated = 0u32;
        for candidate in &candidates {
            if previous.as_ref().is_some_and(|rows| {
                rows.contains_key(&write::session_key(
                    candidate.source,
                    &candidate.source_path,
                ))
            }) {
                updated += 1;
            } else {
                added += 1;
            }
        }

        let registered_sources: HashSet<&str> =
            self.scanners.iter().map(|s| s.source_id()).collect();
        let mut removed: Vec<String> = Vec::new();
        if let Some(rows) = previous {
            for (source_key, row) in rows {
                if write::is_live_source(&row.source_path) {
                    continue;
                }
                if !registered_sources.contains(row.source.as_str()) {
                    removed.push(row.id.clone());
                    continue;
                }
                if !complete.contains(row.source.as_str()) || seen.contains(source_key) {
                    continue;
                }
                if let Some(ref allow) = source_allowlist
                    && !allow.contains(row.source.as_str())
                {
                    continue;
                }
                if scoped && !in_scope(&opts, &row.workspace, &row.id) {
                    continue;
                }
                removed.push(row.id.clone());
            }
        }

        let final_per_source: Vec<SourceProgress> = per_source_meta
            .iter()
            .enumerate()
            .map(|(i, base)| SourceProgress {
                source: base.source.clone(),
                discovered: base.discovered,
                processed: per_source_processed[i].load(Ordering::Relaxed),
                entries: per_source_entries[i].load(Ordering::Relaxed),
                status: source_diagnostics.get(&base.source).map_or_else(
                    || "done".to_owned(),
                    |d| d.progress_status(&base.source, "done"),
                ),
            })
            .collect();
        let final_entries_parsed = entries_total.load(Ordering::Relaxed);
        if !ws_scoped {
            workspace_sources.extend(complete.iter().copied());
        }
        let incomplete = previous_state.as_ref().is_some_and(|snapshot| {
            snapshot.sessions.values().any(|row| {
                active_scanners.contains_key(row.source.as_str())
                    && !complete.contains(row.source.as_str())
            })
        });
        let legacy_upgrade = previous.is_none()
            && previous_state
                .as_ref()
                .is_some_and(|snapshot| snapshot.schema_version < SCHEMA_VERSION);
        if legacy_upgrade {
            let degraded: Vec<_> = source_diagnostics
                .iter()
                .filter(|(_, diagnostics)| diagnostics.is_degraded())
                .collect();
            if !degraded.is_empty() {
                let summary = degraded
                    .iter()
                    .map(|(source, diagnostics)| diagnostics.display(source))
                    .collect::<Vec<_>>()
                    .join(" | ");
                let mild_single_source = degraded.len() == 1
                    && degraded[0].1.health == ScanHealth::Partial
                    && degraded[0].1.successful_sessions > 0;
                if opts.force {
                    tracing::warn!(
                        sources = %summary,
                        "Explicit force=true permits destructive legacy SessionGraph migration"
                    );
                } else if mild_single_source {
                    tracing::warn!(
                        sources = %summary,
                        "Proceeding with legacy SessionGraph migration after a single partial source scan"
                    );
                } else {
                    let reason =
                        format!("incomplete source scan, retaining legacy index: {summary}");
                    on_progress(IndexProgress {
                        phase: "blocked".to_owned(),
                        phase_progress: None,
                        current_source: None,
                        current_workspace: None,
                        current_session_id: None,
                        total_sessions: total_pending,
                        processed_sessions: total_pending,
                        entries_indexed: final_entries_parsed,
                        elapsed_ms: started.elapsed().as_millis() as u64,
                        per_source: final_per_source,
                        recent_item: Some(truncate_reason(&reason)),
                    });
                    return Err(SessionGraphError::Io(reason));
                }
            } else if incomplete {
                return Err(SessionGraphError::Io(
                    "incomplete source scan, retaining legacy index: source health details unavailable"
                        .to_owned(),
                ));
            }
        }

        on_progress(IndexProgress {
            phase: "writing".to_owned(),
            phase_progress: Some(0),
            current_source: None,
            current_workspace: None,
            current_session_id: None,
            total_sessions: total_pending,
            processed_sessions: total_pending,
            entries_indexed: final_entries_parsed,
            elapsed_ms: started.elapsed().as_millis() as u64,
            per_source: final_per_source.clone(),
            recent_item: Some(format!(
                "[sqlite] committing {} sessions ({} entries)...",
                candidates.len(),
                final_entries_parsed
            )),
        });

        let preserve_existing = previous.is_some() && (incomplete || !failed.is_empty() || ws_scoped);

        let vault = if let Some(root) = vault_root {
            match write::VaultSnapshot::read(root) {
                Ok(snapshot) => snapshot,
                Err(reason) => {
                    tracing::warn!(%reason, "Incomplete Markdown vault scan, retaining SQLite notes");
                    failed.push(FailedSession {
                        path: root.to_string_lossy().into_owned(),
                        reason: truncate_reason(&format!("Incomplete vault scan: {reason}")),
                    });
                    None
                }
            }
        } else {
            None
        };
        let indexed_at = now_millis();
        let mut last_write_emit = Instant::now();
        let write_plan = write::WritePlan {
            index_path: &self.config.index_path,
            force,
            preserve_existing,
            sessions: &candidates,
            removed: &removed,
            workspaces: &discovered_workspaces,
            workspace_sources: &workspace_sources,
            discovered: discovered_count,
            failed: failed.len(),
            indexed_at,
        };
        let (summary, changed) = writer
            .write(
                &write_plan,
                &fingerprints,
                self.embedder.as_ref(),
                vault.as_ref(),
                None,
                |written, total, entries_written, item| {
                    let should_emit = written == 1
                        || written == total
                        || written % 64 == 0
                        || last_write_emit.elapsed() >= Duration::from_millis(90);
                    if !should_emit {
                        return;
                    }
                    last_write_emit = Instant::now();
                    let pct = ((written * 100) / total.max(1)).min(100) as u8;
                    let ws_short = workspace_short_label(&item.session.cwd);
                    on_progress(IndexProgress {
                        phase: "writing".to_owned(),
                        phase_progress: Some(pct),
                        current_source: Some(item.source.to_owned()),
                        current_workspace: Some(item.session.cwd.clone()),
                        current_session_id: Some(item.session.id.clone()),
                        total_sessions: total_pending,
                        processed_sessions: total_pending,
                        entries_indexed: final_entries_parsed,
                        elapsed_ms: started.elapsed().as_millis() as u64,
                        per_source: final_per_source.clone(),
                        recent_item: Some(format!(
                            "[sqlite] {} · {} ({}/{}, {} entries)",
                            item.source, ws_short, written, total, entries_written
                        )),
                    });
                },
            )
            .map_err(SessionGraphError::Io)?;

        drop(vault);
        drop(writer);

        if changed && let Ok(mut guard) = self.vec_cache.write() {
            *guard = None;
        }

        on_progress(IndexProgress {
            phase: "done".to_owned(),
            phase_progress: Some(100),
            current_source: None,
            current_workspace: None,
            current_session_id: None,
            total_sessions: total_pending,
            processed_sessions: total_pending,
            entries_indexed: usize::try_from(summary.entries).unwrap_or(final_entries_parsed),
            elapsed_ms: started.elapsed().as_millis() as u64,
            per_source: final_per_source,
            recent_item: None,
        });

        Ok(IndexReport {
            index_path: self.config.index_path.to_string_lossy().into_owned(),
            added,
            updated,
            skipped,
            removed: u32::try_from(removed.len()).unwrap_or(u32::MAX),
            discovered: u32::try_from(discovered_count).unwrap_or(u32::MAX),
            failed,
            entries: u32::try_from(summary.entries).unwrap_or(u32::MAX),
            sessions: u32::try_from(summary.sessions).unwrap_or(u32::MAX),
            workspaces: u32::try_from(summary.workspaces).unwrap_or(u32::MAX),
            bytes: summary.bytes.max(0) as u64,
            elapsed_ms: started.elapsed().as_millis() as u64,
        })
    }

    /// Execute any of the supported operations:
    /// `search` (default; delegates to `recall` when `mode="cards"`), `recall`, `session`, `event`,
    /// `trace`, `timeline`, `workspaces`, `status`, `touched`, `index`, `session_page`,
    /// `memory_index`, `memory_timeline`, `memory_details`, `memory_evidence`, `build_session_start_context`.
    pub fn query(&self, req: SessionGraphQuery) -> Result<serde_json::Value> {
        self.query_with_vault(req, self.config.vault_root().as_deref())
    }

    /// Use the same vault for a query's index operation as for direct indexing.
    pub fn query_with_vault(
        &self,
        req: SessionGraphQuery,
        vault_root: Option<&Path>,
    ) -> Result<serde_json::Value> {
        ensure_safe_index_path(
            &self.config.index_path,
            self.config.dsh_sessions_root.as_deref(),
        )?;

        let op = req
            .operation
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("search");

        if op == "index" {
            let report = self.index_with_vault(
                IndexRequest {
                    force: req.force.unwrap_or(false),
                    workspace_filter: req.workspace.clone(),
                    session_filter: req.session_id.clone(),
                    sources: req.source.clone().map(|s| vec![s]),
                },
                vault_root,
                |_| {},
            )?;
            let mut val = serde_json::to_value(&report)
                .map_err(|e| SessionGraphError::Io(format!("serialize index report: {e}")))?;
            if let Some(obj) = val.as_object_mut() {
                obj.insert(
                    "operation".to_owned(),
                    serde_json::Value::String("index".to_owned()),
                );
            }
            return Ok(val);
        }

        let _reader = write::reader_lock(self.index_path())?;
        query::run_query_with_context(
            &self.config.index_path,
            self.config.flock_db_path.as_deref(),
            &req,
            self.embedder.as_ref(),
            &self.scanners,
            Some(&self.vec_cache),
            vault_root,
        )
    }

    /// Execute hybrid BM25 (`digest_fts`) + quantized vector cosine RRF search over L1 digests.
    pub fn hybrid_search(&self, req: &SessionGraphQuery) -> Result<HybridDigestSearchResult> {
        ensure_safe_index_path(
            &self.config.index_path,
            self.config.dsh_sessions_root.as_deref(),
        )?;
        let _reader = write::reader_lock(self.index_path())?;
        let conn = query::open_index(&self.config.index_path)?;
        query::hybrid_search_digests_with_cache(
            &conn,
            &self.config.index_path,
            req,
            self.embedder.as_ref(),
            Some(&self.vec_cache),
        )
    }
}

fn effective_threads(requested: usize) -> usize {
    if requested == 0 {
        DEFAULT_NUM_THREADS
    } else {
        requested.clamp(1, 4)
    }
}

fn workspace_short_label(ws: &str) -> &str {
    Path::new(ws)
        .file_name()
        .and_then(|s| s.to_str())
        .filter(|s| !s.is_empty())
        .unwrap_or(ws)
}

fn in_scope(opts: &IndexRequest, workspace: &str, id: &str) -> bool {
    matches_workspace(opts.workspace_filter.as_deref(), workspace)
        && matches_session(opts.session_filter.as_deref(), id)
}

/// Whether a session's workspace matches an optional workspace filter.
pub fn matches_workspace(filter: Option<&str>, workspace: &str) -> bool {
    match filter {
        None => true,
        Some(value) => match value.strip_suffix('/').or_else(|| value.strip_suffix('\\')) {
            Some(exact) => workspace == exact,
            None => workspace == value || workspace.starts_with(value),
        },
    }
}

/// Whether a session id matches an optional id filter (full id or prefix).
pub fn matches_session(filter: Option<&str>, id: &str) -> bool {
    match filter {
        None => true,
        Some(value) => id == value || id.starts_with(value),
    }
}

fn truncate_reason(reason: &str) -> String {
    if reason.chars().count() <= MAX_REASON_CHARS {
        return reason.to_owned();
    }
    let truncated: String = reason.chars().take(MAX_REASON_CHARS - 1).collect();
    format!("{truncated}…")
}

fn now_millis() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_millis() as i64)
        .unwrap_or(0)
}

fn resolve_user_home(
    prefer_windows: bool,
    home: Option<OsString>,
    userprofile: Option<OsString>,
    homedrive: Option<OsString>,
    homepath: Option<OsString>,
) -> Option<PathBuf> {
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

    if prefer_windows {
        return userprofile
            .map(PathBuf::from)
            .or(drive_path)
            .or_else(|| home.map(PathBuf::from));
    }

    home.map(PathBuf::from)
        .or_else(|| userprofile.map(PathBuf::from))
        .or(drive_path)
}

pub(crate) fn default_user_home() -> Option<PathBuf> {
    resolve_user_home(
        cfg!(windows),
        std::env::var_os("HOME"),
        std::env::var_os("USERPROFILE"),
        std::env::var_os("HOMEDRIVE"),
        std::env::var_os("HOMEPATH"),
    )
}

fn default_dsh_home() -> PathBuf {
    if let Some(val) = std::env::var_os("DSH_HOME").filter(|v| !v.is_empty()) {
        return PathBuf::from(val);
    }
    default_user_home()
        .unwrap_or_else(|| PathBuf::from("."))
        .join(".dsh")
}

fn lexical_normalize_path(path: &Path) -> PathBuf {
    use std::path::Component;
    let mut out = PathBuf::new();
    for comp in path.components() {
        match comp {
            Component::CurDir => {}
            Component::ParentDir => {
                if !out.pop() {
                    out.push(comp.as_os_str());
                }
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}

fn canonicalize_best_effort(path: &Path) -> PathBuf {
    if let Ok(canon) = std::fs::canonicalize(path) {
        return canon;
    }
    let mut current = lexical_normalize_path(path);
    for _ in 0..8 {
        if let Ok(canon) = std::fs::canonicalize(&current) {
            return canon;
        }
        if let Ok(target) = std::fs::read_link(&current) {
            let resolved = if target.is_absolute() {
                target
            } else if let Some(parent) = current.parent() {
                parent.join(target)
            } else {
                target
            };
            current = lexical_normalize_path(&resolved);
            continue;
        }
        break;
    }
    let mut tail = Vec::new();
    let mut cur = current.as_path();
    while let Some(name) = cur.file_name() {
        tail.push(name.to_os_string());
        let Some(parent) = cur.parent() else {
            break;
        };
        if parent.as_os_str().is_empty() {
            break;
        }
        if let Ok(canon_parent) = std::fs::canonicalize(parent) {
            let mut out = canon_parent;
            for seg in tail.into_iter().rev() {
                out.push(seg);
            }
            return out;
        }
        cur = parent;
    }
    current
}

fn normalized_cmp_key(path: &Path, case_insensitive: bool) -> String {
    let norm = lexical_normalize_path(path);
    let mut s = norm.to_string_lossy().replace('\\', "/");
    while s.len() > 1 && s.ends_with('/') {
        s.pop();
    }
    if case_insensitive {
        s.to_ascii_lowercase()
    } else {
        s
    }
}

fn is_forbidden_dsh_index_path_impl(
    path: &Path,
    home_dir: Option<&Path>,
    dsh_home: &Path,
    case_insensitive: bool,
) -> bool {
    let candidate_lex = normalized_cmp_key(path, case_insensitive);
    let candidate_canon = normalized_cmp_key(&canonicalize_best_effort(path), case_insensitive);

    let mut dsh_roots = vec![dsh_home.to_path_buf()];
    if let Some(home) = home_dir {
        dsh_roots.push(home.join(".dsh"));
    }

    for root in dsh_roots {
        let sg_dir = root.join("sessiongraph");
        for file_name in [
            "index.db",
            "index.db-wal",
            "index.db-shm",
            "index.db-journal",
            "index.db.tmp",
        ] {
            let target = sg_dir.join(file_name);
            let target_lex = normalized_cmp_key(&target, case_insensitive);
            if candidate_lex == target_lex || candidate_canon == target_lex {
                return true;
            }
            let target_canon =
                normalized_cmp_key(&canonicalize_best_effort(&target), case_insensitive);
            if candidate_lex == target_canon || candidate_canon == target_canon {
                return true;
            }
        }
    }

    false
}

/// Hard Zero-Interference Redline check against explicit `(home_dir, dsh_home)` roots.
///
/// Strictly rejects `<dsh_home>/sessiongraph/index.db` and `<home_dir>/.dsh/sessiongraph/index.db`
/// (plus `-wal`, `-shm`, `-journal`, and `.tmp` sidecars).
pub fn is_forbidden_dsh_index_path_with_roots(
    path: &Path,
    home_dir: Option<&Path>,
    dsh_home: &Path,
) -> bool {
    is_forbidden_dsh_index_path_impl(
        path,
        home_dir,
        dsh_home,
        cfg!(any(windows, target_os = "macos")),
    )
}

/// Hard Zero-Interference Redline check using environment-derived `$DSH_HOME` and `$HOME/.dsh`.
pub fn is_forbidden_dsh_index_path(path: &Path) -> bool {
    is_forbidden_dsh_index_path_with_roots(
        path,
        default_user_home().as_deref(),
        &default_dsh_home(),
    )
}

pub(crate) fn ensure_safe_index_path(path: &Path, dsh_sessions_root: Option<&Path>) -> Result<()> {
    if path.as_os_str().is_empty() {
        return Err(SessionGraphError::InvalidRequest(
            "index_path is required".to_owned(),
        ));
    }
    let home = default_user_home();
    if is_forbidden_dsh_index_path_with_roots(path, home.as_deref(), &default_dsh_home()) {
        return Err(SessionGraphError::InvalidRequest(format!(
            "refusing to open or write DSH sessiongraph index `{}` (Zero-Interference redline: use $FLOCK_HOME/sessiongraph.db)",
            path.display()
        )));
    }
    if let Some(sessions_root) = dsh_sessions_root
        && sessions_root
            .file_name()
            .is_some_and(|name| name.eq_ignore_ascii_case("sessions"))
        && let Some(cfg_dsh_home) = sessions_root.parent()
        && is_forbidden_dsh_index_path_with_roots(path, home.as_deref(), cfg_dsh_home)
    {
        return Err(SessionGraphError::InvalidRequest(format!(
            "refusing to open or write DSH sessiongraph index `{}` (Zero-Interference redline: use $FLOCK_HOME/sessiongraph.db)",
            path.display()
        )));
    }
    Ok(())
}

fn default_gemini_home() -> PathBuf {
    if let Some(val) = std::env::var_os("GEMINI_HOME").filter(|v| !v.is_empty()) {
        return PathBuf::from(val);
    }
    default_user_home()
        .unwrap_or_else(|| PathBuf::from("."))
        .join(".gemini")
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::Path;

    use rusqlite::{Connection, OptionalExtension, params};
    use serde_json::{Value, json};
    use tempfile::TempDir;

    use super::*;

    #[test]
    fn isolated_config_has_no_implicit_memory_root() {
        let mut cfg = SessionGraphConfig::isolated("home/sessiongraph.db");
        cfg.flock_db_path = Some("home/flock.db".into());
        assert!(cfg.memory_root.is_none());
        assert!(cfg.vault_root().is_none());
    }

    #[test]
    fn database_move_keeps_index_and_memory_in_home() {
        let home = TempDir::new().unwrap();
        let disk = TempDir::new().unwrap();
        let config = home.path().join("database.json");
        let db = disk.path().join("flock.db");
        fs::write(&config, json!({
            "path": db,
            "defaultPath": home.path().join("flock.db"),
            "pendingPath": disk.path().join("pending/flock.db"),
        }).to_string()).unwrap();
        let cfg = SessionGraphConfig::for_flock_home(home.path());
        assert_eq!(cfg.flock_db_path, Some(db));
        assert_eq!(cfg.index_path, home.path().join("sessiongraph.db"));
        assert_eq!(cfg.vault_root(), Some(home.path().join("memory")));
        fs::write(config, "broken").unwrap();
        assert!(SessionGraphConfig::for_flock_home(home.path()).flock_db_path.is_none());
    }

    #[derive(Clone, Default)]
    struct MigrationWarnings(Arc<Mutex<Vec<String>>>);

    impl tracing::Subscriber for MigrationWarnings {
        fn enabled(&self, metadata: &tracing::Metadata<'_>) -> bool {
            *metadata.level() == tracing::Level::WARN
        }

        fn event(&self, event: &tracing::Event<'_>) {
            let mut fields = String::new();
            event.record(&mut |_: &tracing::field::Field, value: &dyn std::fmt::Debug| {
                fields.push_str(&format!("{value:?} "));
            });
            self.0.lock().unwrap().push(fields);
        }

        fn new_span(&self, _: &tracing::span::Attributes<'_>) -> tracing::span::Id {
            tracing::span::Id::from_u64(1)
        }

        fn record(&self, _: &tracing::span::Id, _: &tracing::span::Record<'_>) {}
        fn record_follows_from(&self, _: &tracing::span::Id, _: &tracing::span::Id) {}
        fn enter(&self, _: &tracing::span::Id) {}
        fn exit(&self, _: &tracing::span::Id) {}
    }

    struct OutcomeScanner {
        source: &'static str,
        outcome: ScanOutcome<DiscoveredSession>,
    }

    impl SessionSourceScanner for OutcomeScanner {
        fn source_id(&self) -> &'static str {
            self.source
        }

        fn scan(&self, _config: &SessionGraphConfig) -> Vec<DiscoveredSession> {
            self.outcome.items.clone()
        }

        fn scan_with_health(&self, _config: &SessionGraphConfig) -> ScanOutcome<DiscoveredSession> {
            self.outcome.clone()
        }

        fn parse(
            &self,
            _discovered: &DiscoveredSession,
            _limits: &ParseLimits,
        ) -> std::result::Result<ParsedSession, String> {
            Err("unreadable session transcript".to_owned())
        }
    }

    fn outcome_session(source: &'static str) -> DiscoveredSession {
        DiscoveredSession {
            source,
            source_path: format!("new/{source}/session"),
            session_dir: PathBuf::from("new"),
            file_path: PathBuf::from("new/session"),
            workspace_fallback: "/workspace".to_owned(),
            id_fallback: format!("session-{source}"),
            mtime: 10,
            size: 1,
            payload: DiscoveredPayload::Preparsed(ParsedSession {
                id: format!("session-{source}"),
                cwd: "/workspace".to_owned(),
                created_at: 10,
                last_at: 20,
                title: Some("health test".to_owned()),
                parent_session: None,
                origin: Some(source.to_owned()),
                agent_preset: None,
                turns: 1,
                entries: vec![ParsedEntry {
                    seq: 1,
                    time: 10,
                    turn: Some(1),
                    kind: "user",
                    text: "session graph health test".to_owned(),
                    clipped: false,
                }],
            }),
        }
    }

    fn issue(path: &str, health: ScanHealth, message: &str) -> ScanIssue {
        ScanIssue {
            path: PathBuf::from(path),
            health,
            message: message.to_owned(),
        }
    }

    fn add_v4_source_row(index_path: &Path, source: &str) {
        let conn = Connection::open(index_path).unwrap();
        conn.execute(
            "INSERT INTO session (id, source, workspace, title, created_at, last_at, turns, entries, source_path, source_mtime, source_size)
             VALUES (?1, ?2, '/workspace', 'legacy', 1, 2, 1, 1, ?3, 1, 1)",
            params![format!("legacy-{source}"), source, format!("old/{source}")],
        )
        .unwrap();
    }

    fn write_zstd_jsonl(path: &Path, records: &[Value]) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        let mut bytes = Vec::new();
        for rec in records {
            let line = format!("{rec}\n");
            bytes.extend_from_slice(&zstd::encode_all(line.as_bytes(), 3).unwrap());
        }
        fs::write(path, bytes).unwrap();
    }

    #[test]
    fn thread_pool_is_bounded_between_one_and_four() {
        let tmp = TempDir::new().unwrap();
        let mut cfg = SessionGraphConfig::isolated(tmp.path().join("sg.db"));
        cfg.num_threads = 0;
        assert_eq!(SessionGraphEngine::new(cfg.clone()).num_threads(), 2);

        cfg.num_threads = 16;
        assert_eq!(SessionGraphEngine::new(cfg.clone()).num_threads(), 4);

        cfg.num_threads = 1;
        assert_eq!(SessionGraphEngine::new(cfg).num_threads(), 1);
    }

    #[test]
    fn default_config_never_points_to_dsh_sessiongraph_index() {
        let cfg = SessionGraphConfig::default();
        let path_str = cfg.index_path.to_string_lossy();
        assert!(path_str.ends_with("sessiongraph.db"));
        assert!(!path_str.contains(".dsh/sessiongraph/index.db"));
    }

    #[test]
    fn runtime_guard_rejects_writing_or_opening_dsh_sessiongraph_index() {
        let tmp = TempDir::new().unwrap();
        let fake_home = tmp.path().join("home");
        let fake_dsh = tmp.path().join("custom-dsh");
        fs::create_dir_all(fake_dsh.join("sessions")).unwrap();

        // 1. Direct helper checks against explicit roots (index.db + -wal / -shm / traversal / symlink)
        for root in [fake_home.join(".dsh"), fake_dsh.clone()] {
            for name in [
                "index.db",
                "index.db-wal",
                "index.db-shm",
                "index.db-journal",
            ] {
                assert!(
                    is_forbidden_dsh_index_path_with_roots(
                        &root.join("sessiongraph").join(name),
                        Some(&fake_home),
                        &fake_dsh,
                    ),
                    "expected {} to be rejected",
                    root.join("sessiongraph").join(name).display()
                );
            }
        }
        assert!(is_forbidden_dsh_index_path_with_roots(
            &fake_dsh
                .join("sessions")
                .join("..")
                .join("sessiongraph")
                .join("index.db"),
            Some(&fake_home),
            &fake_dsh,
        ));
        assert!(is_forbidden_dsh_index_path_impl(
            &fake_dsh.join("SessionGraph").join("INDEX.DB"),
            Some(&fake_home),
            &fake_dsh,
            true,
        ));
        assert!(!is_forbidden_dsh_index_path_with_roots(
            &tmp.path().join("flock").join("sessiongraph.db"),
            Some(&fake_home),
            &fake_dsh,
        ));

        #[cfg(unix)]
        {
            fs::create_dir_all(fake_dsh.join("sessiongraph")).unwrap();
            let real_idx = fake_dsh.join("sessiongraph").join("index.db");
            let sneaky = tmp.path().join("sneaky-index.db");
            std::os::unix::fs::symlink(&real_idx, &sneaky).unwrap();
            assert!(is_forbidden_dsh_index_path_with_roots(
                &sneaky,
                Some(&fake_home),
                &fake_dsh,
            ));
        }

        // 2. SessionGraphEngine rejects indexing & querying into <dsh_home>/sessiongraph/index.db
        //    (and -wal / -shm) when dsh_sessions_root is configured under dsh_home.
        for name in ["index.db", "index.db-wal", "index.db-shm"] {
            let forbidden_path = fake_dsh.join("sessiongraph").join(name);
            let mut cfg = SessionGraphConfig::isolated(&forbidden_path);
            cfg.dsh_sessions_root = Some(fake_dsh.join("sessions"));
            let engine = SessionGraphEngine::new(cfg);

            let idx_err = engine.index(IndexRequest::default()).unwrap_err();
            assert_eq!(idx_err.code(), "SESSIONGRAPH_INVALID_REQUEST");
            assert!(
                idx_err.to_string().contains("Zero-Interference"),
                "unexpected error: {idx_err}"
            );
            assert!(
                !forbidden_path.exists(),
                "guard must abort before creating {}",
                forbidden_path.display()
            );

            let query_err = engine
                .query(SessionGraphQuery {
                    operation: Some("status".to_owned()),
                    ..Default::default()
                })
                .unwrap_err();
            assert_eq!(query_err.code(), "SESSIONGRAPH_INVALID_REQUEST");
        }

        // 3. SessionGraphEngine and write::write_index also reject env-derived $DSH_HOME/sessiongraph/index.db
        let env_forbidden = default_dsh_home().join("sessiongraph").join("index.db");
        let env_engine = SessionGraphEngine::new(SessionGraphConfig::isolated(&env_forbidden));
        let env_err = env_engine.index(IndexRequest::default()).unwrap_err();
        assert_eq!(env_err.code(), "SESSIONGRAPH_INVALID_REQUEST");

        let plan = write::WritePlan {
            index_path: &env_forbidden,
            force: false,
            preserve_existing: false,
            sessions: &[],
            removed: &[],
            workspaces: &[],
            workspace_sources: &[],
            discovered: 0,
            failed: 0,
            indexed_at: 0,
        };
        let write_err = write::write_index(&plan).unwrap_err();
        assert!(
            write_err.contains("Zero-Interference"),
            "unexpected write error: {write_err}"
        );
    }

    #[test]
    fn indexes_all_three_sources_and_supports_all_nine_operations() {
        let tmp = TempDir::new().unwrap();
        let root = tmp.path();

        // 1. DSH source (with lineage parent -> child + surfaceOp for trace/event)
        let dsh_root = root.join("dsh_sessions");
        let dsh_parent = dsh_root.join("ws-flock/sess-parent/session.v4.jsonl.zstd");
        write_zstd_jsonl(
            &dsh_parent,
            &[
                json!({"type":"session","version":4,"id":"sess-parent","createdAt":1000,"cwd":"/Users/dev/flock"}),
                json!({"type":"session/title","seq":1,"time":1010,"data":{"title":"广告投放优化"}}),
                json!({"type":"turn/start","seq":2,"time":1020,"data":{"turn":1}}),
                json!({"type":"user/message","seq":3,"time":1030,"surfaceOp":"append","sourceEventSeqs":[1],"data":{"turn":1,"source":{"kind":"user"},"content":[{"type":"text","text":"请帮我优化广告投放逻辑"}]}}),
                json!({"type":"tool/call","seq":4,"time":1040,"surfaceOp":"append","data":{"turn":1,"name":"edit_file","arguments":{"path":"/Users/dev/flock/src/ads.rs"}}}),
                json!({"type":"assistant/message","seq":5,"time":1050,"surfaceOp":{"op":"replace","startSeq":3,"endSeq":4},"data":{"turn":1,"message":{"content":[{"type":"text","text":"已更新 ads.rs 中的广告投放策略。"}]}}}),
            ],
        );
        let dsh_child = dsh_root.join("ws-flock/sess-child/session.v4.jsonl.zstd");
        write_zstd_jsonl(
            &dsh_child,
            &[
                json!({"type":"session","version":4,"id":"sess-child","parentSession":"sess-parent","createdAt":2000,"cwd":"/Users/dev/flock"}),
                json!({"type":"user/message","seq":1,"time":2010,"data":{"source":{"kind":"user"},"content":[{"type":"text","text":"子会话检查"}]}}),
            ],
        );

        // 2. Antigravity source
        let ag_root = root.join("gemini/antigravity/brain");
        let ag_log_dir = ag_root.join("ag-conv-1/.system_generated/logs");
        fs::create_dir_all(&ag_log_dir).unwrap();
        fs::write(
            ag_log_dir.join("transcript.jsonl"),
            [
                r#"{"step_index":0,"source":"SYSTEM","type":"SYSTEM_MESSAGE","created_at":"2026-12-03T11:00:00Z","content":"system"}"#,
                r#"{"step_index":1,"source":"USER_EXPLICIT","type":"USER_INPUT","created_at":"2026-12-03T11:00:01Z","cwd":"/Users/dev/flock","content":"<USER_REQUEST>\n分析 Antigravity 转录格式\n</USER_REQUEST>"}"#,
                r#"{"step_index":2,"source":"MODEL","type":"PLANNER_RESPONSE","created_at":"2026-12-03T11:00:02Z","thinking":"hidden","content":"已解析 Antigravity transcript。","tool_calls":[{"name":"read_file","args":{"Path":"/Users/dev/flock/Cargo.toml"}}]}"#,
            ]
            .join("\n"),
        )
        .unwrap();

        // 3. Flock rooms SQLite source
        let flock_db = root.join("flock.db");
        {
            let conn = Connection::open(&flock_db).unwrap();
            conn.execute_batch(
                "CREATE TABLE rooms (id TEXT PRIMARY KEY, title TEXT NOT NULL, created_at INTEGER NOT NULL, updated_at INTEGER NOT NULL);
                 CREATE TABLE messages (id TEXT PRIMARY KEY, room_id TEXT NOT NULL, from_peer TEXT NOT NULL, from_session TEXT, content TEXT NOT NULL, reply_to TEXT, hop_count INTEGER NOT NULL DEFAULT 0, attachments_json TEXT NOT NULL DEFAULT '[]', created_at INTEGER NOT NULL);
                 CREATE TABLE deliveries (id TEXT PRIMARY KEY, message_id TEXT NOT NULL, room_id TEXT NOT NULL, from_peer TEXT NOT NULL, target_peer TEXT NOT NULL, target_session TEXT, session_strategy_json TEXT NOT NULL, status TEXT NOT NULL, attempts INTEGER NOT NULL DEFAULT 0, last_error TEXT, debounce_until INTEGER, next_retry_at INTEGER, created_at INTEGER NOT NULL, updated_at INTEGER NOT NULL, delivered_at INTEGER);",
            )
            .unwrap();
            conn.execute(
                "INSERT INTO rooms (id, title, created_at, updated_at) VALUES (?1, ?2, ?3, ?4)",
                params!["room-alpha", "跨端协作讨论室", 3000i64, 3020i64],
            )
            .unwrap();
            conn.execute(
                "INSERT INTO messages (id, room_id, from_peer, from_session, content, created_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                params!["m1", "room-alpha", "human", Option::<&str>::None, "请同步广告投放方案", 3010i64],
            )
            .unwrap();
            conn.execute(
                "INSERT INTO messages (id, room_id, from_peer, from_session, content, created_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                params!["m2", "room-alpha", "antigravity", Some("sess-ag-002"), "收到，已同步到工作区", 3020i64],
            )
            .unwrap();
            conn.execute(
                "INSERT INTO deliveries (id, message_id, room_id, from_peer, target_peer, target_session, session_strategy_json, status, created_at, updated_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
                params!["d1", "m1", "room-alpha", "human", "dsh", Some("sess-dsh-linked"), r#"{"kind":"auto"}"#, "delivered", 3015i64, 3018i64],
            )
            .unwrap();
        }

        let index_path = root.join("sessiongraph.db");
        let cfg = SessionGraphConfig {
            index_path: index_path.clone(),
            dsh_sessions_root: Some(dsh_root),
            antigravity_root: Some(ag_root),
            flock_db_path: Some(flock_db),
            num_threads: 2,
            ..SessionGraphConfig::isolated(index_path.clone())
        };
        let engine = SessionGraphEngine::new(cfg);

        // Op 9: index (via query AND direct)
        let idx_res = engine
            .query(SessionGraphQuery {
                operation: Some("index".to_owned()),
                force: Some(true),
                ..Default::default()
            })
            .unwrap();
        assert_eq!(idx_res["operation"], "index");
        assert_eq!(idx_res["sessions"], 4);
        assert_eq!(idx_res["discovered"], 4);

        // Incremental run skips unchanged sessions across all 3 sources
        let inc = engine.index(IndexRequest::default()).unwrap();
        assert_eq!(inc.skipped, 4);
        assert_eq!(inc.added, 0);
        assert_eq!(inc.updated, 0);

        // Op 1: search (default operation when operation == None) with Chinese bigram query
        // Message body content is NOT duplicated into flock_rooms, so "广告投放" matches only DSH.
        let search_res = engine
            .query(SessionGraphQuery {
                operation: None,
                query: Some("广告投放".to_owned()),
                limit: Some(10),
                ..Default::default()
            })
            .unwrap();
        assert_eq!(search_res["operation"], "search");
        assert_eq!(search_res["total"], 1);
        assert_eq!(search_res["hits"][0]["source"], "dsh");

        // Participating session IDs ARE indexed as links in flock_rooms (both messages.from_session & deliveries.target_session)
        let link_hit_from = engine
            .query(SessionGraphQuery {
                operation: Some("search".to_owned()),
                query: Some("sess-ag-002".to_owned()),
                limit: Some(10),
                ..Default::default()
            })
            .unwrap();
        assert_eq!(link_hit_from["total"], 1);
        assert_eq!(link_hit_from["hits"][0]["source"], "flock_rooms");
        assert_eq!(link_hit_from["hits"][0]["sessionId"], "room-alpha");

        let link_hit_target = engine
            .query(SessionGraphQuery {
                operation: Some("search".to_owned()),
                query: Some("sess-dsh-linked".to_owned()),
                limit: Some(10),
                ..Default::default()
            })
            .unwrap();
        assert_eq!(link_hit_target["total"], 1);
        assert_eq!(link_hit_target["hits"][0]["source"], "flock_rooms");
        assert_eq!(link_hit_target["hits"][0]["sessionId"], "room-alpha");

        // Op 2: session (title + 2 session_link pointers, no duplicated message bodies)
        let sess_res = engine
            .query(SessionGraphQuery {
                operation: Some("session".to_owned()),
                session_id: Some("room-alpha".to_owned()),
                ..Default::default()
            })
            .unwrap();
        assert_eq!(sess_res["operation"], "session");
        assert_eq!(sess_res["session"]["source"], "flock_rooms");
        let room_entries = sess_res["entries"].as_array().unwrap();
        assert_eq!(room_entries.len(), 3);
        assert_eq!(room_entries[0]["kind"], "title");
        assert_eq!(room_entries[1]["kind"], "session_link");
        assert_eq!(room_entries[2]["kind"], "session_link");

        // Op 3: event (both DSH compressed log and flock_rooms)
        let ev_res = engine
            .query(SessionGraphQuery {
                operation: Some("event".to_owned()),
                session_id: Some("sess-parent".to_owned()),
                seq: Some(4),
                window_before: Some(1),
                window_after: Some(1),
                ..Default::default()
            })
            .unwrap();
        assert_eq!(ev_res["operation"], "event");
        assert_eq!(ev_res["event"]["type"], "tool/call");
        assert_eq!(ev_res["before"][0]["seq"], 3);
        assert_eq!(ev_res["after"][0]["seq"], 5);

        let room_ev = engine
            .query(SessionGraphQuery {
                operation: Some("event".to_owned()),
                session_id: Some("room-alpha".to_owned()),
                seq: Some(1),
                ..Default::default()
            })
            .unwrap();
        assert_eq!(room_ev["event"]["data"]["fromPeer"], "human");

        // Op 4: trace (session lineage & event replacement)
        let trace_sess = engine
            .query(SessionGraphQuery {
                operation: Some("trace".to_owned()),
                session_id: Some("sess-parent".to_owned()),
                ..Default::default()
            })
            .unwrap();
        assert_eq!(trace_sess["operation"], "trace");
        assert_eq!(trace_sess["kind"], "session");
        assert_eq!(trace_sess["descendants"].as_array().unwrap().len(), 1);

        let trace_ev = engine
            .query(SessionGraphQuery {
                operation: Some("trace".to_owned()),
                session_id: Some("sess-parent".to_owned()),
                seq: Some(3),
                ..Default::default()
            })
            .unwrap();
        assert_eq!(trace_ev["kind"], "event");
        assert_eq!(trace_ev["replacedBy"], json!([5]));

        // Op 5: timeline
        let tl_res = engine
            .query(SessionGraphQuery {
                operation: Some("timeline".to_owned()),
                limit: Some(10),
                ..Default::default()
            })
            .unwrap();
        assert_eq!(tl_res["operation"], "timeline");
        assert_eq!(tl_res["sessions"].as_array().unwrap().len(), 4);

        // Op 6: workspaces
        let ws_res = engine
            .query(SessionGraphQuery {
                operation: Some("workspaces".to_owned()),
                ..Default::default()
            })
            .unwrap();
        assert_eq!(ws_res["operation"], "workspaces");
        assert_eq!(ws_res["total"], 2);

        // Op 7: status
        let st_res = engine
            .query(SessionGraphQuery {
                operation: Some("status".to_owned()),
                ..Default::default()
            })
            .unwrap();
        assert_eq!(st_res["operation"], "status");
        assert_eq!(st_res["indexed"], true);
        assert_eq!(st_res["sessions"], 4);

        // Op 8: touched
        let touched_res = engine
            .query(SessionGraphQuery {
                operation: Some("touched".to_owned()),
                ..Default::default()
            })
            .unwrap();
        assert_eq!(touched_res["operation"], "touched");
        let touched_paths: HashSet<&str> = touched_res["files"]
            .as_array()
            .unwrap()
            .iter()
            .map(|f| f["path"].as_str().unwrap())
            .collect();
        assert!(touched_paths.contains("/Users/dev/flock/src/ads.rs"));
        assert!(touched_paths.contains("/Users/dev/flock/Cargo.toml"));

        // General hygiene: rows belonging to unregistered sources are pruned on incremental index.
        {
            let conn = Connection::open(&index_path).unwrap();
            conn.execute(
                "INSERT INTO session (id, source, source_path, workspace, title, created_at, last_at, parent_session, origin, agent_preset, turns, entries, source_mtime, source_size)
                 VALUES ('unreg-1', 'unregistered', '/nonexistent/unreg-1.jsonl', '/Users/dev/flock', 'Unregistered', 10, 20, NULL, NULL, NULL, 1, 0, 10, 10)",
                [],
            )
            .unwrap();
        }
        let pruned_unregistered = engine.index(IndexRequest::default()).unwrap();
        assert_eq!(pruned_unregistered.removed, 1);
        assert_eq!(pruned_unregistered.sessions, 4);
    }

    #[test]
    fn default_index_includes_registered_chatgpt_and_other_adapter_sources() {
        let dir = TempDir::new().unwrap();
        let index = dir.path().join("sg.db");
        let mut engine = SessionGraphEngine::new(SessionGraphConfig::isolated(&index));
        for source in ["chatgpt", "claude", "pi"] {
            engine.replace_scanner(Box::new(OutcomeScanner {
                source,
                outcome: ScanOutcome::from_parts(vec![outcome_session(source)], vec![], None),
            }));
        }
        engine.index(IndexRequest::default()).unwrap();
        let inputs = query::recent_learning_inputs(&index, "/workspace").unwrap();
        let mut sources: Vec<_> = inputs.iter().map(|turn| turn.source.as_str()).collect();
        sources.sort_unstable();
        assert_eq!(sources, ["chatgpt", "claude", "pi"]);
    }

    #[test]
    fn custom_scanner_trait_plugs_into_engine() {
        struct MockScanner;
        impl SessionSourceScanner for MockScanner {
            fn source_id(&self) -> &'static str {
                "mock"
            }
            fn scan(&self, _config: &SessionGraphConfig) -> Vec<DiscoveredSession> {
                let first = DiscoveredSession {
                    source: "mock",
                    source_path: "ws/s1".to_owned(),
                    session_dir: PathBuf::from("."),
                    file_path: PathBuf::from("."),
                    workspace_fallback: "/mock".to_owned(),
                    id_fallback: "mock-1".to_owned(),
                    mtime: 1,
                    size: 10,
                    payload: DiscoveredPayload::Preparsed(ParsedSession {
                        id: "mock-1".to_owned(),
                        cwd: "/mock".to_owned(),
                        created_at: 100,
                        last_at: 200,
                        title: Some("自定义扫描器".to_owned()),
                        parent_session: None,
                        origin: Some("mock".to_owned()),
                        agent_preset: None,
                        turns: 1,
                        entries: vec![ParsedEntry {
                            seq: 1,
                            time: 100,
                            turn: Some(1),
                            kind: "user",
                            text: "测试自定义 SessionSourceScanner".to_owned(),
                            clipped: false,
                        }],
                    }),
                };
                let mut alias = first.clone();
                alias.source_path = r"ws\s1".to_owned();
                if let DiscoveredPayload::Preparsed(ref mut session) = alias.payload {
                    session.id = "another-id".to_owned();
                }
                vec![first, alias]
            }
            fn parse(
                &self,
                _discovered: &DiscoveredSession,
                _limits: &ParseLimits,
            ) -> std::result::Result<ParsedSession, String> {
                unreachable!("preparsed")
            }
        }

        let tmp = TempDir::new().unwrap();
        let cfg = SessionGraphConfig::isolated(tmp.path().join("sg.db"));
        let engine = SessionGraphEngine::with_scanners(cfg, vec![Box::new(MockScanner)]);
        let report = engine
            .index(IndexRequest {
                sources: Some(vec!["mock".to_owned()]),
                ..Default::default()
            })
            .unwrap();
        assert_eq!((report.added, report.skipped, report.sessions), (1, 1, 1));

        let hits = engine
            .query(SessionGraphQuery {
                query: Some("自定义".to_owned()),
                ..Default::default()
            })
            .unwrap();
        assert_eq!(hits["total"], 1);
        assert_eq!(hits["hits"][0]["source"], "mock");
    }

    #[test]
    fn shrink_memory_executes_cleanly_on_sqlite_connection() {
        let conn = Connection::open_in_memory().unwrap();
        write::shrink_memory(&conn).expect("PRAGMA shrink_memory should succeed");
    }

    #[test]
    fn status_on_missing_index_reports_not_indexed() {
        let tmp = TempDir::new().unwrap();
        let cfg = SessionGraphConfig::isolated(tmp.path().join("missing.db"));
        let engine = SessionGraphEngine::new(cfg);
        let st = engine
            .query(SessionGraphQuery {
                operation: Some("status".to_owned()),
                ..Default::default()
            })
            .unwrap();
        assert_eq!(st["operation"], "status");
        assert_eq!(st["indexed"], false);
        assert_eq!(st["sessions"], 0);
    }

    #[test]
    fn flock_rooms_incremental_update_and_file_removal() {
        let tmp = TempDir::new().unwrap();
        let root = tmp.path();
        let flock_db = root.join("flock.db");
        {
            let conn = Connection::open(&flock_db).unwrap();
            conn.execute_batch(
                "CREATE TABLE rooms (id TEXT PRIMARY KEY, title TEXT NOT NULL, created_at INTEGER NOT NULL, updated_at INTEGER NOT NULL);
                 CREATE TABLE messages (id TEXT PRIMARY KEY, room_id TEXT NOT NULL, from_peer TEXT NOT NULL, from_session TEXT, content TEXT NOT NULL, reply_to TEXT, hop_count INTEGER NOT NULL DEFAULT 0, attachments_json TEXT NOT NULL DEFAULT '[]', created_at INTEGER NOT NULL);",
            )
            .unwrap();
            conn.execute(
                "INSERT INTO rooms (id, title, created_at, updated_at) VALUES ('r1', 'Room 1', 100, 100)",
                [],
            )
            .unwrap();
            conn.execute(
                "INSERT INTO messages (id, room_id, from_peer, content, created_at) VALUES ('m1', 'r1', 'human', '初始问题', 100)",
                [],
            )
            .unwrap();
        }

        let dsh_root = root.join("dsh");
        let dsh_file = dsh_root.join("ws/s1/session.v4.jsonl.zstd");
        write_zstd_jsonl(
            &dsh_file,
            &[
                json!({"type":"session","version":4,"id":"s1","createdAt":10,"cwd":"/ws"}),
                json!({"type":"user/message","seq":1,"time":10,"data":{"source":{"kind":"user"},"content":[{"type":"text","text":"初始问题"}]}}),
            ],
        );

        let index_path = root.join("sessiongraph.db");
        let mut cfg = SessionGraphConfig::isolated(index_path);
        cfg.dsh_sessions_root = Some(dsh_root);
        cfg.flock_db_path = Some(flock_db.clone());
        let engine = SessionGraphEngine::new(cfg);

        let r1 = engine.index(IndexRequest::default()).unwrap();
        assert_eq!(r1.added, 2);
        assert_eq!(r1.sessions, 2);

        // An exclusive lock must never look like an authoritative empty room table.
        let blocker = Connection::open(&flock_db).unwrap();
        blocker.execute_batch("BEGIN EXCLUSIVE").unwrap();
        for force in [false, true] {
            let blocked = engine
                .index(IndexRequest {
                    force,
                    ..Default::default()
                })
                .unwrap();
            assert_eq!((blocked.sessions, blocked.removed), (2, 0));
            assert!(
                blocked
                    .failed
                    .iter()
                    .any(|failure| failure.path == flock_db.to_string_lossy())
            );
        }
        blocker.execute_batch("ROLLBACK").unwrap();
        drop(blocker);

        // Append a new message with from_session to flock.db and delete the dsh file
        {
            let conn = Connection::open(&flock_db).unwrap();
            conn.execute(
                "INSERT INTO messages (id, room_id, from_peer, from_session, content, created_at) VALUES ('m2', 'r1', 'antigravity', 'sess-ag-inc-99', '增量更新成功', 200)",
                [],
            )
            .unwrap();
            conn.execute("UPDATE rooms SET updated_at = 200 WHERE id = 'r1'", [])
                .unwrap();
        }
        fs::remove_file(&dsh_file).unwrap();

        let r2 = engine.index(IndexRequest::default()).unwrap();
        assert_eq!(r2.updated, 1);
        assert_eq!(r2.removed, 1);
        assert_eq!(r2.sessions, 1);

        let link_hits = engine
            .query(SessionGraphQuery {
                query: Some("sess-ag-inc-99".to_owned()),
                ..Default::default()
            })
            .unwrap();
        assert_eq!(link_hits["total"], 1);
        assert_eq!(link_hits["hits"][0]["sessionId"], "r1");

        // Message body must NOT be duplicated into sessiongraph.db
        let body_hits = engine
            .query(SessionGraphQuery {
                query: Some("增量更新".to_owned()),
                ..Default::default()
            })
            .unwrap();
        assert_eq!(body_hits["total"], 0);
    }

    #[test]
    fn discover_reports_all_three_sources_without_creating_index() {
        let tmp = TempDir::new().unwrap();
        let root = tmp.path();

        let dsh_root = root.join("dsh");
        write_zstd_jsonl(
            &dsh_root.join("proj-a/s1/session.v4.jsonl.zstd"),
            &[json!({"type":"session","id":"s1","createdAt":10,"cwd":"/proj-a"})],
        );
        write_zstd_jsonl(
            &dsh_root.join("proj-b/s2/session.v4.jsonl.zstd"),
            &[json!({"type":"session","id":"s2","createdAt":20,"cwd":"/proj-b"})],
        );

        let ag_root = root.join("gemini/antigravity/brain");
        let ag_logs = ag_root.join("conv-1/.system_generated/logs");
        fs::create_dir_all(&ag_logs).unwrap();
        fs::write(
            ag_logs.join("transcript.jsonl"),
            r#"{"step_index":0,"source":"USER_EXPLICIT","type":"USER_INPUT","created_at":"2026-12-03T00:00:00Z","cwd":"/Users/dev/flock","content":"hi"}"#,
        )
        .unwrap();

        let index_path = root.join("sessiongraph.db");
        let cfg = SessionGraphConfig {
            index_path: index_path.clone(),
            dsh_sessions_root: Some(dsh_root),
            antigravity_root: Some(ag_root),
            flock_db_path: Some(root.join("missing-flock.db")),
            ..SessionGraphConfig::isolated(index_path.clone())
        };
        let engine = SessionGraphEngine::new(cfg);
        let infos = engine.discover();
        // Read-only discovery must never create the SQLite index file.
        assert!(!index_path.exists());
        assert_eq!(infos.len(), 3);

        let dsh = infos.iter().find(|i| i.source == "dsh").unwrap();
        assert_eq!(dsh.display_name, "DSH Desktop");
        assert!(dsh.available);
        assert_eq!(dsh.session_count, 2);
        assert!(dsh.total_bytes > 0);
        assert_eq!(dsh.workspaces_sample, vec!["proj-a", "proj-b"]);

        let agy = infos.iter().find(|i| i.source == "antigravity").unwrap();
        assert!(agy.available);
        assert_eq!(agy.session_count, 1);

        let rooms = infos.iter().find(|i| i.source == "flock_rooms").unwrap();
        assert!(!rooms.available);
        assert_eq!(rooms.session_count, 0);
    }

    #[test]
    fn index_with_progress_emits_phases_and_force_prunes_unchecked_sources() {
        let tmp = TempDir::new().unwrap();
        let root = tmp.path();

        let dsh_root = root.join("dsh");
        write_zstd_jsonl(
            &dsh_root.join("flock/sess-abc123/session.v4.jsonl.zstd"),
            &[
                json!({"type":"session","version":4,"id":"sess-abc123","createdAt":10,"cwd":"/Users/dev/flock"}),
                json!({"type":"user/message","seq":1,"time":20,"data":{"source":{"kind":"user"},"content":[{"type":"text","text":"进度回调测试"}]}}),
            ],
        );

        let ag_root = root.join("gemini/antigravity/brain");
        let ag_logs = ag_root.join("ag-prune-1/.system_generated/logs");
        fs::create_dir_all(&ag_logs).unwrap();
        fs::write(
            ag_logs.join("transcript.jsonl"),
            r#"{"step_index":0,"source":"USER_EXPLICIT","type":"USER_INPUT","created_at":"2026-12-03T00:00:00Z","cwd":"/Users/dev/proj","content":"antigravity_prune_marker"}"#,
        )
        .unwrap();

        let index_path = root.join("sessiongraph.db");
        let cfg = SessionGraphConfig {
            index_path: index_path.clone(),
            dsh_sessions_root: Some(dsh_root),
            antigravity_root: Some(ag_root),
            ..SessionGraphConfig::isolated(&index_path)
        };
        let engine = SessionGraphEngine::new(cfg);

        let events: std::sync::Arc<Mutex<Vec<IndexProgress>>> =
            std::sync::Arc::new(Mutex::new(Vec::new()));
        let events_clone = std::sync::Arc::clone(&events);
        let report = engine
            .index_with_progress(IndexRequest::default(), move |p| {
                events_clone.lock().unwrap().push(p);
            })
            .unwrap();
        assert_eq!(report.sessions, 2);

        let recorded = events.lock().unwrap();
        let phases: Vec<&str> = recorded.iter().map(|e| e.phase.as_str()).collect();
        assert!(phases.contains(&"discovering"));
        assert!(phases.contains(&"parsing"));
        assert!(phases.contains(&"writing"));
        assert_eq!(phases.last().copied(), Some("done"));
        assert!(
            recorded
                .iter()
                .any(|e| e.recent_item.as_deref() == Some("[dsh] flock · sess-abc123"))
        );
        assert!(recorded.iter().any(|e| {
            e.phase == "writing"
                && e.phase_progress.is_some()
                && e.recent_item
                    .as_deref()
                    .is_some_and(|line| line.starts_with("[sqlite] "))
        }));

        // A companion transcript can appear or disappear while the primary remains unchanged.
        let full = ag_logs.join("transcript_full.jsonl");
        fs::copy(ag_logs.join("transcript.jsonl"), &full).unwrap();
        assert_eq!(engine.index(IndexRequest::default()).unwrap().updated, 1);
        assert_eq!(engine.index(IndexRequest::default()).unwrap().skipped, 2);
        fs::remove_file(full).unwrap();
        assert_eq!(engine.index(IndexRequest::default()).unwrap().updated, 1);

        // A source-scoped force rebuild must preserve unchecked sources and live rows.
        {
            let conn = Connection::open(&index_path).unwrap();
            conn.execute(
                "INSERT INTO session
                   (id, source, workspace, title, created_at, last_at, turns, entries,
                    source_path, source_mtime, source_size)
                 VALUES ('live-session', 'dsh', '/live', 'live session', 1, 2, 1, 1,
                         'live://live-session', 1, 1)",
                [],
            )
            .unwrap();
            conn.execute(
                "INSERT INTO entry (session_id, seq, time, turn, kind, text)
                 VALUES ('live-session', 1, 1, 1, 'user', 'live row')",
                [],
            )
            .unwrap();
        }

        let scoped = engine
            .index_with_progress(
                IndexRequest {
                    force: true,
                    sources: Some(vec!["dsh".to_owned()]),
                    ..Default::default()
                },
                |_| {},
            )
            .unwrap();
        assert_eq!(scoped.sessions, 3);

        let ag_hits = engine
            .query(SessionGraphQuery {
                query: Some("antigravity_prune_marker".to_owned()),
                ..Default::default()
            })
            .unwrap();
        assert_eq!(ag_hits["total"], 1);

        let live = engine
            .query(SessionGraphQuery {
                operation: Some("session".to_owned()),
                session_id: Some("live-session".to_owned()),
                ..Default::default()
            })
            .unwrap();
        assert_eq!(live["entries"][0]["text"], "live row");

        // An unscoped force rebuild also retains synthetic live sessions.
        engine
            .index_with_progress(
                IndexRequest {
                    force: true,
                    ..Default::default()
                },
                |_| {},
            )
            .unwrap();
        let live_after_full_rebuild = engine
            .query(SessionGraphQuery {
                operation: Some("session".to_owned()),
                session_id: Some("live-session".to_owned()),
                ..Default::default()
            })
            .unwrap();
        assert_eq!(live_after_full_rebuild["entries"][0]["text"], "live row");
    }

    #[test]
    fn matches_workspace_handles_unix_and_windows_trailing_separators() {
        assert!(matches_workspace(
            Some(r"C:\Users\dev\proj\"),
            r"C:\Users\dev\proj"
        ));
        assert!(!matches_workspace(
            Some(r"C:\Users\dev\proj\"),
            r"C:\Users\dev\proj\sub"
        ));
        assert!(matches_workspace(
            Some(r"C:\Users\dev\proj"),
            r"C:\Users\dev\proj\sub"
        ));
        assert!(matches_workspace(
            Some("/Users/dev/proj/"),
            "/Users/dev/proj"
        ));
    }

    #[test]
    fn resolve_user_home_respects_platform_precedence() {
        assert_eq!(
            resolve_user_home(
                true,
                Some(OsString::from("/c/msys")),
                Some(OsString::from(r"C:\Users\win")),
                None,
                None,
            ),
            Some(PathBuf::from(r"C:\Users\win"))
        );
        assert_eq!(
            resolve_user_home(
                true,
                Some(OsString::from("/c/msys")),
                Some(OsString::from("")),
                Some(OsString::from("C:")),
                Some(OsString::from(r"\Users\win")),
            ),
            Some(PathBuf::from(r"C:\Users\win"))
        );
        assert_eq!(
            resolve_user_home(
                false,
                Some(OsString::from("/Users/mac")),
                Some(OsString::from("/ignored")),
                None,
                None,
            ),
            Some(PathBuf::from("/Users/mac"))
        );
    }

    #[test]
    fn flock_rooms_resolves_workspace_from_sessions_and_deliveries_with_fallback() {
        let tmp = TempDir::new().unwrap();
        let root = tmp.path();
        let flock_db = root.join("flock.db");
        {
            let conn = Connection::open(&flock_db).unwrap();
            conn.execute_batch(
                "CREATE TABLE sessions (peer_id TEXT NOT NULL, session_id TEXT NOT NULL, title TEXT, workspace_path TEXT, run_state TEXT NOT NULL, updated_at INTEGER NOT NULL, summary TEXT, PRIMARY KEY (peer_id, session_id));
                 CREATE TABLE rooms (id TEXT PRIMARY KEY, title TEXT NOT NULL, created_at INTEGER NOT NULL, updated_at INTEGER NOT NULL);
                 CREATE TABLE messages (id TEXT PRIMARY KEY, room_id TEXT NOT NULL, from_peer TEXT NOT NULL, from_session TEXT, content TEXT NOT NULL, reply_to TEXT, hop_count INTEGER NOT NULL DEFAULT 0, attachments_json TEXT NOT NULL DEFAULT '[]', created_at INTEGER NOT NULL);
                 CREATE TABLE deliveries (id TEXT PRIMARY KEY, message_id TEXT NOT NULL, room_id TEXT NOT NULL, from_peer TEXT NOT NULL, target_peer TEXT NOT NULL, target_session TEXT, session_strategy_json TEXT NOT NULL, status TEXT NOT NULL, attempts INTEGER NOT NULL DEFAULT 0, last_error TEXT, debounce_until INTEGER, next_retry_at INTEGER, created_at INTEGER NOT NULL, updated_at INTEGER NOT NULL, delivered_at INTEGER);",
            )
            .unwrap();
            conn.execute(
                "INSERT INTO sessions (peer_id, session_id, workspace_path, run_state, updated_at) VALUES ('antigravity', 'sess-ag-ws', '/Users/admin/www/flock', 'idle', 500)",
                [],
            )
            .unwrap();
            // Room 1: resolves workspace from participating session
            conn.execute(
                "INSERT INTO rooms (id, title, created_at, updated_at) VALUES ('room-ws', 'Workspace Room', 100, 200)",
                [],
            )
            .unwrap();
            conn.execute(
                "INSERT INTO messages (id, room_id, from_peer, from_session, content, created_at) VALUES ('m1', 'room-ws', 'antigravity', 'sess-ag-ws', 'Always use yarn', 200),
                ('h1', 'room-ws', 'human', NULL, '默认用 pnpm', 201),
                ('a1', 'room-ws', 'chatgpt', NULL, 'Always use npm', 202),
                ('h2', 'room-ws', 'human', NULL, 'ok', 203)",
                [],
            )
            .unwrap();
            // Room 2: resolves workspace from New { cwd } delivery strategy
            conn.execute(
                "INSERT INTO rooms (id, title, created_at, updated_at) VALUES ('room-deliv', 'New Cwd Room', 300, 400)",
                [],
            )
            .unwrap();
            conn.execute(
                "INSERT INTO messages (id, room_id, from_peer, content, created_at) VALUES ('m2', 'room-deliv', 'human', 'start', 400)",
                [],
            )
            .unwrap();
            conn.execute(
                "INSERT INTO deliveries (id, message_id, room_id, from_peer, target_peer, session_strategy_json, status, created_at, updated_at) VALUES ('d2', 'm2', 'room-deliv', 'human', 'dsh', '{\"kind\":\"new\",\"cwd\":\"/Users/admin/www/other\"}', 'queued', 400, 400)",
                [],
            )
            .unwrap();
            // Room 3: no workspace metadata -> falls back to "flock"
            conn.execute(
                "INSERT INTO rooms (id, title, created_at, updated_at) VALUES ('room-fallback', 'Fallback Room', 500, 600)",
                [],
            )
            .unwrap();
            conn.execute(
                "INSERT INTO messages (id, room_id, from_peer, content, created_at) VALUES ('m3', 'room-fallback', 'human', 'hello', 600)",
                [],
            )
            .unwrap();
        }

        let mut cfg = SessionGraphConfig::isolated(root.join("sg.db"));
        cfg.flock_db_path = Some(flock_db);
        let engine = SessionGraphEngine::new(cfg);
        let report = engine
            .index(IndexRequest {
                sources: Some(vec!["flock_rooms".to_owned()]),
                ..Default::default()
            })
            .unwrap();
        assert_eq!(report.sessions, 3);

        let ws_search = engine
            .query(SessionGraphQuery {
                operation: Some("search".to_owned()),
                query: Some("Workspace".to_owned()),
                workspace: Some("/Users/admin/www/flock".to_owned()),
                source: Some("flock_rooms".to_owned()),
                ..Default::default()
            })
            .unwrap();
        assert_eq!(ws_search["total"], 1);
        assert_eq!(ws_search["hits"][0]["sessionId"], "room-ws");
        assert_eq!(ws_search["hits"][0]["workspace"], "/Users/admin/www/flock");
        let inputs =
            query::recent_learning_inputs(&root.join("sg.db"), "/Users/admin/www/flock").unwrap();
        assert_eq!(inputs.len(), 1);
        assert_eq!(inputs[0].text, "默认用 pnpm");
        assert_eq!(inputs[0].source, "flock_rooms");
        assert_eq!(inputs[0].session_id, "room-ws");
        assert_eq!(inputs[0].seq, 2);
        assert_eq!(inputs[0].next_user_seq, Some(4));

        let deliv_sess = engine
            .query(SessionGraphQuery {
                operation: Some("session".to_owned()),
                session_id: Some("room-deliv".to_owned()),
                ..Default::default()
            })
            .unwrap();
        assert_eq!(deliv_sess["session"]["workspace"], "/Users/admin/www/other");

        let fb_sess = engine
            .query(SessionGraphQuery {
                operation: Some("session".to_owned()),
                session_id: Some("room-fallback".to_owned()),
                ..Default::default()
            })
            .unwrap();
        assert_eq!(fb_sess["session"]["workspace"], "flock");
    }

    #[test]
    fn indexes_registered_workspaces_and_filters_by_source_and_scratch() {
        let tmp = TempDir::new().unwrap();
        let root = tmp.path();

        // Register an Antigravity project with NO sessions yet, plus a real session & scratch session.
        let gemini = root.join(".gemini");
        let projects = gemini.join("config").join("projects");
        fs::create_dir_all(&projects).unwrap();
        fs::write(
            projects.join("proj-1.json"),
            serde_json::json!({
                "id": "proj-1",
                "name": "flock-app",
                "projectResources": {
                    "resources": [{"folderUri": "file:///Users/dev/flock-app"}]
                }
            })
            .to_string(),
        )
        .unwrap();

        let brain = gemini.join("antigravity").join("brain");
        let scratch_log = brain.join("conv-scratch/.system_generated/logs/transcript.jsonl");
        fs::create_dir_all(scratch_log.parent().unwrap()).unwrap();
        fs::write(
            &scratch_log,
            serde_json::json!({"type":"user","timestamp":"2026-01-01T00:00:00Z","content":"hi"})
                .to_string(),
        )
        .unwrap();

        let dsh_root = root.join("dsh_sessions");
        write_zstd_jsonl(
            &dsh_root.join("ws-other/sess-1/session.v4.jsonl.zstd"),
            &[
                json!({"type":"session","version":4,"id":"sess-1","createdAt":1000,"cwd":"/Users/dev/other-proj"}),
                json!({"type":"user","seq":1,"time":1010,"content":"hello"}),
            ],
        );

        let index_path = root.join("sessiongraph.db");
        let mut cfg = SessionGraphConfig::isolated(&index_path);
        cfg.antigravity_root = Some(brain);
        cfg.dsh_sessions_root = Some(dsh_root);
        let engine = SessionGraphEngine::new(cfg);
        engine
            .index(IndexRequest {
                force: true,
                ..Default::default()
            })
            .unwrap();

        // Rediscovering the same registered workspace is not an index change.
        let stamp = || {
            let db = Connection::open(&index_path).unwrap();
            write::read_meta_value(&db, write::META_INDEXED_AT).unwrap()
        };
        let initial = stamp();
        let report = engine.index(IndexRequest::default()).unwrap();
        assert_eq!((report.added, report.updated, report.removed), (0, 0, 0));
        assert_eq!(stamp(), initial);

        // 1. All workspaces exclude Antigravity scratch & sentinel "antigravity".
        let all = engine
            .query(SessionGraphQuery {
                operation: Some("workspaces".to_owned()),
                ..Default::default()
            })
            .unwrap();
        let ws_list = all["workspaces"].as_array().unwrap();
        let paths: Vec<&str> = ws_list
            .iter()
            .filter_map(|w| w["workspace"].as_str())
            .collect();
        assert!(paths.contains(&"/Users/dev/flock-app"));
        assert!(paths.contains(&"/Users/dev/other-proj"));
        assert!(
            !paths
                .iter()
                .any(|p| p.contains("scratch") || *p == "antigravity")
        );

        // 2. Source filter returns only antigravity registered workspace with metadata.
        let agy_only = engine
            .query(SessionGraphQuery {
                operation: Some("workspaces".to_owned()),
                source: Some("antigravity".to_owned()),
                ..Default::default()
            })
            .unwrap();
        assert_eq!(agy_only["total"], 1);
        let first = &agy_only["workspaces"][0];
        assert_eq!(first["workspace"], "/Users/dev/flock-app");
        assert_eq!(first["name"], "flock-app");
        assert_eq!(first["registered"], true);
        assert_eq!(first["sessions"], 0);
        assert_eq!(first["sources"], json!(["antigravity"]));

        // 3. Workspace substring filter matches project name or path.
        let filtered = engine
            .query(SessionGraphQuery {
                operation: Some("workspaces".to_owned()),
                workspace: Some("other-proj".to_owned()),
                ..Default::default()
            })
            .unwrap();
        assert_eq!(filtered["total"], 1);
        assert_eq!(
            filtered["workspaces"][0]["workspace"],
            "/Users/dev/other-proj"
        );
        fs::remove_file(projects.join("proj-1.json")).unwrap();
        engine.index(IndexRequest::default()).unwrap();
        assert_ne!(stamp(), initial);
        let db = Connection::open(&index_path).unwrap();
        let registered: i64 = db
            .query_row(
                "SELECT count(*) FROM workspace_registry WHERE workspace = '/Users/dev/flock-app'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(registered, 0);
    }

    #[test]
    fn invalid_source_is_rejected_before_discovery_or_force_publish() {
        let tmp = TempDir::new().unwrap();
        let path = tmp.path().join("sg.db");
        let engine = SessionGraphEngine::new(SessionGraphConfig::isolated(&path));
        for sources in [
            vec![],
            vec!["".to_owned()],
            vec![" dsh".to_owned()],
            vec!["dsh".to_owned(), "unknown".to_owned()],
        ] {
            let error = engine
                .index_with_progress(
                    IndexRequest {
                        force: true,
                        sources: Some(sources),
                        ..Default::default()
                    },
                    |_| panic!("must reject invalid sources before discovery"),
                )
                .unwrap_err();
            assert_eq!(error.code(), "SESSIONGRAPH_INVALID_REQUEST");
            assert!(!path.exists());
        }
        create_v4_db(&path, "survivor", "dsh", "/ws", "ws/s1", 1, 1);
        let before = fs::read(&path).unwrap();
        for force in [false, true] {
            let error = engine
                .query(SessionGraphQuery {
                    operation: Some("index".to_owned()),
                    source: Some("unknown".to_owned()),
                    force: Some(force),
                    ..Default::default()
                })
                .unwrap_err();
            assert_eq!(error.code(), "SESSIONGRAPH_INVALID_REQUEST");
            assert_eq!(fs::read(&path).unwrap(), before);
        }
    }

    #[test]
    fn mixed_separators_skip_and_update_one_session_without_removal() {
        let tmp = TempDir::new().unwrap();
        let path = tmp.path().join("sg.db");
        let root = tmp.path().join("dsh");
        let log = root.join("ws/s1/session.v4.jsonl.zstd");
        let header = json!({"type":"session","version":4,"id":"s1","createdAt":1,"cwd":"/ws"});
        write_zstd_jsonl(&log, std::slice::from_ref(&header));
        let mut config = SessionGraphConfig::isolated(&path);
        config.dsh_sessions_root = Some(root);
        let engine = SessionGraphEngine::new(config);
        assert_eq!(engine.index(IndexRequest::default()).unwrap().added, 1);
        let key = normalize_source_key(&log.to_string_lossy());
        {
            let db = Connection::open(&path).unwrap();
            let display = if cfg!(windows) {
                key.clone()
            } else {
                key.replace('/', "\\")
            };
            db.execute("UPDATE session SET source_path = ?1", [display])
                .unwrap();
        }
        let report = engine.index(IndexRequest::default()).unwrap();
        assert_eq!((report.skipped, report.removed, report.sessions), (1, 0, 1));
        write_zstd_jsonl(
            &log,
            &[
                header,
                json!({"type":"user/message","seq":1,"time":2,
            "data":{"source":{"kind":"user"},"content":[{"type":"text","text":"changed"}]}}),
            ],
        );
        let changed = engine.index(IndexRequest::default()).unwrap();
        assert_eq!(
            (
                changed.updated,
                changed.added,
                changed.removed,
                changed.sessions
            ),
            (1, 0, 0, 1)
        );
        assert_eq!(
            write::read_index_state_result(&path).unwrap().sessions[&key].id,
            "s1"
        );
    }

    fn create_v4_db(
        index_path: &Path,
        session_id: &str,
        source: &str,
        workspace: &str,
        source_path: &str,
        mtime: i64,
        size: i64,
    ) {
        let conn = Connection::open(index_path).unwrap();
        conn.execute_batch(
            "CREATE TABLE meta (key TEXT PRIMARY KEY, value TEXT NOT NULL);
             CREATE TABLE session (
               id TEXT PRIMARY KEY,
               source TEXT NOT NULL,
               workspace TEXT NOT NULL,
               title TEXT,
               created_at INTEGER NOT NULL,
               last_at INTEGER NOT NULL,
               parent_session TEXT,
               origin TEXT,
               agent_preset TEXT,
               turns INTEGER NOT NULL DEFAULT 0,
               entries INTEGER NOT NULL DEFAULT 0,
               source_path TEXT NOT NULL,
               source_mtime INTEGER NOT NULL,
               source_size INTEGER NOT NULL
             );
             CREATE TABLE entry (
               id INTEGER PRIMARY KEY,
               session_id TEXT NOT NULL,
               seq INTEGER NOT NULL,
               time INTEGER NOT NULL,
               turn INTEGER,
               kind TEXT NOT NULL,
               text TEXT NOT NULL,
               clipped INTEGER NOT NULL DEFAULT 0
             );
             CREATE INDEX idx_entry_session ON entry (session_id, seq);
             CREATE INDEX idx_session_last ON session (last_at DESC);
             CREATE INDEX idx_session_workspace ON session (workspace, last_at DESC);
             CREATE TABLE workspace_registry (
               source TEXT NOT NULL,
               workspace TEXT NOT NULL,
               name TEXT,
               updated_at INTEGER NOT NULL DEFAULT 0,
               PRIMARY KEY (source, workspace)
             );
             CREATE INDEX idx_workspace_registry_ws ON workspace_registry (workspace);
             CREATE VIRTUAL TABLE entry_fts USING fts5(
               tokens,
               content = '',
               contentless_delete = 1,
               tokenize = 'unicode61 remove_diacritics 0'
             );",
        )
        .unwrap();
        conn.execute(
            "INSERT INTO meta (key, value) VALUES ('schema_version', '4'), ('indexed_at', '1000')",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO session (id, source, workspace, title, created_at, last_at, turns, entries, source_path, source_mtime, source_size)
             VALUES (?1, ?2, ?3, 'v4 legacy session', 100, 200, 1, 1, ?4, ?5, ?6)",
            params![session_id, source, workspace, source_path, mtime, size],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO entry (id, session_id, seq, time, turn, kind, text, clipped)
             VALUES (1, ?1, 1, 150, 1, 'user', 'v4 历史内容检索测试', 0)",
            params![session_id],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO entry_fts (rowid, tokens) VALUES (1, ?1)",
            params![tokenize::joined("v4 历史内容检索测试")],
        )
        .unwrap();
    }

    #[test]
    fn v4_migration_explicit_force_allows_multiple_degraded_sources_and_warns() {
        let tmp = TempDir::new().unwrap();
        let index_path = tmp.path().join("sessiongraph.db");
        create_v4_db(
            &index_path,
            "legacy-mock",
            "mock",
            "/workspace",
            "old/mock",
            1,
            1,
        );
        add_v4_source_row(&index_path, "locked");
        let locked = OutcomeScanner {
            source: "locked",
            outcome: ScanOutcome::from_parts(
                Vec::new(),
                vec![issue("/locked", ScanHealth::PermissionDenied, "directory denied")],
                Some(PathBuf::from("/locked")),
            ),
        };
        let item = outcome_session("mock");
        let scanner = OutcomeScanner {
            source: "mock",
            outcome: ScanOutcome::from_parts(
                vec![item],
                vec![issue(
                    "/scan/mock/locked",
                    ScanHealth::SharingViolation,
                    "scan lock",
                )],
                Some(PathBuf::from("/scan/mock")),
            ),
        };
        let engine = SessionGraphEngine::with_scanners(
            SessionGraphConfig::isolated(&index_path),
            vec![Box::new(scanner), Box::new(locked)],
        );
        let blocked = engine.index(IndexRequest::default()).unwrap_err().to_string();
        assert!(blocked.contains("mock (Partial)"), "{blocked}");
        assert!(blocked.contains("locked (PermissionDenied)"), "{blocked}");
        let warnings = MigrationWarnings::default();
        let _guard = tracing::subscriber::set_default(warnings.clone());
        let progress = Mutex::new(Vec::new());
        let report = engine
            .index_with_progress(
                IndexRequest {
                    force: true,
                    ..Default::default()
                },
                |update| progress.lock().unwrap().push(update),
            )
            .unwrap();

        assert_eq!(report.sessions, 1);
        assert_eq!(
            write::read_schema_version(&Connection::open(index_path).unwrap()),
            Some(7)
        );
        let progress = progress.into_inner().unwrap();
        let final_progress = progress.last().unwrap();
        assert_eq!(final_progress.phase, "done");
        assert!(
            final_progress.per_source[0]
                .status
                .contains("degraded(Partial)")
        );
        assert!(final_progress.per_source[0].status.contains("scan lock"));
        assert!(final_progress.per_source[1].status.contains("degraded(PermissionDenied)"));
        assert!(warnings.0.lock().unwrap().iter().any(|msg| {
            msg.contains("force=true") && msg.contains("scan lock") && msg.contains("directory denied")
        }));
    }

    #[test]
    fn v4_migration_allows_single_partial_source_with_successful_parse() {
        let tmp = TempDir::new().unwrap();
        let index_path = tmp.path().join("sessiongraph.db");
        create_v4_db(
            &index_path,
            "legacy-mock",
            "mock",
            "/workspace",
            "old/mock",
            1,
            1,
        );
        let scanner = OutcomeScanner {
            source: "mock",
            outcome: ScanOutcome::from_parts(
                vec![outcome_session("mock")],
                vec![issue(
                    "/scan/mock/one",
                    ScanHealth::IoError,
                    "one unreadable entry",
                )],
                Some(PathBuf::from("/scan/mock")),
            ),
        };
        let engine = SessionGraphEngine::with_scanners(
            SessionGraphConfig::isolated(&index_path),
            vec![Box::new(scanner)],
        );
        let warnings = MigrationWarnings::default();
        let _guard = tracing::subscriber::set_default(warnings.clone());
        let progress = Mutex::new(Vec::new());
        let report = engine
            .index_with_progress(IndexRequest::default(), |update| progress.lock().unwrap().push(update))
            .unwrap();

        assert_eq!(report.sessions, 1);
        assert_eq!(
            write::read_schema_version(&Connection::open(index_path).unwrap()),
            Some(7)
        );
        assert!(warnings.0.lock().unwrap().iter().any(|msg| {
            msg.contains("single partial source") && msg.contains("one unreadable entry")
        }));
        let progress = progress.into_inner().unwrap();
        assert!(
            progress.last().unwrap().per_source[0]
                .status
                .contains("degraded(Partial)")
        );
    }

    #[test]
    fn v4_migration_blocks_multiple_degraded_sources_and_lists_each_reason() {
        let tmp = TempDir::new().unwrap();
        let index_path = tmp.path().join("sessiongraph.db");
        create_v4_db(
            &index_path,
            "legacy-alpha",
            "alpha",
            "/workspace",
            "old/alpha",
            1,
            1,
        );
        add_v4_source_row(&index_path, "beta");
        let scanners: Vec<Box<dyn SessionSourceScanner>> = vec![
            Box::new(OutcomeScanner {
                source: "alpha",
                outcome: ScanOutcome::from_parts(
                    vec![outcome_session("alpha")],
                    vec![issue(
                        "/scan/alpha/item",
                        ScanHealth::IoError,
                        "alpha read failed",
                    )],
                    Some(PathBuf::from("/scan/alpha")),
                ),
            }),
            Box::new(OutcomeScanner {
                source: "beta",
                outcome: ScanOutcome::from_parts(
                    Vec::new(),
                    vec![issue(
                        "/scan/beta",
                        ScanHealth::PermissionDenied,
                        "beta denied",
                    )],
                    Some(PathBuf::from("/scan/beta")),
                ),
            }),
        ];
        let engine =
            SessionGraphEngine::with_scanners(SessionGraphConfig::isolated(&index_path), scanners);
        let progress = Mutex::new(Vec::new());
        let error = engine
            .index_with_progress(IndexRequest::default(), |update| progress.lock().unwrap().push(update))
            .unwrap_err()
            .to_string();

        assert!(error.contains("alpha (Partial)"), "{error}");
        assert!(error.contains("alpha read failed"), "{error}");
        assert!(error.contains("beta (PermissionDenied)"), "{error}");
        assert!(error.contains("beta denied"), "{error}");
        assert_eq!(
            write::read_schema_version(&Connection::open(&index_path).unwrap()),
            Some(4)
        );
        let progress = progress.into_inner().unwrap();
        assert_eq!(progress.last().unwrap().phase, "blocked");
        assert!(progress.last().unwrap().per_source.iter().any(|source| {
            source.source == "beta" && source.status.contains("degraded(PermissionDenied)")
        }));
    }

    #[test]
    fn v4_migration_blocks_unverified_and_partial_source_without_successful_parse() {
        for (source, health, issue_message) in [
            (
                "unverified",
                ScanHealth::Unverified,
                "scanner health unavailable",
            ),
            (
                "empty_partial",
                ScanHealth::Partial,
                "no valid sessions parsed",
            ),
        ] {
            let tmp = TempDir::new().unwrap();
            let index_path = tmp.path().join("sessiongraph.db");
            create_v4_db(
                &index_path,
                &format!("legacy-{source}"),
                source,
                "/workspace",
                &format!("old/{source}"),
                1,
                1,
            );
            let issues = if health == ScanHealth::Unverified {
                vec![issue(
                    "/scan/unverified",
                    ScanHealth::Unverified,
                    issue_message,
                )]
            } else {
                vec![issue("/scan/empty", ScanHealth::IoError, issue_message)]
            };
            let outcome = ScanOutcome {
                items: Vec::new(),
                health,
                issues,
                root: Some(PathBuf::from(format!("/scan/{source}"))),
            };
            let engine = SessionGraphEngine::with_scanners(
                SessionGraphConfig::isolated(&index_path),
                vec![Box::new(OutcomeScanner { source, outcome })],
            );
            let error = engine
                .index(IndexRequest::default())
                .unwrap_err()
                .to_string();
            assert!(error.contains(source), "{error}");
            assert!(error.contains(&format!("{health:?}")), "{error}");
            assert!(error.contains(issue_message), "{error}");
            assert_eq!(
                write::read_schema_version(&Connection::open(&index_path).unwrap()),
                Some(4)
            );
        }
    }

    #[test]
    fn legacy_migration_protects_missing_roots_with_old_rows_or_configuration() {
        let tmp = TempDir::new().unwrap();
        let path = tmp.path().join("index.db");
        create_v4_db(&path, "legacy", "dsh", "/ws", "old/session", 1, 1);
        let mut cfg = SessionGraphConfig::isolated(&path);
        cfg.antigravity_root = Some(tmp.path().join("missing"));
        let engine = SessionGraphEngine::new(cfg);
        let error = engine.index(IndexRequest::default()).unwrap_err().to_string();
        assert!(error.contains("dsh (RootMissing)"), "{error}");
        assert!(error.contains("antigravity (RootMissing)"), "{error}");
        assert!(!error.contains("flock_rooms"), "{error}");
        assert_eq!(write::read_index_state(&path).unwrap().schema_version, 4);
    }

    #[test]
    fn legacy_migration_v5_v6_blocks_failed_parse_then_rebuilds_after_recovery() {
        for version in [5, 6] {
            let tmp = TempDir::new().unwrap();
            let path = tmp.path().join("index.db");
            // The legacy snapshot reader uses the same session columns in v4 through v6.
            create_v4_db(&path, "legacy", "mock", "/ws", "old/session", 1, 1);
            Connection::open(&path)
                .unwrap()
                .execute(
                    "UPDATE meta SET value = ?1 WHERE key = 'schema_version'",
                    [version.to_string()],
                )
                .unwrap();
            let mut item = outcome_session("mock");
            item.payload = DiscoveredPayload::File(item.file_path.clone());
            let mut engine = SessionGraphEngine::with_scanners(
                SessionGraphConfig::isolated(&path),
                vec![Box::new(OutcomeScanner {
                    source: "mock",
                    outcome: ScanOutcome::from_parts(vec![item], Vec::new(), None),
                })],
            );
            let progress = Mutex::new(Vec::new());
            let error = engine
                .index_with_progress(IndexRequest::default(), |p| progress.lock().unwrap().push(p))
                .unwrap_err()
                .to_string();
            assert!(error.contains("mock (Partial)"), "{error}");
            assert!(error.contains("unreadable session transcript"), "{error}");
            let events = progress.into_inner().unwrap();
            let last = events.last().unwrap();
            assert_eq!(last.phase, "blocked");
            assert!(last.per_source[0].status.contains("degraded(Partial)"));
            let old = write::read_index_state(&path).unwrap();
            assert_eq!(old.schema_version, version);
            assert!(old.sessions.values().any(|row| row.id == "legacy"));

            engine.replace_scanner(Box::new(OutcomeScanner {
                source: "mock",
                outcome: ScanOutcome::from_parts(vec![outcome_session("mock")], Vec::new(), None),
            }));
            assert_eq!(engine.index(IndexRequest::default()).unwrap().sessions, 1);
            assert_eq!(write::read_index_state(&path).unwrap().schema_version, 7);
        }
    }

    #[test]
    fn v4_index_opens_readonly_then_rescans_and_rebuilds_v7() {
        let tmp = TempDir::new().unwrap();
        let root = tmp.path();
        let dsh_root = root.join("dsh");
        let log_path = dsh_root.join("ws-v4/sess-v4/session.v4.jsonl.zstd");
        write_zstd_jsonl(
            &log_path,
            &[
                json!({"type":"session","version":4,"id":"sess-v4","createdAt":100,"cwd":"/ws-v4"}),
                json!({"type":"user/message","seq":1,"time":150,"data":{"source":{"kind":"user"},"content":[{"type":"text","text":"v4 历史内容检索测试"}]}}),
            ],
        );
        let meta = fs::metadata(&log_path).unwrap();
        let mtime = meta
            .modified()
            .unwrap()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_millis() as i64;
        let size = meta.len() as i64;

        let index_path = root.join("sessiongraph.db");
        create_v4_db(
            &index_path,
            "sess-v4",
            "dsh",
            "/ws-v4",
            &log_path.to_string_lossy(),
            mtime,
            size,
        );

        // 1. read_index_state reads v4 without forcing rebuild.
        let state = write::read_index_state(&index_path).expect("v4 index state");
        assert_eq!(state.schema_version, 4);
        assert_eq!(state.sessions.len(), 1);
        assert!(
            state
                .sessions
                .contains_key(&normalize_source_key(&log_path.to_string_lossy()))
        );

        // 2. query engine opens v4 read-only; status reports schemaVersion=4, digests=0.
        let mut cfg = SessionGraphConfig::isolated(&index_path);
        cfg.dsh_sessions_root = Some(dsh_root);
        let engine = SessionGraphEngine::new(cfg);
        let st_v4 = engine
            .query(SessionGraphQuery {
                operation: Some("status".to_owned()),
                ..Default::default()
            })
            .unwrap();
        assert_eq!(st_v4["indexed"], true);
        assert_eq!(st_v4["schemaVersion"], 4);
        assert_eq!(st_v4["digests"], 0);
        assert_eq!(st_v4["sessions"], 1);

        let v4_search = engine
            .query(SessionGraphQuery {
                query: Some("历史内容".to_owned()),
                ..Default::default()
            })
            .unwrap();
        assert_eq!(v4_search["total"], 1);

        // Matching timestamps in the old snapshot must not suppress a v7 rescan.
        let report = engine.index(IndexRequest::default()).unwrap();
        assert_eq!((report.skipped, report.added, report.updated), (0, 1, 0));
        assert_eq!(report.sessions, 1);
        assert_eq!(engine.index(IndexRequest::default()).unwrap().skipped, 1);

        let st_v7 = engine
            .query(SessionGraphQuery {
                operation: Some("status".to_owned()),
                ..Default::default()
            })
            .unwrap();
        assert_eq!(st_v7["schemaVersion"], SCHEMA_VERSION);
        assert_eq!(st_v7["digests"], 1);
        assert_eq!(st_v7["sessions"], 1);

        let conn = Connection::open(&index_path).unwrap();
        let backfilled_intent: String = conn
            .query_row(
                "SELECT intent FROM session_digest WHERE session_id = 'sess-v4'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert!(backfilled_intent.contains("v4 历史内容检索测试"));
        let backfilled_fts_hits: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM digest_fts WHERE digest_fts MATCH ?1",
                params![tokenize::joined("历史内容")],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(backfilled_fts_hits, 1);
        let digest_table_exists: bool = conn
            .query_row(
                "SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'session_digest'",
                [],
                |_| Ok(true),
            )
            .optional()
            .unwrap()
            .unwrap_or(false);
        let digest_fts_exists: bool = conn
            .query_row(
                "SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'digest_fts'",
                [],
                |_| Ok(true),
            )
            .optional()
            .unwrap()
            .unwrap_or(false);
        assert!(digest_table_exists);
        assert!(digest_fts_exists);
        let idx_count: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM sqlite_master WHERE type = 'index' AND name IN ('idx_digest_session', 'idx_digest_source_ws')",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(idx_count, 2);
    }

    #[test]
    fn old_write_plan_does_not_copy_legacy_rows_and_corrupt_versions_fail() {
        let tmp = TempDir::new().unwrap();
        let index_path = tmp.path().join("sg.db");
        create_v4_db(
            &index_path,
            "sess-hook-1",
            "dsh",
            "/ws",
            "/tmp/h1.jsonl",
            10,
            20,
        );

        let mut captured_ids: Vec<String> = Vec::new();
        let mut hook = |_conn: &Connection, ids: &[String]| -> std::result::Result<(), String> {
            captured_ids.extend_from_slice(ids);
            Ok(())
        };
        let plan = write::WritePlan {
            index_path: &index_path,
            force: false,
            preserve_existing: false,
            sessions: &[],
            removed: &[],
            workspaces: &[],
            workspace_sources: &[],
            discovered: 1,
            failed: 0,
            indexed_at: 2000,
        };
        write::write_index_with_hooks(&plan, Some(&mut hook), |_, _, _, _| {}).unwrap();
        assert!(captured_ids.is_empty());
        let snapshot = write::read_index_state_result(&index_path).unwrap();
        assert_eq!(snapshot.schema_version, SCHEMA_VERSION);
        assert!(snapshot.sessions.is_empty());

        for bad_ver in ["0", "1", "2", "bad"] {
            let bad_path = tmp.path().join(format!("bad-{bad_ver}.db"));
            create_v4_db(&bad_path, "s1", "dsh", "/ws", "/tmp/x", 1, 1);
            let conn = Connection::open(&bad_path).unwrap();
            conn.execute(
                "UPDATE meta SET value = ?1 WHERE key = 'schema_version'",
                params![bad_ver],
            )
            .unwrap();
            drop(conn);

            assert!(write::read_index_state(&bad_path).is_none());
            let engine = SessionGraphEngine::new(SessionGraphConfig::isolated(&bad_path));
            let original = std::fs::read(&bad_path).unwrap();
            let err = engine
                .index(IndexRequest {
                    force: true,
                    ..Default::default()
                })
                .unwrap_err();
            assert_eq!(err.code(), "SESSIONGRAPH_CORRUPT");
            assert_eq!(std::fs::read(&bad_path).unwrap(), original);
            let err = engine
                .query(SessionGraphQuery {
                    operation: Some("status".to_owned()),
                    ..Default::default()
                })
                .unwrap_err();
            assert_eq!(err.code(), "SESSIONGRAPH_CORRUPT");
        }
    }

    #[test]
    fn scoped_force_only_preserves_rows_from_current_schema() {
        let tmp = TempDir::new().unwrap();
        let root = tmp.path();
        let dsh_root = root.join("dsh");
        write_zstd_jsonl(
            &dsh_root.join("ws-a/sess-a/session.v4.jsonl.zstd"),
            &[
                json!({"type":"session","version":4,"id":"sess-a","createdAt":100,"cwd":"/ws-a"}),
                json!({"type":"user/message","seq":1,"time":110,"data":{"source":{"kind":"user"},"content":[{"type":"text","text":"alpha"}]}}),
            ],
        );
        write_zstd_jsonl(
            &dsh_root.join("ws-b/sess-b/session.v4.jsonl.zstd"),
            &[
                json!({"type":"session","version":4,"id":"sess-b","createdAt":200,"cwd":"/ws-b"}),
                json!({"type":"user/message","seq":1,"time":210,"data":{"source":{"kind":"user"},"content":[{"type":"text","text":"beta"}]}}),
            ],
        );

        // Case 1: scoped force on a v4 DB (no session_digest / digest_fts in existing).
        let v4_path = root.join("v4-preserve.db");
        create_v4_db(
            &v4_path,
            "sess-legacy",
            "dsh",
            "/ws-legacy",
            "/tmp/legacy.jsonl",
            1,
            1,
        );
        let mut cfg_v4 = SessionGraphConfig::isolated(&v4_path);
        cfg_v4.dsh_sessions_root = Some(dsh_root.clone());
        let engine_v4 = SessionGraphEngine::new(cfg_v4);
        let rep_v4 = engine_v4
            .index(IndexRequest {
                force: true,
                workspace_filter: Some("/ws-a".to_owned()),
                ..Default::default()
            })
            .unwrap();
        assert_eq!(rep_v4.sessions, 1);
        assert_eq!(
            write::read_index_state(&v4_path).unwrap().schema_version,
            SCHEMA_VERSION
        );

        // Case 2: scoped force on a v7 DB with session_digest & digest_fts rows preserves untouched digests.
        let v7_path = root.join("v7-preserve.db");
        let mut cfg_v7 = SessionGraphConfig::isolated(&v7_path);
        cfg_v7.dsh_sessions_root = Some(dsh_root);
        let engine_v7 = SessionGraphEngine::new(cfg_v7);
        engine_v7
            .index(IndexRequest {
                force: true,
                ..Default::default()
            })
            .unwrap();

        {
            let conn = Connection::open(&v7_path).unwrap();
            conn.execute_batch(
                "INSERT INTO observations(id, session_id, source, workspace, obs_type, title, created_at_ms)
                   VALUES ('b', 'sess-b', 'dsh', '/ws-b', 'bugfix', 'preserved', 1);
                 INSERT INTO memory_notes(id, scope, scope_key, note_type, name, updated_at_ms)
                   VALUES ('b', 'workspace', '/ws-b', 'feedback', 'preserved', 1);"
            ).unwrap();
            conn.execute(
                "UPDATE session_digest SET intent = 'preserved beta marker', digest_text = 'preserved beta marker' WHERE session_id = 'sess-b'",
                [],
            )
            .unwrap();
            let b_rowid: i64 = conn
                .query_row(
                    "SELECT id FROM session_digest WHERE session_id = 'sess-b'",
                    [],
                    |r| r.get(0),
                )
                .unwrap();
            conn.execute("DELETE FROM digest_fts WHERE rowid = ?1", params![b_rowid])
                .unwrap();
            conn.execute(
                "INSERT INTO digest_fts (rowid, tokens) VALUES (?1, ?2)",
                params![b_rowid, tokenize::joined("preserved beta marker")],
            )
            .unwrap();
        }

        let st_before = engine_v7
            .query(SessionGraphQuery {
                operation: Some("status".to_owned()),
                ..Default::default()
            })
            .unwrap();
        assert_eq!(st_before["digests"], 2);

        // Force rebuild scoped only to /ws-a: sess-a digest is regenerated, sess-b digest & digest_fts are preserved.
        engine_v7
            .index(IndexRequest {
                force: true,
                workspace_filter: Some("/ws-a".to_owned()),
                ..Default::default()
            })
            .unwrap();

        let st_after = engine_v7
            .query(SessionGraphQuery {
                operation: Some("status".to_owned()),
                ..Default::default()
            })
            .unwrap();
        assert_eq!(st_after["digests"], 2);
        assert_eq!(st_after["schemaVersion"], SCHEMA_VERSION);

        let conn = Connection::open(&v7_path).unwrap();
        for fts in ["observations_fts", "memory_notes_fts"] {
            let hits: i64 = conn
                .query_row(
                    &format!("SELECT count(*) FROM {fts} WHERE {fts} MATCH 'preserved'"),
                    [],
                    |r| r.get(0),
                )
                .unwrap();
            assert_eq!(hits, 1, "{fts}");
        }
        let preserved_text: String = conn
            .query_row(
                "SELECT digest_text FROM session_digest WHERE session_id = 'sess-b'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(preserved_text, "preserved beta marker");
        let fts_hits: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM digest_fts WHERE digest_fts MATCH 'preserved'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(fts_hits, 1);
    }

    #[test]
    fn updating_and_removing_sessions_syncs_session_digest_and_digest_fts() {
        let tmp = TempDir::new().unwrap();
        let root = tmp.path();
        let dsh_root = root.join("dsh");
        let log_a = dsh_root.join("ws/sess-a/session.v4.jsonl.zstd");
        let log_b = dsh_root.join("ws/sess-b/session.v4.jsonl.zstd");

        write_zstd_jsonl(
            &log_a,
            &[
                json!({"type":"session","version":4,"id":"sess-a","createdAt":100,"cwd":"/ws","title":"alpha"}),
                json!({"type":"turn/start","seq":1,"time":110,"data":{"turn":1}}),
                json!({"type":"user/message","seq":2,"time":120,"data":{"turn":1,"source":{"kind":"user"},"content":[{"type":"text","text":"oldkeyword_alpha 检索"}]}}),
                json!({"type":"assistant/message","seq":3,"time":130,"data":{"turn":1,"message":{"content":[{"type":"text","text":"完成 oldalpha"}]}}}),
            ],
        );
        write_zstd_jsonl(
            &log_b,
            &[
                json!({"type":"session","version":4,"id":"sess-b","createdAt":200,"cwd":"/ws","title":"beta"}),
                json!({"type":"user/message","seq":1,"time":210,"data":{"source":{"kind":"user"},"content":[{"type":"text","text":"ephemeral_beta_term"}]}}),
            ],
        );

        let index_path = root.join("sg.db");
        let mut cfg = SessionGraphConfig::isolated(&index_path);
        cfg.dsh_sessions_root = Some(dsh_root);
        let engine = SessionGraphEngine::new(cfg);

        engine.index(IndexRequest::default()).unwrap();

        let conn = Connection::open(&index_path).unwrap();
        let count_old: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM digest_fts WHERE digest_fts MATCH 'oldkeyword'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(count_old, 1);
        let count_beta: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM digest_fts WHERE digest_fts MATCH 'ephemeral'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(count_beta, 1);
        drop(conn);

        // Overwrite sess-a and delete sess-b on disk, then re-index incrementally.
        write_zstd_jsonl(
            &log_a,
            &[
                json!({"type":"session","version":4,"id":"sess-a","createdAt":100,"cwd":"/ws","title":"alpha v2"}),
                json!({"type":"turn/start","seq":1,"time":110,"data":{"turn":1}}),
                json!({"type":"user/message","seq":2,"time":120,"data":{"turn":1,"source":{"kind":"user"},"content":[{"type":"text","text":"newkeyword_gamma 检索"}]}}),
                json!({"type":"assistant/message","seq":3,"time":130,"data":{"turn":1,"message":{"content":[{"type":"text","text":"完成 newgamma"}]}}}),
            ],
        );
        fs::remove_file(&log_b).unwrap();

        engine.index(IndexRequest::default()).unwrap();

        let conn = Connection::open(&index_path).unwrap();
        let total_digests: i64 = conn
            .query_row("SELECT COUNT(*) FROM session_digest", [], |r| r.get(0))
            .unwrap();
        assert_eq!(total_digests, 1);
        let old_after: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM digest_fts WHERE digest_fts MATCH 'oldkeyword'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(old_after, 0);
        let beta_after: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM digest_fts WHERE digest_fts MATCH 'ephemeral'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(beta_after, 0);
        let new_after: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM digest_fts WHERE digest_fts MATCH 'newkeyword'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(new_after, 1);
    }

    #[test]
    fn v7_backfills_more_than_one_batch_from_entries() {
        let tmp = TempDir::new().unwrap();
        let index_path = tmp.path().join("sg-batch.db");
        SessionGraphEngine::new(SessionGraphConfig::isolated(&index_path))
            .index(IndexRequest::default())
            .unwrap();

        {
            let conn = Connection::open(&index_path).unwrap();
            for i in 0..=70 {
                let sid = format!("sess-{i}");
                let spath = format!("/tmp/s{i}");
                conn.execute(
                    "INSERT INTO session (id, source, workspace, title, created_at, last_at, turns, entries, source_path, source_mtime, source_size)
                     VALUES (?1, 'dsh', '/ws', ?2, 100, 200, 1, 2, ?3, 10, 20)",
                    params![sid, format!("title {i}"), spath],
                )
                .unwrap();
                conn.execute(
                    "INSERT INTO entry (session_id, seq, time, turn, kind, text, clipped)
                     VALUES (?1, 1, 110, 1, 'user', ?2, 0),
                            (?1, 2, 120, 1, 'assistant', '修复完毕', 0)",
                    params![sid, format!("batch_token_{i} 修复请求")],
                )
                .unwrap();
            }
        }

        let plan = write::WritePlan {
            index_path: &index_path,
            force: false,
            preserve_existing: false,
            sessions: &[],
            removed: &[],
            workspaces: &[],
            workspace_sources: &[],
            discovered: 71,
            failed: 0,
            indexed_at: 3000,
        };
        let mut pending = Vec::new();
        let mut capture = |_: &Connection, ids: &[String]| {
            pending.extend_from_slice(ids);
            Ok(())
        };
        let summary =
            write::write_index_with_hooks(&plan, Some(&mut capture), |_, _, _, _| {}).unwrap();
        assert_eq!(pending.len(), 71);
        assert_eq!(summary.sessions, 71);
        assert_eq!(summary.digests, 71);

        let conn = Connection::open(&index_path).unwrap();
        let hits: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM digest_fts WHERE digest_fts MATCH ?1",
                params![tokenize::joined("batch_token_70")],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(hits, 1);

        let (blob_len, vec_norm): (i64, f64) = conn
            .query_row(
                "SELECT length(vec_blob), vec_norm FROM session_digest WHERE session_id = 'sess-70'",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert_eq!(blob_len, 512);
        assert!(vec_norm > 0.0);
    }

    #[test]
    fn noop_incremental_index_keeps_vector_cache_and_generation() {
        let tmp = TempDir::new().unwrap();
        let path = tmp.path().join("sg.db");
        let root = tmp.path().join("dsh");
        let log = root.join("ws/s1/session.v4.jsonl.zstd");
        write_zstd_jsonl(
            &log,
            &[
                json!({"type":"session","version":4,"id":"s1","createdAt":10,"cwd":"/ws"}),
                json!({"type":"user/message","seq":1,"time":20,"data":{"source":{"kind":"user"},"content":[{"type":"text","text":"vector recall"}]}}),
            ],
        );
        let mut config = SessionGraphConfig::isolated(&path);
        config.dsh_sessions_root = Some(root);
        let engine = SessionGraphEngine::new(config);
        assert_eq!(engine.index(IndexRequest::default()).unwrap().added, 1);
        let recall = || {
            let page = engine
                .query(SessionGraphQuery {
                    operation: Some("recall".into()),
                    query: Some("vector recall".into()),
                    ..Default::default()
                })
                .unwrap();
            assert_eq!(page["total"], 1);
            query::VECTOR_LOAD_COUNT.with(|count| count.get())
        };
        let generation = || {
            let db = Connection::open(&path).unwrap();
            let value = write::read_meta_value(&db, write::META_INDEXED_AT).unwrap();
            let stamp = value.parse::<i64>().unwrap();
            let status: Value =
                serde_json::from_slice(&fs::read(tmp.path().join("sg.db.status.json")).unwrap())
                    .unwrap();
            assert_eq!(status["indexedAt"], stamp);
            stamp
        };
        let loads = recall();
        assert!(loads > 0);
        let initial = generation();
        let observer = Connection::open(&path).unwrap();
        let version = || {
            observer
                .query_row("PRAGMA data_version", [], |row| row.get::<_, i64>(0))
                .unwrap()
        };
        let before = version();
        let report = engine.index(IndexRequest::default()).unwrap();
        assert_eq!(
            (report.added, report.updated, report.removed, report.skipped),
            (0, 0, 0, 1)
        );
        assert_eq!(version(), before);
        drop(observer);
        assert_eq!(generation(), initial);
        assert_eq!(recall(), loads);

        engine
            .index(IndexRequest {
                force: true,
                ..Default::default()
            })
            .unwrap();
        let rebuilt = generation();
        assert!(rebuilt > initial);
        assert_eq!(recall(), loads + 1);
        fs::remove_file(log).unwrap();
        assert_eq!(engine.index(IndexRequest::default()).unwrap().removed, 1);
        assert!(generation() > rebuilt);
        assert!(engine.vec_cache.read().unwrap().is_none());
    }

    #[test]
    fn write_backfills_empty_vec_blobs_and_hybrid_search_runs_rrf_with_filters() {
        let tmp = TempDir::new().unwrap();
        let root = tmp.path();
        let dsh_root = root.join("dsh");

        // Session A (multi-chunk, workspace /ws/alpha, time 100..=300): Chinese DB migration failure
        write_zstd_jsonl(
            &dsh_root.join("ws-a/sess-alpha/session.v4.jsonl.zstd"),
            &[
                json!({"type":"session","version":4,"id":"sess-alpha","createdAt":100,"cwd":"/ws/alpha","title":"数据库迁移排障"}),
                json!({"type":"turn/start","seq":1,"time":100,"data":{"turn":1}}),
                json!({"type":"user/message","seq":2,"time":110,"data":{"turn":1,"source":{"kind":"user"},"content":[{"type":"text","text":"数据库迁移报错 panic"}]}}),
                json!({"type":"assistant/message","seq":3,"time":120,"data":{"turn":1,"message":{"content":[{"type":"text","text":"已定位 SQLite schema 迁移失败原因"}]}}}),
                json!({"type":"turn/start","seq":4,"time":150,"data":{"turn":2}}),
                json!({"type":"user/message","seq":5,"time":160,"data":{"turn":2,"source":{"kind":"user"},"content":[{"type":"text","text":"继续检查第二轮"}]}}),
                json!({"type":"turn/start","seq":6,"time":170,"data":{"turn":3}}),
                json!({"type":"user/message","seq":7,"time":180,"data":{"turn":3,"source":{"kind":"user"},"content":[{"type":"text","text":"第三轮验证"}]}}),
                json!({"type":"turn/start","seq":8,"time":190,"data":{"turn":4}}),
                json!({"type":"user/message","seq":9,"time":200,"data":{"turn":4,"source":{"kind":"user"},"content":[{"type":"text","text":"第四轮确认"}]}}),
                json!({"type":"turn/start","seq":10,"time":210,"data":{"turn":5}}),
                json!({"type":"user/message","seq":11,"time":220,"data":{"turn":5,"source":{"kind":"user"},"content":[{"type":"text","text":"第五轮收尾"}]}}),
                json!({"type":"turn/start","seq":12,"time":250,"data":{"turn":6}}),
                json!({"type":"user/message","seq":13,"time":260,"data":{"turn":6,"source":{"kind":"user"},"content":[{"type":"text","text":"数据库迁移第二阶段验证"}]}}),
                json!({"type":"assistant/message","seq":14,"time":300,"data":{"turn":6,"message":{"content":[{"type":"text","text":"已完成数据库迁移与单元测试"}]}}}),
            ],
        );

        // Session B (workspace /ws/beta, time 400..=450): English hybrid search / RRF
        write_zstd_jsonl(
            &dsh_root.join("ws-b/sess-beta/session.v4.jsonl.zstd"),
            &[
                json!({"type":"session","version":4,"id":"sess-beta","createdAt":400,"cwd":"/ws/beta","title":"Implement hybrid search recall"}),
                json!({"type":"turn/start","seq":1,"time":400,"data":{"turn":1}}),
                json!({"type":"user/message","seq":2,"time":410,"data":{"turn":1,"source":{"kind":"user"},"content":[{"type":"text","text":"Add RRF vector semantic search in crates/flock-sessiongraph/src/query.rs"}]}}),
                json!({"type":"assistant/message","seq":3,"time":450,"data":{"turn":1,"message":{"content":[{"type":"text","text":"Implemented hybrid search recall with BM25 and cosine similarity"}]}}}),
            ],
        );

        // Session C (antigravity source, workspace /ws/alpha/sub, time 600..=620)
        let ag_root = root.join("gemini/antigravity/brain");
        let ag_logs = ag_root.join("ag-gamma/.system_generated/logs");
        fs::create_dir_all(&ag_logs).unwrap();
        fs::write(
            ag_logs.join("transcript.jsonl"),
            [
                r#"{"step_index":0,"source":"USER_EXPLICIT","type":"USER_INPUT","created_at":"1970-01-01T00:00:00.600Z","cwd":"/ws/alpha/sub","content":"上下文窗口折叠与 token 预算控制"}"#,
                r#"{"step_index":1,"source":"MODEL","type":"PLANNER_RESPONSE","created_at":"1970-01-01T00:00:00.620Z","content":"已实现上下文折叠预算保护"}"#,
            ]
            .join("\n"),
        )
        .unwrap();

        let index_path = root.join("sg.db");
        let mut cfg = SessionGraphConfig::isolated(&index_path);
        cfg.dsh_sessions_root = Some(dsh_root);
        cfg.antigravity_root = Some(ag_root);
        let engine = SessionGraphEngine::new(cfg);
        engine.index(IndexRequest::default()).unwrap();

        // Verify all digest rows received 256B vec_blob and positive vec_norm.
        {
            let conn = Connection::open(&index_path).unwrap();
            let empty_count: i64 = conn
                .query_row(
                    "SELECT COUNT(*) FROM session_digest WHERE length(vec_blob) != 512 OR vec_norm <= 0.0",
                    [],
                    |r| r.get(0),
                )
                .unwrap();
            assert_eq!(empty_count, 0);

            // Simulate pre-T1.4 empty vec_blob rows and verify incremental write backfills them.
            conn.execute(
                "UPDATE session_digest SET vec_blob = X'', vec_norm = 0.0",
                [],
            )
            .unwrap();
        }
        engine.index(IndexRequest::default()).unwrap();
        {
            let conn = Connection::open(&index_path).unwrap();
            let empty_after: i64 = conn
                .query_row(
                    "SELECT COUNT(*) FROM session_digest WHERE length(vec_blob) != 512 OR vec_norm <= 0.0",
                    [],
                    |r| r.get(0),
                )
                .unwrap();
            assert_eq!(empty_after, 0);
        }

        // 1. Long Chinese query triggers OR fallback (no single chunk contains every filler bigram)
        //    and ranks sess-alpha #1 with both bm25_rank and vec_rank fused via exact RRF formula.
        let long_zh = engine
            .hybrid_search(&SessionGraphQuery {
                query: Some("为什么之前那个数据库迁移突然报错崩溃了呢".to_owned()),
                ..Default::default()
            })
            .unwrap();
        assert!(!long_zh.hits.is_empty());
        let top = &long_zh.hits[0];
        assert_eq!(top.session_id, "sess-alpha");
        let expected_rrf = top.bm25_rank.map_or(0.0, |r| 1.0 / (60.0 + r as f64))
            + top.vec_rank.map_or(0.0, |r| 0.85 / (60.0 + r as f64));
        // v6 applies mild 60-day half-life recency decay in [0.85, 1.0].
        assert!(
            top.rrf_score >= expected_rrf * 0.85 - 1e-12 && top.rrf_score <= expected_rrf + 1e-12,
            "rrf_score={} expected in [{}, {}]",
            top.rrf_score,
            expected_rrf * 0.85,
            expected_rrf
        );

        // 2. Cross-lingual query ("检索召回" -> matches English "search recall" via vector path).
        let cross_lingual = engine
            .hybrid_search(&SessionGraphQuery {
                query: Some("历史检索召回".to_owned()),
                ..Default::default()
            })
            .unwrap();
        assert!(
            cross_lingual
                .hits
                .iter()
                .any(|h| h.session_id == "sess-beta"),
            "expected cross-lingual vector recall to surface sess-beta: {:?}",
            cross_lingual.hits
        );

        // 3. Filters: source, workspace (exact & prefix), session_id, since/until, dedupe_by_session.
        let by_source = engine
            .hybrid_search(&SessionGraphQuery {
                query: Some("折叠".to_owned()),
                source: Some("antigravity".to_owned()),
                ..Default::default()
            })
            .unwrap();
        assert_eq!(by_source.total, 1);
        assert_eq!(by_source.hits[0].session_id, "ag-gamma");

        let ws_exact = engine
            .hybrid_search(&SessionGraphQuery {
                query: Some("数据库迁移".to_owned()),
                workspace: Some("/ws/alpha".to_owned()),
                ..Default::default()
            })
            .unwrap();
        assert!(ws_exact.hits.iter().all(|h| h.workspace == "/ws/alpha"));

        let ws_prefix = engine
            .hybrid_search(&SessionGraphQuery {
                query: Some("上下文折叠".to_owned()),
                workspace: Some("/ws/alpha/".to_owned()),
                ..Default::default()
            })
            .unwrap();
        assert!(
            ws_prefix
                .hits
                .iter()
                .any(|h| h.session_id == "ag-gamma" && h.workspace == "/ws/alpha/sub")
        );

        let by_time = engine
            .hybrid_search(&SessionGraphQuery {
                query: Some("数据库迁移".to_owned()),
                since: Some(250),
                until: Some(350),
                ..Default::default()
            })
            .unwrap();
        assert_eq!(by_time.total, 1);
        assert_eq!(by_time.hits[0].chunk_idx, 1);

        let no_dedupe = engine
            .hybrid_search(&SessionGraphQuery {
                query: Some("数据库迁移".to_owned()),
                session_id: Some("sess-al".to_owned()),
                dedupe_by_session: Some(false),
                ..Default::default()
            })
            .unwrap();
        assert_eq!(no_dedupe.total, 2);

        let deduped = engine
            .hybrid_search(&SessionGraphQuery {
                query: Some("数据库迁移".to_owned()),
                session_id: Some("sess-alpha".to_owned()),
                dedupe_by_session: Some(true),
                ..Default::default()
            })
            .unwrap();
        assert_eq!(deduped.total, 1);
    }

    #[test]
    fn hybrid_search_handles_readonly_v4_without_digest_table_and_custom_embedder() {
        let tmp = TempDir::new().unwrap();
        let v4_path = tmp.path().join("v4.db");
        create_v4_db(&v4_path, "s1", "dsh", "/ws", "/tmp/s1", 1, 1);

        let engine_v4 = SessionGraphEngine::new(SessionGraphConfig::isolated(&v4_path));
        let res_v4 = engine_v4
            .hybrid_search(&SessionGraphQuery {
                query: Some("历史内容".to_owned()),
                ..Default::default()
            })
            .unwrap();
        assert_eq!(res_v4.total, 0);
        assert!(res_v4.hits.is_empty());

        struct CustomEmbedder;
        impl LocalEmbedder for CustomEmbedder {
            fn dim(&self) -> usize {
                8
            }
            fn embed(&self, text: &str) -> Vec<f32> {
                let mut v = vec![0.0_f32; 8];
                if text.contains("magic_alpha") {
                    v[0] = 1.0;
                } else {
                    v[1] = 1.0;
                }
                v
            }
            fn model_id(&self) -> &'static str {
                "custom-8"
            }
        }

        let dsh_root = tmp.path().join("dsh");
        write_zstd_jsonl(
            &dsh_root.join("ws/s-custom/session.v4.jsonl.zstd"),
            &[
                json!({"type":"session","version":4,"id":"s-custom","createdAt":10,"cwd":"/ws"}),
                json!({"type":"user/message","seq":1,"time":20,"data":{"source":{"kind":"user"},"content":[{"type":"text","text":"magic_alpha payload"}]}}),
            ],
        );
        let custom_db = tmp.path().join("custom.db");
        let mut cfg = SessionGraphConfig::isolated(&custom_db);
        cfg.dsh_sessions_root = Some(dsh_root);
        let custom_engine = SessionGraphEngine::new(cfg).with_embedder(Box::new(CustomEmbedder));
        assert_eq!(custom_engine.embedder().model_id(), "custom-8");
        custom_engine.index(IndexRequest::default()).unwrap();

        let conn = Connection::open(&custom_db).unwrap();
        let blob_len: i64 = conn
            .query_row(
                "SELECT length(vec_blob) FROM session_digest WHERE session_id = 's-custom'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(blob_len, 8);

        let hits = custom_engine
            .hybrid_search(&SessionGraphQuery {
                query: Some("magic_alpha".to_owned()),
                ..Default::default()
            })
            .unwrap();
        assert_eq!(hits.total, 1);
        assert_eq!(hits.hits[0].session_id, "s-custom");
        assert_eq!(hits.hits[0].vec_rank, Some(1));

        // Verify engine.query(recall) also uses the custom embedder.
        let recall_custom = custom_engine
            .query(SessionGraphQuery {
                operation: Some("recall".to_owned()),
                query: Some("magic_alpha".to_owned()),
                ..Default::default()
            })
            .unwrap();
        assert_eq!(recall_custom["operation"], "recall");
        assert_eq!(recall_custom["total"], 1);
        assert_eq!(recall_custom["cards"][0]["sessionId"], "s-custom");
        assert_eq!(recall_custom["cards"][0]["matchSignals"]["vecScore"], 1.0);
    }

    #[test]
    fn recall_and_search_cards_mode_return_thin_cards_within_token_budget_and_preserve_search() {
        let tmp = TempDir::new().unwrap();
        let root = tmp.path();
        let dsh_root = root.join("dsh");

        for i in 1..=7 {
            let sid = format!("3b4eab2a-f48f-4a26-a2bb-c90a50e6490{i}");
            let title = format!("会话 {i}: 修复 SessionGraph v5 检索延迟与上下文折叠预算问题");
            let user_msg = format!(
                "请帮我排查第 {i} 个模块中数据库迁移报错并优化 crates/flock-sessiongraph/src/query.rs 与 crates/flock-sessiongraph/src/digest.rs 的混合检索召回排序"
            );
            let asst_msg = format!(
                "已完成第 {i} 个模块的数据库迁移修复与混合检索召回优化，补充了 crates/flock-sessiongraph/src/embed.rs 的单元测试，全部通过。"
            );
            write_zstd_jsonl(
                &dsh_root.join(format!("ws/sess-{i}/session.v4.jsonl.zstd")),
                &[
                    json!({"type":"session","version":4,"id":sid,"createdAt":1000 * i,"cwd":"/Users/admin/www/flock"}),
                    json!({"type":"session/title","seq":0,"time":1000 * i,"data":{"title":title}}),
                    json!({"type":"turn/start","seq":1,"time":1000 * i + 1,"data":{"turn":1}}),
                    json!({"type":"user/message","seq":2,"time":1000 * i + 2,"data":{"turn":1,"source":{"kind":"user"},"content":[{"type":"text","text":user_msg}]}}),
                    json!({"type":"assistant/message","seq":3,"time":1000 * i + 3,"data":{"turn":1,"message":{"content":[{"type":"text","text":asst_msg}]}}}),
                ],
            );
        }

        let index_path = root.join("sg.db");
        let mut cfg = SessionGraphConfig::isolated(&index_path);
        cfg.dsh_sessions_root = Some(dsh_root);
        let engine = SessionGraphEngine::new(cfg);
        engine.index(IndexRequest::default()).unwrap();

        // 1. Default recall uses limit = 5 and stays strictly in Top-5 thin-card budget.
        let recall_res = engine
            .query(SessionGraphQuery {
                operation: Some("recall".to_owned()),
                query: Some("数据库迁移 混合检索".to_owned()),
                ..Default::default()
            })
            .unwrap();
        assert_eq!(recall_res["operation"], "recall");
        assert!(recall_res.get("degraded").is_none());
        assert_eq!(recall_res["total"], 7);
        assert_eq!(recall_res["truncated"], true);

        let cards = recall_res["cards"].as_array().unwrap();
        assert_eq!(cards.len(), 5);
        for card in cards {
            assert_eq!(card["source"], "dsh");
            assert!(card["sessionId"].as_str().is_some());
            assert_eq!(card["workspace"], "/Users/admin/www/flock");
            assert!(card["title"].as_str().is_some());
            assert_eq!(card["chunkIdx"], 0);
            assert!(card["startSeq"].as_i64().is_some());
            assert!(card["endSeq"].as_i64().is_some());
            assert_eq!(card["startTurn"], 1);
            assert_eq!(card["endTurn"], 1);
            assert!(card["time"].as_i64().is_some());
            assert!(!card["digest"].as_str().unwrap().is_empty());
            assert!(card["files"].is_array());
            assert!(card["score"].as_f64().unwrap() > 0.0);
            assert!(card["matchSignals"].is_object());
            assert!(card["matchSignals"].get("bm25Rank").is_some());
            assert!(card["matchSignals"].get("vecScore").is_some());
        }

        let total_chars = recall_res["totalChars"].as_u64().unwrap();
        let est_tokens = recall_res["estimatedTokens"].as_u64().unwrap();
        assert!(
            (1000..=2200).contains(&total_chars),
            "Top-5 totalChars should be in 1000..=2200, got {total_chars}"
        );
        assert!(
            (450..=850).contains(&est_tokens),
            "Top-5 estimatedTokens should be ~500-800, got {est_tokens}"
        );

        // 2. operation="search" without mode remains 100% backward compatible.
        let search_default = engine
            .query(SessionGraphQuery {
                operation: Some("search".to_owned()),
                query: Some("数据库迁移".to_owned()),
                ..Default::default()
            })
            .unwrap();
        assert_eq!(search_default["operation"], "search");
        assert!(search_default["hits"].is_array());
        assert!(search_default.get("cards").is_none());

        // 3. operation="search" with mode="cards" delegates to recall.
        let search_cards = engine
            .query(SessionGraphQuery {
                operation: Some("search".to_owned()),
                mode: Some("cards".to_owned()),
                query: Some("数据库迁移 混合检索".to_owned()),
                ..Default::default()
            })
            .unwrap();
        assert_eq!(search_cards, recall_res);

        // 4. Serde JSON round-trip with optional mode field (omitted vs "cards").
        let parsed_default: SessionGraphQuery =
            serde_json::from_str(r#"{"operation":"search","query":"foo"}"#).unwrap();
        assert_eq!(parsed_default.mode, None);
        assert_eq!(parsed_default.around_seq, None);
        assert_eq!(parsed_default.start_seq, None);
        assert_eq!(parsed_default.end_seq, None);
        assert_eq!(parsed_default.window_turns, None);
        assert_eq!(parsed_default.fold_tools, None);
        assert_eq!(parsed_default.max_chars, None);

        let parsed_cards: SessionGraphQuery =
            serde_json::from_str(r#"{"operation":"search","mode":"cards","query":"foo"}"#).unwrap();
        assert_eq!(parsed_cards.mode.as_deref(), Some("cards"));

        // 5. Serde JSON round-trip for L3 session window & valve fields (camelCase and snake_case).
        let parsed_camel: SessionGraphQuery = serde_json::from_str(
            r#"{"operation":"session","sessionId":"s1","aroundSeq":12,"startSeq":5,"endSeq":30,"windowTurns":6,"foldTools":false,"maxChars":8000}"#,
        )
        .unwrap();
        assert_eq!(parsed_camel.session_id.as_deref(), Some("s1"));
        assert_eq!(parsed_camel.around_seq, Some(12));
        assert_eq!(parsed_camel.start_seq, Some(5));
        assert_eq!(parsed_camel.end_seq, Some(30));
        assert_eq!(parsed_camel.window_turns, Some(6));
        assert_eq!(parsed_camel.fold_tools, Some(false));
        assert_eq!(parsed_camel.max_chars, Some(8000));

        let parsed_snake: SessionGraphQuery = serde_json::from_str(
            r#"{"operation":"session","session_id":"s2","around_seq":15,"start_seq":10,"end_seq":25,"window_turns":3,"fold_tools":true,"max_chars":4096}"#,
        )
        .unwrap();
        assert_eq!(parsed_snake.session_id.as_deref(), Some("s2"));
        assert_eq!(parsed_snake.around_seq, Some(15));
        assert_eq!(parsed_snake.start_seq, Some(10));
        assert_eq!(parsed_snake.end_seq, Some(25));
        assert_eq!(parsed_snake.window_turns, Some(3));
        assert_eq!(parsed_snake.fold_tools, Some(true));
        assert_eq!(parsed_snake.max_chars, Some(4096));
    }

    #[test]
    fn recall_degrades_gracefully_on_readonly_v4_database() {
        let tmp = TempDir::new().unwrap();
        let v4_path = tmp.path().join("legacy_v4.db");
        create_v4_db(
            &v4_path,
            "sess-v4-legacy",
            "dsh",
            "/ws/legacy",
            "/tmp/v4",
            1,
            1,
        );

        // Add a second session and multiple entries to verify OR fallback + entry window digesting.
        {
            let conn = Connection::open(&v4_path).unwrap();
            conn.execute(
                "INSERT INTO session (id, source, workspace, title, created_at, last_at, turns, entries, source_path, source_mtime, source_size)
                 VALUES ('sess-v4-two', 'antigravity', '/ws/two', 'v4 second session', 200, 300, 1, 2, '/tmp/v4-2', 2, 2)",
                [],
            )
            .unwrap();
            conn.execute(
                "INSERT INTO entry (id, session_id, seq, time, turn, kind, text, clipped)
                 VALUES (2, 'sess-v4-two', 1, 250, 1, 'user', '检查 crates/flock-sessiongraph/src/query.rs 报错', 0),
                        (3, 'sess-v4-two', 2, 280, 1, 'assistant', '已定位并修复 query.rs 问题', 0)",
                [],
            )
            .unwrap();
            conn.execute(
                "INSERT INTO entry_fts (rowid, tokens) VALUES (2, ?1), (3, ?2)",
                params![
                    tokenize::joined("检查 crates/flock-sessiongraph/src/query.rs 报错"),
                    tokenize::joined("已定位并修复 query.rs 问题"),
                ],
            )
            .unwrap();
        }

        let engine_v4 = SessionGraphEngine::new(SessionGraphConfig::isolated(&v4_path));
        let res = engine_v4
            .query(SessionGraphQuery {
                operation: Some("recall".to_owned()),
                query: Some("为什么之前那个历史内容检索突然出问题".to_owned()),
                ..Default::default()
            })
            .unwrap();

        assert_eq!(res["operation"], "recall");
        assert_eq!(res["degraded"], true);
        assert!(res["total"].as_u64().unwrap() >= 1);
        let cards = res["cards"].as_array().unwrap();
        assert!(!cards.is_empty());
        assert_eq!(cards[0]["sessionId"], "sess-v4-legacy");
        assert_eq!(cards[0]["source"], "dsh");
        assert!(cards[0]["matchSignals"]["bm25Rank"].as_u64().is_some());
        assert!(cards[0]["matchSignals"]["vecScore"].is_null());
        assert!(res["totalChars"].as_u64().unwrap() > 0);
        assert!(res["estimatedTokens"].as_u64().unwrap() > 0);

        // Also test search(mode="cards") on v4 DB + file path extraction from entry window.
        let res2 = engine_v4
            .query(SessionGraphQuery {
                operation: Some("search".to_owned()),
                mode: Some("cards".to_owned()),
                query: Some("query.rs 报错".to_owned()),
                source: Some("antigravity".to_owned()),
                ..Default::default()
            })
            .unwrap();
        assert_eq!(res2["degraded"], true);
        assert_eq!(res2["cards"][0]["sessionId"], "sess-v4-two");
        assert_eq!(res2["cards"][0]["startSeq"], 1);
        assert_eq!(res2["cards"][0]["endSeq"], 2);
        assert!(
            res2["cards"][0]["files"]
                .as_array()
                .unwrap()
                .iter()
                .any(|f| f == "crates/flock-sessiongraph/src/query.rs")
        );

        // Verify the v4 database remained untouched (still schema_version 4, no session_digest table).
        let conn = Connection::open(&v4_path).unwrap();
        assert_eq!(write::read_schema_version(&conn), Some(4));
    }
}


// Validated labels refer to local constants, never to the input buffer.
type ScannerLabel = &'static str;
fn wire_kind<'de, D: serde::Deserializer<'de>>(d: D) -> std::result::Result<&'static str, D::Error> {
    let value = String::deserialize(d)?;
    ["user", "assistant", "tool", "tool_result", "title", "thinking", "system", "tool_call"]
        .into_iter()
        .find(|item| *item == value)
        .ok_or_else(|| serde::de::Error::custom("unknown scanner kind"))
}


// Keep the scanner's static vocabulary bounded when reading plugin results.
fn wire_source<'de, D: serde::Deserializer<'de>>(d: D) -> std::result::Result<&'static str, D::Error> {
    let value = String::deserialize(d)?;
    ["antigravity", "dsh", "chatgpt", "claude", "codebuddy", "grok", "zcode", "qoder", "kimi", "pi", "flock_rooms"]
        .into_iter()
        .find(|item| *item == value)
        .ok_or_else(|| serde::de::Error::custom("unknown scanner source"))
}
