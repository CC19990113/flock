//! Read-only SQLite reader for Antigravity's `conversation_summaries.db` across all 3
//! `<app_data_dir>` roots (`antigravity`, `antigravity-cli`, `antigravity-ide`), plus
//! read-only project lookup from `$GEMINI_HOME/config/projects/*.json`.

use crate::layout::{AntigravityLayout, validate_session_id};
use chrono::DateTime;
use flock_core::RunState;
use rusqlite::{Connection, OpenFlags};
use serde_json::Value;
use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::Path;

/// Authoritative conversation metadata read from Antigravity's `conversation_summaries.db`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConversationSummary {
    pub conversation_id: String,
    pub title: Option<String>,
    pub preview: Option<String>,
    pub step_count: i64,
    /// Normalized epoch milliseconds (0 if absent).
    pub last_modified_time: i64,
    /// Decoded local filesystem workspace paths from `workspace_uris`.
    pub workspace_paths: Vec<String>,
    /// Primary (first) workspace path, if any.
    pub primary_workspace: Option<String>,
    pub status: Option<String>,
    pub not_fully_idle: bool,
    pub run_state: RunState,
    pub project_id: Option<String>,
    pub parent_conversation_id: Option<String>,
    pub killed: bool,
    pub app_data_dir: Option<String>,
}

impl ConversationSummary {
    /// Returns `last_modified_time` converted to epoch seconds.
    pub fn last_modified_secs(&self) -> i64 {
        if self.last_modified_time > 10_000_000_000 {
            self.last_modified_time / 1000
        } else {
            self.last_modified_time
        }
    }
}

/// Maps Antigravity `conversation_summaries.status` and `not_fully_idle` to [`RunState`].
pub fn map_summary_run_state(status: Option<&str>, not_fully_idle: bool) -> RunState {
    if not_fully_idle {
        return RunState::Busy;
    }
    let raw = status.unwrap_or("").trim();
    if raw.eq_ignore_ascii_case("CASCADE_RUN_STATUS_RUNNING")
        || raw.eq_ignore_ascii_case("RUN_STATE_RUNNING")
        || raw.eq_ignore_ascii_case("RUN_STATE_CANCELLING")
        || raw.eq_ignore_ascii_case("RUNNING")
    {
        RunState::Busy
    } else if raw.eq_ignore_ascii_case("CASCADE_RUN_STATUS_WAITING_FOR_USER")
        || raw.eq_ignore_ascii_case("RUN_STATE_WAITING_APPROVAL")
    {
        RunState::WaitingApproval
    } else {
        RunState::Idle
    }
}

/// Decodes a `file://` URI (with percent-encoding) into a local filesystem path on
/// macOS, Linux, and Windows. Non-`file://` absolute paths are returned as-is.
pub fn decode_file_uri(uri: &str) -> Option<String> {
    let trimmed = uri.trim();
    if trimmed.is_empty() {
        return None;
    }
    let rest = if let Some(after) = trimmed
        .strip_prefix("file://")
        .or_else(|| trimmed.strip_prefix("FILE://"))
    {
        after
    } else {
        // Already a plain filesystem path (Unix `/` or Windows `C:\` / `C:/`).
        if trimmed.starts_with('/') || is_windows_drive_path(trimmed) {
            return Some(trimmed.to_string());
        }
        return None;
    };

    // Strip optional query/fragment.
    let without_qf = rest.split(['?', '#']).next().unwrap_or(rest);

    let raw_path = if let Some(local) = without_qf
        .strip_prefix("localhost/")
        .or_else(|| without_qf.strip_prefix("LOCALHOST/"))
    {
        format!("/{local}")
    } else if without_qf.starts_with('/') {
        without_qf.to_string()
    } else {
        // UNC host path: `file://server/share/dir` -> `//server/share/dir`
        format!("//{without_qf}")
    };

    let decoded = percent_decode(&raw_path);
    if decoded.is_empty() {
        return None;
    }

    // Windows file URI form: `/C:/Users/dev` or `/c:/Users/dev` -> `C:/Users/dev`
    if let Some(stripped) = decoded.strip_prefix('/') {
        if is_windows_drive_path(stripped) {
            return Some(stripped.to_string());
        }
    }

    Some(decoded)
}

