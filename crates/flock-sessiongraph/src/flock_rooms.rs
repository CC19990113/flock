//! Read-only scanner and parser for Flock room collaboration links (`$FLOCK_HOME/flock.db`).
//!
//! Indexes ONLY room titles and participating `(peer_id, session_id)` pointers (never message body
//! text) so cross-agent links are searchable by session ID without duplicating harness logs.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use rusqlite::{params, Connection, OpenFlags, OptionalExtension};

use crate::parse::{push_entry, push_title_entry, ParseLimits, ParsedEntry, ParsedSession};
use crate::scan::{DiscoveredPayload, DiscoveredSession, SessionSourceScanner};
use crate::SessionGraphConfig;

/// Synthetic source path prefix for Flock room entries in the sessiongraph index.
pub const FLOCK_ROOM_SOURCE_PREFIX: &str = "flock-room://";

/// Versioned size offset so existing `flock_rooms` rows incrementally reindex with resolved workspaces.
const FLOCK_ROOM_LINK_SCHEMA_TAG: i64 = 3_000_000_000;

/// Built-in read-only scanner for `$FLOCK_HOME/flock.db` `rooms` and `messages`.
#[derive(Debug, Default, Clone, Copy)]
pub struct FlockRoomsScanner;

impl SessionSourceScanner for FlockRoomsScanner {
    fn source_id(&self) -> &'static str {
        "flock_rooms"
    }

    fn display_name(&self) -> &'static str {
        "Flock Rooms"
    }

    fn root_path(&self, config: &SessionGraphConfig) -> Option<PathBuf> {
        config.flock_db_path.clone()
    }

    fn scan(&self, config: &SessionGraphConfig) -> Vec<DiscoveredSession> {
        let Some(db_path) = config.flock_db_path.as_deref() else {
            return Vec::new();
        };
        scan_flock_rooms(db_path)
    }

    fn parse(
        &self,
        discovered: &DiscoveredSession,
        limits: &ParseLimits,
    ) -> Result<ParsedSession, String> {
        match &discovered.payload {
            DiscoveredPayload::FlockRoom { db_path, room_id } => {
                parse_flock_room(db_path, room_id, limits)
            }
            _ => Err("invalid payload for flock_rooms scanner".to_owned()),
        }
    }
}

/// Discover all rooms in `flock.db` using a strictly read-only SQLite connection.
pub fn scan_flock_rooms(flock_db_path: &Path) -> Vec<DiscoveredSession> {
    if !flock_db_path.exists() {
        return Vec::new();
    }
    let Ok(conn) = open_flock_ro(flock_db_path) else {
        return Vec::new();
    };

    let mut deliv_stats: HashMap<String, (i64, i64)> = HashMap::new();
    if has_table(&conn, "deliveries") {
        if let Ok(mut dstmt) = conn.prepare(
            "SELECT room_id,
                    COUNT(DISTINCT NULLIF(TRIM(target_session), '')) AS distinct_targets,
                    COALESCE(MAX(updated_at), 0) AS max_deliv_at
               FROM deliveries
              GROUP BY room_id",
        ) {
            if let Ok(drows) = dstmt.query_map([], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, i64>(1)?,
                    row.get::<_, i64>(2)?,
                ))
            }) {
                for (room_id, count, max_at) in drows.flatten() {
                    deliv_stats.insert(room_id, (count, max_at));
                }
            }
        }
    }

    let Ok(mut stmt) = conn.prepare(
        "SELECT r.id, r.title, r.created_at, r.updated_at,
                COUNT(m.id) AS msg_count,
                COALESCE(MAX(m.created_at), r.updated_at) AS max_msg_at,
                COUNT(DISTINCT NULLIF(TRIM(m.from_session), '')) AS distinct_from_sessions
           FROM rooms r
           LEFT JOIN messages m ON m.room_id = r.id
          GROUP BY r.id
          ORDER BY r.updated_at DESC, r.id ASC",
    ) else {
        return Vec::new();
    };

    let Ok(rows) = stmt.query_map([], |row| {
        Ok((
            row.get::<_, String>(0)?,
            row.get::<_, String>(1)?,
            row.get::<_, i64>(2)?,
            row.get::<_, i64>(3)?,
            row.get::<_, i64>(4)?,
            row.get::<_, i64>(5)?,
            row.get::<_, i64>(6)?,
        ))
    }) else {
        return Vec::new();
    };

    let mut found = Vec::new();
    for row in rows.flatten() {
        let (
            room_id,
            title,
            _created_at,
            updated_at,
            msg_count,
            max_msg_at,
            distinct_from_sessions,
        ) = row;
        let (distinct_target_sessions, max_deliv_at) =
            deliv_stats.get(&room_id).copied().unwrap_or((0, 0));
        let resolved_workspace = resolve_room_workspace(&conn, &room_id);
        let mtime = updated_at.max(max_msg_at).max(max_deliv_at);
        let size = FLOCK_ROOM_LINK_SCHEMA_TAG
            .saturating_add(msg_count.saturating_mul(10_000))
            .saturating_add(
                distinct_from_sessions
                    .saturating_add(distinct_target_sessions)
                    .saturating_mul(100),
            )
            .saturating_add(title.len() as i64)
            .saturating_add(resolved_workspace.len() as i64);
        found.push(DiscoveredSession {
            source: "flock_rooms",
            source_path: format!("{FLOCK_ROOM_SOURCE_PREFIX}{room_id}"),
            session_dir: flock_db_path
                .parent()
                .unwrap_or_else(|| Path::new("."))
                .to_path_buf(),
            file_path: flock_db_path.to_path_buf(),
            workspace_fallback: resolved_workspace,
            id_fallback: room_id.clone(),
            mtime,
            size,
            payload: DiscoveredPayload::FlockRoom {
                db_path: flock_db_path.to_path_buf(),
                room_id,
            },
        });
    }
    found
}

