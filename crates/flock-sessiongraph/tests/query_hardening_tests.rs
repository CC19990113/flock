use std::path::Path;

use flock_sessiongraph::{
    DiscoveredSession, ParseLimits, ParsedSession, SessionGraphConfig, SessionGraphEngine,
    SessionGraphQuery, SessionSourceScanner, write,
};
use rusqlite::{Connection, params};
use serde_json::{Value, json};

fn fixture(root: &Path, log: &Path) -> (SessionGraphConfig, Connection) {
    let config = SessionGraphConfig::isolated(root.join("index.db"));
    let db = Connection::open(&config.index_path).unwrap();
    for statement in write::SCHEMA_STATEMENTS {
        db.execute_batch(statement).unwrap();
    }
    db.execute(
        "INSERT INTO meta VALUES ('schema_version', ?1)",
        [write::SCHEMA_VERSION.to_string()],
    )
    .unwrap();
    db.execute(
        "INSERT INTO session(id,source,workspace,title,created_at,last_at,source_path,source_mtime,source_size)
         VALUES ('s','fixture','/ws','公开 <private>内部备注</private>',1,10,?1,0,0)",
        params![log.to_str().unwrap()],
    ).unwrap();
    (config, db)
}

fn request(operation: &str) -> SessionGraphQuery {
    SessionGraphQuery {
        operation: Some(operation.into()),
        session_id: Some("s".into()),
        ..Default::default()
    }
}

struct EventScanner;

impl SessionSourceScanner for EventScanner {
    fn source_id(&self) -> &'static str {
        "fixture"
    }

    fn scan(&self, _: &SessionGraphConfig) -> Vec<DiscoveredSession> {
        Vec::new()
    }

    fn parse(&self, _: &DiscoveredSession, _: &ParseLimits) -> Result<ParsedSession, String> {
        unreachable!()
    }

    fn read_raw_event(&self, _: &Path, seq: i64) -> flock_sessiongraph::Result<Option<Value>> {
        Ok(Some(json!({
            "seq": seq, "id": "normal-id", "enabled": true,
            "nested": [{"text": "可见 <private>内部备注</private>"}]
        })))
    }
}

fn assert_clean(result: &Value) {
    let text = result.to_string();
    assert!(!text.contains("内部备注"));
    assert!(!text.contains("<private>"));
    assert_eq!(result["session"]["sessionId"], "s");
    assert!(
        result["session"]["title"]
            .as_str()
            .unwrap()
            .contains("公开")
    );
}

#[test]
fn scanner_event_filters_nested_strings_and_session_metadata() {
    let dir = tempfile::tempdir().unwrap();
    let (config, _) = fixture(dir.path(), &dir.path().join("virtual"));
    let engine = SessionGraphEngine::with_scanners(config, vec![Box::new(EventScanner)]);
    let result = engine
        .query(SessionGraphQuery {
            seq: Some(7),
            ..request("event")
        })
        .unwrap();
    assert_clean(&result);
    assert_eq!(result["event"]["seq"], 7);
    assert_eq!(result["event"]["id"], "normal-id");
    assert_eq!(result["event"]["enabled"], true);
    assert!(
        result["event"]["nested"][0]["text"]
            .as_str()
            .unwrap()
            .contains("可见")
    );
}

#[test]
fn fallback_filters_data_record_windows_and_event_trace() {
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("source.jsonl");
    let (config, _) = fixture(dir.path(), &log);
    std::fs::write(
        &log,
        [
            json!({"seq":1, "type":"left <private>内部备注</private>"}),
            json!({"seq":2, "time":12, "type":"message <private>内部备注</private>",
               "data":{"items":["可见 <private>内部备注</private>", false, null]}}),
            json!({"seq":3, "type":"right <private>内部备注</private>",
               "content":{"text":"正文 <private>内部备注</private>"}}),
        ]
        .map(|row| row.to_string())
        .join("\n"),
    )
    .unwrap();
    let engine = SessionGraphEngine::with_scanners(config, vec![]);
    let read = |operation, seq| {
        let result = engine
            .query(SessionGraphQuery {
                seq: Some(seq),
                window_before: Some(1),
                window_after: Some(1),
                ..request(operation)
            })
            .unwrap();
        assert_clean(&result);
        result
    };
    let page = read("event", 2);
    assert_eq!(page["before"][0]["seq"], 1);
    assert_eq!(page["after"][0]["seq"], 3);
    assert_eq!(page["event"]["time"], 12);
    let items = &page["event"]["data"]["items"];
    assert!(items[0].as_str().unwrap().contains("可见"));
    assert_eq!(items[1], false);
    assert!(items[2].is_null());
    let record = read("event", 3);
    assert!(
        record["event"]["record"]["content"]["text"]
            .as_str()
            .unwrap()
            .contains("正文")
    );
    assert_eq!(read("trace", 2)["event"]["seq"], 2);
}

