//! [`WorkBuddySessionScanner`] implementing [`flock_sessiongraph::SessionSourceScanner`]
//! for both `"workbuddy"` (`~/.workbuddy`) and `"workbuddy_ai"` (`~/.workbuddy-ai`).
//!
//! Combines:
//! 1. Incremental scan of `<workbuddy_home>/projects/<slug>/<session_id>.jsonl`
//! 2. Strictly read-only `workbuddy.db` (`sessions` table: `id, cwd, title, custom_title,
//!    created_at, updated_at`) for title/cwd enrichment and DB-only session indexing.
//! 3. Safe `locate_session_log` (rejecting path traversal) and on-demand `WorkRecordResult`.

use crate::layout::{WorkBuddyLayout, WorkBuddyVariant, validate_session_id};
use crate::session_log::{
    WorkBuddyDbSessionMeta, db_meta_to_parsed_session, decode_workspace_slug,
    extract_work_record_from_workbuddy_log, parse_workbuddy_log_file, scan_workbuddy_db_sessions,
    to_parsed_session, workbuddy_fallback_id,
};
use flock_sessiongraph::{
    DiscoveredPayload, DiscoveredSession, ParseLimits, ParsedSession, SessionGraphConfig,
    SessionSourceScanner, WorkRecordRequest, WorkRecordResult,
};
use std::collections::{HashMap, HashSet};
use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

const MAX_PROJECT_WALK_DEPTH: u32 = 4;

/// Parameterized SessionGraph scanner for `"workbuddy"` (Domestic) and `"workbuddy_ai"` (International).
#[derive(Debug, Clone)]
pub struct WorkBuddySessionScanner {
    variant: WorkBuddyVariant,
    layout: Option<WorkBuddyLayout>,
}

impl WorkBuddySessionScanner {
    /// Creates a scanner for `variant` resolving `$WORKBUDDY_HOME` / `$WORKBUDDY_AI_HOME` from env.
    pub const fn new(variant: WorkBuddyVariant) -> Self {
        Self {
            variant,
            layout: None,
        }
    }

    pub const fn domestic() -> Self {
        Self::new(WorkBuddyVariant::Domestic)
    }

    pub const fn international() -> Self {
        Self::new(WorkBuddyVariant::International)
    }

    /// Returns boxed scanners for both `"workbuddy"` and `"workbuddy_ai"`.
    pub fn all_boxed() -> Vec<Box<dyn SessionSourceScanner>> {
        vec![
            Box::new(Self::domestic()),
            Box::new(Self::international()),
        ]
    }

    /// Creates a scanner pinned to an explicit [`WorkBuddyLayout`] (for hermetic tests).
    pub fn with_layout(layout: WorkBuddyLayout) -> Self {
        Self {
            variant: layout.variant,
            layout: Some(layout),
        }
    }

    fn resolve_layout(&self) -> WorkBuddyLayout {
        self.layout
            .clone()
            .unwrap_or_else(|| WorkBuddyLayout::from_env(self.variant))
    }
}

