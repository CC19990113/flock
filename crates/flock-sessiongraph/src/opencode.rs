//! Read-only scanner, parser, and raw-event reader for OpenCode SQLite storage
//! (`~/.local/share/opencode/opencode.db`).

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

use rusqlite::{params, Connection, OpenFlags, OptionalExtension};
use serde_json::{json, Value};

use crate::parse::{
    argument_text, fallback_title_from_text, parse_record, push_entry, push_title_entry,
    string_field, ParseLimits, ParsedEntry, ParsedSession,
};
use crate::scan::{DiscoveredPayload, DiscoveredSession, SessionSourceScanner};
use crate::SessionGraphConfig;

/// Synthetic source path prefix for OpenCode sessions stored in `opencode.db`.
pub const OPENCODE_SOURCE_PREFIX: &str = "opencode-db://";

/// Versioned size offset so `opencode` rows have a stable non-zero size watermark.
const OPENCODE_SCHEMA_TAG: i64 = 1_000_000_000;

/// Built-in read-only scanner for OpenCode's `opencode.db`.
#[derive(Debug, Default, Clone, Copy)]
pub struct OpenCodeScanner;

impl SessionSourceScanner for OpenCodeScanner {
    fn source_id(&self) -> &'static str {
        "opencode"
    }

    fn display_name(&self) -> &'static str {
        "OpenCode"
    }

    fn root_path(&self, config: &SessionGraphConfig) -> Option<PathBuf> {
        config.opencode_db_path.clone()
    }

    fn scan(&self, config: &SessionGraphConfig) -> Vec<DiscoveredSession> {
        let Some(db_path) = config.opencode_db_path.as_deref() else {
            return Vec::new();
        };
        scan_opencode_sessions(db_path)
    }

    fn parse(
        &self,
        discovered: &DiscoveredSession,
        limits: &ParseLimits,
    ) -> Result<ParsedSession, String> {
        match &discovered.payload {
            DiscoveredPayload::OpenCodeSession {
                db_path,
                session_id,
            } => parse_opencode_session(db_path, session_id, limits),
            _ => Err("invalid payload for opencode scanner".to_owned()),
        }
    }
}

/// Discover all sessions in `opencode.db` using a strictly read-only SQLite connection.
pub fn scan_opencode_sessions(db_path: &Path) -> Vec<DiscoveredSession> {
    if !db_path.is_file() {
        return Vec::new();
    }
    let Ok(conn) = open_opencode_ro(db_path) else {
        return Vec::new();
    };
    if !has_table(&conn, "session") {
        return Vec::new();
    }

    let msg_stats = query_session_stats(&conn, "message");
    let part_stats = query_session_stats(&conn, "part");

    let Ok(mut stmt) = conn.prepare(
        "SELECT id, directory, title, time_created, time_updated
           FROM session
          ORDER BY time_updated DESC, id ASC",
    ) else {
        return Vec::new();
    };

    let Ok(rows) = stmt.query_map([], |row| {
        Ok((
            row.get::<_, String>(0)?,
            row.get::<_, String>(1)?,
            row.get::<_, String>(2)?,
            row.get::<_, i64>(3)?,
            row.get::<_, i64>(4)?,
        ))
    }) else {
        return Vec::new();
    };

    let session_dir = db_path
        .parent()
        .map(Path::to_path_buf)
        .unwrap_or_else(|| PathBuf::from("."));

    let mut found = Vec::new();
    for (id, directory, title, created_raw, updated_raw) in rows.flatten() {
        let trimmed_id = id.trim();
        if trimmed_id.is_empty() {
            continue;
        }
        let created_at = normalize_opencode_ms(created_raw);
        let updated_at = normalize_opencode_ms(updated_raw);
        let (msg_count, msg_max, msg_len) = msg_stats.get(trimmed_id).copied().unwrap_or((0, 0, 0));
        let (part_count, part_max, part_len) =
            part_stats.get(trimmed_id).copied().unwrap_or((0, 0, 0));

        let mtime = updated_at
            .max(created_at)
            .max(normalize_opencode_ms(msg_max))
            .max(normalize_opencode_ms(part_max));
        let size = OPENCODE_SCHEMA_TAG
            + title.len() as i64
            + msg_count * 16
            + msg_len
            + part_count * 32
            + part_len;

        found.push(DiscoveredSession {
            source: "opencode",
            source_path: format!("{OPENCODE_SOURCE_PREFIX}{trimmed_id}"),
            session_dir: session_dir.clone(),
            file_path: db_path.to_path_buf(),
            workspace_fallback: directory.trim().to_owned(),
            id_fallback: trimmed_id.to_owned(),
            mtime,
            size,
            payload: DiscoveredPayload::OpenCodeSession {
                db_path: db_path.to_path_buf(),
                session_id: trimmed_id.to_owned(),
            },
        });
    }

    found
}

