//! Read-only SQLite reader for Antigravity's `conversation_summaries.db` across all 3
//! `<app_data_dir>` roots (`antigravity`, `antigravity-cli`, `antigravity-ide`), plus
//! read-only project lookup from `$GEMINI_HOME/config/projects/*.json`.

use crate::layout::{AntigravityLayout, validate_session_id};
use chrono::DateTime;
use flock_core::RunState;
use flock_sessiongraph::scan::{source_file_metadata, source_metadata};
use rusqlite::{Connection, OpenFlags};
use serde_json::Value;
use std::collections::{HashMap, HashSet};
use std::fs;
use std::io::{self, BufReader, Read};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, SystemTime};

const WAL_SNAPSHOT_RETRIES: usize = 3;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct FileStamp {
    len: u64,
    modified: SystemTime,
}

fn file_stamp(path: &Path) -> io::Result<Option<FileStamp>> {
    let metadata = match source_file_metadata(path, 1) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        result => result?,
    };
    Ok(Some(FileStamp {
        len: metadata.len(),
        modified: metadata.modified()?,
    }))
}

fn wal_path(db: &Path) -> PathBuf {
    let mut path = db.as_os_str().to_owned();
    path.push("-wal");
    path.into()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct DbStamp {
    db: FileStamp,
    wal: Option<FileStamp>,
}

fn db_stamp(path: &Path) -> io::Result<Option<DbStamp>> {
    let Some(db) = file_stamp(path)? else {
        return Ok(None);
    };
    Ok(Some(DbStamp {
        db,
        wal: file_stamp(&wal_path(path))?,
    }))
}

// Do not copy source ACLs or read-only attributes into the private directory.
// Bound the copy even when a writer is continuously appending.
fn copy_file(src: &Path, dest: &Path, stamp: FileStamp) -> io::Result<()> {
    if file_stamp(src)? != Some(stamp) {
        return Err(io::Error::other("source changed before snapshot copy"));
    }
    let mut src = fs::File::open(src)?.take(stamp.len);
    let mut dest = fs::File::create_new(dest)?;
    if io::copy(&mut src, &mut dest)? != stamp.len {
        return Err(io::ErrorKind::UnexpectedEof.into());
    }
    Ok(())
}

struct ReadOnlyDbSnapshot {
    // Fields drop in declaration order: release SQLite handles before cleanup on Windows.
    conn: Connection,
    _dir: tempfile::TempDir,
}

fn snapshot_db_with_wal(db_path: &Path) -> io::Result<Option<ReadOnlyDbSnapshot>> {
    let mut result = try_snapshot(db_path);
    for _ in 1..WAL_SNAPSHOT_RETRIES {
        if result.is_ok() {
            break;
        }
        result = try_snapshot(db_path);
    }
    result
}

fn try_snapshot(db_path: &Path) -> io::Result<Option<ReadOnlyDbSnapshot>> {
    let Some(before) = db_stamp(db_path)? else {
        return Ok(None);
    };
    let mut builder = tempfile::Builder::new();
    builder.prefix("flock-agy-");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        builder.permissions(fs::Permissions::from_mode(0o700));
    }
    let dir = builder.tempdir()?;
    let copy = dir.path().join("conversation_summaries.db");
    copy_file(db_path, &copy, before.db)?;
    if let Some(wal) = before.wal {
        copy_file(&wal_path(db_path), &wal_path(&copy), wal)?;
    }
    if db_stamp(db_path)? != Some(before) {
        return Err(io::Error::other(
            "source database or WAL changed during snapshot",
        ));
    }
    let flags = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX;
    let conn = Connection::open_with_flags(copy, flags).map_err(io::Error::other)?;
    conn.busy_timeout(Duration::from_millis(250))
        .map_err(io::Error::other)?;
    conn.execute_batch("PRAGMA query_only = ON;")
        .map_err(io::Error::other)?;
    Ok(Some(ReadOnlyDbSnapshot { conn, _dir: dir }))
}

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
    if trimmed.is_empty() || trimmed.contains('\0') {
        return None;
    }
    let decoded = if trimmed
        .get(..7)
        .is_some_and(|s| s.eq_ignore_ascii_case("file://"))
    {
        let rest = trimmed[7..].split(['?', '#']).next()?;
        let raw = if rest
            .get(..10)
            .is_some_and(|s| s.eq_ignore_ascii_case("localhost/"))
        {
            rest[9..].to_owned()
        } else if rest.starts_with('/') || is_windows_drive_path(rest) {
            rest.to_owned()
        } else {
            format!("//{rest}")
        };
        let decoded = percent_decode(&raw)?;
        if decoded.contains('\0') {
            return None;
        }
        // file:///C:/ and file:///c%3A/ denote a drive, not a Unix path.
        if let Some(drive) = decoded.strip_prefix('/')
            && is_windows_drive_path(drive)
        {
            return Some(drive.to_owned());
        }
        decoded
    } else if trimmed.starts_with('/')
        || trimmed.starts_with(r"\\")
        || is_windows_drive_path(trimmed)
    {
        trimmed.to_owned()
    } else {
        return None;
    };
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
        if let Some(path) = decode_file_uri(&uri)
            && seen.insert(path.clone())
        {
            out.push(path);
        }
    }
    out
}

