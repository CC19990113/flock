//! Read-only scanner and parser for Flock room collaboration links (`$FLOCK_HOME/flock.db`).
//!
//! Indexes ONLY room titles and participating `(peer_id, session_id)` pointers (never message body
//! text) so cross-agent links are searchable by session ID without duplicating harness logs.

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use rusqlite::{Connection, OpenFlags, OptionalExtension, params};

use crate::SessionGraphConfig;
use crate::parse::{ParseLimits, ParsedEntry, ParsedSession, push_entry, push_title_entry};
use crate::redact::{redact_json_value, redact_owned};
use crate::scan::{DiscoveredPayload, DiscoveredSession, SessionSourceScanner};
use crate::work_record::redact_embedded_json;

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

    fn scan_with_health(
        &self,
        config: &SessionGraphConfig,
    ) -> crate::ScanOutcome<DiscoveredSession> {
        use crate::{ScanHealth, ScanIssue, ScanOutcome};
        let Some(path) = config.flock_db_path.as_ref() else {
            return ScanOutcome::unconfigured();
        };
        let root = Some(path.clone());
        match try_scan_flock_rooms(path, false) {
            Ok(items) => ScanOutcome::from_parts(items, Vec::new(), root),
            Err(message) => {
                let health = if message.contains("locked") || message.contains("busy") {
                    ScanHealth::SharingViolation
                } else {
                    ScanHealth::IoError
                };
                let issue = ScanIssue {
                    path: path.clone(),
                    health,
                    message,
                };
                ScanOutcome::from_parts(Vec::new(), vec![issue], root)
            }
        }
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

/// Legacy callers scan active rooms. Use try_scan_flock_rooms to distinguish
/// an inaccessible database from a successful, empty scan.
pub fn scan_flock_rooms(flock_db_path: &Path) -> Vec<DiscoveredSession> {
    try_scan_flock_rooms(flock_db_path, false).unwrap_or_else(|err| {
        tracing::warn!(%err, "Flock room discovery failed");
        Vec::new()
    })
}

/// Read the schema, rooms, participants and workspace metadata from one snapshot.
pub fn try_scan_flock_rooms(
    flock_db_path: &Path,
    include_archived: bool,
) -> Result<Vec<DiscoveredSession>, String> {
    let mut conn = open_flock_ro(flock_db_path)?;
    let tx = conn
        .transaction()
        .map_err(|e| format!("begin room snapshot: {e}"))?;
    let found = scan_snapshot(&tx, flock_db_path, include_archived)
        .map_err(|e| format!("scan Flock rooms: {e}"))?;
    tx.commit()
        .map_err(|e| format!("finish room snapshot: {e}"))?;
    Ok(found)
}

fn scan_snapshot(
    conn: &Connection,
    path: &Path,
    include_archived: bool,
) -> rusqlite::Result<Vec<DiscoveredSession>> {
    let archived = if has_column(conn, "rooms", "archived")? {
        "COALESCE(archived, 0)"
    } else {
        "0"
    };
    let mut rooms = conn.prepare(&format!(
        "SELECT id, title, created_at, updated_at, {archived}
           FROM rooms
          ORDER BY updated_at DESC, id ASC"
    ))?;
    let mut participants = Participants::prepare(conn, true)?;
    let mut rows = rooms.query([])?;
    let mut found = Vec::new();
    while let Some(room) = rows.next()? {
        // Validate the flag before filtering. A non-integer flag must not
        // silently make a room disappear from the active index.
        let archived: i64 = room.get(4)?;
        if !include_archived && archived != 0 {
            continue;
        }
        let room_id: String = room.get(0)?;
        let mut digest = RoomDigest::new();
        digest.row(b'R', room)?;
        let meta = participants.read(&room_id, Some(&mut digest), false)?;
        // Include the resolved workspace, not the physical rowids used to
        // break ties. Renumbering rows alone must not change the watermark.
        digest.update(b"W");
        digest.text(meta.workspace.as_bytes());
        let mtime = room
            .get::<_, i64>(2)?
            .max(room.get(3)?)
            .max(meta.last_at)
            .max(meta.session_updated);
        found.push(DiscoveredSession {
            source: "flock_rooms",
            source_path: format!("{FLOCK_ROOM_SOURCE_PREFIX}{room_id}"),
            session_dir: path
                .parent()
                .unwrap_or_else(|| Path::new("."))
                .to_path_buf(),
            file_path: path.to_path_buf(),
            workspace_fallback: meta.workspace,
            id_fallback: room_id.clone(),
            mtime,
            size: digest.watermark(),
            payload: DiscoveredPayload::FlockRoom {
                db_path: path.to_path_buf(),
                room_id,
            },
        });
    }
    Ok(found)
}

fn has_column(conn: &Connection, table: &str, column: &str) -> rusqlite::Result<bool> {
    conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM pragma_table_info(?1) WHERE name = ?2 COLLATE NOCASE)",
        params![table, column],
        |row| row.get(0),
    )
}

