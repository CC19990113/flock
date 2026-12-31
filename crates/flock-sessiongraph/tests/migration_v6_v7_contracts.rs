//! Independent on-disk fixtures. Never build a legacy database from the current DDL.
use std::{fs, path::Path};

use flock_sessiongraph::{
    IndexRequest, IndexState, SCHEMA_VERSION, SessionGraphConfig, SessionGraphEngine,
    SessionGraphError, SessionGraphQuery, db_quick_check, index_state, normalize_source_key,
    prune_older_than, vacuum_and_checkpoint,
};
use rusqlite::Connection;
use serde_json::{Value, json};
use tempfile::TempDir;

struct Fixture {
    engine: SessionGraphEngine,
    dir: TempDir,
}

impl Fixture {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let mut config = SessionGraphConfig::isolated(dir.path().join("index.db"));
        let root = dir.path().join("sessions");
        let log = root.join("work/current");
        fs::create_dir_all(&log).unwrap();
        let rows = [
            json!({"type":"session","version":4,"id":"current","createdAt":100,"cwd":"/work"}),
            json!({"type":"user/message","seq":1,"time":101,"data":{"turn":1,
                "source":{"kind":"user"},"content":[{"type":"text","text":"migration 当前记录"}]}}),
        ];
        let text = rows.map(|r| r.to_string()).join("\n");
        fs::write(
            log.join("session.v4.jsonl.zstd"),
            zstd::encode_all(text.as_bytes(), 1).unwrap(),
        )
        .unwrap();
        config.dsh_sessions_root = Some(root);
        Self {
            engine: SessionGraphEngine::new(config),
            dir,
        }
    }

    fn path(&self) -> &Path {
        self.engine.index_path()
    }

    fn connect(&self) -> Connection {
        Connection::open(self.path()).unwrap()
    }

    fn legacy(version: i64) -> Self {
        assert!((3..=6).contains(&version));
        let db = Self::new();
        let conn = db.connect();
        conn.execute_batch(
            "PRAGMA journal_mode=WAL;
             CREATE TABLE meta(key TEXT PRIMARY KEY, value TEXT NOT NULL);
             CREATE TABLE session(
                id TEXT PRIMARY KEY, source TEXT, workspace TEXT, title TEXT,
                created_at INTEGER, last_at INTEGER, parent_session TEXT, origin TEXT,
                agent_preset TEXT, turns INTEGER, entries INTEGER,
                source_path TEXT, source_mtime INTEGER, source_size INTEGER);
             CREATE TABLE entry(
                id INTEGER PRIMARY KEY, session_id TEXT, seq INTEGER, time INTEGER,
                turn INTEGER, kind TEXT, text TEXT, clipped INTEGER);
             CREATE VIRTUAL TABLE entry_fts USING fts5(tokens, content='', contentless_delete=1);
             INSERT INTO session VALUES
                ('legacy','dsh','/work','Record',10,20,NULL,NULL,NULL,1,1,'old.log',1,1);
             INSERT INTO entry VALUES (13,'legacy',1,20,1,'user','migration history',0);
             INSERT INTO entry_fts(rowid,tokens) VALUES(13,'migration history');",
        )
        .unwrap();
        conn.execute(
            "INSERT INTO meta VALUES('schema_version',?1),('indexed_at','20')",
            [version.to_string()],
        )
        .unwrap();
        if version >= 5 {
            conn.execute_batch(
                "CREATE TABLE session_digest(
                    id INTEGER PRIMARY KEY, source TEXT, session_id TEXT, chunk_idx INTEGER,
                    workspace TEXT, title TEXT, start_seq INTEGER, end_seq INTEGER,
                    start_turn INTEGER, end_turn INTEGER, start_time INTEGER, end_time INTEGER,
                    intent TEXT, conclusion TEXT, errors TEXT, files_json TEXT, digest_text TEXT,
                    vec_blob BLOB, vec_norm REAL);
                 CREATE VIRTUAL TABLE digest_fts USING fts5(tokens, content='', contentless_delete=1);
                 INSERT INTO session_digest VALUES
                    (27,'dsh','legacy',0,'/work','Record',1,1,1,1,10,20,
                     'review','','','[]','migration summary',X'',0);
                 INSERT INTO digest_fts(rowid,tokens) VALUES(27,'migration summary');"
            ).unwrap();
        }
        if version == 6 {
            conn.execute_batch(
                "ALTER TABLE entry ADD COLUMN raw_seq INTEGER;
                 UPDATE entry SET raw_seq=19;
                 CREATE TABLE session_file(path TEXT, session_id TEXT, source TEXT,
                    workspace TEXT, tool_name TEXT, count INTEGER, last_at INTEGER);
                 INSERT INTO meta VALUES('embedder_model_id','previous'),('embedder_dim','8');",
            )
            .unwrap();
        }
        db
    }

    fn version(&self) -> i64 {
        self.connect()
            .query_row(
                "SELECT CAST(value AS INTEGER) FROM meta WHERE key='schema_version'",
                [],
                |r| r.get(0),
            )
            .unwrap()
    }

    fn query(&self, op: &str) -> Value {
        self.engine.query(request(op)).unwrap()
    }

    fn assert_no_staging_files(&self) {
        for name in [
            "index.db.tmp",
            "index.db.tmp-wal",
            "index.db.tmp-shm",
            "index.db.tmp-journal",
        ] {
            assert!(!self.dir.path().join(name).exists(), "{name}");
        }
    }
}