#[test]
fn session_limits_preserve_pagination_and_bound_sql_materialization() {
    let dir = tempfile::tempdir().unwrap();
    let (config, db) = fixture(dir.path(), &dir.path().join("unused"));
    db.execute_batch(
        "WITH RECURSIVE n(i) AS (VALUES(1) UNION ALL SELECT i+1 FROM n WHERE i < 205)
         INSERT INTO entry(session_id, seq, time, kind, turn, text)
         SELECT 's', i, i, 'user', 1, 'row' FROM n;",
    )
    .unwrap();
    let engine = SessionGraphEngine::with_scanners(config, vec![]);
    let page = |op, limit, before_seq, start_seq, offset| {
        engine
            .query(SessionGraphQuery {
                limit,
                before_seq,
                start_seq,
                offset,
                max_chars: Some(0),
                ..request(op)
            })
            .unwrap()
    };
    let length = |result: &Value| result["entries"].as_array().unwrap().len();
    for (limit, expected) in [(0, 0), (1, 1), (200, 200), (201, 200), (usize::MAX, 200)] {
        let forward = page("session", Some(limit), None, None, None);
        assert_eq!(length(&forward), expected);
        assert_eq!(forward["truncated"], true);
        assert_eq!(forward["nextSeq"], expected + 1);
        let reverse = page("session", Some(limit), Some(206), None, None);
        assert_eq!(length(&reverse), expected);
        assert_eq!(reverse["truncated"], true);
        assert!(reverse["nextSeq"].is_null());
        if expected > 0 {
            assert_eq!(reverse["prevSeq"], 205 - expected);
            assert_eq!(reverse["entries"][0]["seq"], 206 - expected);
        }
        let cursor = page("session_page", Some(limit), None, None, None);
        assert_eq!(length(&cursor), expected.max(1));
        assert_eq!(cursor["truncated"], true);
        assert_eq!(cursor["nextCursor"]["seq"], expected.max(1));
    }
    assert_eq!(length(&page("session", None, None, None, None)), 50);
    assert_eq!(length(&page("session", None, Some(206), None, None)), 50);
    assert_eq!(length(&page("session", None, None, Some(1), None)), 200);
    let around = engine
        .query(SessionGraphQuery {
            around_seq: Some(100),
            ..request("session")
        })
        .unwrap();
    assert_eq!(length(&around), 200);
    let exact = page("session", Some(201), None, None, Some(5));
    assert_eq!(length(&exact), 200);
    assert_eq!(exact["entries"][0]["seq"], 6);
    assert_eq!(exact["truncated"], false);
    assert!(exact["nextSeq"].is_null());
    let last = page("session", Some(usize::MAX), None, Some(201), None);
    assert_eq!(length(&last), 5);
    assert_eq!(last["truncated"], false);
    assert_eq!(
        page("session", Some(0), None, Some(206), None)["truncated"],
        false
    );

    // Decoding the 202nd row as String would fail before any output truncation.
    db.execute("UPDATE entry SET text = zeroblob(1) WHERE seq = 202", [])
        .unwrap();
    assert_eq!(
        length(&page("session", Some(usize::MAX), None, None, None)),
        200
    );
    db.execute_batch(
        "UPDATE entry SET text = 'row' WHERE seq = 202;
                      UPDATE entry SET text = zeroblob(1) WHERE seq = 4;",
    )
    .unwrap();
    assert_eq!(
        length(&page("session", Some(usize::MAX), Some(206), None, None)),
        200
    );
}

