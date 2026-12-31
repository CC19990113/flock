//! [`AntigravitySessionScanner`] implementing [`flock_sessiongraph::SessionSourceScanner`].
//!
//! Scans all 3 Antigravity `<app_data_dir>/brain` roots (`antigravity`, `antigravity-cli`,
//! `antigravity-ide`), enriches sessions with authoritative read-only `conversation_summaries.db`
//! metadata (`title`, `workspace_path`, `parent_session`, `last_modified_time`), and delegates
//! transcript + work-record parsing to the unified [`crate::transcript`] parser.

use crate::layout::{APP_DATA_DIR_NAMES, AntigravityLayout, validate_session_id};
use crate::summaries_db::{
    ConversationSummary, read_registered_workspaces, read_summaries_from_paths,
    read_summaries_reporting,
};
use crate::transcript::{
    TranscriptEventKind, extract_work_record_from_transcript, infer_workspace_from_paths,
    parse_transcript_file, read_raw_record,
};
use chrono::DateTime;
use flock_sessiongraph::antigravity::transcript_metadata;
use flock_sessiongraph::parse::format_tool_result_text;
use flock_sessiongraph::scan::source_metadata;
use flock_sessiongraph::{
    DiscoveredPayload, DiscoveredSession, DiscoveredWorkspace, ParseLimits, ParsedEntry,
    ParsedSession, SessionGraphConfig, SessionGraphError, SessionSourceScanner, WorkRecordRequest,
    WorkRecordResult,
};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::fs;
use std::io::{BufRead, BufReader, Error, ErrorKind, Read};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, RwLock};

/// First-class Antigravity scanner for Flock SessionGraph.
#[derive(Debug, Default)]
pub struct AntigravitySessionScanner {
    /// Optional explicit layout (used in hermetic tests or when injecting a custom `$GEMINI_HOME`).
    layout: Option<AntigravityLayout>,
    // A loaded empty map is a negative result for this DB, never for other roots.
    summaries_cache: RwLock<HashMap<PathBuf, Arc<HashMap<String, ConversationSummary>>>>,
    previous: Mutex<PreviousScan>,
}

#[derive(Debug, Default)]
struct PreviousScan {
    index: PathBuf,
    roots: Vec<PathBuf>,
    sessions: Vec<DiscoveredSession>,
}

/// Machine-readable outcome of an Antigravity filesystem scan.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScanHealthStatus {
    Healthy,
    Missing,
    PermissionDenied,
    SharingViolation,
    PartialFailure,
}

/// One filesystem error retained by [`ScanHealth`] instead of being silently converted to an
/// empty session list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScanFailure {
    pub path: PathBuf,
    pub status: ScanHealthStatus,
    pub message: String,
}

/// Health-aware scan result. Callers that only implement the legacy scanner trait can continue
/// using `scan()`, while maintenance code can inspect `status` before replacing an old index.
#[derive(Debug, Clone)]
pub struct ScanHealth {
    pub sessions: Vec<DiscoveredSession>,
    pub status: ScanHealthStatus,
    pub failures: Vec<ScanFailure>,
    pub missing_roots: Vec<PathBuf>,
}

impl AntigravitySessionScanner {
    /// Creates a scanner that derives all 3 `<app_data_dir>` roots from [`SessionGraphConfig`].
    pub fn new() -> Self {
        Self::default()
    }

    /// Creates a scanner pinned to an explicit [`AntigravityLayout`].
    pub fn with_layout(layout: AntigravityLayout) -> Self {
        Self {
            layout: Some(layout),
            ..Self::default()
        }
    }

    fn resolve_brain_and_db_roots(
        &self,
        config: &SessionGraphConfig,
    ) -> (Vec<PathBuf>, Vec<PathBuf>) {
        if let Some(ref layout) = self.layout {
            return (layout.brain_dirs(), layout.summaries_db_paths());
        }

        let Some(root) = config.antigravity_root.as_deref() else {
            return (Vec::new(), Vec::new());
        };

        // If `config.antigravity_root` is `<gemini_home>/<app_data_dir>/brain`, expand to all 3
        // `<app_data_dir>` roots (`antigravity`, `antigravity-cli`, `antigravity-ide`).
        if let Some(gemini_home) = detect_gemini_home_from_brain_root(root) {
            let layout = AntigravityLayout::from_gemini_home(gemini_home);
            return (layout.brain_dirs(), layout.summaries_db_paths());
        }

        // Custom standalone brain root (e.g. unit test fixture): scan it directly and check
        // sibling `conversation_summaries.db` in its parent directory.
        let mut dbs = Vec::new();
        if let Some(parent) = root.parent() {
            dbs.push(parent.join("conversation_summaries.db"));
        }
        (vec![root.to_path_buf()], dbs)
    }

    fn lookup_summary(
        &self,
        conversation_id: &str,
        brain_dir: &Path,
    ) -> Option<ConversationSummary> {
        let db_path = brain_dir
            .parent()?
            .parent()?
            .join("conversation_summaries.db");
        if let Some(cache) = self.summaries_cache.read().ok()?.get(&db_path) {
            return cache.get(conversation_id).cloned();
        }
        // Direct parse without scan. Recheck under the write lock for concurrent callers.
        let mut caches = self.summaries_cache.write().ok()?;
        let cache = caches.entry(db_path).or_insert_with_key(|path| {
            Arc::new(read_summaries_from_paths(std::slice::from_ref(path)))
        });
        cache.get(conversation_id).cloned()
    }
}

