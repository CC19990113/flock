//! [`GrokSessionScanner`] implementing [`flock_sessiongraph::SessionSourceScanner`].
//!
//! Discovers Grok Build (formerly Cursor) sessions from two tiers:
//! 1. **Primary (CLI JSONL)**: `<cursor_dir>/projects/*/agent-transcripts/<id>/<id>.jsonl`
//!    (plus subagent `.../subagents/<subId>.jsonl` and legacy `agent-transcripts/<id>.jsonl`),
//!    resolving `cwd` via `repo.json`, `acp-sessions/*/meta.json`, or slug decode.
//! 2. **Secondary (strictly read-only `SQLITE_OPEN_READ_ONLY`)**:
//!    `Cursor/User/workspaceStorage/*/workspace.json` + `state.vscdb` (`composer.composerData`)
//!    and `Cursor/User/globalStorage/state.vscdb` (`cursorDiskKV`: `composerData:<id>`,
//!    `bubbleId:<id>:<bubbleId>`), gracefully skipping missing/locked/encrypted DBs and
//!    deduplicating any session ID already seen in JSONL.

use crate::layout::{GROK_DISPLAY_NAME, GROK_PEER_ID, GrokLayout, validate_session_id};
use crate::session_log::{
    AcpSessionMeta, extract_work_record_from_grok_log, global_vscdb_has_composer,
    grok_fallback_id, load_acp_session_metadata, parse_grok_log_file, resolve_project_cwd,
    scan_global_vscdb_composers, scan_workspace_storage_composers, to_parsed_session,
};
use flock_sessiongraph::{
    DiscoveredPayload, DiscoveredSession, DiscoveredWorkspace, ParseLimits, ParsedEntry,
    ParsedSession, SessionGraphConfig, SessionSourceScanner, WorkRecordRequest, WorkRecordResult,
};
use serde_json::Value;
use std::collections::{HashMap, HashSet};
use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

const MAX_TRANSCRIPTS_WALK_DEPTH: u32 = 4;

/// First-class Grok Build (Cursor) scanner for Flock SessionGraph.
#[derive(Debug, Default)]
pub struct GrokSessionScanner {
    /// Optional explicit layout (used in hermetic tests or custom `$CURSOR_CONFIG_DIR`).
    layout: Option<GrokLayout>,
}

impl GrokSessionScanner {
    /// Creates a scanner resolving `$CURSOR_CONFIG_DIR` / `~/.cursor` and `Cursor` user-data
    /// directory from environment variables.
    pub fn new() -> Self {
        Self::default()
    }

    /// Creates a scanner pinned to an explicit [`GrokLayout`].
    pub fn with_layout(layout: GrokLayout) -> Self {
        Self {
            layout: Some(layout),
        }
    }

    fn resolve_layout(&self) -> GrokLayout {
        self.layout.clone().unwrap_or_else(GrokLayout::from_env)
    }
}

impl SessionSourceScanner for GrokSessionScanner {
    fn source_id(&self) -> &'static str {
        GROK_PEER_ID
    }

    fn display_name(&self) -> &'static str {
        GROK_DISPLAY_NAME
    }

    fn root_path(&self, _config: &SessionGraphConfig) -> Option<PathBuf> {
        Some(self.resolve_layout().projects_dir())
    }

    fn scan(&self, _config: &SessionGraphConfig) -> Vec<DiscoveredSession> {
        let layout = self.resolve_layout();
        scan_grok_sessions_with_layout(&layout)
    }

    fn scan_workspaces(&self, _config: &SessionGraphConfig) -> Vec<DiscoveredWorkspace> {
        let layout = self.resolve_layout();
        scan_grok_registered_workspaces(&layout)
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
        let (acp_by_id, _) = load_acp_session_metadata(&layout.cursor_dir);
        let parsed = parse_grok_log_file(&discovered.file_path)?;
        let acp_meta = parsed
            .session_id
            .as_deref()
            .and_then(|sid| acp_by_id.get(sid))
            .or_else(|| acp_by_id.get(&discovered.id_fallback));
        let ws_fallback = acp_meta
            .and_then(|m| m.cwd.as_deref())
            .filter(|s| !s.trim().is_empty())
            .unwrap_or(&discovered.workspace_fallback);
        let title_fallback = acp_meta.and_then(|m| m.title.as_deref());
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
        if let Some(jsonl) = locate_grok_session_log(&layout.cursor_dir, session_id) {
            return Some(jsonl);
        }
        let global_db = layout.global_state_db_path();
        if global_vscdb_has_composer(&global_db, session_id.trim()) {
            return Some(global_db);
        }
        None
    }

    fn extract_work_record(
        &self,
        source_path: &Path,
        req: &WorkRecordRequest,
    ) -> flock_sessiongraph::Result<Option<WorkRecordResult>> {
        extract_work_record_from_grok_log(source_path, req)
    }
}