impl SessionSourceScanner for WorkBuddySessionScanner {
    fn source_id(&self) -> &'static str {
        self.variant.source_id()
    }

    fn display_name(&self) -> &'static str {
        self.variant.display_name()
    }

    fn root_path(&self, _config: &SessionGraphConfig) -> Option<PathBuf> {
        Some(self.resolve_layout().projects_dir())
    }

    fn scan(&self, _config: &SessionGraphConfig) -> Vec<DiscoveredSession> {
        let layout = self.resolve_layout();
        scan_workbuddy_sessions_with_layout(&layout)
    }

    fn parse(
        &self,
        discovered: &DiscoveredSession,
        limits: &ParseLimits,
    ) -> Result<ParsedSession, String> {
        if let DiscoveredPayload::Preparsed(ref session) = discovered.payload {
            return Ok(session.clone());
        }
        let layout = self.resolve_layout();
        let db_meta_map = scan_workbuddy_db_sessions(&layout.workbuddy_db_path());
        let parsed = parse_workbuddy_log_file(&discovered.file_path)?;
        let sid_key = parsed
            .session_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(&discovered.id_fallback);
        let db_meta = db_meta_map
            .get(sid_key)
            .or_else(|| db_meta_map.get(&discovered.id_fallback));

        Ok(to_parsed_session(
            self.variant.source_id(),
            &parsed,
            db_meta,
            &discovered.id_fallback,
            &discovered.workspace_fallback,
            discovered.mtime,
            limits,
        ))
    }

    fn locate_session_log(&self, _config: &SessionGraphConfig, session_id: &str) -> Option<PathBuf> {
        if !validate_session_id(session_id) {
            return None;
        }
        let layout = self.resolve_layout();
        locate_workbuddy_session_log(&layout.workbuddy_home, session_id)
    }

    fn extract_work_record(
        &self,
        source_path: &Path,
        req: &WorkRecordRequest,
    ) -> flock_sessiongraph::Result<Option<WorkRecordResult>> {
        extract_work_record_from_workbuddy_log(self.variant.source_id(), source_path, req)
    }
}

/// Scans `<workbuddy_home>/projects/<slug>/<session_id>.jsonl` and strictly read-only
/// `<workbuddy_home>/workbuddy.db` (`sessions` table).
pub fn scan_workbuddy_sessions_with_layout(layout: &WorkBuddyLayout) -> Vec<DiscoveredSession> {
    let source_id = layout.variant.source_id();
    let db_path = layout.workbuddy_db_path();
    let db_meta = scan_workbuddy_db_sessions(&db_path);

    let mut found = scan_workbuddy_jsonl_projects(&layout.workbuddy_home, source_id, &db_meta);
    let mut seen_ids: HashSet<String> = found.iter().map(|d| d.id_fallback.clone()).collect();

    // Include DB-only sessions (no JSONL file yet) as Preparsed entries.
    for (sid, meta) in db_meta {
        if !seen_ids.insert(sid.clone()) {
            continue;
        }
        let parsed = db_meta_to_parsed_session(source_id, &meta);
        let mtime = parsed.last_at.max(parsed.created_at);
        let size = parsed.title.as_deref().map_or(0, str::len) as i64 + parsed.cwd.len() as i64;
        found.push(DiscoveredSession {
            source: source_id,
            source_path: format!("workbuddy-db://{source_id}/{sid}"),
            session_dir: layout.workbuddy_home.clone(),
            file_path: db_path.clone(),
            workspace_fallback: meta.cwd,
            id_fallback: sid,
            mtime,
            size,
            payload: DiscoveredPayload::Preparsed(parsed),
        });
    }

    found.sort_by(|a, b| a.source_path.cmp(&b.source_path));
    found
}

/// Scans only `<workbuddy_home>/projects/**/*.jsonl`.
pub fn scan_workbuddy_sessions(
    workbuddy_home: &Path,
    variant: WorkBuddyVariant,
) -> Vec<DiscoveredSession> {
    let db_meta = scan_workbuddy_db_sessions(&workbuddy_home.join("workbuddy.db"));
    scan_workbuddy_jsonl_projects(workbuddy_home, variant.source_id(), &db_meta)
}

fn scan_workbuddy_jsonl_projects(
    workbuddy_home: &Path,
    source_id: &'static str,
    db_meta: &HashMap<String, WorkBuddyDbSessionMeta>,
) -> Vec<DiscoveredSession> {
    let projects_root = workbuddy_home.join("projects");
    let projects = match fs::read_dir(&projects_root) {
        Ok(entries) => entries,
        Err(error) if error.kind() == ErrorKind::NotFound => return Vec::new(),
        Err(_) => return Vec::new(),
    };

    let mut found = Vec::new();
    for project in projects.flatten() {
        let is_dir = project.file_type().map(|t| t.is_dir()).unwrap_or(false);
        if !is_dir {
            continue;
        }
        let project_slug = project.file_name().to_string_lossy().into_owned();
        if project_slug.starts_with('.') {
            continue;
        }
        let decoded_cwd = decode_workspace_slug(&project_slug);
        collect_workbuddy_jsonl_files(
            &project.path(),
            source_id,
            &decoded_cwd,
            db_meta,
            MAX_PROJECT_WALK_DEPTH,
            &mut found,
        );
    }

    found.sort_by(|a, b| a.file_path.cmp(&b.file_path));
    found
}

