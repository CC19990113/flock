//! Read-only scanner and parser for Flock room conversations (`$FLOCK_HOME/flock.db`).

use std::path::{Path, PathBuf};

use rusqlite::{params, Connection, OpenFlags, OptionalExtension};

use crate::parse::{push_entry, push_title_entry, ParseLimits, ParsedEntry, ParsedSession};
use crate::scan::{DiscoveredPayload, DiscoveredSession, SessionSourceScanner};
use crate::SessionGraphConfig;

/// Synthetic source path prefix for Flock room entries in the sessiongraph index.
pub const FLOCK_ROOM_SOURCE_PREFIX: &str = "flock-room://";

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
    let Ok(mut stmt) = conn.prepare(
        "SELECT r.id, r.title, r.created_at, r.updated_at,
                COUNT(m.id) AS msg_count,
                COALESCE(MAX(m.created_at), r.updated_at) AS max_msg_at,
                COALESCE(SUM(LENGTH(m.content)), 0) AS total_chars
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
        let (room_id, title, _created_at, updated_at, msg_count, max_msg_at, total_chars) = row;
        let mtime = updated_at.max(max_msg_at);
        let size = msg_count
            .saturating_mul(1_000_000)
            .saturating_add(total_chars)
            .saturating_add(title.len() as i64);
        found.push(DiscoveredSession {
            source: "flock_rooms",
            source_path: format!("{FLOCK_ROOM_SOURCE_PREFIX}{room_id}"),
            session_dir: flock_db_path
                .parent()
                .unwrap_or_else(|| Path::new("."))
                .to_path_buf(),
            file_path: flock_db_path.to_path_buf(),
            workspace_fallback: "flock".to_owned(),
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

/// Read one Flock room and its messages from `flock.db` (read-only).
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
            "SELECT from_peer, content, created_at
               FROM messages
              WHERE room_id = ?1
              ORDER BY created_at ASC, rowid ASC",
        )
        .map_err(|e| format!("query room messages {room_id}: {e}"))?;

    let rows = stmt
        .query_map(params![room_id], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, i64>(2)?,
            ))
        })
        .map_err(|e| format!("iterate room messages {room_id}: {e}"))?;

    let mut entries: Vec<ParsedEntry> = Vec::new();
    let mut last_at = updated_at.max(created_at);
    let mut turns = 0i64;

    for (idx, row) in rows.enumerate() {
        let (from_peer, content, msg_time) =
            row.map_err(|e| format!("row in room {room_id}: {e}"))?;
        if msg_time > last_at {
            last_at = msg_time;
        }
        if content.trim().is_empty() {
            continue;
        }
        turns += 1;
        let seq = (idx + 1) as i64;
        let kind = if from_peer.eq_ignore_ascii_case("human")
            || from_peer.eq_ignore_ascii_case("user")
        {
            "user"
        } else {
            "assistant"
        };
        let text = format!("[{from_peer}] {content}");
        push_entry(
            &mut entries,
            kind,
            text,
            seq,
            msg_time,
            Some(seq),
            limits.max_entry_chars,
        );
    }

    let title = (!raw_title.trim().is_empty()).then(|| raw_title.trim().to_owned());
    push_title_entry(&mut entries, &title, 0, last_at, limits.max_entry_chars);

    Ok(ParsedSession {
        id: room_id.to_owned(),
        cwd: "flock".to_owned(),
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

fn open_flock_ro(path: &Path) -> Result<Connection, String> {
    Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .map_err(|e| format!("open {} read-only: {e}", path.display()))
}
