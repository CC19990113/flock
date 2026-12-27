//! Schema-aware statements shared by discovery, raw events and work records.

use super::snapshot::{SourceFiles, open_copy, retry_busy};
use super::{
    EventParser, Message, ZCodeDbError, ZCodeDbSession, ZCodeDbSnapshot, first_non_empty,
    is_hidden_runtime_message,
};
use crate::layout::normalize_workspace_path;
use rusqlite::{Connection, Row, types::ValueRef};
use serde_json::Value;
use std::collections::{HashMap, HashSet};
use std::path::Path;

const MAX_JSON_BYTES: usize = 256 * 1024;

struct Columns(HashSet<String>);

impl Columns {
    fn probe(conn: &Connection, table: &str) -> Result<Self, ZCodeDbError> {
        let mut stmt = conn.prepare(&format!("PRAGMA table_info({table})"))?;
        let rows = stmt.query_map([], |row| Ok(row.get::<_, String>(1)?.to_ascii_lowercase()))?;
        Ok(Self(rows.collect::<rusqlite::Result<_>>()?))
    }

    // Only adapter-owned identifiers are interpolated, never names read from the file.
    fn expr(&self, alias: &str, column: &str) -> String {
        if self.0.contains(column) {
            format!("{alias}.{column}")
        } else {
            "NULL".to_owned()
        }
    }

    fn require(&self, table: &str, required: &[&str], version: i64) -> Result<(), ZCodeDbError> {
        for &name in required {
            if !self.0.contains(name) {
                return Err(ZCodeDbError::Schema(format!(
                    "missing {table}.{name} (user_version={version})"
                )));
            }
        }
        Ok(())
    }
}

pub(crate) struct Reader<'a> {
    conn: &'a Connection,
    files: SourceFiles,
    pub(crate) user_version: i64,
    session: Columns,
    message: Columns,
    part: Columns,
}

