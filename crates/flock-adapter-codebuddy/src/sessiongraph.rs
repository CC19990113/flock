//! [`CodeBuddySessionScanner`] implementing [`flock_sessiongraph::SessionSourceScanner`].
//!
//! Provides ONE unified scanner (`source_id = "codebuddy"`) shared across both CodeBuddy peers
//! so `~/.codebuddy/codebuddy.db` + `~/.codebuddy/projects/**/*.jsonl` are never indexed multiple
//! times:
//! 1. **Primary (Tencent JSONL)**: `<codebuddy_home>/projects/<slug>/<session_id>.jsonl`
//! 2. **Secondary (strictly read-only `SQLITE_OPEN_READ_ONLY`)**: `<codebuddy_home>/codebuddy.db`
//!    (`conversations` & `conversation_runtime_sources`), enriching JSONL metadata and emitting
//!    DB-only conversations while deduplicating against JSONL session IDs and `runtime_session_id`s.

use crate::layout::{
    CODEBUDDY_SESSIONGRAPH_DISPLAY_NAME, CODEBUDDY_SESSIONGRAPH_SOURCE_ID, CodeBuddyLayout,
    validate_session_id,
};
use crate::session_log::{
    CodeBuddyDbSnapshot, codebuddy_db_has_conversation, codebuddy_fallback_id,
    decode_workspace_slug, extract_work_record_from_codebuddy_log, parse_codebuddy_log_file,
    read_codebuddy_db_snapshot, to_parsed_session,
};
use flock_sessiongraph::{
    DiscoveredPayload, DiscoveredSession, DiscoveredWorkspace, ParseLimits, ParsedEntry,
    ParsedSession, SessionGraphConfig, SessionSourceScanner, WorkRecordRequest, WorkRecordResult,
};
use std::collections::HashSet;
use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

const MAX_PROJECT_WALK_DEPTH: u32 = 6;

/// Unified CodeBuddy scanner for Flock SessionGraph (`source_id = "codebuddy"`).
#[derive(Debug, Default)]
pub struct CodeBuddySessionScanner {
    /// Optional explicit layout (used in hermetic tests or custom `$CODEBUDDY_HOME`).
    layout: Option<CodeBuddyLayout>,
}

impl CodeBuddySessionScanner {
    /// Creates a scanner resolving `$CODEBUDDY_HOME` / `~/.codebuddy` from environment variables.
    pub fn new() -> Self {
        Self::default()
    }

    /// Creates a scanner pinned to an explicit [`CodeBuddyLayout`].
    pub fn with_layout(layout: CodeBuddyLayout) -> Self {
        Self {
            layout: Some(layout),
        }
    }

    fn resolve_layout(&self) -> CodeBuddyLayout {
        self.layout.clone().unwrap_or_else(CodeBuddyLayout::from_env)
    }
}