fn request(op: &str) -> SessionGraphQuery {
    SessionGraphQuery {
        operation: Some(op.into()),
        query: Some("migration".into()),
        ..Default::default()
    }
}

fn assert_degraded(result: &Value, status: &str, reason: &str) {
    assert_eq!(result["degraded"], true);
    for key in ["vectorStatus", "vector_status"] {
        assert_eq!(result[key], status);
    }
    for key in ["degradedReason", "degraded_reason"] {
        assert_eq!(result[key], reason);
    }
    assert_eq!(result["cards"][0]["matchSignals"]["bm25Rank"], 1);
    assert_eq!(
        result["cards"][0]["matchSignals"].get("vecScore"),
        Some(&Value::Null)
    );
}

#[test]
fn legacy_reads_use_entry_or_digest_bm25_without_migrating() {
    for version in 4..=6 {
        let db = Fixture::legacy(version);
        let original = fs::read(db.path()).unwrap();
        assert_eq!(index_state(db.path()), IndexState::Valid);
        assert_eq!(db.query("status")["schemaVersion"], version);
        let hits = db.query("search");
        assert_eq!(hits["hits"][0]["sessionId"], "legacy");
        assert_eq!(hits["total"], 1);
        let recall = db.query("recall");
        assert_eq!(recall["total"], 1);
        assert_eq!(recall["cards"][0]["sessionId"], "legacy");
        if version == 4 {
            assert_degraded(
                &recall,
                "unavailable",
                "digest index unavailable; using entry BM25",
            );
            assert!(
                recall["cards"][0]["digest"]
                    .as_str()
                    .unwrap()
                    .contains("history")
            );
        } else {
            assert_degraded(
                &recall,
                "model_mismatch",
                "missing or incompatible embedder_model_id",
            );
            assert_eq!(recall["cards"][0]["digest"], "migration summary");
        }
        let evidence = db
            .engine
            .query(SessionGraphQuery {
                session_id: Some("legacy".into()),
                ..request("memory_evidence")
            })
            .unwrap();
        assert_eq!(
            evidence["evidence"][0]["eventSeq"],
            if version == 6 { 19 } else { 1 }
        );
        assert_eq!(db.version(), version);
        assert_eq!(fs::read(db.path()).unwrap(), original);
        assert!(!db.dir.path().join("index.db.lock").exists());
    }
}

#[test]
fn v3_status_offers_rebuild_without_opening_legacy_data_for_queries() {
    let db = Fixture::legacy(3);
    let original = fs::read(db.path()).unwrap();
    let status = db.query("status");
    assert_eq!(status["indexed"], false);
    assert_eq!(status["schemaVersion"], 3);
    assert_eq!(status["needsRebuild"], true);
    assert_eq!(status["bytes"], original.len());
    let error = db.engine.query(request("search")).unwrap_err();
    assert_eq!(error.code(), "SESSIONGRAPH_INVALID_REQUEST");
    assert!(error.to_string().contains("flock sessiongraph index"));
    assert_eq!(fs::read(db.path()).unwrap(), original);

    db.engine.index(IndexRequest::default()).unwrap();
    let status = db.query("status");
    assert_eq!(status["indexed"], true);
    assert_eq!(status["schemaVersion"], 7);
    assert!(status.get("needsRebuild").is_none());
    assert_eq!(db.query("search")["hits"][0]["sessionId"], "current");
}