/// Read one Flock room's title and participating `(peer_id, session_id)` links from `flock.db`.
/// Message content is intentionally NOT indexed here to avoid duplicating native harness logs.
pub fn parse_flock_room(
    flock_db_path: &Path,
    room_id: &str,
    limits: &ParseLimits,
) -> Result<ParsedSession, String> {
    let conn = open_flock_ro(flock_db_path)?;
    let room: Option<(String, i64, i64)> = conn
        .query_row(
            "SELECT title, created_at, updated_at FROM rooms WHERE id = ?1",
            params![room_id],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .optional()
        .map_err(|e| format!("read room {room_id}: {e}"))?;

    let Some((raw_title, created_at, updated_at)) = room else {
        return Err(format!("room {room_id} no longer exists"));
    };

    let mut stmt = conn
        .prepare(
            "SELECT from_peer, from_session, created_at
               FROM messages
              WHERE room_id = ?1
              ORDER BY created_at ASC, rowid ASC",
        )
        .map_err(|e| format!("query room messages {room_id}: {e}"))?;

    let rows = stmt
        .query_map(params![room_id], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, Option<String>>(1)?,
                row.get::<_, i64>(2)?,
            ))
        })
        .map_err(|e| format!("iterate room messages {room_id}: {e}"))?;

    let mut last_at = updated_at.max(created_at);
    let mut turns = 0i64;
    let mut seen_links: HashSet<(String, String)> = HashSet::new();
    let mut links: Vec<(String, String, i64)> = Vec::new();

    let mut record_link = |peer: &str, session: Option<&str>, seen_at: i64| {
        let peer_trimmed = peer.trim();
        let Some(sess_raw) = session else {
            return;
        };
        let sess_trimmed = sess_raw.trim();
        if peer_trimmed.is_empty() || sess_trimmed.is_empty() {
            return;
        }
        let key = (peer_trimmed.to_owned(), sess_trimmed.to_owned());
        if seen_links.insert(key.clone()) {
            links.push((key.0, key.1, seen_at));
        }
    };

    for row in rows {
        let (from_peer, from_session, msg_time) =
            row.map_err(|e| format!("row in room {room_id}: {e}"))?;
        if msg_time > last_at {
            last_at = msg_time;
        }
        turns += 1;
        record_link(&from_peer, from_session.as_deref(), msg_time);
    }

    if has_table(&conn, "deliveries") {
        let mut dstmt = conn
            .prepare(
                "SELECT target_peer, target_session, updated_at
                   FROM deliveries
                  WHERE room_id = ?1
                  ORDER BY created_at ASC, rowid ASC",
            )
            .map_err(|e| format!("query room deliveries {room_id}: {e}"))?;

        let drows = dstmt
            .query_map(params![room_id], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, Option<String>>(1)?,
                    row.get::<_, i64>(2)?,
                ))
            })
            .map_err(|e| format!("iterate room deliveries {room_id}: {e}"))?;

        for row in drows {
            let (target_peer, target_session, deliv_time) =
                row.map_err(|e| format!("delivery row in room {room_id}: {e}"))?;
            if deliv_time > last_at {
                last_at = deliv_time;
            }
            record_link(&target_peer, target_session.as_deref(), deliv_time);
        }
    }

    let mut entries: Vec<ParsedEntry> = Vec::new();
    let title = (!raw_title.trim().is_empty()).then(|| raw_title.trim().to_owned());
    push_title_entry(&mut entries, &title, 0, last_at, limits.max_entry_chars);

    for (idx, (peer_id, session_id, seen_at)) in links.into_iter().enumerate() {
        let seq = (idx + 1) as i64;
        push_entry(
            &mut entries,
            "session_link",
            format!("@{peer_id} {session_id}"),
            seq,
            seen_at,
            None,
            limits.max_entry_chars,
        );
    }

    let workspace = resolve_room_workspace(&conn, room_id);

    Ok(ParsedSession {
        id: room_id.to_owned(),
        cwd: workspace,
        created_at,
        last_at,
        title,
        parent_session: None,
        origin: Some("flock_room".to_owned()),
        agent_preset: None,
        turns,
        entries,
    })
}

