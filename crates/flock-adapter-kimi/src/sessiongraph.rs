//! [`KimiSessionScanner`] implementing [`flock_sessiongraph::SessionSourceScanner`].
//!
//! Strictly read-only multi-generation Kimi session discovery (`source_id = "kimi"`):
//! 1. **Primary (`MoonshotAI/kimi-code`, `<kimi_home>`)**:
//!    - Reads `<kimi_home>/session_index.jsonl` (`sessionId`, `sessionDir`, `workDir`)
//!    - Walks `<kimi_home>/sessions/<workDirKey>/<sid>/` (`state.json` + `agents/main/wire.jsonl`
//!      or fallback `wire.jsonl`)
//! 2. **Read-only legacy fallback (`MoonshotAI/kimi-cli`, `~/.kimi`)**:
//!    - Walks `<legacy_kimi_home>/sessions/<hash>/<sid>/{wire.jsonl, context.jsonl}`
//!    - Deduplicated against primary `<kimi_home>` session IDs (primary wins).

use crate::layout::{
    KIMI_SESSIONGRAPH_DISPLAY_NAME, KIMI_SESSIONGRAPH_SOURCE_ID, KimiLayout, validate_session_id,
};
use crate::session_log::{
    KimiIndexEntry, KimiSessionState, extract_work_record_from_kimi_log, fallback_title_from_text,
    kimi_fallback_id, parse_kimi_log_file, read_kimi_session_index, read_kimi_session_state,
    session_dir_from_log_path, to_parsed_session,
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

/// Lightweight local session summary returned by [`list_local_kimi_sessions`] for runtime listing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LocalKimiSessionInfo {
    pub session_id: String,
    pub title: Option<String>,
    pub workspace_path: Option<String>,
    pub updated_at_ms: i64,
    pub summary: Option<String>,
    pub log_path: PathBuf,
}

/// SessionGraph scanner for Kimi Code (`source_id = "kimi"`).
#[derive(Debug, Default)]
pub struct KimiSessionScanner {
    /// Optional explicit layout (used in hermetic tests or custom `$KIMI_CODE_HOME`).
    layout: Option<KimiLayout>,
}

impl KimiSessionScanner {
    /// Creates a scanner resolving `$KIMI_CODE_HOME` / `$KIMI_HOME` / `~/.kimi-code` from env.
    pub fn new() -> Self {
        Self::default()
    }

    /// Creates a scanner pinned to an explicit [`KimiLayout`].
    pub fn with_layout(layout: KimiLayout) -> Self {
        Self {
            layout: Some(layout),
        }
    }

    fn resolve_layout(&self) -> KimiLayout {
        self.layout.clone().unwrap_or_else(KimiLayout::from_env)
    }
}

impl SessionSourceScanner for KimiSessionScanner {
    fn source_id(&self) -> &'static str {
        KIMI_SESSIONGRAPH_SOURCE_ID
    }

    fn display_name(&self) -> &'static str {
        KIMI_SESSIONGRAPH_DISPLAY_NAME
    }

    fn root_path(&self, _config: &SessionGraphConfig) -> Option<PathBuf> {
        Some(self.resolve_layout().sessions_dir())
    }

    fn scan(&self, _config: &SessionGraphConfig) -> Vec<DiscoveredSession> {
        let layout = self.resolve_layout();
        scan_kimi_sessions_with_layout(&layout)
    }

    fn scan_workspaces(&self, _config: &SessionGraphConfig) -> Vec<DiscoveredWorkspace> {
        let layout = self.resolve_layout();
        scan_kimi_registered_workspaces(&layout.kimi_home)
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
        let index = read_kimi_session_index(&layout.kimi_home);
        let parsed = parse_kimi_log_file(&discovered.file_path)?;
        let session_dir = session_dir_from_log_path(&discovered.file_path)
            .unwrap_or_else(|| discovered.session_dir.clone());
        let state = read_kimi_session_state(&session_dir);

        let sid = state
            .as_ref()
            .and_then(|s| s.id.as_deref())
            .or(parsed.session_id.as_deref())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(&discovered.id_fallback);

        let index_cwd = index
            .get(sid)
            .map(|e| e.work_dir.as_str())
            .filter(|s| !s.trim().is_empty());
        let ws_fallback = state
            .as_ref()
            .and_then(|s| s.cwd.as_deref())
            .or(index_cwd)
            .unwrap_or(&discovered.workspace_fallback);
        let title_fallback = state
            .as_ref()
            .and_then(|s| s.title.as_deref())
            .or_else(|| state.as_ref().and_then(|s| s.last_prompt.as_deref()));

        let mut session = to_parsed_session(
            &parsed,
            sid,
            ws_fallback,
            title_fallback,
            discovered.mtime,
            limits,
        );
        if let Some(ref st) = state {
            if st.created_at > 0 && (session.created_at == 0 || st.created_at < session.created_at)
            {
                session.created_at = st.created_at;
            }
            if st.updated_at > session.last_at {
                session.last_at = st.updated_at;
            }
        }
        Ok(session)
    }

    fn locate_session_log(&self, _config: &SessionGraphConfig, session_id: &str) -> Option<PathBuf> {
        if !validate_session_id(session_id) {
            return None;
        }
        let layout = self.resolve_layout();
        locate_kimi_session_log(&layout, session_id)
    }

    fn extract_work_record(
        &self,
        source_path: &Path,
        req: &WorkRecordRequest,
    ) -> flock_sessiongraph::Result<Option<WorkRecordResult>> {
        extract_work_record_from_kimi_log(source_path, req)
    }
}