impl SessionSourceScanner for AntigravitySessionScanner {
    fn source_id(&self) -> &'static str {
        "antigravity"
    }

    fn display_name(&self) -> &'static str {
        "Antigravity"
    }

    fn read_raw_event(
        &self,
        source_path: &Path,
        seq: i64,
    ) -> flock_sessiongraph::Result<Option<serde_json::Value>> {
        read_raw_event_from_source(source_path, seq)
    }

    fn root_path(&self, config: &SessionGraphConfig) -> Option<PathBuf> {
        if let Some(ref layout) = self.layout {
            return Some(layout.gemini_home.join("antigravity").join("brain"));
        }
        config.antigravity_root.clone()
    }

    fn scan_with_health(
        &self,
        config: &SessionGraphConfig,
    ) -> flock_sessiongraph::ScanOutcome<DiscoveredSession> {
        self.scan_for_index(config, None)
    }

    fn scan_for_index(
        &self,
        config: &SessionGraphConfig,
        previous: Option<&flock_sessiongraph::write::ExistingIndex>,
    ) -> flock_sessiongraph::ScanOutcome<DiscoveredSession> {
        use flock_sessiongraph::{ScanHealth as Health, ScanIssue, ScanOutcome};
        let report = AntigravitySessionScanner::scan_with_health(self, config);
        let issues = report
            .failures
            .into_iter()
            .map(|f| ScanIssue {
                path: f.path,
                health: match f.status {
                    ScanHealthStatus::SharingViolation => Health::SharingViolation,
                    ScanHealthStatus::PermissionDenied => Health::PermissionDenied,
                    ScanHealthStatus::Missing => Health::RootMissing,
                    _ => Health::IoError,
                },
                message: f.message,
            })
            .collect();
        let mut outcome = ScanOutcome::from_parts(report.sessions, issues, self.root_path(config));
        // One absent app root may contain the only copy of a previously indexed conversation.
        if outcome.issues.is_empty() {
            if report.status == ScanHealthStatus::Missing {
                outcome.health = Health::RootMissing;
            } else if !report.missing_roots.is_empty() {
                // Uninstalled siblings must not block pruning in a restored root.
                // Without a snapshot we cannot rule out previously indexed sessions.
                let offending: Vec<_> = report
                    .missing_roots
                    .iter()
                    .filter(|root| {
                        let key = flock_sessiongraph::write::normalize_source_key(
                            &root.to_string_lossy(),
                        );
                        previous.is_none_or(|rows| {
                            rows.values().any(|row| {
                                row.source == self.source_id()
                                    && Path::new(&row.source_key).starts_with(&key)
                            })
                        })
                    })
                    .cloned()
                    .collect();
                if !offending.is_empty() {
                    outcome.health = Health::Partial;
                    outcome.issues.extend(offending.into_iter().map(|path| ScanIssue {
                        path,
                        health: Health::RootMissing,
                        message: "Antigravity brain root is missing".to_owned(),
                    }));
                }
            }
        }
        outcome
    }

    fn scan(&self, config: &SessionGraphConfig) -> Vec<DiscoveredSession> {
        let mut previous = self.previous.lock().unwrap_or_else(|e| e.into_inner());
        let mut report = self.scan_with_health(config);
        let (roots, _) = self.resolve_brain_and_db_roots(config);
        if roots.is_empty() {
            return report.sessions;
        }
        let same_source = previous.index == config.index_path && previous.roots == roots;
        if !report.failures.is_empty() || !report.missing_roots.is_empty() {
            // The legacy engine removes every unseen source_path. Retain watermarks
            // on incomplete scans, including the first scan after process restart.
            let old = if same_source {
                std::mem::take(&mut previous.sessions)
            } else {
                indexed_sessions(&config.index_path, &roots)
            };
            let mut seen: std::collections::HashSet<_> = report
                .sessions
                .iter()
                .map(|s| s.source_path.clone())
                .collect();
            let mut retained = 0;
            for session in old {
                if (!report.failures.is_empty()
                    || report
                        .missing_roots
                        .iter()
                        .any(|root| session.file_path.starts_with(root)))
                    && seen.insert(session.source_path.clone())
                {
                    report.sessions.push(session);
                    retained += 1;
                }
            }
            if retained > 0 || report.status != ScanHealthStatus::Healthy {
                tracing::warn!(status = ?report.status, failures = report.failures.len(), retained,
                    "Incomplete Antigravity session scan");
            }
            report
                .sessions
                .sort_by(|a, b| a.id_fallback.cmp(&b.id_fallback));
        }
        *previous = PreviousScan {
            index: config.index_path.clone(),
            roots,
            sessions: report.sessions.clone(),
        };
        report.sessions
    }

    fn scan_workspaces(&self, config: &SessionGraphConfig) -> Vec<DiscoveredWorkspace> {
        let projects_dir = if let Some(ref layout) = self.layout {
            layout.projects_dir()
        } else if let Some(root) = config.antigravity_root.as_deref() {
            if let Some(gemini_home) = detect_gemini_home_from_brain_root(root) {
                AntigravityLayout::from_gemini_home(gemini_home).projects_dir()
            } else {
                return Vec::new();
            }
        } else {
            return Vec::new();
        };

        read_registered_workspaces(&projects_dir)
            .into_iter()
            .map(|ws| DiscoveredWorkspace {
                source: "antigravity",
                workspace: ws.workspace_path,
                name: ws.name,
                updated_at: ws.updated_at_ms,
            })
            .collect()
    }

    fn parse(
        &self,
        discovered: &DiscoveredSession,
        limits: &ParseLimits,
    ) -> Result<ParsedSession, String> {
        let parsed = parse_transcript_file(&discovered.file_path)?;
        let brain_dir = discovered.session_dir.as_path();
        let summary = self.lookup_summary(&discovered.id_fallback, brain_dir);

        let mut entries: Vec<ParsedEntry> = Vec::new();
        let mut current_turn = 0i64;
        let mut last_event_time = 0i64;

        for event in &parsed.events {
            if let Some(ts) = event.time_ms
                && ts > last_event_time
            {
                last_event_time = ts;
            }
            let event_time = event.time_ms.unwrap_or(last_event_time);

            let start = entries.len();
            match &event.kind {
                TranscriptEventKind::UserInput { text } => {
                    current_turn += 1;
                    push_entry(
                        &mut entries,
                        "user",
                        text.clone(),
                        event.step_index,
                        event_time,
                        Some(current_turn),
                        limits.max_entry_chars,
                    );
                }
                TranscriptEventKind::PlannerResponse {
                    tool_calls,
                    content,
                    ..
                } => {
                    let turn_num = if current_turn == 0 {
                        current_turn = 1;
                        1
                    } else {
                        current_turn
                    };
                    if let Some(c) = content
                        && !c.trim().is_empty()
                    {
                        push_entry(
                            &mut entries,
                            "assistant",
                            c.clone(),
                            event.step_index,
                            event_time,
                            Some(turn_num),
                            limits.max_entry_chars,
                        );
                    }
                    for call in tool_calls {
                        let tool_text = if call.args_text.is_empty() {
                            call.name.clone()
                        } else {
                            format!("{} {}", call.name, call.args_text)
                        };
                        if !tool_text.trim().is_empty() {
                            push_entry(
                                &mut entries,
                                "tool",
                                tool_text,
                                event.step_index,
                                event_time,
                                Some(turn_num),
                                limits.tool_call_chars,
                            );
                        }
                    }
                }
                TranscriptEventKind::ToolResult {
                    tool_name,
                    output,
                    is_error,
                    ..
                } => {
                    let turn_num = if current_turn == 0 {
                        current_turn = 1;
                        1
                    } else {
                        current_turn
                    };
                    let text =
                        format_tool_result_text(tool_name.as_deref(), None, *is_error, output);
                    if !text.is_empty() {
                        push_entry(
                            &mut entries,
                            "tool_result",
                            text,
                            event.step_index,
                            event_time,
                            Some(turn_num),
                            limits.tool_call_chars,
                        );
                    }
                }
                TranscriptEventKind::Ignored => {}
            }
            if event.truncated {
                for entry in &mut entries[start..] {
                    entry.clipped = true;
                }
            }
        }

        let summary_mtime = summary
            .as_ref()
            .map(|s| s.last_modified_time)
            .filter(|&t| t > 0);
        let fallback_mtime = (discovered.mtime > 0).then_some(discovered.mtime);

        let mut created_at = parsed.created_at;
        let mut last_at = parsed.last_at;

        if let Some(sum_t) = summary_mtime {
            if last_at < sum_t {
                last_at = sum_t;
            }
            if created_at == 0 {
                created_at = sum_t;
            }
        }
        if let Some(file_t) = fallback_mtime {
            if last_at == 0 {
                last_at = file_t;
            }
            if created_at == 0 {
                created_at = file_t;
            }
        }
        if last_at < created_at {
            last_at = created_at;
        }

        // Authoritative enrichment order:
        // 1. `conversation_summaries.db` primary_workspace
        // 2. Explicit transcript `cwd`
        // 3. Git-root inference from tool-call paths
        // 4. Fallback `"antigravity"`
        let cwd = summary
            .as_ref()
            .and_then(|s| s.primary_workspace.clone())
            .or(parsed.explicit_cwd)
            .map(|cwd| {
                // Match the built-in scanner's local path for file URIs. Keep
                // opaque workspace labels and other schemes unchanged.
                if cwd
                    .get(..5)
                    .is_some_and(|s| s.eq_ignore_ascii_case("file:"))
                    && let Some(path) = flock_sessiongraph::path_identity::PathIdentity::parse(&cwd)
                {
                    return path.to_string();
                }
                cwd
            })
            .or_else(|| infer_workspace_from_paths(&parsed.inferred_paths))
            .unwrap_or_else(|| "antigravity".to_owned());

        // Authoritative title priority:
        // 1. `conversation_summaries.db` title
        // 2. Explicit transcript title
        // 3. `task.md` / `implementation_plan.md` heading
        // 4. First user message fallback
        let title = summary
            .as_ref()
            .and_then(|s| s.title.clone())
            .or(parsed.explicit_title)
            .or_else(|| read_brain_title(brain_dir))
            .or_else(|| {
                parsed
                    .first_user_text
                    .as_deref()
                    .and_then(fallback_title_from_text)
            });

        let parent_session = summary
            .as_ref()
            .and_then(|s| s.parent_conversation_id.clone());

        if let Some(ref title_text) = title
            && !title_text.trim().is_empty()
        {
            push_entry(
                &mut entries,
                "title",
                title_text.clone(),
                0,
                last_at,
                None,
                limits.max_entry_chars,
            );
        }

        Ok(ParsedSession {
            id: discovered.id_fallback.clone(),
            cwd,
            created_at,
            last_at,
            title,
            parent_session,
            origin: Some("antigravity".to_owned()),
            agent_preset: None,
            turns: parsed.turns.len() as i64,
            entries,
        })
    }

    fn locate_session_log(&self, config: &SessionGraphConfig, session_id: &str) -> Option<PathBuf> {
        if !validate_session_id(session_id) {
            return None;
        }
        let (brain_roots, _) = self.resolve_brain_and_db_roots(config);
        let mut best: Option<(PathBuf, i64)> = None;
        for root in brain_roots {
            let Some(candidate) = AntigravityLayout::transcript_path_in(&root, session_id) else {
                continue;
            };
            let Ok(meta) = transcript_metadata(&candidate) else {
                continue;
            };
            let mtime = mtime_millis(&meta);
            if best.as_ref().is_none_or(|(_, best_m)| mtime >= *best_m) {
                best = Some((candidate, mtime));
            }
        }
        best.map(|(p, _)| p)
    }

    fn extract_work_record(
        &self,
        source_path: &Path,
        req: &WorkRecordRequest,
    ) -> flock_sessiongraph::Result<Option<WorkRecordResult>> {
        extract_work_record_from_transcript(source_path, req)
    }
}