/// Read and normalize one OpenCode session (`session` + `message` + `part`) from `opencode.db`.
pub fn parse_opencode_session(
    db_path: &Path,
    session_id: &str,
    limits: &ParseLimits,
) -> Result<ParsedSession, String> {
    let conn = open_opencode_ro(db_path)?;
    let session_row: Option<(Option<String>, String, String, i64, i64)> = conn
        .query_row(
            "SELECT parent_id, directory, title, time_created, time_updated
               FROM session
              WHERE id = ?1",
            params![session_id],
            |row| {
                Ok((
                    row.get(0)?,
                    row.get(1)?,
                    row.get(2)?,
                    row.get(3)?,
                    row.get(4)?,
                ))
            },
        )
        .optional()
        .map_err(|e| format!("read opencode session {session_id}: {e}"))?;

    let Some((parent_raw, directory, raw_title, created_raw, updated_raw)) = session_row else {
        return Err(format!("opencode session {session_id} no longer exists"));
    };

    let created_at = normalize_opencode_ms(created_raw);
    let mut last_at = normalize_opencode_ms(updated_raw).max(created_at);
    let parent_session = parent_raw
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty());
    let cwd = directory.trim().to_owned();

    let messages = load_opencode_messages(&conn, session_id)?;
    let parts_by_msg = load_opencode_parts(&conn, session_id)?;

    let mut entries: Vec<ParsedEntry> = Vec::new();
    let mut turns = 0i64;
    let mut seq = 0i64;
    let mut first_user_text: Option<String> = None;

    for msg in &messages {
        let msg_time = normalize_opencode_ms(msg.time_created);
        if msg_time > last_at {
            last_at = msg_time;
        }
        let msg_val = parse_record(&msg.data);
        let role = msg_val
            .as_ref()
            .and_then(|v| string_field(v, "role"))
            .unwrap_or("assistant");
        let is_user = role == "user";
        if is_user {
            turns += 1;
        }
        let turn_opt = if turns > 0 { Some(turns) } else { None };

        let Some(parts) = parts_by_msg.get(&msg.id) else {
            seq += 1;
            continue;
        };

        for part in parts {
            seq += 1;
            let part_time = normalize_opencode_ms(part.time_created).max(msg_time);
            if part_time > last_at {
                last_at = part_time;
            }
            let Some(part_val) = parse_record(&part.data) else {
                continue;
            };
            match string_field(&part_val, "type").unwrap_or("") {
                "text" => {
                    let Some(text) = string_field(&part_val, "text") else {
                        continue;
                    };
                    if text.trim().is_empty() {
                        continue;
                    }
                    if is_user && first_user_text.is_none() {
                        first_user_text = Some(text.to_owned());
                    }
                    push_entry(
                        &mut entries,
                        if is_user { "user" } else { "assistant" },
                        text.to_owned(),
                        seq,
                        part_time,
                        turn_opt,
                        limits.max_entry_chars,
                    );
                }
                "tool" => {
                    let tool_name = string_field(&part_val, "tool").unwrap_or("tool");
                    let state_obj = part_val.get("state");
                    let input_text = argument_text(state_obj.and_then(|s| s.get("input")));
                    let output_text = state_obj
                        .and_then(|s| s.get("output"))
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .unwrap_or("");
                    let mut combined = if input_text.is_empty() {
                        tool_name.to_owned()
                    } else {
                        format!("{tool_name} {input_text}")
                    };
                    if !output_text.is_empty() {
                        combined.push(' ');
                        combined.push_str(output_text);
                    }
                    push_entry(
                        &mut entries,
                        "tool",
                        combined,
                        seq,
                        part_time,
                        turn_opt,
                        limits.tool_call_chars,
                    );
                }
                // `reasoning`, `step-start`, `step-finish`, etc. stay out of FTS body.
                _ => {}
            }
        }
    }

    let title = if !raw_title.trim().is_empty() {
        Some(raw_title.trim().to_owned())
    } else {
        first_user_text.as_deref().and_then(fallback_title_from_text)
    };
    push_title_entry(
        &mut entries,
        &title,
        seq + 1,
        last_at,
        limits.max_entry_chars,
    );

    Ok(ParsedSession {
        id: session_id.to_owned(),
        cwd,
        created_at,
        last_at,
        title,
        parent_session,
        origin: Some("opencode".to_owned()),
        agent_preset: None,
        turns,
        entries,
    })
}