/// Opens a single `conversation_summaries.db` strictly read-only (`SQLITE_OPEN_READ_ONLY |
/// SQLITE_OPEN_NO_MUTEX`). Gracefully returns an empty `Vec` if the file is absent, locked,
/// corrupted, or has an unexpected schema.
pub fn read_summaries_from_db(db_path: &Path) -> Vec<ConversationSummary> {
    try_read_summaries(db_path).unwrap_or_default()
}

fn try_read_summaries(db_path: &Path) -> io::Result<Vec<ConversationSummary>> {
    let Some(snapshot) = snapshot_db_with_wal(db_path)? else {
        return Ok(Vec::new());
    };
    let conn = &snapshot.conn;
    let existing_cols = inspect_table_columns(conn, "conversation_summaries");
    if !existing_cols.contains("conversation_id") {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "unreadable conversation_summaries schema",
        ));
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

    let mut stmt = conn.prepare(&sql).map_err(io::Error::other)?;

    let default_app_dir = db_path
        .parent()
        .and_then(|p| p.file_name())
        .map(|n| n.to_string_lossy().into_owned());

    let rows = stmt
        .query_map([], |row| {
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
        })
        .map_err(io::Error::other)?;

    let mut out = Vec::new();
    for row in rows.flatten() {
        if validate_session_id(&row.conversation_id) {
            out.push(row);
        }
    }
    Ok(out)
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
    let Ok(Some(snapshot)) = snapshot_db_with_wal(db_path) else {
        return false;
    };
    snapshot
        .conn
        .query_row(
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
    read_summaries_reporting(db_paths, |_, _| {})
}

pub(crate) fn read_summaries_reporting<P: AsRef<Path>>(
    db_paths: &[P],
    mut on_error: impl FnMut(&Path, io::Error),
) -> HashMap<String, ConversationSummary> {
    let mut merged = HashMap::new();
    for db_path in db_paths {
        match try_read_summaries(db_path.as_ref()) {
            Ok(rows) => {
                for summary in rows {
                    merge_summary(&mut merged, summary);
                }
            }
            Err(error) => on_error(db_path.as_ref(), error),
        }
    }
    merged
}

fn merge_summary(merged: &mut HashMap<String, ConversationSummary>, summary: ConversationSummary) {
    let rank = |s: &ConversationSummary| {
        (
            s.last_modified_time,
            usize::from(s.primary_workspace.is_some()) + usize::from(s.title.is_some()),
        )
    };
    if merged
        .get(&summary.conversation_id)
        .is_none_or(|old| rank(&summary) > rank(old))
    {
        merged.insert(summary.conversation_id.clone(), summary);
    }
}

/// CLI membership must survive deduplication even when an app row is newer.
#[derive(Default)]
pub(crate) struct SummaryIndex {
    pub(crate) summaries: HashMap<String, ConversationSummary>,
    cli_ids: HashSet<String>,
}

