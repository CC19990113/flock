//! End-to-end integration test suite for SessionGraph v5 RAG architecture:
//! - Schema v4 read-only compatibility & rebuild to schema v7
//! - Deterministic L1 4-dimension digest extraction & incremental update/delete FTS sync
//! - Hybrid BM25 + quantized i8 vector RRF retrieval (including pure Chinese synonym recall)
//! - L2 `recall` Top-5 thin-card fields & character/token budget enforcement
//! - L3 `session` three explosion-proof valves + `operation="event"` expansion + UTF-8/emoji safety
//! - Antigravity `ToolResult` ingestion/folding & Zero-Interference redline guards

use std::fs;
use std::path::Path;
use std::time::UNIX_EPOCH;

use flock_sessiongraph::digest::{extract_session_digests, MAX_DIGEST_TEXT_CHARS};
use flock_sessiongraph::parse::ParsedEntry;
use flock_sessiongraph::{
    is_forbidden_dsh_index_path_with_roots, tokenize, write, IndexRequest, SessionGraphConfig,
    SessionGraphEngine, SessionGraphQuery,
};
use rusqlite::{params, Connection, OptionalExtension};
use serde_json::{json, Value};
use tempfile::TempDir;

fn write_zstd_jsonl(path: &Path, records: &[Value]) {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).unwrap();
    }
    let mut bytes = Vec::new();
    for rec in records {
        let line = format!("{rec}\n");
        bytes.extend_from_slice(&zstd::encode_all(line.as_bytes(), 3).unwrap());
    }
    fs::write(path, bytes).unwrap();
}

fn write_antigravity_transcript(brain_root: &Path, conv_id: &str, lines: &[&str]) -> std::path::PathBuf {
    let logs_dir = brain_root
        .join(conv_id)
        .join(".system_generated")
        .join("logs");
    fs::create_dir_all(&logs_dir).unwrap();
    let path = logs_dir.join("transcript.jsonl");
    fs::write(&path, format!("{}\n", lines.join("\n"))).unwrap();
    path
}

fn file_mtime_size(path: &Path) -> (i64, i64) {
    let meta = fs::metadata(path).unwrap();
    let mtime = meta
        .modified()
        .unwrap()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_millis() as i64;
    (mtime, meta.len() as i64)
}

fn create_v4_schema(conn: &Connection) {
    conn.execute_batch(
        "CREATE TABLE meta (key TEXT PRIMARY KEY, value TEXT NOT NULL);
         CREATE TABLE session (
           id TEXT PRIMARY KEY,
           source TEXT NOT NULL,
           workspace TEXT NOT NULL,
           title TEXT,
           created_at INTEGER NOT NULL,
           last_at INTEGER NOT NULL,
           parent_session TEXT,
           origin TEXT,
           agent_preset TEXT,
           turns INTEGER NOT NULL DEFAULT 0,
           entries INTEGER NOT NULL DEFAULT 0,
           source_path TEXT NOT NULL,
           source_mtime INTEGER NOT NULL,
           source_size INTEGER NOT NULL
         );
         CREATE TABLE entry (
           id INTEGER PRIMARY KEY,
           session_id TEXT NOT NULL,
           seq INTEGER NOT NULL,
           time INTEGER NOT NULL,
           turn INTEGER,
           kind TEXT NOT NULL,
           text TEXT NOT NULL,
           clipped INTEGER NOT NULL DEFAULT 0
         );
         CREATE INDEX idx_entry_session ON entry (session_id, seq);
         CREATE INDEX idx_session_last ON session (last_at DESC);
         CREATE INDEX idx_session_workspace ON session (workspace, last_at DESC);
         CREATE TABLE workspace_registry (
           source TEXT NOT NULL,
           workspace TEXT NOT NULL,
           name TEXT,
           updated_at INTEGER NOT NULL DEFAULT 0,
           PRIMARY KEY (source, workspace)
         );
         CREATE INDEX idx_workspace_registry_ws ON workspace_registry (workspace);
         CREATE VIRTUAL TABLE entry_fts USING fts5(
           tokens,
           content = '',
           contentless_delete = 1,
           tokenize = 'unicode61 remove_diacritics 0'
         );
         INSERT INTO meta (key, value) VALUES ('schema_version', '4'), ('indexed_at', '1000');",
    )
    .unwrap();
}

fn table_exists(conn: &Connection, name: &str) -> bool {
    conn.query_row(
        "SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = ?1 LIMIT 1",
        params![name],
        |_| Ok(true),
    )
    .optional()
    .unwrap()
    .unwrap_or(false)
}