/// Parses Antigravity's `workspace_uris` column (JSON array of `file://` URIs) into
/// deduplicated local filesystem paths.
pub fn parse_workspace_uris(raw: &str) -> Vec<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Vec::new();
    }

    let mut raw_uris: Vec<String> = Vec::new();
    if let Ok(val) = serde_json::from_str::<Value>(trimmed) {
        match val {
            Value::Array(items) => {
                for item in items {
                    if let Some(s) = item.as_str() {
                        raw_uris.push(s.to_string());
                    }
                }
            }
            Value::String(s) => raw_uris.push(s),
            _ => {}
        }
    } else {
        raw_uris.push(trimmed.to_string());
    }

    let mut out = Vec::new();
    let mut seen = HashSet::new();
    for uri in raw_uris {
        if let Some(path) = decode_file_uri(&uri) {
            if seen.insert(path.clone()) {
                out.push(path);
            }
        }
    }
    out
}

/// Opens a single `conversation_summaries.db` strictly read-only (`SQLITE_OPEN_READ_ONLY |
/// SQLITE_OPEN_NO_MUTEX`). Gracefully returns an empty `Vec` if the file is absent, locked,
/// corrupted, or has an unexpected schema.
pub fn read_summaries_from_db(db_path: &Path) -> Vec<ConversationSummary> {
    if !db_path.is_file() {
        return Vec::new();
    }
    let flags = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX;
    let Ok(conn) = Connection::open_with_flags(db_path, flags) else {
        return Vec::new();
    };
    let _ = conn.busy_timeout(std::time::Duration::from_millis(250));

    let existing_cols = inspect_table_columns(&conn, "conversation_summaries");
    if !existing_cols.contains("conversation_id") {
        return Vec::new();
    }

    // Dynamically build SELECT list so missing optional columns never fail the query.
    let col_expr = |name: &str| -> String {
        if existing_cols.contains(name) {
            name.to_string()
        } else {
            format!("NULL AS {name}")
        }
    };

    let sql = format!(
        "SELECT {}, {}, {}, {}, {}, {}, {}, {}, {}, {}, {}, {} FROM conversation_summaries",
        col_expr("conversation_id"),
        col_expr("title"),
        col_expr("preview"),
        col_expr("step_count"),
        col_expr("last_modified_time"),
        col_expr("workspace_uris"),
        col_expr("status"),
        col_expr("project_id"),
        col_expr("parent_conversation_id"),
        col_expr("not_fully_idle"),
        col_expr("killed"),
        col_expr("app_data_dir"),
    );

    let Ok(mut stmt) = conn.prepare(&sql) else {
        return Vec::new();
    };

    let default_app_dir = db_path
        .parent()
        .and_then(|p| p.file_name())
        .map(|n| n.to_string_lossy().into_owned());

    let Ok(rows) = stmt.query_map([], |row| {
        let conversation_id: String = row.get(0)?;
        let title = get_opt_nonempty_string(row, 1);
        let preview = get_opt_nonempty_string(row, 2);
        let step_count = get_opt_i64(row, 3).unwrap_or(0);
        let last_modified_time = get_opt_timestamp_ms(row, 4).unwrap_or(0);
        let workspace_uris_raw = get_opt_nonempty_string(row, 5).unwrap_or_default();
        let workspace_paths = parse_workspace_uris(&workspace_uris_raw);
        let primary_workspace = workspace_paths.first().cloned();
        let status = get_opt_nonempty_string(row, 6);
        let project_id = get_opt_nonempty_string(row, 7);
        let parent_conversation_id = get_opt_nonempty_string(row, 8);
        let not_fully_idle = get_opt_bool(row, 9).unwrap_or(false);
        let killed = get_opt_bool(row, 10).unwrap_or(false);
        let app_data_dir = get_opt_nonempty_string(row, 11).or_else(|| default_app_dir.clone());
        let run_state = map_summary_run_state(status.as_deref(), not_fully_idle);

        Ok(ConversationSummary {
            conversation_id,
            title,
            preview,
            step_count,
            last_modified_time,
            workspace_paths,
            primary_workspace,
            status,
            not_fully_idle,
            run_state,
            project_id,
            parent_conversation_id,
            killed,
            app_data_dir,
        })
    }) else {
        return Vec::new();
    };

    let mut out = Vec::new();
    for row in rows.flatten() {
        if validate_session_id(&row.conversation_id) {
            out.push(row);
        }
    }
    out
}