impl SessionSourceScanner for CodeBuddySessionScanner {
    fn source_id(&self) -> &'static str {
        CODEBUDDY_SESSIONGRAPH_SOURCE_ID
    }

    fn display_name(&self) -> &'static str {
        CODEBUDDY_SESSIONGRAPH_DISPLAY_NAME
    }

    fn root_path(&self, _config: &SessionGraphConfig) -> Option<PathBuf> {
        Some(self.resolve_layout().projects_dir())
    }

    fn scan(&self, _config: &SessionGraphConfig) -> Vec<DiscoveredSession> {
        let layout = self.resolve_layout();
        scan_codebuddy_sessions_with_layout(&layout)
    }

    fn scan_workspaces(&self, _config: &SessionGraphConfig) -> Vec<DiscoveredWorkspace> {
        let projects_dir = self.resolve_layout().projects_dir();
        let Ok(entries) = fs::read_dir(&projects_dir) else {
            return Vec::new();
        };
        let mut out = Vec::new();
        let mut seen = HashSet::new();
        for entry in entries.flatten() {
            if !entry.file_type().map(|t| t.is_dir()).unwrap_or(false) {
                continue;
            }
            let slug = entry.file_name().to_string_lossy().into_owned();
            if slug.starts_with('.') {
                continue;
            }
            let decoded = decode_workspace_slug(&slug);
            let trimmed = decoded.trim();
            if trimmed.is_empty() || !Path::new(trimmed).is_dir() {
                continue;
            }
            let norm = trimmed.replace('\\', "/").trim_end_matches('/').to_owned();
            if !seen.insert(norm) {
                continue;
            }
            let updated_at = fs::metadata(entry.path())
                .ok()
                .and_then(|m| m.modified().ok())
                .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                .map(|d| d.as_millis() as i64)
                .unwrap_or(0);
            out.push(DiscoveredWorkspace {
                source: CODEBUDDY_SESSIONGRAPH_SOURCE_ID,
                workspace: trimmed.to_owned(),
                name: Path::new(trimmed)
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned()),
                updated_at,
            });
        }
        out.sort_by(|a, b| a.workspace.cmp(&b.workspace));
        out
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
        let db_snap = read_codebuddy_db_snapshot(&layout.db_path());
        let parsed = parse_codebuddy_log_file(&discovered.file_path)?;

        let sid = parsed
            .session_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(&discovered.id_fallback);
        let db_conv = lookup_db_conversation(&db_snap, sid);

        let ws_fallback = db_conv
            .map(|c| c.cwd.as_str())
            .filter(|s| !s.trim().is_empty())
            .unwrap_or(&discovered.workspace_fallback);
        let title_fallback = db_conv.and_then(|c| c.title.as_deref());

        Ok(to_parsed_session(
            &parsed,
            &discovered.id_fallback,
            ws_fallback,
            title_fallback,
            discovered.mtime,
            limits,
        ))
    }

    fn locate_session_log(&self, _config: &SessionGraphConfig, session_id: &str) -> Option<PathBuf> {
        if !validate_session_id(session_id) {
            return None;
        }
        let layout = self.resolve_layout();
        locate_codebuddy_session_or_db(&layout, session_id)
    }

    fn extract_work_record(
        &self,
        source_path: &Path,
        req: &WorkRecordRequest,
    ) -> flock_sessiongraph::Result<Option<WorkRecordResult>> {
        extract_work_record_from_codebuddy_log(source_path, req)
    }
}

/// Scans `<codebuddy_home>/projects/**/*.jsonl` (primary CLI & IDE transcripts).
pub fn scan_codebuddy_sessions(codebuddy_home: &Path) -> Vec<DiscoveredSession> {
    let layout = CodeBuddyLayout::from_codebuddy_home(codebuddy_home);
    let db_snap = read_codebuddy_db_snapshot(&layout.db_path());
    scan_codebuddy_jsonl_projects(codebuddy_home, &db_snap)
}

/// Scans both `<codebuddy_home>/projects/**/*.jsonl` and strictly read-only `<codebuddy_home>/codebuddy.db`,
/// deduplicating any conversation ID / `runtime_session_id` already backed by JSONL.
pub fn scan_codebuddy_sessions_with_layout(layout: &CodeBuddyLayout) -> Vec<DiscoveredSession> {
    let db_path = layout.db_path();
    let db_snap = read_codebuddy_db_snapshot(&db_path);
    let mut found = scan_codebuddy_jsonl_projects(&layout.codebuddy_home, &db_snap);

    let mut seen_ids: HashSet<String> = HashSet::new();
    for d in &found {
        seen_ids.insert(d.id_fallback.clone());
        if let Some(conv_id) = db_snap.runtime_to_conv_id.get(&d.id_fallback) {
            seen_ids.insert(conv_id.clone());
        }
        if let Some(rt_id) = db_snap.conv_to_runtime_id.get(&d.id_fallback) {
            seen_ids.insert(rt_id.clone());
        }
    }

    for conv in &db_snap.conversations {
        if seen_ids.contains(&conv.id)
            || conv
                .runtime_session_id
                .as_deref()
                .is_some_and(|rt| seen_ids.contains(rt))
        {
            continue;
        }
        seen_ids.insert(conv.id.clone());

        let mtime = conv.last_message_at.max(conv.created_at);
        let mut entries = Vec::new();
        if let Some(ref title) = conv.title
            && !title.trim().is_empty()
        {
            entries.push(ParsedEntry {
                seq: 0,
                time: mtime,
                turn: None,
                kind: "title",
                text: title.clone(),
                clipped: false,
            });
        }
        let parsed_session = ParsedSession {
            id: conv.id.clone(),
            cwd: conv.cwd.clone(),
            created_at: conv.created_at.max(0),
            last_at: mtime.max(0),
            title: conv.title.clone(),
            parent_session: None,
            origin: Some(CODEBUDDY_SESSIONGRAPH_SOURCE_ID.to_owned()),
            agent_preset: None,
            turns: 0,
            entries,
        };
        let size = conv.title.as_deref().map_or(0, str::len) as i64 + conv.cwd.len() as i64;
        found.push(DiscoveredSession {
            source: CODEBUDDY_SESSIONGRAPH_SOURCE_ID,
            source_path: format!("codebuddy-db://conversations/{}", conv.id),
            session_dir: layout.codebuddy_home.clone(),
            file_path: db_path.clone(),
            workspace_fallback: conv.cwd.clone(),
            id_fallback: conv.id.clone(),
            mtime,
            size,
            payload: DiscoveredPayload::Preparsed(parsed_session),
        });
    }

    found.sort_by(|a, b| a.source_path.cmp(&b.source_path));
    found
}

