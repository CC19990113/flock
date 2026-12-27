use std::fs;
use std::path::Path;

use flock_sessiongraph::digest::{build_entry_fts_text, extract_session_digests_with_workspace};
use flock_sessiongraph::embed::{HashedCharNgramEmbedder, LocalEmbedder};
use flock_sessiongraph::parse::{ParseLimits, ParsedEntry, ParsedSession};
use flock_sessiongraph::scan::{DiscoveredPayload, DiscoveredSession, SessionSourceScanner};
use flock_sessiongraph::write::{self, SCHEMA_VERSION};
use flock_sessiongraph::{
    IndexRequest, SessionGraphConfig, SessionGraphEngine, SessionGraphQuery,
};
use rusqlite::{params, Connection};
use serde_json::{json, Value};
use tempfile::TempDir;

struct MemScanner {
    source_id: &'static str,
    sessions: Vec<(String, ParsedSession, i64, i64)>,
    raw_event: Option<Value>,
}

impl SessionSourceScanner for MemScanner {
    fn source_id(&self) -> &'static str {
        self.source_id
    }

    fn scan(&self, _config: &SessionGraphConfig) -> Vec<DiscoveredSession> {
        self.sessions
            .iter()
            .map(|(path, sess, mtime, size)| DiscoveredSession {
                source: self.source_id,
                source_path: path.clone(),
                session_dir: Path::new(path)
                    .parent()
                    .unwrap_or_else(|| Path::new("/tmp"))
                    .to_path_buf(),
                file_path: Path::new(path).to_path_buf(),
                workspace_fallback: sess.cwd.clone(),
                id_fallback: sess.id.clone(),
                mtime: *mtime,
                size: *size,
                payload: DiscoveredPayload::Preparsed(sess.clone()),
            })
            .collect()
    }

    fn parse(
        &self,
        discovered: &DiscoveredSession,
        _limits: &ParseLimits,
    ) -> Result<ParsedSession, String> {
        match &discovered.payload {
            DiscoveredPayload::Preparsed(s) => Ok(s.clone()),
            _ => Err("unsupported payload".to_owned()),
        }
    }

    fn read_raw_event(
        &self,
        _source_path: &Path,
        seq: i64,
    ) -> flock_sessiongraph::Result<Option<Value>> {
        if let Some(ref val) = self.raw_event
            && val["seq"].as_i64() == Some(seq)
        {
            return Ok(Some(val.clone()));
        }
        Ok(None)
    }
}

fn make_entry(seq: i64, time: i64, turn: Option<i64>, kind: &'static str, text: &str) -> ParsedEntry {
    ParsedEntry {
        seq,
        time,
        turn,
        kind,
        text: text.to_owned(),
        clipped: false,
    }
}

fn table_exists(conn: &Connection, name: &str) -> bool {
    conn.query_row(
        "SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = ?1 LIMIT 1",
        params![name],
        |_| Ok(true),
    )
    .unwrap_or(false)
}

fn index_exists(conn: &Connection, name: &str) -> bool {
    conn.query_row(
        "SELECT 1 FROM sqlite_master WHERE type = 'index' AND name = ?1 LIMIT 1",
        params![name],
        |_| Ok(true),
    )
    .unwrap_or(false)
}

fn column_exists(conn: &Connection, table: &str, column: &str) -> bool {
    let mut stmt = conn.prepare(&format!("PRAGMA table_info({table})")).unwrap();
    let rows = stmt.query_map([], |r| r.get::<_, String>(1)).unwrap();
    rows.flatten().any(|name| name == column)
}