#[test]
fn v3_rebuild_keeps_the_original_when_the_source_or_snapshot_is_unreadable() {
    for missing_source in [true, false] {
        let db = Fixture::legacy(3);
        if missing_source {
            fs::rename(db.dir.path().join("sessions"), db.dir.path().join("moved")).unwrap();
        } else {
            db.connect().execute_batch("DROP TABLE session").unwrap();
        }
        let original = fs::read(db.path()).unwrap();
        let error = db.engine.index(IndexRequest::default()).unwrap_err();
        if missing_source {
            assert!(
                error.to_string().contains("retaining legacy index"),
                "{error}"
            );
        } else {
            assert_eq!(error.code(), "SESSIONGRAPH_CORRUPT");
        }
        assert_eq!(fs::read(db.path()).unwrap(), original);
        db.assert_no_staging_files();
    }
}

#[test]
fn legacy_writes_rebuild_and_publish_a_self_contained_v7() {
    assert_eq!(SCHEMA_VERSION, 7);
    for version in 3..=6 {
        let db = Fixture::legacy(version);
        let report = db.engine.index(IndexRequest::default()).unwrap();
        assert_eq!((report.sessions, report.entries), (1, 1));
        assert!(report.failed.is_empty());
        db.assert_no_staging_files();
        for suffix in ["-wal", "-shm", "-journal"] {
            assert!(!db.dir.path().join(format!("index.db{suffix}")).exists());
        }
        // A copy of just the published main file must contain all committed pages.
        let copy = db.dir.path().join("published.db");
        fs::copy(db.path(), &copy).unwrap();
        let check = db_quick_check(&copy).unwrap();
        assert!(check.ok);
        assert_eq!(check.messages, ["ok"]);
        assert_eq!(db.version(), 7);
        let conn = Connection::open(copy).unwrap();
        assert_eq!(
            conn.query_row("PRAGMA journal_mode", [], |r| r.get::<_, String>(0))
                .unwrap(),
            "wal"
        );
        for name in [
            "observations",
            "observations_fts",
            "memory_notes",
            "memory_notes_fts",
        ] {
            assert_eq!(
                conn.query_row(
                    "SELECT count(*) FROM sqlite_master WHERE type='table' AND name=?1",
                    [name],
                    |r| r.get::<_, usize>(0)
                )
                .unwrap(),
                1,
                "{name} after v{version}"
            );
        }
        let (key, path): (String, String) = conn
            .query_row(
                "SELECT source_key,source_path FROM session WHERE id='current'",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert!(!key.is_empty());
        assert_eq!(key, normalize_source_key(&path));
        assert_eq!(db.query("search")["hits"][0]["sessionId"], "current");
        let recall = db.query("recall");
        assert_eq!(recall["cards"][0]["sessionId"], "current");
        assert!(recall.get("degraded").is_none());
    }
}

#[test]
fn pinned_wal_reader_prevents_partial_publication_then_retry_succeeds() {
    let db = Fixture::legacy(6);
    let reader = db.connect();
    reader
        .execute_batch("BEGIN; SELECT * FROM session;")
        .unwrap();
    db.connect()
        .execute("UPDATE session SET title='New revision'", [])
        .unwrap();
    let err = db.engine.index(IndexRequest::default()).unwrap_err();
    assert_eq!(err.code(), "SESSIONGRAPH_BUSY", "{err}");
    db.assert_no_staging_files();
    drop(reader);
    assert_eq!(db.version(), 6);
    assert_eq!(db.query("search")["hits"][0]["title"], "New revision");
    db.engine.index(IndexRequest::default()).unwrap();
    assert_eq!(db.version(), 7);
    assert!(db_quick_check(db.path()).unwrap().ok);
}

#[test]
fn future_database_refuses_queries_rebuilds_and_maintenance_byte_for_byte() {
    let db = Fixture::new();
    db.connect()
        .execute_batch(
            "CREATE TABLE meta(key TEXT PRIMARY KEY, value TEXT);
         INSERT INTO meta VALUES('schema_version','8');
         CREATE TABLE future(data TEXT); INSERT INTO future VALUES('retain');",
        )
        .unwrap();
    let original = fs::read(db.path()).unwrap();
    let state = IndexState::UnsupportedNewer {
        found: 8,
        supported: 7,
    };
    assert_eq!(index_state(db.path()), state);
    for op in ["status", "search", "recall", "memory_index", "index"] {
        let err = db.engine.query(request(op)).unwrap_err();
        assert_eq!(err.code(), "SESSIONGRAPH_UNSUPPORTED_NEWER", "{op}");
        assert_eq!(err.to_string(), state.to_string());
    }
    for force in [false, true] {
        let err = db
            .engine
            .index(IndexRequest {
                force,
                ..Default::default()
            })
            .unwrap_err();
        assert_eq!(err.code(), "SESSIONGRAPH_UNSUPPORTED_NEWER");
        assert_eq!(fs::read(db.path()).unwrap(), original);
    }
    for err in [
        db_quick_check(db.path()).unwrap_err(),
        vacuum_and_checkpoint(db.path()).unwrap_err(),
        prune_older_than(db.path(), i64::MAX).unwrap_err(),
    ] {
        assert_eq!(err, state.to_string());
    }
    assert_eq!(db.version(), 8);
    assert_eq!(fs::read(db.path()).unwrap(), original);
    db.assert_no_staging_files();
}

#[test]
fn corrupt_and_busy_are_diagnosed_without_replacing_the_index() {
    for busy in [false, true] {
        let db = Fixture::new();
        let lock = if busy {
            db.engine.index(IndexRequest::default()).unwrap();
            let file = fs::File::open(db.dir.path().join("index.db.lock")).unwrap();
            file.try_lock().unwrap();
            Some(file)
        } else {
            fs::write(db.path(), b"damaged database fixture").unwrap();
            None
        };
        let before = fs::read(db.path()).unwrap();
        let state = index_state(db.path());
        let code = if busy {
            assert!(matches!(state, IndexState::Busy(_)));
            "SESSIONGRAPH_BUSY"
        } else {
            assert!(matches!(state, IndexState::Corrupt(_)));
            "SESSIONGRAPH_CORRUPT"
        };
        assert_eq!(db_quick_check(db.path()).unwrap_err(), state.to_string());
        assert_eq!(db.engine.query(request("search")).unwrap_err().code(), code);
        let error = db
            .engine
            .index(IndexRequest {
                force: true,
                ..Default::default()
            })
            .unwrap_err();
        assert_eq!(error.code(), code);
        assert_eq!(fs::read(db.path()).unwrap(), before);
        drop(lock);
        if busy {
            assert_eq!(index_state(db.path()), IndexState::Valid);
            assert!(db_quick_check(db.path()).unwrap().ok);
        }
    }
}

#[test]
fn quick_check_reports_constraint_damage_even_with_a_readable_schema() {
    let db = Fixture::new();
    db.engine.index(Default::default()).unwrap();
    db.connect()
        .execute_batch(
            "PRAGMA ignore_check_constraints=ON;
         INSERT INTO memory_notes(id,scope,scope_key,note_type,updated_at_ms,archived)
         VALUES('damaged','shared','','user',1,2);",
        )
        .unwrap();
    let check = db_quick_check(db.path()).unwrap();
    assert!(!check.ok);
    assert!(
        check
            .messages
            .iter()
            .any(|s| s.contains("CHECK constraint failed in memory_notes"))
    );
}

#[test]
fn invalid_source_cannot_force_an_empty_index_and_model_drift_keeps_lexical_hits() {
    let db = Fixture::new();
    db.engine.index(Default::default()).unwrap();
    let initial = db.query("recall");
    assert!(initial["cards"][0]["matchSignals"]["vecScore"].is_number());
    let bytes = fs::read(db.path()).unwrap();
    let err = db
        .engine
        .query(SessionGraphQuery {
            source: Some("unregistered".into()),
            force: Some(true),
            ..request("index")
        })
        .unwrap_err();
    assert!(matches!(err, SessionGraphError::InvalidRequest(_)));
    assert_eq!(fs::read(db.path()).unwrap(), bytes);
    db.connect()
        .execute(
            "UPDATE meta SET value='previous' WHERE key='embedder_model_id'",
            [],
        )
        .unwrap();
    let result = db.query("recall");
    assert_degraded(
        &result,
        "model_mismatch",
        "missing or incompatible embedder_model_id",
    );
    assert_eq!(result["cards"][0]["sessionId"], "current");
    assert_eq!(db.query("search")["total"], 1);
}

#[test]
fn contentless_fts_tracks_rowids_and_retrieval_excludes_archived_notes() {
    let db = Fixture::new();
    db.engine.index(Default::default()).unwrap();
    let conn = db.connect();
    // The fixture transcript also generates a "migration" observation. Isolate
    // the explicit rowids below and exercise deletion of its FTS posting.
    conn.execute_batch(
        "DELETE FROM observations WHERE session_id='current';
         INSERT INTO observations(rowid,id,session_id,source,workspace,obs_type,title,created_at_ms)
           VALUES(33,'decision','current','dsh','/work','decision','migration',10);
         INSERT INTO memory_notes(rowid,id,scope,scope_key,note_type,name,updated_at_ms)
           VALUES(47,'policy','shared','','project','migration',11);"
    ).unwrap();
    let check_fts = |term: &str, present: bool| {
        for (table, column, rowid) in [("observations", "title", 33), ("memory_notes", "name", 47)]
        {
            let sql = format!("SELECT rowid, {column} FROM {table}_fts WHERE {table}_fts MATCH ?1");
            let matches = conn
                .prepare(&sql)
                .unwrap()
                .query_map([term], |r| {
                    Ok((r.get::<_, i64>(0)?, r.get::<_, Option<String>>(1)?))
                })
                .unwrap()
                .collect::<Result<Vec<_>, _>>()
                .unwrap();
            let expected = if present { vec![(rowid, None)] } else { vec![] };
            assert_eq!(matches, expected, "{table} {term}");
        }
    };
    check_fts("migration", true);
    let page = db.query("memory_index");
    assert_eq!(page["observations"][0]["id"], "decision");
    assert_eq!(page["memoryNotes"][0]["id"], "policy");
    conn.execute_batch(
        "UPDATE observations SET title='revised';
         UPDATE memory_notes SET name='revised', archived=1;",
    )
    .unwrap();
    check_fts("migration", false);
    let revised = || {
        db.engine
            .query(SessionGraphQuery {
                query: Some("revised".into()),
                ..request("memory_index")
            })
            .unwrap()
    };
    assert_eq!(revised()["memoryNotes"], json!([]));
    assert_eq!(revised()["observations"][0]["title"], "revised");
    // Archive keeps the source row for restoration, but even raw MATCH must miss.
    let hits = |term: &str| {
        conn.query_row(
            "SELECT count(*) FROM memory_notes_fts WHERE memory_notes_fts MATCH ?1",
            [term],
            |r| r.get::<_, usize>(0),
        )
        .unwrap()
    };
    assert_eq!(hits("revised"), 0);
    assert_eq!(
        conn.query_row(
            "SELECT archived FROM memory_notes WHERE rowid=47",
            [],
            |r| r.get::<_, i64>(0)
        )
        .unwrap(),
        1
    );
    conn.execute_batch(
        "UPDATE memory_notes SET body='hidden';
        INSERT INTO memory_notes(id,scope,scope_key,note_type,body,updated_at_ms,archived)
          VALUES('other','shared','','user','hidden',12,1);",
    )
    .unwrap();
    assert_eq!(hits("hidden"), 0);
    assert_eq!(
        conn.query_row("SELECT count(*) FROM memory_notes_fts", [], |r| r
            .get::<_, usize>(0))
            .unwrap(),
        0
    );
    conn.execute("DELETE FROM memory_notes WHERE id='other'", [])
        .unwrap();
    conn.execute("UPDATE memory_notes SET archived=0", [])
        .unwrap();
    check_fts("revised", true);
    assert_eq!(hits("hidden"), 1);
    assert_eq!(revised()["memoryNotes"][0]["name"], "revised");
    conn.execute_batch("DELETE FROM observations; DELETE FROM memory_notes;")
        .unwrap();
    check_fts("revised", false);
    assert_eq!(revised()["observations"], json!([]));
    assert_eq!(revised()["memoryNotes"], json!([]));
}

#[test]
fn progressive_reads_and_session_context_bound_unicode_evidence() {
    let db = Fixture::new();
    db.engine.index(Default::default()).unwrap();
    let conn = db.connect();
    conn.execute("UPDATE entry SET raw_seq=42, text=?1", ["迁移".repeat(800)])
        .unwrap();
    let read = |op| {
        db.engine
            .query(SessionGraphQuery {
                operation: Some(String::from(op)),
                session_id: Some("current".into()),
                ..Default::default()
            })
            .unwrap()
    };
    let index = read("memory_index");
    let timeline = read("memory_timeline");
    let details = read("memory_details");
    let evidence = read("memory_evidence");
    assert_eq!(index["level"], "L1");
    assert_eq!(index["items"][0]["sessionId"], "current");
    assert!(index["items"][0].get("intent").is_none());
    assert_eq!(timeline["level"], "L2");
    assert!(timeline["items"][0]["intent"].is_string());
    assert_eq!(details["level"], "L3");
    assert_eq!(details["items"][0]["clipped"], true);
    assert_eq!(details["truncated"], true);
    assert_eq!(evidence["level"], "L4");
    assert_eq!(evidence["evidence"][0]["eventSeq"], 42);
    assert_eq!(evidence["evidence"][0]["text"], "迁移".repeat(800));
    let context = read("build_session_start_context");
    let text = context["context"].as_str().unwrap();
    assert!(text.contains("迁移"));
    assert!((998..=1000).contains(&text.len()));
    assert_eq!(context["estimatedTokens"], text.len());
}

#[test]
fn incremental_index_repairs_archived_postings_written_by_early_v7() {
    let db = Fixture::new();
    db.engine.index(Default::default()).unwrap();
    // Simulate an existing v7 database whose old triggers also indexed archived rows.
    db.connect()
        .execute_batch(
            "DROP TRIGGER IF EXISTS memory_notes_ai;
         DROP TRIGGER IF EXISTS memory_notes_au;
         DROP TRIGGER IF EXISTS memory_notes_active_ai;
         DROP TRIGGER IF EXISTS memory_notes_active_au;
         CREATE TRIGGER memory_notes_ai AFTER INSERT ON memory_notes BEGIN
           INSERT INTO memory_notes_fts(rowid,body) VALUES(new.rowid,new.body);
         END;
         CREATE TRIGGER memory_notes_au AFTER UPDATE ON memory_notes BEGIN
           DELETE FROM memory_notes_fts WHERE rowid=old.rowid;
           INSERT INTO memory_notes_fts(rowid,body) VALUES(new.rowid,new.body);
         END;
         INSERT INTO memory_notes(id,scope,scope_key,note_type,body,updated_at_ms,archived)
           VALUES('old','global','','project','migration',10,1),
                 ('current','global','','project','migration',11,0);",
        )
        .unwrap();
    let ids = || {
        db.connect()
            .query_row(
                "SELECT group_concat(n.id) FROM memory_notes_fts JOIN memory_notes n
         ON n.rowid=memory_notes_fts.rowid WHERE memory_notes_fts MATCH 'migration'",
                [],
                |r| r.get::<_, Option<String>>(0),
            )
            .unwrap()
    };
    assert_eq!(ids().unwrap().split(',').count(), 2);
    let visible = db.query("memory_index");
    assert_eq!(visible["memoryNotes"].as_array().unwrap().len(), 1);
    assert_eq!(visible["memoryNotes"][0]["id"], "current");
    db.engine.index(Default::default()).unwrap();
    assert_eq!(db.version(), 7);
    assert_eq!(ids().as_deref(), Some("current"));
    db.connect()
        .execute_batch(
            "UPDATE memory_notes SET archived=1-archived;
         INSERT INTO memory_notes(id,scope,scope_key,note_type,body,updated_at_ms,archived)
           VALUES('later','global','','project','migration',12,1);",
        )
        .unwrap();
    assert_eq!(ids().as_deref(), Some("old"));
    db.engine.index(Default::default()).unwrap();
    assert_eq!(ids().as_deref(), Some("old"));
    assert!(db_quick_check(db.path()).unwrap().ok);
}
