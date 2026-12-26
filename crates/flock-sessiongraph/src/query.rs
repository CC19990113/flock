//! BM25 full-text and structural query engine over the sessiongraph SQLite index.

use std::cmp::Ordering;
use std::collections::{BTreeSet, HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock};
use std::time::{SystemTime, UNIX_EPOCH};

use rusqlite::types::Value as SqlValue;
use rusqlite::{params, params_from_iter, Connection, OpenFlags, OptionalExtension};
use serde_json::{json, Map, Value};

use crate::antigravity::hydrate_antigravity_record;
use crate::decode::decompress_session_log;
use crate::digest::{
    extract_digests_from_entries, extract_touched_paths, is_virtual_device_path,
    line_has_error_signal, scan_source_paths, truncate_chars_with_ellipsis, DigestInputEntry,
    MAX_DIGEST_TEXT_CHARS,
};
use crate::embed::{cosine_similarity_i8, l2_norm, quantize_i8, LocalEmbedder};
use crate::flock_rooms::{read_flock_room_raw_events, FLOCK_ROOM_SOURCE_PREFIX};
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
const MAX_WINDOW_DEFAULT_LIMIT: usize = 500;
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
const MIN_VEC_COSINE: f64 = 0.12;
const MAX_FTS_QUERY_TOKENS: usize = 48;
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
    run_query_with_context(index_path, flock_db_path, request, embedder, &[], None)
}

/// Dispatch one query with registered scanners (for `event` hook) and optional vector cache.
pub(crate) fn run_query_with_context(
    index_path: &Path,
    flock_db_path: Option<&Path>,
    request: &SessionGraphQuery,
    embedder: &dyn LocalEmbedder,
    scanners: &[Box<dyn SessionSourceScanner>],
    vec_cache: Option<&DigestVectorCache>,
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
        other => Err(invalid(format!("unknown sessiongraph operation \"{other}\""))),
    }
}