/// Storage provenance of an Antigravity conversation ID.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AntigravitySessionOrigin {
    /// Present in `$GEMINI_HOME/antigravity-cli/conversation_summaries.db` (resumable via `agy --resume`).
    CliResumable,
    /// Present only in Desktop App/IDE roots (`antigravity` or `antigravity-ide`), NOT in `antigravity-cli`.
    AppOnly,
    /// Not found in any `conversation_summaries.db`.
    Unknown,
}

fn db_contains_conversation(db_path: &Path, session_id: &str) -> bool {
    if !db_path.is_file() {
        return false;
    }
    let flags = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX;
    let Ok(conn) = Connection::open_with_flags(db_path, flags) else {
        return false;
    };
    let _ = conn.busy_timeout(std::time::Duration::from_millis(250));
    conn.query_row(
        "SELECT 1 FROM conversation_summaries WHERE conversation_id = ?1 LIMIT 1",
        [session_id],
        |_| Ok(()),
    )
    .is_ok()
}

/// Inspects Antigravity's read-only `conversation_summaries.db` files to determine whether
/// `session_id` can be resumed via `agy --resume` (`CliResumable`) or belongs solely to the
/// Desktop App/IDE (`AppOnly`).
pub fn detect_session_origin(
    layout: &AntigravityLayout,
    session_id: &str,
) -> AntigravitySessionOrigin {
    if !validate_session_id(session_id) {
        return AntigravitySessionOrigin::Unknown;
    }
    let cli_db = layout
        .gemini_home
        .join("antigravity-cli")
        .join("conversation_summaries.db");
    if db_contains_conversation(&cli_db, session_id) {
        return AntigravitySessionOrigin::CliResumable;
    }
    for app_dir in ["antigravity", "antigravity-ide"] {
        let app_db = layout
            .gemini_home
            .join(app_dir)
            .join("conversation_summaries.db");
        if db_contains_conversation(&app_db, session_id) {
            return AntigravitySessionOrigin::AppOnly;
        }
    }
    AntigravitySessionOrigin::Unknown
}

/// Reads and merges `conversation_summaries.db` across all 3 Antigravity `<app_data_dir>`
/// roots (`antigravity`, `antigravity-cli`, `antigravity-ide`), deduplicating by
/// `conversation_id` and preferring the entry with the latest `last_modified_time`.
pub fn read_all_summaries(layout: &AntigravityLayout) -> HashMap<String, ConversationSummary> {
    read_summaries_from_paths(&layout.summaries_db_paths())
}

/// Reads and merges `conversation_summaries.db` from an explicit list of DB paths.
pub fn read_summaries_from_paths<P: AsRef<Path>>(
    db_paths: &[P],
) -> HashMap<String, ConversationSummary> {
    let mut merged: HashMap<String, ConversationSummary> = HashMap::new();
    for db_path in db_paths {
        for summary in read_summaries_from_db(db_path.as_ref()) {
            match merged.get(&summary.conversation_id) {
                Some(existing) if existing.last_modified_time > summary.last_modified_time => {}
                Some(existing) if existing.last_modified_time == summary.last_modified_time => {
                    // On tie, prefer richer metadata (workspace or title present).
                    let existing_score = usize::from(existing.primary_workspace.is_some())
                        + usize::from(existing.title.is_some());
                    let new_score = usize::from(summary.primary_workspace.is_some())
                        + usize::from(summary.title.is_some());
                    if new_score > existing_score {
                        merged.insert(summary.conversation_id.clone(), summary);
                    }
                }
                _ => {
                    merged.insert(summary.conversation_id.clone(), summary);
                }
            }
        }
    }
    merged
}

/// One registered project workspace read strictly read-only from `$GEMINI_HOME/config/projects/*.json`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RegisteredAntigravityWorkspace {
    pub project_id: String,
    pub name: Option<String>,
    pub workspace_path: String,
    pub updated_at_ms: i64,
}