#[test]
fn concurrent_search_recovers_from_invalidation_load_error_and_poison() {
    use flock_sessiongraph::query::{DigestVectorCache, hybrid_search_digests_with_cache};
    use std::sync::{Arc, Barrier, RwLock};

    struct Embedder;
    impl flock_sessiongraph::LocalEmbedder for Embedder {
        fn model_id(&self) -> &'static str {
            "unit"
        }
        fn dim(&self) -> usize {
            2
        }
        fn embed(&self, _: &str) -> Vec<f32> {
            vec![1.0, 0.0]
        }
    }

    let dir = tempfile::tempdir().unwrap();
    let (config, db) = fixture(dir.path(), &dir.path().join("unused"));
    db.execute_batch(
        "INSERT INTO meta VALUES ('indexed_at','1'),('embedder_model_id','unit'),('embedder_dim','2');
         INSERT INTO session_digest(id, source, session_id, chunk_idx, workspace, start_seq, end_seq,
                                    start_time, end_time, digest_text, vec_blob, vec_norm)
         VALUES (1,'fixture','s',1,'/ws',1,1,1,1,'first',x'0100',1.0),
                (2,'fixture','s',2,'/ws',2,2,2,2,'second',x'0001',1.0);"
    ).unwrap();
    let cache: DigestVectorCache = Arc::new(RwLock::new(None));
    let search = || {
        let db = Connection::open(&config.index_path).unwrap();
        let req = SessionGraphQuery {
            query: Some("semantic".into()),
            ..Default::default()
        };
        hybrid_search_digests_with_cache(&db, &config.index_path, &req, &Embedder, Some(&cache))
    };
    let concurrent = |expected| {
        let start = Barrier::new(8);
        std::thread::scope(|scope| {
            for _ in 0..8 {
                scope.spawn(|| {
                    start.wait();
                    let result = search().unwrap();
                    assert_eq!(result.hits.len(), 1);
                    assert_eq!(result.hits[0].digest_id, expected);
                    assert_eq!(result.hits[0].vec_rank, Some(1));
                });
            }
        });
    };
    concurrent(1);
    assert_eq!(cache.read().unwrap().as_ref().unwrap().indexed_at, Some(1));
    db.execute_batch(
        "UPDATE meta SET value='2' WHERE key='indexed_at';
         UPDATE session_digest SET vec_blob=CASE id WHEN 1 THEN x'0001' ELSE x'0100' END;",
    )
    .unwrap();
    concurrent(2);
    assert_eq!(cache.read().unwrap().as_ref().unwrap().indexed_at, Some(2));

    db.execute_batch(
        "UPDATE meta SET value='3' WHERE key='indexed_at';
         UPDATE session_digest SET files_json=zeroblob(1) WHERE id=2;",
    )
    .unwrap();
    assert!(search().is_err());
    assert_ne!(
        cache.read().unwrap().as_ref().and_then(|v| v.indexed_at),
        Some(3)
    );
    db.execute("UPDATE session_digest SET files_json='[]'", [])
        .unwrap();
    concurrent(2);
    assert_eq!(cache.read().unwrap().as_ref().unwrap().indexed_at, Some(3));

    let poison = cache.clone();
    assert!(
        std::thread::spawn(move || {
            let _guard = poison.write().unwrap();
            panic!("simulate interrupted cache writer");
        })
        .join()
        .is_err()
    );
    assert!(cache.is_poisoned());
    concurrent(2);
    assert!(!cache.is_poisoned());
    assert_eq!(cache.read().unwrap().as_ref().unwrap().entries.len(), 2);
}

#[test]
fn fallback_rejects_oversized_files_and_lines_even_after_a_match() {
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("source.jsonl");
    let (config, db) = fixture(dir.path(), &log);
    let engine = SessionGraphEngine::with_scanners(config, vec![]);
    let query = || {
        engine.query(SessionGraphQuery {
            seq: Some(1),
            ..request("event")
        })
    };
    let first = "{\"seq\":1}\n";
    let mut line = String::from("{\"text\":\"内部备注\"}");
    line.push_str(&" ".repeat(4 * 1024 * 1024 - line.len()));
    std::fs::write(&log, format!("{first}{line}\n")).unwrap();
    assert_eq!(query().unwrap()["event"]["seq"], 1);
    std::fs::write(&log, format!("{first}{line} ")).unwrap();
    assert!(
        matches!(query(), Err(flock_sessiongraph::SessionGraphError::Io(message))
        if message.contains("line") && !message.contains("内部备注"))
    );
    for extension in ["jsonl", "zst", "zstd"] {
        let path = dir.path().join(format!("large.{extension}"));
        db.execute(
            "UPDATE session SET source_path=?1",
            [path.to_str().unwrap()],
        )
        .unwrap();
        std::fs::File::create(&path)
            .unwrap()
            .set_len(flock_sessiongraph::DEFAULT_MAX_FILE_BYTES + 1)
            .unwrap();
        let result = query();
        assert!(
            matches!(result, Err(flock_sessiongraph::SessionGraphError::Io(message))
            if message.contains("maxFileBytes"))
        );
    }
}