/// Open the index database read-only and verify schema version.
pub(crate) fn open_index(index_path: &Path) -> QResult<Connection> {
    let connection = Connection::open_with_flags(
        index_path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .map_err(|error| {
        corrupt(format!(
            "cannot open the session-graph index at \"{}\" ({error})",
            index_path.display()
        ))
    })?;
    let _ = connection.execute_batch("PRAGMA busy_timeout=5000;");
    let version: Option<String> = connection
        .query_row(
            "SELECT value FROM meta WHERE key = ?1",
            params![write::META_SCHEMA_VERSION],
            |row| row.get(0),
        )
        .optional()
        .map_err(|error| corrupt(format!("read the schema version: {error}")))?;
    let version = version
        .and_then(|value| value.parse::<i64>().ok())
        .ok_or_else(|| corrupt("the session-graph index records no readable schema version"))?;
    if !write::is_supported_schema_version(version) {
        return Err(corrupt(format!(
            "the session-graph index at \"{}\" is schema version {version}; expected {} or {}",
            index_path.display(),
            write::MIN_READABLE_SCHEMA_VERSION,
            write::SCHEMA_VERSION
        )));
    }
    let _ = connection.execute_batch("PRAGMA mmap_size=67108864; PRAGMA cache_size=-4000;");
    Ok(connection)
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
    let Some(match_expr) = match_expression(query) else {
        return Ok(search_result(Vec::new(), 0, false));
    };
    if let Some(kinds) = &request.kinds
        && kinds.is_empty()
    {
        return Ok(search_result(Vec::new(), 0, false));
    }

    let transaction = connection
        .unchecked_transaction()
        .map_err(|error| corrupt(format!("begin search: {error}")))?;
    let matches = scan_matches(&transaction, request, &match_expr)?;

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

    let terms = highlight_terms(query);
    let cap = max_snippet_chars(request);
    let mut clipped = false;
    let mut hits = Vec::with_capacity(page.len());
    for row in &page {
        let Some(detail) = details.get(&row.id) else {
            continue;
        };
        validate_kind(&detail.kind)?;
        let units: Vec<u16> = detail.text.encode_utf16().collect();
        let rendered = render_snippet(&units, &terms, cap);
        if rendered.clipped {
            clipped = true;
        }
        let mut hit = Map::new();
        hit.insert("sessionId".to_owned(), json!(detail.session_id));
        hit.insert("source".to_owned(), json!(detail.source));
        if let Some(title) = optional_text(&detail.title) {
            hit.insert("title".to_owned(), json!(title));
        }
        hit.insert("workspace".to_owned(), json!(detail.workspace));
        hit.insert("time".to_owned(), json!(detail.time));
        hit.insert("kind".to_owned(), json!(detail.kind));
        hit.insert("seq".to_owned(), json!(detail.seq));
        if let Some(turn) = detail.turn {
            hit.insert("turn".to_owned(), json!(turn));
        }
        hit.insert("snippet".to_owned(), json!(rendered.snippet));
        hit.insert("length".to_owned(), json!(units.len()));
        hits.push(Value::Object(hit));
    }
    let truncated = total as i64 > (offset as i64 + hits.len() as i64) || clipped;
    Ok(search_result(hits, total as i64, truncated))
}

fn match_expression(query: &str) -> Option<String> {
    let mut seen: HashSet<String> = HashSet::new();
    let mut tokens: Vec<String> = Vec::new();
    for token in tokenize::tokenize(query) {
        if seen.insert(token.clone()) {
            tokens.push(token);
        }
    }
    if tokens.is_empty() {
        return None;
    }
    Some(
        tokens
            .iter()
            .map(|token| format!("\"{}\"", token.replace('"', "\"\"")))
            .collect::<Vec<_>>()
            .join(" AND "),
    )
}

fn highlight_terms(query: &str) -> Vec<String> {
    let mut seen: HashSet<String> = HashSet::new();
    let mut terms: Vec<String> = Vec::new();
    for token in tokenize::tokenize(query) {
        if seen.insert(token.clone()) {
            terms.push(token);
        }
    }
    terms.sort_by(|left, right| {
        right
            .encode_utf16()
            .count()
            .cmp(&left.encode_utf16().count())
    });
    terms
}

fn scan_matches(
    connection: &Connection,
    request: &SessionGraphQuery,
    match_expression: &str,
) -> QResult<Vec<MatchRow>> {
    let mut filters: Vec<String> = vec!["entry_fts MATCH ?".to_owned()];
    let mut values: Vec<SqlValue> = vec![SqlValue::Text(match_expression.to_owned())];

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
    if let Some(source) = request.source.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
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
    if request.has_errors == Some(true) {
        filters.push(
            "(lower(e.text) LIKE '%error[e%' OR lower(e.text) LIKE '%panicked at%' \
             OR lower(e.text) LIKE '%exception:%' OR lower(e.text) LIKE '%errno%' \
             OR e.text LIKE '%FAILED%' OR lower(e.text) LIKE '%exit code%' \
             OR lower(e.text) LIKE '%fatal:%')"
                .to_owned(),
        );
    }

    let sql = format!(
        "SELECT e.id, e.session_id, e.kind, e.time, e.seq, bm25(entry_fts) AS score
           FROM entry_fts JOIN entry e ON e.id = entry_fts.rowid
          WHERE {}",
        filters.join(" AND ")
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
    Ok(matches)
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
                        text: row.get(9)?,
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

fn search_result(hits: Vec<Value>, total: i64, truncated: bool) -> Value {
    let mut map = Map::new();
    map.insert("operation".to_owned(), json!("search"));
    map.insert("hits".to_owned(), Value::Array(hits));
    map.insert("total".to_owned(), json!(total));
    map.insert("truncated".to_owned(), json!(truncated));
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
    if let Some(source) = request.source.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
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
        let pattern = format!("%{}%", escape_like(&file_filter.replace('\\', "/").to_ascii_lowercase()));
        filters.push(format!("lower(replace({alias}.files_json, '\\', '/')) LIKE ? ESCAPE '\\'"));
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

fn query_tokens_deduped(query: &str) -> Vec<String> {
    let mut seen = HashSet::new();
    let mut tokens = Vec::new();
    for token in tokenize::tokenize(query) {
        if seen.insert(token.clone()) {
            tokens.push(token);
            if tokens.len() >= MAX_FTS_QUERY_TOKENS {
                break;
            }
        }
    }
    tokens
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
    query: &str,
    filters: &[String],
    filter_values: &[SqlValue],
) -> QResult<(Vec<Bm25DigestRow>, HashSet<i64>)> {
    let tokens = query_tokens_deduped(query);
    if tokens.is_empty() {
        return Ok((Vec::new(), HashSet::new()));
    }

    let mut merged = Vec::new();
    let mut seen_ids = HashSet::new();
    let mut exact_and_ids = HashSet::new();

    if let Some(and_expr) = build_fts_match_expr(&tokens, "AND") {
        let and_rows = scan_digest_bm25(
            connection,
            &and_expr,
            filters,
            filter_values,
            BM25_CANDIDATE_LIMIT,
        )?;
        for row in and_rows {
            if seen_ids.insert(row.digest_id) {
                exact_and_ids.insert(row.digest_id);
                merged.push(row);
            }
        }
    }

    if tokens.len() > 1
        && merged.len() < BM25_CANDIDATE_LIMIT
        && let Some(or_expr) = build_fts_match_expr(&tokens, "OR")
    {
        let or_rows = scan_digest_bm25(
            connection,
            &or_expr,
            filters,
            filter_values,
            BM25_CANDIDATE_LIMIT,
        )?;
        for row in or_rows {
            if seen_ids.insert(row.digest_id) {
                merged.push(row);
                if merged.len() >= BM25_CANDIDATE_LIMIT {
                    break;
                }
            }
        }
    }

    Ok((merged, exact_and_ids))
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

fn load_all_digest_vectors(
    connection: &Connection,
    index_path: &Path,
) -> QResult<CachedDigestVectors> {
    let indexed_at = write::read_meta_value(connection, write::META_INDEXED_AT)
        .and_then(|v| v.parse::<i64>().ok());
    let model_id = write::read_meta_value(connection, write::META_EMBEDDER_MODEL_ID);
    let dim = write::read_meta_value(connection, write::META_EMBEDDER_DIM)
        .and_then(|v| v.parse::<usize>().ok())
        .unwrap_or(0);

    let mut stmt = connection
        .prepare(
            "SELECT d.id, d.session_id, d.source, d.workspace, d.chunk_idx,
                    d.start_time, d.end_time, d.errors, d.files_json, d.vec_blob, d.vec_norm
               FROM session_digest d
              WHERE length(d.vec_blob) > 0 AND d.vec_norm > 0.0
              ORDER BY d.end_time DESC, d.chunk_idx ASC, d.id ASC",
        )
        .map_err(|error| corrupt(format!("load digest vector cache: {error}")))?;
    let rows = stmt
        .query_map([], |row| {
            let errors: String = row.get(7)?;
            let files_json: String = row.get(8)?;
            let raw_blob: Vec<u8> = row.get(9)?;
            let blob: Vec<i8> = raw_blob.into_iter().map(|b| b as i8).collect();
            Ok(CachedDigestVector {
                digest_id: row.get(0)?,
                session_id: row.get(1)?,
                source: row.get(2)?,
                workspace: row.get(3)?,
                chunk_idx: row.get(4)?,
                start_time: row.get(5)?,
                end_time: row.get(6)?,
                has_errors: !errors.trim().is_empty(),
                files_lower: files_json.replace('\\', "/").to_ascii_lowercase(),
                blob,
                vec_norm: row.get(10)?,
            })
        })
        .map_err(|error| corrupt(format!("load digest vector cache: {error}")))?;

    let mut entries = Vec::new();
    for row in rows {
        entries.push(row.map_err(|error| corrupt(format!("load digest vector cache: {error}")))?);
    }

    let resolved_dim = if dim > 0 {
        dim
    } else {
        entries.first().map(|e| e.blob.len()).unwrap_or(0)
    };

    Ok(CachedDigestVectors {
        index_path: index_path.to_path_buf(),
        indexed_at,
        model_id,
        dim: resolved_dim,
        entries,
    })
}

fn ensure_vector_cache(
    connection: &Connection,
    index_path: &Path,
    cache: &DigestVectorCache,
) -> QResult<()> {
    let indexed_at = write::read_meta_value(connection, write::META_INDEXED_AT)
        .and_then(|v| v.parse::<i64>().ok());
    let model_id = write::read_meta_value(connection, write::META_EMBEDDER_MODEL_ID);
    let dim = write::read_meta_value(connection, write::META_EMBEDDER_DIM)
        .and_then(|v| v.parse::<usize>().ok())
        .unwrap_or(0);

    if let Ok(guard) = cache.read()
        && let Some(cached) = guard.as_ref()
        && cached.index_path == index_path
        && cached.indexed_at == indexed_at
        && cached.model_id == model_id
        && (dim == 0 || cached.dim == dim)
    {
        return Ok(());
    }

    let fresh = load_all_digest_vectors(connection, index_path)?;
    if let Ok(mut guard) = cache.write() {
        *guard = Some(fresh);
    }
    Ok(())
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
) -> Vec<VecDigestCandidate> {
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

    let mut scored = Vec::new();
    for entry in entries {
        if entry.blob.len() != query_q.len() {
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
        if similarity >= MIN_VEC_COSINE {
            scored.push(VecDigestCandidate {
                digest_id: entry.digest_id,
                session_id: entry.session_id.clone(),
                chunk_idx: entry.chunk_idx,
                end_time: entry.end_time,
                workspace: entry.workspace.clone(),
                similarity,
            });
        }
    }

    scored.sort_by(|a, b| {
        b.similarity
            .partial_cmp(&a.similarity)
            .unwrap_or(Ordering::Equal)
            .then_with(|| b.end_time.cmp(&a.end_time))
            .then_with(|| a.chunk_idx.cmp(&b.chunk_idx))
            .then_with(|| a.digest_id.cmp(&b.digest_id))
    });
    scored.truncate(top_k);
    scored
}

fn scan_digest_vectors(
    connection: &Connection,
    index_path: &Path,
    query: &str,
    request: &SessionGraphQuery,
    embedder: &dyn LocalEmbedder,
    vec_cache: Option<&DigestVectorCache>,
    top_k: usize,
) -> QResult<Vec<VecDigestCandidate>> {
    let query_vec = embedder.embed(query);
    if l2_norm(&query_vec) <= 1e-12 || top_k == 0 {
        return Ok(Vec::new());
    }
    let (query_blob, query_norm) = quantize_i8(&query_vec);
    if query_norm <= 1e-12 {
        return Ok(Vec::new());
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

    if let Some(cache) = vec_cache {
        ensure_vector_cache(connection, index_path, cache)?;
        if let Ok(guard) = cache.read()
            && let Some(cached) = guard.as_ref()
        {
            return Ok(score_cached_vectors(
                &cached.entries,
                &query_q,
                query_norm,
                request,
                resolved_session_id.as_deref(),
                kinds_allowlist.as_ref(),
                top_k,
            ));
        }
    }

    // Fallback path when no persistent cache handle was passed (loads all rows with no 50k cliff).
    let loaded = load_all_digest_vectors(connection, index_path)?;
    Ok(score_cached_vectors(
        &loaded.entries,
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
    let query = request.query.as_deref().map(str::trim).unwrap_or("");
    if query.is_empty() {
        return Ok(HybridDigestSearchResult {
            hits: Vec::new(),
            total: 0,
            truncated: false,
        });
    }

    if !table_exists(connection, "session_digest")? || !table_exists(connection, "digest_fts")? {
        return Ok(HybridDigestSearchResult {
            hits: Vec::new(),
            total: 0,
            truncated: false,
        });
    }

    let query_tokens = query_tokens_deduped(query);
    let (filters, filter_values) = build_digest_filters(connection, request, "d")?;
    let (bm25_rows, exact_and_ids) =
        scan_digest_bm25_with_or_fallback(connection, query, &filters, &filter_values)?;
    let limit = request.limit.unwrap_or(DEFAULT_PAGE_LIMIT);
    let vec_top_k = VEC_TOP_K.max(limit.saturating_mul(4));
    let vec_rows = scan_digest_vectors(
        connection,
        index_path,
        query,
        request,
        embedder,
        vec_cache,
        vec_top_k,
    )?;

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

    let truncated = total > offset.saturating_add(hits.len());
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

fn recall(
    connection: &Connection,
    index_path: &Path,
    request: &SessionGraphQuery,
    embedder: &dyn LocalEmbedder,
    vec_cache: Option<&DigestVectorCache>,
) -> QResult<Value> {
    let query = request.query.as_deref().map(str::trim).unwrap_or("");
    let has_digests =
        table_exists(connection, "session_digest")? && table_exists(connection, "digest_fts")?;
    let degraded = !has_digests;

    if query.is_empty() || matches!(&request.kinds, Some(k) if k.is_empty()) {
        return Ok(recall_result(Vec::new(), 0, false, degraded));
    }

    let limit = request
        .limit
        .unwrap_or(DEFAULT_RECALL_LIMIT)
        .min(MAX_RECALL_LIMIT);
    let offset = request.offset.unwrap_or(0);
    let digest_cap = request
        .max_snippet_chars
        .map(|v| v.clamp(1, MAX_DIGEST_TEXT_CHARS))
        .unwrap_or(MAX_RECALL_CARD_DIGEST_CHARS);

    let (mut cards, total, truncated) = if has_digests {
        let mut effective_req = request.clone();
        // Always enforce MAX_RECALL_LIMIT clamp unconditionally.
        effective_req.limit = Some(limit);
        let res = hybrid_search_digests_with_cache(
            connection,
            index_path,
            &effective_req,
            embedder,
            vec_cache,
        )?;
        let specs = res
            .hits
            .into_iter()
            .map(|hit| {
                let redacted_digest = redact::redact_text(&hit.digest_text);
                let redacted_title = hit.title.as_deref().map(redact::redact_owned);
                RecallCardSpec {
                    source: hit.source,
                    session_id: hit.session_id,
                    workspace: hit.workspace,
                    title: redacted_title
                        .as_deref()
                        .map(|t| truncate_chars_with_ellipsis(t.trim(), MAX_RECALL_CARD_TITLE_CHARS))
                        .filter(|t| !t.is_empty()),
                    chunk_idx: hit.chunk_idx,
                    start_seq: hit.start_seq,
                    end_seq: hit.end_seq,
                    start_turn: hit.start_turn,
                    end_turn: hit.end_turn,
                    time: hit.end_time,
                    digest: truncate_chars_with_ellipsis(
                        &clean_inline_space(redacted_digest.as_ref()),
                        digest_cap,
                    ),
                    files: bound_card_files(
                        &hit.files,
                        MAX_RECALL_CARD_FILES,
                        MAX_RECALL_CARD_FILES_CHARS,
                    ),
                    score: round_n(hit.rrf_score, 6),
                    bm25_rank: hit.bm25_rank,
                    vec_score: hit.vec_similarity.map(|v| round_n(v, 4)),
                    exact_and: hit.exact_and,
                    term_coverage: round_n(hit.term_coverage.clamp(0.0, 1.0), 4),
                }
            })
            .collect();
        (specs, res.total, res.truncated)
    } else {
        recall_v4_fallback(connection, request, query, limit, offset, digest_cap)?
    };

    if !cards.is_empty()
        && request.max_snippet_chars.is_none()
        && limit <= DEFAULT_RECALL_LIMIT
    {
        enforce_top5_char_budget(&mut cards, RECALL_TOP5_TARGET_CHARS);
    }

    let card_values: Vec<Value> = cards.iter().map(recall_card_json).collect();
    Ok(recall_result(card_values, total, truncated, degraded))
}

fn recall_v4_fallback(
    connection: &Connection,
    request: &SessionGraphQuery,
    query: &str,
    limit: usize,
    offset: usize,
    digest_cap: usize,
) -> QResult<(Vec<RecallCardSpec>, usize, bool)> {
    let tokens = query_tokens_deduped(query);
    if tokens.is_empty() {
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
        let and_matches = scan_matches(&transaction, request, &and_expr)?;
        let and_ranked = if dedupe {
            rank_deduped(and_matches)
        } else {
            let mut rows = and_matches;
            rows.sort_by(cmp_plain);
            rows
        };
        for row in and_ranked {
            seen_sessions.insert(row.session_id.clone());
            seen_entry_ids.insert(row.id);
            exact_and_ids.insert(row.id);
            ranked.push(row);
        }
    }

    if tokens.len() > 1
        && ranked.len() < BM25_CANDIDATE_LIMIT
        && let Some(or_expr) = build_fts_match_expr(&tokens, "OR")
    {
        let or_matches = scan_matches(&transaction, request, &or_expr)?;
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
            ranked.push(row);
            if ranked.len() >= BM25_CANDIDATE_LIMIT {
                break;
            }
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
    let terms = highlight_terms(query);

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
                    (detail.seq, detail.seq, detail.turn, detail.turn, String::new(), Vec::new())
                }
            } else {
                (detail.seq, detail.seq, detail.turn, detail.turn, String::new(), Vec::new())
            };

        let digest_raw = if !chunk_digest.is_empty()
            && (terms.is_empty() || text_mentions_any_term(&chunk_digest, &terms))
        {
            chunk_digest
        } else {
            render_clean_excerpt(&detail.text, &terms, digest_cap)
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
        let redacted_digest = redact::redact_text(&digest_raw);
        let redacted_title = detail.title.as_deref().map(redact::redact_owned);
        let coverage = if is_exact_and {
            1.0
        } else {
            compute_term_coverage(&tokens, redacted_digest.as_ref())
        };
        cards.push(RecallCardSpec {
            source: detail.source.clone(),
            session_id: detail.session_id.clone(),
            workspace: detail.workspace.clone(),
            title: redacted_title
                .as_deref()
                .map(|t| truncate_chars_with_ellipsis(t.trim(), MAX_RECALL_CARD_TITLE_CHARS))
                .filter(|t| !t.is_empty()),
            chunk_idx: 0,
            start_seq,
            end_seq,
            start_turn,
            end_turn,
            time: detail.time,
            digest: truncate_chars_with_ellipsis(
                &clean_inline_space(redacted_digest.as_ref()),
                digest_cap,
            ),
            files: bound_card_files(&files, MAX_RECALL_CARD_FILES, MAX_RECALL_CARD_FILES_CHARS),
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

    let truncated = total > offset.saturating_add(cards.len());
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
              ORDER BY seq ASC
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
                text: row.get(4)?,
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
    let units: Vec<u16> = text.encode_utf16().collect();
    let needles: Vec<Vec<u16>> = terms.iter().map(|t| t.encode_utf16().collect()).collect();
    anchor_span(&units, &needles).is_some()
}

fn render_clean_excerpt(text: &str, terms: &[String], max_chars: usize) -> String {
    let units: Vec<u16> = text.encode_utf16().collect();
    let cap = max_chars.max(1);
    let needles: Vec<Vec<u16>> = terms.iter().map(|t| t.encode_utf16().collect()).collect();
    let anchor = anchor_span(&units, &needles);
    let anchor_len = anchor.map(|s| s.end - s.start).unwrap_or(0);
    let mut start = match anchor {
        Some(span) => span
            .start
            .saturating_sub((cap.saturating_sub(anchor_len.min(cap))) / 2),
        None => 0,
    };
    start = start.min(units.len().saturating_sub(cap));
    let mut end = (start + cap).min(units.len());
    if let Some(span) = anchor
        && span.end > end
    {
        start = span.start;
        end = (span.start + cap).min(units.len());
    }
    let raw = String::from_utf16_lossy(&units[start..end]);
    let cleaned = clean_inline_space(&raw);
    truncate_chars_with_ellipsis(&cleaned, cap)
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

fn enforce_top5_char_budget(cards: &mut [RecallCardSpec], target_chars: usize) {
    let measure = |items: &[RecallCardSpec]| -> usize {
        let vals: Vec<Value> = items.iter().map(recall_card_json).collect();
        serde_json::to_string(&vals)
            .map(|s| s.chars().count())
            .unwrap_or(0)
    };

    let current = measure(cards);
    if current <= target_chars {
        return;
    }

    let mut excess = current - target_chars;
    let count = cards.len().max(1);
    let per_card_trim = excess.div_ceil(count);
    for card in cards.iter_mut() {
        let len = card.digest.chars().count();
        let next_cap = len.saturating_sub(per_card_trim).max(MIN_RECALL_CARD_DIGEST_CHARS);
        if next_cap < len {
            card.digest = truncate_chars_with_ellipsis(&card.digest, next_cap);
        }
    }

    let after_digest = measure(cards);
    if after_digest <= target_chars {
        return;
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
                return;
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
                return;
            }
        }
    }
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

fn recall_result(cards: Vec<Value>, total: usize, truncated: bool, degraded: bool) -> Value {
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
    map.insert("truncated".to_owned(), json!(truncated));
    map.insert("totalChars".to_owned(), json!(total_chars));
    map.insert("estimatedTokens".to_owned(), json!(estimated_tokens));
    if degraded {
        map.insert("degraded".to_owned(), json!(true));
    }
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
    let (mut range_start_seq, mut range_end_seq, is_window_mode) =
        if let Some(before) = request.before_seq {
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
                let (mut win_start, mut win_end) =
                    resolve_around_seq_bounds(&meta, around, win_turns);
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

    let empty_bounds = matches!((range_start_seq, range_end_seq), (Some(s), Some(e)) if s > e);

    let (mut candidate_rows, trailing_next_seq) = if empty_bounds {
        (Vec::new(), None)
    } else if request.before_seq.is_some() {
        let limit = request.limit.unwrap_or(DEFAULT_DETAIL_LIMIT);
        fetch_session_entries_before(
            connection,
            &id,
            has_raw_seq,
            range_start_seq,
            range_end_seq,
            limit,
        )?
    } else if is_window_mode {
        let offset = request.offset.unwrap_or(0);
        let window_limit = request.limit.unwrap_or(MAX_WINDOW_DEFAULT_LIMIT);
        fetch_session_entries_range(
            connection,
            &id,
            has_raw_seq,
            range_start_seq,
            range_end_seq,
            Some(window_limit),
            offset,
        )?
    } else {
        let limit = request.limit.unwrap_or(DEFAULT_DETAIL_LIMIT);
        let offset = request.offset.unwrap_or(0);
        fetch_session_entries_range(connection, &id, has_raw_seq, None, None, Some(limit), offset)?
    };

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

    let next_strictly_greater_seq = |rows: &[SessionEntryRow], from_idx: usize, last_seq: i64, trailing: Option<i64>| -> Option<i64> {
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
                next_seq = next_strictly_greater_seq(
                    &candidate_rows,
                    idx + 1,
                    cur_seq,
                    trailing_next_seq,
                );
            } else {
                budget_truncated = true;
                // Ensure `start_seq = nextSeq` strictly advances past `last_returned_seq`
                // so duplicate-seq entries (e.g. PLANNER_RESPONSE + tool calls) never loop forever.
                next_seq = match last_returned_seq {
                    Some(prev) if rendered.seq > prev => Some(rendered.seq),
                    Some(prev) => next_strictly_greater_seq(&candidate_rows, idx, prev, trailing_next_seq),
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

    let truncated = if budget_truncated {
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

    // Compute prevSeq strictly < first_returned_seq when earlier entries exist (for upward pagination).
    let prev_seq: Option<i64> = if let Some(first_seq) = first_returned_seq {
        connection
            .query_row(
                "SELECT MAX(seq) FROM entry WHERE session_id = ?1 AND seq < ?2",
                params![id, first_seq],
                |row| row.get::<_, Option<i64>>(0),
            )
            .optional()
            .map_err(|error| corrupt(format!("session prevSeq: {error}")))?
            .flatten()
            .filter(|&s| s < first_seq)
    } else {
        None
    };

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
    values.push(SqlValue::Integer(as_sql_int(limit)));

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
                text: row.get(5)?,
                clipped: row.get::<_, i64>(6)? != 0,
            })
        })
        .map_err(|error| corrupt(format!("session entries before: {error}")))?;

    let mut rows = Vec::new();
    for item in mapped {
        rows.push(item.map_err(|error| corrupt(format!("session entries before: {error}")))?);
    }
    rows.reverse();
    Ok((rows, None))
}

fn fetch_session_entries_range(
    connection: &Connection,
    session_id: &str,
    has_raw_seq: bool,
    start_seq: Option<i64>,
    end_seq: Option<i64>,
    limit: Option<usize>,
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
    let mut sql = format!(
        "SELECT seq, {event_seq_expr}, time, kind, turn, text, clipped FROM entry
          WHERE {where_sql} ORDER BY seq ASC, id ASC"
    );
    if let Some(lim) = limit {
        let fetch_limit = lim.saturating_add(1);
        sql.push_str(" LIMIT ? OFFSET ?");
        values.push(SqlValue::Integer(as_sql_int(fetch_limit)));
        values.push(SqlValue::Integer(as_sql_int(offset)));
    } else if offset > 0 {
        sql.push_str(" LIMIT -1 OFFSET ?");
        values.push(SqlValue::Integer(as_sql_int(offset)));
    }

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
                text: row.get(5)?,
                clipped: row.get::<_, i64>(6)? != 0,
            })
        })
        .map_err(|error| corrupt(format!("session entries: {error}")))?;

    let mut rows = Vec::new();
    for item in mapped {
        rows.push(item.map_err(|error| corrupt(format!("session entries: {error}")))?);
    }

    let trailing_next_seq = if let Some(lim) = limit {
        if rows.len() > lim {
            let extra = rows.remove(lim);
            rows.truncate(lim);
            Some(extra.seq)
        } else {
            None
        }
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

    let (tool_name, path, status, exit_code, error_hint, fallback_preview) = if row.kind == "tool"
    {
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
            tool_name,
            path,
            status,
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
        return Ok(Value::Object(map));
    }

    let log = read_raw_log(connection, flock_db_path, &id)?;
    let Some(index) = log.events.iter().position(|candidate| candidate.seq == seq) else {
        return Err(not_found(format!(
            "session \"{id}\" has no event at seq {seq}"
        )));
    };
    let before_count = request.window_before.unwrap_or(0);
    let after_count = request.window_after.unwrap_or(0);
    let before_start = index.saturating_sub(before_count);
    let after_end = index
        .saturating_add(1)
        .saturating_add(after_count)
        .min(log.events.len());
    let before: Vec<Value> = log.events[before_start..index]
        .iter()
        .map(raw_event_summary_json)
        .collect();
    let after: Vec<Value> = log.events[index + 1..after_end]
        .iter()
        .map(raw_event_summary_json)
        .collect();

    let mut map = Map::new();
    map.insert("operation".to_owned(), json!("event"));
    map.insert("session".to_owned(), session_summary_json(&summary));
    map.insert("event".to_owned(), raw_event_json(&log.events[index]));
    map.insert("before".to_owned(), Value::Array(before));
    map.insert("after".to_owned(), Value::Array(after));
    Ok(Value::Object(map))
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
    let log = read_raw_log(connection, flock_db_path, id)?;
    let Some(event) = log.events.iter().find(|candidate| candidate.seq == seq) else {
        return Err(not_found(format!(
            "session \"{id}\" has no event at seq {seq}"
        )));
    };
    let fold = fold_raw_surface(&log.events);
    let mut replaced_by: Vec<Value> = Vec::new();
    let mut seen: HashSet<i64> = HashSet::from([seq]);
    let mut next = fold.replaced_by.get(&seq).copied();
    while let Some(value) = next {
        if seen.contains(&value) || replaced_by.len() >= log.events.len() {
            break;
        }
        replaced_by.push(json!(value));
        seen.insert(value);
        next = fold.replaced_by.get(&value).copied();
    }
    let shadowed: Vec<Value> = fold
        .shadowed
        .get(&seq)
        .map(|seqs| seqs.iter().map(|value| json!(value)).collect())
        .unwrap_or_default();
    let sources: Vec<Value> = event.source_seqs.iter().map(|value| json!(value)).collect();

    let mut map = Map::new();
    map.insert("operation".to_owned(), json!("trace"));
    map.insert("kind".to_owned(), json!("event"));
    map.insert("session".to_owned(), session_summary_json(&summary));
    map.insert("event".to_owned(), raw_event_summary_json(event));
    map.insert("replacedBy".to_owned(), Value::Array(replaced_by));
    map.insert("shadowedSeqs".to_owned(), Value::Array(shadowed));
    map.insert("sourceEventSeqs".to_owned(), Value::Array(sources));
    Ok(Value::Object(map))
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
    if let Some(source) = request.source.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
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
                    ("sources", json!(agg.sources.into_iter().collect::<Vec<_>>())),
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
    let bytes = match fs::metadata(index_path) {
        Ok(metadata) => metadata.len(),
        Err(_) => {
            return Ok(envelope(vec![
                ("operation", json!("status")),
                ("indexed", json!(false)),
                ("indexPath", json!(index_path.to_string_lossy())),
                ("sessions", json!(0)),
                ("liveSessions", json!(0)),
                ("entries", json!(0)),
                ("digests", json!(0)),
                ("workspaces", json!(0)),
                ("bytes", json!(0)),
                ("bySource", json!([])),
            ]))
        }
    };
    let connection = open_index(index_path)?;
    let schema_version = write::read_schema_version(&connection);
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
    let indexed_at_num = indexed_at
        .and_then(|value| value.parse::<i64>().ok());

    let mut digest_counts: HashMap<String, i64> = HashMap::new();
    if has_digest_table {
        let mut d_stmt = connection
            .prepare("SELECT source, COUNT(*) FROM session_digest GROUP BY source")
            .map_err(|error| corrupt(format!("status digests by source: {error}")))?;
        let d_rows = d_stmt
            .query_map([], |row| Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?)))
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
    if let Some(version) = schema_version {
        map.insert("schemaVersion".to_owned(), json!(version));
    }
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
        if let Some((clause, val)) = workspace_clause("sf.workspace", request.workspace.as_deref()) {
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
                && !path.replace('\\', "/").to_ascii_lowercase().contains(filter)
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
                    && !path.replace('\\', "/").to_ascii_lowercase().contains(filter)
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
    map.insert("sessionId".to_owned(), json!(row.id));
    map.insert("source".to_owned(), json!(row.source));
    if let Some(title) = optional_text(&row.title) {
        map.insert("title".to_owned(), json!(title));
    }
    map.insert("workspace".to_owned(), json!(row.workspace));
    map.insert("createdAt".to_owned(), json!(row.created_at));
    map.insert("lastAt".to_owned(), json!(row.last_at));
    map.insert("turns".to_owned(), json!(row.turns));
    map.insert("entries".to_owned(), json!(row.entries));
    if let Some(parent) = optional_text(&row.parent_session) {
        map.insert("parentSession".to_owned(), json!(parent));
    }
    if let Some(origin) = optional_text(&row.origin) {
        map.insert("origin".to_owned(), json!(origin));
    }
    if let Some(preset) = optional_text(&row.agent_preset) {
        map.insert("agentPreset".to_owned(), json!(preset));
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
    source_seqs: Vec<i64>,
    surface_op: Option<Value>,
}

struct RawLog {
    events: Vec<RawEvent>,
}

struct SurfaceFold {
    replaced_by: HashMap<i64, i64>,
    shadowed: HashMap<i64, Vec<i64>>,
}

fn read_raw_log(
    connection: &Connection,
    flock_db_path: Option<&Path>,
    id: &str,
) -> QResult<RawLog> {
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
        let events = raw_events
            .into_iter()
            .map(|(seq, time, event_type, record)| RawEvent {
                seq,
                time,
                event_type,
                record,
                source_seqs: Vec::new(),
                surface_op: None,
            })
            .collect();
        return Ok(RawLog { events });
    }

    let buffer = fs::read(&source_path).map_err(|error| {
        io_error(format!(
            "cannot read the source log of session \"{id}\" ({error})"
        ))
    })?;
    let text = if source_path.ends_with(".zst") || source_path.ends_with(".zstd") {
        let raw = decompress_session_log(&buffer).map_err(|error| {
            io_error(format!(
                "cannot decompress the source log of session \"{id}\" ({error})"
            ))
        })?;
        String::from_utf8_lossy(&raw).into_owned()
    } else {
        String::from_utf8_lossy(&buffer).into_owned()
    };

    let mut log = parse_raw_events(&text, &source_kind);
    if source_kind == "antigravity" {
        let sp = Path::new(&source_path);
        for ev in &mut log.events {
            let hydrated = hydrate_antigravity_record(sp, ev.seq, ev.record.clone());
            ev.record = hydrated;
        }
    }
    Ok(log)
}

fn parse_raw_events(text: &str, source_kind: &str) -> RawLog {
    let lines: Vec<&str> = text.split('\n').collect();
    let first = lines.iter().position(|line| !line.trim().is_empty());
    let mut start = 0usize;
    if source_kind == "dsh"
        && let Some(first_idx) = first
    {
        let record = parse_record(lines[first_idx].trim());
        if record
            .as_ref()
            .and_then(|r| string_field(r, "type"))
            == Some("session")
        {
            start = first_idx + 1;
        } else {
            start = first_idx;
        }
    }

    let mut events: Vec<RawEvent> = Vec::new();
    for (idx, line) in lines.iter().enumerate().skip(start) {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let Some(record) = parse_record(line) else {
            continue;
        };

        let seq = number_field(&record, "seq")
            .or_else(|| number_field(&record, "step_index"))
            .or_else(|| number_field(&record, "ordinal"))
            .unwrap_or_else(|| (idx + 1) as i64);

        let event_type = string_field(&record, "type")
            .unwrap_or("event")
            .to_owned();

        let time = number_field(&record, "time")
            .or_else(|| string_field(&record, "created_at").and_then(parse_iso_millis))
            .or_else(|| string_field(&record, "timestamp").and_then(parse_iso_millis))
            .unwrap_or(0);

        let source_seqs = match record.get("sourceEventSeqs") {
            Some(Value::Array(values)) => values
                .iter()
                .filter_map(|v| {
                    v.as_i64().or_else(|| {
                        v.as_f64()
                            .filter(|f| f.is_finite())
                            .map(|f| f as i64)
                    })
                })
                .collect(),
            _ => Vec::new(),
        };

        events.push(RawEvent {
            seq,
            time,
            event_type,
            surface_op: record.get("surfaceOp").cloned(),
            record,
            source_seqs,
        });
    }
    RawLog { events }
}

fn raw_event_json(event: &RawEvent) -> Value {
    let mut map = Map::new();
    map.insert("seq".to_owned(), json!(event.seq));
    map.insert("time".to_owned(), json!(event.time));
    map.insert("type".to_owned(), json!(event.event_type));
    if let Some(data) = event.record.get("data") {
        map.insert("data".to_owned(), data.clone());
    } else {
        map.insert("record".to_owned(), event.record.clone());
    }
    Value::Object(map)
}

fn raw_event_summary_json(event: &RawEvent) -> Value {
    let mut map = Map::new();
    map.insert("seq".to_owned(), json!(event.seq));
    map.insert("time".to_owned(), json!(event.time));
    map.insert("type".to_owned(), json!(event.event_type));
    Value::Object(map)
}

fn fold_raw_surface(events: &[RawEvent]) -> SurfaceFold {
    let mut nodes: Vec<i64> = Vec::new();
    let mut replaced_by: HashMap<i64, i64> = HashMap::new();
    let mut shadowed: HashMap<i64, Vec<i64>> = HashMap::new();
    for event in events {
        match &event.surface_op {
            Some(Value::String(op)) if op == "append" => {
                nodes.push(event.seq);
            }
            Some(Value::Object(marker)) => {
                if marker.get("op").and_then(Value::as_str) != Some("replace") {
                    continue;
                }
                let (Some(start_seq), Some(end_seq)) = (
                    number_field_val(marker.get("startSeq")),
                    number_field_val(marker.get("endSeq")),
                ) else {
                    continue;
                };
                let (Some(start_index), Some(end_index)) = (
                    nodes.iter().position(|value| *value == start_seq),
                    nodes.iter().position(|value| *value == end_seq),
                ) else {
                    continue;
                };
                if start_index > end_index {
                    continue;
                }
                let removed: Vec<i64> = nodes[start_index..=end_index].to_vec();
                shadowed.insert(event.seq, removed.clone());
                for seq in &removed {
                    replaced_by.insert(*seq, event.seq);
                }
                nodes.splice(start_index..=end_index, std::iter::once(event.seq));
            }
            _ => {}
        }
    }
    SurfaceFold {
        replaced_by,
        shadowed,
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

fn unit_matches(left: u16, right: u16) -> bool {
    if left == right {
        return true;
    }
    let (left, right) = (left as u32, right as u32);
    if left < 128 && right < 128 {
        (left as u8).eq_ignore_ascii_case(&(right as u8))
    } else {
        false
    }
}

fn find_spans(haystack: &[u16], term: &[u16], spans: &mut Vec<Span>) {
    if term.is_empty() || term.len() > haystack.len() {
        return;
    }
    let mut at = 0usize;
    while at + term.len() <= haystack.len() {
        let matched = haystack[at..at + term.len()]
            .iter()
            .zip(term)
            .all(|(left, right)| unit_matches(*left, *right));
        if matched {
            spans.push(Span {
                start: at,
                end: at + term.len(),
            });
            at += term.len();
        } else {
            at += 1;
        }
    }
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

fn anchor_span(haystack: &[u16], terms: &[Vec<u16>]) -> Option<Span> {
    for term in terms {
        let mut spans = Vec::new();
        find_spans(haystack, term, &mut spans);
        if let Some(first) = spans.first() {
            return Some(*first);
        }
    }
    None
}

fn render_snippet(text: &[u16], terms: &[String], max_chars: usize) -> RenderedSnippet {
    let cap = max_chars.max(1);
    let needles: Vec<Vec<u16>> = terms
        .iter()
        .map(|term| term.encode_utf16().collect())
        .collect();
    let anchor = anchor_span(text, &needles);
    let anchor_length = anchor.map(|span| span.end - span.start).unwrap_or(0);
    let mut start = match anchor {
        Some(span) => {
            let shift = (cap.saturating_sub(anchor_length.min(cap))) / 2;
            span.start.saturating_sub(shift)
        }
        None => 0,
    };
    let furthest = text.len().saturating_sub(cap);
    start = start.min(furthest);
    let mut end = (start + cap).min(text.len());
    if let Some(span) = anchor
        && span.end > end
    {
        start = span.start;
        end = (span.start + cap).min(text.len());
    }
    let excerpt = &text[start..end];
    let mut spans: Vec<Span> = Vec::new();
    for needle in &needles {
        find_spans(excerpt, needle, &mut spans);
    }
    let merged = merge_spans(&mut spans);
    let mut snippet = String::new();
    let mut cursor = 0usize;
    for span in merged {
        snippet.push_str(&String::from_utf16_lossy(&excerpt[cursor..span.start]));
        snippet.push('[');
        snippet.push_str(&String::from_utf16_lossy(&excerpt[span.start..span.end]));
        snippet.push(']');
        cursor = span.end;
    }
    snippet.push_str(&String::from_utf16_lossy(&excerpt[cursor..]));
    RenderedSnippet {
        snippet,
        clipped: start > 0 || end < text.len(),
    }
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
    use super::{kind_weight, validate_kind, workspace_clause};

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

    #[test]
    fn search_and_session_return_indexed_tool_result_entries() {
        let tmp = tempfile::tempdir().unwrap();
        let brain = tmp.path().join("brain");
        let logs = brain.join("conv-tool-res").join(".system_generated").join("logs");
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
        assert!(entries
            .iter()
            .any(|e| e["kind"] == "tool_result"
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
        assert!(heavy_tool["text"]
            .as_str()
            .unwrap()
            .contains("operation=\"event\", seq=3"));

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
        assert!(heavy_err["text"]
            .as_str()
            .unwrap()
            .contains("operation=\"event\", seq=4"));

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
        assert!(expanded["event"]["data"]["output"]
            .as_str()
            .unwrap()
            .contains("note: intermediate build output line"));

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
        assert!(raw_entries[2]["text"].as_str().unwrap().contains("fn heavy() {}"));
        assert!(raw_entries[3].get("folded").is_none());
        assert!(raw_entries[3]["text"]
            .as_str()
            .unwrap()
            .contains("note: intermediate build output line"));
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
        write_test_zstd_jsonl(&dsh_root.join("ws/sess-budget/session.v4.jsonl.zstd"), &rows);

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