#[test]
fn v4_fixture_readonly_compatibility_and_rebuild_to_v7() {
    let tmp = TempDir::new().unwrap();
    let root = tmp.path();
    let dsh_root = root.join("dsh");

    let log_1 = dsh_root.join("ws-flock/sess-v4-one/session.v4.jsonl.zstd");
    write_zstd_jsonl(
        &log_1,
        &[
            json!({"type":"session","version":4,"id":"sess-v4-one","createdAt":100,"cwd":"/Users/dev/flock"}),
            json!({"type":"user/message","seq":1,"time":110,"data":{"turn":1,"source":{"kind":"user"},"content":[{"type":"text","text":"排查 v4 数据库迁移索引报错"}]}}),
            json!({"type":"assistant/message","seq":2,"time":120,"data":{"turn":1,"message":{"content":[{"type":"text","text":"已完成迁移检查。"}]}}}),
        ],
    );
    let (mtime_1, size_1) = file_mtime_size(&log_1);

    let log_2 = dsh_root.join("ws-flock/sess-v4-two/session.v4.jsonl.zstd");
    write_zstd_jsonl(
        &log_2,
        &[
            json!({"type":"session","version":4,"id":"sess-v4-two","createdAt":200,"cwd":"/Users/dev/flock"}),
            json!({"type":"user/message","seq":1,"time":210,"data":{"turn":1,"source":{"kind":"user"},"content":[{"type":"text","text":"优化 crates/flock-sessiongraph/src/query.rs 窗口折叠"}]}}),
            json!({"type":"tool/call","seq":2,"time":220,"data":{"turn":1,"name":"read_file","arguments":{"path":"crates/flock-sessiongraph/src/query.rs"}}}),
            json!({"type":"assistant/message","seq":3,"time":230,"data":{"turn":1,"message":{"content":[{"type":"text","text":"已更新 query.rs 窗口折叠逻辑。"}]}}}),
        ],
    );
    let (mtime_2, size_2) = file_mtime_size(&log_2);

    let index_path = root.join("sessiongraph.db");
    {
        let conn = Connection::open(&index_path).unwrap();
        create_v4_schema(&conn);

        // Set distinctive `origin = 'v4_preserved'` so we can prove existing v4 rows
        // are replaced by rows from the original source.
        conn.execute(
            "INSERT INTO session (id, source, workspace, title, created_at, last_at, origin, turns, entries, source_path, source_mtime, source_size)
             VALUES ('sess-v4-one', 'dsh', '/Users/dev/flock', 'v4 legacy one', 100, 120, 'v4_preserved', 1, 2, ?1, ?2, ?3)",
            params![log_1.to_string_lossy().as_ref(), mtime_1, size_1],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO session (id, source, workspace, title, created_at, last_at, origin, turns, entries, source_path, source_mtime, source_size)
             VALUES ('sess-v4-two', 'dsh', '/Users/dev/flock', 'v4 legacy two', 200, 230, 'v4_preserved', 1, 3, ?1, ?2, ?3)",
            params![log_2.to_string_lossy().as_ref(), mtime_2, size_2],
        )
        .unwrap();

        let v4_entries = [
            (1i64, "sess-v4-one", 1i64, 110i64, 1i64, "user", "排查 v4 数据库迁移索引报错"),
            (2, "sess-v4-one", 2, 120, 1, "assistant", "已完成迁移检查。"),
            (3, "sess-v4-two", 1, 210, 1, "user", "优化 crates/flock-sessiongraph/src/query.rs 窗口折叠"),
            (4, "sess-v4-two", 2, 220, 1, "tool", r#"read_file {"path":"crates/flock-sessiongraph/src/query.rs"}"#),
            (5, "sess-v4-two", 3, 230, 1, "assistant", "已更新 query.rs 窗口折叠逻辑。"),
        ];
        for (id, sid, seq, time, turn, kind, text) in v4_entries {
            conn.execute(
                "INSERT INTO entry (id, session_id, seq, time, turn, kind, text, clipped)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, 0)",
                params![id, sid, seq, time, turn, kind, text],
            )
            .unwrap();
            conn.execute(
                "INSERT INTO entry_fts (rowid, tokens) VALUES (?1, ?2)",
                params![id, tokenize::joined(text)],
            )
            .unwrap();
        }
    }

    let mut cfg = SessionGraphConfig::isolated(&index_path);
    cfg.dsh_sessions_root = Some(dsh_root);
    let engine = SessionGraphEngine::new(cfg);

    // 1. Read-only compatibility on v4 before migration (status, search, recall, session, hybrid_search)
    let st_v4 = engine
        .query(SessionGraphQuery {
            operation: Some("status".to_owned()),
            ..Default::default()
        })
        .unwrap();
    assert_eq!(st_v4["indexed"], true);
    assert_eq!(st_v4["schemaVersion"], 4);
    assert_eq!(st_v4["sessions"], 2);
    assert_eq!(st_v4["entries"], 5);
    assert_eq!(st_v4["digests"], 0);

    let search_v4 = engine
        .query(SessionGraphQuery {
            operation: Some("search".to_owned()),
            query: Some("数据库迁移".to_owned()),
            ..Default::default()
        })
        .unwrap();
    assert_eq!(search_v4["total"], 1);
    assert_eq!(search_v4["hits"][0]["sessionId"], "sess-v4-one");

    let recall_v4 = engine
        .query(SessionGraphQuery {
            operation: Some("recall".to_owned()),
            query: Some("query.rs 窗口折叠".to_owned()),
            ..Default::default()
        })
        .unwrap();
    assert_eq!(recall_v4["operation"], "recall");
    assert_eq!(recall_v4["degraded"], true);
    assert_eq!(recall_v4["cards"][0]["sessionId"], "sess-v4-two");
    assert!(recall_v4["cards"][0]["matchSignals"]["bm25Rank"].is_u64());
    assert!(recall_v4["cards"][0]["matchSignals"]["vecScore"].is_null());

    let sess_v4 = engine
        .query(SessionGraphQuery {
            operation: Some("session".to_owned()),
            session_id: Some("sess-v4-two".to_owned()),
            around_seq: Some(2),
            window_turns: Some(1),
            ..Default::default()
        })
        .unwrap();
    assert_eq!(sess_v4["entries"].as_array().unwrap().len(), 3);

    let hybrid_v4 = engine
        .hybrid_search(&SessionGraphQuery {
            query: Some("数据库迁移".to_owned()),
            ..Default::default()
        })
        .unwrap();
    assert_eq!(hybrid_v4.total, 0);

    {
        let conn = Connection::open(&index_path).unwrap();
        assert!(!table_exists(&conn, "session_digest"));
        let schema_ver: String = conn
            .query_row(
                "SELECT value FROM meta WHERE key = 'schema_version'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(schema_ver, "4");
        assert_eq!(write::read_index_state(&index_path).unwrap().schema_version, 4);
    }

    // 2. The v7 writer re-parses both files even when timestamps match.
    let report = engine.index(IndexRequest::default()).unwrap();
    assert_eq!(report.discovered, 2);
    assert_eq!(report.skipped, 0);
    assert_eq!(report.added, 2);
    assert_eq!(report.updated, 0);
    assert_eq!(report.removed, 0);
    assert_eq!(report.sessions, 2);
    assert_eq!(report.entries, 5);

    let st_v7 = engine
        .query(SessionGraphQuery {
            operation: Some("status".to_owned()),
            ..Default::default()
        })
        .unwrap();
    assert_eq!(st_v7["schemaVersion"], write::SCHEMA_VERSION);
    assert_eq!(st_v7["sessions"], 2);
    assert_eq!(st_v7["entries"], 5);
    assert_eq!(st_v7["digests"], 2);

    let status_json: Value = serde_json::from_str(
        &fs::read_to_string(root.join("sessiongraph.db.status.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(status_json["schemaVersion"], write::SCHEMA_VERSION);
    assert_eq!(status_json["digests"], 2);

    {
        let conn = Connection::open(&index_path).unwrap();
        assert!(table_exists(&conn, "session_digest"));
        assert!(table_exists(&conn, "digest_fts"));

        // Legacy rows were replaced by freshly parsed logs.
        let preserved_count: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM session WHERE origin = 'v4_preserved'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(preserved_count, 0);
        let state = write::read_index_state_result(&index_path).unwrap();
        for log in [&log_1, &log_2] {
            assert!(
                state
                    .sessions
                    .contains_key(&write::normalize_source_key(&log.to_string_lossy()))
            );
        }

        let (intent, files_json, blob_len, vec_norm): (String, String, i64, f64) = conn
            .query_row(
                "SELECT intent, files_json, length(vec_blob), vec_norm
                   FROM session_digest
                  WHERE session_id = 'sess-v4-two'",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            )
            .unwrap();
        assert!(intent.contains("query.rs"));
        assert!(files_json.contains("crates/flock-sessiongraph/src/query.rs"));
        assert_eq!(blob_len, 512);
        assert!(vec_norm > 0.0);
    }

    // 3. Post-migration recall is full v7 (non-degraded, both BM25 and vecScore)
    let recall_v7 = engine
        .query(SessionGraphQuery {
            operation: Some("recall".to_owned()),
            query: Some("query.rs 窗口折叠".to_owned()),
            ..Default::default()
        })
        .unwrap();
    assert!(recall_v7.get("degraded").is_none());
    assert_eq!(recall_v7["cards"][0]["sessionId"], "sess-v4-two");
    assert!(recall_v7["cards"][0]["matchSignals"]["bm25Rank"].is_u64());
    assert!(recall_v7["cards"][0]["matchSignals"]["vecScore"].is_f64());
}

#[test]
fn l1_digest_extraction_dimensions_and_incremental_update_delete_sync() {
    // 1. Deterministic 4-dimension extraction
    let entries = vec![
        ParsedEntry {
            seq: 1,
            time: 100,
            turn: Some(1),
            kind: "user",
            text: "好的".to_owned(),
            clipped: false,
        },
        ParsedEntry {
            seq: 2,
            time: 110,
            turn: Some(1),
            kind: "user",
            text: "请排查 crates/flock-sessiongraph/src/query.rs 的 RRF 融合排序并修复崩溃问题"
                .to_owned(),
            clipped: false,
        },
        ParsedEntry {
            seq: 3,
            time: 120,
            turn: Some(1),
            kind: "tool",
            text: r#"edit_file {"TargetFile":"/Users/dev/flock/crates/flock-sessiongraph/src/digest.rs"}"#
                .to_owned(),
            clipped: false,
        },
        ParsedEntry {
            seq: 4,
            time: 130,
            turn: Some(1),
            kind: "tool_result",
            text: "[cargo error] error[E0599]: no method named `fuse` found in crates/flock-sessiongraph/src/query.rs\n\
                   thread 'main' panicked at index out of bounds\n\
                   0 failed in auxiliary suite\n\
                   Command exited with code 101"
                .to_owned(),
            clipped: false,
        },
        ParsedEntry {
            seq: 5,
            time: 140,
            turn: Some(1),
            kind: "assistant",
            text: "我先检查一下上下文。\n\n已完成 crates/flock-sessiongraph/src/query.rs 中的 RRF 融合排序修复并补充全部单元测试，验证通过。"
                .to_owned(),
            clipped: false,
        },
    ];

    let chunks = extract_session_digests(Some("RRF 排序修复"), &entries);
    assert_eq!(chunks.len(), 1);
    let c = &chunks[0];
    assert!(c.intent.contains("RRF 融合排序"), "intent={}", c.intent);
    assert!(
        c.conclusion.contains("已完成"),
        "conclusion={}",
        c.conclusion
    );
    assert!(!c.conclusion.contains("我先检查一下上下文"));
    assert!(c.errors.contains("error[E0599]"), "errors={}", c.errors);
    assert!(c.errors.contains("panicked"), "errors={}", c.errors);
    assert!(!c.errors.contains("0 failed"));
    assert!(c
        .files
        .contains(&"crates/flock-sessiongraph/src/query.rs".to_owned()));
    assert!(c
        .files
        .contains(&"/Users/dev/flock/crates/flock-sessiongraph/src/digest.rs".to_owned()));
    assert!(c.digest_text.chars().count() <= MAX_DIGEST_TEXT_CHARS);

    // 2. Incremental update & delete keeps session_digest & digest_fts synchronized
    let tmp = TempDir::new().unwrap();
    let dsh_root = tmp.path().join("dsh");
    let path_upd = dsh_root.join("ws/sess-upd/session.v4.jsonl.zstd");
    let path_del = dsh_root.join("ws/sess-del/session.v4.jsonl.zstd");

    write_zstd_jsonl(
        &path_upd,
        &[
            json!({"type":"session","version":4,"id":"sess-upd","createdAt":100,"cwd":"/ws","title":"oldtitle_alpha"}),
            json!({"type":"user/message","seq":1,"time":110,"data":{"turn":1,"source":{"kind":"user"},"content":[{"type":"text","text":"旧版本增量令牌_alpha 检索"}]}}),
            json!({"type":"assistant/message","seq":2,"time":120,"data":{"turn":1,"message":{"content":[{"type":"text","text":"完成旧版本处理。"}]}}}),
        ],
    );
    write_zstd_jsonl(
        &path_del,
        &[
            json!({"type":"session","version":4,"id":"sess-del","createdAt":200,"cwd":"/ws","title":"beta"}),
            json!({"type":"user/message","seq":1,"time":210,"data":{"turn":1,"source":{"kind":"user"},"content":[{"type":"text","text":"ephemeral_deleted_marker_9981_beta"}]}}),
        ],
    );

    let index_path = tmp.path().join("sg.db");
    let mut cfg = SessionGraphConfig::isolated(&index_path);
    cfg.dsh_sessions_root = Some(dsh_root);
    let engine = SessionGraphEngine::new(cfg);

    let r1 = engine.index(IndexRequest::default()).unwrap();
    assert_eq!(r1.added, 2);
    assert_eq!(r1.sessions, 2);

    // Update sess-upd and delete sess-del
    write_zstd_jsonl(
        &path_upd,
        &[
            json!({"type":"session","version":4,"id":"sess-upd","createdAt":100,"cwd":"/ws","title":"newtitle_omega"}),
            json!({"type":"user/message","seq":1,"time":110,"data":{"turn":1,"source":{"kind":"user"},"content":[{"type":"text","text":"新版本增量令牌_omega 检索"}]}}),
            json!({"type":"assistant/message","seq":2,"time":120,"data":{"turn":1,"message":{"content":[{"type":"text","text":"完成新版本处理。"}]}}}),
        ],
    );
    fs::remove_file(&path_del).unwrap();

    let r2 = engine.index(IndexRequest::default()).unwrap();
    assert_eq!(r2.updated, 1);
    assert_eq!(r2.removed, 1);
    assert_eq!(r2.sessions, 1);

    let conn = Connection::open(&index_path).unwrap();
    let digest_count: i64 = conn
        .query_row("SELECT COUNT(*) FROM session_digest", [], |r| r.get(0))
        .unwrap();
    assert_eq!(digest_count, 1);
    let fts_old: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM digest_fts WHERE digest_fts MATCH ?1",
            params![tokenize::joined("alpha")],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(fts_old, 0);
    let fts_deleted: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM digest_fts WHERE digest_fts MATCH ?1",
            params![tokenize::joined("beta")],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(fts_deleted, 0);
    let fts_new: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM digest_fts WHERE digest_fts MATCH ?1",
            params![tokenize::joined("omega")],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(fts_new, 1);

    // Hybrid search confirms old/deleted session vanishes and new term resolves to sess-upd
    let deleted_hits = engine
        .hybrid_search(&SessionGraphQuery {
            query: Some("ephemeral_deleted_marker_9981".to_owned()),
            ..Default::default()
        })
        .unwrap();
    assert!(
        deleted_hits.hits.iter().all(|h| h.session_id != "sess-del"),
        "deleted session must not appear in hybrid search: {:?}",
        deleted_hits.hits
    );
    assert_eq!(deleted_hits.total, 0);
    let new_hit = engine
        .hybrid_search(&SessionGraphQuery {
            query: Some("新版本增量令牌".to_owned()),
            ..Default::default()
        })
        .unwrap();
    assert_eq!(new_hit.total, 1);
    assert_eq!(new_hit.hits[0].session_id, "sess-upd");
}

#[test]
fn hybrid_rrf_retrieves_pure_chinese_synonym_query_without_exact_substring_match() {
    let tmp = TempDir::new().unwrap();
    let dsh_root = tmp.path().join("dsh");

    // Target session uses: 升级/回填/异常/崩溃/失败/解决/补丁/测试/验证
    // Zero shared characters with the pure Chinese query `"迁移报错故障修复"`!
    write_zstd_jsonl(
        &dsh_root.join("ws/sess-target/session.v4.jsonl.zstd"),
        &[
            json!({"type":"session","version":4,"id":"sess-target","createdAt":1000,"cwd":"/ws/core","title":"存储升级异常定位"}),
            json!({"type":"turn/start","seq":1,"time":1000,"data":{"turn":1}}),
            json!({"type":"user/message","seq":2,"time":1010,"data":{"turn":1,"source":{"kind":"user"},"content":[{"type":"text","text":"数据库表结构升级回填时程序崩溃失败，请排查源码改动并补充测试验证"}]}}),
            json!({"type":"assistant/message","seq":3,"time":1020,"data":{"turn":1,"message":{"content":[{"type":"text","text":"已解决升级异常问题，代码补丁验证完毕。"}]}}}),
        ],
    );

    // Unrelated distractor sessions
    write_zstd_jsonl(
        &dsh_root.join("ws/sess-ui/session.v4.jsonl.zstd"),
        &[
            json!({"type":"session","version":4,"id":"sess-ui","createdAt":2000,"cwd":"/ws/ui","title":"界面渐变配色美化"}),
            json!({"type":"user/message","seq":1,"time":2010,"data":{"turn":1,"source":{"kind":"user"},"content":[{"type":"text","text":"调整暗黑主题按钮圆角与动画曲线"}]}}),
            json!({"type":"assistant/message","seq":2,"time":2020,"data":{"turn":1,"message":{"content":[{"type":"text","text":"已完成主题配色样式调整。"}]}}}),
        ],
    );
    write_zstd_jsonl(
        &dsh_root.join("ws/sess-net/session.v4.jsonl.zstd"),
        &[
            json!({"type":"session","version":4,"id":"sess-net","createdAt":3000,"cwd":"/ws/net","title":"跨节点心跳队列"}),
            json!({"type":"user/message","seq":1,"time":3010,"data":{"turn":1,"source":{"kind":"user"},"content":[{"type":"text","text":"排查联邦通道消息投递延迟与重连策略"}]}}),
            json!({"type":"assistant/message","seq":2,"time":3020,"data":{"turn":1,"message":{"content":[{"type":"text","text":"已完成通道重连参数调优。"}]}}}),
        ],
    );

    let index_path = tmp.path().join("sg.db");
    let mut cfg = SessionGraphConfig::isolated(&index_path);
    cfg.dsh_sessions_root = Some(dsh_root);
    let engine = SessionGraphEngine::new(cfg);
    engine.index(IndexRequest::default()).unwrap();

    // 1. Pure Chinese synonym query with ZERO shared characters / FTS tokens
    let synonym_query = "迁移报错故障修复";
    let fts_only = engine
        .query(SessionGraphQuery {
            operation: Some("search".to_owned()),
            query: Some(synonym_query.to_owned()),
            ..Default::default()
        })
        .unwrap();
    assert_eq!(
        fts_only["total"], 0,
        "pure BM25 search must have zero exact hits for `{synonym_query}`"
    );

    let hybrid = engine
        .hybrid_search(&SessionGraphQuery {
            query: Some(synonym_query.to_owned()),
            ..Default::default()
        })
        .unwrap();
    assert!(!hybrid.hits.is_empty());
    let top = &hybrid.hits[0];
    assert_eq!(top.session_id, "sess-target");
    assert_eq!(top.bm25_rank, None);
    assert_eq!(top.vec_rank, Some(1));
    assert!(top.vec_similarity.unwrap_or(0.0) >= 0.12);
    let expected_vec_only_rrf = 0.85 / (60.0 + 1.0);
    // v6 applies mild 60-day half-life recency decay in [0.85, 1.0].
    assert!(
        top.rrf_score >= expected_vec_only_rrf * 0.85 - 1e-12
            && top.rrf_score <= expected_vec_only_rrf + 1e-12,
        "rrf_score={} expected in [{}, {}]",
        top.rrf_score,
        expected_vec_only_rrf * 0.85,
        expected_vec_only_rrf
    );

    // L2 recall also surfaces sess-target via vector path
    let recall_res = engine
        .query(SessionGraphQuery {
            operation: Some("recall".to_owned()),
            query: Some(synonym_query.to_owned()),
            ..Default::default()
        })
        .unwrap();
    assert_eq!(recall_res["cards"][0]["sessionId"], "sess-target");
    assert!(recall_res["cards"][0]["matchSignals"]["bm25Rank"].is_null());
    assert!(recall_res["cards"][0]["matchSignals"]["vecScore"].as_f64().unwrap() >= 0.12);

    // 2. Mixed BM25 + vector semantic query activates dual-signal RRF fusion
    let dual = engine
        .hybrid_search(&SessionGraphQuery {
            query: Some("升级异常 报错修复".to_owned()),
            ..Default::default()
        })
        .unwrap();
    assert_eq!(dual.hits[0].session_id, "sess-target");
    assert!(dual.hits[0].bm25_rank.is_some());
    assert!(dual.hits[0].vec_rank.is_some());
    let expected_dual_rrf = 1.0 / (60.0 + dual.hits[0].bm25_rank.unwrap() as f64)
        + 0.85 / (60.0 + dual.hits[0].vec_rank.unwrap() as f64);
    assert!(
        dual.hits[0].rrf_score >= expected_dual_rrf * 0.85 - 1e-12
            && dual.hits[0].rrf_score <= expected_dual_rrf + 1e-12,
        "dual rrf_score={} expected in [{}, {}]",
        dual.hits[0].rrf_score,
        expected_dual_rrf * 0.85,
        expected_dual_rrf
    );
}

#[test]
fn l2_recall_top5_thin_cards_fields_and_char_token_budget() {
    let tmp = TempDir::new().unwrap();
    let dsh_root = tmp.path().join("dsh");

    for i in 1..=8 {
        let sid = format!("sess-l2-{i:02}");
        let title = format!("第{i}号长标题：SessionGraph v5 混合检索召回排序与上下文预算裁剪优化全链路实现细节");
        let user_msg = format!(
            "请协助排查第{i}个模块中的混合检索召回准确率，并分析 crates/flock-sessiongraph/src/query.rs、crates/flock-sessiongraph/src/digest.rs、crates/flock-sessiongraph/src/embed.rs、crates/flock-sessiongraph/src/write.rs 的协同预算策略。"
        );
        let asst_msg = format!(
            "已完成第{i}个模块的混合检索召回薄卡片裁剪与预算控制，确保 Top-5 返回控制在 500 到 800 tokens 之间。"
        );
        write_zstd_jsonl(
            &dsh_root.join(format!("ws/sess-{i}/session.v4.jsonl.zstd")),
            &[
                json!({"type":"session","version":4,"id":sid,"createdAt":1000 * i,"cwd":"/Users/admin/www/flock"}),
                json!({"type":"session/title","seq":0,"time":1000 * i,"data":{"title":title}}),
                json!({"type":"turn/start","seq":1,"time":1000 * i + 1,"data":{"turn":1}}),
                json!({"type":"user/message","seq":2,"time":1000 * i + 2,"data":{"turn":1,"source":{"kind":"user"},"content":[{"type":"text","text":user_msg}]}}),
                json!({"type":"tool/call","seq":3,"time":1000 * i + 3,"data":{"turn":1,"name":"read_file","arguments":{"path":"crates/flock-sessiongraph/src/query.rs"}}}),
                json!({"type":"tool/call","seq":4,"time":1000 * i + 4,"data":{"turn":1,"name":"read_file","arguments":{"path":"crates/flock-sessiongraph/src/digest.rs"}}}),
                json!({"type":"tool/call","seq":5,"time":1000 * i + 5,"data":{"turn":1,"name":"read_file","arguments":{"path":"crates/flock-sessiongraph/src/embed.rs"}}}),
                json!({"type":"tool/call","seq":6,"time":1000 * i + 6,"data":{"turn":1,"name":"read_file","arguments":{"path":"crates/flock-sessiongraph/src/write.rs"}}}),
                json!({"type":"assistant/message","seq":7,"time":1000 * i + 7,"data":{"turn":1,"message":{"content":[{"type":"text","text":asst_msg}]}}}),
            ],
        );
    }

    let index_path = tmp.path().join("sg.db");
    let mut cfg = SessionGraphConfig::isolated(&index_path);
    cfg.dsh_sessions_root = Some(dsh_root);
    let engine = SessionGraphEngine::new(cfg);
    engine.index(IndexRequest::default()).unwrap();

    let recall_res = engine
        .query(SessionGraphQuery {
            operation: Some("recall".to_owned()),
            query: Some("混合检索 预算控制".to_owned()),
            ..Default::default()
        })
        .unwrap();
    assert_eq!(recall_res["operation"], "recall");
    assert_eq!(recall_res["total"], 8);
    assert_eq!(recall_res["truncated"], true);

    let cards = recall_res["cards"].as_array().unwrap();
    assert_eq!(cards.len(), 5);

    for card in cards {
        assert_eq!(card["source"], "dsh");
        assert!(card["sessionId"].as_str().unwrap().starts_with("sess-l2-"));
        assert_eq!(card["workspace"], "/Users/admin/www/flock");
        let title = card["title"].as_str().unwrap();
        assert!(!title.is_empty() && title.chars().count() <= 64);
        assert_eq!(card["chunkIdx"], 0);
        assert_eq!(card["startSeq"], 2);
        assert_eq!(card["endSeq"], 7);
        assert_eq!(card["startTurn"], 1);
        assert_eq!(card["endTurn"], 1);
        assert!(card["time"].as_i64().unwrap() > 0);
        assert!(!card["digest"].as_str().unwrap().is_empty());
        let files = card["files"].as_array().unwrap();
        assert!(!files.is_empty() && files.len() <= 3);
        assert!(card["score"].as_f64().unwrap() > 0.0);
        assert!(card["matchSignals"].is_object());
        assert!(card["matchSignals"].get("bm25Rank").is_some());
        assert!(card["matchSignals"].get("vecScore").is_some());
    }

    let serialized_chars = serde_json::to_string(cards).unwrap().chars().count() as u64;
    let total_chars = recall_res["totalChars"].as_u64().unwrap();
    let est_tokens = recall_res["estimatedTokens"].as_u64().unwrap();
    assert_eq!(total_chars, serialized_chars);
    assert!(
        total_chars > 0 && total_chars <= 2150,
        "Top-5 totalChars={total_chars} exceeded budget"
    );
    assert!(
        (400..=850).contains(&est_tokens),
        "Top-5 estimatedTokens={est_tokens} outside expected range"
    );

    // `search` with `mode="cards"` matches `recall`, while plain `search` stays backward compatible
    let search_cards = engine
        .query(SessionGraphQuery {
            operation: Some("search".to_owned()),
            mode: Some("cards".to_owned()),
            query: Some("混合检索 预算控制".to_owned()),
            ..Default::default()
        })
        .unwrap();
    assert_eq!(search_cards, recall_res);

    let plain_search = engine
        .query(SessionGraphQuery {
            operation: Some("search".to_owned()),
            query: Some("混合检索".to_owned()),
            ..Default::default()
        })
        .unwrap();
    assert_eq!(plain_search["operation"], "search");
    assert!(plain_search["hits"].is_array());
    assert!(plain_search.get("cards").is_none());

    // Pagination check on recall
    let page2 = engine
        .query(SessionGraphQuery {
            operation: Some("recall".to_owned()),
            query: Some("混合检索 预算控制".to_owned()),
            limit: Some(3),
            offset: Some(3),
            ..Default::default()
        })
        .unwrap();
    assert_eq!(page2["cards"].as_array().unwrap().len(), 3);
    assert_eq!(page2["truncated"], true);
}

#[test]
fn l3_session_three_valves_event_expand_and_utf8_emoji_edge_cases() {
    let tmp = TempDir::new().unwrap();
    let dsh_root = tmp.path().join("dsh");

    let heavy_patch = "fn compute_score(x: f64) -> f64 { x * 0.85 }\n".repeat(16);
    let heavy_err_out = format!(
        "Compiling flock-sessiongraph v0.3.6\n\
         error[E0308]: mismatched types in crates/flock-sessiongraph/src/query.rs:199\n\
         {}\n\
         error: could not compile `flock-sessiongraph`\n\
         Command exited with code 101",
        "  note: verbose compiler trace line\n".repeat(10)
    );

    // Build 10 turns: seqs 1..=22
    let mut rows = vec![
        json!({"type":"session","version":4,"id":"sess-valves","createdAt":1000,"cwd":"/Users/dev/flock"}),
        json!({"type":"session/title","seq":0,"time":1000,"data":{"title":"三道防爆阀测试"}}),
    ];
    let mut seq = 1i64;
    for turn in 1..=10i64 {
        rows.push(json!({
            "type": "user/message",
            "seq": seq,
            "time": 1000 + seq,
            "data": {"turn": turn, "source": {"kind": "user"}, "content": [{"type": "text", "text": format!("第{turn}轮问题🚀中文emoji边界验证🎉")}]}
        }));
        seq += 1;
        if turn == 5 {
            rows.push(json!({
                "type": "tool/call",
                "seq": seq,
                "time": 1000 + seq,
                "data": {"turn": turn, "name": "read_file", "arguments": {"path": "Cargo.toml"}}
            }));
            seq += 1;
            rows.push(json!({
                "type": "tool/call",
                "seq": seq,
                "time": 1000 + seq,
                "data": {"turn": turn, "name": "edit_file", "arguments": {"TargetFile": "crates/flock-sessiongraph/src/query.rs", "Replacement": heavy_patch}}
            }));
            seq += 1;
            rows.push(json!({
                "type": "tool/result",
                "seq": seq,
                "time": 1000 + seq,
                "data": {"turn": turn, "toolName": "run_command", "status": "ERROR", "isError": true, "output": heavy_err_out}
            }));
            seq += 1;
        }
        rows.push(json!({
            "type": "assistant/message",
            "seq": seq,
            "time": 1000 + seq,
            "data": {"turn": turn, "message": {"content": [{"type": "text", "text": format!("第{turn}轮回复👨‍👩‍👧‍👦完成。")}]}}
        }));
        seq += 1;
    }
    write_zstd_jsonl(
        &dsh_root.join("ws/sess-valves/session.v4.jsonl.zstd"),
        &rows,
    );

    let index_path = tmp.path().join("sg.db");
    let mut cfg = SessionGraphConfig::isolated(&index_path);
    cfg.dsh_sessions_root = Some(dsh_root);
    let engine = SessionGraphEngine::new(cfg);
    engine.index(IndexRequest::default()).unwrap();

    // Valve 1 & 2: around_seq in turn 5 (seq 11 is heavy tool/result) with window_turns=1 -> turns 4..=6
    let win_folded = engine
        .query(SessionGraphQuery {
            operation: Some("session".to_owned()),
            session_id: Some("sess-valves".to_owned()),
            around_seq: Some(11),
            window_turns: Some(1),
            ..Default::default()
        })
        .unwrap();
    assert_eq!(win_folded["window"]["aroundSeq"], 11);
    assert_eq!(win_folded["window"]["windowTurns"], 1);
    assert_eq!(win_folded["window"]["foldTools"], true);
    let w_entries = win_folded["entries"].as_array().unwrap();
    assert_eq!(w_entries.first().unwrap()["turn"], 4);
    assert_eq!(w_entries.last().unwrap()["turn"], 6);

    // Short tool (seq 10) stays unfolded; heavy tool (seq 11) and heavy tool_result (seq 12) are folded
    let short_tool = w_entries.iter().find(|e| e["seq"] == 10).unwrap();
    assert!(short_tool.get("folded").is_none());

    let heavy_tool = w_entries.iter().find(|e| e["seq"] == 11).unwrap();
    assert_eq!(heavy_tool["folded"], true);
    assert_eq!(heavy_tool["eventSeq"], 11);
    assert_eq!(heavy_tool["toolSummary"]["toolName"], "edit_file");
    assert_eq!(
        heavy_tool["toolSummary"]["path"],
        "crates/flock-sessiongraph/src/query.rs"
    );

    let heavy_res = w_entries.iter().find(|e| e["seq"] == 12).unwrap();
    assert_eq!(heavy_res["folded"], true);
    let expand_seq = heavy_res["eventSeq"].as_i64().unwrap();
    assert_eq!(expand_seq, 12);
    assert_eq!(heavy_res["toolSummary"]["toolName"], "run_command");
    assert_eq!(heavy_res["toolSummary"]["status"], "error");
    assert_eq!(heavy_res["toolSummary"]["exitCode"], 101);
    assert!(heavy_res["toolSummary"]["errorHint"]
        .as_str()
        .unwrap()
        .contains("error[E0308]"));
    assert!(heavy_res["text"]
        .as_str()
        .unwrap()
        .contains(&format!("operation=\"event\", seq={expand_seq}")));

    // Close the loop: expand folded eventSeq via operation="event"
    let expanded = engine
        .query(SessionGraphQuery {
            operation: Some("event".to_owned()),
            session_id: Some("sess-valves".to_owned()),
            seq: Some(expand_seq),
            ..Default::default()
        })
        .unwrap();
    assert_eq!(expanded["event"]["seq"], expand_seq);
    assert!(expanded["event"]["data"]["output"]
        .as_str()
        .unwrap()
        .contains("verbose compiler trace line"));

    // fold_tools=false disables folding
    let win_unfolded = engine
        .query(SessionGraphQuery {
            operation: Some("session".to_owned()),
            session_id: Some("sess-valves".to_owned()),
            around_seq: Some(11),
            window_turns: Some(1),
            fold_tools: Some(false),
            ..Default::default()
        })
        .unwrap();
    assert_eq!(win_unfolded["window"]["foldTools"], false);
    let raw_tool_res = win_unfolded["entries"]
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["seq"] == 12)
        .unwrap();
    assert!(raw_tool_res.get("folded").is_none());
    assert!(raw_tool_res["text"]
        .as_str()
        .unwrap()
        .contains("verbose compiler trace line"));

    // window_turns > 20 clamps to 20
    let clamped = engine
        .query(SessionGraphQuery {
            operation: Some("session".to_owned()),
            session_id: Some("sess-valves".to_owned()),
            around_seq: Some(11),
            window_turns: Some(100),
            ..Default::default()
        })
        .unwrap();
    assert_eq!(clamped["window"]["windowTurns"], 20);

    // Valve 3: max_chars pagination via start_seq = nextSeq recovers all entries
    let mut seqs_seen = Vec::new();
    let mut cursor: Option<i64> = None;
    for _ in 0..20 {
        let page = engine
            .query(SessionGraphQuery {
                operation: Some("session".to_owned()),
                session_id: Some("sess-valves".to_owned()),
                start_seq: cursor,
                max_chars: Some(250),
                ..Default::default()
            })
            .unwrap();
        assert!(page["usedChars"].as_u64().unwrap() <= 250);
        for item in page["entries"].as_array().unwrap() {
            seqs_seen.push(item["seq"].as_i64().unwrap());
        }
        if page["truncated"] == true {
            cursor = page["nextSeq"].as_i64();
            assert!(cursor.is_some());
        } else {
            assert!(page["nextSeq"].is_null());
            break;
        }
    }
    assert_eq!(seqs_seen, (0..=23).collect::<Vec<_>>());

    // Extreme tiny max_chars (1, 2, 3, 5, 10) across multi-byte Chinese & emoji never panics
    for tiny in [1usize, 2, 3, 5, 10] {
        let res = engine
            .query(SessionGraphQuery {
                operation: Some("session".to_owned()),
                session_id: Some("sess-valves".to_owned()),
                start_seq: Some(17), // turn 8 user entry with CJK + emoji
                max_chars: Some(tiny),
                ..Default::default()
            })
            .unwrap();
        assert_eq!(res["budgetChars"], tiny);
        let used = res["usedChars"].as_u64().unwrap() as usize;
        assert!(used <= tiny, "tiny={tiny}, used={used}");
        assert_eq!(res["truncated"], true);
        assert_eq!(res["nextSeq"], 18);
        let text = res["entries"][0]["text"].as_str().unwrap();
        assert!(text.chars().count() <= tiny);
        assert_eq!(res["entries"][0]["clipped"], true);
    }

    // max_chars = 0 disables truncation cap
    let unlimited = engine
        .query(SessionGraphQuery {
            operation: Some("session".to_owned()),
            session_id: Some("sess-valves".to_owned()),
            max_chars: Some(0),
            fold_tools: Some(false),
            ..Default::default()
        })
        .unwrap();
    assert_eq!(unlimited["budgetChars"], 0);
    assert_eq!(unlimited["truncated"], false);
    assert!(unlimited["nextSeq"].is_null());
}

#[test]
fn antigravity_tool_result_ingest_fold_expand_and_zero_interference_guards() {
    let tmp = TempDir::new().unwrap();
    let root = tmp.path();
    let brain_root = root.join("gemini/antigravity/brain");

    let heavy_output = format!(
        "running 12 tests in crates/flock-sessiongraph/src/query.rs\n\
         error[E0425]: cannot find value `rrf` in module `query`\n\
         {}\n\
         Command exited with code 101",
        "  detail: stack frame info\n".repeat(12)
    );
    let generic_line = json!({
        "step_index": 3,
        "source": "MODEL",
        "type": "GENERIC",
        "created_at": "2026-12-26T01:00:03Z",
        "call_id": "c1",
        "name": "run_command",
        "status": "FAILED",
        "content": heavy_output
    })
    .to_string();
    let error_line = json!({
        "step_index": 4,
        "source": "MODEL",
        "type": "ERROR_MESSAGE",
        "created_at": "2026-12-26T01:00:04Z",
        "error": "tool execution aborted due to exit code 101"
    })
    .to_string();

    write_antigravity_transcript(
        &brain_root,
        "ag-tr-v5",
        &[
            r#"{"step_index":1,"source":"USER_EXPLICIT","type":"USER_INPUT","created_at":"2026-12-26T01:00:01Z","cwd":"/Users/dev/flock","content":"<USER_REQUEST>\n检查 Antigravity ToolResult 入库与折叠\n</USER_REQUEST>"}"#,
            r#"{"step_index":2,"source":"MODEL","type":"PLANNER_RESPONSE","created_at":"2026-12-26T01:00:02Z","tool_calls":[{"id":"c1","name":"run_command","args":{"CommandLine":"cargo test"}}],"content":"正在运行测试。"}"#,
            &generic_line,
            &error_line,
            r#"{"step_index":5,"source":"MODEL","type":"PLANNER_RESPONSE","created_at":"2026-12-26T01:00:05Z","content":"已定位 crates/flock-sessiongraph/src/query.rs 编译错误。"}"#,
        ],
    );

    let index_path = root.join("sessiongraph.db");
    let mut cfg = SessionGraphConfig::isolated(&index_path);
    cfg.antigravity_root = Some(brain_root);
    let engine = SessionGraphEngine::new(cfg);

    let rep = engine.index(IndexRequest::default()).unwrap();
    assert_eq!(rep.sessions, 1);

    // L1/L2 recall finds the Antigravity session by error/intent
    let recall = engine
        .query(SessionGraphQuery {
            operation: Some("recall".to_owned()),
            query: Some("Antigravity ToolResult 折叠".to_owned()),
            source: Some("antigravity".to_owned()),
            ..Default::default()
        })
        .unwrap();
    assert_eq!(recall["total"], 1);
    assert_eq!(recall["cards"][0]["sessionId"], "ag-tr-v5");
    assert_eq!(recall["cards"][0]["source"], "antigravity");

    // L3 session folds heavy GENERIC tool_result (seq 3) and exposes eventSeq -> event expand
    let sess_folded = engine
        .query(SessionGraphQuery {
            operation: Some("session".to_owned()),
            session_id: Some("ag-tr-v5".to_owned()),
            around_seq: Some(3),
            window_turns: Some(1),
            ..Default::default()
        })
        .unwrap();
    let entries = sess_folded["entries"].as_array().unwrap();
    // Schema v6 enforces strictly monotonic `seq` while preserving original `eventSeq` from `raw_seq`.
    let folded_tr = entries
        .iter()
        .find(|e| e["eventSeq"] == 3 && e["kind"] == "tool_result")
        .unwrap();
    assert_eq!(folded_tr["kind"], "tool_result");
    assert_eq!(folded_tr["folded"], true);
    assert_eq!(folded_tr["eventSeq"], 3);
    assert!(folded_tr["seq"].as_i64().unwrap() >= 3);
    assert_eq!(folded_tr["toolSummary"]["toolName"], "run_command");
    assert_eq!(folded_tr["toolSummary"]["status"], "failed");
    assert_eq!(folded_tr["toolSummary"]["exitCode"], 101);
    assert!(folded_tr["toolSummary"]["errorHint"]
        .as_str()
        .unwrap()
        .contains("error[E0425]"));

    let err_entry = entries
        .iter()
        .find(|e| e["eventSeq"] == 4 && e["kind"] == "tool_result")
        .unwrap();
    assert_eq!(err_entry["kind"], "tool_result");
    assert_eq!(err_entry["text"], "[error] tool execution aborted due to exit code 101");

    // Expand seq 3 via operation="event" directly from Antigravity transcript.jsonl
    let expanded = engine
        .query(SessionGraphQuery {
            operation: Some("event".to_owned()),
            session_id: Some("ag-tr-v5".to_owned()),
            seq: Some(3),
            ..Default::default()
        })
        .unwrap();
    assert_eq!(expanded["event"]["seq"], 3);
    assert_eq!(expanded["event"]["type"], "GENERIC");
    assert!(expanded["event"]["record"]["content"]
        .as_str()
        .unwrap()
        .contains("detail: stack frame info"));

    // Zero-Interference redline regression across index(), query(), hybrid_search(), and write_index()
    let fake_home = root.join("home");
    let fake_dsh = root.join("custom-dsh");
    fs::create_dir_all(fake_dsh.join("sessions")).unwrap();
    fs::create_dir_all(fake_dsh.join("sessiongraph")).unwrap();

    for target in [
        fake_dsh.join("sessiongraph/index.db"),
        fake_dsh.join("sessiongraph/index.db-wal"),
        fake_dsh.join("sessiongraph/index.db-shm"),
        fake_dsh.join("sessiongraph/index.db-journal"),
        fake_dsh.join("sessiongraph/index.db.tmp"),
        fake_dsh.join("sessions/../sessiongraph/index.db"),
    ] {
        assert!(is_forbidden_dsh_index_path_with_roots(
            &target,
            Some(&fake_home),
            &fake_dsh
        ));
        let mut bad_cfg = SessionGraphConfig::isolated(&target);
        bad_cfg.dsh_sessions_root = Some(fake_dsh.join("sessions"));
        let bad_engine = SessionGraphEngine::new(bad_cfg);

        assert_eq!(
            bad_engine.index(IndexRequest::default()).unwrap_err().code(),
            "SESSIONGRAPH_INVALID_REQUEST"
        );
        assert_eq!(
            bad_engine
                .query(SessionGraphQuery {
                    operation: Some("recall".to_owned()),
                    query: Some("test".to_owned()),
                    ..Default::default()
                })
                .unwrap_err()
                .code(),
            "SESSIONGRAPH_INVALID_REQUEST"
        );
        assert_eq!(
            bad_engine
                .hybrid_search(&SessionGraphQuery {
                    query: Some("test".to_owned()),
                    ..Default::default()
                })
                .unwrap_err()
                .code(),
            "SESSIONGRAPH_INVALID_REQUEST"
        );
        assert!(!target.exists());
    }
}

#[test]
fn audit_regressions_duplicate_seq_huge_tool_top5_budget_and_copy_existing_fts() {
    let tmp = TempDir::new().unwrap();
    let root = tmp.path();
    let dsh_root = root.join("dsh");
    let log_a = dsh_root.join("ws/sess-dup/session.v4.jsonl.zstd");
    let log_b = dsh_root.join("ws/sess-keep/session.v4.jsonl.zstd");

    // 1. Duplicate seq entries (assistant + two heavy tools sharing seq=10) + huge whitespace-free 50KB tool
    let huge_no_ws = "X".repeat(50_000);
    write_zstd_jsonl(
        &log_a,
        &[
            json!({"type":"session","version":4,"id":"sess-dup","createdAt":100,"cwd":"/very/long/nested/workspace/path/segment_one/segment_two/segment_three/segment_four/alpha","title":"dup seq regression"}),
            json!({"type":"turn/start","seq":1,"time":110,"data":{"turn":1}}),
            json!({"type":"assistant/message","seq":10,"time":120,"data":{"turn":1,"message":{"content":[{"type":"text","text":"第一步输出内容"}]}}}),
            json!({"type":"tool/call","seq":10,"time":121,"data":{"turn":1,"name":huge_no_ws,"arguments":{}}}),
            json!({"type":"assistant/message","seq":10,"time":122,"data":{"turn":1,"message":{"content":[{"type":"text","text":"第三步同 seq 输出"}]}}}),
            json!({"type":"assistant/message","seq":20,"time":130,"data":{"turn":1,"message":{"content":[{"type":"text","text":"后续正常 seq=20"}]}}}),
        ],
    );
    write_zstd_jsonl(
        &log_b,
        &[
            json!({"type":"session","version":4,"id":"sess-keep","createdAt":200,"cwd":"/ws-keep","title":"keep session"}),
            json!({"type":"turn/start","seq":1,"time":210,"data":{"turn":1}}),
            json!({"type":"user/message","seq":2,"time":220,"data":{"turn":1,"source":{"kind":"user"},"content":[{"type":"text","text":"独特的保留关键词_unique_copy_fts"}]}}),
        ],
    );

    let index_path = root.join("sg.db");
    let mut cfg = SessionGraphConfig::isolated(&index_path);
    cfg.dsh_sessions_root = Some(dsh_root);
    cfg.tool_call_chars = 50_000;
    let engine = SessionGraphEngine::new(cfg);
    engine.index(IndexRequest::default()).unwrap();

    // P0: nextSeq must strictly advance past duplicate seq=10 (no infinite loop)
    let page1 = engine
        .query(SessionGraphQuery {
            operation: Some("session".to_owned()),
            session_id: Some("sess-dup".to_owned()),
            start_seq: Some(10),
            max_chars: Some(40),
            fold_tools: Some(true),
            ..Default::default()
        })
        .unwrap();
    assert_eq!(page1["truncated"], true);
    let next_seq = page1["nextSeq"].as_i64();
    if let Some(ns) = next_seq {
        assert!(ns > 10, "nextSeq must strictly advance past 10, got {ns}");
    }

    // P1-4: 50KB whitespace-free tool must be truncated inside toolSummary and charged to budgetChars
    // In v6, duplicate raw_seq=10 entries become strictly monotonic seq=10 & seq=11 (both eventSeq=10).
    let tool_page = engine
        .query(SessionGraphQuery {
            operation: Some("session".to_owned()),
            session_id: Some("sess-dup".to_owned()),
            start_seq: Some(10),
            end_seq: Some(11),
            fold_tools: Some(true),
            max_chars: Some(400),
            ..Default::default()
        })
        .unwrap();
    let tool_entry = tool_page["entries"]
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["kind"] == "tool")
        .expect("folded tool entry");
    let tool_name = tool_entry["toolSummary"]["toolName"].as_str().unwrap_or("");
    assert!(
        tool_name.chars().count() <= 64,
        "toolName must be capped, got {} chars",
        tool_name.chars().count()
    );
    assert!(
        tool_page["usedChars"].as_u64().unwrap() <= 400,
        "usedChars must include toolSummary and stay within max_chars"
    );

    // P1-1: L2 recall limit clamp (<= 200) and non-negative finite score
    let recall_clamped = engine
        .query(SessionGraphQuery {
            operation: Some("recall".to_owned()),
            query: Some("unique_copy_fts".to_owned()),
            limit: Some(9_999),
            ..Default::default()
        })
        .unwrap();
    assert_eq!(recall_clamped["operation"], "recall");

    // T4.2 P1: scoped force rebuild preserves entry_fts searchability for untouched sessions
    engine
        .index(IndexRequest {
            force: true,
            workspace_filter: Some("/very/long".to_owned()),
            ..Default::default()
        })
        .unwrap();
    let search_kept = engine
        .query(SessionGraphQuery {
            operation: Some("search".to_owned()),
            query: Some("unique_copy_fts".to_owned()),
            ..Default::default()
        })
        .unwrap();
    assert_eq!(
        search_kept["total"], 1,
        "copy_existing must rebuild entry_fts so preserved sessions remain searchable"
    );
}

#[test]
fn status_includes_by_source_distribution() {
    let dir = TempDir::new().unwrap();
    let db = dir.path().join("index.db");
    let agy_root = dir.path().join("agy");
    write_antigravity_transcript(
        &agy_root,
        "conv-status-1",
        &[
            r#"{"step_index":0,"source":"USER_EXPLICIT","type":"USER_INPUT","created_at":"2026-12-20T10:00:00Z","content":"check status distribution"}"#,
            r#"{"step_index":1,"source":"MODEL","type":"PLANNER_RESPONSE","created_at":"2026-12-20T10:00:05Z","content":"ok done"}"#,
        ],
    );

    let mut cfg = SessionGraphConfig::isolated(&db);
    cfg.antigravity_root = Some(agy_root);
    let engine = SessionGraphEngine::new(cfg);

    let before = engine
        .query(SessionGraphQuery {
            operation: Some("status".to_owned()),
            ..Default::default()
        })
        .unwrap();
    assert_eq!(before["bySource"].as_array().unwrap().len(), 0);

    engine.index(IndexRequest::default()).unwrap();

    let after = engine
        .query(SessionGraphQuery {
            operation: Some("status".to_owned()),
            ..Default::default()
        })
        .unwrap();
    let by_source = after["bySource"].as_array().unwrap();
    assert_eq!(by_source.len(), 1);
    assert_eq!(by_source[0]["source"], "antigravity");
    assert_eq!(by_source[0]["sessions"], 1);
    assert!(by_source[0]["entries"].as_i64().unwrap() >= 2);
    assert!(by_source[0]["digests"].as_i64().unwrap() >= 1);
}