/// Read raw events from `flock.db` for `event` / `trace` queries on a `flock_rooms` session.
pub(crate) fn read_flock_room_raw_events(
    flock_db_path: &Path,
    room_id: &str,
) -> Result<Vec<(i64, i64, String, serde_json::Value)>, String> {
    let conn = open_flock_ro(flock_db_path)?;
    let mut stmt = conn
        .prepare(
            "SELECT id, from_peer, from_session, content, reply_to, created_at
               FROM messages
              WHERE room_id = ?1
              ORDER BY created_at ASC, rowid ASC",
        )
        .map_err(|e| format!("query raw room messages {room_id}: {e}"))?;

    let rows = stmt
        .query_map(params![room_id], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, Option<String>>(2)?,
                row.get::<_, String>(3)?,
                row.get::<_, Option<String>>(4)?,
                row.get::<_, i64>(5)?,
            ))
        })
        .map_err(|e| format!("read raw room messages {room_id}: {e}"))?;

    let mut out = Vec::new();
    for (idx, row) in rows.enumerate() {
        let (msg_id, from_peer, from_session, content, reply_to, created_at) =
            row.map_err(|e| format!("row raw room {room_id}: {e}"))?;
        let seq = (idx + 1) as i64;
        let record = serde_json::json!({
            "seq": seq,
            "time": created_at,
            "type": "room/message",
            "data": {
                "id": msg_id,
                "roomId": room_id,
                "fromPeer": from_peer,
                "fromSession": from_session,
                "content": content,
                "replyTo": reply_to,
            }
        });
        out.push((seq, created_at, "room/message".to_owned(), record));
    }
    Ok(out)
}

/// Resolves the primary workspace path for a Flock room from participating sessions
/// (`sessions.workspace_path`) or `New { cwd }` delivery strategies, falling back to `"flock"`.
fn resolve_room_workspace(conn: &Connection, room_id: &str) -> String {
    let has_sessions = has_table(conn, "sessions");
    let has_deliveries = has_table(conn, "deliveries");

    if has_sessions {
        if let Ok(Some(ws)) = conn
            .query_row(
                "SELECT s.workspace_path
                   FROM messages m
                   JOIN sessions s
                     ON s.peer_id = m.from_peer AND s.session_id = m.from_session
                  WHERE m.room_id = ?1
                    AND NULLIF(TRIM(s.workspace_path), '') IS NOT NULL
                  ORDER BY m.created_at DESC, m.rowid DESC
                  LIMIT 1",
                params![room_id],
                |row| row.get::<_, String>(0),
            )
            .optional()
        {
            let trimmed = ws.trim();
            if !trimmed.is_empty() {
                return trimmed.to_owned();
            }
        }

        if has_deliveries {
            if let Ok(Some(ws)) = conn
                .query_row(
                    "SELECT s.workspace_path
                       FROM deliveries d
                       JOIN sessions s
                         ON s.peer_id = d.target_peer AND s.session_id = d.target_session
                      WHERE d.room_id = ?1
                        AND NULLIF(TRIM(s.workspace_path), '') IS NOT NULL
                      ORDER BY d.updated_at DESC, d.rowid DESC
                      LIMIT 1",
                    params![room_id],
                    |row| row.get::<_, String>(0),
                )
                .optional()
            {
                let trimmed = ws.trim();
                if !trimmed.is_empty() {
                    return trimmed.to_owned();
                }
            }
        }
    }

    if has_deliveries {
        if let Ok(mut stmt) = conn.prepare(
            "SELECT session_strategy_json
               FROM deliveries
              WHERE room_id = ?1
              ORDER BY created_at DESC, rowid DESC",
        ) {
            if let Ok(rows) = stmt.query_map(params![room_id], |row| row.get::<_, String>(0)) {
                for raw in rows.flatten() {
                    if let Ok(val) = serde_json::from_str::<serde_json::Value>(&raw) {
                        if let Some(cwd) = val
                            .get("cwd")
                            .and_then(|v| v.as_str())
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                        {
                            return cwd.to_owned();
                        }
                    }
                }
            }
        }
    }

    "flock".to_owned()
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

fn open_flock_ro(path: &Path) -> Result<Connection, String> {
    Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .map_err(|e| format!("open {} read-only: {e}", path.display()))
}