/// Read raw events from `opencode.db` for `event` / `trace` queries.
pub(crate) fn read_opencode_raw_events(
    db_path: &Path,
    session_id: &str,
) -> Result<Vec<(i64, i64, String, Value)>, String> {
    let conn = open_opencode_ro(db_path)?;
    let messages = load_opencode_messages(&conn, session_id)?;
    let parts_by_msg = load_opencode_parts(&conn, session_id)?;

    let mut out = Vec::new();
    let mut seq = 0i64;
    for msg in &messages {
        let msg_time = normalize_opencode_ms(msg.time_created);
        let msg_val = parse_record(&msg.data).unwrap_or_else(|| json!({}));
        let role = string_field(&msg_val, "role").unwrap_or("assistant");

        let Some(parts) = parts_by_msg.get(&msg.id) else {
            seq += 1;
            let event_type = format!("opencode/{role}");
            out.push((
                seq,
                msg_time,
                event_type.clone(),
                json!({
                    "seq": seq,
                    "time": msg_time,
                    "type": event_type,
                    "data": {
                        "messageId": msg.id,
                        "role": role,
                        "message": msg_val,
                    }
                }),
            ));
            continue;
        };

        for part in parts {
            seq += 1;
            let part_time = normalize_opencode_ms(part.time_created).max(msg_time);
            let part_val = parse_record(&part.data).unwrap_or_else(|| json!({}));
            let ptype = string_field(&part_val, "type").unwrap_or("part");
            let event_type = format!("opencode/{role}/{ptype}");
            out.push((
                seq,
                part_time,
                event_type.clone(),
                json!({
                    "seq": seq,
                    "time": part_time,
                    "type": event_type,
                    "data": {
                        "messageId": msg.id,
                        "partId": part.id,
                        "role": role,
                        "part": part_val,
                    }
                }),
            ));
        }
    }

    Ok(out)
}

#[derive(Debug, Clone)]
pub(crate) struct OpenCodeMessageRow {
    pub id: String,
    pub time_created: i64,
    pub data: String,
}

#[derive(Debug, Clone)]
pub(crate) struct OpenCodePartRow {
    pub id: String,
    pub message_id: String,
    pub time_created: i64,
    pub data: String,
}

pub(crate) fn load_opencode_session_messages_and_parts(
    db_path: &Path,
    session_id: &str,
) -> Result<(Vec<OpenCodeMessageRow>, HashMap<String, Vec<OpenCodePartRow>>), String> {
    let conn = open_opencode_ro(db_path)?;
    let messages = load_opencode_messages(&conn, session_id)?;
    let parts = load_opencode_parts(&conn, session_id)?;
    Ok((messages, parts))
}

pub(crate) fn opencode_session_exists(db_path: &Path, session_id: &str) -> bool {
    if !db_path.is_file() {
        return false;
    }
    let Ok(conn) = open_opencode_ro(db_path) else {
        return false;
    };
    if !has_table(&conn, "session") {
        return false;
    }
    conn.query_row(
        "SELECT 1 FROM session WHERE id = ?1 LIMIT 1",
        params![session_id],
        |_| Ok(()),
    )
    .optional()
    .ok()
    .flatten()
    .is_some()
}

fn load_opencode_messages(
    conn: &Connection,
    session_id: &str,
) -> Result<Vec<OpenCodeMessageRow>, String> {
    if !has_table(conn, "message") {
        return Ok(Vec::new());
    }
    let mut stmt = conn
        .prepare(
            "SELECT id, time_created, data
               FROM message
              WHERE session_id = ?1
              ORDER BY time_created ASC, id ASC",
        )
        .map_err(|e| format!("query opencode messages {session_id}: {e}"))?;

    let rows = stmt
        .query_map(params![session_id], |row| {
            Ok(OpenCodeMessageRow {
                id: row.get(0)?,
                time_created: row.get(1)?,
                data: row.get(2)?,
            })
        })
        .map_err(|e| format!("iterate opencode messages {session_id}: {e}"))?;

    let mut out = Vec::new();
    for row in rows {
        out.push(row.map_err(|e| format!("row opencode message {session_id}: {e}"))?);
    }
    Ok(out)
}