/// Reads `$GEMINI_HOME/config/projects/*.json` strictly read-only to list registered Antigravity
/// project workspaces (even before any conversation exists).
pub fn read_registered_workspaces(projects_dir: &Path) -> Vec<RegisteredAntigravityWorkspace> {
    let Ok(entries) = fs::read_dir(projects_dir) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();

    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_file() || path.extension().and_then(|e| e.to_str()) != Some("json") {
            continue;
        }
        let updated_at_ms = fs::metadata(&path)
            .ok()
            .and_then(|m| m.modified().ok())
            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
            .map(|d| d.as_millis() as i64)
            .unwrap_or(0);
        let Ok(raw) = fs::read_to_string(&path) else {
            continue;
        };
        let Ok(val) = serde_json::from_str::<Value>(&raw) else {
            continue;
        };
        let project_id = val
            .get("id")
            .or_else(|| val.get("projectId"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .or_else(|| {
                path.file_stem()
                    .and_then(|s| s.to_str())
                    .map(str::to_string)
            });
        let Some(project_id) = project_id else {
            continue;
        };
        let name = val
            .get("name")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);

        let mut candidate_paths = Vec::new();
        if let Some(resources) = val.get("projectResources") {
            collect_project_resource_paths(resources, &mut candidate_paths);
        }
        for key in ["workspaceUri", "workspacePath", "rootPath", "path", "cwd"] {
            if let Some(s) = val.get(key).and_then(Value::as_str) {
                if let Some(decoded) = decode_file_uri(s) {
                    candidate_paths.push(decoded);
                }
            }
        }

        for candidate in candidate_paths {
            let trimmed = candidate.trim();
            if trimmed.is_empty() {
                continue;
            }
            let norm = normalize_path_for_match(trimmed);
            if norm.is_empty()
                || ((norm.contains("/.gemini/antigravity/brain/")
                    || norm.contains("/.gemini/antigravity-cli/brain/")
                    || norm.contains("/.gemini/antigravity-ide/brain/"))
                    && norm.ends_with("/scratch"))
            {
                continue;
            }
            if !seen.insert(norm) {
                continue;
            }
            out.push(RegisteredAntigravityWorkspace {
                project_id: project_id.clone(),
                name: name.clone(),
                workspace_path: trimmed.to_string(),
                updated_at_ms,
            });
        }
    }

    out.sort_by(|a, b| a.workspace_path.cmp(&b.workspace_path));
    out
}