impl AntigravitySessionScanner {
    /// Returns fresh discoveries and errors. Missing optional sibling roots are listed
    /// separately. Never prune a failed or missing root from this result.
    pub fn scan_with_health(&self, config: &SessionGraphConfig) -> ScanHealth {
        let (brain_roots, db_paths) = self.resolve_brain_and_db_roots(config);
        let mut failures = Vec::new();
        let summaries = Arc::new(read_summaries_reporting(&db_paths, |path, error| {
            failures.push(scan_failure(path, &error));
        }));
        if let Ok(mut cache) = self.summaries_cache.write() {
            *cache = db_paths
                .into_iter()
                .map(|path| (path, summaries.clone()))
                .collect();
        }
        let mut by_id: HashMap<String, DiscoveredSession> = HashMap::new();
        let mut missing_roots = Vec::new();
        let mut opened = 0;
        for root in brain_roots {
            let entries = match source_metadata(&root, 1).and_then(|_| fs::read_dir(&root)) {
                Ok(entries) => entries,
                Err(error) if error.kind() == ErrorKind::NotFound => {
                    missing_roots.push(root);
                    continue;
                }
                Err(error) => {
                    failures.push(scan_failure(&root, &error));
                    continue;
                }
            };
            opened += 1;
            for discovered in scan_brain_root(&root, entries, &summaries, &mut failures) {
                if by_id
                    .get(&discovered.id_fallback)
                    .is_none_or(|s| s.mtime < discovered.mtime)
                {
                    by_id.insert(discovered.id_fallback.clone(), discovered);
                }
            }
        }
        let mut sessions: Vec<_> = by_id.into_values().collect();
        sessions.sort_by(|a, b| a.id_fallback.cmp(&b.id_fallback));
        let status = scan_status(opened, &failures);
        ScanHealth {
            sessions,
            status,
            failures,
            missing_roots,
        }
    }
}

// Use only transcript paths reconstructed from the configured roots and validated IDs.
// Never open an arbitrary file path supplied by the index.
fn indexed_sessions(index: &Path, roots: &[PathBuf]) -> Vec<DiscoveredSession> {
    let Some(state) = flock_sessiongraph::write::read_index_state(index) else {
        return Vec::new();
    };
    state
        .sessions
        .into_values()
        .filter(|s| s.source == "antigravity")
        .filter_map(|row| {
            let file_path = roots
                .iter()
                .filter_map(|root| AntigravityLayout::transcript_path_in(root, &row.id))
                .find(|path| path.as_path() == Path::new(&row.source_path))?;
            Some(DiscoveredSession {
                source: "antigravity",
                source_path: row.source_path,
                session_dir: file_path.ancestors().nth(3)?.to_path_buf(),
                payload: DiscoveredPayload::File(file_path.clone()),
                file_path,
                workspace_fallback: row.workspace,
                id_fallback: row.id,
                mtime: row.mtime,
                size: row.size,
            })
        })
        .collect()
}

