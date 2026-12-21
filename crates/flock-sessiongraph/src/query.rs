//! BM25 full-text and structural query engine over the sessiongraph SQLite index.

use std::cmp::Ordering;
use std::collections::{BTreeSet, HashMap, HashSet};
use std::fs;
use std::path::Path;

use rusqlite::types::Value as SqlValue;
use rusqlite::{params, params_from_iter, Connection, OpenFlags, OptionalExtension};
use serde_json::{json, Map, Value};

use crate::decode::decompress_session_log;
use crate::flock_rooms::{read_flock_room_raw_events, FLOCK_ROOM_SOURCE_PREFIX};
use crate::parse::{number_field, parse_iso_millis, parse_record, string_field};
use crate::tokenize;
use crate::write;
use crate::{SessionGraphError, SessionGraphQuery};

/// Default ceiling on one rendered snippet, in UTF-16 code units.
pub const DEFAULT_MAX_SNIPPET_CHARS: usize = 240;

const DEFAULT_PAGE_LIMIT: usize = 20;
const DEFAULT_DETAIL_LIMIT: usize = 50;
const MAX_LINEAGE_DEPTH: usize = 64;
const ID_CHUNK: usize = 500;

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
pub(crate) fn run_query(
    index_path: &Path,
    flock_db_path: Option<&Path>,
    request: &SessionGraphQuery,
) -> QResult<Value> {
    let op = request
        .operation
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("search");

    match op {
        "search" => {
            let connection = open_index(index_path)?;
            search(&connection, request)
        }
        "session" => {
            let connection = open_index(index_path)?;
            session(&connection, request)
        }
        "event" => {
            let connection = open_index(index_path)?;
            event(&connection, flock_db_path, request)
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
    if version != write::SCHEMA_VERSION {
        return Err(corrupt(format!(
            "the session-graph index at \"{}\" is schema version {version}; expected {}",
            index_path.display(),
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
    left.partial_cmp(&right).unwrap_or(Ordering::Equal)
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
    if let Some(kinds) = &request.kinds {
        if kinds.is_empty() {
            return Ok(search_result(Vec::new(), 0, false));
        }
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
// session
// ---------------------------------------------------------------------------------------------

fn session(connection: &Connection, request: &SessionGraphQuery) -> QResult<Value> {
    let id = resolve_session_id(
        connection,
        request.session_id.as_deref().unwrap_or(""),
        SessionReference::Read,
    )?;
    let summary = read_session_row(connection, &id)?;
    let limit = request.limit.unwrap_or(DEFAULT_DETAIL_LIMIT);
    let offset = request.offset.unwrap_or(0);
    let total = count(
        connection,
        "SELECT count(*) FROM entry WHERE session_id = ?1",
        params![id],
    )?;

    let mut entries: Vec<Value> = Vec::new();
    if limit > 0 {
        let mut statement = connection
            .prepare(
                "SELECT seq, time, kind, turn, text, clipped FROM entry
                  WHERE session_id = ?1 ORDER BY seq ASC LIMIT ?2 OFFSET ?3",
            )
            .map_err(|error| corrupt(format!("session entries: {error}")))?;
        let rows = statement
            .query_map(params![id, as_sql_int(limit), as_sql_int(offset)], |row| {
                Ok((
                    row.get::<_, i64>(0)?,
                    row.get::<_, i64>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, Option<i64>>(3)?,
                    row.get::<_, String>(4)?,
                    row.get::<_, i64>(5)? != 0,
                ))
            })
            .map_err(|error| corrupt(format!("session entries: {error}")))?;
        for row in rows {
            let (seq, time, kind, turn, text, clipped) =
                row.map_err(|error| corrupt(format!("session entries: {error}")))?;
            validate_kind(&kind)?;
            entries.push(entry_json(seq, time, &kind, turn, &text, clipped));
        }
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

    let truncated = total > offset as i64 + entries.len() as i64;
    let mut map = Map::new();
    map.insert("operation".to_owned(), json!("session"));
    map.insert("session".to_owned(), session_summary_json(&summary));
    map.insert("entries".to_owned(), Value::Array(entries));
    map.insert("children".to_owned(), Value::Array(children));
    map.insert("truncated".to_owned(), json!(truncated));
    Ok(Value::Object(map))
}

fn entry_json(
    seq: i64,
    time: i64,
    kind: &str,
    turn: Option<i64>,
    text: &str,
    clipped: bool,
) -> Value {
    let mut map = Map::new();
    map.insert("seq".to_owned(), json!(seq));
    map.insert("time".to_owned(), json!(time));
    map.insert("kind".to_owned(), json!(kind));
    if let Some(turn) = turn {
        map.insert("turn".to_owned(), json!(turn));
    }
    map.insert("text".to_owned(), json!(text));
    map.insert("clipped".to_owned(), json!(clipped));
    Value::Object(map)
}

// ---------------------------------------------------------------------------------------------
// event
// ---------------------------------------------------------------------------------------------

fn event(
    connection: &Connection,
    flock_db_path: Option<&Path>,
    request: &SessionGraphQuery,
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
                ("workspaces", json!(0)),
                ("bytes", json!(0)),
            ]))
        }
    };
    let connection = open_index(index_path)?;
    let sessions = count(&connection, "SELECT count(*) FROM session", [])?;
    let live_sessions = count(
        &connection,
        "SELECT count(*) FROM session WHERE source_path LIKE ?1",
        params![format!("{}%", write::LIVE_SOURCE_PREFIX)],
    )?;
    let entries = count(&connection, "SELECT count(*) FROM entry", [])?;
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

    let mut map = Map::new();
    map.insert("operation".to_owned(), json!("status"));
    map.insert("indexed".to_owned(), json!(true));
    map.insert("indexPath".to_owned(), json!(index_path.to_string_lossy()));
    map.insert("sessions".to_owned(), json!(sessions));
    map.insert("liveSessions".to_owned(), json!(live_sessions));
    map.insert("entries".to_owned(), json!(entries));
    map.insert("workspaces".to_owned(), json!(workspaces));
    if let Some(indexed_at) = indexed_at_num {
        map.insert("indexedAt".to_owned(), json!(indexed_at));
    }
    map.insert("bytes".to_owned(), json!(bytes));
    Ok(Value::Object(map))
}

struct TouchedAgg {
    count: usize,
    last_at: i64,
    session_ids: BTreeSet<String>,
    tools: BTreeSet<String>,
}

/// Extract files/paths touched by indexed tool calls across matching sessions.
fn touched(connection: &Connection, request: &SessionGraphQuery) -> QResult<Value> {
    let mut filters: Vec<String> = vec!["e.kind = 'tool'".to_owned()];
    let mut values: Vec<SqlValue> = Vec::new();

    if let Some(session_id) = &request.session_id {
        let resolved = resolve_session_id(connection, session_id, SessionReference::SearchFilter)?;
        filters.push("e.session_id = ?".to_owned());
        values.push(SqlValue::Text(resolved));
    }
    if let Some((clause, val)) = workspace_clause("s.workspace", request.workspace.as_deref()) {
        filters.push(clause);
        values.push(SqlValue::Text(val));
    }
    if let Some(source) = request.source.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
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

    let path_filter = request
        .query
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_ascii_lowercase);

    let mut agg: HashMap<String, TouchedAgg> = HashMap::new();
    for row in rows {
        let (session_id, time, text) = row.map_err(|error| corrupt(format!("touched: {error}")))?;
        let (tool_name, paths) = extract_touched_paths(&text);
        for path in paths {
            if let Some(ref filter) = path_filter {
                if !path.to_ascii_lowercase().contains(filter) {
                    continue;
                }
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

fn extract_touched_paths(tool_text: &str) -> (String, Vec<String>) {
    let trimmed = tool_text.trim();
    let (tool_name, rest) = match trimmed.split_once(char::is_whitespace) {
        Some((name, args)) => (name.to_owned(), args.trim()),
        None => return (trimmed.to_owned(), Vec::new()),
    };

    let mut paths = Vec::new();
    if let Ok(Value::Object(obj)) = serde_json::from_str::<Value>(rest) {
        for key in [
            "path",
            "Path",
            "file_path",
            "filePath",
            "TargetFile",
            "target_file",
            "filename",
            "file",
            "Directory",
            "directory",
            "SearchDirectory",
            "AbsolutePath",
        ] {
            if let Some(raw) = obj.get(key).and_then(Value::as_str) {
                let cleaned = raw.trim().trim_matches('"').trim();
                if !cleaned.is_empty() {
                    paths.push(cleaned.to_owned());
                }
            }
        }
    }

    // Also parse `apply_patch` markers if present.
    for line in rest.lines() {
        let l = line.trim();
        for prefix in ["*** Update File: ", "*** Add File: ", "*** Delete File: "] {
            if let Some(p) = l.strip_prefix(prefix) {
                let p = p.trim();
                if !p.is_empty() {
                    paths.push(p.to_owned());
                }
            }
        }
    }

    (tool_name, paths)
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
        "user" | "assistant" | "tool" | "title" | "session_link" => Ok(()),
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

    Ok(parse_raw_events(&text, &source_kind))
}

fn parse_raw_events(text: &str, source_kind: &str) -> RawLog {
    let lines: Vec<&str> = text.split('\n').collect();
    let first = lines.iter().position(|line| !line.trim().is_empty());
    let mut start = 0usize;
    if source_kind == "dsh" {
        if let Some(first_idx) = first {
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
    if let Some(span) = anchor {
        if span.end > end {
            start = span.start;
            end = (span.start + cap).min(text.len());
        }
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
    use super::workspace_clause;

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
}
