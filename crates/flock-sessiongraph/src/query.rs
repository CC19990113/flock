//! BM25 full-text and structural query engine over the sessiongraph SQLite index.

use std::cmp::Ordering;
use std::collections::{BTreeSet, BinaryHeap, HashMap, HashSet, VecDeque};
use std::fs::File;
use std::io::{BufRead, BufReader, Cursor, Read};
use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock};
use std::time::{SystemTime, UNIX_EPOCH};

use rusqlite::types::Value as SqlValue;
use rusqlite::{Connection, OptionalExtension, params, params_from_iter};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use crate::decode::{DEFAULT_MAX_DECOMPRESSED_BYTES, decompress_session_log_bounded};
use crate::digest::{
    DigestInputEntry, MAX_DIGEST_TEXT_CHARS, extract_digests_from_entries, extract_touched_paths,
    is_virtual_device_path, line_has_error_signal, scan_source_paths, truncate_chars_with_ellipsis,
};
use crate::embed::{LocalEmbedder, cosine_similarity_i8, l2_norm, quantize_i8};
use crate::flock_rooms::{FLOCK_ROOM_SOURCE_PREFIX, read_flock_room_raw_events};
use crate::parse::{number_field, parse_iso_millis, parse_record, string_field};
use crate::redact;
use crate::scan::SessionSourceScanner;
use crate::tokenize;
use crate::write;
use crate::{SessionGraphError, SessionGraphQuery};

/// Default ceiling on one rendered snippet, in UTF-16 code units.
pub const DEFAULT_MAX_SNIPPET_CHARS: usize = 240;

const DEFAULT_PAGE_LIMIT: usize = 20;
const DEFAULT_RECALL_LIMIT: usize = 5;
const DEFAULT_DETAIL_LIMIT: usize = 50;
const DEFAULT_WINDOW_TURNS: usize = 4;
const MAX_WINDOW_TURNS: usize = 20;
const MAX_SESSION_LIMIT: usize = 200;
const ENTRY_WINDOW_PER_TURN: usize = 3;
const HEAVY_TOOL_CHARS_THRESHOLD: usize = 240;
const HEAVY_TOOL_LINES_THRESHOLD: usize = 4;
const MAX_FOLDED_TOOL_NAME_CHARS: usize = 64;
const MAX_FOLDED_TOOL_PATH_CHARS: usize = 120;
const DEFAULT_SESSION_MAX_CHARS: usize = 10_000;
const MAX_LINEAGE_DEPTH: usize = 64;
const ID_CHUNK: usize = 500;

const MAX_RECALL_LIMIT: usize = 200;
const MAX_RECALL_CARD_WORKSPACE_CHARS: usize = 72;

const MAX_RECALL_CARD_DIGEST_CHARS: usize = 160;
const MIN_RECALL_CARD_DIGEST_CHARS: usize = 64;
const MAX_RECALL_CARD_TITLE_CHARS: usize = 64;
const MAX_RECALL_CARD_FILES: usize = 3;
const MAX_RECALL_CARD_FILES_CHARS: usize = 100;
const RECALL_TOP5_TARGET_CHARS: usize = 2150;

const RRF_K: f64 = 60.0;
const RRF_BM25_WEIGHT: f64 = 1.0;
const RRF_VEC_WEIGHT: f64 = 0.85;
const BM25_CANDIDATE_LIMIT: usize = 200;
const VEC_TOP_K: usize = 200;
const SEARCH_CANDIDATE_LIMIT: usize = 500;
const MIN_VEC_COSINE: f64 = 0.12;
const RECENCY_HALF_LIFE_DAYS: f64 = 60.0;
const MS_PER_DAY: f64 = 86_400_000.0;

/// One cached quantized `i8` digest vector kept in RAM for cliff-free vector search.
#[derive(Debug, Clone)]
pub struct CachedDigestVector {
    pub digest_id: i64,
    pub session_id: String,
    pub source: String,
    pub workspace: String,
    pub chunk_idx: i64,
    pub start_time: i64,
    pub end_time: i64,
    pub has_errors: bool,
    pub files_lower: String,
    pub blob: Vec<i8>,
    pub vec_norm: f64,
}

/// Lazy in-memory quantized digest vector cache invalidated by `(index_path, indexed_at, model_id, dim)`.
#[derive(Debug, Clone)]
pub struct CachedDigestVectors {
    pub index_path: PathBuf,
    pub indexed_at: Option<i64>,
    pub model_id: Option<String>,
    pub dim: usize,
    pub mismatch_reason: Option<&'static str>,
    pub entries: Vec<CachedDigestVector>,
}

/// Thread-safe handle for the lazy in-memory quantized vector cache.
pub type DigestVectorCache = Arc<RwLock<Option<CachedDigestVectors>>>;

const SESSION_COLUMNS_S: &str = "s.id, s.source, s.workspace, s.title, s.created_at, s.last_at, \
     s.parent_session, s.origin, s.agent_preset, s.turns, s.entries";
const SESSION_COLUMNS: &str = "id, source, workspace, title, created_at, last_at, parent_session, \
     origin, agent_preset, turns, entries";

type QResult<T> = Result<T, SessionGraphError>;

fn invalid(msg: impl Into<String>) -> SessionGraphError {
    SessionGraphError::InvalidRequest(msg.into())
}

fn not_found(msg: impl Into<String>) -> SessionGraphError {
    SessionGraphError::NotFound(msg.into())
}

fn corrupt(msg: impl Into<String>) -> SessionGraphError {
    SessionGraphError::Corrupt(msg.into())
}

fn io_error(msg: impl Into<String>) -> SessionGraphError {
    SessionGraphError::Io(msg.into())
}

/// Dispatch one query (excluding `index`, which [`crate::SessionGraphEngine`] executes directly).
#[allow(dead_code)]
pub(crate) fn run_query(
    index_path: &Path,
    flock_db_path: Option<&Path>,
    request: &SessionGraphQuery,
    embedder: &dyn LocalEmbedder,
) -> QResult<Value> {
    run_query_with_context(
        index_path,
        flock_db_path,
        request,
        embedder,
        &[],
        None,
        None,
    )
}

/// Dispatch one query with registered scanners (for `event` hook) and optional vector cache.
pub(crate) fn run_query_with_context(
    index_path: &Path,
    flock_db_path: Option<&Path>,
    request: &SessionGraphQuery,
    embedder: &dyn LocalEmbedder,
    scanners: &[Box<dyn SessionSourceScanner>],
    vec_cache: Option<&DigestVectorCache>,
    vault_root: Option<&Path>,
) -> QResult<Value> {
    let op = request
        .operation
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("search");
    let mode = request
        .mode
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());

    match op {
        "search" if matches!(mode, Some(m) if m.eq_ignore_ascii_case("cards")) => {
            let connection = open_index(index_path)?;
            recall(&connection, index_path, request, embedder, vec_cache)
        }
        "search" => {
            let connection = open_index(index_path)?;
            search(&connection, request)
        }
        "recall" => {
            let connection = open_index(index_path)?;
            recall(&connection, index_path, request, embedder, vec_cache)
        }
        "session" => {
            let connection = open_index(index_path)?;
            session(&connection, request)
        }
        "session_page" | "sessionPage" => {
            let connection = open_index(index_path)?;
            let session_id = request.session_id.clone().unwrap_or_default();
            session_page(
                &connection,
                &SessionPageRequest {
                    session_id,
                    before_seq: request.before_seq,
                    before_id: request.before_seq.and(request.seq),
                    after_seq: request.start_seq,
                    after_id: request.start_seq.and(request.seq),
                    limit: request.limit,
                    max_chars: request.max_chars,
                    ..SessionPageRequest::default()
                },
            )
        }
        "memory_index" | "memoryIndex" => {
            let connection = open_index(index_path)?;
            memory_index_for(&connection, request, vault_root)
        }
        "memory_timeline" | "memoryTimeline" => {
            let connection = open_index(index_path)?;
            memory_timeline(&connection, request)
        }
        "memory_details" | "memoryDetails" => {
            let connection = open_index(index_path)?;
            memory_details(&connection, request)
        }
        "memory_evidence" | "memoryEvidence" => {
            let connection = open_index(index_path)?;
            memory_evidence(&connection, request)
        }
        "build_session_start_context" | "session_start_context" | "buildSessionStartContext" => {
            let connection = open_index(index_path)?;
            let session_id = request.session_id.as_deref().unwrap_or("");
            let context = build_session_start_context(&connection, session_id)?;
            Ok(json!({
                "operation": "build_session_start_context",
                "sessionId": redact::redact_owned(session_id),
                "context": context,
                "estimatedTokens": context.len(),
            }))
        }
        "event" => {
            let connection = open_index(index_path)?;
            event(&connection, flock_db_path, request, scanners)
        }
        "trace" => {
            let connection = open_index(index_path)?;
            trace(&connection, flock_db_path, request)
        }
        "timeline" => {
            let connection = open_index(index_path)?;
            timeline(&connection, request)
        }
        "workspaces" => {
            let connection = open_index(index_path)?;
            workspaces(&connection, request)
        }
        "touched" => {
            let connection = open_index(index_path)?;
            touched(&connection, request)
        }
        "status" => status(index_path),
        other => Err(invalid(format!(
            "unknown sessiongraph operation \"{other}\""
        ))),
    }
}

/// Open the index database read-only and verify schema version.
/// Open an existing, supported local index read-only.
pub fn open_index(index_path: &Path) -> QResult<Connection> {
    let (connection, version) = write::open_existing(index_path)?;
    readable_index(index_path, connection, version)
}

fn readable_index(index_path: &Path, connection: Connection, version: i64) -> QResult<Connection> {
    if version == write::REBUILD_ONLY_SCHEMA_VERSION {
        return Err(invalid(format!(
            "schema version {version} requires a rebuild. Run flock sessiongraph index --node local"
        )));
    }
    if !write::is_supported_schema_version(version) {
        return Err(corrupt(format!(
            "the session-graph index at \"{}\" is schema version {version}; expected {} through {}",
            index_path.display(),
            write::MIN_READABLE_SCHEMA_VERSION,
            write::SCHEMA_VERSION
        )));
    }
    let _ = connection.execute_batch("PRAGMA mmap_size=67108864; PRAGMA cache_size=-4000;");
    Ok(connection)
}

/// Recent explicit workspaces only. Never infer a partition from a room fallback.
pub fn recent_learning_workspaces(index_path: &Path) -> QResult<Vec<String>> {
    let db = open_index(index_path)?;
    let error = |e| corrupt(format!("learning workspaces: {e}"));
    let mut stmt = db
        .prepare(
            "SELECT workspace FROM session
         WHERE length(workspace) BETWEEN 1 AND 4096 AND coalesce(parent_session, '') = ''
           AND lower(coalesce(origin, '')) NOT IN ('subagent', 'plugin', 'synthetic')
         GROUP BY workspace ORDER BY max(last_at) DESC, workspace LIMIT 64",
        )
        .map_err(error)?;
    let mut workspaces = Vec::new();
    for row in stmt
        .query_map([], |row| row.get::<_, String>(0))
        .map_err(error)?
    {
        let path = row.map_err(error)?;
        if !is_internal_scratch_workspace(&path) && crate::vault::project_id(&path).is_some() {
            workspaces.push(path);
            if workspaces.len() == 8 {
                break;
            }
        }
    }
    Ok(workspaces)
}

/// A local user turn from an indexed session. No federated queries.
pub struct LearningInput {
    pub source: String,
    pub session_id: String,
    pub seq: i64,
    /// Includes clipped and very short turns, so an undo cannot skip over them.
    pub next_user_seq: Option<i64>,
    pub text: String,
}

/// Bound both traversal and result size, including for large tool-heavy sessions.
pub fn recent_learning_inputs(index_path: &Path, workspace: &str) -> QResult<Vec<LearningInput>> {
    recent_learning_inputs_with_rooms(
        index_path,
        workspace,
        &index_path.with_file_name("flock.db"),
    )
}

/// The sidecar can have an index outside FLOCK_HOME. Only consult the specified
/// local room store for real room pointers, never a path supplied by a row.
pub fn recent_learning_inputs_with_rooms(
    index_path: &Path,
    workspace: &str,
    room_db: &Path,
) -> QResult<Vec<LearningInput>> {
    if workspace.trim().is_empty() {
        return Err(invalid("learning requires an exact workspace"));
    }
    let db = open_index(index_path)?;
    let sql_error = |e| corrupt(format!("learning inputs: {e}"));
    let mut stmt = db
        .prepare(
            "WITH recent AS (
           SELECT id, source, last_at, source_path, turns FROM session
           WHERE workspace = ?1
             AND coalesce(parent_session, '') = ''
             -- Older Grok rows have neither parent_session nor a child origin.
             AND (source <> 'grok' OR replace(source_path, char(92), '/')
                  NOT LIKE '%/agent-transcripts/%/subagents/%')
             -- Until reindexed, Antigravity prefixes can look like complete turns.
             AND (source <> 'antigravity' OR EXISTS (
                  SELECT 1 FROM meta WHERE key = 'fileset:' || session.id
                  AND value GLOB ?2 || '*'))
             AND lower(coalesce(origin, '')) NOT IN ('subagent', 'plugin', 'synthetic')
           ORDER BY last_at DESC, id LIMIT 100
         )
         SELECT s.source, s.id, e.seq, e.text,
           (SELECT later.seq FROM entry later
            WHERE later.session_id = s.id AND later.kind = 'user' AND later.seq > e.seq
            ORDER BY later.seq LIMIT 1), s.turns
         FROM recent s
         LEFT JOIN entry e ON e.id IN (
           SELECT id FROM entry WHERE session_id = s.id ORDER BY seq DESC LIMIT 256
         ) AND e.kind = 'user'
         WHERE (e.clipped = 0 AND length(e.text) BETWEEN 4 AND 320)
            OR (e.id IS NULL AND s.source = 'flock_rooms' AND s.source_path = 'flock-room://' || s.id)
         ORDER BY s.last_at DESC, s.id, e.seq DESC LIMIT 501",
        )
        .map_err(sql_error)?;
    let mut rows = stmt
        .query([workspace, crate::antigravity::INDEX_PREFIX])
        .map_err(sql_error)?;
    let mut inputs = Vec::new();
    let mut rooms = None;
    while let Some(row) = rows.next().map_err(sql_error)? {
        let session_id: String = row.get(1).map_err(sql_error)?;
        if let Some(seq) = row.get(2).map_err(sql_error)? {
            inputs.push(LearningInput {
                source: row.get(0).map_err(sql_error)?,
                session_id,
                seq,
                text: row.get(3).map_err(sql_error)?,
                next_user_seq: row.get(4).map_err(sql_error)?,
            });
        } else if room_db.is_file() {
            let db = match &mut rooms {
                Some(db) => db,
                None => rooms.insert(crate::flock_rooms::open_flock_ro(room_db).map_err(io_error)?),
            };
            let turns = row.get(5).map_err(sql_error)?;
            inputs.extend(
                crate::flock_rooms::learning_turns(db, &session_id, workspace, turns)
                    .map_err(sql_error)?,
            );
        }
        if inputs.len() >= 501 {
            inputs.truncate(501);
            break;
        }
    }
    Ok(inputs)
}

// ---------------------------------------------------------------------------------------------
// search
// ---------------------------------------------------------------------------------------------

struct MatchRow {
    id: i64,
    session_id: String,
    kind: String,
    time: i64,
    seq: i64,
    score: f64,
}

impl MatchRow {
    fn weighted(&self) -> f64 {
        self.score / kind_weight(&self.kind)
    }
}

fn kind_weight(kind: &str) -> f64 {
    match kind {
        "user" => 1.0,
        "title" => 1.1,
        "session_link" => 1.1,
        "assistant" => 1.2,
        "tool" => 1.5,
        "tool_result" => 1.6,
        _ => 1.0,
    }
}

fn beats(candidate: &MatchRow, current: &MatchRow) -> bool {
    match candidate.score.partial_cmp(&current.score) {
        Some(Ordering::Less) => true,
        Some(Ordering::Greater) => false,
        _ => {
            if candidate.time != current.time {
                candidate.time > current.time
            } else {
                candidate.id < current.id
            }
        }
    }
}

fn cmp_score(left: f64, right: f64) -> Ordering {
    left.total_cmp(&right)
}

fn cmp_ranked(left: &MatchRow, right: &MatchRow) -> Ordering {
    cmp_score(left.weighted(), right.weighted())
        .then_with(|| right.time.cmp(&left.time))
        .then_with(|| left.seq.cmp(&right.seq))
        .then_with(|| left.id.cmp(&right.id))
}

fn cmp_plain(left: &MatchRow, right: &MatchRow) -> Ordering {
    cmp_score(left.weighted(), right.weighted())
        .then_with(|| right.time.cmp(&left.time))
        .then_with(|| left.id.cmp(&right.id))
}

struct HitDetail {
    session_id: String,
    source: String,
    title: Option<String>,
    workspace: String,
    time: i64,
    kind: String,
    seq: i64,
    turn: Option<i64>,
    text: String,
}

fn search(connection: &Connection, request: &SessionGraphQuery) -> QResult<Value> {
    let query = request.query.as_deref().unwrap_or("");
    let tokenize::QueryTokens {
        tokens,
        query_truncated,
    } = tokenize::query_tokens_with_status(query);
    let Some(match_expr) = build_fts_match_expr(&tokens, "AND") else {
        return Ok(search_result(Vec::new(), 0, false, false, query_truncated));
    };
    if let Some(kinds) = &request.kinds
        && kinds.is_empty()
    {
        return Ok(search_result(Vec::new(), 0, false, false, query_truncated));
    }

    let transaction = connection
        .unchecked_transaction()
        .map_err(|error| corrupt(format!("begin search: {error}")))?;
    let (matches, candidate_capped) = scan_matches(&transaction, request, &match_expr)?;

    let dedupe = request.dedupe_by_session != Some(false);
    let ranked = if dedupe {
        rank_deduped(matches)
    } else {
        let mut rows = matches;
        rows.sort_by(cmp_plain);
        rows
    };
    let total = ranked.len();
    let limit = request.limit.unwrap_or(DEFAULT_PAGE_LIMIT);
    let offset = request.offset.unwrap_or(0);
    let page: Vec<&MatchRow> = if limit == 0 {
        Vec::new()
    } else {
        ranked.iter().skip(offset).take(limit).collect()
    };

    let ids: Vec<i64> = page.iter().map(|row| row.id).collect();
    let details = read_hit_details(&transaction, &ids)?;
    transaction
        .commit()
        .map_err(|error| corrupt(format!("end search: {error}")))?;

    let terms = highlight_terms(tokens);
    let cap = max_snippet_chars(request);
    let mut clipped = false;
    let mut hits = Vec::with_capacity(page.len());
    for row in &page {
        let Some(detail) = details.get(&row.id) else {
            continue;
        };
        validate_kind(&detail.kind)?;
        let rendered = render_snippet(&detail.text, &terms, cap);
        if rendered.clipped {
            clipped = true;
        }
        let mut hit = Map::new();
        hit.insert("sessionId".to_owned(), json!(detail.session_id));
        hit.insert(
            "source".to_owned(),
            json!(redact::redact_owned(&detail.source)),
        );
        if let Some(title) = optional_text(&detail.title) {
            hit.insert("title".to_owned(), json!(redact::redact_owned(title)));
        }
        hit.insert(
            "workspace".to_owned(),
            json!(redact::redact_owned(&detail.workspace)),
        );
        hit.insert("time".to_owned(), json!(detail.time));
        hit.insert("kind".to_owned(), json!(detail.kind));
        hit.insert("seq".to_owned(), json!(detail.seq));
        // SQLite BM25 sorts ascending with better matches producing more-negative values.
        hit.insert("score".to_owned(), json!((-row.weighted()).max(0.0)));
        if let Some(turn) = detail.turn {
            hit.insert("turn".to_owned(), json!(turn));
        }
        hit.insert("snippet".to_owned(), json!(rendered.snippet));
        hit.insert(
            "length".to_owned(),
            json!(detail.text.encode_utf16().count()),
        );
        hits.push(Value::Object(hit));
    }
    let truncated = total > offset.saturating_add(hits.len()) || clipped || candidate_capped;
    Ok(search_result(
        hits,
        total as i64,
        truncated,
        candidate_capped,
        query_truncated,
    ))
}

fn highlight_terms(mut terms: Vec<String>) -> Vec<String> {
    terms.sort_by(|left, right| {
        right
            .encode_utf16()
            .count()
            .cmp(&left.encode_utf16().count())
    });
    terms
}

fn build_entry_filters(
    connection: &Connection,
    request: &SessionGraphQuery,
) -> QResult<(Vec<String>, Vec<SqlValue>)> {
    let mut filters = Vec::new();
    let mut values = Vec::new();
    if let Some(session_id) = &request.session_id {
        filters.push("e.session_id = ?".to_owned());
        values.push(SqlValue::Text(resolve_session_id(
            connection,
            session_id,
            SessionReference::SearchFilter,
        )?));
    }
    if let Some(kinds) = &request.kinds {
        let placeholders = vec!["?"; kinds.len()].join(", ");
        filters.push(format!("e.kind IN ({placeholders})"));
        for kind in kinds {
            values.push(SqlValue::Text(kind.clone()));
        }
    }
    if let Some(source) = request
        .source
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        filters.push(
            "EXISTS (SELECT 1 FROM session src WHERE src.id = e.session_id AND src.source = ?)"
                .to_owned(),
        );
        values.push(SqlValue::Text(source.to_owned()));
    }
    if let Some((clause, value)) = workspace_clause("w.workspace", request.workspace.as_deref()) {
        filters.push(format!(
            "EXISTS (SELECT 1 FROM session w WHERE w.id = e.session_id AND {clause})"
        ));
        values.push(SqlValue::Text(value));
    }
    if let Some(since) = request.since {
        filters.push("e.time >= ?".to_owned());
        values.push(SqlValue::Integer(since));
    }
    if let Some(until) = request.until {
        filters.push("e.time <= ?".to_owned());
        values.push(SqlValue::Integer(until));
    }
    if let Some(file_filter) = request
        .file
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let pattern = format!(
            "%{}%",
            escape_like(&file_filter.replace('\\', "/").to_ascii_lowercase())
        );
        filters.push("lower(replace(e.text, '\\', '/')) LIKE ? ESCAPE '\\'".to_owned());
        values.push(SqlValue::Text(pattern));
    }
    if let Some(has_errors) = request.has_errors {
        let predicate = "(lower(e.text) LIKE '%error[e%' OR lower(e.text) LIKE '%panicked at%' \
             OR lower(e.text) LIKE '%exception:%' OR lower(e.text) LIKE '%errno%' \
             OR e.text LIKE '%FAILED%' OR lower(e.text) LIKE '%exit code%' \
             OR lower(e.text) LIKE '%fatal:%')";
        filters.push(if has_errors {
            predicate.to_owned()
        } else {
            format!("NOT {predicate}")
        });
    }

    Ok((filters, values))
}

fn scan_matches(
    connection: &Connection,
    request: &SessionGraphQuery,
    match_expression: &str,
) -> QResult<(Vec<MatchRow>, bool)> {
    let (mut filters, mut values) = build_entry_filters(connection, request)?;
    filters.push("entry_fts MATCH ?".to_owned());
    values.push(SqlValue::Text(match_expression.to_owned()));

    let sql = format!(
        "SELECT e.id, e.session_id, e.kind, e.time, e.seq, bm25(entry_fts) AS score
           FROM entry_fts JOIN entry e ON e.id = entry_fts.rowid
          WHERE {}
          ORDER BY bm25(entry_fts) ASC, e.time DESC, e.seq ASC, e.id ASC
          LIMIT {}",
        filters.join(" AND "),
        SEARCH_CANDIDATE_LIMIT + 1
    );
    let mut statement = connection
        .prepare(&sql)
        .map_err(|error| corrupt(format!("search: {error}")))?;
    let rows = statement
        .query_map(params_from_iter(values.iter()), |row| {
            Ok(MatchRow {
                id: row.get(0)?,
                session_id: row.get(1)?,
                kind: row.get(2)?,
                time: row.get(3)?,
                seq: row.get(4)?,
                score: row.get(5)?,
            })
        })
        .map_err(|error| corrupt(format!("search: {error}")))?;
    let mut matches = Vec::new();
    for row in rows {
        matches.push(row.map_err(|error| corrupt(format!("search: {error}")))?);
    }
    let capped = matches.len() > SEARCH_CANDIDATE_LIMIT;
    matches.truncate(SEARCH_CANDIDATE_LIMIT);
    Ok((matches, capped))
}

fn rank_deduped(matches: Vec<MatchRow>) -> Vec<MatchRow> {
    let mut best: HashMap<String, MatchRow> = HashMap::new();
    for row in matches {
        match best.get(&row.session_id) {
            Some(current) if !beats(&row, current) => {}
            _ => {
                best.insert(row.session_id.clone(), row);
            }
        }
    }
    let mut ranked: Vec<MatchRow> = best.into_values().collect();
    ranked.sort_by(cmp_ranked);
    ranked
}

fn read_hit_details(connection: &Connection, ids: &[i64]) -> QResult<HashMap<i64, HitDetail>> {
    let mut details: HashMap<i64, HitDetail> = HashMap::with_capacity(ids.len());
    for chunk in ids.chunks(ID_CHUNK) {
        let placeholders = vec!["?"; chunk.len()].join(", ");
        let sql = format!(
            "SELECT e.id, e.session_id, s.source, s.title, s.workspace, e.time, e.kind, e.seq, e.turn,
                    e.text
               FROM entry e JOIN session s ON s.id = e.session_id
              WHERE e.id IN ({placeholders})"
        );
        let mut statement = connection
            .prepare(&sql)
            .map_err(|error| corrupt(format!("read search page: {error}")))?;
        let values: Vec<SqlValue> = chunk.iter().map(|id| SqlValue::Integer(*id)).collect();
        let rows = statement
            .query_map(params_from_iter(values.iter()), |row| {
                Ok((
                    row.get::<_, i64>(0)?,
                    HitDetail {
                        session_id: row.get(1)?,
                        source: row.get(2)?,
                        title: row.get(3)?,
                        workspace: row.get(4)?,
                        time: row.get(5)?,
                        kind: row.get(6)?,
                        seq: row.get(7)?,
                        turn: row.get(8)?,
                        text: redact::redact_owned(&row.get::<_, String>(9)?),
                    },
                ))
            })
            .map_err(|error| corrupt(format!("read search page: {error}")))?;
        for row in rows {
            let (id, detail) =
                row.map_err(|error| corrupt(format!("read search page: {error}")))?;
            details.insert(id, detail);
        }
    }
    Ok(details)
}

fn search_result(
    hits: Vec<Value>,
    total: i64,
    truncated: bool,
    candidate_capped: bool,
    query_truncated: bool,
) -> Value {
    let mut map = Map::new();
    map.insert("operation".to_owned(), json!("search"));
    map.insert("hits".to_owned(), Value::Array(hits));
    map.insert("total".to_owned(), json!(total));
    map.insert(
        "truncated".to_owned(),
        json!(truncated || query_truncated || candidate_capped),
    );
    RetrievalStatus {
        candidate_capped,
        query_truncated,
        ..Default::default()
    }
    .write_json(&mut map);
    Value::Object(map)
}

// ---------------------------------------------------------------------------------------------
// Hybrid digest search (digest_fts BM25 AND/OR + quantized vector cosine + RRF)
// ---------------------------------------------------------------------------------------------

/// One ranked L1 digest hit produced by [`hybrid_search_digests`].
#[derive(Debug, Clone, PartialEq)]
pub struct HybridDigestHit {
    pub digest_id: i64,
    pub source: String,
    pub session_id: String,
    pub chunk_idx: i64,
    pub workspace: String,
    pub title: Option<String>,
    pub start_seq: i64,
    pub end_seq: i64,
    pub start_turn: Option<i64>,
    pub end_turn: Option<i64>,
    pub start_time: i64,
    pub end_time: i64,
    pub intent: String,
    pub conclusion: String,
    pub errors: String,
    pub files: Vec<String>,
    pub digest_text: String,
    pub rrf_score: f64,
    pub bm25_rank: Option<usize>,
    pub vec_rank: Option<usize>,
    pub vec_similarity: Option<f64>,
    pub exact_and: bool,
    pub term_coverage: f64,
}

/// Paginated output from [`hybrid_search_digests`].
#[derive(Debug, Clone, PartialEq)]
pub struct HybridDigestSearchResult {
    pub hits: Vec<HybridDigestHit>,
    pub total: usize,
    pub truncated: bool,
}

#[derive(Debug, Clone)]
struct DigestCandidateMeta {
    digest_id: i64,
    session_id: String,
    chunk_idx: i64,
    end_time: i64,
    workspace: String,
    bm25_rank: Option<usize>,
    vec_rank: Option<usize>,
    vec_similarity: Option<f64>,
    exact_and: bool,
    rrf_score: f64,
}

#[derive(Debug, Clone)]
struct DigestRowDetail {
    digest_id: i64,
    source: String,
    session_id: String,
    chunk_idx: i64,
    workspace: String,
    title: Option<String>,
    start_seq: i64,
    end_seq: i64,
    start_turn: Option<i64>,
    end_turn: Option<i64>,
    start_time: i64,
    end_time: i64,
    intent: String,
    conclusion: String,
    errors: String,
    files: Vec<String>,
    digest_text: String,
}

fn table_exists(connection: &Connection, table_name: &str) -> QResult<bool> {
    Ok(connection
        .query_row(
            "SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = ?1 LIMIT 1",
            params![table_name],
            |_| Ok(true),
        )
        .optional()
        .map_err(|error| corrupt(format!("check table {table_name}: {error}")))?
        .unwrap_or(false))
}

fn build_digest_filters(
    connection: &Connection,
    request: &SessionGraphQuery,
    alias: &str,
) -> QResult<(Vec<String>, Vec<SqlValue>)> {
    let mut filters = Vec::new();
    let mut values = Vec::new();

    if let Some(session_id) = &request.session_id {
        let resolved = resolve_session_id(connection, session_id, SessionReference::SearchFilter)?;
        filters.push(format!("{alias}.session_id = ?"));
        values.push(SqlValue::Text(resolved));
    }
    if let Some(source) = request
        .source
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        filters.push(format!("{alias}.source = ?"));
        values.push(SqlValue::Text(source.to_owned()));
    }
    if let Some((clause, value)) =
        workspace_clause(&format!("{alias}.workspace"), request.workspace.as_deref())
    {
        filters.push(clause);
        values.push(SqlValue::Text(value));
    }
    if let Some(since) = request.since {
        filters.push(format!("{alias}.end_time >= ?"));
        values.push(SqlValue::Integer(since));
    }
    if let Some(until) = request.until {
        filters.push(format!("{alias}.start_time <= ?"));
        values.push(SqlValue::Integer(until));
    }
    if let Some(has_errors) = request.has_errors {
        if has_errors {
            filters.push(format!("trim({alias}.errors) != ''"));
        } else {
            filters.push(format!("trim({alias}.errors) = ''"));
        }
    }
    if let Some(file_filter) = request
        .file
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let pattern = format!(
            "%{}%",
            escape_like(&file_filter.replace('\\', "/").to_ascii_lowercase())
        );
        filters.push(format!(
            "lower(replace({alias}.files_json, '\\', '/')) LIKE ? ESCAPE '\\'"
        ));
        values.push(SqlValue::Text(pattern));
    }
    if let Some(kinds) = &request.kinds
        && !kinds.is_empty()
    {
        let placeholders = vec!["?"; kinds.len()].join(", ");
        filters.push(format!(
            "EXISTS (SELECT 1 FROM entry e WHERE e.session_id = {alias}.session_id \
             AND e.seq >= {alias}.start_seq AND e.seq <= {alias}.end_seq \
             AND e.kind IN ({placeholders}))"
        ));
        for kind in kinds {
            values.push(SqlValue::Text(kind.clone()));
        }
    }

    Ok((filters, values))
}

fn build_fts_match_expr(tokens: &[String], operator: &str) -> Option<String> {
    if tokens.is_empty() {
        return None;
    }
    let sep = format!(" {operator} ");
    Some(
        tokens
            .iter()
            .map(|token| format!("\"{}\"", token.replace('"', "\"\"")))
            .collect::<Vec<_>>()
            .join(&sep),
    )
}