impl SummaryIndex {
    pub(crate) fn origin(&self, id: &str) -> AntigravitySessionOrigin {
        if self.cli_ids.contains(id) {
            AntigravitySessionOrigin::CliResumable
        } else if self.summaries.contains_key(id) {
            AntigravitySessionOrigin::AppOnly
        } else {
            AntigravitySessionOrigin::Unknown
        }
    }
}

#[derive(Default)]
pub(crate) struct SummaryCache {
    stamps: Vec<(PathBuf, Option<DbStamp>)>,
    index: Arc<SummaryIndex>,
}

impl SummaryCache {
    #[cfg(test)]
    pub(crate) fn is_empty(&self) -> bool {
        self.stamps.is_empty()
    }

    /// Called under one lock on the blocking pool. A miss, including an empty database,
    /// is conclusive until the source changes. Do not cache failed or racing reads.
    pub(crate) fn load(&mut self, layout: &AntigravityLayout) -> Arc<SummaryIndex> {
        let paths = layout.summaries_db_paths();
        let stamps = || {
            paths
                .iter()
                .map(|p| Ok((p.clone(), db_stamp(p)?)))
                .collect::<io::Result<Vec<_>>>()
        };
        let before = stamps();
        if before.as_ref().is_ok_and(|s| *s == self.stamps) {
            return self.index.clone();
        }
        let mut fresh = SummaryIndex::default();
        let mut loaded = true;
        for path in &paths {
            let Ok(rows) = try_read_summaries(path) else {
                loaded = false;
                continue;
            };
            let cli = path.parent() == Some(layout.gemini_home.join("antigravity-cli").as_path());
            for row in rows {
                if cli {
                    fresh.cli_ids.insert(row.conversation_id.clone());
                }
                merge_summary(&mut fresh.summaries, row);
            }
        }
        let index = Arc::new(fresh);
        if loaded
            && let Ok(before) = before
            && stamps().is_ok_and(|after| after == before)
        {
            self.stamps = before;
            self.index = index.clone();
        }
        index
    }
}

/// One registered project workspace read strictly read-only from `$GEMINI_HOME/config/projects/*.json`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RegisteredAntigravityWorkspace {
    pub project_id: String,
    pub name: Option<String>,
    pub workspace_path: String,
    pub updated_at_ms: i64,
}

fn read_project(path: &Path) -> Option<(fs::Metadata, Value)> {
    const MAX_PROJECT_BYTES: u64 = 1024 * 1024;
    let meta = source_file_metadata(path, 2).ok()?;
    if meta.len() > MAX_PROJECT_BYTES {
        return None;
    }
    // Keep the limit effective if the file grows between stat and EOF.
    let mut input = BufReader::new(fs::File::open(path).ok()?.take(MAX_PROJECT_BYTES + 1));
    let project = serde_json::from_reader(&mut input).ok()?;
    (input.get_ref().limit() > 0).then_some((meta, project))
}

/// Reads `$GEMINI_HOME/config/projects/*.json` strictly read-only to list registered Antigravity
/// project workspaces (even before any conversation exists).
pub fn read_registered_workspaces(projects_dir: &Path) -> Vec<RegisteredAntigravityWorkspace> {
    let Ok(entries) = source_metadata(projects_dir, 1).and_then(|_| fs::read_dir(projects_dir))
    else {
        return Vec::new();
    };
    let mut out = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();

    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().and_then(|e| e.to_str()) != Some("json") {
            continue;
        }
        let Some((meta, val)) = read_project(&path) else {
            continue;
        };
        let updated_at_ms = meta
            .modified()
            .ok()
            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
            .map(|d| d.as_millis() as i64)
            .unwrap_or(0);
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
            if let Some(s) = val.get(key).and_then(Value::as_str)
                && let Some(decoded) = decode_file_uri(s)
            {
                candidate_paths.push(decoded);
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
    source_metadata(projects_dir, 1).ok()?;
    let entries = fs::read_dir(projects_dir).ok()?;
    let mut best: Option<(usize, String)> = None;

    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().and_then(|e| e.to_str()) != Some("json") {
            continue;
        }
        let Some((_, val)) = read_project(&path) else {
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
            if let Some(s) = val.get(key).and_then(Value::as_str)
                && let Some(decoded) = decode_file_uri(s)
            {
                candidate_paths.push(decoded);
            }
        }

        for candidate in candidate_paths {
            let norm = normalize_path_for_match(&candidate);
            if norm.is_empty() {
                continue;
            }
            if path_matches_or_contains(&norm, &target) {
                let score = norm.len();
                if best
                    .as_ref()
                    .is_none_or(|(best_score, _)| score > *best_score)
                {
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
                    if let Some(s) = v.as_str()
                        && let Some(decoded) = decode_file_uri(s)
                    {
                        out.push(decoded);
                    }
                } else if v.is_array() || v.is_object() {
                    collect_project_resource_paths(v, out);
                }
            }
        }
        _ => {}
    }
}