pub(crate) fn with_snapshot<T>(
    db: &Path,
    mut read: impl FnMut(&Reader<'_>) -> Result<T, ZCodeDbError>,
) -> Result<T, ZCodeDbError> {
    let (mut conn, files) = retry_busy(|| open_copy(db))?;
    retry_busy(|| {
        let tx = conn.transaction()?;
        let reader = Reader {
            conn: &tx,
            files,
            user_version: tx.query_row("PRAGMA user_version", [], |row| row.get(0))?,
            session: Columns::probe(&tx, "session")?,
            message: Columns::probe(&tx, "message")?,
            part: Columns::probe(&tx, "part")?,
        };
        let result = read(&reader)?;
        tx.commit()?;
        Ok(result)
    })
}

pub(super) struct SessionRow {
    pub session: ZCodeDbSession,
    pub directory: String,
    pub path: String,
    pub owner: String,
}

fn text(row: &Row<'_>, i: usize) -> rusqlite::Result<Option<String>> {
    Ok(match row.get_ref(i)? {
        ValueRef::Null => None,
        ValueRef::Text(bytes) | ValueRef::Blob(bytes) => {
            std::str::from_utf8(bytes).ok().map(str::to_owned)
        }
        ValueRef::Integer(n) => Some(n.to_string()),
        ValueRef::Real(n) => Some(n.to_string()),
    })
}

impl Reader<'_> {
    fn session_rows(&self, id: Option<&str>) -> Result<Vec<SessionRow>, ZCodeDbError> {
        self.session
            .require("session", &["id"], self.user_version)?;
        let columns = [
            "directory",
            "path",
            "owner_project_path",
            "title",
            "task_type",
        ]
        .map(|name| format!("{} AS {name}", self.session.expr("s", name)))
        .join(", ");
        let sql = format!(
            "SELECT s.id, {columns}, zcode_epoch_ms({created}) AS created_ms,
                    zcode_epoch_ms({updated}) AS updated_ms
             FROM session s WHERE {deleted} IS NULL {filter} ORDER BY updated_ms DESC, s.id",
            created = self.session.expr("s", "time_created"),
            updated = self.session.expr("s", "time_updated"),
            deleted = self.session.expr("s", "time_deleted"),
            filter = if id.is_some() { "AND s.id = ?1" } else { "" },
        );
        let mut stmt = self.conn.prepare_cached(&sql)?;
        let mut rows = stmt.query(rusqlite::params_from_iter(id))?;
        let mut result = Vec::new();
        while let Some(row) = rows.next()? {
            let directory = text(row, 1)?.unwrap_or_default();
            let path = text(row, 2)?.unwrap_or_default();
            let owner = text(row, 3)?.unwrap_or_default();
            let cwd = first_non_empty(&[&directory, &owner, &path]).unwrap_or_default();
            let session = ZCodeDbSession {
                id: text(row, 0)?.unwrap_or_default(),
                cwd: normalize_workspace_path(&cwd),
                title: text(row, 4)?.filter(|s| !s.trim().is_empty()),
                task_type: text(row, 5)?,
                time_created: row.get(6)?,
                time_updated: row.get(7)?,
                model: None,
            };
            result.push(SessionRow {
                session,
                directory,
                path,
                owner,
            });
        }
        Ok(result)
    }

    pub(super) fn session(&self, id: &str) -> Result<Option<SessionRow>, ZCodeDbError> {
        Ok(self.session_rows(Some(id))?.into_iter().next())
    }

    pub(crate) fn snapshot(&self) -> Result<ZCodeDbSnapshot, ZCodeDbError> {
        let (size_bytes, mtime_ms) = self.files.watermark();
        Ok(ZCodeDbSnapshot {
            sessions: self
                .session_rows(None)?
                .into_iter()
                .map(|r| r.session)
                .collect(),
            size_bytes,
            mtime_ms,
        })
    }

    pub(crate) fn check_events(&self) -> Result<(), ZCodeDbError> {
        self.message
            .require("message", &["id", "session_id", "data"], self.user_version)?;
        self.part
            .require("part", &["message_id", "data"], self.user_version)
    }

    fn part_join(&self) -> &'static str {
        if self.part.0.contains("session_id") {
            "p.message_id = m.id AND p.session_id = m.session_id"
        } else {
            "p.message_id = m.id"
        }
    }

    /// Order the header before its parts without duplicating the message JSON
    /// for every part. Index one part at a time, retaining only bounded text.
    pub(super) fn visit_messages(
        &self,
        id: &str,
        parser: &mut EventParser,
    ) -> Result<(), ZCodeDbError> {
        self.check_events()?;
        let sql = format!(
            "SELECT m.id AS mid, COALESCE(CAST({ms} AS INTEGER), 0) AS mseq,
                    zcode_epoch_ms({mt}) AS mtime, 0 AS is_part, 0 AS pseq, 0 AS ptime,
                    NULL AS pid, {message}, octet_length(m.data) > {MAX_JSON_BYTES}
             FROM message m WHERE m.session_id = ?1
             UNION ALL
             SELECT m.id, COALESCE(CAST({ms} AS INTEGER), 0), zcode_epoch_ms({mt}), 1,
                    COALESCE(CAST({ps} AS INTEGER), 0), zcode_epoch_ms({pt}),
                    {pid}, {part}, octet_length(p.data) > {MAX_JSON_BYTES}
             FROM part p JOIN message m ON {join} WHERE m.session_id = ?1
             ORDER BY mseq, mtime, mid, is_part, pseq, ptime, pid",
            ms = self.message.expr("m", "sequence"),
            mt = self.message.expr("m", "time_created"),
            ps = self.part.expr("p", "sequence"),
            pt = self.part.expr("p", "time_created"),
            pid = self.part.expr("p", "id"),
            join = self.part_join(),
            message = bounded_data("m"),
            part = bounded_data("p"),
        );
        let mut stmt = self.conn.prepare_cached(&sql)?;
        let mut rows = stmt.query([id])?;
        let mut current: Option<Message> = None;
        while let Some(row) = rows.next()? {
            let is_part: bool = row.get(3)?;
            if !is_part {
                if let Some(msg) = current.take() {
                    parser.finish_message(msg);
                    if parser.raw.is_some() {
                        return Ok(());
                    }
                }
            } else if current.is_none() {
                continue;
            }
            if row.get::<_, Option<bool>>(8)?.unwrap_or(false) {
                parser.out.clipped_rows += 1;
                if let Some(msg) = current.as_mut() {
                    msg.clipped = true;
                }
                continue;
            }
            let Some(data) = json_data(row, 7)? else {
                parser.out.malformed_rows += 1;
                continue;
            };
            if let Some(msg) = current.as_mut() {
                parser.push_part(msg, row.get(5)?, data);
                if parser.raw.is_some() {
                    return Ok(());
                }
            } else {
                current = Message::new(data, row.get(2)?);
            }
        }
        if let Some(msg) = current {
            parser.finish_message(msg);
        }
        Ok(())
    }

    pub(crate) fn summaries(&self) -> Result<HashMap<String, String>, ZCodeDbError> {
        self.check_events()?;
        let sql = format!(
            "SELECT m.session_id, {message}, {part} FROM part p JOIN message m ON {join}
             ORDER BY zcode_epoch_ms({pt}) DESC, {seq} DESC",
            message = bounded_data("m"),
            part = bounded_data("p"),
            join = self.part_join(),
            pt = self.part.expr("p", "time_created"),
            seq = self.part.expr("p", "sequence"),
        );
        let mut stmt = self.conn.prepare(&sql)?;
        let mut rows = stmt.query([])?;
        let mut result = HashMap::new();
        while let Some(row) = rows.next()? {
            if let Some(id) = text(row, 0)?
                && !result.contains_key(&id)
                && let Some(msg) = json_data(row, 1)?
                && msg.get("role").and_then(Value::as_str) == Some("assistant")
                && !is_hidden_runtime_message(&msg)
                && let Some(part) = json_data(row, 2)?
                && let Some(text) = super::visible_text(&part)
            {
                result.insert(id, text.chars().take(160).collect());
            }
        }
        Ok(result)
    }
}