#[derive(Debug, Clone)]
struct Bm25DigestRow {
    digest_id: i64,
    session_id: String,
    chunk_idx: i64,
    end_time: i64,
    workspace: String,
}

fn scan_digest_bm25(
    connection: &Connection,
    match_expr: &str,
    filters: &[String],
    filter_values: &[SqlValue],
    limit: usize,
) -> QResult<Vec<Bm25DigestRow>> {
    let mut all_filters = Vec::with_capacity(filters.len() + 1);
    all_filters.push("digest_fts MATCH ?".to_owned());
    all_filters.extend(filters.iter().cloned());

    let mut values = Vec::with_capacity(filter_values.len() + 2);
    values.push(SqlValue::Text(match_expr.to_owned()));
    values.extend(filter_values.iter().cloned());
    values.push(SqlValue::Integer(as_sql_int(limit)));

    let sql = format!(
        "SELECT d.id, d.session_id, d.chunk_idx, d.end_time, d.workspace
           FROM digest_fts
           JOIN session_digest d ON d.id = digest_fts.rowid
          WHERE {}
          ORDER BY bm25(digest_fts) ASC, d.end_time DESC, d.chunk_idx ASC, d.id ASC
          LIMIT ?",
        all_filters.join(" AND ")
    );
    let mut stmt = connection
        .prepare(&sql)
        .map_err(|error| corrupt(format!("hybrid bm25 search: {error}")))?;
    let rows = stmt
        .query_map(params_from_iter(values.iter()), |row| {
            Ok(Bm25DigestRow {
                digest_id: row.get(0)?,
                session_id: row.get(1)?,
                chunk_idx: row.get(2)?,
                end_time: row.get(3)?,
                workspace: row.get(4)?,
            })
        })
        .map_err(|error| corrupt(format!("hybrid bm25 search: {error}")))?;
    let mut out = Vec::new();
    for row in rows {
        out.push(row.map_err(|error| corrupt(format!("hybrid bm25 search: {error}")))?);
    }
    Ok(out)
}

fn scan_digest_bm25_with_or_fallback(
    connection: &Connection,
    tokens: &[String],
    filters: &[String],
    filter_values: &[SqlValue],
) -> QResult<(Vec<Bm25DigestRow>, HashSet<i64>, bool)> {
    if tokens.is_empty() {
        return Ok((Vec::new(), HashSet::new(), false));
    }

    let mut merged = Vec::new();
    let mut seen_ids = HashSet::new();
    let mut exact_and_ids = HashSet::new();
    let mut candidate_capped = false;

    if let Some(and_expr) = build_fts_match_expr(tokens, "AND") {
        let and_rows = scan_digest_bm25(
            connection,
            &and_expr,
            filters,
            filter_values,
            BM25_CANDIDATE_LIMIT + 1,
        )?;
        candidate_capped |= and_rows.len() > BM25_CANDIDATE_LIMIT;
        for row in and_rows.into_iter().take(BM25_CANDIDATE_LIMIT) {
            if seen_ids.insert(row.digest_id) {
                exact_and_ids.insert(row.digest_id);
                merged.push(row);
            }
        }
    }

    if tokens.len() > 1
        && !candidate_capped
        && let Some(or_expr) = build_fts_match_expr(tokens, "OR")
    {
        let or_rows = scan_digest_bm25(
            connection,
            &or_expr,
            filters,
            filter_values,
            BM25_CANDIDATE_LIMIT + 1,
        )?;
        candidate_capped |= or_rows.len() > BM25_CANDIDATE_LIMIT;
        for row in or_rows.into_iter().take(BM25_CANDIDATE_LIMIT) {
            if seen_ids.insert(row.digest_id) {
                if merged.len() == BM25_CANDIDATE_LIMIT {
                    candidate_capped = true;
                    break;
                }
                merged.push(row);
            }
        }
    }

    Ok((merged, exact_and_ids, candidate_capped))
}

#[derive(Debug, Clone)]
struct VecDigestCandidate {
    digest_id: i64,
    session_id: String,
    chunk_idx: i64,
    end_time: i64,
    workspace: String,
    similarity: f64,
}

// The heap borrows entries so even an evicted candidate never needs a
// session/workspace allocation. Only the final k results are materialized.
struct VecHeapItem<'a> {
    entry: &'a CachedDigestVector,
    similarity: f64,
}

impl PartialEq for VecHeapItem<'_> {
    fn eq(&self, other: &Self) -> bool {
        self.cmp(other) == Ordering::Equal
    }
}

impl Eq for VecHeapItem<'_> {}

impl PartialOrd for VecHeapItem<'_> {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for VecHeapItem<'_> {
    fn cmp(&self, other: &Self) -> Ordering {
        // Reverse quality so BinaryHeap::peek is the worst retained result.
        other
            .similarity
            .total_cmp(&self.similarity)
            .then_with(|| other.entry.end_time.cmp(&self.entry.end_time))
            .then_with(|| self.entry.chunk_idx.cmp(&other.entry.chunk_idx))
            .then_with(|| self.entry.digest_id.cmp(&other.entry.digest_id))
    }
}

#[derive(Default)]
struct VectorMatches {
    rows: Vec<VecDigestCandidate>,
    capped: bool,
    mismatch: Option<&'static str>,
}

impl VectorMatches {
    fn mismatch(reason: &'static str) -> Self {
        Self {
            mismatch: Some(reason),
            ..Self::default()
        }
    }
}

#[cfg(test)]
thread_local! {
    pub(crate) static VECTOR_LOAD_COUNT: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[derive(PartialEq)]
struct VectorCacheKey {
    index_path: PathBuf,
    indexed_at: Option<i64>,
    model_id: Option<String>,
    dim: usize,
}

impl VectorCacheKey {
    fn mismatch(&self, embedder: &dyn LocalEmbedder) -> Option<&'static str> {
        if embedder.model_id().trim().is_empty()
            || self.model_id.as_deref() != Some(embedder.model_id())
        {
            return Some("missing or incompatible embedder_model_id");
        }
        if self.dim == 0 || self.dim != embedder.dim() {
            return Some("missing or incompatible embedder_dim");
        }
        None
    }

    fn matches(&self, cached: &CachedDigestVectors) -> bool {
        self.index_path == cached.index_path
            && self.indexed_at == cached.indexed_at
            && self.model_id == cached.model_id
            && self.dim == cached.dim
    }
}

// Read all metadata from one SQLite snapshot and propagate database errors.
fn vector_cache_key(connection: &Connection, index_path: &Path) -> QResult<VectorCacheKey> {
    connection
        .query_row(
            "SELECT (SELECT value FROM meta WHERE key = ?1),
                (SELECT value FROM meta WHERE key = ?2),
                (SELECT value FROM meta WHERE key = ?3)",
            params![
                write::META_INDEXED_AT,
                write::META_EMBEDDER_MODEL_ID,
                write::META_EMBEDDER_DIM
            ],
            |row| {
                Ok(VectorCacheKey {
                    index_path: index_path.to_owned(),
                    indexed_at: row
                        .get::<_, Option<String>>(0)?
                        .and_then(|v| v.parse().ok()),
                    model_id: row.get(1)?,
                    dim: row
                        .get::<_, Option<String>>(2)?
                        .and_then(|v| v.parse().ok())
                        .unwrap_or(0),
                })
            },
        )
        .map_err(|error| corrupt(format!("read digest vector generation: {error}")))
}

// idx_vec_cache excludes zero-norm rows, whose nonempty blobs still need validation.
const LOAD_DIGEST_VECTORS: &str = "SELECT id, session_id, source, workspace, chunk_idx,
            start_time, end_time, errors, files_json, vec_blob, vec_norm
       FROM session_digest NOT INDEXED";

fn load_all_digest_vectors(
    connection: &Connection,
    key: VectorCacheKey,
) -> QResult<CachedDigestVectors> {
    let mut cached = CachedDigestVectors {
        index_path: key.index_path,
        indexed_at: key.indexed_at,
        model_id: key.model_id,
        dim: key.dim,
        mismatch_reason: None,
        entries: Vec::new(),
    };
    if !write::has_table_column(connection, "session_digest", "vec_blob")
        || !write::has_table_column(connection, "session_digest", "vec_norm")
    {
        cached.mismatch_reason = Some("index has no quantized embedding columns");
        return Ok(cached);
    }
    read_digest_vectors(connection, &mut cached)
        .map_err(|error| corrupt(format!("load digest vector cache: {error}")))?;
    Ok(cached)
}

fn read_digest_vectors(
    connection: &Connection,
    cached: &mut CachedDigestVectors,
) -> rusqlite::Result<()> {
    use rusqlite::types::ValueRef;

    #[cfg(test)]
    VECTOR_LOAD_COUNT.with(|count| count.set(count.get() + 1));
    let mut stmt = connection.prepare(LOAD_DIGEST_VECTORS)?;
    let mut rows = stmt.query([])?;
    while let Some(row) = rows.next()? {
        let raw = match row.get_ref(9)? {
            ValueRef::Null | ValueRef::Blob([]) | ValueRef::Text([]) => continue, // Pending backfill.
            ValueRef::Blob(bytes) if bytes.len() == cached.dim => bytes,
            _ => {
                cached.entries = Vec::new();
                cached.mismatch_reason = Some("stored vector length differs from embedder_dim");
                break;
            }
        };
        let vec_norm: f64 = row.get(10)?;
        if !vec_norm.is_finite() || vec_norm <= 0.0 {
            continue;
        }
        let errors: String = row.get(7)?;
        let files_json: String = row.get(8)?;
        cached.entries.push(CachedDigestVector {
            digest_id: row.get(0)?,
            session_id: row.get(1)?,
            source: row.get(2)?,
            workspace: row.get(3)?,
            chunk_idx: row.get(4)?,
            start_time: row.get(5)?,
            end_time: row.get(6)?,
            has_errors: !errors.trim().is_empty(),
            files_lower: files_json.replace('\\', "/").to_ascii_lowercase(),
            blob: raw.iter().map(|&b| b as i8).collect(),
            vec_norm,
        });
    }
    Ok(())
}

fn with_vector_cache(
    connection: &Connection,
    index_path: &Path,
    embedder: &dyn LocalEmbedder,
    cache: Option<&DigestVectorCache>,
    score: impl FnOnce(&CachedDigestVectors) -> QResult<VectorMatches>,
) -> QResult<VectorMatches> {
    const MAX_LOAD_ATTEMPTS: usize = 3;
    for attempt in 0..=MAX_LOAD_ATTEMPTS {
        // Score under the same read guard that verified the generation.
        let guard = cache.and_then(|cache| cache.read().ok());
        let key = vector_cache_key(connection, index_path)?;
        if let Some(reason) = key.mismatch(embedder) {
            return Ok(VectorMatches::mismatch(reason));
        }
        let Some(cache) = cache else {
            return score(&load_all_digest_vectors(connection, key)?);
        };
        if let Some(Some(cached)) = guard.as_deref()
            && key.matches(cached)
        {
            return score(cached);
        }
        drop(guard);
        if attempt == MAX_LOAD_ATTEMPTS {
            break;
        }

        // The read guard is gone. Only one loader per cache can pass this check.
        let mut guard = cache.write().unwrap_or_else(|poisoned| {
            let mut guard = poisoned.into_inner();
            *guard = None;
            cache.clear_poison();
            guard
        });
        if guard.as_ref().is_some_and(|cached| key.matches(cached))
            || vector_cache_key(connection, index_path)? != key
        {
            continue;
        }
        let fresh = load_all_digest_vectors(connection, key)?;
        if vector_cache_key(connection, index_path)?.matches(&fresh) {
            *guard = Some(fresh);
        }
        // Drop the write guard and recheck, including concurrent invalidations.
    }
    Err(io_error(
        "digest vector index changed repeatedly during cache load",
    ))
}

fn matches_workspace_filter(filter: Option<&str>, workspace: &str) -> bool {
    let Some(ws) = filter.filter(|s| !s.is_empty()) else {
        return true;
    };
    if ws.ends_with('/') || ws.ends_with('\\') {
        workspace.starts_with(ws)
    } else {
        workspace == ws
    }
}

fn resolve_kinds_digest_allowlist(
    connection: &Connection,
    request: &SessionGraphQuery,
) -> QResult<Option<HashSet<i64>>> {
    let Some(kinds) = request.kinds.as_ref().filter(|k| !k.is_empty()) else {
        return Ok(None);
    };
    let placeholders = vec!["?"; kinds.len()].join(", ");
    let sql = format!(
        "SELECT d.id FROM session_digest d
          WHERE EXISTS (
            SELECT 1 FROM entry e
             WHERE e.session_id = d.session_id
               AND e.seq >= d.start_seq AND e.seq <= d.end_seq
               AND e.kind IN ({placeholders})
          )"
    );
    let mut stmt = connection
        .prepare(&sql)
        .map_err(|error| corrupt(format!("digest kinds filter: {error}")))?;
    let values: Vec<SqlValue> = kinds.iter().map(|k| SqlValue::Text(k.clone())).collect();
    let rows = stmt
        .query_map(params_from_iter(values.iter()), |row| row.get::<_, i64>(0))
        .map_err(|error| corrupt(format!("digest kinds filter: {error}")))?;
    let mut allowed = HashSet::new();
    for row in rows {
        allowed.insert(row.map_err(|error| corrupt(format!("digest kinds filter: {error}")))?);
    }
    Ok(Some(allowed))
}

fn score_cached_vectors(
    entries: &[CachedDigestVector],
    query_q: &[i8],
    query_norm: f64,
    request: &SessionGraphQuery,
    resolved_session_id: Option<&str>,
    kinds_allowlist: Option<&HashSet<i64>>,
    top_k: usize,
) -> VectorMatches {
    let source_filter = request
        .source
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let file_filter = request
        .file
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| s.replace('\\', "/").to_ascii_lowercase());

    if top_k == 0
        || query_q.is_empty()
        || !query_norm.is_finite()
        || query_norm <= 0.0
        || request.kinds.as_ref().is_some_and(Vec::is_empty)
    {
        return VectorMatches::default();
    }
    let mut scored = BinaryHeap::with_capacity(top_k.min(entries.len()));
    let mut capped = false;
    for entry in entries {
        if !entry.blob.is_empty() && entry.blob.len() != query_q.len() {
            return VectorMatches::mismatch("cached vector length differs from embedder_dim");
        }
        if entry.blob.is_empty() || !entry.vec_norm.is_finite() || entry.vec_norm <= 0.0 {
            continue;
        }
        if let Some(sid) = resolved_session_id
            && entry.session_id != sid
        {
            continue;
        }
        if let Some(src) = source_filter
            && entry.source != src
        {
            continue;
        }
        if !matches_workspace_filter(request.workspace.as_deref(), &entry.workspace) {
            continue;
        }
        if let Some(since) = request.since
            && entry.end_time < since
        {
            continue;
        }
        if let Some(until) = request.until
            && entry.start_time > until
        {
            continue;
        }
        if let Some(has_errors) = request.has_errors
            && entry.has_errors != has_errors
        {
            continue;
        }
        if let Some(ref ff) = file_filter
            && !entry.files_lower.contains(ff)
        {
            continue;
        }
        if let Some(allow) = kinds_allowlist
            && !allow.contains(&entry.digest_id)
        {
            continue;
        }
        let similarity = cosine_similarity_i8(query_q, query_norm, &entry.blob, entry.vec_norm);
        if !similarity.is_finite() || similarity < MIN_VEC_COSINE {
            continue;
        }
        let candidate = VecHeapItem { entry, similarity };
        if scored.len() < top_k {
            scored.push(candidate);
        } else if let Some(mut worst) = scored.peek_mut() {
            capped = true;
            if candidate < *worst {
                *worst = candidate;
            }
        }
    }

    let rows = scored
        .into_sorted_vec()
        .into_iter()
        .map(|item| {
            let entry = item.entry;
            VecDigestCandidate {
                digest_id: entry.digest_id,
                session_id: entry.session_id.clone(),
                chunk_idx: entry.chunk_idx,
                end_time: entry.end_time,
                workspace: entry.workspace.clone(),
                similarity: item.similarity,
            }
        })
        .collect();
    VectorMatches {
        rows,
        capped,
        mismatch: None,
    }
}

fn scan_digest_vectors(
    connection: &Connection,
    index_path: &Path,
    query: &str,
    request: &SessionGraphQuery,
    embedder: &dyn LocalEmbedder,
    vec_cache: Option<&DigestVectorCache>,
    top_k: usize,
) -> QResult<VectorMatches> {
    with_vector_cache(connection, index_path, embedder, vec_cache, |cached| {
        score_digest_query(connection, cached, query, request, embedder, top_k)
    })
}

fn score_digest_query(
    connection: &Connection,
    cached: &CachedDigestVectors,
    query: &str,
    request: &SessionGraphQuery,
    embedder: &dyn LocalEmbedder,
    top_k: usize,
) -> QResult<VectorMatches> {
    if let Some(reason) = cached.mismatch_reason {
        return Ok(VectorMatches::mismatch(reason));
    }
    let query_vec = embedder.embed(query);
    if query_vec.len() != embedder.dim() {
        return Ok(VectorMatches::mismatch(
            "query vector length differs from embedder_dim",
        ));
    }
    if query_vec.iter().any(|v| !v.is_finite()) || l2_norm(&query_vec) <= 1e-12 || top_k == 0 {
        return Ok(VectorMatches::default());
    }
    let (query_blob, query_norm) = quantize_i8(&query_vec);
    if query_norm <= 1e-12 {
        return Ok(VectorMatches::default());
    }
    let query_q: Vec<i8> = query_blob.into_iter().map(|b| b as i8).collect();

    let resolved_session_id = match request.session_id.as_deref() {
        Some(sid) => Some(resolve_session_id(
            connection,
            sid,
            SessionReference::SearchFilter,
        )?),
        None => None,
    };
    let kinds_allowlist = resolve_kinds_digest_allowlist(connection, request)?;

    Ok(score_cached_vectors(
        &cached.entries,
        &query_q,
        query_norm,
        request,
        resolved_session_id.as_deref(),
        kinds_allowlist.as_ref(),
        top_k,
    ))
}

fn current_epoch_millis() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

fn recency_decay_factor(now_ms: i64, end_time_ms: i64) -> f64 {
    if now_ms <= 0 || end_time_ms <= 0 || end_time_ms >= now_ms {
        return 1.0;
    }
    let age_days = ((now_ms - end_time_ms) as f64) / MS_PER_DAY;
    // Mild decay with 60-day half-life (bounded floor 0.85 so old exact matches stay competitive).
    0.85 + 0.15 * 0.5_f64.powf(age_days / RECENCY_HALF_LIFE_DAYS)
}

fn soft_workspace_boost(request_ws: Option<&str>, doc_ws: &str) -> f64 {
    let Some(ws) = request_ws.map(str::trim).filter(|s| !s.is_empty()) else {
        return 1.0;
    };
    let rw = ws.replace('\\', "/");
    let dw = doc_ws.replace('\\', "/");
    if dw.eq_ignore_ascii_case(&rw) {
        1.05
    } else if dw.starts_with(rw.trim_end_matches('/')) {
        1.02
    } else {
        1.0
    }
}

fn compute_term_coverage(tokens: &[String], text: &str) -> f64 {
    if tokens.is_empty() {
        return 0.0;
    }
    let doc_tokens: HashSet<String> = tokenize::tokenize(text).into_iter().collect();
    if doc_tokens.is_empty() {
        return 0.0;
    }
    let matched = tokens.iter().filter(|t| doc_tokens.contains(*t)).count();
    (matched as f64 / tokens.len() as f64).clamp(0.0, 1.0)
}

fn cmp_hybrid_candidates(a: &DigestCandidateMeta, b: &DigestCandidateMeta) -> Ordering {
    b.rrf_score
        .partial_cmp(&a.rrf_score)
        .unwrap_or(Ordering::Equal)
        .then_with(|| {
            let sa = a.vec_similarity.unwrap_or(0.0);
            let sb = b.vec_similarity.unwrap_or(0.0);
            sb.partial_cmp(&sa).unwrap_or(Ordering::Equal)
        })
        .then_with(|| b.end_time.cmp(&a.end_time))
        .then_with(|| a.chunk_idx.cmp(&b.chunk_idx))
        .then_with(|| a.digest_id.cmp(&b.digest_id))
}

fn read_digest_details(
    connection: &Connection,
    ids: &[i64],
) -> QResult<HashMap<i64, DigestRowDetail>> {
    let mut details = HashMap::with_capacity(ids.len());
    for chunk in ids.chunks(ID_CHUNK) {
        let placeholders = vec!["?"; chunk.len()].join(", ");
        let sql = format!(
            "SELECT id, source, session_id, chunk_idx, workspace, title,
                    start_seq, end_seq, start_turn, end_turn, start_time, end_time,
                    intent, conclusion, errors, files_json, digest_text
               FROM session_digest
              WHERE id IN ({placeholders})"
        );
        let mut stmt = connection
            .prepare(&sql)
            .map_err(|error| corrupt(format!("read digest page: {error}")))?;
        let values: Vec<SqlValue> = chunk.iter().map(|id| SqlValue::Integer(*id)).collect();
        let rows = stmt
            .query_map(params_from_iter(values.iter()), |row| {
                let files_json: String = row.get(15)?;
                let files: Vec<String> = serde_json::from_str(&files_json).unwrap_or_default();
                Ok(DigestRowDetail {
                    digest_id: row.get(0)?,
                    source: row.get(1)?,
                    session_id: row.get(2)?,
                    chunk_idx: row.get(3)?,
                    workspace: row.get(4)?,
                    title: row.get(5)?,
                    start_seq: row.get(6)?,
                    end_seq: row.get(7)?,
                    start_turn: row.get(8)?,
                    end_turn: row.get(9)?,
                    start_time: row.get(10)?,
                    end_time: row.get(11)?,
                    intent: row.get(12)?,
                    conclusion: row.get(13)?,
                    errors: row.get(14)?,
                    files,
                    digest_text: row.get(16)?,
                })
            })
            .map_err(|error| corrupt(format!("read digest page: {error}")))?;
        for row in rows {
            let detail = row.map_err(|error| corrupt(format!("read digest page: {error}")))?;
            details.insert(detail.digest_id, detail);
        }
    }
    Ok(details)
}

/// Hybrid L1 digest retrieval combining:
/// 1. `digest_fts` BM25 (`AND` priority + `OR` wide recall fallback)
/// 2. Cliff-free quantized `i8` vector cosine similarity Top-K (via lazy RAM cache)
/// 3. Reciprocal Rank Fusion (`1.0 / (60.0 + rank_bm25) + 0.85 / (60.0 + rank_vec)`)
///    with mild recency decay (60-day half-life) and soft workspace boost.
///
/// Supports `source`, `workspace`, `session_id`, `since`, `until`, `has_errors`, `file`, `kinds`,
/// and `dedupe_by_session` filters.
pub fn hybrid_search_digests(
    connection: &Connection,
    request: &SessionGraphQuery,
    embedder: &dyn LocalEmbedder,
) -> QResult<HybridDigestSearchResult> {
    hybrid_search_digests_with_cache(connection, Path::new(""), request, embedder, None)
}

/// Hybrid L1 digest retrieval backed by an optional lazy in-memory quantized vector cache.
pub fn hybrid_search_digests_with_cache(
    connection: &Connection,
    index_path: &Path,
    request: &SessionGraphQuery,
    embedder: &dyn LocalEmbedder,
    vec_cache: Option<&DigestVectorCache>,
) -> QResult<HybridDigestSearchResult> {
    let mut status = RetrievalStatus::default();
    hybrid_page(
        connection,
        index_path,
        request,
        embedder,
        DigestVectors::BuiltIn(vec_cache),
        request.limit.unwrap_or(DEFAULT_PAGE_LIMIT),
        &mut status,
    )
}

// Keep the public HybridDigestSearchResult shape compatible. The JSON
// recall and search(cards) operations additionally expose these diagnostics.
#[derive(Default)]
struct RetrievalStatus {
    query_truncated: bool,
    candidate_capped: bool,
    model_mismatch: Option<&'static str>,
    legacy: bool,
}

impl RetrievalStatus {
    fn truncated(&self) -> bool {
        self.query_truncated || self.candidate_capped
    }

    fn write_json(&self, map: &mut Map<String, Value>) {
        map.insert("candidateCapped".into(), json!(self.candidate_capped));
        map.insert("candidate_capped".into(), json!(self.candidate_capped));
        map.insert("queryTruncated".into(), json!(self.query_truncated));
        map.insert("query_truncated".into(), json!(self.query_truncated));
        let (status, reason) = if let Some(reason) = self.model_mismatch {
            ("model_mismatch", reason)
        } else if self.legacy {
            ("unavailable", "digest index unavailable; using entry BM25")
        } else {
            return;
        };
        map.insert("degraded".into(), json!(true));
        map.insert("vectorStatus".into(), json!(status));
        map.insert("vector_status".into(), json!(status));
        map.insert("degradedReason".into(), json!(reason));
        map.insert("degraded_reason".into(), json!(reason));
    }
}

enum DigestVectors<'a> {
    BuiltIn(Option<&'a DigestVectorCache>),
    Scored(VectorMatches),
}

fn hybrid_page(
    connection: &Connection,
    index_path: &Path,
    request: &SessionGraphQuery,
    embedder: &dyn LocalEmbedder,
    vectors: DigestVectors<'_>,
    limit: usize,
    status: &mut RetrievalStatus,
) -> QResult<HybridDigestSearchResult> {
    let raw = request.query.as_deref().unwrap_or_default();
    let query = tokenize::query_prefix(raw).trim();
    let query_tokens = tokenize::query_tokens_with_status(raw);
    status.query_truncated = query_tokens.query_truncated;
    status.legacy =
        !table_exists(connection, "session_digest")? || !table_exists(connection, "digest_fts")?;
    if status.legacy || query.is_empty() || request.kinds.as_ref().is_some_and(Vec::is_empty) {
        return Ok(HybridDigestSearchResult {
            hits: Vec::new(),
            total: 0,
            truncated: status.truncated(),
        });
    }

    let query_tokens = query_tokens.tokens;
    let (filters, filter_values) = build_digest_filters(connection, request, "d")?;
    let (bm25_rows, exact_and_ids, bm25_candidate_capped) =
        scan_digest_bm25_with_or_fallback(connection, &query_tokens, &filters, &filter_values)?;
    let vec_top_k = VEC_TOP_K.max(limit.min(MAX_RECALL_LIMIT) * 4);
    let vectors = match vectors {
        DigestVectors::BuiltIn(cache) => scan_digest_vectors(
            connection, index_path, query, request, embedder, cache, vec_top_k,
        )?,
        DigestVectors::Scored(v) => v,
    };
    status.model_mismatch = vectors.mismatch;
    status.candidate_capped = bm25_candidate_capped || vectors.capped;
    let vec_rows = vectors.rows;

    let mut fused: HashMap<i64, DigestCandidateMeta> =
        HashMap::with_capacity(bm25_rows.len() + vec_rows.len());

    for (idx, row) in bm25_rows.into_iter().enumerate() {
        let rank = idx + 1;
        let is_exact_and = exact_and_ids.contains(&row.digest_id);
        let entry = fused.entry(row.digest_id).or_insert(DigestCandidateMeta {
            digest_id: row.digest_id,
            session_id: row.session_id,
            chunk_idx: row.chunk_idx,
            end_time: row.end_time,
            workspace: row.workspace,
            bm25_rank: None,
            vec_rank: None,
            vec_similarity: None,
            exact_and: false,
            rrf_score: 0.0,
        });
        entry.bm25_rank = Some(rank);
        if is_exact_and {
            entry.exact_and = true;
        }
        entry.rrf_score += RRF_BM25_WEIGHT / (RRF_K + rank as f64);
    }

    for (idx, row) in vec_rows.into_iter().enumerate() {
        let rank = idx + 1;
        let entry = fused.entry(row.digest_id).or_insert(DigestCandidateMeta {
            digest_id: row.digest_id,
            session_id: row.session_id,
            chunk_idx: row.chunk_idx,
            end_time: row.end_time,
            workspace: row.workspace,
            bm25_rank: None,
            vec_rank: None,
            vec_similarity: None,
            exact_and: false,
            rrf_score: 0.0,
        });
        entry.vec_rank = Some(rank);
        entry.vec_similarity = Some(row.similarity);
        entry.rrf_score += RRF_VEC_WEIGHT / (RRF_K + rank as f64);
    }

    let now_ms = current_epoch_millis();
    for cand in fused.values_mut() {
        cand.rrf_score *= recency_decay_factor(now_ms, cand.end_time);
        cand.rrf_score *= soft_workspace_boost(request.workspace.as_deref(), &cand.workspace);
    }

    let dedupe = request.dedupe_by_session != Some(false);
    let mut ranked: Vec<DigestCandidateMeta> = if dedupe {
        let mut by_session: HashMap<String, DigestCandidateMeta> = HashMap::new();
        for cand in fused.into_values() {
            match by_session.get(&cand.session_id) {
                Some(current) if cmp_hybrid_candidates(&cand, current) != Ordering::Less => {}
                _ => {
                    by_session.insert(cand.session_id.clone(), cand);
                }
            }
        }
        by_session.into_values().collect()
    } else {
        fused.into_values().collect()
    };

    ranked.sort_by(cmp_hybrid_candidates);

    let total = ranked.len();
    let offset = request.offset.unwrap_or(0);
    let page: Vec<DigestCandidateMeta> = if limit == 0 {
        Vec::new()
    } else {
        ranked.into_iter().skip(offset).take(limit).collect()
    };

    let page_ids: Vec<i64> = page.iter().map(|c| c.digest_id).collect();
    let details = read_digest_details(connection, &page_ids)?;

    let mut hits = Vec::with_capacity(page.len());
    for cand in page {
        let Some(detail) = details.get(&cand.digest_id) else {
            continue;
        };
        let term_coverage = if cand.exact_and {
            1.0
        } else {
            let combined = format!(
                "{} {} {} {} {} {}",
                detail.title.as_deref().unwrap_or(""),
                detail.intent,
                detail.conclusion,
                detail.errors,
                detail.files.join(" "),
                detail.digest_text
            );
            compute_term_coverage(&query_tokens, &combined)
        };
        hits.push(HybridDigestHit {
            digest_id: detail.digest_id,
            source: detail.source.clone(),
            session_id: detail.session_id.clone(),
            chunk_idx: detail.chunk_idx,
            workspace: detail.workspace.clone(),
            title: optional_text(&detail.title).map(ToOwned::to_owned),
            start_seq: detail.start_seq,
            end_seq: detail.end_seq,
            start_turn: detail.start_turn,
            end_turn: detail.end_turn,
            start_time: detail.start_time,
            end_time: detail.end_time,
            intent: detail.intent.clone(),
            conclusion: detail.conclusion.clone(),
            errors: detail.errors.clone(),
            files: detail.files.clone(),
            digest_text: detail.digest_text.clone(),
            rrf_score: cand.rrf_score,
            bm25_rank: cand.bm25_rank,
            vec_rank: cand.vec_rank,
            vec_similarity: cand.vec_similarity,
            exact_and: cand.exact_and,
            term_coverage,
        });
    }

    let truncated = total > offset.saturating_add(hits.len()) || status.truncated();
    Ok(HybridDigestSearchResult {
        hits,
        total,
        truncated,
    })
}

// ---------------------------------------------------------------------------------------------
// L2 thin-card recall (default limit = 5, ~500-800 tokens, v4 degraded fallback)
// ---------------------------------------------------------------------------------------------

struct RecallCardSpec {
    source: String,
    session_id: String,
    workspace: String,
    title: Option<String>,
    chunk_idx: i64,
    start_seq: i64,
    end_seq: i64,
    start_turn: Option<i64>,
    end_turn: Option<i64>,
    time: i64,
    digest: String,
    files: Vec<String>,
    score: f64,
    bm25_rank: Option<usize>,
    vec_score: Option<f64>,
    exact_and: bool,
    term_coverage: f64,
}