/// Lexical comparison only. Never resolve a UNC host or collapse a device prefix
/// into a local path. Keep drive roots distinct from drive-relative names.
pub(crate) fn normalize_path_for_match(raw: &str) -> String {
    let Some(decoded) = decode_file_uri(raw) else {
        return String::new();
    };
    let mut path = decoded.replace('\\', "/");
    if let Some(verbatim) = path.strip_prefix("//?/") {
        if let Some(share) = verbatim.get(..4).filter(|s| s.eq_ignore_ascii_case("UNC/")) {
            path = format!("//{}", &verbatim[share.len()..]);
        } else if is_windows_drive_path(verbatim) {
            path = verbatim.to_owned();
        } else {
            return String::new();
        }
    }
    let unc = path.starts_with("//");
    if unc {
        let mut parts = path[2..].split('/');
        let host = parts.next().unwrap_or_default();
        let share = parts.next().unwrap_or_default();
        if matches!(host, "" | "." | "?") || host.contains(':') || share.is_empty() {
            return String::new();
        }
    }
    if path.split('/').any(|part| matches!(part, "." | "..")) {
        return String::new();
    }
    let drive = is_windows_drive_path(&path);
    let min_len = if drive { 3 } else { 1 };
    while path.len() > min_len && path.ends_with('/') {
        path.pop();
    }
    if drive || unc || cfg!(windows) || cfg!(target_os = "macos") {
        path.make_ascii_lowercase();
    }
    path
}