fn load_opencode_parts(
    conn: &Connection,
    session_id: &str,
) -> Result<HashMap<String, Vec<OpenCodePartRow>>, String> {
    if !has_table(conn, "part") {
        return Ok(HashMap::new());
    }
    let mut stmt = conn
        .prepare(
            "SELECT id, message_id, time_created, data
               FROM part
              WHERE session_id = ?1
              ORDER BY time_created ASC, id ASC",
        )
        .map_err(|e| format!("query opencode parts {session_id}: {e}"))?;

    let rows = stmt
        .query_map(params![session_id], |row| {
            Ok(OpenCodePartRow {
                id: row.get(0)?,
                message_id: row.get(1)?,
                time_created: row.get(2)?,
                data: row.get(3)?,
            })
        })
        .map_err(|e| format!("iterate opencode parts {session_id}: {e}"))?;

    let mut by_msg: HashMap<String, Vec<OpenCodePartRow>> = HashMap::new();
    for row in rows {
        let part = row.map_err(|e| format!("row opencode part {session_id}: {e}"))?;
        by_msg.entry(part.message_id.clone()).or_default().push(part);
    }
    Ok(by_msg)
}

fn query_session_stats(conn: &Connection, table: &str) -> HashMap<String, (i64, i64, i64)> {
    let mut map = HashMap::new();
    if !has_table(conn, table) {
        return map;
    }
    let sql = format!(
        "SELECT session_id,
                COUNT(*),
                COALESCE(MAX(time_updated), 0),
                COALESCE(SUM(LENGTH(data)), 0)
           FROM {table}
          GROUP BY session_id"
    );
    let Ok(mut stmt) = conn.prepare(&sql) else {
        return map;
    };
    let Ok(rows) = stmt.query_map([], |row| {
        Ok((
            row.get::<_, String>(0)?,
            row.get::<_, i64>(1)?,
            row.get::<_, i64>(2)?,
            row.get::<_, i64>(3)?,
        ))
    }) else {
        return map;
    };
    for (sid, count, max_at, sum_len) in rows.flatten() {
        map.insert(sid, (count, max_at, sum_len));
    }
    map
}

pub(crate) fn normalize_opencode_ms(ts: i64) -> i64 {
    if ts > 0 && ts < 10_000_000_000 {
        ts.saturating_mul(1000)
    } else {
        ts
    }
}

fn has_table(conn: &Connection, table_name: &str) -> bool {
    conn.query_row(
        "SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = ?1 LIMIT 1",
        params![table_name],
        |_| Ok(()),
    )
    .optional()
    .ok()
    .flatten()
    .is_some()
}