/// Read historical evidence for a single project without expanding path prefixes.
pub fn recall_workspace(
    db: &Connection,
    workspace: &str,
    query: &str,
    limit: usize,
    scores: Option<&[(i64, f64)]>,
) -> QResult<Value> {
    if crate::vault::project_id(workspace).is_none() || workspace.ends_with(['/', '\\']) {
        return Err(invalid(
            "history requires an exact absolute workspace without a trailing separator",
        ));
    }
    let request = SessionGraphQuery {
        workspace: Some(workspace.into()),
        query: Some(query.into()),
        limit: Some(limit),
        ..Default::default()
    };
    let embedder = crate::HashedCharNgramEmbedder::new();
    let Some(scores) = scores else {
        return recall(db, Path::new(""), &request, &embedder, None);
    };
    // The caller has verified fingerprints in this read transaction. Re-read
    // scope and card metadata from SessionGraph, never from a derived cache.
    let mut stmt = db
        .prepare(
            "SELECT session_id,chunk_idx,end_time FROM session_digest WHERE id=? AND workspace=?",
        )
        .map_err(|e| corrupt(e.to_string()))?;
    let mut vectors = VectorMatches {
        capped: scores.len() > VEC_TOP_K,
        ..Default::default()
    };
    for &(digest_id, similarity) in scores.iter().take(VEC_TOP_K) {
        if let Some(row) = stmt
            .query_row(params![digest_id, workspace], |r| {
                Ok(VecDigestCandidate {
                    digest_id,
                    similarity,
                    workspace: workspace.into(),
                    session_id: r.get(0)?,
                    chunk_idx: r.get(1)?,
                    end_time: r.get(2)?,
                })
            })
            .optional()
            .map_err(|e| corrupt(e.to_string()))?
        {
            vectors.rows.push(row)
        }
    }
    recall_ranked(
        db,
        Path::new(""),
        &request,
        &embedder,
        DigestVectors::Scored(vectors),
    )
}

fn recall(
    connection: &Connection,
    index_path: &Path,
    request: &SessionGraphQuery,
    embedder: &dyn LocalEmbedder,
    vec_cache: Option<&DigestVectorCache>,
) -> QResult<Value> {
    recall_ranked(
        connection,
        index_path,
        request,
        embedder,
        DigestVectors::BuiltIn(vec_cache),
    )
}

fn recall_ranked(
    connection: &Connection,
    index_path: &Path,
    request: &SessionGraphQuery,
    embedder: &dyn LocalEmbedder,
    vectors: DigestVectors<'_>,
) -> QResult<Value> {
    let limit = request
        .limit
        .unwrap_or(DEFAULT_RECALL_LIMIT)
        .min(MAX_RECALL_LIMIT);
    let offset = request.offset.unwrap_or(0);
    let digest_cap = request
        .max_snippet_chars
        .map(|v| v.clamp(1, MAX_DIGEST_TEXT_CHARS))
        .unwrap_or(MAX_RECALL_CARD_DIGEST_CHARS);

    let mut status = RetrievalStatus::default();
    let res = hybrid_page(
        connection,
        index_path,
        request,
        embedder,
        vectors,
        limit,
        &mut status,
    )?;
    let (mut cards, total, mut truncated) = if !status.legacy {
        let specs = res
            .hits
            .into_iter()
            .map(|hit| RecallCardSpec {
                source: hit.source,
                session_id: hit.session_id,
                workspace: hit.workspace,
                title: hit.title,
                chunk_idx: hit.chunk_idx,
                start_seq: hit.start_seq,
                end_seq: hit.end_seq,
                start_turn: hit.start_turn,
                end_turn: hit.end_turn,
                time: hit.end_time,
                digest: hit.digest_text,
                files: hit.files,
                score: round_n(hit.rrf_score, 6),
                bm25_rank: hit.bm25_rank,
                vec_score: hit.vec_similarity.map(|v| round_n(v, 4)),
                exact_and: hit.exact_and,
                term_coverage: round_n(hit.term_coverage.clamp(0.0, 1.0), 4),
            })
            .collect();
        (specs, res.total, res.truncated)
    } else {
        recall_v4_fallback(connection, request, limit, offset, digest_cap, &mut status)?
    };

    for card in &mut cards {
        truncated |= bound_recall_card(card, digest_cap);
    }
    if !cards.is_empty() && request.max_snippet_chars.is_none() && limit <= DEFAULT_RECALL_LIMIT {
        truncated |= enforce_top5_char_budget(&mut cards, RECALL_TOP5_TARGET_CHARS);
    }
    // An explicit character budget applies to the serialized card array,
    // including punctuation and JSON escaping. Keep a ranked prefix only.
    let budget = request.max_chars.filter(|&n| n != 0);
    let mut used = 2; // array brackets
    let mut card_values = Vec::with_capacity(cards.len());
    for card in &cards {
        let value = recall_card_json(card);
        if let Some(max_chars) = budget {
            used += usize::from(!card_values.is_empty()) + value.to_string().chars().count();
            if used > max_chars {
                truncated = true;
                break;
            }
        }
        card_values.push(value);
    }
    Ok(recall_result(card_values, total, truncated, &status))
}

fn recall_v4_fallback(
    connection: &Connection,
    request: &SessionGraphQuery,
    limit: usize,
    offset: usize,
    digest_cap: usize,
    status: &mut RetrievalStatus,
) -> QResult<(Vec<RecallCardSpec>, usize, bool)> {
    let query = request.query.as_deref().unwrap_or_default();
    let tokens = tokenize::query_tokens_with_status(query).tokens;
    if tokens.is_empty() || request.kinds.as_ref().is_some_and(Vec::is_empty) {
        return Ok((Vec::new(), 0, false));
    }

    let transaction = connection
        .unchecked_transaction()
        .map_err(|error| corrupt(format!("begin recall fallback: {error}")))?;

    let dedupe = request.dedupe_by_session != Some(false);
    let mut ranked: Vec<MatchRow> = Vec::new();
    let mut seen_sessions: HashSet<String> = HashSet::new();
    let mut seen_entry_ids: HashSet<i64> = HashSet::new();
    let mut exact_and_ids: HashSet<i64> = HashSet::new();

    if let Some(and_expr) = build_fts_match_expr(&tokens, "AND") {
        let (and_matches, capped) = scan_matches(&transaction, request, &and_expr)?;
        status.candidate_capped |= capped;
        let and_ranked = if dedupe {
            rank_deduped(and_matches)
        } else {
            let mut rows = and_matches;
            rows.sort_by(cmp_plain);
            rows
        };
        status.candidate_capped |= and_ranked.len() > BM25_CANDIDATE_LIMIT;
        for row in and_ranked.into_iter().take(BM25_CANDIDATE_LIMIT) {
            seen_sessions.insert(row.session_id.clone());
            seen_entry_ids.insert(row.id);
            exact_and_ids.insert(row.id);
            ranked.push(row);
        }
    }

    if tokens.len() > 1
        && (ranked.len() < BM25_CANDIDATE_LIMIT || !status.candidate_capped)
        && let Some(or_expr) = build_fts_match_expr(&tokens, "OR")
    {
        let (or_matches, capped) = scan_matches(&transaction, request, &or_expr)?;
        status.candidate_capped |= capped;
        let filtered_or: Vec<MatchRow> = or_matches
            .into_iter()
            .filter(|row| {
                if dedupe {
                    !seen_sessions.contains(&row.session_id)
                } else {
                    !seen_entry_ids.contains(&row.id)
                }
            })
            .collect();
        let or_ranked = if dedupe {
            rank_deduped(filtered_or)
        } else {
            let mut rows = filtered_or;
            rows.sort_by(cmp_plain);
            rows
        };
        for row in or_ranked {
            if ranked.len() >= BM25_CANDIDATE_LIMIT {
                status.candidate_capped = true;
                break;
            }
            ranked.push(row);
        }
    }

    let total = ranked.len();
    let page: Vec<MatchRow> = if limit == 0 {
        Vec::new()
    } else {
        ranked.into_iter().skip(offset).take(limit).collect()
    };

    let ids: Vec<i64> = page.iter().map(|r| r.id).collect();
    let details = read_hit_details(&transaction, &ids)?;
    let terms = highlight_terms(tokens);
    let mut clipped = false;

    let mut cards = Vec::with_capacity(page.len());
    for (idx, row) in page.iter().enumerate() {
        let Some(detail) = details.get(&row.id) else {
            continue;
        };
        validate_kind(&detail.kind)?;

        let window = read_entry_window(&transaction, &detail.session_id, detail.seq)?;
        let (start_seq, end_seq, start_turn, end_turn, chunk_digest, chunk_files) =
            if !window.is_empty() {
                let inputs: Vec<DigestInputEntry<'_>> = window
                    .iter()
                    .map(|w| DigestInputEntry {
                        seq: w.seq,
                        time: w.time,
                        turn: w.turn,
                        kind: w.kind.as_str(),
                        text: w.text.as_str(),
                    })
                    .collect();
                let chunks = extract_digests_from_entries(detail.title.as_deref(), &inputs);
                if let Some(chunk) = chunks.into_iter().next() {
                    (
                        chunk.start_seq,
                        chunk.end_seq,
                        chunk.start_turn.or(detail.turn),
                        chunk.end_turn.or(detail.turn),
                        chunk.digest_text,
                        chunk.files,
                    )
                } else {
                    (
                        detail.seq,
                        detail.seq,
                        detail.turn,
                        detail.turn,
                        String::new(),
                        Vec::new(),
                    )
                }
            } else {
                (
                    detail.seq,
                    detail.seq,
                    detail.turn,
                    detail.turn,
                    String::new(),
                    Vec::new(),
                )
            };

        let digest_raw = if !chunk_digest.is_empty()
            && (terms.is_empty() || text_mentions_any_term(&chunk_digest, &terms))
        {
            chunk_digest
        } else {
            let (excerpt, cut) = render_clean_excerpt(&detail.text, &terms, digest_cap);
            clipped |= cut;
            excerpt
        };

        let files = if !chunk_files.is_empty() {
            chunk_files
        } else if detail.kind == "tool" {
            let (_, touched) = extract_touched_paths(&detail.text);
            if !touched.is_empty() {
                touched
            } else {
                scan_source_paths(&detail.text)
            }
        } else {
            scan_source_paths(&detail.text)
        };

        let rank = offset + idx + 1;
        let is_exact_and = exact_and_ids.contains(&row.id);
        let coverage = if is_exact_and {
            1.0
        } else {
            compute_term_coverage(&terms, &digest_raw)
        };
        cards.push(RecallCardSpec {
            source: detail.source.clone(),
            session_id: detail.session_id.clone(),
            workspace: detail.workspace.clone(),
            title: detail.title.clone(),
            chunk_idx: 0,
            start_seq,
            end_seq,
            start_turn,
            end_turn,
            time: detail.time,
            digest: digest_raw,
            files,
            score: round_n(1.0 / (RRF_K + rank as f64), 6),
            bm25_rank: Some(rank),
            vec_score: None,
            exact_and: is_exact_and,
            term_coverage: round_n(coverage, 4),
        });
    }

    transaction
        .commit()
        .map_err(|error| corrupt(format!("end recall fallback: {error}")))?;

    let truncated = clipped || total > offset.saturating_add(cards.len());
    Ok((cards, total, truncated))
}

struct WindowEntryRow {
    seq: i64,
    time: i64,
    turn: Option<i64>,
    kind: String,
    text: String,
}

fn read_entry_window(
    connection: &Connection,
    session_id: &str,
    center_seq: i64,
) -> QResult<Vec<WindowEntryRow>> {
    let min_seq = center_seq.saturating_sub(2);
    let max_seq = center_seq.saturating_add(3);
    let mut stmt = connection
        .prepare(
            "SELECT seq, time, turn, kind, text
               FROM entry
              WHERE session_id = ?1 AND seq >= ?2 AND seq <= ?3
              ORDER BY seq ASC, id ASC
              LIMIT 8",
        )
        .map_err(|error| corrupt(format!("read recall entry window: {error}")))?;
    let rows = stmt
        .query_map(params![session_id, min_seq, max_seq], |row| {
            Ok(WindowEntryRow {
                seq: row.get(0)?,
                time: row.get(1)?,
                turn: row.get(2)?,
                kind: row.get(3)?,
                text: redact::redact_owned(&row.get::<_, String>(4)?),
            })
        })
        .map_err(|error| corrupt(format!("read recall entry window: {error}")))?;
    let mut out = Vec::new();
    for row in rows {
        out.push(row.map_err(|error| corrupt(format!("read recall entry window: {error}")))?);
    }
    Ok(out)
}

fn text_mentions_any_term(text: &str, terms: &[String]) -> bool {
    HighlightText::new(text.chars()).anchor(terms).is_some()
}

fn render_clean_excerpt(text: &str, terms: &[String], max_chars: usize) -> (String, bool) {
    let chars: Vec<char> = text.chars().collect();
    let cap = max_chars.max(1);
    let anchor = HighlightText::new(chars.iter().copied()).anchor(terms);
    let (start, end) = select_char_window(&chars, anchor, cap);
    let raw: String = chars[start..end].iter().collect();
    let cleaned = clean_inline_space(&raw);
    (cleaned, start > 0 || end < chars.len())
}

fn clean_inline_space(text: &str) -> String {
    let mut out = String::with_capacity(text.len().min(256));
    for word in text.split_whitespace() {
        if !out.is_empty() {
            out.push(' ');
        }
        out.push_str(word);
    }
    out
}

// Apply the same redaction and display limits to digest and legacy cards.
// Record actual budget loss independently of the candidate scan ceiling.
fn bound_recall_card(card: &mut RecallCardSpec, digest_cap: usize) -> bool {
    card.source = redact::redact_owned(&card.source);
    card.workspace = redact::redact_owned(&card.workspace);
    let mut clipped = card.workspace.chars().count() > MAX_RECALL_CARD_WORKSPACE_CHARS;
    let digest = clean_inline_space(&redact::redact_text(&card.digest));
    clipped |= digest.chars().count() > digest_cap;
    card.digest = truncate_chars_with_ellipsis(&digest, digest_cap);
    card.title = card
        .title
        .as_deref()
        .map(|t| {
            let title = redact::redact_owned(t);
            clipped |= title.trim().chars().count() > MAX_RECALL_CARD_TITLE_CHARS;
            truncate_chars_with_ellipsis(title.trim(), MAX_RECALL_CARD_TITLE_CHARS)
        })
        .filter(|t| !t.is_empty());
    for file in &mut card.files {
        *file = redact::redact_owned(file);
    }
    let files = bound_card_files(
        &card.files,
        MAX_RECALL_CARD_FILES,
        MAX_RECALL_CARD_FILES_CHARS,
    );
    clipped |= files != card.files;
    card.files = files;
    clipped
}

fn bound_card_files(files: &[String], max_count: usize, max_total_chars: usize) -> Vec<String> {
    let mut out = Vec::new();
    let mut used_chars = 0usize;
    for path in files.iter().take(max_count) {
        let trimmed = path.trim();
        if trimmed.is_empty() {
            continue;
        }
        let candidate = if trimmed.chars().count() > 64 {
            compact_tail_path(trimmed, 64)
        } else {
            trimmed.to_owned()
        };
        let len = candidate.chars().count();
        if !out.is_empty() && used_chars + len > max_total_chars {
            break;
        }
        used_chars += len;
        out.push(candidate);
    }
    out
}

fn compact_tail_path(path: &str, max_chars: usize) -> String {
    let count = path.chars().count();
    if count <= max_chars {
        return path.to_owned();
    }
    let keep = max_chars.saturating_sub(1);
    let tail: String = path.chars().skip(count.saturating_sub(keep)).collect();
    format!("…{tail}")
}

fn enforce_top5_char_budget(cards: &mut [RecallCardSpec], target_chars: usize) -> bool {
    let measure = |items: &[RecallCardSpec]| -> usize {
        let vals: Vec<Value> = items.iter().map(recall_card_json).collect();
        serde_json::to_string(&vals)
            .map(|s| s.chars().count())
            .unwrap_or(0)
    };

    let current = measure(cards);
    if current <= target_chars {
        return false;
    }

    let mut excess = current - target_chars;
    let count = cards.len().max(1);
    let per_card_trim = excess.div_ceil(count);
    for card in cards.iter_mut() {
        let len = card.digest.chars().count();
        let next_cap = len
            .saturating_sub(per_card_trim)
            .max(MIN_RECALL_CARD_DIGEST_CHARS);
        if next_cap < len {
            card.digest = truncate_chars_with_ellipsis(&card.digest, next_cap);
        }
    }

    let after_digest = measure(cards);
    if after_digest <= target_chars {
        return true;
    }

    excess = after_digest - target_chars;
    for card in cards.iter_mut() {
        if excess == 0 {
            break;
        }
        while card.files.len() > 1 && excess > 0 {
            if let Some(removed) = card.files.pop() {
                excess = excess.saturating_sub(removed.chars().count() + 3);
            }
        }
        if let Some(first) = card.files.first_mut() {
            let flen = first.chars().count();
            if flen > 36 && excess > 0 {
                let shortened = compact_tail_path(first, 36);
                excess = excess.saturating_sub(flen.saturating_sub(shortened.chars().count()));
                *first = shortened;
            }
        }
        if let Some(ref title) = card.title {
            let tlen = title.chars().count();
            if tlen > 32 && excess > 0 {
                let shortened = truncate_chars_with_ellipsis(title, 32);
                excess = excess.saturating_sub(tlen.saturating_sub(shortened.chars().count()));
                card.title = Some(shortened);
            }
        }
    }

    if measure(cards) > target_chars {
        for card in cards.iter_mut() {
            if card.digest.chars().count() > 48 {
                card.digest = truncate_chars_with_ellipsis(&card.digest, 48);
            }
        }
    }

    // Remove remaining dead-zone overshoot caused by long paths/titles/escaping.
    if measure(cards) > target_chars {
        for idx in 0..cards.len() {
            {
                let card = &mut cards[idx];
                if card.workspace.chars().count() > 40 {
                    card.workspace = compact_tail_path(&card.workspace, 40);
                }
                if let Some(ref title) = card.title
                    && title.chars().count() > 24
                {
                    card.title = Some(truncate_chars_with_ellipsis(title, 24));
                }
                card.files.clear();
            }
            if measure(cards) <= target_chars {
                return true;
            }
        }
    }
    if measure(cards) > target_chars {
        for idx in 0..cards.len() {
            {
                let card = &mut cards[idx];
                card.title = None;
                if card.digest.chars().count() > 24 {
                    card.digest = truncate_chars_with_ellipsis(&card.digest, 24);
                }
            }
            if measure(cards) <= target_chars {
                return true;
            }
        }
    }
    measure(cards) < current
}

fn round_n(value: f64, decimals: u32) -> f64 {
    let factor = 10f64.powi(decimals as i32);
    (value * factor).round() / factor
}

fn recall_card_json(card: &RecallCardSpec) -> Value {
    let mut map = Map::new();
    map.insert("source".to_owned(), json!(card.source));
    map.insert("sessionId".to_owned(), json!(card.session_id));
    map.insert(
        "workspace".to_owned(),
        json!(compact_tail_path(
            &card.workspace,
            MAX_RECALL_CARD_WORKSPACE_CHARS
        )),
    );
    if let Some(ref title) = card.title {
        map.insert("title".to_owned(), json!(title));
    }
    map.insert("chunkIdx".to_owned(), json!(card.chunk_idx));
    map.insert("startSeq".to_owned(), json!(card.start_seq));
    map.insert("endSeq".to_owned(), json!(card.end_seq));
    if let Some(start_turn) = card.start_turn {
        map.insert("startTurn".to_owned(), json!(start_turn));
    }
    if let Some(end_turn) = card.end_turn {
        map.insert("endTurn".to_owned(), json!(end_turn));
    }
    map.insert("time".to_owned(), json!(card.time));
    map.insert("digest".to_owned(), json!(card.digest));
    map.insert("files".to_owned(), json!(card.files));
    map.insert("score".to_owned(), json!(card.score));

    let mut signals = Map::new();
    signals.insert(
        "bm25Rank".to_owned(),
        card.bm25_rank.map_or(Value::Null, |r| json!(r)),
    );
    signals.insert(
        "vecScore".to_owned(),
        card.vec_score.map_or(Value::Null, |v| json!(v)),
    );
    signals.insert("exactAnd".to_owned(), json!(card.exact_and));
    signals.insert("termCoverage".to_owned(), json!(card.term_coverage));
    map.insert("matchSignals".to_owned(), Value::Object(signals));
    Value::Object(map)
}

fn estimate_tokens(text: &str) -> usize {
    if text.is_empty() {
        return 0;
    }
    let mut wide = 0usize;
    let mut other = 0usize;
    for ch in text.chars() {
        if is_wide_token_char(ch) {
            wide += 1;
        } else {
            other += 1;
        }
    }
    let est = (wide as f64) * 0.70 + (other as f64) * 0.285;
    (est.ceil() as usize).max(1)
}

fn is_wide_token_char(ch: char) -> bool {
    let cp = ch as u32;
    matches!(
        cp,
        0x3000..=0x303F
            | 0x3040..=0x30FF
            | 0x3400..=0x4DBF
            | 0x4E00..=0x9FFF
            | 0xAC00..=0xD7AF
            | 0xF900..=0xFAFF
            | 0xFF00..=0xFFEF
            | 0x20000..=0x2EBFF
    )
}

fn recall_result(
    cards: Vec<Value>,
    total: usize,
    truncated: bool,
    status: &RetrievalStatus,
) -> Value {
    let (total_chars, estimated_tokens) = if cards.is_empty() {
        (0, 0)
    } else {
        let serialized = serde_json::to_string(&cards).unwrap_or_else(|_| "[]".to_owned());
        let chars = serialized.chars().count();
        let tokens = estimate_tokens(&serialized);
        (chars, tokens)
    };

    let mut map = Map::new();
    map.insert("operation".to_owned(), json!("recall"));
    map.insert("cards".to_owned(), Value::Array(cards));
    map.insert("total".to_owned(), json!(total));
    map.insert(
        "truncated".to_owned(),
        json!(truncated || status.truncated()),
    );
    map.insert("totalChars".to_owned(), json!(total_chars));
    map.insert("estimatedTokens".to_owned(), json!(estimated_tokens));
    status.write_json(&mut map);
    Value::Object(map)
}

// ---------------------------------------------------------------------------------------------
// session (L3 anchor window + heavy tool folding + hard char budget & cursor)
// ---------------------------------------------------------------------------------------------

struct SessionEntryRow {
    seq: i64,
    event_seq: i64,
    time: i64,
    kind: String,
    turn: Option<i64>,
    text: String,
    clipped: bool,
}

struct SessionEntryMeta {
    seq: i64,
    turn: Option<i64>,
}

struct FoldedToolMeta {
    original_chars: usize,
    tool_name: Option<String>,
    path: Option<String>,
    status: Option<String>,
    exit_code: Option<i64>,
    error_hint: Option<String>,
}

struct RenderedSessionEntry {
    seq: i64,
    event_seq: i64,
    time: i64,
    kind: String,
    turn: Option<i64>,
    text: String,
    clipped: bool,
    folded: Option<FoldedToolMeta>,
}

impl RenderedSessionEntry {
    fn into_json(self) -> Value {
        let mut map = Map::new();
        map.insert("seq".to_owned(), json!(self.seq));
        map.insert("eventSeq".to_owned(), json!(self.event_seq));
        map.insert("time".to_owned(), json!(self.time));
        map.insert("kind".to_owned(), json!(self.kind));
        if let Some(turn) = self.turn {
            map.insert("turn".to_owned(), json!(turn));
        }
        map.insert("text".to_owned(), json!(self.text));
        map.insert("clipped".to_owned(), json!(self.clipped));
        if let Some(folded) = self.folded {
            map.insert("folded".to_owned(), json!(true));
            map.insert("originalChars".to_owned(), json!(folded.original_chars));
            let mut summary = Map::new();
            summary.insert(
                "toolName".to_owned(),
                folded.tool_name.map_or(Value::Null, |v| json!(v)),
            );
            summary.insert(
                "path".to_owned(),
                folded.path.map_or(Value::Null, |v| json!(v)),
            );
            summary.insert(
                "status".to_owned(),
                folded.status.map_or(Value::Null, |v| json!(v)),
            );
            summary.insert(
                "exitCode".to_owned(),
                folded.exit_code.map_or(Value::Null, |v| json!(v)),
            );
            summary.insert(
                "errorHint".to_owned(),
                folded.error_hint.map_or(Value::Null, |v| json!(v)),
            );
            map.insert("toolSummary".to_owned(), Value::Object(summary));
        }
        Value::Object(map)
    }
}

fn bounded_session_limit(requested: Option<usize>, default_limit: usize) -> usize {
    requested.unwrap_or(default_limit).min(MAX_SESSION_LIMIT)
}

fn session(connection: &Connection, request: &SessionGraphQuery) -> QResult<Value> {
    let id = resolve_session_id(
        connection,
        request.session_id.as_deref().unwrap_or(""),
        SessionReference::Read,
    )?;
    let summary = read_session_row(connection, &id)?;
    let has_raw_seq = write::has_table_column(connection, "entry", "raw_seq");

    let fold_tools = request.fold_tools.unwrap_or(true);
    let budget_chars = request.max_chars.unwrap_or(DEFAULT_SESSION_MAX_CHARS);
    let explicit_window_turns = request.window_turns.map(|w| w.min(MAX_WINDOW_TURNS));
    let effective_window_turns = request
        .around_seq
        .map(|_| explicit_window_turns.unwrap_or(DEFAULT_WINDOW_TURNS))
        .or(explicit_window_turns);

    // Valve 1: resolve window / range / pagination bounds.
    let mut bounded_end_seq: Option<i64> = None;
    let (mut range_start_seq, mut range_end_seq, is_window_mode) = if let Some(before) =
        request.before_seq
    {
        let end_cap = before.saturating_sub(1);
        let effective_end = request.end_seq.map_or(end_cap, |e| e.min(end_cap));
        if request.end_seq.is_some() {
            bounded_end_seq = request.end_seq;
        }
        (request.start_seq, Some(effective_end), true)
    } else if let Some(around) = request.around_seq {
        let meta = read_session_entry_meta(connection, &id)?;
        if meta.is_empty() {
            bounded_end_seq = request.end_seq;
            (request.start_seq, request.end_seq, true)
        } else {
            let win_turns = effective_window_turns.unwrap_or(DEFAULT_WINDOW_TURNS);
            let (mut win_start, mut win_end) = resolve_around_seq_bounds(&meta, around, win_turns);
            if let Some(s) = request.start_seq {
                win_start = win_start.max(s);
            }
            if let Some(e) = request.end_seq {
                win_end = win_end.min(e);
            }
            bounded_end_seq = Some(win_end);
            (Some(win_start), Some(win_end), true)
        }
    } else if request.start_seq.is_some() || request.end_seq.is_some() {
        bounded_end_seq = request.end_seq;
        (request.start_seq, request.end_seq, true)
    } else {
        (None, None, false)
    };

    let empty_bounds = request.before_seq == Some(i64::MIN)
        || matches!((range_start_seq, range_end_seq), (Some(s), Some(e)) if s > e);

    let before_direction = request.before_seq.is_some();
    let default_limit = if is_window_mode && !before_direction {
        MAX_SESSION_LIMIT
    } else {
        DEFAULT_DETAIL_LIMIT
    };
    let limit = bounded_session_limit(request.limit, default_limit);
    let (mut candidate_rows, trailing_next_seq) = if empty_bounds {
        (Vec::new(), None)
    } else if before_direction {
        fetch_session_entries_before(
            connection,
            &id,
            has_raw_seq,
            range_start_seq,
            range_end_seq,
            limit,
        )?
    } else {
        fetch_session_entries_range(
            connection,
            &id,
            has_raw_seq,
            range_start_seq,
            range_end_seq,
            limit,
            request.offset.unwrap_or(0),
        )?
    };
    // The before query already returns newest first. Charge in that order
    // and reverse only the selected entries for presentation.

    // Valve 2 & Valve 3: heavy tool folding + hard UTF-8 char budget + strictly monotonic cursor.
    let mut entries: Vec<Value> = Vec::new();
    let mut used_chars: usize = 0;
    let mut budget_truncated = false;
    let mut next_seq: Option<i64> = None;
    let mut first_returned_seq: Option<i64> = None;
    let mut last_returned_seq: Option<i64> = None;

    let entry_charge = |item: &RenderedSessionEntry| -> usize {
        let base = item.text.chars().count();
        let meta_chars = item.folded.as_ref().map_or(0, |f| {
            f.tool_name.as_deref().map_or(0, |s| s.chars().count())
                + f.path.as_deref().map_or(0, |s| s.chars().count())
                + f.status.as_deref().map_or(0, |s| s.chars().count())
                + f.error_hint.as_deref().map_or(0, |s| s.chars().count())
        });
        base.saturating_add(meta_chars)
    };

    let next_strictly_greater_seq = |rows: &[SessionEntryRow],
                                     from_idx: usize,
                                     last_seq: i64,
                                     trailing: Option<i64>|
     -> Option<i64> {
        rows.iter()
            .skip(from_idx)
            .map(|r| r.seq)
            .find(|&s| s > last_seq)
            .or_else(|| trailing.filter(|&s| s > last_seq))
    };

    let total_candidates = candidate_rows.len();
    for idx in 0..total_candidates {
        let row = std::mem::replace(
            &mut candidate_rows[idx],
            SessionEntryRow {
                seq: 0,
                event_seq: 0,
                time: 0,
                kind: String::new(),
                turn: None,
                text: String::new(),
                clipped: false,
            },
        );
        validate_kind(&row.kind)?;

        let mut rendered = if fold_tools && is_heavy_tool_entry(&row.kind, &row.text) {
            build_folded_tool_entry(row)
        } else {
            RenderedSessionEntry {
                seq: row.seq,
                event_seq: row.event_seq,
                time: row.time,
                kind: row.kind,
                turn: row.turn,
                text: row.text,
                clipped: row.clipped,
                folded: None,
            }
        };

        let entry_chars = entry_charge(&rendered);
        if budget_chars > 0 && used_chars.saturating_add(entry_chars) > budget_chars {
            if entries.is_empty() {
                if let Some(ref mut f) = rendered.folded {
                    f.error_hint = None;
                    let max_name = MAX_FOLDED_TOOL_NAME_CHARS.min(budget_chars / 4);
                    let max_path = MAX_FOLDED_TOOL_PATH_CHARS.min(budget_chars / 4);
                    f.tool_name = f
                        .tool_name
                        .as_deref()
                        .filter(|_| max_name > 0)
                        .map(|s| truncate_chars_with_ellipsis(s, max_name));
                    f.path = f
                        .path
                        .as_deref()
                        .filter(|_| max_path > 0)
                        .map(|s| compact_tail_path(s, max_path));
                    if budget_chars < 16 {
                        f.status = None;
                        f.tool_name = None;
                        f.path = None;
                    }
                }
                let meta_chars = rendered.folded.as_ref().map_or(0, |f| {
                    f.tool_name.as_deref().map_or(0, |s| s.chars().count())
                        + f.path.as_deref().map_or(0, |s| s.chars().count())
                        + f.status.as_deref().map_or(0, |s| s.chars().count())
                        + f.error_hint.as_deref().map_or(0, |s| s.chars().count())
                });
                let text_budget = budget_chars.saturating_sub(meta_chars);
                if text_budget == 0 {
                    rendered.text.clear();
                } else {
                    rendered.text = truncate_chars_with_ellipsis(&rendered.text, text_budget);
                }
                rendered.clipped = true;
                let clipped_chars = entry_charge(&rendered);
                used_chars = used_chars.saturating_add(clipped_chars);
                let cur_seq = rendered.seq;
                first_returned_seq.get_or_insert(cur_seq);
                last_returned_seq = Some(cur_seq);
                entries.push(rendered.into_json());
                budget_truncated = true;
                next_seq =
                    next_strictly_greater_seq(&candidate_rows, idx + 1, cur_seq, trailing_next_seq);
            } else {
                budget_truncated = true;
                // Ensure `start_seq = nextSeq` strictly advances past `last_returned_seq`
                // so duplicate-seq entries (e.g. PLANNER_RESPONSE + tool calls) never loop forever.
                next_seq = match last_returned_seq {
                    Some(prev) if rendered.seq > prev => Some(rendered.seq),
                    Some(prev) => {
                        next_strictly_greater_seq(&candidate_rows, idx, prev, trailing_next_seq)
                    }
                    None => Some(rendered.seq),
                };
            }
            break;
        }

        used_chars = used_chars.saturating_add(entry_chars);
        first_returned_seq.get_or_insert(rendered.seq);
        last_returned_seq = Some(rendered.seq);
        entries.push(rendered.into_json());
    }

    if before_direction {
        entries.reverse();
        std::mem::swap(&mut first_returned_seq, &mut last_returned_seq);
    }

    let budget_or_forward_truncated = if budget_truncated {
        true
    } else if let Some(trailing) = trailing_next_seq {
        next_seq = match last_returned_seq {
            Some(prev) if trailing <= prev => None,
            _ => Some(trailing),
        };
        true
    } else {
        false
    };

    // before_seq is exclusive, so return the included first sequence as the
    // cursor for the next upward page. Returning the older neighbour would
    // skip that row on the next request.
    let prev_seq: Option<i64> = if let Some(first_seq) = first_returned_seq {
        let has_previous: bool = connection
            .query_row(
                "SELECT EXISTS(
                    SELECT 1 FROM entry WHERE session_id = ?1 AND seq < ?2
                )",
                params![id, first_seq],
                |row| row.get(0),
            )
            .map_err(|error| corrupt(format!("session prevSeq: {error}")))?;
        has_previous.then_some(first_seq)
    } else {
        None
    };
    let truncated = if before_direction {
        budget_truncated || trailing_next_seq.is_some()
    } else {
        budget_or_forward_truncated
    };
    if before_direction {
        next_seq = None;
    }

    if range_start_seq.is_none() {
        range_start_seq = first_returned_seq;
    }
    if range_end_seq.is_none() {
        range_end_seq = last_returned_seq;
    }

    let children = {
        let mut statement = connection
            .prepare(
                "SELECT id FROM session WHERE parent_session = ?1
                  ORDER BY created_at ASC, id ASC",
            )
            .map_err(|error| corrupt(format!("session children: {error}")))?;
        let rows = statement
            .query_map(params![id], |row| row.get::<_, String>(0))
            .map_err(|error| corrupt(format!("session children: {error}")))?;
        let mut children = Vec::new();
        for row in rows {
            children.push(Value::String(
                row.map_err(|error| corrupt(format!("session children: {error}")))?,
            ));
        }
        children
    };

    let mut window = Map::new();
    window.insert(
        "aroundSeq".to_owned(),
        request.around_seq.map_or(Value::Null, |v| json!(v)),
    );
    window.insert(
        "startSeq".to_owned(),
        range_start_seq.map_or(Value::Null, |v| json!(v)),
    );
    window.insert(
        "endSeq".to_owned(),
        range_end_seq.map_or(Value::Null, |v| json!(v)),
    );
    window.insert(
        "boundedEndSeq".to_owned(),
        bounded_end_seq.map_or(Value::Null, |v| json!(v)),
    );
    window.insert(
        "windowTurns".to_owned(),
        effective_window_turns.map_or(Value::Null, |v| json!(v)),
    );
    window.insert("foldTools".to_owned(), json!(fold_tools));

    let mut map = Map::new();
    map.insert("operation".to_owned(), json!("session"));
    map.insert("session".to_owned(), session_summary_json(&summary));
    map.insert("entries".to_owned(), Value::Array(entries));
    map.insert("children".to_owned(), Value::Array(children));
    map.insert("budgetChars".to_owned(), json!(budget_chars));
    map.insert("usedChars".to_owned(), json!(used_chars));
    map.insert("truncated".to_owned(), json!(truncated));
    map.insert(
        "nextSeq".to_owned(),
        next_seq.map_or(Value::Null, |v| json!(v)),
    );
    map.insert(
        "prevSeq".to_owned(),
        prev_seq.map_or(Value::Null, |v| json!(v)),
    );
    map.insert("window".to_owned(), Value::Object(window));
    Ok(Value::Object(map))
}