fn has_table(conn: &Connection, table: &str) -> rusqlite::Result<bool> {
    conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name=?1 COLLATE NOCASE)",
        [table],
        |row| row.get(0),
    )
}

// Reuse the ordered participant queries for both discovery and parsing. Only
// discovery needs the raw message fields, and only parsing retains links.
struct Participants<'a> {
    messages: rusqlite::Statement<'a>,
    deliveries: Option<rusqlite::Statement<'a>>,
}

#[derive(Default)]
struct RoomMeta {
    workspace: String,
    session_updated: i64,
    last_at: i64,
    turns: i64,
    links: Vec<(String, String, i64)>,
}

impl<'a> Participants<'a> {
    fn prepare(conn: &'a Connection, scan: bool) -> rusqlite::Result<Self> {
        let sessions = has_table(conn, "sessions")?;
        let session_fields = if !sessions {
            "NULL, 0"
        } else if has_column(conn, "sessions", "updated_at")? {
            "s.workspace_path, COALESCE(s.updated_at, 0)"
        } else {
            "s.workspace_path, 0"
        };
        let join = if sessions {
            "LEFT JOIN sessions s ON s.peer_id=m.from_peer AND s.session_id=m.from_session"
        } else {
            ""
        };
        let body = if scan {
            ", m.id, m.content, m.reply_to"
        } else {
            ""
        };
        let messages = conn.prepare(&format!(
            "SELECT m.from_peer, m.from_session, m.created_at, {session_fields}{body}
               FROM messages m {join}
              WHERE m.room_id = ?1 ORDER BY m.created_at, m.rowid"
        ))?;
        let deliveries = if has_table(conn, "deliveries")? {
            let join = if sessions {
                "LEFT JOIN sessions s ON s.peer_id=d.target_peer AND s.session_id=d.target_session"
            } else {
                ""
            };
            Some(conn.prepare(&format!(
                "SELECT d.target_peer, d.target_session, d.updated_at, {session_fields},
                        d.session_strategy_json, d.created_at, d.rowid AS delivery_rowid
                   FROM deliveries d {join}
                  WHERE d.room_id = ?1 ORDER BY d.created_at, d.rowid"
            ))?)
        } else {
            None
        };
        Ok(Self {
            messages,
            deliveries,
        })
    }

