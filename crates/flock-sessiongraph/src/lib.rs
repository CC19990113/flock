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
use std::sync::Mutex;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use rayon::prelude::*;
use serde::{Deserialize, Serialize};

pub mod antigravity;
pub mod decode;
pub mod flock_rooms;
pub mod parse;
pub mod query;
pub mod scan;
pub mod tokenize;
pub mod work_record;
pub mod write;

pub use antigravity::AntigravityScanner;
pub use flock_rooms::FlockRoomsScanner;
pub use parse::{ParseLimits, ParsedEntry, ParsedSession};
pub use scan::{
    default_scanners, default_scanners_with_override, scan_with_scanners, DiscoveredPayload,
    DiscoveredSession, DiscoveredWorkspace, DshScanner, SessionSourceScanner,
};
pub use work_record::{
    read_work_record_with_config, read_work_record_with_scanners, WorkRecordRequest,
    WorkRecordResult, WorkRecordStep, WorkStepKind,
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
    #[error("SESSIONGRAPH_IO: {0}")]
    Io(String),
}

impl SessionGraphError {
    /// Machine-readable error code (`SESSIONGRAPH_*`).
    pub fn code(&self) -> &'static str {
        match self {
            Self::InvalidRequest(_) => "SESSIONGRAPH_INVALID_REQUEST",
            Self::NotFound(_) => "SESSIONGRAPH_NOT_FOUND",
            Self::Corrupt(_) => "SESSIONGRAPH_CORRUPT",
            Self::Io(_) => "SESSIONGRAPH_IO",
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
    /// Flock SQLite database path (`$FLOCK_HOME/flock.db`), opened strictly read-only.
    pub flock_db_path: Option<PathBuf>,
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
        let flock_home = default_flock_home();
        Self {
            index_path: flock_home.join("sessiongraph.db"),
            dsh_sessions_root: Some(default_dsh_home().join("sessions")),
            antigravity_root: Some(default_gemini_home().join("antigravity").join("brain")),
            flock_db_path: Some(flock_home.join("flock.db")),
            num_threads: DEFAULT_NUM_THREADS,
            max_entry_chars: DEFAULT_MAX_ENTRY_CHARS,
            tool_call_chars: DEFAULT_TOOL_CALL_CHARS,
            max_file_bytes: DEFAULT_MAX_FILE_BYTES,
        }
    }
}

impl SessionGraphConfig {
    /// Create a config targeting `index_path` with default source roots.
    pub fn with_index_path(index_path: impl Into<PathBuf>) -> Self {
        Self {
            index_path: index_path.into(),
            ..Self::default()
        }
    }