/// Scans `<kimi_home>` (and sibling `~/.kimi` legacy fallback) strictly read-only.
pub fn scan_kimi_sessions(kimi_home: &Path) -> Vec<DiscoveredSession> {
    let layout = KimiLayout::from_kimi_home(kimi_home);
    scan_kimi_sessions_with_layout(&layout)
}

/// Scans both primary `<layout.kimi_home>` and read-only legacy `<layout.legacy_kimi_home>`
/// sessions, deduplicating by `session_id` (primary takes precedence).
pub fn scan_kimi_sessions_with_layout(layout: &KimiLayout) -> Vec<DiscoveredSession> {
    let index = read_kimi_session_index(&layout.kimi_home);
    let mut found: Vec<DiscoveredSession> = Vec::new();
    let mut seen_ids: HashSet<String> = HashSet::new();

    // 1. Primary `<kimi_home>/sessions/<workDirKey>/<sid>/`
    let primary_dirs = collect_session_dirs(&layout.sessions_dir());
    for session_dir in primary_dirs {
        if let Some(disc) = discover_session_dir(&session_dir, &index, &mut seen_ids) {
            found.push(disc);
        }
    }

    // 2. Any session listed in `<kimi_home>/session_index.jsonl` pointing elsewhere on disk
    let mut idx_entries: Vec<&KimiIndexEntry> = index.values().collect();
    idx_entries.sort_by(|a, b| a.session_id.cmp(&b.session_id));
    for entry in idx_entries {
        if !validate_session_id(&entry.session_id) || seen_ids.contains(&entry.session_id) {
            continue;
        }
        if entry.session_dir.is_dir()
            && let Some(disc) = discover_session_dir(&entry.session_dir, &index, &mut seen_ids)
        {
            found.push(disc);
        }
    }

    // 3. Strictly read-only legacy fallback (`~/.kimi/sessions/<hash>/<sid>/`)
    if layout.legacy_kimi_home != layout.kimi_home {
        let legacy_dirs = collect_session_dirs(&layout.legacy_sessions_dir());
        for session_dir in legacy_dirs {
            if let Some(disc) = discover_session_dir(&session_dir, &index, &mut seen_ids) {
                found.push(disc);
            }
        }
    }

    found.sort_by(|a, b| a.source_path.cmp(&b.source_path));
    found
}