pub(crate) fn path_matches_or_contains(root: &str, cwd: &str) -> bool {
    !root.is_empty()
        && root.starts_with("//") == cwd.starts_with("//")
        && cwd
            .strip_prefix(root)
            .is_some_and(|rest| rest.is_empty() || root.ends_with('/') || rest.starts_with('/'))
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

fn percent_decode(input: &str) -> Option<String> {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let (Some(hi), Some(lo)) = (hex_val(bytes[i + 1]), hex_val(bytes[i + 2]))
        {
            out.push((hi << 4) | lo);
            i += 3;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8(out).ok()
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
    fn windows_and_unc_comparisons_keep_roots_and_component_boundaries() {
        let norm = normalize_path_for_match;
        assert_eq!(
            norm(r"\\?\UNC\Server\Share\Work\"),
            norm("file://server/share/work")
        );
        assert_eq!(norm(r"\\Server\Share"), "//server/share");
        assert_eq!(norm(r"\\?\C:\Projects"), norm("file:///c:/projects/"));
        assert_eq!(norm("C:/"), "c:/");
        assert!(path_matches_or_contains(&norm("C:/"), &norm("C:/repo")));
        assert!(!path_matches_or_contains("/", "//server/share"));
        assert!(!path_matches_or_contains(
            "//server/share",
            "//server/share2"
        ));
        assert!(norm(r"\\.\pipe\thing").is_empty());
        assert!(norm(r"\\server").is_empty());
        assert!(norm(r"D:relative").is_empty());
        assert!(norm("file://server/share/%2e%2e/elsewhere").is_empty());
        assert!(norm("file:///C:/dir%00tail").is_empty());
        assert!(norm("file:///C:/%FF").is_empty());
    }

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
        let layout =
            AntigravityLayout::from_roots(dir.path().join("home"), dir.path().join("gemini"));
        seed_summary_db(
            &layout
                .gemini_home
                .join("antigravity")
                .join("conversation_summaries.db"),
            &["conv-app-only", "conv-mirrored"],
        );
        seed_summary_db(
            &layout
                .gemini_home
                .join("antigravity-cli")
                .join("conversation_summaries.db"),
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
    fn read_summaries_sees_uncheckpointed_wal_without_touching_source_shm() {
        let dir = TempDir::new().unwrap();
        let db = dir.path().join("conversation_summaries.db");
        let conn = Connection::open(&db).unwrap();
        conn.execute_batch(
            "PRAGMA locking_mode = EXCLUSIVE;
             PRAGMA journal_mode = WAL;
             PRAGMA wal_autocheckpoint = 0;
             CREATE TABLE conversation_summaries (conversation_id TEXT PRIMARY KEY);
             INSERT INTO conversation_summaries (conversation_id) VALUES ('conv-wal-only');",
        )
        .unwrap();
        let wal = wal_path(&db);
        let shm = dir.path().join("conversation_summaries.db-shm");
        assert!(wal.is_file(), "fixture must retain an uncheckpointed WAL");
        assert!(
            !shm.exists(),
            "the source directory must not need a shared-memory sidecar"
        );

        let before = db_stamp(&db).unwrap();
        let db_bytes = fs::read(&db).unwrap();
        let wal_bytes = fs::read(&wal).unwrap();
        let snapshot = snapshot_db_with_wal(&db).unwrap().unwrap();
        let scratch = snapshot._dir.path().to_owned();
        assert!(
            snapshot
                .conn
                .is_readonly(rusqlite::DatabaseName::Main)
                .unwrap()
        );
        assert_eq!(
            snapshot
                .conn
                .query_row("PRAGMA query_only", [], |r| r.get::<_, i32>(0))
                .unwrap(),
            1
        );
        drop(snapshot);
        assert!(!scratch.exists());
        assert!(db_contains_conversation(&db, "conv-wal-only"));
        let rows = read_summaries_from_db(&db);
        assert_eq!(
            rows.iter()
                .map(|row| row.conversation_id.as_str())
                .collect::<Vec<_>>(),
            vec!["conv-wal-only"]
        );
        assert!(!shm.exists());
        assert_eq!(db_stamp(&db).unwrap(), before);
        assert_eq!(fs::read(&db).unwrap(), db_bytes);
        assert_eq!(fs::read(&wal).unwrap(), wal_bytes);
        drop(conn);
    }

    #[test]
    fn runtime_cache_reuses_misses_and_invalidates_on_wal_changes() {
        let dir = TempDir::new().unwrap();
        let layout = AntigravityLayout::from_gemini_home(dir.path());
        let mut cache = SummaryCache::default();
        let empty = cache.load(&layout);
        assert!(Arc::ptr_eq(&empty, &cache.load(&layout)));
        let open_db = |name: &str| {
            let root = dir.path().join(name);
            fs::create_dir_all(&root).unwrap();
            let writer = Connection::open(root.join("conversation_summaries.db")).unwrap();
            writer.execute_batch(
                "PRAGMA journal_mode = WAL;
                 PRAGMA wal_autocheckpoint = 0;
                 CREATE TABLE conversation_summaries (conversation_id TEXT PRIMARY KEY, title TEXT);"
            ).unwrap();
            writer
        };
        let app = open_db("antigravity");
        let cli = open_db("antigravity-cli");
        let first = cache.load(&layout);
        assert_eq!(first.origin("conv"), AntigravitySessionOrigin::Unknown);
        assert!(Arc::ptr_eq(&first, &cache.load(&layout)));
        app.execute(
            "INSERT INTO conversation_summaries VALUES ('conv', 'title')",
            [],
        )
        .unwrap();
        assert_eq!(
            cache.load(&layout).origin("conv"),
            AntigravitySessionOrigin::AppOnly
        );
        cli.execute(
            "INSERT INTO conversation_summaries VALUES ('conv', NULL)",
            [],
        )
        .unwrap();
        let mirrored = cache.load(&layout);
        assert_eq!(
            mirrored.origin("conv"),
            AntigravitySessionOrigin::CliResumable
        );
        assert_eq!(mirrored.summaries["conv"].title.as_deref(), Some("title"));
        assert!(Arc::ptr_eq(&mirrored, &cache.load(&layout)));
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