/// A stable composite cursor for session entry pagination. `id` is required
/// to disambiguate multiple entries that share one logical `seq`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionCursor {
    pub seq: i64,
    pub id: i64,
}

/// Request for [`session_page`]. The flat `before_seq`/`after_seq` and id
/// fields are accepted alongside the nested cursors for JSON clients that use
/// snake_case query parameters.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionPageRequest {
    #[serde(alias = "session_id")]
    pub session_id: String,
    #[serde(default)]
    pub before: Option<SessionCursor>,
    #[serde(default)]
    pub after: Option<SessionCursor>,
    #[serde(default, alias = "before_seq")]
    pub before_seq: Option<i64>,
    #[serde(default, alias = "before_id")]
    pub before_id: Option<i64>,
    #[serde(default, alias = "after_seq")]
    pub after_seq: Option<i64>,
    #[serde(default, alias = "after_id")]
    pub after_id: Option<i64>,
    #[serde(default)]
    pub limit: Option<usize>,
    #[serde(default, alias = "max_chars")]
    pub max_chars: Option<usize>,
}

/// Read a page in chronological order. Pass prevCursor as before or nextCursor
/// as after. Both bounds are exclusive. A sequence without an id excludes all
/// entries at that sequence. For the generic operation dispatcher, use beforeSeq
/// or startSeq for direction and seq for the optional row id.
pub fn session_page(
    connection: &Connection,
    request: &SessionPageRequest,
) -> Result<Value, SessionGraphError> {
    fn bound(
        cursor: Option<SessionCursor>,
        seq: Option<i64>,
        id: Option<i64>,
    ) -> QResult<Option<(i64, Option<i64>)>> {
        match (cursor, seq, id) {
            (None, None, None) => Ok(None),
            (Some(c), None, None) => Ok(Some((c.seq, Some(c.id)))),
            (None, Some(seq), id) => Ok(Some((seq, id))),
            _ => Err(invalid(
                "use a nested cursor or a sequence with an optional id",
            )),
        }
    }
    let before = bound(request.before, request.before_seq, request.before_id)?;
    let after = bound(request.after, request.after_seq, request.after_id)?;
    if before.is_some() && after.is_some() {
        return Err(invalid(
            "session page accepts either before or after, not both",
        ));
    }
    let session_id = resolve_session_id(connection, &request.session_id, SessionReference::Read)?;
    let (comparison, order) = if before.is_some() {
        ("<", "DESC")
    } else {
        (">", "ASC")
    };
    let mut values = vec![SqlValue::Text(session_id.clone())];
    let mut predicate = String::new();
    if let Some((seq, id)) = before.or(after) {
        values.push(SqlValue::Integer(seq));
        if let Some(id) = id {
            values.push(SqlValue::Integer(id));
            predicate = format!(" AND (seq, id) {comparison} (?, ?)");
        } else {
            predicate = format!(" AND seq {comparison} ?");
        }
    }
    let limit = request
        .limit
        .unwrap_or(DEFAULT_DETAIL_LIMIT)
        .clamp(1, MAX_SESSION_LIMIT);
    let budget = request.max_chars.unwrap_or(DEFAULT_SESSION_MAX_CHARS);
    let event_seq = event_seq_column(connection);
    let sql = format!(
        "SELECT id, seq, {event_seq}, time, kind, turn, text, clipped
           FROM entry WHERE session_id = ?{predicate}
          ORDER BY seq {order}, id {order} LIMIT ?"
    );
    values.push(SqlValue::Integer(as_sql_int(limit)));
    let mut stmt = connection
        .prepare(&sql)
        .map_err(|e| corrupt(format!("session page: {e}")))?;
    let rows = stmt
        .query_map(params_from_iter(&values), |row| {
            Ok((
                SessionCursor {
                    id: row.get(0)?,
                    seq: row.get(1)?,
                },
                RenderedSessionEntry {
                    seq: row.get(1)?,
                    event_seq: row.get(2)?,
                    time: row.get(3)?,
                    kind: row.get(4)?,
                    turn: row.get(5)?,
                    text: row.get(6)?,
                    clipped: row.get::<_, bool>(7)?,
                    folded: None,
                },
            ))
        })
        .map_err(|e| corrupt(format!("session page: {e}")))?;

    let mut entries = Vec::new();
    let mut used_chars = 0usize;
    let mut first = None;
    let mut last = None;
    let mut clipped = false;
    for row in rows {
        let (cursor, mut entry) = row.map_err(|e| corrupt(format!("session page: {e}")))?;
        validate_kind(&entry.kind)?;
        entry.text = redact::redact_owned(&entry.text);
        if budget > 0 && entry.text.chars().count() > budget.saturating_sub(used_chars) {
            // An oversized first row still advances the cursor. Never consume
            // a later row partially when it can fit on the next page.
            if !entries.is_empty() {
                break;
            }
            entry.text = truncate_chars_with_ellipsis(&entry.text, budget);
            entry.clipped = true;
            clipped = true;
        }
        used_chars += entry.text.chars().count();
        first.get_or_insert(cursor);
        last = Some(cursor);
        let mut item = entry.into_json();
        item["id"] = json!(cursor.id);
        entries.push(item);
        if clipped {
            break;
        }
    }
    if before.is_some() {
        entries.reverse();
        std::mem::swap(&mut first, &mut last);
    }

    // Test for a neighbour, but return the included boundary. Using the
    // neighbour itself as an exclusive cursor would skip it on the next call.
    let continuation = |edge: Option<SessionCursor>, op: &str| -> QResult<Option<SessionCursor>> {
        let Some(edge) = edge else { return Ok(None) };
        let sql = format!(
            "SELECT EXISTS(SELECT 1 FROM entry WHERE session_id = ?1
                            AND (seq, id) {op} (?2, ?3))"
        );
        let more: bool = connection
            .query_row(&sql, params![session_id, edge.seq, edge.id], |row| {
                row.get(0)
            })
            .map_err(|e| corrupt(format!("session page cursor: {e}")))?;
        Ok(more.then_some(edge))
    };
    let previous = continuation(first, "<")?;
    let next = continuation(last, ">")?;
    let has_more = if before.is_some() {
        previous.is_some()
    } else {
        next.is_some()
    };
    Ok(json!({
        "operation": "session_page", "sessionId": redact::redact_owned(&session_id), "entries": entries,
        "budgetChars": budget, "usedChars": used_chars, "truncated": has_more || clipped,
        "before": request.before, "after": request.after,
        "beforeSeq": before.map(|v| v.0), "afterSeq": after.map(|v| v.0),
        "prevCursor": previous, "nextCursor": next,
        "prevSeq": previous.map(|c| c.seq), "nextSeq": next.map(|c| c.seq),
        "prevId": previous.map(|c| c.id), "nextId": next.map(|c| c.id),
    }))
}

fn event_seq_column(connection: &Connection) -> &'static str {
    if write::has_table_column(connection, "entry", "raw_seq") {
        "COALESCE(raw_seq, seq)"
    } else {
        "seq"
    }
}

/// L1: recent chunk references and a short preview, or one entry summary
/// per session on indexes without materialized digests.
pub fn memory_index(
    connection: &Connection,
    request: &SessionGraphQuery,
) -> Result<Value, SessionGraphError> {
    let root = connection
        .path()
        .and_then(|p| Path::new(p).parent())
        .map(|p| p.join("memory"));
    memory_index_for(connection, request, root.as_deref())
}

fn memory_index_for(
    connection: &Connection,
    request: &SessionGraphQuery,
    vault_root: Option<&Path>,
) -> QResult<Value> {
    let mut page = memory_page(connection, request, MemoryLevel::Index)?;
    let Some(query) = request
        .query
        .as_deref()
        .map(str::trim)
        .filter(|q| !q.is_empty())
    else {
        return Ok(page);
    };
    // The v7 tables contain natural text, unlike the pre-tokenized entry/digest indexes.
    let terms = tokenize::query_prefix(query)
        .split_whitespace()
        .take(32)
        .map(str::to_owned)
        .collect::<Vec<_>>();
    let Some(expr) = build_fts_match_expr(&terms, "AND") else {
        return Ok(page);
    };
    let limit = as_sql_int(request.limit.unwrap_or(DEFAULT_PAGE_LIMIT).min(200));
    let offset = as_sql_int(request.offset.unwrap_or_default());
    let clean =
        |s: String| truncate_chars_with_ellipsis(&redact::redact_owned(&s), MEMORY_PREVIEW_CHARS);
    let mut observations = Vec::new();
    let mut notes = Vec::new();
    let err = |e| corrupt(format!("memory index: {e}"));
    // Entry-specific filters cannot safely be applied to standalone memory rows.
    if request.kinds.is_none() && request.file.is_none() && request.has_errors.is_none() {
        if table_exists(connection, "observations_fts")? {
            let session_id = page["sessionId"].as_str();
            let mut stmt = connection.prepare(
                "SELECT o.id, o.session_id, o.obs_type, o.title, o.evidence_seq_start, o.evidence_seq_end
                 FROM observations_fts JOIN observations AS o ON o.rowid = observations_fts.rowid
                 WHERE observations_fts MATCH ?1 AND (?2 IS NULL OR o.session_id = ?2)
                   AND (?3 IS NULL OR o.source = ?3) AND (?4 IS NULL OR o.workspace = ?4)
                   AND (?5 IS NULL OR o.created_at_ms >= ?5) AND (?6 IS NULL OR o.created_at_ms <= ?6)
                 ORDER BY rank, o.id LIMIT ?7 OFFSET ?8"
            ).map_err(err)?;
            let rows = stmt.query_map(params![expr, session_id, request.source, request.workspace,
                request.since, request.until, limit, offset], |row| Ok(json!({
                    "id": clean(row.get(0)?), "sessionId": clean(row.get(1)?),
                    "type": clean(row.get(2)?), "title": clean(row.get(3)?),
                    "startSeq": row.get::<_, Option<i64>>(4)?, "endSeq": row.get::<_, Option<i64>>(5)?
                }))).map_err(err)?;
            observations = rows.collect::<rusqlite::Result<_>>().map_err(err)?;
        }
        if request.session_id.is_none()
            && request.source.is_none()
            && table_exists(connection, "memory_notes_fts")?
        {
            // unicode61 treats a Han sentence as one token. Keep exact FTS hits first,
            // then try bounded literal terms only for queries containing CJK.
            let literals = terms
                .iter()
                .any(|t| t.chars().any(tokenize::is_cjk))
                .then(|| json!(terms).to_string());
            let mut stmt = connection.prepare(
                "WITH hits AS (
                    SELECT rowid, rank FROM memory_notes_fts WHERE memory_notes_fts MATCH ?1
                    UNION ALL
                    SELECT n.rowid, 0.0 FROM memory_notes n WHERE ?5 IS NOT NULL AND n.archived=0
                    AND NOT EXISTS (SELECT 1 FROM json_each(?5) t WHERE
                        instr(lower(n.name),lower(t.value))=0 AND instr(lower(n.description),lower(t.value))=0
                        AND instr(lower(n.body),lower(t.value))=0)
                 ) SELECT n.id, n.scope, n.note_type, n.name, n.description,n.rel_path,n.etag_sha256
                 FROM hits JOIN memory_notes AS n ON n.rowid=hits.rowid
                 WHERE n.archived = 0
                   AND (?2 IS NULL OR (n.scope = 'workspace' AND n.scope_key = ?2))
                   AND (?3 IS NULL OR n.updated_at_ms >= ?3) AND (?4 IS NULL OR n.updated_at_ms <= ?4)
                 GROUP BY n.rowid ORDER BY min(hits.rank), n.id"
            ).map_err(err)?;
            // A Markdown delete can commit before SQLite sync. Validate managed hits
            // against the trusted root before pagination, including old v7 draft rows.
            let vault = vault_root.and_then(|root| {
                crate::vault::MemoryVault::open_existing(root)
                    .ok()
                    .flatten()
            });
            let guard = vault.as_ref().map(|v| v.lock_for_index());
            let project = request
                .workspace
                .as_deref()
                .and_then(crate::vault::project_id);
            let partition = project.as_deref().or(request.workspace.as_deref());
            let mut rows = stmt
                .query(params![
                    expr,
                    partition,
                    request.since,
                    request.until,
                    literals
                ])
                .map_err(err)?;
            let mut skip = offset;
            while notes.len() < limit as usize
                && let Some(row) = rows.next().map_err(err)?
            {
                let id: String = row.get(0).map_err(err)?;
                if id.starts_with("vault:v1:") {
                    let (Some(v), Some(Ok(_))) = (&vault, &guard) else {
                        continue;
                    };
                    let Some(rel) = row.get::<_, Option<String>>(5).map_err(err)? else {
                        continue;
                    };
                    let path = v.root().join(rel);
                    if crate::vault::check_vault_path(v.root(), &path).is_err() {
                        continue;
                    }
                    let Ok(note) = v.load_path(path) else {
                        continue;
                    };
                    if note.metadata.draft
                        || Some(note.etag) != row.get(6).map_err(err)?
                        || id != v.projection_id(&note.metadata)
                    {
                        continue;
                    }
                }
                if skip > 0 {
                    skip -= 1;
                    continue;
                }
                let field = |i: usize| row.get::<_, String>(i).map(&clean).map_err(err);
                notes.push(json!({"id":clean(id),"scope":field(1)?,"type":field(2)?,"name":field(3)?,"description":field(4)?}));
            }
        }
    }
    page["observations"] = json!(observations);
    page["memoryNotes"] = json!(notes);
    Ok(page)
}

/// L2: chronological chunks with intent, conclusion and files. Legacy indexes
/// expose a chronological list of short entry previews instead.
pub fn memory_timeline(
    connection: &Connection,
    request: &SessionGraphQuery,
) -> Result<Value, SessionGraphError> {
    memory_page(connection, request, MemoryLevel::Timeline)
}

/// L3: bounded redacted entry excerpts around seq or within startSeq..=endSeq.
pub fn memory_details(
    connection: &Connection,
    request: &SessionGraphQuery,
) -> Result<Value, SessionGraphError> {
    memory_page(connection, request, MemoryLevel::Details)
}

/// L4: redacted indexed evidence with stable row id and original eventSeq.
/// A seq selects just that event unless an explicit window is requested.
/// Never reopens the source log. The evidence window is at most one
/// default page, and the complete compact JSON response is at most 64 KiB.
pub fn memory_evidence(
    connection: &Connection,
    request: &SessionGraphQuery,
) -> Result<Value, SessionGraphError> {
    if request.around_seq.or(request.seq).is_some()
        && request
            .window_before
            .unwrap_or(0)
            .saturating_add(request.window_after.unwrap_or(0))
            >= DEFAULT_PAGE_LIMIT
    {
        return Err(invalid(
            "evidence window including the anchor exceeds one page",
        ));
    }
    memory_page(connection, request, MemoryLevel::Evidence)
}

// Enough for the default 10,000 characters even with six-byte JSON escapes,
// plus normal row metadata. Also charge repeated identifiers and delimiters.
const MAX_EVIDENCE_BYTES: usize = 64 * 1024;

#[derive(Clone, Copy, PartialEq, Eq)]
enum MemoryLevel {
    Index,
    Timeline,
    Details,
    Evidence,
}

const MEMORY_PREVIEW_CHARS: usize = 96;

fn memory_filters(
    connection: &Connection,
    request: &SessionGraphQuery,
    level: MemoryLevel,
    digests: bool,
    status: &mut RetrievalStatus,
) -> QResult<(String, Vec<SqlValue>)> {
    let (mut filters, mut values) = if digests {
        build_digest_filters(connection, request, "d")?
    } else {
        build_entry_filters(connection, request)?
    };
    if request.kinds.as_ref().is_some_and(Vec::is_empty) {
        filters.push("0".into());
    }
    if let Some(query) = request.query.as_deref().filter(|q| !q.trim().is_empty()) {
        let parsed = tokenize::query_tokens_with_status(query);
        status.query_truncated = parsed.query_truncated;
        let (alias, fts, column) = if digests {
            ("d", "digest_fts", "digest_text")
        } else {
            ("e", "entry_fts", "text")
        };
        if let Some(expr) = build_fts_match_expr(&parsed.tokens, "AND") {
            if table_exists(connection, fts)? {
                filters.push(format!(
                    "{alias}.id IN (SELECT rowid FROM {fts} WHERE {fts} MATCH ?)"
                ));
                values.push(SqlValue::Text(expr));
            } else {
                filters.push(format!("{alias}.{column} LIKE ? ESCAPE '\\'"));
                values.push(SqlValue::Text(format!(
                    "%{}%",
                    escape_like(tokenize::query_prefix(query))
                )));
            }
        } else {
            filters.push("0".into());
        }
    }

    let (mut start, mut end) = (request.start_seq, request.end_seq);
    if let Some(seq) = request.around_seq.or(request.seq) {
        let radius = if level == MemoryLevel::Details { 4 } else { 0 };
        let low = seq.saturating_sub(as_sql_int(request.window_before.unwrap_or(radius)));
        let high = seq.saturating_add(as_sql_int(request.window_after.unwrap_or(radius)));
        start = Some(start.map_or(low, |s| s.max(low)));
        end = Some(end.map_or(high, |s| s.min(high)));
    }
    if matches!((start,end), (Some(s),Some(e)) if s > e) {
        filters.push("0".into());
    }
    if let Some(start) = start {
        filters.push(
            if digests {
                "d.end_seq >= ?"
            } else {
                "e.seq >= ?"
            }
            .into(),
        );
        values.push(SqlValue::Integer(start));
    }
    if let Some(end) = end {
        filters.push(
            if digests {
                "d.start_seq <= ?"
            } else {
                "e.seq <= ?"
            }
            .into(),
        );
        values.push(SqlValue::Integer(end));
    }
    let predicate = if filters.is_empty() {
        String::new()
    } else {
        format!("WHERE {}", filters.join(" AND "))
    };
    Ok((predicate, values))
}

fn memory_page(
    connection: &Connection,
    request: &SessionGraphQuery,
    level: MemoryLevel,
) -> QResult<Value> {
    let (operation, label) = match level {
        MemoryLevel::Index => ("memory_index", "L1"),
        MemoryLevel::Timeline => ("memory_timeline", "L2"),
        MemoryLevel::Details => ("memory_details", "L3"),
        MemoryLevel::Evidence => ("memory_evidence", "L4"),
    };
    let session_id = request
        .session_id
        .as_deref()
        .map(|id| resolve_session_id(connection, id, SessionReference::SearchFilter))
        .transpose()?;
    if level != MemoryLevel::Index && session_id.is_none() {
        return Err(invalid(format!("{operation} requires session_id")));
    }
    // A newly migrated database can have an empty digest table while
    // backfill is pending. Probe the requested session before choosing it.
    let digests = matches!(level, MemoryLevel::Index | MemoryLevel::Timeline)
        && table_exists(connection, "session_digest")?
        && connection
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM session_digest WHERE ?1 IS NULL OR session_id = ?1)",
                params![session_id],
                |row| row.get::<_, bool>(0),
            )
            .map_err(|e| corrupt(format!("probe memory digests: {e}")))?;
    let mut status = RetrievalStatus::default();
    let (predicate, mut values) = memory_filters(connection, request, level, digests, &mut status)?;
    let (projection, from, order) = if digests {
        let order = if level == MemoryLevel::Index {
            "d.end_time DESC, d.chunk_idx, d.id"
        } else {
            "d.start_time, d.chunk_idx, d.id"
        };
        (
            "d.id, d.session_id, d.source, d.workspace, d.title, d.chunk_idx, d.start_seq,
          d.end_seq, d.start_time, d.end_time, d.digest_text, d.intent, d.conclusion,
          d.errors, d.files_json"
                .to_owned(),
            format!("session_digest d {predicate}"),
            order,
        )
    } else if level == MemoryLevel::Index {
        (
            "s.id, s.source, s.workspace, s.title, MIN(e.seq), MAX(e.seq),
          MIN(e.time), MAX(e.time), COUNT(*)"
                .to_owned(),
            format!("entry e JOIN session s ON s.id = e.session_id {predicate} GROUP BY s.id"),
            "MAX(e.time) DESC, s.id",
        )
    } else {
        (
            format!(
                "e.id, e.session_id, e.seq, {}, e.time, e.turn, e.kind, e.text, e.clipped",
                event_seq_column(connection)
            ),
            format!("entry e {predicate}"),
            "e.seq, e.id",
        )
    };
    let total = count(
        connection,
        &format!("SELECT COUNT(*) FROM (SELECT 1 FROM {from})"),
        params_from_iter(&values),
    )? as usize;
    let evidence = level == MemoryLevel::Evidence;
    let page_cap = if evidence { DEFAULT_PAGE_LIMIT } else { 1000 };
    let limit = request.limit.unwrap_or(DEFAULT_PAGE_LIMIT).min(page_cap);
    let offset = request.offset.unwrap_or(0);
    values.push(SqlValue::Integer(as_sql_int(limit)));
    values.push(SqlValue::Integer(as_sql_int(offset)));
    let sql = format!("SELECT {projection} FROM {from} ORDER BY {order} LIMIT ? OFFSET ?");
    let err = |e| corrupt(format!("{operation}: {e}"));
    let mut stmt = connection.prepare(&sql).map_err(err)?;
    let mut rows = stmt.query(params_from_iter(&values)).map_err(err)?;
    let mut truncated = status.truncated();
    let mut items = Vec::new();
    let mut response = Map::new();
    response.insert("operation".into(), json!(operation));
    response.insert("level".into(), json!(label));
    response.insert("total".into(), json!(total));

    if let Some(id) = session_id {
        response.insert("sessionId".into(), json!(redact::redact_owned(&id)));
    }
    status.write_json(&mut response);
    let field = if evidence { "evidence" } else { "items" };
    let mut remaining = match request.max_chars {
        Some(0) => usize::MAX,
        Some(n) => n,
        None => DEFAULT_SESSION_MAX_CHARS,
    };
    let mut bytes_left = MAX_EVIDENCE_BYTES;
    if evidence {
        // Neither a zero nor an oversized caller budget can disable L4 limits.
        remaining = remaining.min(DEFAULT_SESSION_MAX_CHARS);
        // Reserve the complete envelope. JSON false takes one more byte than true.
        response.insert("truncated".into(), json!(false));
        response.insert(field.into(), json!([]));
        let envelope_bytes = serde_json::to_vec(&response)
            .map_err(|e| corrupt(format!("serialize evidence: {e}")))?
            .len();
        bytes_left = bytes_left
            .checked_sub(envelope_bytes)
            .ok_or_else(|| invalid("evidence metadata exceeds the byte limit"))?;
    }
    while let Some(row) = rows.next().map_err(err)? {
        let (item, clipped) = render_memory_row(row, request, level, digests, &mut remaining)?;
        if evidence {
            let charge = item.to_string().len() + usize::from(!items.is_empty());
            if charge > bytes_left {
                if items.is_empty() {
                    return Err(invalid("evidence row exceeds the byte limit"));
                }
                truncated = true;
                break;
            }
            bytes_left -= charge;
        }
        truncated |= clipped;
        items.push(item);
        if !digests && level != MemoryLevel::Index && remaining == 0 {
            break;
        }
    }
    truncated |= total > offset.saturating_add(items.len());
    response.insert("truncated".into(), json!(truncated));
    response.insert(field.into(), Value::Array(items));
    Ok(Value::Object(response))
}

fn render_memory_row(
    row: &rusqlite::Row<'_>,
    request: &SessionGraphQuery,
    level: MemoryLevel,
    digests: bool,
    remaining: &mut usize,
) -> QResult<(Value, bool)> {
    let err = |e| corrupt(format!("memory row: {e}"));
    let mut truncated = false;
    let text = |i: usize| {
        row.get::<_, String>(i)
            .map(|s| redact::redact_owned(&s))
            .map_err(err)
    };
    let number = |i: usize| row.get::<_, i64>(i).map_err(err);
    let title = |i: usize| {
        row.get::<_, Option<String>>(i)
            .map(|v| v.as_deref().map(redact::redact_owned))
            .map_err(err)
    };
    let item = if digests {
        let mut item = json!({
            "id": number(0)?, "sessionId": text(1)?, "source": text(2)?,
            "workspace": text(3)?, "title": title(4)?, "chunkIdx": number(5)?,
            "startSeq": number(6)?, "endSeq": number(7)?,
            "startTime": number(8)?, "endTime": number(9)?,
        });
        let digest = text(10)?;
        if level == MemoryLevel::Index {
            truncated = digest.chars().count() > MEMORY_PREVIEW_CHARS;
            item["digest"] = json!(truncate_chars_with_ellipsis(&digest, MEMORY_PREVIEW_CHARS));
        } else {
            item["digest"] = json!(digest);
            item["intent"] = json!(text(11)?);
            item["conclusion"] = json!(text(12)?);
            item["errors"] = json!(text(13)?);
            let files_json: String = row.get(14).map_err(err)?;
            let files: Vec<String> = serde_json::from_str(&files_json).unwrap_or_default();
            item["files"] = json!(
                files
                    .iter()
                    .map(|s| redact::redact_owned(s))
                    .collect::<Vec<_>>()
            );
        }
        item
    } else if level == MemoryLevel::Index {
        json!({
            "id": text(0)?, "sessionId": text(0)?, "source": text(1)?,
            "workspace": text(2)?, "title": title(3)?,
            "startSeq": number(4)?, "endSeq": number(5)?,
            "startTime": number(6)?, "endTime": number(7)?, "entries": number(8)?,
        })
    } else {
        let kind = text(6)?;
        validate_kind(&kind)?;
        let content = text(7)?;
        let cap = match level {
            MemoryLevel::Timeline => MEMORY_PREVIEW_CHARS,
            MemoryLevel::Details => max_snippet_chars(request),
            _ => *remaining,
        }
        .min(*remaining);
        let cut = content.chars().count() > cap;
        let content = truncate_chars_with_ellipsis(&content, cap);
        *remaining -= content.chars().count();
        truncated = cut;
        let mut item = json!({
            "id": number(0)?, "sessionId": text(1)?, "seq": number(2)?,
            "time": number(4)?, "turn": row.get::<_,Option<i64>>(5).map_err(err)?,
            "kind": kind, "text": content, "clipped": cut || number(8)? != 0,
        });
        if level == MemoryLevel::Evidence {
            let event_seq = number(3)?;
            item["eventSeq"] = json!(event_seq);
            item["event_seq"] = json!(event_seq);
        }
        item
    };
    Ok((item, truncated))
}

const START_CONTEXT_BUDGET: usize = 1000;

fn bounded_utf8(text: &str, max_bytes: usize) -> &str {
    let mut end = max_bytes.min(text.len());
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    &text[..end]
}

/// A conservative upper bound for byte-based tokenizers is one token per
/// UTF-8 byte. Charge the entire returned text, including headings and newlines,
/// and retain only complete scalars. Prioritize the newest indexed entries.
pub fn build_session_start_context(
    connection: &Connection,
    session_id: &str,
) -> Result<String, SessionGraphError> {
    let resolved = resolve_session_id(connection, session_id, SessionReference::Read)?;
    let summary = read_session_row(connection, &resolved)?;
    let mut context = format!("Session: {}\n", redact::redact_owned(&resolved));
    if let Some(title) = optional_text(&summary.title) {
        context.push_str(&format!("Title: {}\n", redact::redact_owned(title)));
    }
    context.push_str(&format!(
        "Workspace: {}\nSource: {}\nEntries: {}",
        redact::redact_owned(&summary.workspace),
        redact::redact_owned(&summary.source),
        summary.entries
    ));
    let header_len = bounded_utf8(&context, START_CONTEXT_BUDGET / 3).len();
    context.truncate(header_len);
    let err = |e| corrupt(format!("session start context: {e}"));
    let mut stmt = connection
        .prepare(
            "SELECT seq, kind, text FROM entry WHERE session_id = ?1
         ORDER BY seq DESC, id DESC LIMIT 8",
        )
        .map_err(err)?;
    let mut rows = stmt.query(params![resolved]).map_err(err)?;
    let mut recent = Vec::new();
    let heading = "\nRecent entries:";
    let mut remaining = START_CONTEXT_BUDGET - context.len() - heading.len();
    while let Some(row) = rows.next().map_err(err)? {
        let seq: i64 = row.get(0).map_err(err)?;
        let kind: String = row.get(1).map_err(err)?;
        validate_kind(&kind)?;
        let prefix = format!("\n- #{seq} {kind}: ");
        if prefix.len() >= remaining {
            break;
        }
        let text: String = row.get(2).map_err(err)?;
        let text = clean_inline_space(&redact::redact_owned(&text));
        let excerpt = bounded_utf8(&text, remaining - prefix.len());
        if excerpt.is_empty() && !text.is_empty() {
            break;
        }
        remaining -= prefix.len() + excerpt.len();
        recent.push(format!("{prefix}{excerpt}"));
        if excerpt.len() < text.len() {
            break;
        }
    }
    if !recent.is_empty() {
        context.push_str(heading);
        for line in recent.iter().rev() {
            context.push_str(line);
        }
    }
    debug_assert!(context.len() <= START_CONTEXT_BUDGET);
    Ok(context)
}