fn open_opencode_ro(path: &Path) -> Result<Connection, String> {
    let conn = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .map_err(|e| format!("open {} read-only: {e}", path.display()))?;
    let _ = conn.busy_timeout(Duration::from_millis(2000));
    Ok(conn)
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    const LIMITS: ParseLimits = ParseLimits {
        max_entry_chars: 4_000,
        tool_call_chars: 2_000,
    };

    fn create_sample_opencode_db(path: &Path) {
        let conn = Connection::open(path).unwrap();
        conn.execute_batch(
            "CREATE TABLE project (id TEXT PRIMARY KEY, worktree TEXT NOT NULL, time_created INTEGER NOT NULL, time_updated INTEGER NOT NULL, sandboxes TEXT NOT NULL DEFAULT '[]');
             CREATE TABLE session (
               id TEXT PRIMARY KEY,
               project_id TEXT NOT NULL,
               workspace_id TEXT,
               parent_id TEXT,
               slug TEXT NOT NULL,
               directory TEXT NOT NULL,
               title TEXT NOT NULL,
               version TEXT NOT NULL,
               time_created INTEGER NOT NULL,
               time_updated INTEGER NOT NULL
             );
             CREATE TABLE message (
               id TEXT PRIMARY KEY,
               session_id TEXT NOT NULL,
               time_created INTEGER NOT NULL,
               time_updated INTEGER NOT NULL,
               data TEXT NOT NULL
             );
             CREATE TABLE part (
               id TEXT PRIMARY KEY,
               message_id TEXT NOT NULL,
               session_id TEXT NOT NULL,
               time_created INTEGER NOT NULL,
               time_updated INTEGER NOT NULL,
               data TEXT NOT NULL
             );",
        )
        .unwrap();

        conn.execute(
            "INSERT INTO session (id, project_id, parent_id, slug, directory, title, version, time_created, time_updated)
             VALUES (?1, 'proj-1', ?2, 'slug-1', '/Users/dev/flock', 'OpenCode 跨端测试', '1.0', 10000, 10500)",
            params!["ses_oc_1", Some("ses_oc_parent")],
        )
        .unwrap();

        conn.execute(
            "INSERT INTO message (id, session_id, time_created, time_updated, data)
             VALUES ('msg_1', 'ses_oc_1', 10100, 10100, ?1)",
            params![r#"{"role":"user","agent":"build"}"#],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO part (id, message_id, session_id, time_created, time_updated, data)
             VALUES ('prt_1', 'msg_1', 'ses_oc_1', 10110, 10110, ?1)",
            params![r#"{"type":"text","text":"帮我检查 OpenCode 会话检索"}"#],
        )
        .unwrap();

        conn.execute(
            "INSERT INTO message (id, session_id, time_created, time_updated, data)
             VALUES ('msg_2', 'ses_oc_1', 10200, 10500, ?1)",
            params![r#"{"role":"assistant","agent":"build"}"#],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO part (id, message_id, session_id, time_created, time_updated, data)
             VALUES ('prt_2', 'msg_2', 'ses_oc_1', 10210, 10210, ?1)",
            params![r#"{"type":"reasoning","text":"secret internal chain of thought"}"#],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO part (id, message_id, session_id, time_created, time_updated, data)
             VALUES ('prt_3', 'msg_2', 'ses_oc_1', 10300, 10300, ?1)",
            params![r#"{"type":"tool","tool":"read","callID":"call_1","state":{"status":"completed","input":{"filePath":"/Users/dev/flock/Cargo.toml"},"output":"[workspace]"}}"#],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO part (id, message_id, session_id, time_created, time_updated, data)
             VALUES ('prt_4', 'msg_2', 'ses_oc_1', 10400, 10400, ?1)",
            params![r#"{"type":"text","text":"已经检查完 Cargo.toml。"}"#],
        )
        .unwrap();
    }

    #[test]
    fn scans_parses_and_reads_raw_events_from_opencode_db() {
        let tmp = TempDir::new().unwrap();
        let db_path = tmp.path().join("opencode.db");
        create_sample_opencode_db(&db_path);

        let discovered = scan_opencode_sessions(&db_path);
        assert_eq!(discovered.len(), 1);
        assert_eq!(discovered[0].source, "opencode");
        assert_eq!(discovered[0].source_path, "opencode-db://ses_oc_1");
        assert_eq!(discovered[0].workspace_fallback, "/Users/dev/flock");

        let parsed = parse_opencode_session(&db_path, "ses_oc_1", &LIMITS).unwrap();
        assert_eq!(parsed.id, "ses_oc_1");
        assert_eq!(parsed.cwd, "/Users/dev/flock");
        assert_eq!(parsed.title.as_deref(), Some("OpenCode 跨端测试"));
        assert_eq!(parsed.parent_session.as_deref(), Some("ses_oc_parent"));
        assert_eq!(parsed.origin.as_deref(), Some("opencode"));
        assert_eq!(parsed.turns, 1);

        // Reasoning must NOT appear in FTS entries.
        assert!(!parsed
            .entries
            .iter()
            .any(|e| e.text.contains("secret internal chain of thought")));
        let kinds: Vec<&str> = parsed.entries.iter().map(|e| e.kind).collect();
        assert_eq!(kinds, vec!["user", "tool", "assistant", "title"]);
        assert!(parsed.entries[1].text.contains("read"));
        assert!(parsed.entries[1].text.contains("Cargo.toml"));

        let raw = read_opencode_raw_events(&db_path, "ses_oc_1").unwrap();
        assert_eq!(raw.len(), 4);
        assert_eq!(raw[0].2, "opencode/user/text");
        assert_eq!(raw[1].2, "opencode/assistant/reasoning");
        assert_eq!(raw[2].2, "opencode/assistant/tool");
        assert_eq!(raw[3].2, "opencode/assistant/text");
        // Verify seq alignment between FTS entries and raw events.
        assert_eq!(parsed.entries[1].seq, raw[2].0);
    }
}