fn scan_codebuddy_jsonl_projects(
    codebuddy_home: &Path,
    db_snap: &CodeBuddyDbSnapshot,
) -> Vec<DiscoveredSession> {
    let projects_root = codebuddy_home.join("projects");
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
        let project_dir = project.path();
        let slug_cwd = decode_workspace_slug(&project_slug);
        collect_codebuddy_jsonl_files(
            &project_dir,
            &slug_cwd,
            db_snap,
            MAX_PROJECT_WALK_DEPTH,
            &mut found,
        );
    }

    found.sort_by(|a, b| a.file_path.cmp(&b.file_path));
    found
}

fn collect_codebuddy_jsonl_files(
    dir: &Path,
    slug_cwd: &str,
    db_snap: &CodeBuddyDbSnapshot,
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
                collect_codebuddy_jsonl_files(&path, slug_cwd, db_snap, depth - 1, out);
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
        let id_fallback = codebuddy_fallback_id(&path);
        let workspace_fallback = lookup_db_conversation(db_snap, &id_fallback)
            .map(|c| c.cwd.as_str())
            .filter(|s| !s.trim().is_empty())
            .unwrap_or(slug_cwd)
            .to_owned();

        out.push(DiscoveredSession {
            source: CODEBUDDY_SESSIONGRAPH_SOURCE_ID,
            source_path: path.to_string_lossy().into_owned(),
            session_dir: dir.to_path_buf(),
            file_path: path.clone(),
            workspace_fallback,
            id_fallback,
            mtime: mtime_millis(&metadata),
            size: metadata.len() as i64,
            payload: DiscoveredPayload::File(path),
        });
    }
}

/// Locates a CodeBuddy `.jsonl` transcript for `session_id` under `<codebuddy_home>/projects/`.
/// Rejects path traversal segments.
pub fn locate_codebuddy_session_log(codebuddy_home: &Path, session_id: &str) -> Option<PathBuf> {
    if !validate_session_id(session_id) {
        return None;
    }
    let trimmed = session_id.trim();
    let projects_root = codebuddy_home.join("projects");
    walk_codebuddy_for_session(&projects_root, MAX_PROJECT_WALK_DEPTH, trimmed)
}

fn locate_codebuddy_session_or_db(layout: &CodeBuddyLayout, session_id: &str) -> Option<PathBuf> {
    if let Some(jsonl) = locate_codebuddy_session_log(&layout.codebuddy_home, session_id) {
        return Some(jsonl);
    }
    let db_path = layout.db_path();
    let db_snap = read_codebuddy_db_snapshot(&db_path);
    if let Some(rt_id) = db_snap.conv_to_runtime_id.get(session_id.trim())
        && validate_session_id(rt_id)
        && let Some(jsonl) = locate_codebuddy_session_log(&layout.codebuddy_home, rt_id)
    {
        return Some(jsonl);
    }
    if codebuddy_db_has_conversation(&db_path, session_id.trim()) {
        return Some(db_path);
    }
    None
}

fn lookup_db_conversation<'a>(
    db_snap: &'a CodeBuddyDbSnapshot,
    session_id: &str,
) -> Option<&'a crate::session_log::CodeBuddyDbConversation> {
    db_snap.by_id.get(session_id).or_else(|| {
        db_snap
            .runtime_to_conv_id
            .get(session_id)
            .and_then(|cid| db_snap.by_id.get(cid))
    })
}

fn walk_codebuddy_for_session(dir: &Path, depth: u32, session_id: &str) -> Option<PathBuf> {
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
                && let Some(found) = walk_codebuddy_for_session(&path, depth - 1, session_id)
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
        if codebuddy_fallback_id(&path) == session_id {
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