fn collect_workbuddy_jsonl_files(
    dir: &Path,
    source_id: &'static str,
    decoded_cwd: &str,
    db_meta: &HashMap<String, WorkBuddyDbSessionMeta>,
    depth: u32,
    out: &mut Vec<DiscoveredSession>,
) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if name.starts_with('.') {
            continue;
        }
        let Ok(file_type) = entry.file_type() else {
            continue;
        };
        let path = entry.path();
        if file_type.is_dir() {
            if depth > 0 {
                collect_workbuddy_jsonl_files(
                    &path,
                    source_id,
                    decoded_cwd,
                    db_meta,
                    depth - 1,
                    out,
                );
            }
            continue;
        }
        if !file_type.is_file() {
            continue;
        }
        if path.extension().and_then(|e| e.to_str()) != Some("jsonl") {
            continue;
        }
        let Ok(metadata) = fs::metadata(&path) else {
            continue;
        };
        let id_fallback = workbuddy_fallback_id(&path);
        let db_entry = db_meta.get(&id_fallback);
        let workspace_fallback = db_entry
            .map(|m| m.cwd.as_str())
            .filter(|s| !s.trim().is_empty())
            .unwrap_or(decoded_cwd)
            .to_owned();
        let file_mtime = mtime_millis(&metadata);
        let mtime = db_entry
            .map(|m| m.updated_at.max(file_mtime))
            .unwrap_or(file_mtime);

        out.push(DiscoveredSession {
            source: source_id,
            source_path: path.to_string_lossy().into_owned(),
            session_dir: dir.to_path_buf(),
            file_path: path.clone(),
            workspace_fallback,
            id_fallback,
            mtime,
            size: metadata.len() as i64,
            payload: DiscoveredPayload::File(path),
        });
    }
}

/// Locates a WorkBuddy `.jsonl` transcript for `session_id` under `<workbuddy_home>/projects/`.
/// Rejects path traversal segments.
pub fn locate_workbuddy_session_log(workbuddy_home: &Path, session_id: &str) -> Option<PathBuf> {
    if !validate_session_id(session_id) {
        return None;
    }
    let trimmed = session_id.trim();
    let projects_root = workbuddy_home.join("projects");
    walk_workbuddy_for_session(&projects_root, MAX_PROJECT_WALK_DEPTH, trimmed)
}

fn walk_workbuddy_for_session(dir: &Path, depth: u32, session_id: &str) -> Option<PathBuf> {
    let entries = fs::read_dir(dir).ok()?;
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if name.starts_with('.') {
            continue;
        }
        let Ok(file_type) = entry.file_type() else {
            continue;
        };
        let path = entry.path();
        if file_type.is_dir() {
            if depth > 0
                && let Some(found) = walk_workbuddy_for_session(&path, depth - 1, session_id)
            {
                return Some(found);
            }
            continue;
        }
        if !file_type.is_file() {
            continue;
        }
        if path.extension().and_then(|e| e.to_str()) != Some("jsonl") {
            continue;
        }
        if workbuddy_fallback_id(&path) == session_id {
            return Some(path);
        }
    }
    None
}

fn mtime_millis(metadata: &fs::Metadata) -> i64 {
    metadata
        .modified()
        .ok()
        .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|duration| duration.as_millis() as i64)
        .unwrap_or(0)
}