#[test]
fn compressed_fallback_preserves_physical_lines_windows_and_trace() {
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("dsh/workspace/session/events.zstd");
    std::fs::create_dir_all(log.parent().unwrap()).unwrap();
    let (config, db) = fixture(dir.path(), &log);
    db.execute("UPDATE session SET source='dsh'", []).unwrap();
    let engine = SessionGraphEngine::with_scanners(config, vec![]);
    let first = b"\n{\"type\":\"session\"}\n{\"seq\":11}\n\ninvalid\n{\"ordinal\":14}\n";
    let last = br#"{"type":"target","surfaceOp":"append","sourceEventSeqs":[3,6]}
{"step_index":19,"ordinal":29,"surfaceOp":{"op":"replace","startSeq":7,"endSeq":7}}
{"seq":21,"step_index":22,"ordinal":23}"#;
    let mut compressed = zstd::stream::encode_all(&first[..], 1).unwrap();
    compressed.extend(zstd::stream::encode_all(&last[..], 1).unwrap());
    std::fs::write(&log, &compressed).unwrap();
    let read = |operation, seq| {
        engine.query(SessionGraphQuery {
            seq: Some(seq),
            window_before: Some(1),
            window_after: Some(1),
            ..request(operation)
        })
    };
    let event = read("event", 7).unwrap();
    assert_eq!(event["event"]["type"], "target");
    assert_eq!(event["before"], json!([{"seq":14,"type":"event","time":0}]));
    assert_eq!(event["after"], json!([{"seq":19,"type":"event","time":0}]));
    assert_eq!(read("event", 21).unwrap()["event"]["seq"], 21);
    assert!(matches!(
        read("event", 2),
        Err(flock_sessiongraph::SessionGraphError::NotFound(_))
    ));
    let trace = read("trace", 7).unwrap();
    assert_eq!(trace["sourceEventSeqs"], json!([3, 6]));
    assert_eq!(trace["replacedBy"], json!([19]));
    assert_eq!(read("trace", 19).unwrap()["shadowedSeqs"], json!([7]));
    compressed.pop();
    std::fs::write(&log, compressed).unwrap();
    assert!(matches!(
        read("event", 11),
        Err(flock_sessiongraph::SessionGraphError::Io(_))
    ));
}

#[test]
fn fallback_bounds_and_filters_the_requested_full_transcript_record() {
    let dir = tempfile::tempdir().unwrap();
    let logs = dir.path().join("brain/conversation/.system_generated/logs");
    std::fs::create_dir_all(&logs).unwrap();
    let log = logs.join("transcript.jsonl");
    let full = logs.join("transcript_full.jsonl");
    let (config, db) = fixture(dir.path(), &log);
    db.execute("UPDATE session SET source='antigravity'", [])
        .unwrap();
    std::fs::write(
        &log,
        r#"{"step_index":4,"truncated_fields":["content"],"content":"partial"}"#,
    )
    .unwrap();
    std::fs::write(
        &full,
        r#"{"seq":4,"step_index":1,"content":"other"}
{"seq":1,"step_index":4,"content":"完整 <private>内部备注</private>"}"#,
    )
    .unwrap();
    let engine = SessionGraphEngine::with_scanners(config, vec![]);
    let read = || {
        engine.query(SessionGraphQuery {
            seq: Some(4),
            ..request("event")
        })
    };
    let event = read().unwrap();
    assert_clean(&event);
    assert!(
        event["event"]["record"]["content"]
            .as_str()
            .unwrap()
            .contains("完整")
    );
    std::fs::File::create(full)
        .unwrap()
        .set_len(flock_sessiongraph::DEFAULT_MAX_FILE_BYTES + 1)
        .unwrap();
    assert!(
        matches!(read(), Err(flock_sessiongraph::SessionGraphError::Io(message))
        if message.contains("maxFileBytes"))
    );
}