/// Reads `$GEMINI_HOME/config/projects/*.json` strictly read-only to find the best matching
/// Antigravity `projectId` for `cwd` (exact match or longest ancestor directory match).
pub fn resolve_project_id_for_cwd(projects_dir: &Path, cwd: &str) -> Option<String> {
    let target = normalize_path_for_match(cwd);
    if target.is_empty() {
        return None;
    }
    let entries = fs::read_dir(projects_dir).ok()?;
    let mut best: Option<(usize, String)> = None;

    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_file() || path.extension().and_then(|e| e.to_str()) != Some("json") {
            continue;
        }
        let Ok(raw) = fs::read_to_string(&path) else {
            continue;
        };
        let Ok(val) = serde_json::from_str::<Value>(&raw) else {
            continue;
        };
        let project_id = val
            .get("id")
            .or_else(|| val.get("projectId"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .or_else(|| {
                path.file_stem()
                    .and_then(|s| s.to_str())
                    .map(str::to_string)
            });
        let Some(project_id) = project_id else {
            continue;
        };

        let mut candidate_paths = Vec::new();
        if let Some(resources) = val.get("projectResources") {
            collect_project_resource_paths(resources, &mut candidate_paths);
        }
        for key in ["workspaceUri", "workspacePath", "rootPath", "path", "cwd"] {
            if let Some(s) = val.get(key).and_then(Value::as_str) {
                if let Some(decoded) = decode_file_uri(s) {
                    candidate_paths.push(decoded);
                }
            }
        }

        for candidate in candidate_paths {
            let norm = normalize_path_for_match(&candidate);
            if norm.is_empty() {
                continue;
            }
            if path_matches_or_contains(&norm, &target) {
                let score = norm.len();
                if best.as_ref().is_none_or(|(best_score, _)| score > *best_score) {
                    best = Some((score, project_id.clone()));
                }
            }
        }
    }

    best.map(|(_, id)| id)
}

fn collect_project_resource_paths(val: &Value, out: &mut Vec<String>) {
    match val {
        Value::String(s) => {
            if let Some(decoded) = decode_file_uri(s) {
                out.push(decoded);
            }
        }
        Value::Array(arr) => {
            for item in arr {
                collect_project_resource_paths(item, out);
            }
        }
        Value::Object(map) => {
            for (k, v) in map {
                let lower = k.to_ascii_lowercase();
                if matches!(
                    lower.as_str(),
                    "uri"
                        | "folderuri"
                        | "folder_uri"
                        | "path"
                        | "rootpath"
                        | "workspaceuri"
                        | "workspacefolderabsoluteuri"
                        | "gitrootabsoluteuri"
                        | "gitrooturi"
                        | "directory"
                        | "cwd"
                ) {
                    if let Some(s) = v.as_str() {
                        if let Some(decoded) = decode_file_uri(s) {
                            out.push(decoded);
                        }
                    }
                } else if v.is_array() || v.is_object() {
                    collect_project_resource_paths(v, out);
                }
            }
        }
        _ => {}
    }
}

fn normalize_path_for_match(raw: &str) -> String {
    let decoded = decode_file_uri(raw).unwrap_or_else(|| raw.trim().to_string());
    let mut s = decoded.replace('\\', "/");
    while s.len() > 1 && s.ends_with('/') {
        s.pop();
    }
    if cfg!(windows) || cfg!(target_os = "macos") {
        s.to_ascii_lowercase()
    } else {
        s
    }
}

fn path_matches_or_contains(project_root: &str, cwd: &str) -> bool {
    if project_root == cwd {
        return true;
    }
    if let Some(rest) = cwd.strip_prefix(project_root) {
        return rest.starts_with('/');
    }
    false
}

fn inspect_table_columns(conn: &Connection, table: &str) -> HashSet<String> {
    let mut cols = HashSet::new();
    let pragma = format!("PRAGMA table_info({table})");
    let Ok(mut stmt) = conn.prepare(&pragma) else {
        return cols;
    };
    let Ok(rows) = stmt.query_map([], |row| row.get::<_, String>(1)) else {
        return cols;
    };
    for col in rows.flatten() {
        cols.insert(col);
    }
    cols
}

fn get_opt_nonempty_string(row: &rusqlite::Row<'_>, idx: usize) -> Option<String> {
    use rusqlite::types::ValueRef;
    match row.get_ref(idx).ok()? {
        ValueRef::Text(bytes) => {
            let s = String::from_utf8_lossy(bytes).trim().to_string();
            (!s.is_empty()).then_some(s)
        }
        _ => None,
    }
}

fn get_opt_i64(row: &rusqlite::Row<'_>, idx: usize) -> Option<i64> {
    use rusqlite::types::ValueRef;
    match row.get_ref(idx).ok()? {
        ValueRef::Integer(n) => Some(n),
        ValueRef::Real(f) => Some(f as i64),
        ValueRef::Text(bytes) => std::str::from_utf8(bytes).ok()?.trim().parse::<i64>().ok(),
        _ => None,
    }
}

fn get_opt_bool(row: &rusqlite::Row<'_>, idx: usize) -> Option<bool> {
    use rusqlite::types::ValueRef;
    match row.get_ref(idx).ok()? {
        ValueRef::Integer(n) => Some(n != 0),
        ValueRef::Text(bytes) => {
            let s = std::str::from_utf8(bytes).ok()?.trim();
            Some(s == "1" || s.eq_ignore_ascii_case("true"))
        }
        _ => None,
    }
}

fn get_opt_timestamp_ms(row: &rusqlite::Row<'_>, idx: usize) -> Option<i64> {
    use rusqlite::types::ValueRef;
    match row.get_ref(idx).ok()? {
        ValueRef::Integer(n) => Some(normalize_epoch_ms(n)),
        ValueRef::Real(f) => Some(normalize_epoch_ms(f as i64)),
        ValueRef::Text(bytes) => {
            let s = std::str::from_utf8(bytes).ok()?.trim();
            if let Ok(n) = s.parse::<i64>() {
                return Some(normalize_epoch_ms(n));
            }
            DateTime::parse_from_rfc3339(s)
                .ok()
                .map(|dt| dt.timestamp_millis())
        }
        _ => None,
    }
}

fn normalize_epoch_ms(ts: i64) -> i64 {
    if ts <= 0 {
        return 0;
    }
    // Nanoseconds -> ms
    if ts > 1_000_000_000_000_000_000 {
        return ts / 1_000_000;
    }
    // Microseconds -> ms
    if ts > 1_000_000_000_000_000 {
        return ts / 1_000;
    }
    // Seconds -> ms
    if ts < 10_000_000_000 {
        return ts * 1_000;
    }
    ts
}

fn is_windows_drive_path(s: &str) -> bool {
    let bytes = s.as_bytes();
    bytes.len() >= 3
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && (bytes[2] == b'/' || bytes[2] == b'\\')
}

fn percent_decode(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let (Some(hi), Some(lo)) = (hex_val(bytes[i + 1]), hex_val(bytes[i + 2])) {
                out.push((hi << 4) | lo);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn resolve_project_id_for_cwd_matches_git_folder_uri() {
        let dir = TempDir::new().unwrap();
        let proj = serde_json::json!({
            "id": "proj-portal-1",
            "name": "portal-admin-be",
            "projectResources": {
                "resources": [
                    {
                        "gitFolder": {
                            "folderUri": "file:///Users/admin/www/portal-admin-be",
                            "defaultBranch": "main"
                        }
                    }
                ]
            }
        });
        fs::write(
            dir.path().join("proj-portal-1.json"),
            serde_json::to_string_pretty(&proj).unwrap(),
        )
        .unwrap();

        assert_eq!(
            resolve_project_id_for_cwd(dir.path(), "/Users/admin/www/portal-admin-be"),
            Some("proj-portal-1".to_string())
        );
    }

    fn seed_summary_db(db_path: &Path, ids: &[&str]) {
        if let Some(parent) = db_path.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        let conn = Connection::open(db_path).unwrap();
        conn.execute(
            "CREATE TABLE IF NOT EXISTS conversation_summaries (conversation_id TEXT PRIMARY KEY)",
            [],
        )
        .unwrap();
        for id in ids {
            conn.execute(
                "INSERT INTO conversation_summaries (conversation_id) VALUES (?1)",
                [id],
            )
            .unwrap();
        }
    }

    #[test]
    fn detect_session_origin_distinguishes_app_only_and_cli_resumable() {
        let dir = TempDir::new().unwrap();
        let layout = AntigravityLayout::from_roots(dir.path().join("home"), dir.path().join("gemini"));
        seed_summary_db(
            &layout.gemini_home.join("antigravity").join("conversation_summaries.db"),
            &["conv-app-only", "conv-mirrored"],
        );
        seed_summary_db(
            &layout.gemini_home.join("antigravity-cli").join("conversation_summaries.db"),
            &["conv-mirrored", "conv-cli-only"],
        );

        assert_eq!(
            detect_session_origin(&layout, "conv-app-only"),
            AntigravitySessionOrigin::AppOnly
        );
        assert_eq!(
            detect_session_origin(&layout, "conv-mirrored"),
            AntigravitySessionOrigin::CliResumable
        );
        assert_eq!(
            detect_session_origin(&layout, "conv-cli-only"),
            AntigravitySessionOrigin::CliResumable
        );
        assert_eq!(
            detect_session_origin(&layout, "conv-missing"),
            AntigravitySessionOrigin::Unknown
        );
    }

    #[test]
    fn read_registered_workspaces_parses_projects_and_skips_scratch() {
        let dir = TempDir::new().unwrap();
        let proj_dir = dir.path().join("projects");
        fs::create_dir_all(&proj_dir).unwrap();
        fs::write(
            proj_dir.join("p1.json"),
            serde_json::json!({
                "id": "p1",
                "name": "flock",
                "projectResources": {
                    "resources": [{"gitFolder": {"folderUri": "file:///Users/admin/www/flock"}}]
                }
            })
            .to_string(),
        )
        .unwrap();
        fs::write(
            proj_dir.join("p2.json"),
            serde_json::json!({
                "id": "p2",
                "name": "scratch-only",
                "projectResources": {
                    "resources": [{"folderUri": "file:///Users/admin/.gemini/antigravity/brain/abc/scratch"}]
                }
            })
            .to_string(),
        )
        .unwrap();

        let ws = read_registered_workspaces(&proj_dir);
        assert_eq!(ws.len(), 1);
        assert_eq!(ws[0].workspace_path, "/Users/admin/www/flock");
        assert_eq!(ws[0].name.as_deref(), Some("flock"));
    }
}