    fn read(
        &mut self,
        room_id: &str,
        mut digest: Option<&mut RoomDigest>,
        collect_links: bool,
    ) -> rusqlite::Result<RoomMeta> {
        let mut meta = RoomMeta::default();
        let mut seen = HashSet::new();
        let mut message_ws = None;
        let mut delivery_ws = None;
        let mut strategy_ws = None;
        let mut latest = (i64::MIN, i64::MIN);
        for (kind, stmt) in [
            (b'M', Some(&mut self.messages)),
            (b'D', self.deliveries.as_mut()),
        ] {
            let Some(stmt) = stmt else { continue };
            let mut rows = stmt.query([room_id])?;
            while let Some(row) = rows.next()? {
                let time: i64 = row.get(2)?;
                meta.last_at = meta.last_at.max(time);
                meta.session_updated = meta.session_updated.max(row.get(4)?);
                if let Some(hash) = digest.as_deref_mut() {
                    hash.row(kind, row)?;
                } else if collect_links {
                    let peer: String = row.get(0)?;
                    let session: Option<String> = row.get(1)?;
                    let peer = peer.trim();
                    let session = session.as_deref().unwrap_or_default().trim();
                    if !peer.is_empty()
                        && !session.is_empty()
                        && seen.insert((peer.to_owned(), session.to_owned()))
                    {
                        meta.links.push((peer.to_owned(), session.to_owned(), time));
                    }
                }
                let workspace = row
                    .get::<_, Option<String>>(3)?
                    .map(|s| s.trim().to_owned())
                    .filter(|s| !s.is_empty());
                if kind == b'M' {
                    meta.turns += 1;
                    if workspace.is_some() {
                        message_ws = workspace;
                    }
                } else {
                    // Links and strategy fallbacks follow creation order, but
                    // session workspaces follow updated_at, then rowid.
                    let order = (time, row.get::<_, i64>("delivery_rowid")?);
                    if workspace.is_some() && order >= latest {
                        latest = order;
                        delivery_ws = workspace;
                    }
                    if message_ws.is_none()
                        && delivery_ws.is_none()
                        && let Some(raw) = row.get::<_, Option<String>>(5)?
                        && let Ok(val) = serde_json::from_str::<serde_json::Value>(&raw)
                        && let Some(cwd) = val
                            .get("cwd")
                            .and_then(|v| v.as_str())
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                    {
                        strategy_ws = Some(cwd.to_owned());
                    }
                }
            }
        }
        meta.workspace = message_ws
            .or(delivery_ws)
            .or(strategy_ws)
            .unwrap_or_else(|| "flock".into());
        Ok(meta)
    }
}