    /// Create an isolated config targeting `index_path` with all source roots disabled.
    pub fn isolated(index_path: impl Into<PathBuf>) -> Self {
        Self {
            index_path: index_path.into(),
            dsh_sessions_root: None,
            antigravity_root: None,
            flock_db_path: None,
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

/// Unified query request supporting all 9 sessiongraph operations:
/// `search` (default), `session`, `event`, `trace`, `timeline`, `workspaces`, `status`, `touched`, `index`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionGraphQuery {
    pub operation: Option<String>,
    pub query: Option<String>,
    #[serde(alias = "session_id")]
    pub session_id: Option<String>,
    pub seq: Option<i64>,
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
}

/// Bounded, multi-source session indexer and query engine.
pub struct SessionGraphEngine {
    config: SessionGraphConfig,
    scanners: Vec<Box<dyn SessionSourceScanner>>,
    pool: rayon::ThreadPool,
    num_threads: usize,
    index_lock: Mutex<()>,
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
            pool,
            num_threads,
            index_lock: Mutex::new(()),
        }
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
        if let Some(slot) = self.scanners.iter_mut().find(|s| s.source_id() == target_id) {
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
                let items = scanner.scan(&self.config);
                let session_count = items.len();
                let available = root_exists || session_count > 0;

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

        let mut active_scanners: HashMap<&'static str, &dyn SessionSourceScanner> = HashMap::new();
        let mut active_list: Vec<&dyn SessionSourceScanner> = Vec::new();
        for scanner in &self.scanners {
            let sid = scanner.source_id();
            if let Some(ref allow) = source_allowlist {
                if !allow.contains(sid) {
                    continue;
                }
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

        let ws_scoped = opts.workspace_filter.is_some() || opts.session_filter.is_some();
        let mut discovered_items: Vec<DiscoveredSession> = Vec::new();
        let mut discovered_workspaces: Vec<DiscoveredWorkspace> = Vec::new();
        let mut workspace_sources: Vec<&'static str> = Vec::new();
        for (idx, scanner) in active_list.iter().enumerate() {
            let sid = scanner.source_id();
            if !ws_scoped {
                workspace_sources.push(sid);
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

            let items = scanner.scan(&self.config);
            let scanned_len = items.len();
            per_source_meta[idx].discovered = scanned_len;
            per_source_meta[idx].status = if items.is_empty() {
                "done".to_owned()
            } else {
                "parsing".to_owned()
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
        let previous = write::read_index_state(&self.config.index_path);
        let force = opts.force || previous.is_none();
        let scoped = opts.workspace_filter.is_some()
            || opts.session_filter.is_some()
            || opts.sources.is_some();

        let mut seen: HashSet<String> = HashSet::with_capacity(discovered_items.len());
        let mut failed: Vec<FailedSession> = Vec::new();
        let mut pending: Vec<&DiscoveredSession> = Vec::new();
        let mut skipped = 0u32;

        for item in &discovered_items {
            seen.insert(item.source_path.clone());
            let existing = previous.as_ref().and_then(|rows| rows.get(&item.source_path));
            let unchanged =
                existing.is_some_and(|row| row.mtime == item.mtime && row.size == item.size);
            if unchanged && !force {
                if let Some(row) = existing {
                    if scoped && !in_scope(&opts, &row.workspace, &row.id) {
                        continue;
                    }
                }
                skipped += 1;
                continue;
            }
            if item.size > 0
                && (item.size as u64) > max_file_bytes
                && matches!(item.payload, DiscoveredPayload::File(_))
            {
                failed.push(FailedSession {
                    path: item.source_path.clone(),
                    reason: truncate_reason(&format!(
                        "session log is {} bytes, over maxFileBytes ({})",
                        item.size, max_file_bytes
                    )),
                });
                continue;
            }
            pending.push(item);
        }

        let total_pending = pending.len();
        let processed_total = AtomicUsize::new(0);
        let entries_total = AtomicUsize::new(0);
        let per_source_processed: Vec<AtomicUsize> =
            (0..active_list.len()).map(|_| AtomicUsize::new(0)).collect();
        let per_source_entries: Vec<AtomicUsize> =
            (0..active_list.len()).map(|_| AtomicUsize::new(0)).collect();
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
                            Err(_) => (
                                item.workspace_fallback.as_str(),
                                item.id_fallback.as_str(),
                            ),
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
                    failed.push(FailedSession {
                        path: item.source_path.clone(),
                        reason: truncate_reason(&reason),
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
            if previous
                .as_ref()
                .is_some_and(|rows| rows.contains_key(&candidate.source_path))
            {
                updated += 1;
            } else {
                added += 1;
            }
        }

        let registered_sources: HashSet<&str> =
            self.scanners.iter().map(|s| s.source_id()).collect();
        let mut removed: Vec<String> = Vec::new();
        if let Some(rows) = previous.as_ref() {
            for (source_path, row) in rows {
                if write::is_live_source(source_path) {
                    continue;
                }
                if !registered_sources.contains(row.source.as_str()) {
                    removed.push(row.id.clone());
                    continue;
                }
                if seen.contains(source_path) {
                    continue;
                }
                if let Some(ref allow) = source_allowlist {
                    if !allow.contains(row.source.as_str()) {
                        continue;
                    }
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
                status: "done".to_owned(),
            })
            .collect();
        let final_entries_parsed = entries_total.load(Ordering::Relaxed);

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

        let preserve_existing = if opts.force && opts.sources.is_some() {
            false
        } else {
            scoped && previous.is_some()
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
        let summary = write::write_index_with_progress(&write_plan, |written, total, entries_written, item| {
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
        })
        .map_err(SessionGraphError::Io)?;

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

    /// Execute any of the 9 operations:
    /// `search` (default), `session`, `event`, `trace`, `timeline`, `workspaces`, `status`, `touched`, `index`.
    pub fn query(&self, req: SessionGraphQuery) -> Result<serde_json::Value> {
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
            let report = self.index(IndexRequest {
                force: req.force.unwrap_or(false),
                workspace_filter: req.workspace.clone(),
                session_filter: req.session_id.clone(),
                sources: req.source.clone().map(|s| vec![s]),
            })?;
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

        query::run_query(
            &self.config.index_path,
            self.config.flock_db_path.as_deref(),
            &req,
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

fn default_flock_home() -> PathBuf {
    if let Some(val) = std::env::var_os("FLOCK_HOME").filter(|v| !v.is_empty()) {
        return PathBuf::from(val);
    }
    default_user_home()
        .unwrap_or_else(|| PathBuf::from("."))
        .join(".config")
        .join("flock")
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

pub(crate) fn ensure_safe_index_path(
    path: &Path,
    dsh_sessions_root: Option<&Path>,
) -> Result<()> {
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

    use rusqlite::{params, Connection};
    use serde_json::{json, Value};
    use tempfile::TempDir;

    use super::*;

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
            for name in ["index.db", "index.db-wal", "index.db-shm", "index.db-journal"] {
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
    fn custom_scanner_trait_plugs_into_engine() {
        struct MockScanner;
        impl SessionSourceScanner for MockScanner {
            fn source_id(&self) -> &'static str {
                "mock"
            }
            fn scan(&self, _config: &SessionGraphConfig) -> Vec<DiscoveredSession> {
                vec![DiscoveredSession {
                    source: "mock",
                    source_path: "mock://s1".to_owned(),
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
                }]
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
        let report = engine.index(IndexRequest::default()).unwrap();
        assert_eq!(report.added, 1);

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
            ..SessionGraphConfig::isolated(index_path)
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
        assert!(recorded
            .iter()
            .any(|e| e.recent_item.as_deref() == Some("[dsh] flock · sess-abc123")));
        assert!(recorded
            .iter()
            .any(|e| e.phase == "writing"
                && e.phase_progress.is_some()
                && e.recent_item
                    .as_deref()
                    .is_some_and(|line| line.starts_with("[sqlite] "))));

        // Force rebuild with only ["dsh"] must cleanly prune unchecked "antigravity" rows.
        let pruned = engine
            .index_with_progress(
                IndexRequest {
                    force: true,
                    sources: Some(vec!["dsh".to_owned()]),
                    ..Default::default()
                },
                |_| {},
            )
            .unwrap();
        assert_eq!(pruned.sessions, 1);

        let ag_hits = engine
            .query(SessionGraphQuery {
                query: Some("antigravity_prune_marker".to_owned()),
                ..Default::default()
            })
            .unwrap();
        assert_eq!(ag_hits["total"], 0);
    }

    #[test]
    fn matches_workspace_handles_unix_and_windows_trailing_separators() {
        assert!(matches_workspace(Some(r"C:\Users\dev\proj\"), r"C:\Users\dev\proj"));
        assert!(!matches_workspace(Some(r"C:\Users\dev\proj\"), r"C:\Users\dev\proj\sub"));
        assert!(matches_workspace(Some(r"C:\Users\dev\proj"), r"C:\Users\dev\proj\sub"));
        assert!(matches_workspace(Some("/Users/dev/proj/"), "/Users/dev/proj"));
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
                "INSERT INTO messages (id, room_id, from_peer, from_session, content, created_at) VALUES ('m1', 'room-ws', 'antigravity', 'sess-ag-ws', 'hi', 200)",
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
            serde_json::json!({"type":"user","timestamp":"2026-01-01T00:00:00Z","content":"hi"}).to_string(),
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
        engine.index(IndexRequest { force: true, ..Default::default() }).unwrap();

        // 1. All workspaces exclude Antigravity scratch & sentinel "antigravity".
        let all = engine
            .query(SessionGraphQuery {
                operation: Some("workspaces".to_owned()),
                ..Default::default()
            })
            .unwrap();
        let ws_list = all["workspaces"].as_array().unwrap();
        let paths: Vec<&str> = ws_list.iter().filter_map(|w| w["workspace"].as_str()).collect();
        assert!(paths.contains(&"/Users/dev/flock-app"));
        assert!(paths.contains(&"/Users/dev/other-proj"));
        assert!(!paths.iter().any(|p| p.contains("scratch") || *p == "antigravity"));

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
        assert_eq!(filtered["workspaces"][0]["workspace"], "/Users/dev/other-proj");
    }
}