fn read_session_entry_meta(
    connection: &Connection,
    session_id: &str,
) -> QResult<Vec<SessionEntryMeta>> {
    let mut statement = connection
        .prepare("SELECT seq, turn FROM entry WHERE session_id = ?1 ORDER BY seq ASC")
        .map_err(|error| corrupt(format!("session entry meta: {error}")))?;
    let rows = statement
        .query_map(params![session_id], |row| {
            Ok(SessionEntryMeta {
                seq: row.get(0)?,
                turn: row.get(1)?,
            })
        })
        .map_err(|error| corrupt(format!("session entry meta: {error}")))?;
    let mut out = Vec::new();
    for row in rows {
        out.push(row.map_err(|error| corrupt(format!("session entry meta: {error}")))?);
    }
    Ok(out)
}

fn resolve_around_seq_bounds(
    meta: &[SessionEntryMeta],
    around_seq: i64,
    window_turns: usize,
) -> (i64, i64) {
    let anchor_idx = meta
        .iter()
        .position(|m| m.seq == around_seq)
        .unwrap_or_else(|| {
            meta.iter()
                .enumerate()
                .min_by_key(|(_, m)| (m.seq.abs_diff(around_seq), m.seq))
                .map(|(idx, _)| idx)
                .unwrap_or(0)
        });

    if let Some(anchor_turn) = meta[anchor_idx].turn {
        let min_turn = anchor_turn.saturating_sub(window_turns as i64);
        let max_turn = anchor_turn.saturating_add(window_turns as i64);
        let mut first_seq = meta[anchor_idx].seq;
        let mut last_seq = meta[anchor_idx].seq;
        let mut found = false;
        for m in meta {
            if let Some(t) = m.turn
                && t >= min_turn
                && t <= max_turn
            {
                if !found {
                    first_seq = m.seq;
                    found = true;
                }
                last_seq = m.seq;
            }
        }
        (first_seq, last_seq)
    } else {
        let radius = window_turns.saturating_mul(ENTRY_WINDOW_PER_TURN);
        let start_idx = anchor_idx.saturating_sub(radius);
        let end_idx = anchor_idx.saturating_add(radius).min(meta.len() - 1);
        (meta[start_idx].seq, meta[end_idx].seq)
    }
}

fn fetch_session_entries_before(
    connection: &Connection,
    session_id: &str,
    has_raw_seq: bool,
    start_seq: Option<i64>,
    end_seq: Option<i64>,
    limit: usize,
) -> QResult<(Vec<SessionEntryRow>, Option<i64>)> {
    let mut clauses = vec!["session_id = ?".to_owned()];
    let mut values: Vec<SqlValue> = vec![SqlValue::Text(session_id.to_owned())];
    if let Some(start) = start_seq {
        clauses.push("seq >= ?".to_owned());
        values.push(SqlValue::Integer(start));
    }
    if let Some(end) = end_seq {
        clauses.push("seq <= ?".to_owned());
        values.push(SqlValue::Integer(end));
    }
    let event_seq_expr = if has_raw_seq {
        "COALESCE(raw_seq, seq)"
    } else {
        "seq"
    };
    let where_sql = clauses.join(" AND ");
    let sql = format!(
        "SELECT seq, {event_seq_expr}, time, kind, turn, text, clipped FROM entry
          WHERE {where_sql} ORDER BY seq DESC, id DESC LIMIT ?"
    );
    values.push(SqlValue::Integer(as_sql_int(limit.saturating_add(1))));

    let mut statement = connection
        .prepare(&sql)
        .map_err(|error| corrupt(format!("session entries before: {error}")))?;
    let mapped = statement
        .query_map(params_from_iter(values.iter()), |row| {
            Ok(SessionEntryRow {
                seq: row.get(0)?,
                event_seq: row.get(1)?,
                time: row.get(2)?,
                kind: row.get(3)?,
                turn: row.get(4)?,
                text: redact::redact_text(&row.get::<_, String>(5)?).into_owned(),
                clipped: row.get::<_, i64>(6)? != 0,
            })
        })
        .map_err(|error| corrupt(format!("session entries before: {error}")))?;

    let mut rows = Vec::new();
    for item in mapped {
        rows.push(item.map_err(|error| corrupt(format!("session entries before: {error}")))?);
    }
    let trailing = if rows.len() > limit {
        rows.pop().map(|row| row.seq)
    } else {
        None
    };
    Ok((rows, trailing))
}

fn fetch_session_entries_range(
    connection: &Connection,
    session_id: &str,
    has_raw_seq: bool,
    start_seq: Option<i64>,
    end_seq: Option<i64>,
    limit: usize,
    offset: usize,
) -> QResult<(Vec<SessionEntryRow>, Option<i64>)> {
    let mut clauses = vec!["session_id = ?".to_owned()];
    let mut values: Vec<SqlValue> = vec![SqlValue::Text(session_id.to_owned())];
    if let Some(start) = start_seq {
        clauses.push("seq >= ?".to_owned());
        values.push(SqlValue::Integer(start));
    }
    if let Some(end) = end_seq {
        clauses.push("seq <= ?".to_owned());
        values.push(SqlValue::Integer(end));
    }
    let event_seq_expr = if has_raw_seq {
        "COALESCE(raw_seq, seq)"
    } else {
        "seq"
    };

    let where_sql = clauses.join(" AND ");
    let sql = format!(
        "SELECT seq, {event_seq_expr}, time, kind, turn, text, clipped FROM entry
          WHERE {where_sql} ORDER BY seq ASC, id ASC LIMIT ? OFFSET ?"
    );
    values.push(SqlValue::Integer(as_sql_int(limit.saturating_add(1))));
    values.push(SqlValue::Integer(as_sql_int(offset)));

    let mut statement = connection
        .prepare(&sql)
        .map_err(|error| corrupt(format!("session entries: {error}")))?;
    let mapped = statement
        .query_map(params_from_iter(values.iter()), |row| {
            Ok(SessionEntryRow {
                seq: row.get(0)?,
                event_seq: row.get(1)?,
                time: row.get(2)?,
                kind: row.get(3)?,
                turn: row.get(4)?,
                text: redact::redact_text(&row.get::<_, String>(5)?).into_owned(),
                clipped: row.get::<_, i64>(6)? != 0,
            })
        })
        .map_err(|error| corrupt(format!("session entries: {error}")))?;

    let mut rows = Vec::new();
    for item in mapped {
        rows.push(item.map_err(|error| corrupt(format!("session entries: {error}")))?);
    }

    let trailing_next_seq = if rows.len() > limit {
        rows.pop().map(|row| row.seq)
    } else {
        None
    };

    Ok((rows, trailing_next_seq))
}

fn is_heavy_tool_entry(kind: &str, text: &str) -> bool {
    if kind != "tool" && kind != "tool_result" {
        return false;
    }
    text.chars().count() > HEAVY_TOOL_CHARS_THRESHOLD
        || text.lines().count() > HEAVY_TOOL_LINES_THRESHOLD
}

fn build_folded_tool_entry(row: SessionEntryRow) -> RenderedSessionEntry {
    let original_chars = row.text.chars().count();
    let line_count = row.text.lines().count().max(1);

    let (tool_name, path, status, exit_code, error_hint, fallback_preview) = if row.kind == "tool" {
        let (raw_name, touched) = extract_touched_paths(&row.text);
        let tool_name = (!raw_name.trim().is_empty())
            .then(|| truncate_chars_with_ellipsis(raw_name.trim(), MAX_FOLDED_TOOL_NAME_CHARS));
        let path = touched
            .into_iter()
            .next()
            .or_else(|| scan_source_paths(&row.text).into_iter().next())
            .map(|p| compact_tail_path(&p, MAX_FOLDED_TOOL_PATH_CHARS));
        let exit_code = extract_exit_code(&row.text);
        let error_hint = extract_error_head_tail(&row.text);
        let status = if exit_code.is_some_and(|c| c != 0) || error_hint.is_some() {
            Some("error".to_owned())
        } else {
            None
        };
        let preview = if path.is_none() && error_hint.is_none() {
            let arg_body = row
                .text
                .trim()
                .split_once(char::is_whitespace)
                .map(|(_, rest)| rest.trim())
                .unwrap_or("");
            let cleaned = clean_inline_space(arg_body);
            (!cleaned.is_empty()).then(|| truncate_chars_with_ellipsis(&cleaned, 80))
        } else {
            None
        };
        (tool_name, path, status, exit_code, error_hint, preview)
    } else {
        let (prefix_tool, prefix_status, body) = parse_tool_result_prefix(&row.text);
        let prefix_tool = prefix_tool
            .map(|s| truncate_chars_with_ellipsis(s.trim(), MAX_FOLDED_TOOL_NAME_CHARS))
            .filter(|s| !s.is_empty());
        let (_, touched) = extract_touched_paths(body);
        let path = touched
            .into_iter()
            .next()
            .or_else(|| scan_source_paths(body).into_iter().next())
            .map(|p| compact_tail_path(&p, MAX_FOLDED_TOOL_PATH_CHARS));
        let exit_code = extract_exit_code(body);
        let error_hint = extract_error_head_tail(body);
        let status = prefix_status.or_else(|| {
            if exit_code == Some(0) {
                Some("ok".to_owned())
            } else if exit_code.is_some_and(|c| c != 0) || error_hint.is_some() {
                Some("error".to_owned())
            } else if prefix_tool.is_some() {
                Some("ok".to_owned())
            } else {
                None
            }
        });
        let preview = if error_hint.is_none() {
            summarize_head_tail_lines(body)
        } else {
            None
        };
        (prefix_tool, path, status, exit_code, error_hint, preview)
    };

    let mut parts = Vec::new();
    let header = match &tool_name {
        Some(name) => format!("folded {}: {name}", row.kind),
        None => format!("folded {}", row.kind),
    };
    parts.push(header);

    if let Some(ref p) = path {
        parts.push(format!("path={}", compact_tail_path(p, 80)));
    }
    match (&status, exit_code) {
        (Some(s), Some(c)) => parts.push(format!("status={s} (exit={c})")),
        (Some(s), None) => parts.push(format!("status={s}")),
        (None, Some(c)) => parts.push(format!("exit={c}")),
        (None, None) => {}
    }
    if let Some(ref err) = error_hint {
        parts.push(format!("err: {err}"));
    } else if let Some(ref prev) = fallback_preview {
        parts.push(prev.clone());
    }
    parts.push(format!(
        "{original_chars} chars ({line_count} lines) | use operation=\"event\", seq={} to expand",
        row.seq
    ));

    let summary_text = format!("[{}]", parts.join(" | "));
    RenderedSessionEntry {
        seq: row.seq,
        event_seq: row.event_seq,
        time: row.time,
        kind: row.kind,
        turn: row.turn,
        text: redact::redact_owned(&summary_text),
        clipped: row.clipped,
        folded: Some(FoldedToolMeta {
            original_chars,
            tool_name: tool_name.map(|value| redact::redact_text(&value).into_owned()),
            path: path.map(|value| redact::redact_text(&value).into_owned()),
            status: status.map(|value| redact::redact_text(&value).into_owned()),
            exit_code,
            error_hint: error_hint.map(|h| redact::redact_owned(&h)),
        }),
    }
}

fn parse_tool_result_prefix(text: &str) -> (Option<String>, Option<String>, &str) {
    let trimmed = text.trim_start();
    if !trimmed.starts_with('[') {
        return (None, None, trimmed);
    }
    let first_line = trimmed.lines().next().unwrap_or("");
    let Some(close_idx) = first_line.find(']') else {
        return (None, None, trimmed);
    };
    if close_idx > 80 {
        return (None, None, trimmed);
    }
    let tag_content = &first_line[1..close_idx];
    let mut tool_name: Option<String> = None;
    let mut status: Option<String> = None;
    for tok in tag_content.split_whitespace() {
        if tok.eq_ignore_ascii_case("error")
            || tok.eq_ignore_ascii_case("failed")
            || tok.eq_ignore_ascii_case("canceled")
            || tok.eq_ignore_ascii_case("cancelled")
        {
            status = Some(tok.to_ascii_lowercase());
        } else if let Some(st) = tok.strip_prefix("status=") {
            if !st.is_empty() {
                status = Some(st.to_ascii_lowercase());
            }
        } else if tool_name.is_none() && !tok.is_empty() {
            tool_name = Some(tok.to_owned());
        }
    }
    let body = trimmed[close_idx + 1..].trim();
    (tool_name, status, body)
}

fn extract_exit_code(text: &str) -> Option<i64> {
    let lower = text.to_ascii_lowercase();
    let markers = [
        "exited with code",
        "exit status",
        "exit code",
        "exit_code",
        "\"exitcode\"",
        "returncode",
    ];
    for marker in markers {
        let mut search_from = 0usize;
        while let Some(pos) = lower[search_from..].find(marker) {
            let after = search_from + pos + marker.len();
            let rest = &lower[after..];
            let trimmed = rest.trim_start_matches(|c: char| {
                c.is_ascii_whitespace() || matches!(c, ':' | '=' | '"' | '\'')
            });
            if let Some(code) = parse_leading_i64(trimmed) {
                return Some(code);
            }
            search_from = after;
        }
    }
    None
}

fn parse_leading_i64(s: &str) -> Option<i64> {
    let bytes = s.as_bytes();
    if bytes.is_empty() {
        return None;
    }
    let mut end = 0usize;
    if bytes[0] == b'-' {
        if bytes.len() < 2 || !bytes[1].is_ascii_digit() {
            return None;
        }
        end = 1;
    } else if !bytes[0].is_ascii_digit() {
        return None;
    }
    while end < bytes.len() && bytes[end].is_ascii_digit() {
        end += 1;
    }
    if end < bytes.len() && (bytes[end].is_ascii_alphabetic() || bytes[end] == b'_') {
        return None;
    }
    s[..end].parse::<i64>().ok()
}

fn extract_error_head_tail(text: &str) -> Option<String> {
    let mut first_err: Option<String> = None;
    let mut last_err: Option<String> = None;

    for raw_line in text.lines() {
        let cleaned = clean_inline_space(raw_line);
        if cleaned.is_empty() || !line_has_error_signal(&cleaned) {
            continue;
        }
        if first_err.is_none() {
            first_err = Some(cleaned.clone());
        }
        last_err = Some(cleaned);
    }

    match (first_err, last_err) {
        (Some(first), Some(last)) if first != last => Some(format!(
            "{} ... {}",
            truncate_chars_with_ellipsis(&first, 56),
            truncate_chars_with_ellipsis(&last, 56)
        )),
        (Some(first), _) => Some(truncate_chars_with_ellipsis(&first, 116)),
        _ => None,
    }
}

fn summarize_head_tail_lines(body: &str) -> Option<String> {
    let mut first_line: Option<String> = None;
    let mut last_line: Option<String> = None;
    let mut count = 0usize;
    for raw in body.lines() {
        let cleaned = clean_inline_space(raw);
        if cleaned.is_empty() {
            continue;
        }
        count += 1;
        if first_line.is_none() {
            first_line = Some(cleaned.clone());
        }
        last_line = Some(cleaned);
    }
    match (first_line, last_line) {
        (Some(head), Some(tail)) if count > 1 && head != tail => Some(format!(
            "head: {} | tail: {}",
            truncate_chars_with_ellipsis(&head, 48),
            truncate_chars_with_ellipsis(&tail, 48)
        )),
        (Some(head), _) => Some(format!(
            "preview: {}",
            truncate_chars_with_ellipsis(&head, 88)
        )),
        _ => None,
    }
}

// ---------------------------------------------------------------------------------------------
// event
// ---------------------------------------------------------------------------------------------

fn event_output(map: Map<String, Value>) -> Value {
    let mut value = Value::Object(map);
    redact::redact_json_value(&mut value);
    value
}

fn event(
    connection: &Connection,
    flock_db_path: Option<&Path>,
    request: &SessionGraphQuery,
    scanners: &[Box<dyn SessionSourceScanner>],
) -> QResult<Value> {
    let id = resolve_session_id(
        connection,
        request.session_id.as_deref().unwrap_or(""),
        SessionReference::Read,
    )?;
    let summary = read_session_row(connection, &id)?;
    let seq = request
        .seq
        .ok_or_else(|| invalid("seq is required for the event operation"))?;

    // Try registered scanner's `read_raw_event` hook first before built-in fallback.
    let source_path_opt: Option<String> = connection
        .query_row(
            "SELECT source_path FROM session WHERE id = ?1",
            params![id],
            |row| row.get(0),
        )
        .optional()
        .map_err(|error| corrupt(format!("read session source_path: {error}")))?;
    if let Some(ref source_path) = source_path_opt
        && !source_path.starts_with(write::LIVE_SOURCE_PREFIX)
        && let Some(scanner) = scanners.iter().find(|s| s.source_id() == summary.source)
        && let Ok(Some(raw_val)) = scanner.read_raw_event(Path::new(source_path), seq)
    {
        let mut map = Map::new();
        map.insert("operation".to_owned(), json!("event"));
        map.insert("session".to_owned(), session_summary_json(&summary));
        map.insert("event".to_owned(), raw_val);
        map.insert("before".to_owned(), Value::Array(Vec::new()));
        map.insert("after".to_owned(), Value::Array(Vec::new()));
        return Ok(event_output(map));
    }

    let before_count = request.window_before.unwrap_or(0);
    let after_count = request.window_after.unwrap_or(0);
    let mut before = VecDeque::new();
    let mut after = VecDeque::new();
    let mut target = None;
    // Keep only the requested window, but check the byte limits to EOF.
    read_raw_log_bounded(
        connection,
        flock_db_path,
        &id,
        crate::DEFAULT_MAX_FILE_BYTES,
        |event| {
            if target.is_some() {
                if after.len() < after_count {
                    after.push_back(raw_event_summary_json(&event));
                }
            } else if event.seq == seq {
                target = Some(event);
            } else if before_count > 0 {
                if before.len() == before_count {
                    before.pop_front();
                }
                before.push_back(raw_event_summary_json(&event));
            }
        },
    )?;
    let Some(mut event) = target else {
        return Err(not_found(format!(
            "session \"{id}\" has no event at seq {seq}"
        )));
    };
    if summary.source == "antigravity"
        && let Some(path) = source_path_opt
        && event
            .record
            .get("truncated_fields")
            .and_then(Value::as_array)
            .is_some_and(|fields| !fields.is_empty())
    {
        let full_path = Path::new(&path).with_file_name("transcript_full.jsonl");
        if crate::antigravity::transcript_metadata(&full_path).is_ok() {
            let mut full = None;
            read_jsonl_bounded(
                &full_path,
                "antigravity",
                crate::DEFAULT_MAX_FILE_BYTES,
                |line, record| {
                    // Full transcripts use step_index ahead of seq.
                    if full.is_none()
                        && number_field(&record, "step_index")
                            .or_else(|| number_field(&record, "seq"))
                            .unwrap_or(line)
                            == seq
                    {
                        full = Some(record);
                    }
                },
            )?;
            if let Some(record) = full {
                event.record = record;
            }
        }
    }

    let mut map = Map::new();
    map.insert("operation".to_owned(), json!("event"));
    map.insert("session".to_owned(), session_summary_json(&summary));
    map.insert("event".to_owned(), raw_event_json(event));
    map.insert("before".to_owned(), Value::Array(before.into()));
    map.insert("after".to_owned(), Value::Array(after.into()));
    Ok(event_output(map))
}

// ---------------------------------------------------------------------------------------------
// trace
// ---------------------------------------------------------------------------------------------

fn trace(
    connection: &Connection,
    flock_db_path: Option<&Path>,
    request: &SessionGraphQuery,
) -> QResult<Value> {
    let id = resolve_session_id(
        connection,
        request.session_id.as_deref().unwrap_or(""),
        SessionReference::Read,
    )?;
    match request.seq {
        Some(seq) => trace_event(connection, flock_db_path, &id, seq),
        None => trace_session_chain(connection, &id, request.depth),
    }
}

fn trace_event(
    connection: &Connection,
    flock_db_path: Option<&Path>,
    id: &str,
    seq: i64,
) -> QResult<Value> {
    let summary = read_session_row(connection, id)?;
    let mut fold = SurfaceFold::default();
    let mut target = None;
    read_raw_log_bounded(
        connection,
        flock_db_path,
        id,
        crate::DEFAULT_MAX_FILE_BYTES,
        |event| {
            fold.observe(event.seq, event.record.get("surfaceOp"));
            if target.is_none() && event.seq == seq {
                target = Some(event);
            }
        },
    )?;
    let Some(event) = target else {
        return Err(not_found(format!(
            "session \"{id}\" has no event at seq {seq}"
        )));
    };
    let mut replaced_by: Vec<Value> = Vec::new();
    let mut seen: HashSet<i64> = HashSet::from([seq]);
    let mut next = fold.replaced_by.get(&seq).copied();
    while let Some(value) = next {
        if !seen.insert(value) {
            break;
        }
        replaced_by.push(json!(value));
        next = fold.replaced_by.get(&value).copied();
    }
    let shadowed: Vec<Value> = fold
        .shadowed
        .get(&seq)
        .map(|seqs| seqs.iter().map(|value| json!(value)).collect())
        .unwrap_or_default();
    let sources = event
        .record
        .get("sourceEventSeqs")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|v| number_field_val(Some(v)))
        .map(Value::from)
        .collect();

    let mut map = Map::new();
    map.insert("operation".to_owned(), json!("trace"));
    map.insert("kind".to_owned(), json!("event"));
    map.insert("session".to_owned(), session_summary_json(&summary));
    map.insert("event".to_owned(), raw_event_summary_json(&event));
    map.insert("replacedBy".to_owned(), Value::Array(replaced_by));
    map.insert("shadowedSeqs".to_owned(), Value::Array(shadowed));
    map.insert("sourceEventSeqs".to_owned(), Value::Array(sources));
    Ok(event_output(map))
}

fn trace_session_chain(
    connection: &Connection,
    id: &str,
    requested_depth: Option<usize>,
) -> QResult<Value> {
    let target = read_session_row(connection, id)?;
    let depth = match requested_depth {
        None => MAX_LINEAGE_DEPTH,
        Some(value) => value.min(MAX_LINEAGE_DEPTH),
    };

    let ancestor_rows = lineage_rows(
        connection,
        &format!(
            "WITH RECURSIVE ancestry(id, parent_session, depth) AS (
               SELECT id, parent_session, 0 FROM session WHERE id = ?1
               UNION ALL
               SELECT s.id, s.parent_session, a.depth + 1
                 FROM session s JOIN ancestry a ON s.id = a.parent_session
                WHERE a.depth < ?2
             )
             SELECT {SESSION_COLUMNS_S}, a.depth AS depth
               FROM session s JOIN ancestry a ON a.id = s.id
              WHERE a.depth > 0
              ORDER BY a.depth ASC"
        ),
        params![id, as_sql_int(MAX_LINEAGE_DEPTH)],
    )?;
    let mut ancestors: Vec<SessionRow> = Vec::new();
    let mut seen_ancestors: HashSet<String> = HashSet::new();
    let mut ancestors_complete = true;
    for (row, _) in ancestor_rows {
        if !seen_ancestors.insert(row.id.clone()) {
            ancestors_complete = false;
            break;
        }
        ancestors.push(row);
    }
    if optional_text(&target.parent_session).is_some() {
        ancestors_complete = match ancestors.last() {
            Some(nearest) => optional_text(&nearest.parent_session).is_none(),
            None => false,
        };
    }

    let descendant_rows = lineage_rows(
        connection,
        &format!(
            "WITH RECURSIVE lineage(id, depth) AS (
               SELECT id, 0 FROM session WHERE id = ?1
               UNION ALL
               SELECT s.id, l.depth + 1
                 FROM session s JOIN lineage l ON s.parent_session = l.id
                WHERE l.depth < ?2
             )
             SELECT {SESSION_COLUMNS_S}, l.depth AS depth
               FROM session s JOIN lineage l ON l.id = s.id
              WHERE l.depth > 0
              ORDER BY l.depth ASC, s.created_at ASC, s.id ASC"
        ),
        params![id, as_sql_int(depth)],
    )?;

    let mut nodes: Vec<SessionRow> = Vec::new();
    let mut child_indices: Vec<Vec<usize>> = Vec::new();
    let mut node_index: HashMap<String, usize> = HashMap::new();
    let mut roots: Vec<usize> = Vec::new();
    let mut seen_descendants: HashSet<String> = HashSet::from([id.to_owned()]);
    let mut deepest = 0usize;
    let mut descendants_complete = true;
    for (row, row_depth) in descendant_rows {
        if !seen_descendants.insert(row.id.clone()) {
            descendants_complete = false;
            continue;
        }
        let index = nodes.len();
        node_index.insert(row.id.clone(), index);
        let parent = row
            .parent_session
            .as_deref()
            .and_then(|parent_id| node_index.get(parent_id).copied());
        match parent {
            Some(parent_index) => child_indices[parent_index].push(index),
            None => roots.push(index),
        }
        nodes.push(row);
        child_indices.push(Vec::new());
        deepest = deepest.max(row_depth.max(0) as usize);
    }

    let frontier: Vec<String> = if depth == 0 {
        vec![id.to_owned()]
    } else if deepest >= depth {
        node_index.keys().cloned().collect()
    } else {
        Vec::new()
    };
    if !frontier.is_empty() {
        let placeholders = vec!["?"; frontier.len()].join(", ");
        let values: Vec<SqlValue> = frontier
            .iter()
            .map(|value| SqlValue::Text(value.clone()))
            .collect();
        let below = count(
            connection,
            &format!("SELECT count(*) FROM session WHERE parent_session IN ({placeholders})"),
            params_from_iter(values.iter()),
        )?;
        if below > 0 {
            descendants_complete = false;
        }
    }

    let descendants: Vec<Value> = roots
        .iter()
        .map(|&index| trace_node_json(&nodes, &child_indices, index))
        .collect();

    let mut map = Map::new();
    map.insert("operation".to_owned(), json!("trace"));
    map.insert("kind".to_owned(), json!("session"));
    map.insert("target".to_owned(), session_summary_json(&target));
    map.insert(
        "ancestors".to_owned(),
        Value::Array(ancestors.iter().map(session_summary_json).collect()),
    );
    map.insert("descendants".to_owned(), Value::Array(descendants));
    map.insert(
        "complete".to_owned(),
        json!(ancestors_complete && descendants_complete),
    );
    Ok(Value::Object(map))
}

fn lineage_rows<P>(
    connection: &Connection,
    sql: &str,
    parameters: P,
) -> QResult<Vec<(SessionRow, i64)>>
where
    P: rusqlite::Params,
{
    let mut statement = connection
        .prepare(sql)
        .map_err(|error| corrupt(format!("trace: {error}")))?;
    let rows = statement
        .query_map(parameters, |row| {
            Ok((session_row_at(row, 0)?, row.get::<_, i64>(11)?))
        })
        .map_err(|error| corrupt(format!("trace: {error}")))?;
    let mut out = Vec::new();
    for row in rows {
        out.push(row.map_err(|error| corrupt(format!("trace: {error}")))?);
    }
    Ok(out)
}

fn trace_node_json(nodes: &[SessionRow], children: &[Vec<usize>], index: usize) -> Value {
    let mut map = Map::new();
    map.insert("session".to_owned(), session_summary_json(&nodes[index]));
    let descendants: Vec<Value> = children[index]
        .iter()
        .map(|&child| trace_node_json(nodes, children, child))
        .collect();
    map.insert("descendants".to_owned(), Value::Array(descendants));
    Value::Object(map)
}

// ---------------------------------------------------------------------------------------------
// timeline / workspaces / status / touched
// ---------------------------------------------------------------------------------------------

fn timeline(connection: &Connection, request: &SessionGraphQuery) -> QResult<Value> {
    let limit = request.limit.unwrap_or(DEFAULT_PAGE_LIMIT);
    if limit == 0 {
        return Ok(envelope(vec![
            ("operation", json!("timeline")),
            ("sessions", json!([])),
            ("truncated", json!(false)),
        ]));
    }
    let mut filters: Vec<String> = Vec::new();
    let mut values: Vec<SqlValue> = Vec::new();
    if let Some((clause, value)) = workspace_clause("s.workspace", request.workspace.as_deref()) {
        filters.push(clause);
        values.push(SqlValue::Text(value));
    }
    if let Some(source) = request
        .source
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        filters.push("s.source = ?".to_owned());
        values.push(SqlValue::Text(source.to_owned()));
    }
    if let Some(since) = request.since {
        filters.push("s.last_at >= ?".to_owned());
        values.push(SqlValue::Integer(since));
    }
    if let Some(until) = request.until {
        filters.push("s.created_at <= ?".to_owned());
        values.push(SqlValue::Integer(until));
    }
    let where_clause = if filters.is_empty() {
        String::new()
    } else {
        format!("WHERE {}", filters.join(" AND "))
    };
    values.push(SqlValue::Integer(as_sql_int(limit.saturating_add(1))));
    values.push(SqlValue::Integer(as_sql_int(request.offset.unwrap_or(0))));
    let sql = format!(
        "SELECT {SESSION_COLUMNS_S} FROM session s {where_clause}
          ORDER BY s.last_at DESC, s.id ASC LIMIT ? OFFSET ?"
    );
    let rows = session_rows(connection, &sql, params_from_iter(values.iter()))?;
    let truncated = rows.len() > limit;
    let sessions: Vec<Value> = rows
        .into_iter()
        .take(limit)
        .map(|row| session_summary_json(&row))
        .collect();
    Ok(envelope(vec![
        ("operation", json!("timeline")),
        ("sessions", Value::Array(sessions)),
        ("truncated", json!(truncated)),
    ]))
}

fn normalize_workspace_key(path: &str) -> String {
    let t = path.trim().replace('\\', "/");
    let t = t.trim_end_matches('/');
    if t.is_empty() {
        "/".to_owned()
    } else if cfg!(windows) {
        t.to_ascii_lowercase()
    } else {
        t.to_owned()
    }
}

fn is_internal_scratch_workspace(path: &str) -> bool {
    let norm = path.trim().replace('\\', "/");
    let trimmed = norm.trim_end_matches('/');
    if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("antigravity") {
        return true;
    }
    let lower = trimmed.to_ascii_lowercase();
    (lower.contains("/.gemini/antigravity/brain/")
        || lower.contains("/.gemini/antigravity-cli/brain/")
        || lower.contains("/.gemini/antigravity-ide/brain/"))
        && lower.ends_with("/scratch")
}