/// Read one Flock room's title and participating `(peer_id, session_id)` links from `flock.db`.
/// Message content is intentionally NOT indexed here to avoid duplicating native harness logs.
pub fn parse_flock_room(
    flock_db_path: &Path,
    room_id: &str,
    limits: &ParseLimits,
) -> Result<ParsedSession, String> {
    let mut db = open_flock_ro(flock_db_path)?;
    let conn = db
        .transaction()
        .map_err(|e| format!("begin room snapshot: {e}"))?;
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

    let meta = Participants::prepare(&conn, false)
        .and_then(|mut queries| queries.read(room_id, None, true))
        .map_err(|e| format!("read room participants: {e}"))?;
    let last_at = updated_at.max(created_at).max(meta.last_at);
    let raw_title = redact_owned(&raw_title);
    let mut entries: Vec<ParsedEntry> = Vec::new();
    let title = (!raw_title.trim().is_empty()).then(|| raw_title.trim().to_owned());
    push_title_entry(&mut entries, &title, 0, last_at, limits.max_entry_chars);

    for (idx, (peer_id, session_id, seen_at)) in meta.links.into_iter().enumerate() {
        let seq = (idx + 1) as i64;
        push_entry(
            &mut entries,
            "session_link",
            redact_owned(&format!("@{peer_id} {session_id}")),
            seq,
            seen_at,
            None,
            limits.max_entry_chars,
        );
    }

    Ok(ParsedSession {
        id: room_id.to_owned(),
        cwd: meta.workspace,
        created_at,
        last_at,
        title,
        parent_session: None,
        origin: Some("flock_room".to_owned()),
        agent_preset: None,
        turns: meta.turns,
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
        let mut record = serde_json::json!({
            "seq": seq,
            "time": created_at,
            "type": "room/message",
            "data": {
                "id": msg_id,
                "roomId": room_id,
                "fromPeer": from_peer,
                "fromSession": from_session,
                "content": redact_embedded_json(&content).unwrap_or(content),
                "replyTo": reply_to,
            }
        });
        redact_json_value(&mut record);
        out.push((seq, created_at, "room/message".to_owned(), record));
    }
    Ok(out)
}

// Room bodies stay out of the general search index. Recheck the workspace and
// message count in one snapshot before using the index's event coordinates.
pub(crate) fn learning_turns(
    db: &mut Connection,
    room_id: &str,
    workspace: &str,
    turns: i64,
) -> rusqlite::Result<Vec<crate::query::LearningInput>> {
    let tx = db.transaction()?;
    let mut stmt = tx.prepare(
        "SELECT CASE WHEN from_peer = 'human' THEN substr(content, 1, 321) END
         FROM messages WHERE room_id = ?1 ORDER BY created_at DESC, rowid DESC LIMIT 256",
    )?;
    let mut inputs = Vec::new();
    let mut next_user_seq = None;
    for (offset, row) in stmt
        .query_map([room_id], |r| r.get::<_, Option<String>>(0))?
        .enumerate()
    {
        let Some(text) = row? else { continue };
        let seq = turns - offset as i64;
        if (4..=320).contains(&text.chars().count()) && !crate::vault::scan_for_secrets(&text) {
            inputs.push(crate::query::LearningInput {
                source: "flock_rooms".into(),
                session_id: room_id.into(),
                seq,
                next_user_seq,
                text,
            });
        }
        next_user_seq = Some(seq);
    }
    if !inputs.is_empty() {
        // Avoid walking participants for agent-only rooms. No session links
        // need to be materialized during a learning pass.
        let meta = Participants::prepare(&tx, false)?.read(room_id, None, false)?;
        if meta.workspace != workspace || meta.turns != turns {
            return Ok(Vec::new());
        }
    }
    Ok(inputs)
}

pub(crate) fn open_flock_ro(path: &Path) -> Result<Connection, String> {
    let conn = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .map_err(|e| format!("open {} read-only: {e}", path.display()))?;
    conn.busy_timeout(std::time::Duration::from_secs(3))
        .map_err(|e| format!("set room busy timeout: {e}"))?;
    Ok(conn)
}

// Streaming SHA-256 (FIPS 180-4) for the change watermark. This crate has no
// digest dependency. Feed rows directly from SQLite without retaining message bodies.
struct RoomDigest {
    state: [u32; 8],
    block: [u8; 64],
    bytes: u64,
}

impl RoomDigest {
    fn new() -> Self {
        Self {
            state: [
                0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab,
                0x5be0cd19,
            ],
            block: [0; 64],
            bytes: 0,
        }
    }

    // A fixed column order, row tags, distinct NULLs and length-prefixed strings
    // make this encoding independent of display formatting or field delimiters.
    // Validate required text here, without copying potentially large bodies.
    fn row(&mut self, tag: u8, row: &rusqlite::Row<'_>) -> rusqlite::Result<()> {
        use rusqlite::types::ValueRef;
        self.update(&[tag]);
        for index in 0..row.as_ref().column_count() {
            let column = row.as_ref().column_name(index)?;
            if column == "delivery_rowid" {
                continue;
            }
            let value = row.get_ref(index)?;
            let required_text = matches!(
                column,
                "id" | "title" | "from_peer" | "content" | "target_peer"
            );
            match value {
                ValueRef::Text(bytes) => {
                    std::str::from_utf8(bytes).map_err(|e| {
                        rusqlite::Error::FromSqlConversionFailure(
                            index,
                            value.data_type(),
                            Box::new(e),
                        )
                    })?;
                    self.text(bytes);
                }
                ValueRef::Null if !required_text => self.update(&[0]),
                ValueRef::Integer(n) if !required_text => {
                    self.update(&[1]);
                    self.update(&n.to_be_bytes());
                }
                other => {
                    return Err(rusqlite::Error::InvalidColumnType(
                        index,
                        column.to_owned(),
                        other.data_type(),
                    ));
                }
            }
        }
        Ok(())
    }

    fn text(&mut self, bytes: &[u8]) {
        self.update(&[2]);
        self.update(&(bytes.len() as u64).to_be_bytes());
        self.update(bytes);
    }

    fn update(&mut self, mut data: &[u8]) {
        while !data.is_empty() {
            let pos = (self.bytes % 64) as usize;
            let n = data.len().min(64 - pos);
            self.block[pos..pos + n].copy_from_slice(&data[..n]);
            self.bytes = self.bytes.wrapping_add(n as u64);
            data = &data[n..];
            if pos + n == 64 {
                self.compress();
            }
        }
    }

    fn finish(mut self) -> [u32; 8] {
        let bits = self.bytes.wrapping_mul(8);
        self.update(&[0x80]);
        let zeros = (56 + 64 - self.bytes % 64) % 64;
        self.update(&[0; 64][..zeros as usize]);
        self.update(&bits.to_be_bytes());
        self.state
    }

    // The index only has one signed i64 slot for the content watermark.
    fn watermark(self) -> i64 {
        let hash = self.finish();
        (i64::from(hash[0] & 0x7fff_ffff) << 32) | i64::from(hash[1])
    }

    fn compress(&mut self) {
        const K: [u32; 64] = [
            0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4,
            0xab1c5ed5, 0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe,
            0x9bdc06a7, 0xc19bf174, 0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f,
            0x4a7484aa, 0x5cb0a9dc, 0x76f988da, 0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7,
            0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967, 0x27b70a85, 0x2e1b2138, 0x4d2c6dfc,
            0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85, 0xa2bfe8a1, 0xa81a664b,
            0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070, 0x19a4c116,
            0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
            0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7,
            0xc67178f2,
        ];
        let mut w = [0u32; 64];
        for (dst, chunk) in w.iter_mut().zip(self.block.as_chunks::<4>().0) {
            *dst = u32::from_be_bytes(*chunk);
        }
        for i in 16..64 {
            let x = w[i - 15];
            let y = w[i - 2];
            let s0 = x.rotate_right(7) ^ x.rotate_right(18) ^ (x >> 3);
            let s1 = y.rotate_right(17) ^ y.rotate_right(19) ^ (y >> 10);
            w[i] = w[i - 16]
                .wrapping_add(s0)
                .wrapping_add(w[i - 7])
                .wrapping_add(s1);
        }

        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut h] = self.state;
        for (k, word) in K.into_iter().zip(w) {
            let sum1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let choose = (e & f) ^ (!e & g);
            let t1 = h
                .wrapping_add(sum1)
                .wrapping_add(choose)
                .wrapping_add(k)
                .wrapping_add(word);
            let sum0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let majority = (a & b) ^ (a & c) ^ (b & c);
            let t2 = sum0.wrapping_add(majority);
            [a, b, c, d, e, f, g, h] = [t1.wrapping_add(t2), a, b, c, d.wrapping_add(t1), e, f, g];
        }
        for (dst, x) in self.state.iter_mut().zip([a, b, c, d, e, f, g, h]) {
            *dst = dst.wrapping_add(x);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    fn database() -> (TempDir, PathBuf, Connection) {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("rooms.db");
        let conn = Connection::open(&path).unwrap();
        conn.execute_batch(
            "CREATE TABLE rooms(id TEXT PRIMARY KEY, title TEXT, created_at INTEGER, updated_at INTEGER);
             CREATE TABLE messages(id TEXT, room_id TEXT, from_peer TEXT, from_session TEXT, content TEXT, reply_to TEXT, created_at INTEGER);
             INSERT INTO rooms VALUES ('room', 'first', 10, 20);
             INSERT INTO messages VALUES ('msg','room','peer','session','hello',NULL,30);"
        ).unwrap();
        (dir, path, conn)
    }

    #[test]
    fn event_fields_and_embedded_json_are_redacted() {
        let (_dir, path, conn) = database();
        let content = serde_json::json!({"items":[{"text":"a<private>demo</private>b", "password":"placeholder_value"}]});
        conn.execute("UPDATE messages SET content=?1, from_peer='peer<PRIVATE>demo', reply_to='<private>demo</private>ref'", [content.to_string()]).unwrap();
        let events = read_flock_room_raw_events(&path, "room").unwrap();
        let data = &events[0].3["data"];
        assert_eq!(data["fromPeer"], "peer[REDACTED:private]");
        assert_eq!(data["replyTo"], "[REDACTED:private]ref");
        let nested: serde_json::Value =
            serde_json::from_str(data["content"].as_str().unwrap()).unwrap();
        assert_eq!(nested["items"][0]["password"], "[REDACTED:json_secret]");
        assert_eq!(nested["items"][0]["text"], "a[REDACTED:private]b");
    }

    #[test]
    fn content_preserves_nested_json_strings_and_plain_text() {
        let (_dir, path, conn) = database();
        let read = |body: &str| {
            conn.execute("UPDATE messages SET content=?1", [body])
                .unwrap();
            let events = read_flock_room_raw_events(&path, "room").unwrap();
            events[0].3["data"]["content"].as_str().unwrap().to_owned()
        };
        assert_eq!(read("[info] demo_field_text"), "[info] demo_field_text");
        assert_eq!(
            read("{note} <private>hidden_note"),
            "{note} [REDACTED:private]"
        );
        let inner =
            serde_json::json!({"text":"demo<PRIVATE>hidden_note","password":"placeholder_value"});
        let outer = serde_json::json!({"items":[inner.to_string()]});
        let cleaned: serde_json::Value = serde_json::from_str(&read(&outer.to_string())).unwrap();
        let item: serde_json::Value =
            serde_json::from_str(cleaned["items"][0].as_str().unwrap()).unwrap();
        assert_eq!(item["text"], "demo[REDACTED:private]");
        assert_eq!(item["password"], "[REDACTED:json_secret]");
    }

    #[test]
    fn stable_watermark_tracks_equal_length_edits_sessions_and_archive_state() {
        let (_dir, path, conn) = database();
        let scan = || try_scan_flock_rooms(&path, true).unwrap().remove(0);
        let old = scan();
        assert_eq!(old.mtime, 30);
        assert_eq!(scan_flock_rooms(&path)[0].size, old.size);
        conn.execute_batch("ALTER TABLE rooms ADD COLUMN archived INTEGER NOT NULL DEFAULT 0;")
            .unwrap();
        assert_eq!(scan().size, old.size);
        let mut previous = old.size;
        for sql in [
            "UPDATE rooms SET title='other'",
            "UPDATE rooms SET updated_at=25",
            "UPDATE messages SET content='world'",
            "UPDATE messages SET from_session='another'",
            "UPDATE rooms SET archived=1",
        ] {
            conn.execute(sql, []).unwrap();
            let current = scan();
            assert_eq!(current.mtime, 30);
            assert_ne!(current.size, previous);
            previous = current.size;
        }
        assert!(try_scan_flock_rooms(&path, false).unwrap().is_empty());
        conn.execute_batch(
            "CREATE TABLE sessions(peer_id TEXT, session_id TEXT, workspace_path TEXT, updated_at INTEGER);
             INSERT INTO sessions VALUES ('peer','another','project-A',40);
             INSERT INTO sessions VALUES ('peer','unrelated','project-Z',100);"
        ).unwrap();
        let linked = scan();
        assert_eq!(linked.mtime, 40);
        assert_eq!(linked.workspace_fallback, "project-A");
        conn.execute(
            "UPDATE sessions SET updated_at=50 WHERE session_id='another'",
            [],
        )
        .unwrap();
        let touched = scan();
        assert_eq!(touched.mtime, 50);
        assert_ne!(touched.size, linked.size);
        conn.execute(
            "UPDATE sessions SET workspace_path='project-B' WHERE session_id='another'",
            [],
        )
        .unwrap();
        assert_ne!(scan().size, touched.size);
        conn.execute_batch(
            "CREATE TABLE deliveries(room_id TEXT, target_peer TEXT, target_session TEXT, session_strategy_json TEXT, created_at INTEGER, updated_at INTEGER);
             INSERT INTO deliveries VALUES ('room','peer','unrelated','{}',35,45);"
        ).unwrap();
        assert_eq!(scan().mtime, 100);
        assert_eq!(scan().workspace_fallback, "project-B");
    }

    #[test]
    fn delivery_workspace_breaks_updated_at_ties_by_insertion_order() {
        let (_dir, path, conn) = database();
        conn.execute_batch(
            "CREATE TABLE sessions(peer_id TEXT, session_id TEXT, workspace_path TEXT, updated_at INTEGER);
             INSERT INTO sessions VALUES ('peer','a','project-A',11),('peer','b','project-B',12);
             CREATE TABLE deliveries(room_id TEXT, target_peer TEXT, target_session TEXT, session_strategy_json TEXT, created_at INTEGER, updated_at INTEGER);
             INSERT INTO deliveries VALUES ('room','peer','a','{}',35,45), ('room','peer','b','{}',34,45);"
        ).unwrap();
        let found = try_scan_flock_rooms(&path, false).unwrap();
        assert_eq!(found[0].workspace_fallback, "project-B");
        conn.execute("UPDATE deliveries SET rowid=rowid+10", [])
            .unwrap();
        assert_eq!(
            try_scan_flock_rooms(&path, false).unwrap()[0].size,
            found[0].size
        );
        conn.execute(
            "UPDATE deliveries SET rowid=20 WHERE target_session='a'",
            [],
        )
        .unwrap();
        let reordered = try_scan_flock_rooms(&path, false).unwrap();
        assert_eq!(reordered[0].workspace_fallback, "project-A");
        assert_ne!(reordered[0].size, found[0].size);
    }

    #[test]
    fn read_only_snapshot_keeps_room_and_participants_consistent_across_writes() {
        let (_dir, path, writer) = database();
        writer.execute_batch("PRAGMA journal_mode=WAL;").unwrap();
        let mut reader = open_flock_ro(&path).unwrap();
        let timeout: i64 = reader
            .query_row("PRAGMA busy_timeout", [], |r| r.get(0))
            .unwrap();
        assert!(timeout > 0);
        assert!(
            reader
                .execute("UPDATE rooms SET title='other'", [])
                .is_err()
        );
        let tx = reader.transaction().unwrap();
        let before = scan_snapshot(&tx, &path, false).unwrap();
        writer
            .execute_batch(
                "BEGIN;
             ALTER TABLE rooms ADD COLUMN archived INTEGER NOT NULL DEFAULT 1;
             UPDATE messages SET content='world', created_at=60;
             COMMIT;",
            )
            .unwrap();
        let same = scan_snapshot(&tx, &path, false).unwrap();
        assert_eq!(same[0].mtime, before[0].mtime);
        assert_eq!(same[0].size, before[0].size);
        tx.commit().unwrap();
        assert!(try_scan_flock_rooms(&path, false).unwrap().is_empty());
        let latest = try_scan_flock_rooms(&path, true).unwrap();
        assert_eq!(latest[0].mtime, 60);
        assert_ne!(latest[0].size, before[0].size);
    }

    #[test]
    fn active_and_archived_scans_isolate_room_and_session_changes() {
        let (_dir, path, conn) = database();
        conn.execute_batch(
            "ALTER TABLE rooms ADD COLUMN archived INTEGER NOT NULL DEFAULT 0;
             INSERT INTO rooms VALUES ('old', 'other', 10, 20, 1);
             CREATE TABLE sessions(peer_id TEXT, session_id TEXT, workspace_path TEXT, updated_at INTEGER);
             INSERT INTO sessions VALUES ('peer','session','project',15);"
        ).unwrap();
        let active = scan_flock_rooms(&path);
        assert_eq!(active.len(), 1);
        assert_eq!(active[0].id_fallback, "room");
        let before = try_scan_flock_rooms(&path, true).unwrap();
        assert_eq!(before.len(), 2);
        assert_eq!(before[0].id_fallback, "old");
        assert_eq!(before[1].size, active[0].size);
        // A session touch below the maximum timestamp must still reindex
        // only its own room via the content watermark.
        conn.execute("UPDATE sessions SET updated_at=16", [])
            .unwrap();
        let after = try_scan_flock_rooms(&path, true).unwrap();
        assert_eq!(after[0].size, before[0].size);
        assert_eq!(after[1].mtime, before[1].mtime);
        assert_ne!(after[1].size, before[1].size);
    }

    #[test]
    fn discovery_reports_a_damaged_or_exclusively_locked_database() {
        let (dir, path, writer) = database();
        let corrupt = dir.path().join("damaged.db");
        std::fs::write(&corrupt, b"not a SQLite database").unwrap();
        assert!(try_scan_flock_rooms(&corrupt, false).is_err());

        writer
            .execute_batch("PRAGMA journal_mode=DELETE; BEGIN EXCLUSIVE")
            .unwrap();
        let failure = try_scan_flock_rooms(&path, true).unwrap_err();
        writer.execute_batch("ROLLBACK").unwrap();
        assert!(
            failure.contains("locked") || failure.contains("busy"),
            "{failure}"
        );
        assert_eq!(try_scan_flock_rooms(&path, true).unwrap().len(), 1);
    }

    #[test]
    fn discovery_surfaces_missing_schema_and_row_errors() {
        let (dir, path, conn) = database();
        let missing = dir.path().join("absent.db");
        assert!(try_scan_flock_rooms(&missing, false).is_err());
        assert!(!missing.exists());
        for sql in [
            "UPDATE rooms SET title=NULL",
            "UPDATE messages SET content=NULL",
            "UPDATE messages SET from_peer=NULL",
            "ALTER TABLE rooms ADD COLUMN archived TEXT DEFAULT 'invalid'",
        ] {
            let (_case_dir, case_path, case_conn) = database();
            case_conn.execute(sql, []).unwrap();
            assert!(try_scan_flock_rooms(&case_path, false).is_err(), "{sql}");
        }
        conn.execute("INSERT INTO rooms VALUES ('bad','bad',1,NULL)", [])
            .unwrap();
        assert!(try_scan_flock_rooms(&path, false).is_err());
        conn.execute_batch(
            "DELETE FROM rooms WHERE id='bad'; CREATE TABLE deliveries(unrelated INTEGER);",
        )
        .unwrap();
        assert!(try_scan_flock_rooms(&path, true).is_err());
        conn.execute_batch("DROP TABLE deliveries; DROP TABLE messages;")
            .unwrap();
        assert!(try_scan_flock_rooms(&path, false).is_err());
    }

    #[test]
    fn sha256_standard_vectors_cover_padding_and_chunk_boundaries() {
        let mut digest = RoomDigest::new();
        digest.update(b"abc");
        assert_eq!(
            digest.finish(),
            [
                0xba7816bf, 0x8f01cfea, 0x414140de, 0x5dae2223, 0xb00361a3, 0x96177a9c, 0xb410ff61,
                0xf20015ad
            ]
        );
        let mut digest = RoomDigest::new();
        for chunk in b"abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq".chunks(7) {
            digest.update(chunk);
        }
        assert_eq!(
            digest.finish(),
            [
                0x248d6a61, 0xd20638b8, 0xe5c02693, 0x0c3e6039, 0xa33ce459, 0x64ff2167, 0xf6ecedd4,
                0x19db06c1
            ]
        );
    }
}