#[test]
fn v5_index_opens_readonly_and_migrates_in_place_to_v6_with_session_file_and_raw_seq() {
    let tmp = TempDir::new().unwrap();
    let index_path = tmp.path().join("v5.db");

    // Create a minimal Schema v5 database (no entry.raw_seq, no session_file, no embedder_* meta).
    let conn = Connection::open(&index_path).unwrap();
    conn.execute_batch(
        "CREATE TABLE meta (key TEXT PRIMARY KEY, value TEXT NOT NULL);
         CREATE TABLE session (
           id TEXT PRIMARY KEY, source TEXT NOT NULL, workspace TEXT NOT NULL, title TEXT,
           created_at INTEGER NOT NULL, last_at INTEGER NOT NULL, parent_session TEXT,
           origin TEXT, agent_preset TEXT, turns INTEGER NOT NULL DEFAULT 0,
           entries INTEGER NOT NULL DEFAULT 0, source_path TEXT NOT NULL,
           source_mtime INTEGER NOT NULL, source_size INTEGER NOT NULL
         );
         CREATE TABLE entry (
           id INTEGER PRIMARY KEY, session_id TEXT NOT NULL, seq INTEGER NOT NULL,
           time INTEGER NOT NULL, turn INTEGER, kind TEXT NOT NULL,
           text TEXT NOT NULL, clipped INTEGER NOT NULL DEFAULT 0
         );
         CREATE VIRTUAL TABLE entry_fts USING fts5(
           tokens, content = '', contentless_delete = 1,
           tokenize = 'unicode61 remove_diacritics 0'
         );
         CREATE TABLE session_digest (
           id INTEGER PRIMARY KEY, source TEXT NOT NULL, session_id TEXT NOT NULL,
           chunk_idx INTEGER NOT NULL, workspace TEXT NOT NULL, title TEXT,
           start_seq INTEGER NOT NULL, end_seq INTEGER NOT NULL,
           start_turn INTEGER, end_turn INTEGER, start_time INTEGER NOT NULL,
           end_time INTEGER NOT NULL, intent TEXT NOT NULL DEFAULT '',
           conclusion TEXT NOT NULL DEFAULT '', errors TEXT NOT NULL DEFAULT '',
           files_json TEXT NOT NULL DEFAULT '[]', digest_text TEXT NOT NULL,
           vec_blob BLOB NOT NULL, vec_norm REAL NOT NULL DEFAULT 0.0,
           UNIQUE(source, session_id, chunk_idx)
         );
         CREATE VIRTUAL TABLE digest_fts USING fts5(
           tokens, content = '', contentless_delete = 1,
           tokenize = 'unicode61 remove_diacritics 0'
         );
         INSERT INTO meta (key, value) VALUES ('schema_version', '5'), ('indexed_at', '1000');
         INSERT INTO session VALUES ('s-v5', 'dsh', '/ws/app', 'V5 Title', 100, 200, NULL, NULL, NULL, 1, 2, '/tmp/s-v5.jsonl', 1, 10);
         INSERT INTO entry VALUES (1, 's-v5', 1, 100, 1, 'user', 'Check src/main.rs', 0);
         INSERT INTO entry VALUES (2, 's-v5', 2, 200, 1, 'tool', 'read_file {\"path\":\"/ws/app/src/main.rs\"}', 0);
         INSERT INTO entry VALUES (3, 's-v5', 3, 201, 1, 'tool', 'run_command {\"path\":\"/dev/null\"}', 0);
         INSERT INTO session_digest (source, session_id, chunk_idx, workspace, title, start_seq, end_seq, start_turn, end_turn, start_time, end_time, intent, conclusion, errors, files_json, digest_text, vec_blob, vec_norm)
           VALUES ('dsh', 's-v5', 0, '/ws/app', 'V5 Title', 1, 3, 1, 1, 100, 201, 'Check src/main.rs', '', '', '[\"src/main.rs\"]', 'Q: Check src/main.rs', X'01020304', 5.0);",
    )
    .unwrap();
    drop(conn);

    // 1. Read-only compatibility on v5 works cleanly without mutating the DB.
    let engine = SessionGraphEngine::new(SessionGraphConfig::isolated(&index_path));
    let st = engine
        .query(SessionGraphQuery {
            operation: Some("status".to_owned()),
            ..Default::default()
        })
        .unwrap();
    assert_eq!(st["schemaVersion"], 5);
    let touched_v5 = engine
        .query(SessionGraphQuery {
            operation: Some("touched".to_owned()),
            ..Default::default()
        })
        .unwrap();
    let v5_paths: Vec<&str> = touched_v5["files"]
        .as_array()
        .unwrap()
        .iter()
        .map(|f| f["path"].as_str().unwrap())
        .collect();
    assert!(v5_paths.contains(&"/ws/app/src/main.rs"));
    assert!(!v5_paths.contains(&"/dev/null"));

    // 2. Write triggers in-place v5 -> v6 migration, adds raw_seq, creates & backfills session_file,
    //    adds idx_digest_end_time, persists embedder_model_id/dim, and re-embeds mismatched vec_blob.
    let plan = write::WritePlan {
        index_path: &index_path,
        force: false,
        preserve_existing: false,
        sessions: &[],
        removed: &[],
        workspaces: &[],
        workspace_sources: &[],
        discovered: 1,
        failed: 0,
        indexed_at: 2000,
    };
    write::write_index(&plan).unwrap();

    let conn = Connection::open(&index_path).unwrap();
    let schema_ver: String = conn
        .query_row("SELECT value FROM meta WHERE key = 'schema_version'", [], |r| r.get(0))
        .unwrap();
    assert_eq!(schema_ver, SCHEMA_VERSION.to_string());
    assert!(column_exists(&conn, "entry", "raw_seq"));
    assert!(table_exists(&conn, "session_file"));
    assert!(index_exists(&conn, "idx_session_file_path"));
    assert!(index_exists(&conn, "idx_session_file_session"));
    assert!(index_exists(&conn, "idx_session_file_ws_last"));
    assert!(index_exists(&conn, "idx_digest_end_time"));

    let sf_count: i64 = conn
        .query_row("SELECT COUNT(*) FROM session_file WHERE session_id = 's-v5'", [], |r| r.get(0))
        .unwrap();
    assert_eq!(sf_count, 1);

    let (blob_len, vec_norm): (i64, f64) = conn
        .query_row(
            "SELECT length(vec_blob), vec_norm FROM session_digest WHERE session_id = 's-v5'",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap();
    assert_eq!(blob_len, 512, "mismatched v5 4-byte vector must be re-embedded to 512 bytes");
    assert!(vec_norm > 0.0);

    let model_id: String = conn
        .query_row("SELECT value FROM meta WHERE key = 'embedder_model_id'", [], |r| r.get(0))
        .unwrap();
    let dim: String = conn
        .query_row("SELECT value FROM meta WHERE key = 'embedder_dim'", [], |r| r.get(0))
        .unwrap();
    assert_eq!(model_id, HashedCharNgramEmbedder::default().model_id());
    assert_eq!(dim, "512");
}

#[test]
fn duplicate_seq_monotonicity_prev_seq_before_seq_and_bounded_end_seq() {
    let tmp = TempDir::new().unwrap();
    let index_path = tmp.path().join("mono.db");
    let sess = ParsedSession {
        id: "sess-mono".to_owned(),
        cwd: "/ws/demo".to_owned(),
        created_at: 100,
        last_at: 600,
        title: Some("Monotonic Seq".to_owned()),
        parent_session: None,
        origin: Some("dsh".to_owned()),
        agent_preset: None,
        turns: 3,
        entries: vec![
            make_entry(1, 100, Some(1), "user", "first prompt"),
            make_entry(2, 200, Some(1), "assistant", "thinking and calling tool"),
            make_entry(2, 201, Some(1), "tool", r#"read_file {"path":"/ws/demo/a.rs"}"#),
            make_entry(3, 300, Some(2), "user", "second prompt"),
            make_entry(4, 400, Some(2), "assistant", "second answer"),
            make_entry(5, 500, Some(3), "user", "third prompt"),
            make_entry(6, 600, Some(3), "assistant", "third answer"),
        ],
    };

    let engine = SessionGraphEngine::with_scanners(
        SessionGraphConfig::isolated(&index_path),
        vec![Box::new(MemScanner {
            source_id: "dsh",
            sessions: vec![("/tmp/mono.jsonl".to_owned(), sess, 10, 100)],
            raw_event: None,
        })],
    );
    engine.index(IndexRequest::default()).unwrap();

    // Unbounded query: window.boundedEndSeq must be null.
    let unbounded = engine
        .query(SessionGraphQuery {
            operation: Some("session".to_owned()),
            session_id: Some("sess-mono".to_owned()),
            ..Default::default()
        })
        .unwrap();
    assert!(unbounded["window"]["boundedEndSeq"].is_null());
    let entries = unbounded["entries"].as_array().unwrap();
    let seqs: Vec<i64> = entries.iter().map(|e| e["seq"].as_i64().unwrap()).collect();
    let event_seqs: Vec<i64> = entries.iter().map(|e| e["eventSeq"].as_i64().unwrap()).collect();
    assert_eq!(seqs, vec![1, 2, 3, 4, 5, 6, 7]);
    assert_eq!(event_seqs, vec![1, 2, 2, 3, 4, 5, 6]);

    // Bounded query (end_seq = 5): window.boundedEndSeq must be 5.
    let bounded = engine
        .query(SessionGraphQuery {
            operation: Some("session".to_owned()),
            session_id: Some("sess-mono".to_owned()),
            start_seq: Some(4),
            end_seq: Some(5),
            ..Default::default()
        })
        .unwrap();
    assert_eq!(bounded["window"]["boundedEndSeq"], 5);
    assert_eq!(bounded["prevSeq"], 3);

    // Upward pagination using before_seq = 4, limit = 2 returns seq [2, 3] and prevSeq = 1.
    let earlier = engine
        .query(SessionGraphQuery {
            operation: Some("session".to_owned()),
            session_id: Some("sess-mono".to_owned()),
            before_seq: Some(4),
            limit: Some(2),
            ..Default::default()
        })
        .unwrap();
    let earlier_seqs: Vec<i64> = earlier["entries"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["seq"].as_i64().unwrap())
        .collect();
    assert_eq!(earlier_seqs, vec![2, 3]);
    assert_eq!(earlier["prevSeq"], 1);
    assert!(earlier["window"]["boundedEndSeq"].is_null());

    // First page has prevSeq = null.
    let first = engine
        .query(SessionGraphQuery {
            operation: Some("session".to_owned()),
            session_id: Some("sess-mono".to_owned()),
            before_seq: Some(2),
            limit: Some(2),
            ..Default::default()
        })
        .unwrap();
    assert_eq!(first["entries"].as_array().unwrap().len(), 1);
    assert!(first["prevSeq"].is_null());
}

#[test]
fn redacts_secrets_on_write_and_slims_tool_fts_and_syncs_session_file_on_update_delete() {
    let tmp = TempDir::new().unwrap();
    let index_path = tmp.path().join("redact.db");
    let big_tool_body = format!(
        "run_command {{\"path\":\"/ws/app/src/auth.rs\",\"out\":\"OPENAI_API_KEY=sk-proj-1234567890abcdef1234567890 {}\"}}",
        "filler_noise_token ".repeat(60)
    );
    assert!(big_tool_body.chars().count() > 800);
    let slimmed = build_entry_fts_text("tool", &big_tool_body);
    assert!(slimmed.chars().count() <= 400);

    let sess = ParsedSession {
        id: "sess-sec".to_owned(),
        cwd: "/ws/app".to_owned(),
        created_at: 100,
        last_at: 300,
        title: Some("Auth debug".to_owned()),
        parent_session: None,
        origin: Some("dsh".to_owned()),
        agent_preset: None,
        turns: 1,
        entries: vec![
            make_entry(
                1,
                100,
                Some(1),
                "user",
                "Fix Authorization: Bearer eyJhbGciOiJIUzI1NiIsInR5cCI6IkpXVCJ9.aaa.bbb and ghp_1234567890abcdef1234567890abcdef",
            ),
            make_entry(2, 200, Some(1), "tool", &big_tool_body),
            make_entry(
                3,
                250,
                Some(1),
                "tool_result",
                "[run_command error] error[E0502]: cannot borrow\npostgres://admin:topsecret@db:5432/prod",
            ),
            make_entry(4, 300, Some(1), "assistant", "Rotated secret and fixed borrow error."),
        ],
    };

    let engine = SessionGraphEngine::with_scanners(
        SessionGraphConfig::isolated(&index_path),
        vec![Box::new(MemScanner {
            source_id: "dsh",
            sessions: vec![("/tmp/sec.jsonl".to_owned(), sess, 10, 100)],
            raw_event: None,
        })],
    );
    engine.index(IndexRequest::default()).unwrap();

    // Verify no raw secret persists in entry or session_digest.
    let conn = Connection::open(&index_path).unwrap();
    let entry_leak: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM entry WHERE text LIKE '%eyJhbGci%' OR text LIKE '%ghp_12345%' OR text LIKE '%sk-proj-12345%' OR text LIKE '%topsecret%'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(entry_leak, 0);
    let digest_leak: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM session_digest WHERE digest_text LIKE '%eyJhbGci%' OR errors LIKE '%topsecret%' OR intent LIKE '%ghp_12345%'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(digest_leak, 0);

    let sf_before = engine
        .query(SessionGraphQuery {
            operation: Some("touched".to_owned()),
            ..Default::default()
        })
        .unwrap();
    assert_eq!(sf_before["files"][0]["path"], "/ws/app/src/auth.rs");

    // Incremental update removes session when scanner stops yielding it -> session_file cleaned.
    let engine_empty = SessionGraphEngine::with_scanners(
        SessionGraphConfig::isolated(&index_path),
        vec![Box::new(MemScanner {
            source_id: "dsh",
            sessions: vec![],
            raw_event: None,
        })],
    );
    engine_empty.index(IndexRequest::default()).unwrap();
    let sf_after = engine_empty
        .query(SessionGraphQuery {
            operation: Some("touched".to_owned()),
            ..Default::default()
        })
        .unwrap();
    assert_eq!(sf_after["total"], 0);
}

#[test]
fn recall_supports_has_errors_file_kinds_match_signals_and_clamps_limit_200() {
    let tmp = TempDir::new().unwrap();
    let index_path = tmp.path().join("filters.db");
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as i64;

    let mut sessions = Vec::new();
    // Add 1 error session touching query.rs
    sessions.push((
        "/tmp/err.jsonl".to_owned(),
        ParsedSession {
            id: "sess-err".to_owned(),
            cwd: "/ws/flock".to_owned(),
            created_at: now - 10_000,
            last_at: now - 5_000,
            title: Some("Fix query panic".to_owned()),
            parent_session: None,
            origin: Some("dsh".to_owned()),
            agent_preset: None,
            turns: 1,
            entries: vec![
                make_entry(1, now - 10_000, Some(1), "user", "uniquealpha fix query.rs"),
                make_entry(2, now - 8_000, Some(1), "tool", r#"edit_file {"path":"/ws/flock/src/query.rs"}"#),
                make_entry(3, now - 6_000, Some(1), "tool_result", "[cargo error] error[E0308]: mismatched types"),
                make_entry(4, now - 5_000, Some(1), "assistant", "Fixed uniquealpha query panic."),
            ],
        },
        1,
        100,
    ));
    // Add 210 clean sessions matching uniquealpha to prove MAX_RECALL_LIMIT = 200 clamp.
    for i in 0..210 {
        sessions.push((
            format!("/tmp/ok-{i}.jsonl"),
            ParsedSession {
                id: format!("sess-ok-{i}"),
                cwd: "/ws/flock".to_owned(),
                created_at: now - 20_000 - i,
                last_at: now - 15_000 - i,
                title: Some(format!("Clean session {i}")),
                parent_session: None,
                origin: Some("dsh".to_owned()),
                agent_preset: None,
                turns: 1,
                entries: vec![
                    make_entry(1, now - 20_000 - i, Some(1), "user", &format!("uniquealpha clean note {i}")),
                    make_entry(2, now - 15_000 - i, Some(1), "assistant", "We discussed error handling cleanly with 0 errors."),
                ],
            },
            1,
            100,
        ));
    }

    let engine = SessionGraphEngine::with_scanners(
        SessionGraphConfig::isolated(&index_path),
        vec![Box::new(MemScanner {
            source_id: "dsh",
            sessions,
            raw_event: None,
        })],
    );
    engine.index(IndexRequest::default()).unwrap();

    // 1. Clamp limit: Some(999) MUST be clamped to <= 200.
    let clamped = engine
        .query(SessionGraphQuery {
            operation: Some("recall".to_owned()),
            query: Some("uniquealpha".to_owned()),
            limit: Some(999),
            ..Default::default()
        })
        .unwrap();
    let count = clamped["cards"].as_array().unwrap().len();
    assert!(count <= 200 && count > 0, "expected clamped count in 1..=200, got {count}");

    // 2. has_errors: Some(true) keeps only the real compiler error session (not prose "error handling").
    let err_only = engine
        .query(SessionGraphQuery {
            operation: Some("recall".to_owned()),
            query: Some("uniquealpha".to_owned()),
            has_errors: Some(true),
            ..Default::default()
        })
        .unwrap();
    let err_cards = err_only["cards"].as_array().unwrap();
    assert_eq!(err_cards.len(), 1);
    assert_eq!(err_cards[0]["sessionId"], "sess-err");
    assert_eq!(err_cards[0]["matchSignals"]["exactAnd"], true);
    assert_eq!(err_cards[0]["matchSignals"]["termCoverage"], 1.0);

    // 3. file filter + kinds filter work cleanly.
    let by_file = engine
        .query(SessionGraphQuery {
            operation: Some("recall".to_owned()),
            query: Some("uniquealpha".to_owned()),
            file: Some("query.rs".to_owned()),
            kinds: Some(vec!["tool_result".to_owned()]),
            ..Default::default()
        })
        .unwrap();
    let file_cards = by_file["cards"].as_array().unwrap();
    assert_eq!(file_cards.len(), 1);
    assert_eq!(file_cards[0]["sessionId"], "sess-err");
}

#[test]
fn digest_carries_forward_turn_intent_into_continuation_chunks() {
    let long_body = "x".repeat(3_500);
    let entries = vec![
        make_entry(1, 100, Some(1), "user", "Investigate database deadlock"),
        make_entry(2, 110, Some(1), "assistant", &long_body),
        make_entry(3, 120, Some(1), "tool", r#"read_file {"path":"/ws/app/src/db.rs"}"#),
        make_entry(4, 130, Some(1), "tool_result", &long_body),
        make_entry(5, 140, Some(1), "assistant", "Found lock ordering bug."),
        make_entry(6, 150, Some(1), "assistant", "Applied mutex fix."),
    ];
    let chunks = extract_session_digests_with_workspace(Some("Deadlock"), "/ws/app", &entries);
    assert!(chunks.len() >= 2, "expected turn split into continuation chunks");
    for c in &chunks {
        assert_eq!(c.intent, "Investigate database deadlock");
        if !c.files.is_empty() {
            assert!(c.files.contains(&"src/db.rs".to_owned()));
        }
    }
}

#[test]
fn event_calls_scanner_hook_first_and_antigravity_hydrates_transcript_full() {
    let tmp = TempDir::new().unwrap();
    let index_path = tmp.path().join("event.db");

    // 1. Custom scanner read_raw_event hook takes priority over file reader.
    let custom_sess = ParsedSession {
        id: "custom-ev".to_owned(),
        cwd: "/ws/custom".to_owned(),
        created_at: 10,
        last_at: 20,
        title: Some("Custom".to_owned()),
        parent_session: None,
        origin: Some("custom".to_owned()),
        agent_preset: None,
        turns: 1,
        entries: vec![make_entry(7, 20, Some(1), "user", "hello hook")],
    };
    let engine = SessionGraphEngine::with_scanners(
        SessionGraphConfig::isolated(&index_path),
        vec![Box::new(MemScanner {
            source_id: "custom",
            sessions: vec![("/nonexistent/custom.db".to_owned(), custom_sess, 1, 10)],
            raw_event: Some(json!({
                "seq": 7,
                "time": 20,
                "type": "hook_event",
                "data": {"hydrated": true}
            })),
        })],
    );
    engine.index(IndexRequest::default()).unwrap();
    let ev = engine
        .query(SessionGraphQuery {
            operation: Some("event".to_owned()),
            session_id: Some("custom-ev".to_owned()),
            seq: Some(7),
            ..Default::default()
        })
        .unwrap();
    assert_eq!(ev["event"]["type"], "hook_event");
    assert_eq!(ev["event"]["data"]["hydrated"], true);

    // 2. Built-in AntigravityScanner hydrates truncated_fields from sibling transcript_full.jsonl.
    let ag_root = tmp.path().join("brain");
    let logs = ag_root.join("ag-hyd/.system_generated/logs");
    fs::create_dir_all(&logs).unwrap();
    fs::write(
        logs.join("transcript.jsonl"),
        r#"{"step_index":1,"source":"USER_EXPLICIT","type":"USER_INPUT","created_at":"2026-12-01T00:00:01Z","content":"short...","truncated_fields":["content"]}"#,
    )
    .unwrap();
    fs::write(
        logs.join("transcript_full.jsonl"),
        r#"{"step_index":1,"source":"USER_EXPLICIT","type":"USER_INPUT","created_at":"2026-12-01T00:00:01Z","content":"full untruncated transcript payload"}"#,
    )
    .unwrap();

    let ag_index = tmp.path().join("ag.db");
    let mut cfg = SessionGraphConfig::isolated(&ag_index);
    cfg.antigravity_root = Some(ag_root);
    let ag_engine = SessionGraphEngine::new(cfg);
    ag_engine.index(IndexRequest::default()).unwrap();
    let ag_ev = ag_engine
        .query(SessionGraphQuery {
            operation: Some("event".to_owned()),
            session_id: Some("ag-hyd".to_owned()),
            seq: Some(1),
            ..Default::default()
        })
        .unwrap();
    assert_eq!(
        ag_ev["event"]["record"]["content"],
        "full untruncated transcript payload"
    );
}

#[test]
fn embedder_model_id_drift_triggers_automatic_reembed() {
    struct AltEmbedder;
    impl LocalEmbedder for AltEmbedder {
        fn dim(&self) -> usize {
            16
        }
        fn embed(&self, _text: &str) -> Vec<f32> {
            vec![0.25; 16]
        }
        fn model_id(&self) -> &'static str {
            "alt-embedder-16d"
        }
    }

    let tmp = TempDir::new().unwrap();
    let index_path = tmp.path().join("reembed.db");
    let sess = ParsedSession {
        id: "s-emb".to_owned(),
        cwd: "/ws".to_owned(),
        created_at: 10,
        last_at: 20,
        title: Some("Embed drift".to_owned()),
        parent_session: None,
        origin: Some("dsh".to_owned()),
        agent_preset: None,
        turns: 1,
        entries: vec![make_entry(1, 20, Some(1), "user", "test re-embed")],
    };

    let e1 = SessionGraphEngine::with_scanners(
        SessionGraphConfig::isolated(&index_path),
        vec![Box::new(MemScanner {
            source_id: "dsh",
            sessions: vec![("/tmp/emb.jsonl".to_owned(), sess.clone(), 1, 10)],
            raw_event: None,
        })],
    );
    e1.index(IndexRequest::default()).unwrap();

    // Switch embedder (same unchanged file!) -> incremental index must detect drift & re-embed.
    let e2 = SessionGraphEngine::with_scanners(
        SessionGraphConfig::isolated(&index_path),
        vec![Box::new(MemScanner {
            source_id: "dsh",
            sessions: vec![("/tmp/emb.jsonl".to_owned(), sess, 1, 10)],
            raw_event: None,
        })],
    )
    .with_embedder(Box::new(AltEmbedder));
    e2.index(IndexRequest::default()).unwrap();

    let conn = Connection::open(&index_path).unwrap();
    let blob_len: i64 = conn
        .query_row("SELECT length(vec_blob) FROM session_digest WHERE session_id = 's-emb'", [], |r| r.get(0))
        .unwrap();
    let model_id: String = conn
        .query_row("SELECT value FROM meta WHERE key = 'embedder_model_id'", [], |r| r.get(0))
        .unwrap();
    assert_eq!(blob_len, 16);
    assert_eq!(model_id, "alt-embedder-16d");
}