fn workspaces(connection: &Connection, request: &SessionGraphQuery) -> QResult<Value> {
    let source_filter = request
        .source
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_ascii_lowercase);
    let workspace_filter = request
        .workspace
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_ascii_lowercase);

    #[derive(Default)]
    struct WsAgg {
        workspace: String,
        name: Option<String>,
        sources: BTreeSet<String>,
        sessions: i64,
        entries: i64,
        first_at: i64,
        last_at: i64,
        registered: bool,
    }

    let mut merged: HashMap<String, WsAgg> = HashMap::new();

    // 1. Aggregate from `session` table.
    let session_sql = if source_filter.is_some() {
        "SELECT workspace, source, count(*) AS sessions, COALESCE(sum(entries), 0) AS entries,
                min(created_at) AS first_at, max(last_at) AS last_at
           FROM session
          WHERE lower(source) = ?1
          GROUP BY workspace, source"
    } else {
        "SELECT workspace, source, count(*) AS sessions, COALESCE(sum(entries), 0) AS entries,
                min(created_at) AS first_at, max(last_at) AS last_at
           FROM session
          GROUP BY workspace, source"
    };
    let mut statement = connection
        .prepare(session_sql)
        .map_err(|error| corrupt(format!("workspaces(session): {error}")))?;
    let collect_row = |row: &rusqlite::Row<'_>| {
        Ok((
            row.get::<_, String>(0)?,
            row.get::<_, String>(1)?,
            row.get::<_, i64>(2)?,
            row.get::<_, i64>(3)?,
            row.get::<_, i64>(4)?,
            row.get::<_, i64>(5)?,
        ))
    };
    let rows = if let Some(ref src) = source_filter {
        statement.query_map(params![src], collect_row)
    } else {
        statement.query_map([], collect_row)
    }
    .map_err(|error| corrupt(format!("workspaces(session): {error}")))?;

    for row in rows {
        let (workspace, source, sessions, entries, first_at, last_at) =
            row.map_err(|error| corrupt(format!("workspaces(session): {error}")))?;
        let trimmed = workspace.trim();
        if trimmed.is_empty() {
            continue;
        }
        if workspace_filter.is_none() && is_internal_scratch_workspace(trimmed) {
            continue;
        }
        if let Some(ref wf) = workspace_filter
            && !trimmed.replace('\\', "/").to_ascii_lowercase().contains(wf)
        {
            continue;
        }
        let key = normalize_workspace_key(trimmed);
        let entry = merged.entry(key).or_insert_with(|| WsAgg {
            workspace: trimmed.to_owned(),
            ..WsAgg::default()
        });
        entry.sources.insert(source);
        entry.sessions += sessions;
        entry.entries += entries;
        if first_at > 0 && (entry.first_at == 0 || first_at < entry.first_at) {
            entry.first_at = first_at;
        }
        if last_at > entry.last_at {
            entry.last_at = last_at;
        }
    }

    // 2. Merge registered IDE/harness workspaces from `workspace_registry` (if present).
    let has_ws_registry: bool = connection
        .query_row(
            "SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'workspace_registry' LIMIT 1",
            [],
            |_| Ok(true),
        )
        .optional()
        .unwrap_or(None)
        .unwrap_or(false);

    if has_ws_registry {
        let reg_sql = if source_filter.is_some() {
            "SELECT workspace, source, name, updated_at FROM workspace_registry WHERE lower(source) = ?1"
        } else {
            "SELECT workspace, source, name, updated_at FROM workspace_registry"
        };
        let mut reg_stmt = connection
            .prepare(reg_sql)
            .map_err(|error| corrupt(format!("workspaces(registry): {error}")))?;
        let collect_reg = |row: &rusqlite::Row<'_>| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, Option<String>>(2)?,
                row.get::<_, i64>(3)?,
            ))
        };
        let reg_rows = if let Some(ref src) = source_filter {
            reg_stmt.query_map(params![src], collect_reg)
        } else {
            reg_stmt.query_map([], collect_reg)
        }
        .map_err(|error| corrupt(format!("workspaces(registry): {error}")))?;

        for row in reg_rows {
            let (workspace, source, name, updated_at) =
                row.map_err(|error| corrupt(format!("workspaces(registry): {error}")))?;
            let trimmed = workspace.trim();
            if trimmed.is_empty() {
                continue;
            }
            if workspace_filter.is_none() && is_internal_scratch_workspace(trimmed) {
                continue;
            }
            if let Some(ref wf) = workspace_filter {
                let ws_hit = trimmed.replace('\\', "/").to_ascii_lowercase().contains(wf);
                let name_hit = name
                    .as_deref()
                    .is_some_and(|n| n.to_ascii_lowercase().contains(wf));
                if !ws_hit && !name_hit {
                    continue;
                }
            }
            let key = normalize_workspace_key(trimmed);
            let entry = merged.entry(key).or_insert_with(|| WsAgg {
                workspace: trimmed.to_owned(),
                ..WsAgg::default()
            });
            entry.registered = true;
            entry.sources.insert(source);
            if entry.name.is_none()
                && let Some(n) = name.map(|s| s.trim().to_owned()).filter(|s| !s.is_empty())
            {
                entry.name = Some(n);
            }
            if updated_at > entry.last_at {
                entry.last_at = updated_at;
            }
        }
    }

    let mut all: Vec<WsAgg> = merged.into_values().collect();
    all.sort_by(|a, b| {
        b.last_at
            .cmp(&a.last_at)
            .then_with(|| b.registered.cmp(&a.registered))
            .then_with(|| a.workspace.cmp(&b.workspace))
    });

    let total = all.len() as i64;
    let limit = request.limit.unwrap_or(DEFAULT_PAGE_LIMIT);
    let offset = request.offset.unwrap_or(0);
    let stats: Vec<Value> = if limit == 0 {
        Vec::new()
    } else {
        all.into_iter()
            .skip(offset)
            .take(limit)
            .map(|agg| {
                let mut fields = vec![
                    ("workspace", json!(agg.workspace)),
                    (
                        "sources",
                        json!(agg.sources.into_iter().collect::<Vec<_>>()),
                    ),
                    ("sessions", json!(agg.sessions)),
                    ("entries", json!(agg.entries)),
                    ("firstAt", json!(agg.first_at)),
                    ("lastAt", json!(agg.last_at)),
                    ("registered", json!(agg.registered)),
                ];
                if let Some(name) = agg.name {
                    fields.push(("name", json!(name)));
                }
                envelope(fields)
            })
            .collect()
    };

    Ok(envelope(vec![
        ("operation", json!("workspaces")),
        ("workspaces", Value::Array(stats)),
        ("total", json!(total)),
    ]))
}

fn status(index_path: &Path) -> QResult<Value> {
    let unindexed = |bytes: u64| {
        envelope(vec![
            ("operation", json!("status")),
            ("indexed", json!(false)),
            ("indexPath", json!(index_path.to_string_lossy())),
            ("sessions", json!(0)),
            ("liveSessions", json!(0)),
            ("entries", json!(0)),
            ("digests", json!(0)),
            ("workspaces", json!(0)),
            ("bytes", json!(bytes)),
            ("bySource", json!([])),
        ])
    };
    let bytes = match crate::scan::source_file_metadata(index_path, 0) {
        Ok(metadata) => metadata.len(),
        Err(_) => return Ok(unindexed(0)),
    };
    let (connection, schema_version) = write::open_existing(index_path)?;
    if schema_version == write::REBUILD_ONLY_SCHEMA_VERSION {
        let mut status = unindexed(bytes);
        status["schemaVersion"] = json!(schema_version);
        status["needsRebuild"] = json!(true);
        return Ok(status);
    }
    let connection = readable_index(index_path, connection, schema_version)?;
    let sessions = count(&connection, "SELECT count(*) FROM session", [])?;
    let live_sessions = count(
        &connection,
        "SELECT count(*) FROM session WHERE source_path LIKE ?1",
        params![format!("{}%", write::LIVE_SOURCE_PREFIX)],
    )?;
    let entries = count(&connection, "SELECT count(*) FROM entry", [])?;
    let has_digest_table: bool = connection
        .query_row(
            "SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'session_digest' LIMIT 1",
            [],
            |_| Ok(true),
        )
        .optional()
        .map_err(|error| corrupt(format!("status: {error}")))?
        .unwrap_or(false);
    let digests = if has_digest_table {
        count(&connection, "SELECT count(*) FROM session_digest", [])?
    } else {
        0
    };
    let workspaces = count(
        &connection,
        "SELECT count(DISTINCT workspace) FROM session",
        [],
    )?;
    let indexed_at: Option<String> = connection
        .query_row(
            "SELECT value FROM meta WHERE key = ?1",
            params![write::META_INDEXED_AT],
            |row| row.get(0),
        )
        .optional()
        .map_err(|error| corrupt(format!("status: {error}")))?;
    let indexed_at_num = indexed_at.and_then(|value| value.parse::<i64>().ok());

    let mut digest_counts: HashMap<String, i64> = HashMap::new();
    if has_digest_table {
        let mut d_stmt = connection
            .prepare("SELECT source, COUNT(*) FROM session_digest GROUP BY source")
            .map_err(|error| corrupt(format!("status digests by source: {error}")))?;
        let d_rows = d_stmt
            .query_map([], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?))
            })
            .map_err(|error| corrupt(format!("status digests by source: {error}")))?;
        for row in d_rows {
            let (source, cnt) =
                row.map_err(|error| corrupt(format!("status digests by source: {error}")))?;
            digest_counts.insert(source, cnt);
        }
    }

    let mut by_source: Vec<Value> = Vec::new();
    {
        let mut s_stmt = connection
            .prepare(
                "SELECT source, COUNT(*), COALESCE(SUM(entries), 0)
                   FROM session
                  GROUP BY source
                  ORDER BY COUNT(*) DESC, source ASC",
            )
            .map_err(|error| corrupt(format!("status by source: {error}")))?;
        let s_rows = s_stmt
            .query_map([], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, i64>(1)?,
                    row.get::<_, i64>(2)?,
                ))
            })
            .map_err(|error| corrupt(format!("status by source: {error}")))?;
        for row in s_rows {
            let (source, sess_cnt, entry_cnt) =
                row.map_err(|error| corrupt(format!("status by source: {error}")))?;
            let digest_cnt = digest_counts.get(&source).copied().unwrap_or(0);
            by_source.push(json!({
                "source": source,
                "sessions": sess_cnt,
                "entries": entry_cnt,
                "digests": digest_cnt,
            }));
        }
    }

    let mut map = Map::new();
    map.insert("operation".to_owned(), json!("status"));
    map.insert("indexed".to_owned(), json!(true));
    map.insert("indexPath".to_owned(), json!(index_path.to_string_lossy()));
    map.insert("schemaVersion".to_owned(), json!(schema_version));
    map.insert("sessions".to_owned(), json!(sessions));
    map.insert("liveSessions".to_owned(), json!(live_sessions));
    map.insert("entries".to_owned(), json!(entries));
    map.insert("digests".to_owned(), json!(digests));
    map.insert("workspaces".to_owned(), json!(workspaces));
    if let Some(indexed_at) = indexed_at_num {
        map.insert("indexedAt".to_owned(), json!(indexed_at));
    }
    map.insert("bytes".to_owned(), json!(bytes));
    map.insert("bySource".to_owned(), Value::Array(by_source));
    Ok(Value::Object(map))
}

struct TouchedAgg {
    count: usize,
    last_at: i64,
    session_ids: BTreeSet<String>,
    tools: BTreeSet<String>,
}

/// Extract files/paths touched by indexed tool calls across matching sessions.
///
/// On Schema v6+ databases, reads from the materialized `session_file` table directly instead of
/// scanning all `entry` rows. Falls back to `entry WHERE kind='tool'` on v4/v5 read-only indexes.
fn touched(connection: &Connection, request: &SessionGraphQuery) -> QResult<Value> {
    let path_filter = request
        .query
        .as_deref()
        .or(request.file.as_deref())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| s.replace('\\', "/").to_ascii_lowercase());

    let resolved_session_id = match request.session_id.as_deref() {
        Some(sid) => Some(resolve_session_id(
            connection,
            sid,
            SessionReference::SearchFilter,
        )?),
        None => None,
    };

    let mut agg: HashMap<String, TouchedAgg> = HashMap::new();
    let use_materialized = table_exists(connection, "session_file")?;
    if use_materialized {
        let mut filters: Vec<String> = Vec::new();
        let mut values: Vec<SqlValue> = Vec::new();
        if let Some(ref sid) = resolved_session_id {
            filters.push("sf.session_id = ?".to_owned());
            values.push(SqlValue::Text(sid.clone()));
        }
        if let Some((clause, val)) = workspace_clause("sf.workspace", request.workspace.as_deref())
        {
            filters.push(clause);
            values.push(SqlValue::Text(val));
        }
        if let Some(source) = request
            .source
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            filters.push("sf.source = ?".to_owned());
            values.push(SqlValue::Text(source.to_owned()));
        }
        if let Some(since) = request.since {
            filters.push("sf.last_at >= ?".to_owned());
            values.push(SqlValue::Integer(since));
        }
        if let Some(until) = request.until {
            filters.push("sf.last_at <= ?".to_owned());
            values.push(SqlValue::Integer(until));
        }
        let where_sql = if filters.is_empty() {
            String::new()
        } else {
            format!("WHERE {}", filters.join(" AND "))
        };
        let sql = format!(
            "SELECT sf.path, sf.session_id, sf.tool_name, sf.count, sf.last_at
               FROM session_file sf
               {where_sql}"
        );
        let mut statement = connection
            .prepare(&sql)
            .map_err(|error| corrupt(format!("touched(session_file): {error}")))?;
        let rows = statement
            .query_map(params_from_iter(values.iter()), |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, i64>(3)?,
                    row.get::<_, i64>(4)?,
                ))
            })
            .map_err(|error| corrupt(format!("touched(session_file): {error}")))?;
        for row in rows {
            let (path, session_id, tool_name, count, last_at) =
                row.map_err(|error| corrupt(format!("touched(session_file): {error}")))?;
            if is_virtual_device_path(&path) {
                continue;
            }
            if let Some(ref filter) = path_filter
                && !path
                    .replace('\\', "/")
                    .to_ascii_lowercase()
                    .contains(filter)
            {
                continue;
            }
            let entry = agg.entry(path).or_insert_with(|| TouchedAgg {
                count: 0,
                last_at,
                session_ids: BTreeSet::new(),
                tools: BTreeSet::new(),
            });
            entry.count = entry.count.saturating_add(count.max(0) as usize);
            if last_at > entry.last_at {
                entry.last_at = last_at;
            }
            entry.session_ids.insert(session_id);
            if !tool_name.is_empty() {
                entry.tools.insert(tool_name);
            }
        }
    } else {
        let mut filters: Vec<String> = vec!["e.kind = 'tool'".to_owned()];
        let mut values: Vec<SqlValue> = Vec::new();
        if let Some(ref sid) = resolved_session_id {
            filters.push("e.session_id = ?".to_owned());
            values.push(SqlValue::Text(sid.clone()));
        }
        if let Some((clause, val)) = workspace_clause("s.workspace", request.workspace.as_deref()) {
            filters.push(clause);
            values.push(SqlValue::Text(val));
        }
        if let Some(source) = request
            .source
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            filters.push("s.source = ?".to_owned());
            values.push(SqlValue::Text(source.to_owned()));
        }
        if let Some(since) = request.since {
            filters.push("e.time >= ?".to_owned());
            values.push(SqlValue::Integer(since));
        }
        if let Some(until) = request.until {
            filters.push("e.time <= ?".to_owned());
            values.push(SqlValue::Integer(until));
        }

        let sql = format!(
            "SELECT e.session_id, e.time, e.text
               FROM entry e
               JOIN session s ON s.id = e.session_id
              WHERE {}",
            filters.join(" AND ")
        );
        let mut statement = connection
            .prepare(&sql)
            .map_err(|error| corrupt(format!("touched: {error}")))?;
        let rows = statement
            .query_map(params_from_iter(values.iter()), |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, i64>(1)?,
                    row.get::<_, String>(2)?,
                ))
            })
            .map_err(|error| corrupt(format!("touched: {error}")))?;

        for row in rows {
            let (session_id, time, text) =
                row.map_err(|error| corrupt(format!("touched: {error}")))?;
            let (tool_name, paths) = extract_touched_paths(&text);
            for path in paths {
                if is_virtual_device_path(&path) {
                    continue;
                }
                if let Some(ref filter) = path_filter
                    && !path
                        .replace('\\', "/")
                        .to_ascii_lowercase()
                        .contains(filter)
                {
                    continue;
                }
                let entry = agg.entry(path).or_insert_with(|| TouchedAgg {
                    count: 0,
                    last_at: time,
                    session_ids: BTreeSet::new(),
                    tools: BTreeSet::new(),
                });
                entry.count += 1;
                if time > entry.last_at {
                    entry.last_at = time;
                }
                entry.session_ids.insert(session_id.clone());
                if !tool_name.is_empty() {
                    entry.tools.insert(tool_name.clone());
                }
            }
        }
    }

    let mut sorted: Vec<(String, TouchedAgg)> = agg.into_iter().collect();
    sorted.sort_by(|(pa, a), (pb, b)| {
        b.last_at
            .cmp(&a.last_at)
            .then_with(|| b.count.cmp(&a.count))
            .then_with(|| pa.cmp(pb))
    });

    let total = sorted.len();
    let limit = request.limit.unwrap_or(DEFAULT_DETAIL_LIMIT);
    let offset = request.offset.unwrap_or(0);
    let files: Vec<Value> = if limit == 0 {
        Vec::new()
    } else {
        sorted
            .into_iter()
            .skip(offset)
            .take(limit)
            .map(|(path, info)| {
                let sids: Vec<String> = info.session_ids.into_iter().collect();
                let tools: Vec<String> = info.tools.into_iter().collect();
                envelope(vec![
                    ("path", json!(path)),
                    ("count", json!(info.count)),
                    ("lastAt", json!(info.last_at)),
                    ("sessionIds", json!(sids)),
                    ("tools", json!(tools)),
                ])
            })
            .collect()
    };
    let truncated = total > offset.saturating_add(files.len());
    Ok(envelope(vec![
        ("operation", json!("touched")),
        ("files", Value::Array(files)),
        ("total", json!(total)),
        ("truncated", json!(truncated)),
    ]))
}

// ---------------------------------------------------------------------------------------------
// Session resolution & helpers
// ---------------------------------------------------------------------------------------------

#[derive(Clone, Copy)]
enum SessionReference {
    Read,
    SearchFilter,
}

fn resolve_session_id(
    connection: &Connection,
    wanted: &str,
    policy: SessionReference,
) -> QResult<String> {
    let reference = wanted.trim();
    if reference.is_empty() {
        return Err(match policy {
            SessionReference::Read => not_found("a session id must be a non-empty string"),
            SessionReference::SearchFilter => {
                invalid("a session id filter must be a non-empty string")
            }
        });
    }
    let exact: Option<String> = connection
        .query_row(
            "SELECT id FROM session WHERE id = ?1",
            params![reference],
            |row| row.get(0),
        )
        .optional()
        .map_err(|error| corrupt(format!("resolve session: {error}")))?;
    if let Some(id) = exact {
        return Ok(id);
    }
    let pattern = format!("{}%", escape_like(reference));
    let mut statement = connection
        .prepare(
            "SELECT id FROM session WHERE id LIKE ?1 ESCAPE '\\'
              ORDER BY last_at DESC, id ASC LIMIT 8",
        )
        .map_err(|error| corrupt(format!("resolve session: {error}")))?;
    let rows = statement
        .query_map(params![pattern], |row| row.get::<_, String>(0))
        .map_err(|error| corrupt(format!("resolve session: {error}")))?;
    let mut candidates: Vec<String> = Vec::new();
    for row in rows {
        candidates.push(row.map_err(|error| corrupt(format!("resolve session: {error}")))?);
    }
    match candidates.len() {
        0 => Err(not_found(format!(
            "no indexed session matches \"{reference}\""
        ))),
        1 => Ok(candidates.remove(0)),
        _ => {
            let listing = candidates.join(", ");
            Err(match policy {
                SessionReference::Read => not_found(format!(
                    "session prefix \"{reference}\" is ambiguous; it matches several sessions: {listing}"
                )),
                SessionReference::SearchFilter => invalid(format!(
                    "session id filter \"{reference}\" is ambiguous; it matches several sessions: {listing}"
                )),
            })
        }
    }
}

fn escape_like(value: &str) -> String {
    value
        .replace('\\', "\\\\")
        .replace('%', "\\%")
        .replace('_', "\\_")
}

fn workspace_clause(column: &str, workspace: Option<&str>) -> Option<(String, String)> {
    let workspace = workspace?;
    if workspace.is_empty() {
        return None;
    }
    if workspace.ends_with('/') || workspace.ends_with('\\') {
        Some((
            format!("{column} LIKE ? ESCAPE '\\'"),
            format!("{}%", escape_like(workspace)),
        ))
    } else {
        Some((format!("{column} = ?"), workspace.to_owned()))
    }
}

struct SessionRow {
    id: String,
    source: String,
    workspace: String,
    title: Option<String>,
    created_at: i64,
    last_at: i64,
    parent_session: Option<String>,
    origin: Option<String>,
    agent_preset: Option<String>,
    turns: i64,
    entries: i64,
}

fn session_row_at(row: &rusqlite::Row<'_>, base: usize) -> rusqlite::Result<SessionRow> {
    Ok(SessionRow {
        id: row.get(base)?,
        source: row.get(base + 1)?,
        workspace: row.get(base + 2)?,
        title: row.get(base + 3)?,
        created_at: row.get(base + 4)?,
        last_at: row.get(base + 5)?,
        parent_session: row.get(base + 6)?,
        origin: row.get(base + 7)?,
        agent_preset: row.get(base + 8)?,
        turns: row.get(base + 9)?,
        entries: row.get(base + 10)?,
    })
}

fn read_session_row(connection: &Connection, id: &str) -> QResult<SessionRow> {
    connection
        .query_row(
            &format!("SELECT {SESSION_COLUMNS} FROM session WHERE id = ?1"),
            params![id],
            |row| session_row_at(row, 0),
        )
        .optional()
        .map_err(|error| corrupt(format!("read session: {error}")))?
        .ok_or_else(|| not_found(format!("no indexed session matches \"{id}\"")))
}

fn session_rows<P>(connection: &Connection, sql: &str, parameters: P) -> QResult<Vec<SessionRow>>
where
    P: rusqlite::Params,
{
    let mut statement = connection
        .prepare(sql)
        .map_err(|error| corrupt(format!("session query: {error}")))?;
    let rows = statement
        .query_map(parameters, |row| session_row_at(row, 0))
        .map_err(|error| corrupt(format!("session query: {error}")))?;
    let mut out = Vec::new();
    for row in rows {
        out.push(row.map_err(|error| corrupt(format!("session query: {error}")))?);
    }
    Ok(out)
}

fn session_summary_json(row: &SessionRow) -> Value {
    let mut map = Map::new();
    map.insert(
        "sessionId".to_owned(),
        json!(redact::redact_text(&row.id).into_owned()),
    );
    map.insert(
        "source".to_owned(),
        json!(redact::redact_text(&row.source).into_owned()),
    );
    if let Some(title) = optional_text(&row.title) {
        map.insert(
            "title".to_owned(),
            json!(redact::redact_text(title).into_owned()),
        );
    }
    map.insert(
        "workspace".to_owned(),
        json!(redact::redact_text(&row.workspace).into_owned()),
    );
    map.insert("createdAt".to_owned(), json!(row.created_at));
    map.insert("lastAt".to_owned(), json!(row.last_at));
    map.insert("turns".to_owned(), json!(row.turns));
    map.insert("entries".to_owned(), json!(row.entries));
    if let Some(parent) = optional_text(&row.parent_session) {
        map.insert(
            "parentSession".to_owned(),
            json!(redact::redact_text(parent).into_owned()),
        );
    }
    if let Some(origin) = optional_text(&row.origin) {
        map.insert(
            "origin".to_owned(),
            json!(redact::redact_text(origin).into_owned()),
        );
    }
    if let Some(preset) = optional_text(&row.agent_preset) {
        map.insert(
            "agentPreset".to_owned(),
            json!(redact::redact_text(preset).into_owned()),
        );
    }
    Value::Object(map)
}

fn optional_text(value: &Option<String>) -> Option<&str> {
    match value.as_deref() {
        Some(text) if !text.is_empty() => Some(text),
        _ => None,
    }
}

fn validate_kind(kind: &str) -> QResult<()> {
    match kind {
        "user" | "assistant" | "tool" | "tool_result" | "title" | "session_link" => Ok(()),
        _ => Err(corrupt(format!(
            "an indexed entry has an unknown kind \"{kind}\""
        ))),
    }
}

// ---------------------------------------------------------------------------------------------
// Raw session logs (event / trace)
// ---------------------------------------------------------------------------------------------

struct RawEvent {
    seq: i64,
    time: i64,
    event_type: String,
    record: Value,
}

#[derive(Default)]
struct SurfaceFold {
    nodes: Vec<i64>,
    replaced_by: HashMap<i64, i64>,
    shadowed: HashMap<i64, Vec<i64>>,
}

const MAX_RAW_EVENT_LINE_BYTES: usize = 4 * 1024 * 1024;