/// Scans only `<cursor_dir>/projects/*/agent-transcripts/**/*.jsonl` (primary CLI transcripts).
pub fn scan_grok_sessions(cursor_dir: &Path) -> Vec<DiscoveredSession> {
    let (acp_by_id, acp_by_slug) = load_acp_session_metadata(cursor_dir);
    scan_grok_jsonl_projects(cursor_dir, &acp_by_id, &acp_by_slug)
}

/// Scans both primary CLI JSONL transcripts and secondary read-only GUI `state.vscdb` stores.
pub fn scan_grok_sessions_with_layout(layout: &GrokLayout) -> Vec<DiscoveredSession> {
    let (acp_by_id, acp_by_slug) = load_acp_session_metadata(&layout.cursor_dir);
    let mut found = scan_grok_jsonl_projects(&layout.cursor_dir, &acp_by_id, &acp_by_slug);

    let mut seen_ids: HashSet<String> = found.iter().map(|d| d.id_fallback.clone()).collect();

    // Secondary: strictly read-only GUI `workspaceStorage` + `globalStorage/state.vscdb`.
    let ws_meta = scan_workspace_storage_composers(&layout.user_data_dir);
    let global_db_path = layout.global_state_db_path();
    let global_db_dir = layout.global_storage_dir();
    let limits = ParseLimits {
        max_entry_chars: flock_sessiongraph::DEFAULT_MAX_ENTRY_CHARS,
        tool_call_chars: flock_sessiongraph::DEFAULT_TOOL_CALL_CHARS,
    };

    let global_sessions =
        scan_global_vscdb_composers(&global_db_path, &ws_meta, &seen_ids, &limits);
    for gs in global_sessions {
        let sid = gs.parsed_session.id.clone();
        if !seen_ids.insert(sid.clone()) {
            continue;
        }
        let workspace_fallback = gs.parsed_session.cwd.clone();
        let mtime = gs
            .parsed_session
            .last_at
            .max(gs.parsed_session.created_at);
        let size = gs.payload_bytes as i64;
        found.push(DiscoveredSession {
            source: GROK_PEER_ID,
            source_path: format!("cursor-vscdb://global/{sid}"),
            session_dir: global_db_dir.clone(),
            file_path: global_db_path.clone(),
            workspace_fallback,
            id_fallback: sid,
            mtime,
            size,
            payload: DiscoveredPayload::Preparsed(gs.parsed_session),
        });
    }

    // Also include workspace-only composer metadata when globalStorage lacked `composerData:<id>`.
    for (cid, meta) in ws_meta {
        if !seen_ids.insert(cid.clone()) {
            continue;
        }
        let mtime = meta.last_updated_at.max(meta.created_at);
        let mut entries = Vec::new();
        if let Some(ref t) = meta.title {
            entries.push(ParsedEntry {
                seq: 0,
                time: mtime,
                turn: None,
                kind: "title",
                text: t.clone(),
                clipped: false,
            });
        }
        let parsed_session = ParsedSession {
            id: cid.clone(),
            cwd: meta.cwd.clone(),
            created_at: meta.created_at.max(0),
            last_at: mtime.max(0),
            title: meta.title.clone(),
            parent_session: None,
            origin: Some(GROK_PEER_ID.to_owned()),
            agent_preset: None,
            turns: 0,
            entries,
        };
        let ws_dir = meta
            .db_path
            .parent()
            .unwrap_or_else(|| Path::new("."))
            .to_path_buf();
        let size = meta.title.as_deref().map_or(0, str::len) as i64 + meta.cwd.len() as i64;
        found.push(DiscoveredSession {
            source: GROK_PEER_ID,
            source_path: format!("cursor-vscdb://workspace/{}/{}", meta.workspace_dir_name, cid),
            session_dir: ws_dir,
            file_path: meta.db_path,
            workspace_fallback: meta.cwd,
            id_fallback: cid,
            mtime,
            size,
            payload: DiscoveredPayload::Preparsed(parsed_session),
        });
    }

    found.sort_by(|a, b| a.source_path.cmp(&b.source_path));
    found
}