/// Lists local Kimi sessions (primary + legacy fallback) with titles, workspaces, and summaries
/// for [`crate::runtime::KimiRuntimeAdapter`].
pub fn list_local_kimi_sessions(layout: &KimiLayout) -> Vec<LocalKimiSessionInfo> {
    let index = read_kimi_session_index(&layout.kimi_home);
    let discovered = scan_kimi_sessions_with_layout(layout);
    let mut out = Vec::with_capacity(discovered.len());

    for d in discovered {
        let state = read_kimi_session_state(&d.session_dir);
        let (title, workspace, updated_at_ms, summary) = match &d.payload {
            DiscoveredPayload::Preparsed(p) => (
                p.title.clone(),
                (!p.cwd.trim().is_empty()).then(|| p.cwd.clone()),
                if p.last_at > 0 { p.last_at } else { d.mtime },
                state
                    .as_ref()
                    .and_then(|s| s.last_prompt.clone())
                    .or_else(|| p.title.clone()),
            ),
            DiscoveredPayload::File(path) => {
                let parsed = parse_kimi_log_file(path).ok();
                let ws = state
                    .as_ref()
                    .and_then(|s| s.cwd.clone())
                    .or_else(|| {
                        index
                            .get(&d.id_fallback)
                            .map(|e| e.work_dir.clone())
                            .filter(|s| !s.trim().is_empty())
                    })
                    .or_else(|| {
                        parsed
                            .as_ref()
                            .map(|p| p.cwd.clone())
                            .filter(|s| !s.trim().is_empty())
                    })
                    .or_else(|| {
                        (!d.workspace_fallback.trim().is_empty())
                            .then(|| d.workspace_fallback.clone())
                    });
                let title = state
                    .as_ref()
                    .and_then(|s| s.title.clone())
                    .or_else(|| parsed.as_ref().and_then(|p| p.title.clone()))
                    .or_else(|| {
                        parsed
                            .as_ref()
                            .and_then(|p| p.first_user_text.as_deref())
                            .and_then(fallback_title_from_text)
                    })
                    .or_else(|| {
                        state
                            .as_ref()
                            .and_then(|s| s.last_prompt.as_deref())
                            .and_then(fallback_title_from_text)
                    });
                let summary = parsed
                    .as_ref()
                    .and_then(|p| p.last_assistant_text.clone())
                    .or_else(|| state.as_ref().and_then(|s| s.last_prompt.clone()));
                let explicit_ts = state
                    .as_ref()
                    .map(|s| s.updated_at.max(s.created_at))
                    .unwrap_or(0)
                    .max(parsed.as_ref().map(|p| p.last_at).unwrap_or(0));
                let ts = if explicit_ts > 0 {
                    explicit_ts
                } else {
                    d.mtime
                };
                (title, ws, ts, summary)
            }
            DiscoveredPayload::FlockRoom { .. } => continue,
        };

        out.push(LocalKimiSessionInfo {
            session_id: d.id_fallback,
            title,
            workspace_path: workspace,
            updated_at_ms,
            summary,
            log_path: d.file_path,
        });
    }

    out
}

/// Locates a Kimi session log (`wire.jsonl` / `context.jsonl` / `state.json`) for `session_id`
/// across `session_index.jsonl`, `<kimi_home>/sessions`, and legacy `<legacy_kimi_home>/sessions`.
pub fn locate_kimi_session_log(layout: &KimiLayout, session_id: &str) -> Option<PathBuf> {
    if !validate_session_id(session_id) {
        return None;
    }
    let trimmed = session_id.trim();

    // 1. Direct lookup via `<kimi_home>/session_index.jsonl`
    let index = read_kimi_session_index(&layout.kimi_home);
    if let Some(entry) = index.get(trimmed)
        && entry.session_dir.is_dir()
        && let Some(log) = pick_session_log_file(&entry.session_dir)
    {
        return Some(log);
    }

    // 2. Walk `<kimi_home>/sessions/<workDirKey>/<sid>`
    for sdir in collect_session_dirs(&layout.sessions_dir()) {
        if session_dir_matches_id(&sdir, trimmed)
            && let Some(log) = pick_session_log_file(&sdir)
        {
            return Some(log);
        }
    }

    // 3. Read-only fallback: walk `<legacy_kimi_home>/sessions/<hash>/<sid>`
    if layout.legacy_kimi_home != layout.kimi_home {
        for sdir in collect_session_dirs(&layout.legacy_sessions_dir()) {
            if session_dir_matches_id(&sdir, trimmed)
                && let Some(log) = pick_session_log_file(&sdir)
            {
                return Some(log);
            }
        }
    }

    None
}

/// Resolves the best log file inside a single Kimi session directory:
/// `agents/main/wire.jsonl` -> `wire.jsonl` -> `context.jsonl` -> `state.json`.
pub fn pick_session_log_file(session_dir: &Path) -> Option<PathBuf> {
    let candidates = [
        session_dir.join("agents").join("main").join("wire.jsonl"),
        session_dir.join("wire.jsonl"),
        session_dir.join("context.jsonl"),
        session_dir.join("state.json"),
    ];
    candidates.into_iter().find(|p| p.is_file())
}