fn read_raw_log_bounded(
    connection: &Connection,
    flock_db_path: Option<&Path>,
    id: &str,
    max_file_bytes: u64,
    mut visit: impl FnMut(RawEvent),
) -> QResult<()> {
    let row: Option<(String, String)> = connection
        .query_row(
            "SELECT source, source_path FROM session WHERE id = ?1",
            params![id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()
        .map_err(|error| corrupt(format!("read session source: {error}")))?;
    let Some((source_kind, source_path)) = row else {
        return Err(not_found(format!("no indexed session matches \"{id}\"")));
    };
    if source_path.starts_with(write::LIVE_SOURCE_PREFIX) {
        return Err(io_error(format!(
            "session \"{id}\" is still running: its log is not on disk yet"
        )));
    }
    if let Some(room_id) = source_path.strip_prefix(FLOCK_ROOM_SOURCE_PREFIX) {
        let db_path = flock_db_path.ok_or_else(|| {
            io_error(format!(
                "flock_db_path is not configured for flock room \"{room_id}\""
            ))
        })?;
        let raw_events = read_flock_room_raw_events(db_path, room_id).map_err(io_error)?;
        for (seq, time, event_type, record) in raw_events {
            visit(RawEvent {
                seq,
                time,
                event_type,
                record,
            });
        }
        return Ok(());
    }

    if matches!(source_kind.as_str(), "antigravity" | "dsh")
        && !crate::scan::source_log_is_file(&source_kind, Path::new(&source_path))
    {
        return Err(not_found("source log unavailable"));
    }
    read_jsonl_bounded(
        Path::new(&source_path),
        &source_kind,
        max_file_bytes,
        |line, record| {
            let seq = number_field(&record, "seq")
                .or_else(|| number_field(&record, "step_index"))
                .or_else(|| number_field(&record, "ordinal"))
                .unwrap_or(line);
            let event_type = string_field(&record, "type").unwrap_or("event").to_owned();
            let time = number_field(&record, "time")
                .or_else(|| string_field(&record, "created_at").and_then(parse_iso_millis))
                .or_else(|| string_field(&record, "timestamp").and_then(parse_iso_millis))
                .unwrap_or(0);
            visit(RawEvent {
                seq,
                time,
                event_type,
                record,
            });
        },
    )
}

fn raw_log_io(error: std::io::Error) -> SessionGraphError {
    io_error(format!("cannot read source log: {error}"))
}

fn raw_log_too_large(cap: u64) -> SessionGraphError {
    io_error(format!("source log exceeds maxFileBytes ({cap})"))
}

fn read_jsonl_bounded(
    path: &Path,
    source_kind: &str,
    max_file_bytes: u64,
    visit: impl FnMut(i64, Value),
) -> QResult<()> {
    let file = File::open(path).map_err(raw_log_io)?;
    if file.metadata().map_err(raw_log_io)?.len() > max_file_bytes {
        return Err(raw_log_too_large(max_file_bytes));
    }
    // Probe one byte past the limit in case the file grew after metadata().
    let mut input = file.take(max_file_bytes.saturating_add(1));
    if matches!(
        path.extension().and_then(|ext| ext.to_str()),
        Some("zst" | "zstd")
    ) {
        let mut compressed = Vec::new();
        input.read_to_end(&mut compressed).map_err(raw_log_io)?;
        if compressed.len() as u64 > max_file_bytes {
            return Err(raw_log_too_large(max_file_bytes));
        }
        let limit = max_file_bytes.min(DEFAULT_MAX_DECOMPRESSED_BYTES as u64) as usize;
        let raw = decompress_session_log_bounded(&compressed, limit)
            .map_err(|error| io_error(format!("cannot decompress source log: {error}")))?;
        drop(compressed);
        parse_raw_events_reader(Cursor::new(raw), source_kind, max_file_bytes, visit)
    } else {
        parse_raw_events_reader(BufReader::new(input), source_kind, max_file_bytes, visit)
    }
}

fn parse_raw_events_reader(
    mut reader: impl BufRead,
    source_kind: &str,
    max_file_bytes: u64,
    mut visit: impl FnMut(i64, Value),
) -> QResult<()> {
    let mut line = Vec::new();
    let mut line_number = 0;
    let mut remaining = max_file_bytes;
    let mut check_header = source_kind == "dsh";
    loop {
        line.clear();
        let probe = remaining
            .saturating_add(1)
            .min(MAX_RAW_EVENT_LINE_BYTES as u64 + 1);
        let n = reader
            .by_ref()
            .take(probe)
            .read_until(b'\n', &mut line)
            .map_err(raw_log_io)?;
        if n == 0 {
            return Ok(());
        }
        remaining = remaining
            .checked_sub(n as u64)
            .ok_or_else(|| raw_log_too_large(max_file_bytes))?;
        // Charge the delimiter to the file, but not to the record.
        let bytes = line.strip_suffix(b"\n").unwrap_or(&line);
        if bytes.len() > MAX_RAW_EVENT_LINE_BYTES {
            return Err(io_error(format!(
                "source log line exceeds {MAX_RAW_EVENT_LINE_BYTES} bytes"
            )));
        }
        line_number += 1;
        let text = String::from_utf8_lossy(bytes);
        let text = text.trim();
        if text.is_empty() {
            continue;
        }
        let first = std::mem::take(&mut check_header);
        let Some(record) = parse_record(text) else {
            continue;
        };
        if first && string_field(&record, "type") == Some("session") {
            continue;
        }
        visit(line_number, record);
    }
}

fn raw_event_json(mut event: RawEvent) -> Value {
    let mut result = raw_event_summary_json(&event);
    if let Some(data) = event.record.get_mut("data") {
        result["data"] = data.take();
    } else {
        result["record"] = event.record;
    }
    result
}

fn raw_event_summary_json(event: &RawEvent) -> Value {
    let mut map = Map::new();
    map.insert("seq".to_owned(), json!(event.seq));
    map.insert("time".to_owned(), json!(event.time));
    map.insert("type".to_owned(), json!(event.event_type));
    Value::Object(map)
}

impl SurfaceFold {
    fn observe(&mut self, seq: i64, op: Option<&Value>) {
        match op {
            Some(Value::String(op)) if op == "append" => self.nodes.push(seq),
            Some(Value::Object(marker))
                if marker.get("op").and_then(Value::as_str) == Some("replace") =>
            {
                let (Some(start_seq), Some(end_seq)) = (
                    number_field_val(marker.get("startSeq")),
                    number_field_val(marker.get("endSeq")),
                ) else {
                    return;
                };
                let (Some(start), Some(end)) = (
                    self.nodes.iter().position(|value| *value == start_seq),
                    self.nodes.iter().position(|value| *value == end_seq),
                ) else {
                    return;
                };
                if start > end {
                    return;
                }
                let removed: Vec<_> = self.nodes.splice(start..=end, [seq]).collect();
                for &old in &removed {
                    self.replaced_by.insert(old, seq);
                }
                self.shadowed.insert(seq, removed);
            }
            _ => {}
        }
    }
}

fn number_field_val(value: Option<&Value>) -> Option<i64> {
    let v = value?;
    v.as_i64()
        .or_else(|| v.as_f64().filter(|f| f.is_finite()).map(|f| f as i64))
}

// ---------------------------------------------------------------------------------------------
// Snippets
// ---------------------------------------------------------------------------------------------

#[derive(Debug, Clone, Copy)]
struct Span {
    start: usize,
    end: usize,
}

struct RenderedSnippet {
    snippet: String,
    clipped: bool,
}

fn merge_spans(spans: &mut Vec<Span>) -> Vec<Span> {
    spans.sort_by(|left, right| left.start.cmp(&right.start).then(left.end.cmp(&right.end)));
    let mut merged: Vec<Span> = Vec::new();
    for span in spans.drain(..) {
        match merged.last_mut() {
            Some(last) if span.start <= last.end => {
                if span.end > last.end {
                    last.end = span.end;
                }
            }
            _ => merged.push(span),
        }
    }
    merged
}

fn render_snippet(text: &str, terms: &[String], max_chars: usize) -> RenderedSnippet {
    let chars: Vec<char> = text.chars().collect();
    let normalized = HighlightText::new(chars.iter().copied());
    let anchor = normalized.anchor(terms);
    let (start, end) = select_char_window(&chars, anchor, max_chars.max(1));
    let excerpt = &chars[start..end];
    let mut spans = normalized.spans(terms, start, end);
    let merged = merge_spans(&mut spans);
    let mut snippet = String::new();
    let mut cursor = 0usize;
    for span in merged {
        snippet.extend(excerpt[cursor..span.start].iter());
        snippet.push('[');
        snippet.extend(excerpt[span.start..span.end].iter());
        snippet.push(']');
        cursor = span.end;
    }
    snippet.extend(excerpt[cursor..].iter());
    RenderedSnippet {
        snippet,
        clipped: start > 0 || end < chars.len(),
    }
}

// Map folded UTF-8 matches back to original scalar boundaries, including
// case expansions (ß -> ss) and combining marks that fold to zero bytes.
struct HighlightText {
    folded: String,
    ends: Vec<usize>,
}

impl HighlightText {
    fn new(chars: impl Iterator<Item = char>) -> Self {
        let mut folded = String::with_capacity(chars.size_hint().0);
        let mut ends = Vec::with_capacity(chars.size_hint().0);
        for c in chars {
            tokenize::append_normalized(&mut folded, c);
            ends.push(folded.len());
        }
        folded.make_ascii_lowercase();
        Self { folded, ends }
    }

    fn original_span(&self, offset: usize, len: usize) -> Span {
        let start = self.ends.partition_point(|&end| end <= offset);
        let end = self.ends.partition_point(|&end| end <= offset + len);
        // A match may finish inside a multi-letter expansion.
        let partial = end == 0 || self.ends[end - 1] < offset + len;
        Span {
            start,
            end: end + usize::from(partial),
        }
    }

    fn anchor(&self, terms: &[String]) -> Option<Span> {
        terms.iter().filter(|t| !t.is_empty()).find_map(|term| {
            self.folded
                .find(term)
                .map(|offset| self.original_span(offset, term.len()))
        })
    }

    fn spans(&self, terms: &[String], start: usize, end: usize) -> Vec<Span> {
        let offset = |pos: usize| if pos == 0 { 0 } else { self.ends[pos - 1] };
        let base = offset(start);
        let window = &self.folded[base..offset(end)];
        let mut spans = Vec::new();
        for term in terms.iter().filter(|term| !term.is_empty()) {
            for (at, _) in window.match_indices(term) {
                let span = self.original_span(base + at, term.len());
                spans.push(Span {
                    start: span.start - start,
                    end: span.end.min(end) - start,
                });
            }
        }
        spans
    }
}

// The limit is in UTF-16 units, but both ends are indices into Unicode
// scalars. Fill unused space on the left when the anchor is near the end.
fn select_char_window(chars: &[char], anchor: Option<Span>, cap: usize) -> (usize, usize) {
    let mut start = anchor.map_or(0, |s| s.start);
    let anchor_units = anchor.map_or(0, |s| {
        chars[s.start..s.end]
            .iter()
            .map(|c| c.len_utf16())
            .sum::<usize>()
    });
    let mut left = cap.saturating_sub(anchor_units) / 2;
    while start > 0 && chars[start - 1].len_utf16() <= left {
        start -= 1;
        left -= chars[start].len_utf16();
    }
    let mut remaining = cap;
    let mut end = start;
    while end < chars.len() && chars[end].len_utf16() <= remaining {
        remaining -= chars[end].len_utf16();
        end += 1;
    }
    while start > 0 && end > start && chars[start - 1].len_utf16() <= remaining {
        start -= 1;
        remaining -= chars[start].len_utf16();
    }
    (start, end)
}

fn max_snippet_chars(request: &SessionGraphQuery) -> usize {
    request
        .max_snippet_chars
        .map(|v| v.max(1))
        .unwrap_or(DEFAULT_MAX_SNIPPET_CHARS)
}

fn as_sql_int(value: usize) -> i64 {
    i64::try_from(value).unwrap_or(i64::MAX)
}

fn count<P: rusqlite::Params>(connection: &Connection, sql: &str, parameters: P) -> QResult<i64> {
    connection
        .query_row(sql, parameters, |row| row.get(0))
        .map_err(|error| corrupt(format!("count: {error}")))
}

fn envelope(entries: Vec<(&str, Value)>) -> Value {
    let mut map = Map::new();
    for (key, value) in entries {
        map.insert(key.to_owned(), value);
    }
    Value::Object(map)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn raw_log_caps_include_delimiters_and_decompressed_bytes() {
        let dir = tempfile::tempdir().unwrap();
        let log = dir.path().join("events.jsonl");
        let bytes = b"{\"seq\":7}\n";
        let cap = bytes.len() as u64;
        std::fs::write(&log, bytes).unwrap();
        let mut seen = Vec::new();
        read_jsonl_bounded(&log, "fixture", cap, |line, record| {
            seen.push((line, record["seq"].as_i64().unwrap()));
        })
        .unwrap();
        assert_eq!(seen, [(1, 7)]);
        assert!(
            matches!(read_jsonl_bounded(&log, "fixture", cap - 1, |_, _| {}),
            Err(SessionGraphError::Io(message)) if message.contains("maxFileBytes"))
        );
        // Simulate growth after the file metadata check.
        assert!(
            matches!(parse_raw_events_reader(Cursor::new(bytes), "fixture", cap - 1, |_, _| {}),
            Err(SessionGraphError::Io(message)) if message.contains("maxFileBytes"))
        );

        let log = dir.path().join("events.zst");
        let mut raw = vec![b' '; 1024];
        raw.extend(bytes);
        let compressed = zstd::stream::encode_all(&raw[..], 1).unwrap();
        std::fs::write(&log, compressed).unwrap();
        read_jsonl_bounded(&log, "fixture", raw.len() as u64, |_, _| {}).unwrap();
        assert!(
            matches!(read_jsonl_bounded(&log, "fixture", raw.len() as u64 - 1, |_, _| {}),
            Err(SessionGraphError::Io(message)) if message.contains("decompressed output exceeds"))
        );
    }

    #[test]
    fn workspace_clause_supports_windows_trailing_backslash() {
        let (sql, param) = workspace_clause("workspace", Some(r"C:\Users\dev_1\proj\")).unwrap();
        assert_eq!(sql, "workspace LIKE ? ESCAPE '\\'");
        assert_eq!(param, r"C:\\Users\\dev\_1\\proj\\%");

        let (exact_sql, exact_param) =
            workspace_clause("workspace", Some(r"C:\Users\dev\proj")).unwrap();
        assert_eq!(exact_sql, "workspace = ?");
        assert_eq!(exact_param, r"C:\Users\dev\proj");
    }

    #[test]
    fn allows_and_weights_tool_result_kind() {
        assert!(validate_kind("tool_result").is_ok());
        assert!(validate_kind("unknown_kind").is_err());
        assert!((kind_weight("tool_result") - 1.6).abs() < f64::EPSILON);
    }

    fn fixture(digests: bool) -> Connection {
        let db = Connection::open_in_memory().unwrap();
        for statement in write::SCHEMA_STATEMENTS {
            if digests || !statement.contains("digest") {
                db.execute_batch(statement).unwrap();
            }
        }
        db.execute_batch(
            "INSERT INTO session (id, source, workspace, title, created_at, last_at, turns, entries,
                                  source_path, source_mtime, source_size)
             VALUES ('s', 'dsh', '/ws/a', 'Project', 1, 20, 1, 2, '/s', 0, 0);"
        ).unwrap();
        if digests {
            db.execute_batch(
                "INSERT INTO meta VALUES ('embedder_model_id','example-2'),('embedder_dim','2');",
            )
            .unwrap();
        }
        db
    }

    fn add_entry(db: &Connection, id: i64, seq: i64, text: &str) {
        db.execute(
            "INSERT INTO entry(id, session_id, seq, time, turn, kind, text, raw_seq)
             VALUES (?1, 's', ?2, 10, 1, 'user', ?3, ?2 + 10)",
            params![id, seq, text],
        )
        .unwrap();
        db.execute(
            "INSERT INTO entry_fts(rowid,tokens) VALUES (?1,?2)",
            params![id, tokenize::joined(text)],
        )
        .unwrap();
    }

    fn add_digest(db: &Connection, id: i64, text: &str) {
        db.execute(
            "INSERT INTO session_digest(id, session_id, source, workspace, chunk_idx, title,
                start_seq, end_seq, start_time, end_time, intent, conclusion,
                digest_text, vec_blob, vec_norm)
             VALUES (?1,'s','dsh','/ws/a',?1,'Project',?1,?1,10,20,'Investigate','Done',?2,?3,1.0)",
            params![id, text, &[1u8, 0][..]],
        )
        .unwrap();
        db.execute(
            "INSERT INTO digest_fts(rowid,tokens) VALUES (?1,?2)",
            params![id, tokenize::joined(text)],
        )
        .unwrap();
    }

    struct TestEmbedder;
    impl LocalEmbedder for TestEmbedder {
        fn dim(&self) -> usize {
            2
        }
        fn model_id(&self) -> &'static str {
            "example-2"
        }
        fn embed(&self, text: &str) -> Vec<f32> {
            assert!(text.chars().count() <= 4096);
            match text {
                "badlength" => vec![1.0],
                "noquery" => panic!("incompatible index must not embed"),
                _ => vec![1.0, 0.0],
            }
        }
    }

    fn cards(db: &Connection, request: &SessionGraphQuery) -> Value {
        recall(db, Path::new(""), request, &TestEmbedder, None).unwrap()
    }

    fn lookup(query: &str) -> SessionGraphQuery {
        SessionGraphQuery {
            query: Some(query.into()),
            ..Default::default()
        }
    }

    #[test]
    fn legacy_bm25_matches_han_and_reports_query_and_card_limits() {
        let db = fixture(false);
        add_entry(&db, 1, 1, "v4 历史内容检索测试");
        let mut req = lookup("历史内容");
        let result = cards(&db, &req);
        assert_eq!(result["total"], 1);
        assert_eq!(result["degraded"], true);
        assert_eq!(result["cards"][0]["matchSignals"]["bm25Rank"], 1);
        assert!(result["cards"][0]["matchSignals"]["vecScore"].is_null());
        assert_eq!(result["candidateCapped"], false);
        req.max_snippet_chars = Some(3);
        let short = cards(&db, &req);
        assert_eq!(short["truncated"], true);
        assert!(
            short["cards"][0]["digest"]
                .as_str()
                .unwrap()
                .chars()
                .count()
                <= 3
        );
        let long = lookup(&format!("历史内容{}", "🚀".repeat(4100)));
        for result in [cards(&db, &long), search(&db, &long).unwrap()] {
            assert_eq!(result["query_truncated"], true);
            assert_eq!(result["queryTruncated"], true);
            assert_eq!(result["truncated"], true);
            assert_eq!(result["total"], 1);
        }
    }

    #[test]
    fn search_reports_real_overflow_and_positive_stable_scores() {
        let db = fixture(false);
        for id in 1..=SEARCH_CANDIDATE_LIMIT as i64 {
            add_entry(&db, id, id, "target");
        }
        let mut req = lookup("target");
        req.dedupe_by_session = Some(false);
        req.limit = Some(SEARCH_CANDIDATE_LIMIT);
        let exact = search(&db, &req).unwrap();
        assert_eq!(exact["candidate_capped"], false);
        assert_eq!(exact["truncated"], false);
        assert_eq!(exact["hits"][0]["seq"], 1);
        assert_eq!(exact["hits"][1]["seq"], 2);
        assert!(exact["hits"][0]["score"].as_f64().unwrap() > 0.0);
        add_entry(&db, 501, 501, "target");
        req.dedupe_by_session = Some(true);
        for result in [search(&db, &req).unwrap(), cards(&db, &req)] {
            assert_eq!(result["total"], 1);
            assert_eq!(result["candidateCapped"], true);
            assert_eq!(result["truncated"], true);
        }
    }

    #[test]
    fn long_identifier_fingerprints_match_only_the_correct_fts_row() {
        let db = fixture(false);
        let stem = "a".repeat(128);
        add_entry(&db, 1, 1, &format!("{stem}b"));
        add_entry(&db, 2, 2, &format!("{stem}c"));
        let result = search(
            &db,
            &SessionGraphQuery {
                dedupe_by_session: Some(false),
                ..lookup(&format!("{stem}c"))
            },
        )
        .unwrap();
        assert_eq!(result["total"], 1);
        assert_eq!(result["hits"][0]["seq"], 2);
        assert_eq!(result["queryTruncated"], true);
        assert_eq!(result["candidateCapped"], false);
    }

    #[test]
    fn or_fallback_does_not_overfill_a_full_and_page() {
        let db = fixture(true);
        for id in 1..=BM25_CANDIDATE_LIMIT as i64 {
            add_digest(&db, id, "first second");
        }
        let tokens = tokenize::query_tokens_with_status("first second").tokens;
        let scan = || scan_digest_bm25_with_or_fallback(&db, &tokens, &[], &[]).unwrap();
        assert!(!scan().2);
        add_digest(&db, BM25_CANDIDATE_LIMIT as i64 + 1, "first");
        let (rows, exact, capped) = scan();
        assert_eq!(rows.len(), BM25_CANDIDATE_LIMIT);
        assert_eq!(exact.len(), BM25_CANDIDATE_LIMIT);
        assert!(capped);
    }

    #[test]
    fn mismatch_prevents_scoring_and_returns_only_lexical_hits() {
        for change in [
            "UPDATE meta SET value='other' WHERE key='embedder_model_id'",
            "DELETE FROM meta WHERE key='embedder_model_id'",
            "DELETE FROM meta WHERE key='embedder_dim'",
            "UPDATE meta SET value='3' WHERE key='embedder_dim'",
            "UPDATE meta SET value='0' WHERE key='embedder_dim'",
            "UPDATE meta SET value='unknown' WHERE key='embedder_dim'",
            "UPDATE session_digest SET vec_blob=zeroblob(3) WHERE id=2",
            "UPDATE session_digest SET digest_text='badlength' WHERE id=1",
        ] {
            let db = fixture(true);
            let word = if change.contains("badlength") {
                "badlength"
            } else {
                "noquery"
            };
            add_digest(&db, 1, word);
            add_digest(&db, 2, "unrelated");
            db.execute(change, []).unwrap();
            let mut req = lookup(word);
            req.dedupe_by_session = Some(false);
            let result = cards(&db, &req);
            assert_eq!(result["total"], 1, "{change}");
            assert_eq!(result["vectorStatus"], "model_mismatch");
            assert_eq!(result["degraded"], true);
            assert!(
                result["degradedReason"]
                    .as_str()
                    .is_some_and(|s| !s.is_empty())
            );
            let signals = &result["cards"][0]["matchSignals"];
            assert_eq!(signals["bm25Rank"], 1);
            assert!(signals["vecScore"].is_null());
            let typed = hybrid_search_digests(&db, &req, &TestEmbedder).unwrap();
            assert_eq!(typed.total, 1);
            assert!(typed.hits[0].vec_rank.is_none());
        }
    }

    #[test]
    fn hybrid_reports_vector_and_bm25_caps_after_session_deduplication() {
        let db = fixture(true);
        for id in 1..=VEC_TOP_K as i64 {
            add_digest(&db, id, "target");
        }
        let req = lookup("target");
        let exact = cards(&db, &req);
        assert_eq!(exact["candidateCapped"], false);
        assert_eq!(exact["truncated"], false);
        assert_eq!(exact["cards"][0]["matchSignals"]["vecScore"], 1.0);
        add_digest(&db, VEC_TOP_K as i64 + 1, "target");
        for word in ["target", "semantic"] {
            let capped = cards(&db, &lookup(word));
            assert_eq!(capped["candidate_capped"], true);
            assert_eq!(capped["truncated"], true);
            assert_eq!(capped["total"], 1);
        }
        db.execute("UPDATE session_digest SET vec_blob=zeroblob(0)", [])
            .unwrap();
        let lexical = cards(&db, &req);
        assert_eq!(lexical["candidateCapped"], true);
        assert!(lexical["cards"][0]["matchSignals"]["vecScore"].is_null());
        let long = cards(&db, &lookup(&"target ".repeat(1000)));
        assert_eq!(long["queryTruncated"], true);
        assert_eq!(long["truncated"], true);
    }

    #[test]
    fn snippet_keeps_supplementary_scalars_intact() {
        let rendered = render_snippet("prefix 🚀 𠀀 target suffix", &["target".to_owned()], 12);
        assert!(!rendered.snippet.contains('\u{fffd}'));
        assert!(rendered.snippet.contains("target"));
        assert!(rendered.snippet.contains('🚀') || rendered.snippet.contains('𠀀'));
    }

    #[test]
    fn normalized_highlights_preserve_original_spelling_and_utf16_budget() {
        let db = fixture(false);
        let text = "🚀𠀀 Café cafe\u{301} Straße Ｔｅｓｔ";
        add_entry(&db, 1, 1, text);
        let result = search(&db, &lookup("cafe strasse test")).unwrap();
        assert_eq!(
            result["hits"][0]["snippet"],
            "🚀𠀀 [Café] [cafe\u{301}] [Straße] [Ｔｅｓｔ]"
        );
        assert_eq!(result["hits"][0]["length"], text.encode_utf16().count());
        assert_eq!(result["truncated"], false);
        let end = render_snippet("ab🚀𠀀", &["𠀀".into()], 6);
        assert_eq!(end.snippet, "ab🚀[𠀀]");
        assert!(!end.clipped);
        for cap in 1..=8 {
            let result = render_snippet("🚀𠀀𠀁🚀", &["𠀀𠀁".into()], cap);
            assert!(!result.snippet.contains('\u{fffd}'));
            assert!(
                result
                    .snippet
                    .replace(['[', ']'], "")
                    .encode_utf16()
                    .count()
                    <= cap
            );
            if cap >= 4 {
                assert!(result.snippet.contains("[𠀀𠀁]"));
            }
        }
    }

    #[test]
    fn session_page_composite_cursor_and_before_budget_are_stable() {
        let connection = Connection::open_in_memory().unwrap();
        connection
            .execute("CREATE TABLE session (id TEXT PRIMARY KEY)", [])
            .unwrap();
        connection
            .execute(
                "CREATE TABLE entry (
                id INTEGER PRIMARY KEY, session_id TEXT NOT NULL, seq INTEGER NOT NULL,
                time INTEGER NOT NULL, turn INTEGER, kind TEXT NOT NULL,
                text TEXT NOT NULL, clipped INTEGER NOT NULL DEFAULT 0
            )",
                [],
            )
            .unwrap();
        connection
            .execute("INSERT INTO session (id) VALUES ('s')", [])
            .unwrap();
        for (id, seq, text) in [(1_i64, 1_i64, "old"), (2, 1, "middle"), (3, 2, "new")] {
            connection.execute(
                "INSERT INTO entry (id, session_id, seq, time, turn, kind, text) VALUES (?1, 's', ?2, ?3, NULL, 'assistant', ?4)",
                rusqlite::params![id, seq, id, text],
            ).unwrap();
        }
        let after = session_page(
            &connection,
            &SessionPageRequest {
                session_id: "s".to_owned(),
                after: Some(SessionCursor { seq: 1, id: 1 }),
                limit: Some(2),
                ..SessionPageRequest::default()
            },
        )
        .unwrap();
        let ids: Vec<i64> = after["entries"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v["id"].as_i64().unwrap())
            .collect();
        assert_eq!(ids, vec![2, 3]);

        let before = session_page(
            &connection,
            &SessionPageRequest {
                session_id: "s".to_owned(),
                before: Some(SessionCursor { seq: 2, id: 3 }),
                max_chars: Some(6),
                ..SessionPageRequest::default()
            },
        )
        .unwrap();
        let ids: Vec<i64> = before["entries"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v["id"].as_i64().unwrap())
            .collect();
        assert_eq!(ids, vec![2]);
        assert_eq!(before["truncated"], true);
    }

    #[test]
    fn round_trip_exclusive_cursors_do_not_drop_equal_sequences() {
        let db = fixture(false);
        // Emulate legacy indexes where the sequence was not unique.
        db.execute_batch("DROP INDEX idx_entry_session").unwrap();
        for (id, seq) in [(1, 1), (2, 1), (3, 1), (4, 1), (5, 2), (6, 3), (7, 3)] {
            add_entry(&db, id, seq, "甲🚀");
        }
        for backwards in [false, true] {
            let mut request = SessionPageRequest {
                session_id: "s".into(),
                before_seq: backwards.then_some(4),
                limit: Some(2),
                ..Default::default()
            };
            let mut collected = Vec::new();
            for _ in 0..5 {
                let page = session_page(&db, &request).unwrap();
                let ids: Vec<_> = page["entries"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|v| v["id"].as_i64().unwrap())
                    .collect();
                assert!(ids.windows(2).all(|pair| pair[0] < pair[1]));
                let cursor = if backwards {
                    collected.splice(..0, ids);
                    &page["prevCursor"]
                } else {
                    collected.extend(ids);
                    &page["nextCursor"]
                };
                if cursor.is_null() {
                    assert_eq!(page["truncated"], false);
                    break;
                }
                assert_eq!(page["truncated"], true);
                let edge: SessionCursor = serde_json::from_value(cursor.clone()).unwrap();
                request.before_seq = None;
                if backwards {
                    request.before = Some(edge);
                } else {
                    request.after = Some(edge);
                }
            }
            assert_eq!(collected, [1, 2, 3, 4, 5, 6, 7]);
        }
        let req: SessionPageRequest = serde_json::from_value(json!({
            "session_id":"s","before_seq":3,"before_id":7,"max_chars":4
        }))
        .unwrap();
        let page = session_page(&db, &req).unwrap();
        assert_eq!(page["entries"][0]["id"], 5);
        assert_eq!(page["entries"][1]["id"], 6);
        assert_eq!(page["usedChars"], 4);
        assert_eq!(page["prevCursor"], json!({"seq":2,"id":5}));
        let req: SessionPageRequest = serde_json::from_value(json!({
            "sessionId":"s","afterSeq":1,"afterId":2,"maxChars":1
        }))
        .unwrap();
        let page = session_page(&db, &req).unwrap();
        assert_eq!(page["entries"][0]["id"], 3);
        assert_eq!(page["entries"][0]["clipped"], true);
        assert_eq!(page["entries"][0]["text"], "…");
        assert_eq!(page["nextCursor"], json!({"seq":1,"id":3}));
        let invalid = SessionPageRequest {
            before_seq: Some(2),
            ..req
        };
        assert!(session_page(&db, &invalid).is_err());
        let old = session(
            &db,
            &SessionGraphQuery {
                session_id: Some("s".into()),
                before_seq: Some(4),
                max_chars: Some(4),
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(old["entries"][0]["seq"], 3);
        assert_eq!(old["entries"][1]["seq"], 3);
        assert_eq!(old["truncated"], true);
        assert_eq!(old["prevSeq"], 3);
    }

    #[test]
    fn session_reads_redact_entries_folded_metadata_and_summary() {
        let db = fixture(false);
        let marker = "Authorization: Bearer redaction-marker";
        let expected_marker = redact::redact_text(marker).into_owned();
        assert_ne!(marker, expected_marker);

        db.execute(
            "UPDATE session
             SET source = ?1, title = ?1, workspace = ?1,
                 parent_session = ?1, origin = ?1, agent_preset = ?1
             WHERE id = 's'",
            params![marker],
        )
        .unwrap();
        add_entry(&db, 1, 1, &marker);
        let tool_text = format!("[run status=ok]\n/tmp/{marker}\n{}", "detail\n".repeat(5));
        db.execute(
            "INSERT INTO entry(id, session_id, seq, time, turn, kind, text, raw_seq)
             VALUES (2, 's', 2, 20, 1, 'tool_result', ?1, 2)",
            params![tool_text],
        )
        .unwrap();
        db.execute(
            "INSERT INTO entry_fts(rowid, tokens) VALUES (2, ?1)",
            params![tokenize::joined(&tool_text)],
        )
        .unwrap();

        let range = session(
            &db,
            &SessionGraphQuery {
                session_id: Some("s".to_owned()),
                start_seq: Some(1),
                end_seq: Some(2),
                fold_tools: Some(true),
                ..Default::default()
            },
        )
        .unwrap();
        for field in [
            "source",
            "title",
            "workspace",
            "parentSession",
            "origin",
            "agentPreset",
        ] {
            assert_eq!(range["session"][field], expected_marker, "{field}");
        }
        assert_eq!(range["entries"][0]["text"], expected_marker);
        assert_eq!(range["entries"][1]["toolSummary"]["toolName"], "run");
        assert!(
            !range["entries"][1]["toolSummary"]["path"]
                .as_str()
                .unwrap_or("")
                .contains("redaction-marker")
        );
        assert_eq!(range["entries"][1]["toolSummary"]["status"], "ok");
        assert!(!range.to_string().contains(marker));

        let before = session(
            &db,
            &SessionGraphQuery {
                session_id: Some("s".to_owned()),
                before_seq: Some(3),
                limit: Some(2),
                fold_tools: Some(true),
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(before["entries"][0]["text"], expected_marker);
        assert!(!before.to_string().contains(marker));
    }

    #[test]
    fn vector_heap_filters_before_top_k_and_breaks_ties_deterministically() {
        let req = SessionGraphQuery {
            source: Some("dsh".into()),
            workspace: Some("/ws/".into()),
            since: Some(10),
            until: Some(15),
            has_errors: Some(true),
            file: Some("src\\query".into()),
            kinds: Some(vec!["user".into()]),
            ..Default::default()
        };
        let mut entries: Vec<_> = (0..17)
            .map(|digest_id| CachedDigestVector {
                digest_id,
                session_id: "s".into(),
                source: "dsh".into(),
                workspace: "/ws/a".into(),
                chunk_idx: 0,
                start_time: 10,
                end_time: 15,
                has_errors: true,
                files_lower: "src/query.rs".into(),
                blob: vec![1, 0],
                vec_norm: 1.0,
            })
            .collect();
        entries[0].session_id = "outside".into();
        entries[1].source = "other".into();
        entries[2].workspace = "/other".into();
        entries[3].end_time = 9;
        entries[4].start_time = 16;
        entries[5].has_errors = false;
        entries[6].files_lower.clear();
        entries[7].vec_norm = f64::NAN;
        entries[8].vec_norm = f64::NEG_INFINITY;
        entries[9].blob[0] = -1;
        // Id 10 is excluded by the kind allowlist.
        entries[11].blob = vec![1, 1];
        entries[11].vec_norm = 2.0_f64.sqrt();
        entries[12].chunk_idx = 1;
        entries[13].end_time = 16;
        let allowed = (0..17).filter(|&id| id != 10).collect();
        let score = |rows: &[CachedDigestVector], top_k| {
            score_cached_vectors(rows, &[1, 0], 1.0, &req, Some("s"), Some(&allowed), top_k)
        };
        let ids = |matches: VectorMatches| {
            matches
                .rows
                .into_iter()
                .map(|r| r.digest_id)
                .collect::<Vec<_>>()
        };
        assert!(score(&entries, 0).rows.is_empty());
        assert!(!score(&entries, 6).capped);
        assert_eq!(ids(score(&entries, 6)), [13, 14, 15, 16, 12, 11]);
        for _ in 0..2 {
            assert!(score(&entries, 3).capped);
            assert_eq!(ids(score(&entries, 3)), [13, 14, 15]);
            entries.reverse();
        }
    }

    fn scan_cached(db: &Connection, cache: &DigestVectorCache, word: &str) -> VectorMatches {
        scan_digest_vectors(
            db,
            Path::new(""),
            word,
            &lookup(word),
            &TestEmbedder,
            Some(cache),
            5,
        )
        .unwrap()
    }

    #[test]
    fn vector_cache_validates_blobs_only_once_per_generation() {
        for vec_blob in ["NULL", "''"] {
            let pending_db = Connection::open_in_memory().unwrap();
            pending_db
                .execute_batch(
                    "CREATE TABLE session_digest(
                        id INTEGER, session_id TEXT, source TEXT, workspace TEXT,
                        chunk_idx INTEGER, start_time INTEGER, end_time INTEGER,
                        errors TEXT, files_json TEXT, vec_blob, vec_norm REAL
                    );",
                )
                .unwrap();
            pending_db
                .execute(
                    &format!(
                        "INSERT INTO session_digest VALUES
                         (1,'s','dsh','/ws/a',1,10,20,'','[]',x'0100',1.0),
                         (2,'s','dsh','/ws/a',2,10,20,'','[]',{vec_blob},1.0)"
                    ),
                    [],
                )
                .unwrap();
            let mut cached = CachedDigestVectors {
                index_path: PathBuf::new(),
                indexed_at: None,
                model_id: Some("example-2".to_owned()),
                dim: 2,
                mismatch_reason: None,
                entries: Vec::new(),
            };
            read_digest_vectors(&pending_db, &mut cached).unwrap();
            assert_eq!(cached.mismatch_reason, None, "{vec_blob}");
            assert_eq!(cached.entries.len(), 1, "{vec_blob}");
        }

        let db = fixture(true);
        add_digest(&db, 1, "first");
        add_digest(&db, 2, "second");
        let cache: DigestVectorCache = Arc::default();
        let scan = |word| scan_cached(&db, &cache, word);
        let loads = || VECTOR_LOAD_COUNT.with(|count| count.get());
        assert_eq!(scan("semantic").rows.len(), 2);
        let initial = loads();
        // An unannounced edit must not trigger a second validation scan.
        db.execute(
            "UPDATE session_digest SET vec_blob=zeroblob(3), vec_norm=0 WHERE id=2",
            [],
        )
        .unwrap();
        assert_eq!(scan("semantic").rows.len(), 2);
        assert_eq!(loads(), initial);

        for (generation, vec_blob, mismatch) in [
            (1, "''", false),
            (2, "zeroblob(3)", true),
            // Same length, wrong SQLite storage class.
            (3, "'ab'", true),
        ] {
            db.execute(
                &format!("UPDATE session_digest SET vec_blob={vec_blob}, vec_norm=1 WHERE id=2"),
                [],
            )
            .unwrap();
            db.execute(
                "INSERT OR REPLACE INTO meta VALUES ('indexed_at',?1)",
                [generation.to_string()],
            )
            .unwrap();
            for _ in 0..2 {
                let matches = scan(if mismatch { "noquery" } else { "semantic" });
                if mismatch {
                    assert_eq!(
                        matches.mismatch,
                        Some("stored vector length differs from embedder_dim")
                    );
                    assert!(cache.read().unwrap().as_ref().unwrap().entries.is_empty());
                } else {
                    assert_eq!(matches.mismatch, None);
                    assert_eq!(cache.read().unwrap().as_ref().unwrap().entries.len(), 1);
                }
                assert_eq!(loads(), initial + generation);
            }
        }
        db.execute_batch(
            "UPDATE session_digest SET vec_blob=x'0100' WHERE id=2;
             UPDATE meta SET value='4' WHERE key='indexed_at';",
        )
        .unwrap();
        assert_eq!(scan("semantic").rows.len(), 2);
        assert_eq!(loads(), initial + 4);
    }

    #[test]
    fn incompatible_embedder_metadata_leaves_warm_vectors_untouched() {
        let db = fixture(true);
        add_digest(&db, 1, "first");
        let cache: DigestVectorCache = Arc::default();
        let scan = |word| scan_cached(&db, &cache, word);
        assert_eq!(scan("semantic").rows.len(), 1);
        let initial = VECTOR_LOAD_COUNT.with(|count| count.get());
        for change in [
            "UPDATE meta SET value='5' WHERE key='embedder_dim'",
            "UPDATE meta SET value='2' WHERE key='embedder_dim';
             UPDATE meta SET value='other' WHERE key='embedder_model_id'",
        ] {
            db.execute_batch(change).unwrap();
            assert!(scan("noquery").mismatch.is_some());
            let guard = cache.read().unwrap();
            let cached = guard.as_ref().unwrap();
            assert_eq!(cached.model_id.as_deref(), Some("example-2"));
            assert_eq!(cached.dim, 2);
            assert_eq!(cached.entries.len(), 1);
            assert_eq!(VECTOR_LOAD_COUNT.with(|count| count.get()), initial);
        }
    }

    #[test]
    fn vector_cache_load_uses_one_sequential_table_scan() {
        let db = fixture(true);
        let plan = db
            .prepare(&format!("EXPLAIN QUERY PLAN {LOAD_DIGEST_VECTORS}"))
            .unwrap()
            .query_map([], |row| row.get::<_, String>(3))
            .unwrap()
            .collect::<rusqlite::Result<Vec<_>>>()
            .unwrap();
        assert_eq!(plan, ["SCAN session_digest"]);
    }

    #[test]
    fn concurrent_vector_cache_loads_once_per_generation() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("vectors.db");
        let db = Connection::open(&path).unwrap();
        for statement in write::SCHEMA_STATEMENTS {
            db.execute_batch(statement).unwrap();
        }
        db.execute_batch(
            "INSERT INTO meta VALUES ('indexed_at','1'),('embedder_model_id','example-2'),('embedder_dim','2');
             WITH RECURSIVE n(i) AS (VALUES(1) UNION ALL SELECT i+1 FROM n WHERE i<512)
             INSERT INTO session_digest(id,session_id,source,workspace,chunk_idx,start_seq,end_seq,
                                        start_time,end_time,digest_text,vec_blob,vec_norm)
             SELECT i,'s','fixture','/ws',i,i,i,1,1,'text',x'0100',1.0 FROM n;"
        ).unwrap();
        let cache: DigestVectorCache = Arc::default();
        let load_count = || {
            let ready = std::sync::Barrier::new(8);
            let worker = || {
                let connection = Connection::open(&path).unwrap();
                ready.wait();
                scan_digest_vectors(
                    &connection,
                    &path,
                    "semantic",
                    &lookup("semantic"),
                    &TestEmbedder,
                    Some(&cache),
                    1,
                )
                .unwrap();
                VECTOR_LOAD_COUNT.with(|count| count.get())
            };
            std::thread::scope(|scope| {
                let workers: Vec<_> = (0..8).map(|_| scope.spawn(worker)).collect();
                workers
                    .into_iter()
                    .map(|worker| worker.join().unwrap())
                    .sum::<usize>()
            })
        };
        assert_eq!(load_count(), 1);
        assert_eq!(load_count(), 0);
        db.execute("UPDATE meta SET value='2' WHERE key='indexed_at'", [])
            .unwrap();
        assert_eq!(load_count(), 1);
    }

    #[test]
    fn cache_and_kind_allowlist_obey_model_and_metadata() {
        let db = fixture(true);
        add_digest(&db, 1, "first");
        add_digest(&db, 2, "second");
        add_entry(&db, 2, 2, "second");
        let cache = Arc::new(RwLock::new(None));
        let mut req = lookup("semantic");
        req.kinds = Some(vec!["user".into()]);
        let page = |req: &SessionGraphQuery| {
            recall(&db, Path::new(""), req, &TestEmbedder, Some(&cache)).unwrap()
        };
        let result = page(&req);
        assert_eq!(result["total"], 1);
        assert_eq!(result["cards"][0]["chunkIdx"], 2);
        assert_eq!(result["cards"][0]["matchSignals"]["vecScore"], 1.0);
        req.kinds = Some(Vec::new());
        assert_eq!(page(&req)["total"], 0);
        req.kinds = None;
        db.execute(
            "UPDATE meta SET value='different' WHERE key='embedder_model_id'",
            [],
        )
        .unwrap();
        let missed = page(&req);
        assert_eq!(missed["total"], 0);
        assert_eq!(missed["vectorStatus"], "model_mismatch");
    }

    #[test]
    fn explicit_card_budget_keeps_full_json_and_flags_only_actual_cuts() {
        let db = fixture(true);
        add_digest(&db, 1, "target 中文🚀");
        add_digest(&db, 2, "target more");
        let mut req = SessionGraphQuery {
            dedupe_by_session: Some(false),
            ..lookup("target")
        };
        let full = cards(&db, &req);
        let first = json!([full["cards"][0]]);
        req.max_chars = Some(full["totalChars"].as_u64().unwrap() as usize);
        assert_eq!(cards(&db, &req)["truncated"], false);
        req.max_chars = Some(first.to_string().chars().count());
        let partial = cards(&db, &req);
        assert_eq!(partial["total"], 2);
        assert_eq!(partial["cards"], first);
        assert_eq!(partial["truncated"], true);
        assert_eq!(partial["candidateCapped"], false);
        req.max_chars = Some(1);
        let empty = cards(&db, &req);
        assert_eq!(empty["truncated"], true);
        assert_eq!(empty["totalChars"], 0);
        assert_eq!(empty["cards"], json!([]));
    }

    #[test]
    fn top_five_budget_reports_card_trimming_with_no_candidate_loss() {
        let db = fixture(true);
        for id in 1..=5 {
            add_digest(&db, id, &"target ".repeat(21));
        }
        db.execute(
            "UPDATE session_digest SET title=?1, workspace=?2",
            params!["a".repeat(64), "b".repeat(72)],
        )
        .unwrap();
        let result = cards(
            &db,
            &SessionGraphQuery {
                dedupe_by_session: Some(false),
                ..lookup("target")
            },
        );
        assert_eq!(result["total"], 5);
        assert_eq!(result["cards"].as_array().unwrap().len(), 5);
        assert_eq!(result["candidateCapped"], false);
        assert_eq!(result["truncated"], true);
        assert!(result["totalChars"].as_u64().unwrap() <= RECALL_TOP5_TARGET_CHARS as u64);
    }

    #[test]
    fn memory_levels_expand_from_references_to_redacted_indexed_evidence() {
        let db = fixture(true);
        add_entry(&db, 1, 1, "From the previous turn");
        add_entry(&db, 2, 2, "Target 𠀀 🚀 full text");
        add_entry(&db, 3, 3, "Second event at same raw sequence");
        db.execute("UPDATE entry SET raw_seq=12 WHERE id=3", [])
            .unwrap();
        add_digest(&db, 2, "target summary");
        add_digest(&db, 1, "older summary");
        db.execute(
            "UPDATE session_digest SET files_json=?1 WHERE id=2",
            params![json!(["src/query.rs"]).to_string()],
        )
        .unwrap();
        let mut req = SessionGraphQuery {
            session_id: Some("s".into()),
            workspace: Some("/ws/".into()),
            ..lookup("target")
        };
        let index = memory_index(&db, &req).unwrap();
        assert_eq!(index["level"], "L1");
        assert_eq!(index["total"], 1);
        assert_eq!(index["items"][0]["sessionId"], "s");
        assert_eq!(index["items"][0]["startSeq"], 2);
        assert!(index["items"][0].get("text").is_none());
        assert!(index["items"][0].get("conclusion").is_none());
        req.query = None;
        req.limit = Some(1);
        let timeline = memory_timeline(&db, &req).unwrap();
        assert_eq!(timeline["level"], "L2");
        assert_eq!(timeline["total"], 2);
        assert_eq!(timeline["truncated"], true);
        assert_eq!(timeline["items"][0]["chunkIdx"], 1);
        req.offset = Some(1);
        let timeline = memory_timeline(&db, &req).unwrap();
        assert_eq!(timeline["items"][0]["files"][0], "src/query.rs");
        assert_eq!(timeline["items"][0]["conclusion"], "Done");
        req.offset = None;
        req.limit = None;
        req.start_seq = Some(2);
        req.end_seq = Some(3);
        req.max_snippet_chars = Some(8);
        let details = memory_details(&db, &req).unwrap();
        assert_eq!(details["level"], "L3");
        assert_eq!(details["total"], 2);
        assert_eq!(details["items"][0]["clipped"], true);
        assert_eq!(details["items"][0]["text"], "Target…");
        assert!(details["items"][0].get("eventSeq").is_none());
        req.seq = Some(2);
        req.start_seq = None;
        req.end_seq = None;
        req.window_after = Some(1);
        let evidence = memory_evidence(&db, &req).unwrap();
        assert_eq!(evidence["level"], "L4");
        assert_eq!(evidence["total"], 2);
        assert_eq!(evidence["evidence"][0]["eventSeq"], 12);
        assert_eq!(evidence["evidence"][0]["text"], "Target 𠀀 🚀 full text");
        assert_eq!(evidence["evidence"][1]["id"], 3);
        assert_eq!(evidence["evidence"][1]["eventSeq"], 12);
        req.workspace = Some("/other".into());
        assert_eq!(memory_evidence(&db, &req).unwrap()["total"], 0);
        assert!(memory_details(&db, &SessionGraphQuery::default()).is_err());
    }

    #[test]
    fn memory_falls_back_to_entries_for_legacy_and_empty_digest_tables() {
        for digests in [false, true] {
            let db = fixture(digests);
            add_entry(&db, 2, 2, "second");
            add_entry(&db, 1, 1, "first");
            db.execute(
                "INSERT INTO session (id, source, workspace, title, created_at, last_at,
                 parent_session, origin, agent_preset, turns, entries, source_path, source_mtime, source_size)
                 SELECT 'other', source, workspace, title, created_at,
                 last_at, parent_session, origin, agent_preset, turns, entries, '/other',
                 source_mtime, source_size FROM session WHERE id='s'",
                [],
            )
            .unwrap();
            db.execute("INSERT INTO entry (session_id, seq, time, kind, text) VALUES ('other',1,10,'user','outside')",[]).unwrap();
            let req = SessionGraphQuery {
                session_id: Some("s".into()),
                ..Default::default()
            };
            let index = memory_index(&db, &req).unwrap();
            assert_eq!(index["total"], 1);
            assert_eq!(index["items"][0]["sessionId"], "s");
            assert_eq!(index["items"][0]["entries"], 2);
            let timeline = memory_timeline(&db, &req).unwrap();
            assert_eq!(timeline["items"][0]["text"], "first");
            assert_eq!(timeline["items"][1]["text"], "second");
            assert_eq!(memory_details(&db, &req).unwrap()["total"], 2);
            assert_eq!(memory_evidence(&db, &req).unwrap()["total"], 2);
        }
    }

    #[test]
    fn evidence_enforces_window_and_serialized_byte_ceiling() {
        let db = fixture(false);
        let mut req = SessionGraphQuery {
            session_id: Some("s".into()),
            limit: Some(usize::MAX),
            seq: Some(24),
            window_before: Some(usize::MAX),
            ..Default::default()
        };
        let text = "𠀀🚀".repeat(2000);
        for n in 1..=24 {
            add_entry(&db, n, n, &text);
        }
        assert!(matches!(
            memory_evidence(&db, &req),
            Err(SessionGraphError::InvalidRequest(_))
        ));
        req.window_before = Some(DEFAULT_PAGE_LIMIT - 1);
        for cap in [None, Some(0), Some(usize::MAX)] {
            req.max_chars = cap;
            let result = memory_evidence(&db, &req).unwrap();
            assert_eq!(result["truncated"], true);
            assert!(result.to_string().len() <= MAX_EVIDENCE_BYTES);
            let rows = result["evidence"].as_array().unwrap();
            assert_eq!(rows.len(), 3);
            assert!(rows[2]["text"].as_str().unwrap().ends_with('…'));
        }
        req.seq = None;
        req.window_before = None;
        db.execute("UPDATE entry SET text = 'short'", []).unwrap();
        let page = memory_evidence(&db, &req).unwrap();
        assert_eq!(
            page["evidence"].as_array().unwrap().len(),
            DEFAULT_PAGE_LIMIT
        );
        assert_eq!(page["truncated"], true);

        // The body alone fits, but repeated JSON-escaped metadata does not.
        let id = "会话\"🚀".repeat(600);
        db.execute("UPDATE session SET id=?1", params![id]).unwrap();
        db.execute("UPDATE entry SET session_id=?1", params![id])
            .unwrap();
        req.session_id = Some(id);
        let result = memory_evidence(&db, &req).unwrap();
        let count = result["evidence"].as_array().unwrap().len();
        assert!((1..DEFAULT_PAGE_LIMIT).contains(&count));
        assert!(serde_json::to_vec(&result).unwrap().len() <= MAX_EVIDENCE_BYTES);
        assert_eq!(result["truncated"], true);
    }

    #[test]
    fn start_context_charges_headers_and_every_utf8_byte() {
        let db = fixture(false);
        add_entry(&db, 1, 1, "old");
        add_entry(&db, 2, 2, "new");
        let short = build_session_start_context(&db, "s").unwrap();
        assert!(short.find("old").unwrap() < short.find("new").unwrap());
        for unit in ["abc", "中文", "🚀", "中𠀀English🚀"] {
            let text = unit.repeat(1200);
            db.execute("UPDATE entry SET text=?1 WHERE id=2", params![text])
                .unwrap();
            let context = build_session_start_context(&db, "s").unwrap();
            assert!(
                (997..=1000).contains(&context.len()),
                "{} bytes",
                context.len()
            );
            let body = context.split_once("#2 user: ").unwrap().1;
            assert!(text.starts_with(body));
            assert!(!context.contains('\u{fffd}'));
        }
    }

    #[test]
    fn generic_dispatch_supports_both_operation_spellings_and_flat_cursors() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("dispatch.db");
        let db = Connection::open(&path).unwrap();
        for statement in write::SCHEMA_STATEMENTS {
            db.execute_batch(statement).unwrap();
        }
        db.execute(
            "INSERT INTO meta VALUES('schema_version',?1)",
            params![write::SCHEMA_VERSION.to_string()],
        )
        .unwrap();
        db.execute_batch(
            "INSERT INTO session (id, source, workspace, created_at, last_at, source_path, source_mtime, source_size)
             VALUES ('s','dsh','/ws/a',1,2,'',0,0);"
        ).unwrap();
        add_entry(&db, 1, 1, "first");
        add_entry(&db, 2, 2, "second");
        drop(db);
        for (op, level) in [
            ("memory_index", "L1"),
            ("memoryTimeline", "L2"),
            ("memoryDetails", "L3"),
            ("memory_evidence", "L4"),
        ] {
            let req: SessionGraphQuery =
                serde_json::from_value(json!({"operation":op,"session_id":"s"})).unwrap();
            assert_eq!(
                run_query(&path, None, &req, &TestEmbedder).unwrap()["level"],
                level
            );
        }
        let mut req = SessionGraphQuery {
            operation: Some("buildSessionStartContext".into()),
            session_id: Some("s".into()),
            ..Default::default()
        };
        let result = run_query(&path, None, &req, &TestEmbedder).unwrap();
        assert_eq!(
            result["estimatedTokens"],
            result["context"].as_str().unwrap().len()
        );
        req.operation = Some("sessionPage".into());
        req.start_seq = Some(1);
        req.seq = Some(1);
        let page = run_query(&path, None, &req, &TestEmbedder).unwrap();
        assert_eq!(page["entries"][0]["id"], 2);
    }

    #[test]
    fn search_and_session_return_indexed_tool_result_entries() {
        let tmp = tempfile::tempdir().unwrap();
        let brain = tmp.path().join("brain");
        let logs = brain
            .join("conv-tool-res")
            .join(".system_generated")
            .join("logs");
        std::fs::create_dir_all(&logs).unwrap();
        std::fs::write(
            logs.join("transcript.jsonl"),
            [
                r#"{"step_index":1,"source":"USER_EXPLICIT","type":"USER_INPUT","created_at":"2026-12-03T08:00:01Z","cwd":"/tmp/ws","content":"check tests"}"#,
                r#"{"step_index":2,"source":"MODEL","type":"GENERIC","status":"DONE","created_at":"2026-12-03T08:00:02Z","name":"run_command","content":"unique_diagnostic_token passed"}"#,
            ]
            .join("\n"),
        )
        .unwrap();

        let cfg = crate::SessionGraphConfig {
            index_path: tmp.path().join("sg.db"),
            dsh_sessions_root: None,
            antigravity_root: Some(brain),
            flock_db_path: None,
            memory_root: None,
            num_threads: 1,
            max_entry_chars: 4_000,
            tool_call_chars: 2_000,
            max_file_bytes: 1024 * 1024,
        };
        let engine = crate::SessionGraphEngine::new(cfg);
        engine.index(crate::IndexRequest::default()).unwrap();

        let search_res = engine
            .query(crate::SessionGraphQuery {
                operation: Some("search".to_owned()),
                query: Some("unique_diagnostic_token".to_owned()),
                kinds: Some(vec!["tool_result".to_owned()]),
                ..Default::default()
            })
            .unwrap();
        assert_eq!(search_res["total"], 1);
        assert_eq!(search_res["hits"][0]["kind"], "tool_result");

        let sess_res = engine
            .query(crate::SessionGraphQuery {
                operation: Some("session".to_owned()),
                session_id: Some("conv-tool-res".to_owned()),
                ..Default::default()
            })
            .unwrap();
        let entries = sess_res["entries"].as_array().unwrap();
        assert!(entries.iter().any(|e| e["kind"] == "tool_result"
            && e["text"] == "[run_command] unique_diagnostic_token passed"));
    }

    fn write_test_zstd_jsonl(path: &std::path::Path, rows: &[serde_json::Value]) {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).unwrap();
        }
        let body = rows
            .iter()
            .map(serde_json::to_string)
            .collect::<Result<Vec<_>, _>>()
            .unwrap()
            .join("\n");
        let compressed = zstd::stream::encode_all(body.as_bytes(), 1).unwrap();
        std::fs::write(path, compressed).unwrap();
    }

    #[test]
    fn session_anchor_window_supports_turns_turnless_fallback_and_clamping() {
        let tmp = tempfile::tempdir().unwrap();
        let dsh_root = tmp.path().join("dsh");

        // 1. Session with 12 explicit turns (seqs 1..=24).
        let mut turn_rows = vec![serde_json::json!({
            "type": "session",
            "version": 4,
            "id": "sess-turns",
            "createdAt": 1000,
            "cwd": "/Users/dev/flock"
        })];
        turn_rows.push(serde_json::json!({
            "type": "session/title",
            "seq": 0,
            "time": 1000,
            "data": {"title": "Twelve turns"}
        }));
        let mut seq = 1i64;
        for turn in 1..=12i64 {
            turn_rows.push(serde_json::json!({
                "type": "user/message",
                "seq": seq,
                "time": 1000 + seq,
                "data": {"turn": turn, "source": {"kind": "user"}, "content": [{"type": "text", "text": format!("user turn {turn}")}]}
            }));
            seq += 1;
            turn_rows.push(serde_json::json!({
                "type": "assistant/message",
                "seq": seq,
                "time": 1000 + seq,
                "data": {"turn": turn, "message": {"content": [{"type": "text", "text": format!("assistant turn {turn}")}]}}
            }));
            seq += 1;
        }
        write_test_zstd_jsonl(
            &dsh_root.join("ws/sess-turns/session.v4.jsonl.zstd"),
            &turn_rows,
        );

        let mut cfg = crate::SessionGraphConfig::isolated(tmp.path().join("sg.db"));
        cfg.dsh_sessions_root = Some(dsh_root);
        let engine = crate::SessionGraphEngine::new(cfg);
        engine.index(crate::IndexRequest::default()).unwrap();

        // Default window_turns = 4 around turn 6 (seq 11) -> turns 2..=10 (seqs 3..=20).
        let around_default = engine
            .query(crate::SessionGraphQuery {
                operation: Some("session".to_owned()),
                session_id: Some("sess-turns".to_owned()),
                around_seq: Some(11),
                ..Default::default()
            })
            .unwrap();
        assert_eq!(around_default["truncated"], false);
        assert!(around_default["nextSeq"].is_null());
        assert_eq!(around_default["window"]["aroundSeq"], 11);
        assert_eq!(around_default["window"]["windowTurns"], 4);
        assert_eq!(around_default["window"]["startSeq"], 3);
        assert_eq!(around_default["window"]["endSeq"], 20);
        assert_eq!(around_default["window"]["foldTools"], true);
        let entries = around_default["entries"].as_array().unwrap();
        assert_eq!(entries.first().unwrap()["turn"], 2);
        assert_eq!(entries.last().unwrap()["turn"], 10);
        assert_eq!(entries.len(), 18);

        // Custom window_turns = 1 around turn 6 (seq 11) -> turns 5..=7 (seqs 9..=14).
        let around_one = engine
            .query(crate::SessionGraphQuery {
                operation: Some("session".to_owned()),
                session_id: Some("sess-turns".to_owned()),
                around_seq: Some(11),
                window_turns: Some(1),
                ..Default::default()
            })
            .unwrap();
        assert_eq!(around_one["window"]["windowTurns"], 1);
        assert_eq!(around_one["window"]["startSeq"], 9);
        assert_eq!(around_one["window"]["endSeq"], 14);
        let e1 = around_one["entries"].as_array().unwrap();
        assert_eq!(e1.len(), 6);
        assert_eq!(e1[0]["turn"], 5);
        assert_eq!(e1[5]["turn"], 7);

        // Excessive window_turns = 99 clamps to 20.
        let around_clamped = engine
            .query(crate::SessionGraphQuery {
                operation: Some("session".to_owned()),
                session_id: Some("sess-turns".to_owned()),
                around_seq: Some(11),
                window_turns: Some(99),
                ..Default::default()
            })
            .unwrap();
        assert_eq!(around_clamped["window"]["windowTurns"], 20);
        assert_eq!(around_clamped["entries"].as_array().unwrap().len(), 24);

        // 2. Turnless session: add directly into entry table with turn = NULL and test entry-index window.
        {
            let conn = rusqlite::Connection::open(tmp.path().join("sg.db")).unwrap();
            conn.execute(
                "INSERT INTO session (id, source, workspace, title, created_at, last_at, turns, entries, source_path, source_mtime, source_size)
                 VALUES ('sess-noturn', 'dsh', '/ws/noturn', 'No turn', 100, 200, 0, 20, '/tmp/nt', 1, 1)",
                [],
            )
            .unwrap();
            for i in 1..=20i64 {
                conn.execute(
                    "INSERT INTO entry (session_id, seq, time, turn, kind, text, clipped)
                     VALUES ('sess-noturn', ?1, ?2, NULL, 'assistant', ?3, 0)",
                    rusqlite::params![i * 10, 100 + i, format!("msg {i}")],
                )
                .unwrap();
            }
        }

        // Anchor at seq 100 (index 9) with window_turns = 1 -> +-3 entries -> indices 6..=12 (seqs 70..=130).
        let noturn_res = engine
            .query(crate::SessionGraphQuery {
                operation: Some("session".to_owned()),
                session_id: Some("sess-noturn".to_owned()),
                around_seq: Some(100),
                window_turns: Some(1),
                ..Default::default()
            })
            .unwrap();
        let nt_entries = noturn_res["entries"].as_array().unwrap();
        assert_eq!(nt_entries.len(), 7);
        assert_eq!(nt_entries.first().unwrap()["seq"], 70);
        assert_eq!(nt_entries.last().unwrap()["seq"], 130);
        assert_eq!(noturn_res["window"]["startSeq"], 70);
        assert_eq!(noturn_res["window"]["endSeq"], 130);
    }

    #[test]
    fn session_folds_heavy_tools_preserves_short_tools_and_supports_event_expand() {
        let tmp = tempfile::tempdir().unwrap();
        let dsh_root = tmp.path().join("dsh");

        let long_code = "fn heavy() {}\n".repeat(40); // > 240 chars and > 4 lines
        let long_err_output = format!(
            "Compiling flock-sessiongraph v0.3.6\n\
             error[E0308]: mismatched types in crates/flock-sessiongraph/src/query.rs\n\
             {}\n\
             error: aborting due to previous error\n\
             Command exited with code 101.",
            "  note: intermediate build output line\n".repeat(12)
        );
        let multiline_ok_output =
            "line 1: alpha\nline 2: beta\nline 3: gamma\nline 4: delta\nline 5: epsilon";

        write_test_zstd_jsonl(
            &dsh_root.join("ws/sess-tools/session.v4.jsonl.zstd"),
            &[
                serde_json::json!({"type":"session","version":4,"id":"sess-tools","createdAt":1000,"cwd":"/Users/dev/flock"}),
                serde_json::json!({"type":"user/message","seq":1,"time":1001,"data":{"turn":1,"source":{"kind":"user"},"content":[{"type":"text","text":"fix build"}]}}),
                // Short tool (<= 240 chars, 1 line) -> stays unfolded
                serde_json::json!({"type":"tool/call","seq":2,"time":1002,"data":{"turn":1,"name":"read_file","arguments":{"path":"Cargo.toml"}}}),
                // Heavy tool (> 240 chars) -> folded
                serde_json::json!({"type":"tool/call","seq":3,"time":1003,"data":{"turn":1,"name":"write_to_file","arguments":{"TargetFile":"crates/flock-sessiongraph/src/query.rs","CodeContent":long_code}}}),
                // Heavy tool_result with error & exitCode -> folded with toolSummary
                serde_json::json!({"type":"tool/result","seq":4,"time":1004,"data":{"turn":1,"toolName":"run_command","status":"ERROR","isError":true,"output":long_err_output}}),
                // Multiline (> 4 lines) tool_result even under 240 chars -> folded
                serde_json::json!({"type":"tool/result","seq":5,"time":1005,"data":{"turn":1,"toolName":"bash","status":"DONE","output":multiline_ok_output}}),
            ],
        );

        let mut cfg = crate::SessionGraphConfig::isolated(tmp.path().join("sg.db"));
        cfg.dsh_sessions_root = Some(dsh_root);
        let engine = crate::SessionGraphEngine::new(cfg);
        engine.index(crate::IndexRequest::default()).unwrap();

        // 1. Default fold_tools = true
        let folded_res = engine
            .query(crate::SessionGraphQuery {
                operation: Some("session".to_owned()),
                session_id: Some("sess-tools".to_owned()),
                ..Default::default()
            })
            .unwrap();
        assert_eq!(folded_res["window"]["foldTools"], true);
        let entries = folded_res["entries"].as_array().unwrap();
        assert_eq!(entries.len(), 5);

        // Short tool at seq 2 is NOT folded
        let short_tool = &entries[1];
        assert_eq!(short_tool["seq"], 2);
        assert!(short_tool.get("folded").is_none());
        assert!(short_tool["text"].as_str().unwrap().contains("read_file"));

        // Heavy tool at seq 3 IS folded
        let heavy_tool = &entries[2];
        assert_eq!(heavy_tool["seq"], 3);
        assert_eq!(heavy_tool["folded"], true);
        assert_eq!(heavy_tool["eventSeq"], 3);
        assert!(heavy_tool["originalChars"].as_u64().unwrap() > 240);
        assert_eq!(heavy_tool["toolSummary"]["toolName"], "write_to_file");
        assert_eq!(
            heavy_tool["toolSummary"]["path"],
            "crates/flock-sessiongraph/src/query.rs"
        );
        assert!(
            heavy_tool["text"]
                .as_str()
                .unwrap()
                .contains("operation=\"event\", seq=3")
        );

        // Heavy error tool_result at seq 4 IS folded with exitCode, status, path, and errorHint
        let heavy_err = &entries[3];
        assert_eq!(heavy_err["seq"], 4);
        assert_eq!(heavy_err["folded"], true);
        assert_eq!(heavy_err["eventSeq"], 4);
        assert_eq!(heavy_err["toolSummary"]["toolName"], "run_command");
        assert_eq!(heavy_err["toolSummary"]["status"], "error");
        assert_eq!(heavy_err["toolSummary"]["exitCode"], 101);
        assert_eq!(
            heavy_err["toolSummary"]["path"],
            "crates/flock-sessiongraph/src/query.rs"
        );
        let err_hint = heavy_err["toolSummary"]["errorHint"].as_str().unwrap();
        assert!(err_hint.contains("error[E0308]"));
        assert!(err_hint.contains("101"));
        assert!(
            heavy_err["text"]
                .as_str()
                .unwrap()
                .contains("operation=\"event\", seq=4")
        );

        // Multiline ok tool_result at seq 5 IS folded
        let multi_ok = &entries[4];
        assert_eq!(multi_ok["seq"], 5);
        assert_eq!(multi_ok["folded"], true);
        assert_eq!(multi_ok["toolSummary"]["toolName"], "bash");
        assert_eq!(multi_ok["toolSummary"]["status"], "ok");

        // Expand seq 4 via operation="event"
        let expanded = engine
            .query(crate::SessionGraphQuery {
                operation: Some("event".to_owned()),
                session_id: Some("sess-tools".to_owned()),
                seq: Some(4),
                ..Default::default()
            })
            .unwrap();
        assert_eq!(expanded["event"]["seq"], 4);
        assert!(
            expanded["event"]["data"]["output"]
                .as_str()
                .unwrap()
                .contains("note: intermediate build output line")
        );

        // 2. fold_tools = false returns raw unfolded text
        let raw_res = engine
            .query(crate::SessionGraphQuery {
                operation: Some("session".to_owned()),
                session_id: Some("sess-tools".to_owned()),
                fold_tools: Some(false),
                ..Default::default()
            })
            .unwrap();
        assert_eq!(raw_res["window"]["foldTools"], false);
        let raw_entries = raw_res["entries"].as_array().unwrap();
        assert!(raw_entries[2].get("folded").is_none());
        assert!(
            raw_entries[2]["text"]
                .as_str()
                .unwrap()
                .contains("fn heavy() {}")
        );
        assert!(raw_entries[3].get("folded").is_none());
        assert!(
            raw_entries[3]["text"]
                .as_str()
                .unwrap()
                .contains("note: intermediate build output line")
        );
    }

    #[test]
    fn session_budget_truncates_safely_on_utf8_and_paginates_via_next_seq() {
        let tmp = tempfile::tempdir().unwrap();
        let dsh_root = tmp.path().join("dsh");

        let mut rows = vec![serde_json::json!({
            "type": "session",
            "version": 4,
            "id": "sess-budget",
            "createdAt": 1000,
            "cwd": "/Users/dev/flock"
        })];
        // 6 entries of ~350 UTF-8 chars each (Chinese + emoji), total ~2100 chars.
        for i in 1..=6i64 {
            let text = format!("第{i}段测试内容🚀").repeat(35);
            rows.push(serde_json::json!({
                "type": "assistant/message",
                "seq": i,
                "time": 1000 + i,
                "data": {"turn": i, "message": {"content": [{"type": "text", "text": text}]}}
            }));
        }
        write_test_zstd_jsonl(
            &dsh_root.join("ws/sess-budget/session.v4.jsonl.zstd"),
            &rows,
        );

        let mut cfg = crate::SessionGraphConfig::isolated(tmp.path().join("sg.db"));
        cfg.dsh_sessions_root = Some(dsh_root);
        let engine = crate::SessionGraphEngine::new(cfg);
        engine.index(crate::IndexRequest::default()).unwrap();

        // 1. Default max_chars = 10_000 returns all 6 entries without budget truncation.
        let default_res = engine
            .query(crate::SessionGraphQuery {
                operation: Some("session".to_owned()),
                session_id: Some("sess-budget".to_owned()),
                ..Default::default()
            })
            .unwrap();
        assert_eq!(default_res["budgetChars"], 10_000);
        assert_eq!(default_res["truncated"], false);
        assert!(default_res["nextSeq"].is_null());
        assert_eq!(default_res["entries"].as_array().unwrap().len(), 6);

        // 2. Paginate with max_chars = 800 using start_seq = nextSeq.
        let mut collected_seqs = Vec::new();
        let mut cursor: Option<i64> = None;
        let mut pages = 0usize;
        loop {
            pages += 1;
            assert!(pages <= 10, "pagination loop did not terminate");
            let page = engine
                .query(crate::SessionGraphQuery {
                    operation: Some("session".to_owned()),
                    session_id: Some("sess-budget".to_owned()),
                    start_seq: cursor,
                    max_chars: Some(800),
                    ..Default::default()
                })
                .unwrap();
            assert_eq!(page["budgetChars"], 800);
            assert!(page["usedChars"].as_u64().unwrap() <= 800);
            for entry in page["entries"].as_array().unwrap() {
                collected_seqs.push(entry["seq"].as_i64().unwrap());
            }
            if page["truncated"] == true {
                cursor = page["nextSeq"].as_i64();
                assert!(cursor.is_some());
            } else {
                assert!(page["nextSeq"].is_null());
                break;
            }
        }
        assert_eq!(collected_seqs, vec![1, 2, 3, 4, 5, 6]);
        assert!(pages >= 3);

        // 3. Single entry exceeding max_chars is safely truncated on UTF-8 char boundary.
        let tiny_budget = engine
            .query(crate::SessionGraphQuery {
                operation: Some("session".to_owned()),
                session_id: Some("sess-budget".to_owned()),
                max_chars: Some(50),
                ..Default::default()
            })
            .unwrap();
        assert_eq!(tiny_budget["budgetChars"], 50);
        assert!(tiny_budget["usedChars"].as_u64().unwrap() <= 50);
        assert_eq!(tiny_budget["truncated"], true);
        assert_eq!(tiny_budget["nextSeq"], 2);
        let first_entry = &tiny_budget["entries"][0];
        assert_eq!(first_entry["seq"], 1);
        assert_eq!(first_entry["clipped"], true);
        assert!(first_entry["text"].as_str().unwrap().chars().count() <= 50);

        // 4. max_chars = 0 disables budget cap (unlimited).
        let unlimited = engine
            .query(crate::SessionGraphQuery {
                operation: Some("session".to_owned()),
                session_id: Some("sess-budget".to_owned()),
                max_chars: Some(0),
                ..Default::default()
            })
            .unwrap();
        assert_eq!(unlimited["budgetChars"], 0);
        assert_eq!(unlimited["truncated"], false);
        assert!(unlimited["nextSeq"].is_null());
        assert_eq!(unlimited["entries"].as_array().unwrap().len(), 6);
        assert!(unlimited["usedChars"].as_u64().unwrap() > 1500);
    }
}