fn scan_grok_jsonl_projects(
    cursor_dir: &Path,
    acp_by_id: &HashMap<String, AcpSessionMeta>,
    acp_by_slug: &HashMap<String, String>,
) -> Vec<DiscoveredSession> {
    let projects_root = cursor_dir.join("projects");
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
        let transcripts_dir = project_dir.join("agent-transcripts");
        if !transcripts_dir.is_dir() {
            continue;
        }
        let resolved_cwd = resolve_project_cwd(&project_dir, &project_slug, acp_by_slug);
        collect_grok_jsonl_files(
            &transcripts_dir,
            &resolved_cwd,
            acp_by_id,
            MAX_TRANSCRIPTS_WALK_DEPTH,
            &mut found,
        );
    }

    found.sort_by(|a, b| a.file_path.cmp(&b.file_path));
    found
}

fn collect_grok_jsonl_files(
    dir: &Path,
    project_cwd: &str,
    acp_by_id: &HashMap<String, AcpSessionMeta>,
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
                collect_grok_jsonl_files(&path, project_cwd, acp_by_id, depth - 1, out);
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
        let id_fallback = grok_fallback_id(&path);
        let workspace_fallback = acp_by_id
            .get(&id_fallback)
            .and_then(|m| m.cwd.as_deref())
            .filter(|s| !s.trim().is_empty())
            .unwrap_or(project_cwd)
            .to_owned();

        out.push(DiscoveredSession {
            source: GROK_PEER_ID,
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

/// Locates a Grok Build `.jsonl` transcript for `session_id` under
/// `<cursor_dir>/projects/*/agent-transcripts/`. Rejects path traversal segments.
pub fn locate_grok_session_log(cursor_dir: &Path, session_id: &str) -> Option<PathBuf> {
    if !validate_session_id(session_id) {
        return None;
    }
    let trimmed = session_id.trim();
    let projects_root = cursor_dir.join("projects");
    let projects = fs::read_dir(&projects_root).ok()?;
    for project in projects.flatten() {
        if !project.file_type().map(|t| t.is_dir()).unwrap_or(false) {
            continue;
        }
        let name = project.file_name().to_string_lossy().into_owned();
        if name.starts_with('.') {
            continue;
        }
        let transcripts_dir = project.path().join("agent-transcripts");
        if !transcripts_dir.is_dir() {
            continue;
        }
        // Fast path: `<transcripts_dir>/<id>/<id>.jsonl` or `<transcripts_dir>/<id>.jsonl`
        let nested = transcripts_dir.join(trimmed).join(format!("{trimmed}.jsonl"));
        if nested.is_file() {
            return Some(nested);
        }
        let legacy = transcripts_dir.join(format!("{trimmed}.jsonl"));
        if legacy.is_file() {
            return Some(legacy);
        }
        if let Some(found) = walk_grok_for_session(&transcripts_dir, MAX_TRANSCRIPTS_WALK_DEPTH, trimmed) {
            return Some(found);
        }
    }
    None
}

fn walk_grok_for_session(dir: &Path, depth: u32, session_id: &str) -> Option<PathBuf> {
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
                && let Some(found) = walk_grok_for_session(&path, depth - 1, session_id)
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
        if grok_fallback_id(&path) == session_id {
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

fn decode_cursor_folder_uri(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let rest = if let Some(r) = trimmed.strip_prefix("file://") {
        r
    } else if trimmed.starts_with('/') {
        return Some(trimmed.to_owned());
    } else {
        return None;
    };
    let path_part = rest.strip_prefix("localhost").unwrap_or(rest);
    let bytes = path_part.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let (Some(h), Some(l)) = (
                (bytes[i + 1] as char).to_digit(16),
                (bytes[i + 2] as char).to_digit(16),
            )
        {
            out.push((h * 16 + l) as u8);
            i += 3;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    let decoded = String::from_utf8(out).ok()?;
    let decoded = decoded.trim();
    if decoded.is_empty() {
        None
    } else {
        Some(decoded.to_owned())
    }
}

/// Strictly read-only scan of existing Cursor / Grok Build workspaces from
/// `workspaceStorage/*/workspace.json` and `<cursor_dir>/projects/*`.
pub fn scan_grok_registered_workspaces(layout: &GrokLayout) -> Vec<DiscoveredWorkspace> {
    let mut by_key: HashMap<String, DiscoveredWorkspace> = HashMap::new();
    let mut record = |workspace: &str, updated_at: i64| {
        let trimmed = workspace.trim();
        if trimmed.is_empty() || !Path::new(trimmed).is_dir() {
            return;
        }
        let key = trimmed.replace('\\', "/").trim_end_matches('/').to_owned();
        let entry = by_key.entry(key).or_insert_with(|| DiscoveredWorkspace {
            source: GROK_PEER_ID,
            workspace: trimmed.to_owned(),
            name: Path::new(trimmed)
                .file_name()
                .map(|n| n.to_string_lossy().into_owned()),
            updated_at: 0,
        });
        if updated_at > entry.updated_at {
            entry.updated_at = updated_at;
        }
    };

    let ws_storage = layout.workspace_storage_dir();
    if let Ok(entries) = fs::read_dir(&ws_storage) {
        for entry in entries.flatten() {
            let ws_json = entry.path().join("workspace.json");
            if !ws_json.is_file() {
                continue;
            }
            let mtime = fs::metadata(&ws_json).map(|m| mtime_millis(&m)).unwrap_or(0);
            let Ok(raw) = fs::read_to_string(&ws_json) else {
                continue;
            };
            let Ok(val) = serde_json::from_str::<Value>(&raw) else {
                continue;
            };
            if let Some(folder) = val.get("folder").and_then(Value::as_str)
                && let Some(decoded) = decode_cursor_folder_uri(folder)
            {
                record(&decoded, mtime);
            }
        }
    }

    let (_, acp_by_slug) = load_acp_session_metadata(&layout.cursor_dir);
    let projects_dir = layout.projects_dir();
    if let Ok(entries) = fs::read_dir(&projects_dir) {
        for entry in entries.flatten() {
            if !entry.file_type().map(|t| t.is_dir()).unwrap_or(false) {
                continue;
            }
            let project_dir = entry.path();
            let slug = entry.file_name().to_string_lossy().into_owned();
            if slug.starts_with('.') {
                continue;
            }
            let cwd = resolve_project_cwd(&project_dir, &slug, &acp_by_slug);
            if !cwd.trim().is_empty() {
                let mtime = fs::metadata(&project_dir)
                    .map(|m| mtime_millis(&m))
                    .unwrap_or(0);
                record(&cwd, mtime);
            }
        }
    }

    let mut out: Vec<DiscoveredWorkspace> = by_key.into_values().collect();
    out.sort_by(|a, b| a.workspace.cmp(&b.workspace));
    out
}