fn discover_session_dir(
    session_dir: &Path,
    index: &HashMap<String, KimiIndexEntry>,
    seen_ids: &mut HashSet<String>,
) -> Option<DiscoveredSession> {
    let state = read_kimi_session_state(session_dir);
    let dir_name = session_dir
        .file_name()
        .and_then(|n| n.to_str())
        .map(str::trim)
        .unwrap_or("");
    let sid = state
        .as_ref()
        .and_then(|s| s.id.as_deref())
        .filter(|s| validate_session_id(s))
        .or_else(|| validate_session_id(dir_name).then_some(dir_name))?
        .to_string();

    if !seen_ids.insert(sid.clone()) {
        return None;
    }

    let workspace_fallback = state
        .as_ref()
        .and_then(|s| s.cwd.clone())
        .or_else(|| {
            index
                .get(&sid)
                .map(|e| e.work_dir.clone())
                .filter(|s| !s.trim().is_empty())
        })
        .unwrap_or_default();

    // Prefer JSONL transcript files (`agents/main/wire.jsonl`, `wire.jsonl`, `context.jsonl`).
    let jsonl_candidates = [
        session_dir.join("agents").join("main").join("wire.jsonl"),
        session_dir.join("wire.jsonl"),
        session_dir.join("context.jsonl"),
    ];
    if let Some(log_path) = jsonl_candidates.into_iter().find(|p| p.is_file()) {
        let meta = fs::metadata(&log_path).ok()?;
        let state_mtime = fs::metadata(session_dir.join("state.json"))
            .ok()
            .map(|m| mtime_millis(&m))
            .unwrap_or(0);
        let mtime = mtime_millis(&meta)
            .max(state_mtime)
            .max(state.as_ref().map(|s| s.updated_at).unwrap_or(0));
        let id_fallback = if validate_session_id(&sid) {
            sid
        } else {
            kimi_fallback_id(&log_path)
        };
        return Some(DiscoveredSession {
            source: KIMI_SESSIONGRAPH_SOURCE_ID,
            source_path: log_path.to_string_lossy().into_owned(),
            session_dir: session_dir.to_path_buf(),
            file_path: log_path.clone(),
            workspace_fallback,
            id_fallback,
            mtime,
            size: meta.len() as i64,
            payload: DiscoveredPayload::File(log_path),
        });
    }

    // Fallback: `state.json` exists without `wire.jsonl` yet -> emit Preparsed metadata session.
    let st = state?;
    let state_path = session_dir.join("state.json");
    let meta = fs::metadata(&state_path).ok()?;
    let file_mtime = mtime_millis(&meta);
    let logical_ts = st.updated_at.max(st.created_at);
    let session_ts = if logical_ts > 0 {
        logical_ts
    } else {
        file_mtime
    };
    let mtime = file_mtime.max(logical_ts);
    let parsed_session = state_only_parsed_session(&sid, &workspace_fallback, &st, session_ts);
    Some(DiscoveredSession {
        source: KIMI_SESSIONGRAPH_SOURCE_ID,
        source_path: state_path.to_string_lossy().into_owned(),
        session_dir: session_dir.to_path_buf(),
        file_path: state_path,
        workspace_fallback,
        id_fallback: sid,
        mtime,
        size: meta.len() as i64,
        payload: DiscoveredPayload::Preparsed(parsed_session),
    })
}

fn state_only_parsed_session(
    sid: &str,
    workspace: &str,
    st: &KimiSessionState,
    mtime: i64,
) -> ParsedSession {
    let title = st.title.clone().or_else(|| {
        st.last_prompt
            .as_deref()
            .and_then(fallback_title_from_text)
    });
    let mut entries = Vec::new();
    if let Some(ref lp) = st.last_prompt
        && !lp.trim().is_empty()
    {
        entries.push(ParsedEntry {
            seq: 1,
            time: mtime,
            turn: Some(1),
            kind: "user",
            text: lp.clone(),
            clipped: false,
        });
    }
    if let Some(ref t) = title
        && !t.trim().is_empty()
    {
        entries.push(ParsedEntry {
            seq: 0,
            time: mtime,
            turn: None,
            kind: "title",
            text: t.clone(),
            clipped: false,
        });
    }
    ParsedSession {
        id: sid.to_string(),
        cwd: workspace.to_string(),
        created_at: if st.created_at > 0 {
            st.created_at
        } else {
            mtime.max(0)
        },
        last_at: mtime.max(0),
        title,
        parent_session: None,
        origin: Some(KIMI_SESSIONGRAPH_SOURCE_ID.to_owned()),
        agent_preset: None,
        turns: if st.last_prompt.is_some() { 1 } else { 0 },
        entries,
    }
}