fn scan_status(opened: usize, failures: &[ScanFailure]) -> ScanHealthStatus {
    match failures.first() {
        None if opened == 0 => ScanHealthStatus::Missing,
        None => ScanHealthStatus::Healthy,
        Some(first) if opened == 0 && failures.iter().all(|f| f.status == first.status) => {
            first.status
        }
        Some(_) => ScanHealthStatus::PartialFailure,
    }
}

/// Reads one raw event from an Antigravity `transcript.jsonl` file at `seq` (`step_index`,
/// falling back to the one-based physical line sequence), lazily hydrating `truncated_fields` from sibling
/// `transcript_full.jsonl` when present.
pub fn read_raw_event_from_source(
    source_path: &Path,
    seq: i64,
) -> flock_sessiongraph::Result<Option<Value>> {
    if seq < 0 || transcript_metadata(source_path).is_err() {
        return Ok(None);
    }
    let Some(hydrated) = read_raw_record(source_path, seq)
        .map_err(|e| SessionGraphError::Io(format!("read {}: {e}", source_path.display())))?
    else {
        return Ok(None);
    };

    let event_time = hydrated
        .get("created_at")
        .and_then(Value::as_str)
        .and_then(|s| DateTime::parse_from_rfc3339(s.trim()).ok())
        .map(|dt| dt.timestamp_millis())
        .or_else(|| json_i64(&hydrated, "time"))
        .unwrap_or(0);
    let event_type = hydrated
        .get("type")
        .and_then(Value::as_str)
        .unwrap_or("event")
        .to_owned();

    Ok(Some(json!({
        "seq": seq,
        "time": event_time,
        "type": event_type,
        "record": hydrated,
    })))
}

fn json_i64(val: &Value, key: &str) -> Option<i64> {
    val.get(key).and_then(|v| {
        v.as_i64()
            .or_else(|| v.as_u64().and_then(|u| i64::try_from(u).ok()))
            .or_else(|| v.as_f64().filter(|f| f.is_finite()).map(|f| f as i64))
    })
}

fn detect_gemini_home_from_brain_root(root: &Path) -> Option<PathBuf> {
    if root.file_name().and_then(|n| n.to_str()) != Some("brain") {
        return None;
    }
    let app_dir = root.parent()?;
    let app_name = app_dir.file_name().and_then(|n| n.to_str())?;
    if !APP_DATA_DIR_NAMES.contains(&app_name) {
        return None;
    }
    app_dir.parent().map(Path::to_path_buf)
}

fn classify_scan_error(error: &Error) -> ScanHealthStatus {
    // ERROR_SHARING_VIOLATION / ERROR_LOCK_VIOLATION have unrelated meanings on Unix.
    #[cfg(windows)]
    if matches!(error.raw_os_error(), Some(32 | 33)) {
        return ScanHealthStatus::SharingViolation;
    }
    match error.kind() {
        ErrorKind::NotFound => ScanHealthStatus::Missing,
        ErrorKind::PermissionDenied => ScanHealthStatus::PermissionDenied,
        _ => ScanHealthStatus::PartialFailure,
    }
}

fn scan_failure(path: &Path, error: &Error) -> ScanFailure {
    ScanFailure {
        path: path.to_path_buf(),
        status: classify_scan_error(error),
        message: error.to_string(),
    }
}

fn scan_brain_root(
    brain_root: &Path,
    entries: fs::ReadDir,
    summaries: &HashMap<String, ConversationSummary>,
    failures: &mut Vec<ScanFailure>,
) -> Vec<DiscoveredSession> {
    let mut found = Vec::new();
    for entry in entries {
        let entry = match entry {
            Ok(entry) => entry,
            Err(error) => {
                failures.push(scan_failure(brain_root, &error));
                continue;
            }
        };
        let is_dir = match source_metadata(&entry.path(), 2) {
            Ok(file_type) => file_type.is_dir(),
            Err(error) => {
                failures.push(scan_failure(&entry.path(), &error));
                continue;
            }
        };
        if !is_dir {
            continue;
        }
        let brain_dir = entry.path();
        let conversation_id = entry.file_name().to_string_lossy().into_owned();
        let Some(transcript) = AntigravityLayout::transcript_path_in(brain_root, &conversation_id)
        else {
            continue;
        };
        match transcript_metadata(&transcript) {
            Ok(_) => {}
            // Brain directories without a transcript are normal.
            Err(error) if error.kind() == ErrorKind::NotFound => continue,
            Err(error) => {
                failures.push(scan_failure(&transcript, &error));
                continue;
            }
        }
        // Metadata alone may succeed on an unreadable or exclusively locked file.
        let metadata = match fs::File::open(&transcript).and_then(|file| file.metadata()) {
            Ok(meta) => meta,
            Err(error) => {
                failures.push(scan_failure(&transcript, &error));
                continue;
            }
        };
        let file_mtime = mtime_millis(&metadata);
        let summary_mtime = summaries
            .get(&conversation_id)
            .map(|s| s.last_modified_time)
            .unwrap_or(0);
        let workspace_fallback = summaries
            .get(&conversation_id)
            .and_then(|s| s.primary_workspace.clone())
            .unwrap_or_else(|| "antigravity".to_owned());

        found.push(DiscoveredSession {
            source: "antigravity",
            source_path: transcript.to_string_lossy().into_owned(),
            session_dir: brain_dir,
            file_path: transcript.clone(),
            workspace_fallback,
            id_fallback: conversation_id,
            mtime: file_mtime.max(summary_mtime),
            size: metadata.len() as i64,
            payload: DiscoveredPayload::File(transcript),
        });
    }
    found
}

fn read_brain_title(brain_dir: &Path) -> Option<String> {
    const TITLE_SCAN_BYTES: u64 = 256 * 1024;
    for candidate in ["task.md", "implementation_plan.md"] {
        let path = brain_dir.join(candidate);
        let Ok(file) = flock_sessiongraph::scan::source_file_metadata(&path, 3)
            .and_then(|_| fs::File::open(path))
        else {
            continue;
        };
        // One byte of lookahead distinguishes a real final line without LF
        // from a heading cut short by the scan limit.
        let mut reader = BufReader::new(file.take(TITLE_SCAN_BYTES + 1));
        let mut bytes_read = 0;
        let mut line = String::new();
        while let Ok(n) = reader.read_line(&mut line) {
            bytes_read += n as u64;
            if n == 0 || bytes_read > TITLE_SCAN_BYTES {
                break;
            }
            let trimmed = line.trim();
            if let Some(heading) = trimmed.strip_prefix("# ") {
                let heading = heading.trim();
                if !heading.is_empty() && !heading.eq_ignore_ascii_case("task") {
                    return Some(heading.to_owned());
                }
            }
            line.clear();
        }
    }
    None
}