// octet_length uses the record header for TEXT/BLOB columns, including UTF-8
// and embedded NULs. Never hand partial JSON to the parser or sorter.
fn bounded_data(alias: &str) -> String {
    format!("CASE WHEN octet_length({alias}.data) <= {MAX_JSON_BYTES} THEN {alias}.data END")
}

fn json_data(row: &Row<'_>, i: usize) -> rusqlite::Result<Option<Value>> {
    Ok(match row.get_ref(i)? {
        ValueRef::Text(b) | ValueRef::Blob(b) => serde_json::from_slice::<Value>(b)
            .ok()
            .filter(Value::is_object),
        _ => None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn transaction_keeps_both_sessions_on_the_original_copy() {
        let tmp = tempfile::tempdir().unwrap();
        let db = tmp.path().join("db.sqlite");
        let writer = Connection::open(&db).unwrap();
        writer.execute_batch(r#"
            CREATE TABLE session(id TEXT PRIMARY KEY);
            CREATE TABLE message(id TEXT PRIMARY KEY, session_id TEXT, data TEXT);
            CREATE TABLE part(message_id TEXT, data TEXT);
            INSERT INTO session VALUES ('s1'),('s2');
            INSERT INTO message VALUES ('a','s1','{"role":"user"}'),('b','s2','{"role":"user"}');
            INSERT INTO part VALUES ('a','{"type":"text","text":"first"}'),('b','{"type":"text","text":"second"}');
        "#).unwrap();

        let copy = with_snapshot(&db, |reader| {
            assert!(!reader.conn.is_autocommit());
            let copy = std::path::PathBuf::from(reader.conn.path().unwrap());
            assert_ne!(copy, db);
            let sessions = reader.snapshot()?.sessions;
            assert_eq!(sessions.len(), 2);
            let limits = flock_sessiongraph::ParseLimits {
                max_entry_chars: 100,
                tool_call_chars: 100,
            };
            for (s, text) in sessions.iter().zip(["first", "second"]) {
                let parsed = reader.index_session(s, limits)?;
                assert_eq!(parsed.first_user_text.as_deref(), Some(text));
                if text == "first" {
                    writer.execute("DELETE FROM part", [])?;
                }
            }
            assert!(!reader.conn.is_autocommit());
            Ok(copy)
        })
        .unwrap();
        assert!(!copy.parent().unwrap().exists());
    }
}