fn collect_session_dirs(sessions_root: &Path) -> Vec<PathBuf> {
    let entries = match fs::read_dir(sessions_root) {
        Ok(e) => e,
        Err(e) if e.kind() == ErrorKind::NotFound => return Vec::new(),
        Err(_) => return Vec::new(),
    };

    let mut out = Vec::new();
    for bucket in entries.flatten() {
        let name = bucket.file_name().to_string_lossy().into_owned();
        if name.starts_with('.') {
            continue;
        }
        let Ok(ft) = bucket.file_type() else {
            continue;
        };
        if !ft.is_dir() {
            continue;
        }
        let bucket_path = bucket.path();
        // Handle both 2-level (`sessions/<workDirKey>/<sid>/`) and flat (`sessions/<sid>/`)
        if is_kimi_session_dir(&bucket_path) {
            out.push(bucket_path);
            continue;
        }
        let Ok(children) = fs::read_dir(&bucket_path) else {
            continue;
        };
        for child in children.flatten() {
            let cname = child.file_name().to_string_lossy().into_owned();
            if cname.starts_with('.') {
                continue;
            }
            if child.file_type().is_ok_and(|t| t.is_dir()) {
                let cpath = child.path();
                if is_kimi_session_dir(&cpath) {
                    out.push(cpath);
                }
            }
        }
    }
    out.sort();
    out
}

fn is_kimi_session_dir(dir: &Path) -> bool {
    dir.join("agents").join("main").join("wire.jsonl").is_file()
        || dir.join("wire.jsonl").is_file()
        || dir.join("context.jsonl").is_file()
        || dir.join("state.json").is_file()
}

fn session_dir_matches_id(session_dir: &Path, target_id: &str) -> bool {
    if session_dir
        .file_name()
        .and_then(|n| n.to_str())
        .is_some_and(|n| n == target_id)
    {
        return true;
    }
    read_kimi_session_state(session_dir)
        .and_then(|s| s.id)
        .is_some_and(|id| id == target_id)
}

fn mtime_millis(metadata: &fs::Metadata) -> i64 {
    metadata
        .modified()
        .ok()
        .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|duration| duration.as_millis() as i64)
        .unwrap_or(0)
}

/// Strictly read-only scan of `<kimi_home>/projects.json` (skipping `deleted_project_ids`).
/// Never touches `config.toml`, `tui.toml`, `credentials/`, or `server.token`.
pub fn scan_kimi_registered_workspaces(kimi_home: &Path) -> Vec<DiscoveredWorkspace> {
    let projects_path = kimi_home.join("projects.json");
    if !projects_path.is_file() {
        return Vec::new();
    }
    let fallback_mtime = fs::metadata(&projects_path)
        .map(|m| mtime_millis(&m))
        .unwrap_or(0);
    let Ok(raw) = fs::read_to_string(&projects_path) else {
        return Vec::new();
    };
    let Ok(val) = serde_json::from_str::<Value>(&raw) else {
        return Vec::new();
    };
    let deleted: HashSet<String> = val
        .get("deleted_project_ids")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default();
    let Some(projects) = val.get("projects").and_then(Value::as_object) else {
        return Vec::new();
    };

    let mut out = Vec::new();
    let mut seen = HashSet::new();
    for (proj_id, proj) in projects {
        if deleted.contains(proj_id) {
            continue;
        }
        let Some(root) = proj
            .get("root")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        else {
            continue;
        };
        let norm = root.replace('\\', "/").trim_end_matches('/').to_owned();
        if !seen.insert(norm) {
            continue;
        }
        let name = proj
            .get("name")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        let updated_at = proj
            .get("last_opened_at")
            .or_else(|| proj.get("created_at"))
            .and_then(Value::as_str)
            .and_then(|s| chrono::DateTime::parse_from_rfc3339(s).ok())
            .map(|dt| dt.timestamp_millis())
            .unwrap_or(fallback_mtime);
        out.push(DiscoveredWorkspace {
            source: KIMI_SESSIONGRAPH_SOURCE_ID,
            workspace: root.to_owned(),
            name,
            updated_at,
        });
    }
    out.sort_by(|a, b| a.workspace.cmp(&b.workspace));
    out
}

#[cfg(test)]
mod workspace_tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn scans_kimi_projects_json_skipping_deleted() {
        let dir = TempDir::new().unwrap();
        fs::write(
            dir.path().join("projects.json"),
            serde_json::json!({
                "schema_version": 2,
                "projects": {
                    "keep": {"root": "/Users/dev/kimi-proj", "name": "kimi-proj", "last_opened_at": "2026-12-18T06:19:23.534Z"},
                    "drop": {"root": "/Users/dev/deleted", "name": "deleted"}
                },
                "deleted_project_ids": ["drop"]
            })
            .to_string(),
        )
        .unwrap();

        let found = scan_kimi_registered_workspaces(dir.path());
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].workspace, "/Users/dev/kimi-proj");
        assert_eq!(found[0].name.as_deref(), Some("kimi-proj"));
        assert!(found[0].updated_at > 0);
    }
}