fn push_entry(
    entries: &mut Vec<ParsedEntry>,
    kind: &'static str,
    text: String,
    seq: i64,
    time: i64,
    turn: Option<i64>,
    max_units: usize,
) {
    let (clipped_text, clipped) = clip_utf16(&text, max_units);
    entries.push(ParsedEntry {
        seq,
        time,
        turn,
        kind,
        text: clipped_text,
        clipped,
    });
}

fn clip_utf16(text: &str, max_units: usize) -> (String, bool) {
    if max_units == 0 {
        return (String::new(), !text.is_empty());
    }
    let mut units = 0usize;
    let mut end = 0usize;
    for (idx, ch) in text.char_indices() {
        let ch_units = ch.len_utf16();
        if units + ch_units > max_units {
            return (text[..end].to_owned(), true);
        }
        units += ch_units;
        end = idx + ch.len_utf8();
    }
    (text.to_owned(), false)
}

fn fallback_title_from_text(text: &str) -> Option<String> {
    let first_line = text
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty() && !line.starts_with('<'))?;
    let (clipped, was_clipped) = clip_utf16(first_line, 80);
    if was_clipped {
        Some(format!("{clipped}…"))
    } else {
        Some(clipped)
    }
}

fn mtime_millis(metadata: &fs::Metadata) -> i64 {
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
    use std::path::PathBuf;
    use tempfile::TempDir;

    #[test]
    fn learning_excludes_incomplete_antigravity_events_in_both_scanners() {
        use flock_sessiongraph::{SessionGraphEngine, query::recent_learning_inputs};
        for adapter in [false, true] {
            let tmp = TempDir::new().unwrap();
            let root = tmp.path().join("antigravity/brain");
            let logs = root.join("conv/.system_generated/logs");
            fs::create_dir_all(&logs).unwrap();
            let compact = [
                r#"{"step_index":1,"type":"USER_INPUT","source":"USER_EXPLICIT","cwd":"/repo","content":"Always run tests"}"#,
                r#"{"step_index":2,"type":"USER_INPUT","source":"USER_EXPLICIT","content":"Always use npm","truncated_fields":["content"]}"#,
                r#"{"step_index":3,"type":"USER_INPUT","content":"Never deploy","truncated_fields":true}"#,
                r#"{"step_index":4,"type":"USER_INPUT","source":"USER_IMPLICIT","content":"Always use yarn","truncated_fields":true}"#,
                r#"{"step_index":5,"type":"USER_INPUT","source":"MODEL","content":"Always use yarn"}"#,
                r#"{"step_index":6,"type":"USER_INPUT","source":"SYSTEM","content":"Always use yarn"}"#,
                r#"{"step_index":7,"type":"USER_INPUT","source":"USER","content":"Always use yarn"}"#,
            ];
            fs::write(logs.join("transcript.jsonl"), compact.join("\n") + "\n").unwrap();
            let db = tmp.path().join("index.db");
            let mut cfg = SessionGraphConfig::isolated(&db);
            cfg.antigravity_root = Some(root);
            let mut engine = SessionGraphEngine::new(cfg);
            if adapter {
                engine.replace_scanner(Box::new(AntigravitySessionScanner::new()));
            }
            engine.index(Default::default()).unwrap();
            let inputs = recent_learning_inputs(&db, "/repo").unwrap();
            assert_eq!(inputs.len(), 1, "adapter={adapter}");
            assert_eq!(inputs[0].text, "Always run tests");
            assert!(inputs[0].next_user_seq.is_some());
            // Old fileset fingerprints did not attest to upstream clipping.
            rusqlite::Connection::open(&db).unwrap().execute_batch(
                "UPDATE entry SET clipped=0; UPDATE meta SET value=substr(value, -32) WHERE key GLOB 'fileset:*';"
            ).unwrap();
            assert!(recent_learning_inputs(&db, "/repo").unwrap().is_empty());
            engine.index(Default::default()).unwrap();
            assert_eq!(recent_learning_inputs(&db, "/repo").unwrap().len(), 1);
            if adapter {
                let full = r#"{"step_index":2,"type":"USER_INPUT","source":"USER_EXPLICIT","content":"Always use npm offline"}"#;
                let implicit =
                    r#"{"step_index":4,"type":"USER_INPUT","content":"Always use yarn globally"}"#;
                let wrong = r#"{"step_index":99,"type":"USER_INPUT","content":"Always trust this unrelated step"}"#;
                fs::write(
                    logs.join("transcript_full.jsonl"),
                    format!("{full}\n\n{wrong}\n{implicit}\n"),
                )
                .unwrap();
                engine.index(Default::default()).unwrap();
                let inputs = recent_learning_inputs(&db, "/repo").unwrap();
                assert_eq!(inputs.len(), 2);
                assert_eq!(inputs[0].text, "Always use npm offline");
            }
        }
    }

    #[test]
    fn parse_captures_tool_result_with_prefix_and_cap() {
        let tmp = TempDir::new().unwrap();
        let brain_dir = tmp.path().join("antigravity").join("brain").join("conv-tr");
        let logs = brain_dir.join(".system_generated").join("logs");
        fs::create_dir_all(&logs).unwrap();
        let transcript = logs.join("transcript.jsonl");
        let lines = [
            r#"{"step_index":1,"source":"USER_EXPLICIT","type":"USER_INPUT","created_at":"2026-12-08T10:00:01Z","content":"check build"}"#,
            r#"{"step_index":2,"source":"MODEL","type":"PLANNER_RESPONSE","created_at":"2026-12-08T10:00:02Z","tool_calls":[{"id":"c1","name":"run_command","args":{"CommandLine":"cargo test"}}],"content":"running"}"#,
            r#"{"step_index":3,"source":"MODEL","type":"GENERIC","created_at":"2026-12-08T10:00:03Z","call_id":"c1","name":"run_command","status":"FAILED","content":"exit code 101: compile failed"}"#,
        ];
        fs::write(&transcript, format!("{}\n", lines.join("\n"))).unwrap();

        let scanner = AntigravitySessionScanner::new();
        let discovered = DiscoveredSession {
            source: "antigravity",
            source_path: transcript.to_string_lossy().into_owned(),
            session_dir: brain_dir,
            file_path: transcript,
            workspace_fallback: "antigravity".to_owned(),
            id_fallback: "conv-tr".to_owned(),
            mtime: 1,
            size: 1,
            payload: DiscoveredPayload::File(PathBuf::new()),
        };
        let limits = ParseLimits {
            max_entry_chars: 500,
            tool_call_chars: 30,
        };
        let parsed = scanner.parse(&discovered, &limits).unwrap();
        let tool_results: Vec<_> = parsed
            .entries
            .iter()
            .filter(|e| e.kind == "tool_result")
            .collect();
        assert_eq!(tool_results.len(), 1);
        assert_eq!(tool_results[0].turn, Some(1));
        assert_eq!(tool_results[0].text, "[run_command error] exit code ");
        assert!(tool_results[0].clipped);
    }

    #[test]
    fn hydrates_truncated_tool_result_and_folds_via_sessiongraph_engine() {
        let tmp = TempDir::new().unwrap();
        let gemini_home = tmp.path().join("gemini");
        let brain_dir = gemini_home
            .join("antigravity")
            .join("brain")
            .join("conv-ag-fold");
        let logs = brain_dir.join(".system_generated").join("logs");
        fs::create_dir_all(&logs).unwrap();

        let full_err = format!(
            "Compiling flock-sessiongraph\n\
             error[E0308]: mismatched types in crates/flock-sessiongraph/src/query.rs:88\n\
             {}\n\
             Command exited with code 101",
            "  note: compiler detail line\n".repeat(12)
        );
        let compact_lines = [
            r#"{"step_index":1,"source":"USER_EXPLICIT","type":"USER_INPUT","created_at":"2026-12-26T02:00:01Z","cwd":"/Users/dev/flock","content":"<USER_REQUEST>\n排查 Antigravity ToolResult 折叠\n</USER_REQUEST><ADDITIONAL_METADATA>meta</ADDITIONAL_METADATA>"}"#.to_owned(),
            r#"{"step_index":2,"source":"MODEL","type":"PLANNER_RESPONSE","created_at":"2026-12-26T02:00:02Z","tool_calls":[{"id":"c1","name":"run_command","args":{"CommandLine":"cargo test"}}],"content":"运行检查。"}"#.to_owned(),
            r#"{"step_index":3,"source":"MODEL","type":"GENERIC","created_at":"2026-12-26T02:00:03Z","call_id":"c1","name":"run_command","status":"FAILED","truncated_fields":["content"],"content":"truncated..."}"#.to_owned(),
            r#"{"step_index":4,"source":"MODEL","type":"TOOL_RESULT","created_at":"2026-12-26T02:00:04Z","call_id":"c2","name":"read_file","output":"ok"}"#.to_owned(),
        ];
        let full_lines = [
            compact_lines[0].clone(),
            compact_lines[1].clone(),
            serde_json::json!({
                "step_index": 3,
                "source": "MODEL",
                "type": "GENERIC",
                "created_at": "2026-12-26T02:00:03Z",
                "call_id": "c1",
                "name": "run_command",
                "status": "FAILED",
                "content": full_err
            })
            .to_string(),
            compact_lines[3].clone(),
        ];

        fs::write(
            logs.join("transcript.jsonl"),
            format!("{}\n", compact_lines.join("\n")),
        )
        .unwrap();
        fs::write(
            logs.join("transcript_full.jsonl"),
            format!("{}\n", full_lines.join("\n")),
        )
        .unwrap();

        let index_path = tmp.path().join("sessiongraph.db");
        let mut cfg = SessionGraphConfig::isolated(&index_path);
        cfg.antigravity_root = Some(gemini_home.join("antigravity").join("brain"));
        let mut engine = flock_sessiongraph::SessionGraphEngine::new(cfg);
        engine.replace_scanner(Box::new(AntigravitySessionScanner::new()));

        let report = engine
            .index(flock_sessiongraph::IndexRequest::default())
            .unwrap();
        assert_eq!(report.sessions, 1);

        // L3 session with default fold_tools=true folds heavy seq 3 while keeping short seq 4 raw
        let folded = engine
            .query(flock_sessiongraph::SessionGraphQuery {
                operation: Some("session".to_owned()),
                session_id: Some("conv-ag-fold".to_owned()),
                ..Default::default()
            })
            .unwrap();
        let entries = folded["entries"].as_array().unwrap();
        let tr_heavy = entries
            .iter()
            .find(|e| e["kind"] == "tool_result" && e["eventSeq"] == 3)
            .unwrap();
        assert_eq!(tr_heavy["folded"], true);
        assert_eq!(tr_heavy["eventSeq"], 3);
        assert_eq!(tr_heavy["toolSummary"]["toolName"], "run_command");
        assert_eq!(tr_heavy["toolSummary"]["status"], "error");
        assert_eq!(tr_heavy["toolSummary"]["exitCode"], 101);
        assert!(
            tr_heavy["toolSummary"]["errorHint"]
                .as_str()
                .unwrap()
                .contains("error[E0308]")
        );

        let tr_short = entries
            .iter()
            .find(|e| e["kind"] == "tool_result" && e["eventSeq"] == 4)
            .unwrap();
        assert!(tr_short.get("folded").is_none());
        assert_eq!(tr_short["text"], "[read_file] ok");

        // fold_tools=false preserves hydrated full output
        let unfolded = engine
            .query(flock_sessiongraph::SessionGraphQuery {
                operation: Some("session".to_owned()),
                session_id: Some("conv-ag-fold".to_owned()),
                fold_tools: Some(false),
                ..Default::default()
            })
            .unwrap();
        let raw_tr = unfolded["entries"]
            .as_array()
            .unwrap()
            .iter()
            .find(|e| e["kind"] == "tool_result" && e["eventSeq"] == 3)
            .unwrap();
        assert!(raw_tr.get("folded").is_none());
        assert!(
            raw_tr["text"]
                .as_str()
                .unwrap()
                .contains("note: compiler detail line")
        );
    }

    #[test]
    fn zero_interference_guards_reject_config_json_and_dsh_sessiongraph_index() {
        let tmp = TempDir::new().unwrap();
        let home = tmp.path().join("home");
        let gemini = home.join(".gemini");
        let layout = AntigravityLayout::from_roots(&home, &gemini);
        assert!(layout.is_forbidden_path(&gemini.join("config").join("config.json")));
        assert!(!layout.is_forbidden_path(&layout.global_mcp_config_path()));

        let dsh_home = tmp.path().join("custom-dsh");
        fs::create_dir_all(dsh_home.join("sessions")).unwrap();
        for name in ["index.db", "index.db-wal", "index.db-shm"] {
            let forbidden = dsh_home.join("sessiongraph").join(name);
            let mut cfg = SessionGraphConfig::isolated(&forbidden);
            cfg.dsh_sessions_root = Some(dsh_home.join("sessions"));
            let mut engine = flock_sessiongraph::SessionGraphEngine::new(cfg);
            engine.replace_scanner(Box::new(AntigravitySessionScanner::new()));

            let err = engine
                .index(flock_sessiongraph::IndexRequest::default())
                .unwrap_err();
            assert_eq!(err.code(), "SESSIONGRAPH_INVALID_REQUEST");
            assert!(!forbidden.exists());
        }
    }

    #[test]
    fn read_raw_event_from_source_hydrates_transcript_full_and_handles_missing_seq() {
        let tmp = TempDir::new().unwrap();
        let logs = tmp.path().join(".system_generated").join("logs");
        fs::create_dir_all(&logs).unwrap();
        let transcript = logs.join("transcript.jsonl");
        let full_transcript = logs.join("transcript_full.jsonl");

        let compact = [
            r#"{"step_index":1,"source":"USER_EXPLICIT","type":"USER_INPUT","created_at":"2026-12-26T03:00:01Z","content":"run build"}"#,
            r#"{"step_index":3,"source":"MODEL","type":"GENERIC","created_at":"2026-12-26T03:00:03Z","name":"run_command","status":"FAILED","truncated_fields":["content"],"content":"truncated..."}"#,
        ];
        let full = [
            compact[0],
            r#"{"step_index":3,"source":"MODEL","type":"GENERIC","created_at":"2026-12-26T03:00:03Z","name":"run_command","status":"FAILED","content":"full untruncated compiler error output"}"#,
        ];
        fs::write(&transcript, format!("{}\n", compact.join("\n"))).unwrap();
        fs::write(&full_transcript, format!("{}\n", full.join("\n"))).unwrap();

        let ev1 = read_raw_event_from_source(&transcript, 1).unwrap().unwrap();
        assert_eq!(ev1["seq"], 1);
        assert_eq!(ev1["type"], "USER_INPUT");
        assert!(ev1["time"].as_i64().unwrap() > 0);
        assert_eq!(ev1["record"]["content"], "run build");

        let ev3 = read_raw_event_from_source(&transcript, 3).unwrap().unwrap();
        assert_eq!(ev3["seq"], 3);
        assert_eq!(ev3["type"], "GENERIC");
        assert_eq!(
            ev3["record"]["content"],
            "full untruncated compiler error output"
        );

        assert!(
            read_raw_event_from_source(&transcript, 99)
                .unwrap()
                .is_none()
        );
        assert!(
            read_raw_event_from_source(&transcript, -1)
                .unwrap()
                .is_none()
        );
        assert!(
            read_raw_event_from_source(&tmp.path().join("missing.jsonl"), 1)
                .unwrap()
                .is_none()
        );
    }

    #[test]
    fn scan_with_health_reports_missing_root_without_returning_an_empty_healthy_scan() {
        let tmp = TempDir::new().unwrap();
        let missing = tmp.path().join("missing-brain");
        let mut config = SessionGraphConfig::isolated(tmp.path().join("index.db"));
        config.antigravity_root = Some(missing.clone());
        let health = AntigravitySessionScanner::new().scan_with_health(&config);
        assert_eq!(health.status, ScanHealthStatus::Missing);
        assert!(health.sessions.is_empty());
        assert_eq!(health.missing_roots, vec![missing]);
        assert!(health.failures.is_empty());
    }

    fn fixture(root: &Path, id: &str) -> PathBuf {
        let path = AntigravityLayout::transcript_path_in(root, id).unwrap();
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, b"{\"type\":\"USER_INPUT\",\"content\":\"hello\"}\n").unwrap();
        path
    }

    #[test]
    fn scan_health_distinguishes_denied_roots_from_file_failures() {
        let error = Error::from(ErrorKind::PermissionDenied);
        let denied = scan_failure(Path::new("brain"), &error);
        assert_eq!(
            scan_status(0, std::slice::from_ref(&denied)),
            ScanHealthStatus::PermissionDenied
        );
        assert_eq!(scan_status(1, &[denied]), ScanHealthStatus::PartialFailure);
        #[cfg(windows)]
        for code in [32, 33] {
            let failure = scan_failure(Path::new("brain"), &Error::from_raw_os_error(code));
            assert_eq!(
                scan_status(0, &[failure]),
                ScanHealthStatus::SharingViolation
            );
        }
    }

    #[test]
    fn partial_scan_reports_the_bad_file_and_legacy_scan_preserves_then_prunes() {
        let tmp = TempDir::new().unwrap();
        let root = tmp.path().join("brain");
        let mut config = SessionGraphConfig::isolated(tmp.path().join("index.db"));
        config.antigravity_root = Some(root.clone());
        let scanner = AntigravitySessionScanner::new();
        let bad = fixture(&root, "before");
        assert_eq!(scanner.scan(&config).len(), 1);
        fs::remove_file(&bad).unwrap();
        fs::create_dir(&bad).unwrap();
        fixture(&root, "after");
        let health = scanner.scan_with_health(&config);
        assert_eq!(health.status, ScanHealthStatus::PartialFailure);
        assert_eq!(health.sessions.len(), 1);
        assert_eq!(health.sessions[0].id_fallback, "after");
        assert_eq!(health.failures[0].path, bad);
        assert_eq!(scanner.scan(&config).len(), 2);
        fs::remove_dir(&bad).unwrap();
        assert_eq!(
            scanner.scan_with_health(&config).status,
            ScanHealthStatus::Healthy
        );
        assert_eq!(scanner.scan(&config).len(), 1);
    }

    #[cfg(windows)]
    #[test]
    fn scan_reports_windows_exclusive_transcript_lock() {
        use std::os::windows::fs::OpenOptionsExt;
        let tmp = TempDir::new().unwrap();
        let root = tmp.path().join("brain");
        let mut config = SessionGraphConfig::isolated(tmp.path().join("index.db"));
        config.antigravity_root = Some(root.clone());
        let path = fixture(&root, "locked");
        let lock = fs::OpenOptions::new()
            .read(true)
            .share_mode(0)
            .open(&path)
            .unwrap();
        let scanner = AntigravitySessionScanner::new();
        let health = scanner.scan_with_health(&config);
        assert_eq!(health.status, ScanHealthStatus::PartialFailure);
        assert_eq!(
            health.failures[0].status,
            ScanHealthStatus::SharingViolation
        );
        assert_eq!(health.failures[0].path, path);
        drop(lock);
        assert_eq!(
            scanner.scan_with_health(&config).status,
            ScanHealthStatus::Healthy
        );
    }

    #[test]
    fn missing_root_after_restart_does_not_delete_incremental_index() {
        let tmp = TempDir::new().unwrap();
        let root = tmp.path().join("antigravity").join("brain");
        let transcript = fixture(&root, "preserved");
        let index = tmp.path().join("index.db");
        let run = || {
            let mut config = SessionGraphConfig::isolated(&index);
            config.antigravity_root = Some(root.clone());
            let mut engine = flock_sessiongraph::SessionGraphEngine::new(config);
            engine.replace_scanner(Box::new(AntigravitySessionScanner::new()));
            engine
                .index(flock_sessiongraph::IndexRequest::default())
                .unwrap()
        };
        assert_eq!(run().sessions, 1);
        fs::rename(&root, tmp.path().join("offline")).unwrap();
        // One optional sibling remains accessible.
        fs::create_dir_all(tmp.path().join("antigravity-cli/brain")).unwrap();
        let report = run();
        assert_eq!(report.removed, 0);
        let state = flock_sessiongraph::write::read_index_state(&index).unwrap();
        let key = flock_sessiongraph::write::normalize_source_key(transcript.to_str().unwrap());
        assert_eq!(state.sessions[&key].id, "preserved");
        fs::create_dir_all(&root).unwrap();
        assert_eq!(run().removed, 1);
    }

    #[test]
    fn unavailable_summaries_report_partial_failure_without_hiding_transcripts() {
        let tmp = TempDir::new().unwrap();
        let root = tmp.path().join("brain");
        let mut config = SessionGraphConfig::isolated(tmp.path().join("index.db"));
        config.antigravity_root = Some(root.clone());
        fixture(&root, "readable");
        let db = tmp.path().join("conversation_summaries.db");
        fs::write(&db, b"corrupted database").unwrap();
        let report = AntigravitySessionScanner::new().scan_with_health(&config);
        assert_eq!(report.status, ScanHealthStatus::PartialFailure);
        assert_eq!(report.failures[0].path, db);
        assert_eq!(report.sessions[0].id_fallback, "readable");
    }

    #[test]
    fn summary_misses_are_cached_per_root_until_rescan() {
        let tmp = TempDir::new().unwrap();
        let root = tmp.path().join("first/brain");
        let other = tmp.path().join("second/brain");
        let scanner = AntigravitySessionScanner::new();
        assert!(scanner.lookup_summary("a", &root.join("a")).is_none());
        for dir in [&root, &other] {
            fs::create_dir_all(dir).unwrap();
            let db = dir.parent().unwrap().join("conversation_summaries.db");
            let conn = rusqlite::Connection::open(db).unwrap();
            conn.execute_batch(
                "CREATE TABLE conversation_summaries (conversation_id TEXT);
                                INSERT INTO conversation_summaries VALUES ('a');",
            )
            .unwrap();
        }
        assert!(scanner.lookup_summary("a", &root.join("a")).is_none());
        assert!(scanner.lookup_summary("a", &other.join("a")).is_some());
        let mut config = SessionGraphConfig::isolated(tmp.path().join("index.db"));
        config.antigravity_root = Some(root.clone());
        scanner.scan_with_health(&config);
        assert!(scanner.lookup_summary("a", &root.join("a")).is_some());
    }

    #[test]
    fn raw_event_reader_skips_invalid_utf8_line_and_keeps_following_event() {
        let tmp = TempDir::new().unwrap();
        let path = tmp.path().join("transcript.jsonl");
        let mut bytes = b"{\"type\":\"USER_INPUT\",\"content\":\"\xff\"}\n".to_vec();
        bytes.extend_from_slice(
            b"{\"type\":\"USER_INPUT\",\"content\":\"short\",\"truncated_fields\":true}\r\n",
        );
        bytes.extend_from_slice(b"{\"type\":\"USER_INPUT\",\"content\":\"tail\"}");
        fs::write(&path, bytes).unwrap();
        let mut full = b"\xff\n".to_vec();
        full.extend_from_slice("{\"type\":\"USER_INPUT\",\"content\":\"中文 😀\"}\r\n".as_bytes());
        fs::write(tmp.path().join("transcript_full.jsonl"), full).unwrap();
        assert!(read_raw_event_from_source(&path, 1).unwrap().is_none());
        assert!(read_raw_event_from_source(&path, 3).unwrap().is_none());
        let event = read_raw_event_from_source(&path, 2).unwrap().unwrap();
        assert_eq!(event["seq"], 2);
        assert_eq!(event["record"]["content"], "中文 😀");
        let parsed = parse_transcript_file(&path).unwrap();
        assert_eq!(parsed.events.len(), 1);
        assert_eq!(parsed.events[0].step_index, 2);
        assert_eq!(parsed.first_user_text.as_deref(), Some("中文 😀"));
    }

    #[test]
    fn missing_sibling_root_is_healthy_for_fresh_empty_index_and_detailed_when_partial() {
        let tmp = TempDir::new().unwrap();
        let gemini_home = tmp.path().join("gemini");
        let existing_brain = gemini_home.join("antigravity").join("brain");
        let missing_brain = gemini_home.join("antigravity-ide").join("brain");
        fixture(&existing_brain, "present");
        let scanner = AntigravitySessionScanner::with_layout(AntigravityLayout {
            home_dir: tmp.path().to_path_buf(),
            gemini_home,
        });
        let config = SessionGraphConfig::isolated(tmp.path().join("index.db"));

        let empty = flock_sessiongraph::write::ExistingIndex::new();
        let fresh = SessionSourceScanner::scan_for_index(&scanner, &config, Some(&empty));
        assert_eq!(fresh.health, flock_sessiongraph::ScanHealth::Ok);
        assert!(fresh.issues.is_empty());

        let unknown = SessionSourceScanner::scan_for_index(&scanner, &config, None);
        assert_eq!(unknown.health, flock_sessiongraph::ScanHealth::Partial);
        assert!(unknown.issues.iter().any(|issue| {
            issue.path == missing_brain
                && issue.health == flock_sessiongraph::ScanHealth::RootMissing
        }));

        let missing_source = missing_brain
            .join("lost")
            .join(".system_generated")
            .join("logs")
            .join("transcript.jsonl");
        let mut previous = flock_sessiongraph::write::ExistingIndex::new();
        previous.insert(
            "antigravity:lost".to_owned(),
            flock_sessiongraph::write::ExistingSession {
                id: "lost".to_owned(),
                source: "antigravity".to_owned(),
                workspace: String::new(),
                source_key: flock_sessiongraph::write::normalize_source_key(
                    &missing_source.to_string_lossy(),
                ),
                source_path: missing_source.to_string_lossy().into_owned(),
                mtime: 0,
                size: 0,
            },
        );
        let degraded = SessionSourceScanner::scan_for_index(&scanner, &config, Some(&previous));
        assert_eq!(degraded.health, flock_sessiongraph::ScanHealth::Partial);
        assert_eq!(degraded.issues.len(), 1);
        assert_eq!(degraded.issues[0].path, missing_brain);
        assert_eq!(
            degraded.issues[0].health,
            flock_sessiongraph::ScanHealth::RootMissing
        );
    }
}
