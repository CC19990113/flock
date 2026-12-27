//! Wire contracts through the production router, isolated engine and MCP server.
use std::{collections::BTreeSet, convert::Infallible, fs, net::SocketAddr, sync::Arc};

use axum::{
    Router,
    body::{Body, to_bytes},
    extract::ConnectInfo,
    http::{
        Request,
        header::{ETAG, IF_MATCH},
    },
    response::Response,
};
use flock_assets::AssetPaths;
use flock_hub::{HubState, LiveHarnessManager, build_router, mcp::FlockMcpServer};
use flock_sessiongraph::{
    SessionGraphConfig, SessionGraphEngine, SessionGraphError,
    vault::{self, MemoryMetadata, MemoryScope, MemoryType, MemoryVault},
};
use flock_store::FlockStore;
use rmcp::handler::server::wrapper::Parameters;
use rusqlite::Connection;
use serde_json::{Value, json};
use tempfile::TempDir;

const SNAPSHOT: &str =
    "notes total etag indexLines indexBytes staleness_days stale memory_md warnings";
const SAVE: &str = "note etag indexLines indexBytes memory_md warnings";
const NOTE: &str =
    "id scope type title content workspace agent tags draft updated_at staleness_days stale etag";
const CONSOLIDATE: &str = "etag memory_md would_remove dry_run scanned duplicates merged removed stale_removed index_lines index_bytes warnings";
const CONTEXT: &str = "context note_ids tokens truncated";
const MAINTENANCE: &str = "ok status details warnings action days max_mb dry_run";
const SCOPES: [&str; 4] = ["global", "workspace", "agent", "shared"];
const TYPES: [&str; 4] = ["user", "feedback", "project", "reference"];

fn keys(value: &Value, expected: &str) {
    let actual: BTreeSet<_> = value
        .as_object()
        .expect("JSON object")
        .keys()
        .map(String::as_str)
        .collect();
    assert_eq!(actual, expected.split_whitespace().collect());
}

// Drive one real service request including Axum's middleware and readiness.
async fn oneshot<S>(mut app: S, request: Request<Body>) -> Response
where
    S: axum::ServiceExt<Request<Body>, Response = Response, Error = Infallible>,
{
    std::future::poll_fn(|cx| app.poll_ready(cx)).await.unwrap();
    app.call(request).await.unwrap()
}

fn request(method: &str, path: &str) -> axum::http::request::Builder {
    Request::builder()
        .method(method)
        .uri(path)
        .extension(ConnectInfo(SocketAddr::from(([127, 0, 0, 1], 41000))))
        .header("host", "localhost")
        .header("content-type", "application/json")
}

struct Hub {
    router: Router,
    state: Arc<HubState>,
    dir: TempDir,
}

impl Hub {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path();
        let paths = AssetPaths::for_sandbox(
            home.into(),
            home.into(),
            home.join("dsh"),
            home.join("gemini"),
            home.join("repo"),
        );
        let mut config = SessionGraphConfig::isolated(home.join("index.db"));
        config.dsh_sessions_root = Some(home.join("sessions"));
        let state = HubState::with_all_options_and_assets(
            FlockStore::open_in_memory().unwrap(),
            None,
            Arc::new(SessionGraphEngine::new(config)),
            home.join("sessiongraph.json"),
            Arc::new(LiveHarnessManager),
            paths,
        );
        assert_eq!(state.asset_paths.flock_home(), home);
        Self {
            router: build_router(state.clone()),
            state,
            dir,
        }
    }

    fn indexed() -> Self {
        let hub = Self::new();
        for (i, id) in ["first", "second", "third"].into_iter().enumerate() {
            let dir = hub.dir.path().join("sessions/work").join(id);
            fs::create_dir_all(&dir).unwrap();
            let t = 1000 * (i + 1);
            let rows = [
                json!({"type":"session","version":4,"id":id,"createdAt":t,"cwd":"/work"}),
                json!({"type":"session/title","seq":0,"time":t,"data":{"title":id}}),
                json!({"type":"user/message","seq":1,"time":t+1,"data":{"turn":1,
                    "source":{"kind":"user"},"content":[{"type":"text","text":"migration 迁移记录"}]}}),
                json!({"type":"assistant/message","seq":2,"time":t+2,
                    "data":{"turn":1,"message":{"content":[{"type":"text","text":"done"}]}}}),
            ];
            let text = rows.map(|r| r.to_string()).join("\n");
            fs::write(
                dir.join("session.v4.jsonl.zstd"),
                zstd::encode_all(text.as_bytes(), 1).unwrap(),
            )
            .unwrap();
        }
        let report = hub.state.sessiongraph.index(Default::default()).unwrap();
        assert_eq!(report.sessions, 3);
        hub
    }

    async fn http(
        &self,
        method: &str,
        path: &str,
        body: Value,
        tag: Option<&str>,
        status: u16,
    ) -> Value {
        let mut builder = request(method, &format!("/api/v1/sessiongraph/{path}"));
        if let Some(etag) = tag {
            builder = builder.header(IF_MATCH, format!("\"{etag}\""));
        }
        let req = builder
            .body(if body.is_null() {
                Body::empty()
            } else {
                Body::from(body.to_string())
            })
            .unwrap();
        let (parts, body) = oneshot(self.router.clone(), req).await.into_parts();
        assert_eq!(parts.status.as_u16(), status, "{method} {path}");
        assert_eq!(parts.headers["content-type"], "application/json");
        let data: Value =
            serde_json::from_slice(&to_bytes(body, 1_000_000).await.unwrap()).unwrap();
        if status == 200 && (path.split('?').next() == Some("vault") || method == "DELETE") {
            assert_eq!(
                parts.headers[ETAG],
                format!("\"{}\"", data["etag"].as_str().unwrap())
            );
        }
        data
    }

    async fn get(&self, path: &str) -> Value {
        self.http("GET", path, Value::Null, None, 200).await
    }

    async fn post(&self, path: &str, data: Value) -> Value {
        self.http("POST", path, data, None, 200).await
    }

    async fn memory(&self, input: Value) -> Value {
        let response = FlockMcpServer::new(self.state.clone())
            .flock_memory(Parameters(serde_json::from_value(input).unwrap()))
            .await
            .unwrap();
        serde_json::from_str(&response.content[0].as_text().unwrap().text).unwrap()
    }
}

fn note(id: &str) -> Value {
    json!({"id":id,"title":id,"scope":"global","type":"user","content":"记录"})
}

fn memory_error(value: &Value, status: u16, message: &str) {
    keys(value, "error status");
    assert_eq!(value["status"], status);
    assert!(value["error"].as_str().unwrap().contains(message));
}

#[tokio::test]
async fn all_scope_type_pairs_share_core_note_bytes_etags_and_http_keys() {
    let hub = Hub::new();
    let vault = MemoryVault::new(hub.dir.path().join("memory")).unwrap();
    keys(&hub.get("vault").await, SNAPSHOT);
    for scope in SCOPES {
        for kind in TYPES {
            let id = format!("{scope}-{kind}");
            let mut input = json!({"id":id,"scope":scope,"type":kind,"body":"第一行\r\n第二行",
                "tags":["two","one","two"],"stalenessDays":7});
            let key = match scope {
                "workspace" | "agent" => {
                    input[scope] = json!("demo");
                    Some("demo")
                }
                _ => None,
            };
            let saved = hub.post("vault", input).await;
            keys(&saved, SAVE);
            let n = &saved["note"];
            keys(n, NOTE);
            assert_eq!(n["scope"], scope);
            assert_eq!(n["type"], kind);
            assert_eq!(n["staleness_days"], 7);
            assert_eq!(n["tags"], json!(["one", "two"]));
            let core = vault
                .load(
                    MemoryScope::parse(scope).unwrap(),
                    key,
                    MemoryType::parse(kind).unwrap(),
                    &id,
                )
                .unwrap();
            assert_eq!(core.etag, n["etag"]);
            assert_eq!(core.body, "第一行\n第二行");
            assert_eq!(n["content"], core.body);
            assert_eq!(n["updated_at"], core.metadata.updated_at_ms);
            let snapshot = hub.get(&format!("vault?scope={scope}&type={kind}")).await;
            keys(&snapshot, SNAPSHOT);
            assert_eq!(snapshot["notes"], json!([n]));
            for field in ["etag", "memory_md", "indexLines", "indexBytes"] {
                assert_eq!(snapshot[field], saved[field], "{field}");
            }
        }
    }
    let page = hub.get("vault?limit=2&offset=15").await;
    assert_eq!(page["total"], 16);
    assert_eq!(page["notes"].as_array().unwrap().len(), 1);
    assert_eq!(page["indexLines"], 16);
    assert_eq!(
        page["indexBytes"],
        page["memory_md"].as_str().unwrap().len()
    );
}

#[tokio::test]
async fn vault_preconditions_reject_stale_revisions_and_ambiguous_deletes_without_changes() {
    let hub = Hub::new();
    let first = hub.post("vault", note("one")).await;
    let mut edit = note("one");
    edit["content"] = json!("second");
    let saved = hub
        .http("POST", "vault", edit, first["note"]["etag"].as_str(), 200)
        .await;
    assert_ne!(first["etag"], saved["etag"]);
    let before = hub.get("vault").await;
    for (method, path, body) in [
        ("POST", "vault", note("one")),
        ("DELETE", "vault/one", Value::Null),
        ("POST", "vault/consolidate", json!({"dry_run":true})),
    ] {
        let err = hub
            .http(method, path, body, first["etag"].as_str(), 412)
            .await;
        memory_error(&err, 412, "If-Match failed");
    }
    let conflict = hub
        .http("POST", "vault", note("ONE"), saved["etag"].as_str(), 409)
        .await;
    memory_error(&conflict, 409, "differs only in case");
    assert_eq!(hub.get("vault").await, before);
    let mut other = note("one");
    other["scope"] = json!("shared");
    let latest = hub.post("vault", other).await;
    let conflict = hub
        .http(
            "DELETE",
            "vault/one",
            Value::Null,
            latest["etag"].as_str(),
            409,
        )
        .await;
    memory_error(&conflict, 409, "ambiguous note id");
    let deleted = hub
        .http(
            "DELETE",
            "vault/one?scope=global",
            Value::Null,
            latest["etag"].as_str(),
            200,
        )
        .await;
    keys(&deleted, "deleted id etag");
    assert_eq!(deleted["deleted"], true);
    assert_eq!(deleted["id"], "one");
    let remaining = hub.get("vault").await;
    assert_eq!(remaining["etag"], deleted["etag"]);
    assert_eq!(remaining["total"], 1);
    assert_eq!(remaining["notes"][0]["scope"], "shared");
}

#[tokio::test]
async fn consolidation_preview_and_apply_share_a_plan_and_preserve_the_survivor() {
    let hub = Hub::new();
    hub.post("vault", note("one")).await;
    let mut duplicate = note("two");
    duplicate["title"] = json!("one");
    hub.post("vault", duplicate).await;
    let before = hub.get("vault").await;
    let mut planned = Value::Null;
    for dry in [true, false] {
        let report = hub
            .http(
                "POST",
                "vault/consolidate",
                json!({"dry_run":dry}),
                before["etag"].as_str(),
                200,
            )
            .await;
        keys(&report, CONSOLIDATE);
        assert_eq!(report["dry_run"], dry);
        assert_eq!(report["scanned"], 2);
        for field in ["duplicates", "merged"] {
            assert_eq!(report[field], 1);
        }
        assert_eq!(report["removed"], if dry { 0 } else { 1 });
        assert_eq!(report["stale_removed"], 0);
        assert_eq!(report["would_remove"].as_array().unwrap().len(), 1);
        let snapshot = hub.get("vault").await;
        assert_eq!(report["etag"], snapshot["etag"]);
        if dry {
            assert_eq!(snapshot, before);
            planned = report["would_remove"].clone();
        } else {
            assert_eq!(report["would_remove"], planned);
            assert_eq!(snapshot["total"], 1);
            assert_eq!(snapshot["memory_md"], report["memory_md"]);
            assert_eq!(snapshot["indexBytes"], report["index_bytes"]);
            assert_eq!(snapshot["indexLines"], report["index_lines"]);
        }
    }
}

#[tokio::test]
async fn context_caps_utf8_bytes_even_if_the_requested_budget_is_larger() {
    let hub = Hub::new();
    let mut input = note("large");
    input["content"] = json!("中文".repeat(900));
    hub.post("vault", input).await;
    let mut draft = note("draft");
    draft["draft"] = json!(true);
    hub.post("vault", draft).await;
    for (path, budget) in [
        ("context", 1000),
        ("context?maxTokens=2000", 1000),
        ("context?max_tokens=77", 77),
    ] {
        let result = hub.get(path).await;
        keys(&result, CONTEXT);
        let text = result["context"].as_str().unwrap();
        assert!(text.starts_with("[global] large\n中文"));
        assert!((budget - 2..=budget).contains(&text.len()));
        assert_eq!(result["tokens"], text.len());
        assert_eq!(result["truncated"], true);
        assert_eq!(result["note_ids"], json!(["large"]));
    }
}

#[tokio::test]
async fn maintenance_previews_do_not_mutate_and_prune_removes_old_sessions() {
    let hub = Hub::indexed();
    let path = hub.state.sessiongraph.index_path();
    for action in ["quick_check", "vacuum", "prune"] {
        let bytes = fs::read(path).unwrap();
        for dry in [true, false] {
            let value = hub
                .post(
                    "maintenance",
                    json!({"action":action,"days":1,"dry_run":dry}),
                )
                .await;
            keys(&value, MAINTENANCE);
            assert_eq!(value["ok"], true, "{value}");
            assert_eq!(value["action"], action);
            assert_eq!(value["days"], 1);
            assert_eq!(value["dry_run"], dry);
            assert_eq!(value["warnings"], json!([]));
            assert!(value["max_mb"].is_null());
            if dry {
                assert_eq!(value["status"], "dry_run");
                assert_eq!(fs::read(path).unwrap(), bytes);
            } else {
                assert_eq!(value["status"], "ok");
                if action == "quick_check" {
                    assert_eq!(value["details"], "ok");
                }
            }
            let remaining = if action == "prune" && !dry { 0 } else { 3 };
            assert_eq!(hub.get("status").await["sessions"], remaining);
        }
    }
}

fn metadata(id: &str, title: &str) -> MemoryMetadata {
    MemoryMetadata::new(
        id,
        title,
        MemoryScope::Global,
        None::<String>,
        MemoryType::User,
        1,
    )
}

fn title_of_bytes(bytes: usize) -> String {
    "迁".repeat(bytes / 3) + &"a".repeat(bytes % 3)
}

#[tokio::test]
async fn two_hundred_lines_fit_and_consolidation_frees_space_without_dropping_notes() {
    let hub = Hub::new();
    let root = hub.dir.path().join("memory");
    let vault = MemoryVault::new(&root).unwrap();
    let dest = root.join("global/user");
    fs::create_dir_all(&dest).unwrap();
    // Seed via the core encoder to avoid 199 full directory rescans.
    for i in 1..200 {
        let id = format!("line-{i}");
        let content = vault::encode_note(&metadata(&id, &format!("记录{i}")), "记录").unwrap();
        fs::write(dest.join(format!("{id}.md")), content).unwrap();
    }
    let mut last = note("line-200");
    last["title"] = json!("最后一行");
    let at = hub.post("vault", last).await;
    let text = at["memory_md"].as_str().unwrap();
    assert!(text.contains("最后一行"));
    assert_eq!(at["indexBytes"], text.len());
    assert!(text.len() > text.chars().count());
    assert_eq!(at["indexLines"], 200);
    assert_eq!(at["memory_md"].as_str().unwrap().lines().count(), 200);
    assert!(
        at["warnings"]
            .as_array()
            .unwrap()
            .iter()
            .any(|v| v.as_str().unwrap().contains("80%"))
    );
    let before = hub.get("vault").await;
    let err = hub
        .http("POST", "vault", note("line-201"), at["etag"].as_str(), 413)
        .await;
    memory_error(&err, 413, "MEMORY.md exceeds 200 lines or 25000 bytes");
    assert_eq!(before, hub.get("vault").await);
    let index = vault.rebuild_index(MemoryScope::Global, None, 1).unwrap();
    let original = fs::read_to_string(&index).unwrap();
    assert_eq!(original.lines().count(), 200);
    let err = vault
        .save(&metadata("line-201", "more"), "记录", None)
        .unwrap_err();
    assert!(matches!(
        err,
        vault::VaultError::IndexLimit { lines: 201, .. }
    ));
    assert_eq!(err.status_code(), 413);
    assert_eq!(fs::read_to_string(index).unwrap(), original);
    assert!(!dest.join("line-201.md").exists());
    let compact = hub.post("vault/consolidate", json!({})).await;
    assert_eq!(compact["removed"], 0);
    assert!(compact["index_lines"].as_u64().unwrap() < 200);
    hub.post("vault", note("line-201")).await;
    let all = hub.get("vault").await;
    assert_eq!(all["total"], 201);
    assert!(all["indexLines"].as_u64().unwrap() <= 200);
    assert!(all["indexBytes"].as_u64().unwrap() <= 25_000);
}

#[tokio::test]
async fn byte_limit_counts_utf8_and_rolls_back_overflow_at_both_layers() {
    assert_eq!(
        (vault::INDEX_MAX_LINES, vault::INDEX_MAX_BYTES),
        (200, 25_000)
    );
    let hub = Hub::new();
    let mut n = note("size");
    let title_len = 25_000 - "- [user] [](<global/user/size.md>)\n".len();
    n["title"] = json!(title_of_bytes(title_len));
    let saved = hub.post("vault", n.clone()).await;
    assert_eq!(saved["indexBytes"], 25_000);
    assert_eq!(saved["memory_md"].as_str().unwrap().len(), 25_000);
    assert_eq!(saved["indexLines"], 1);
    assert!(!saved["warnings"].as_array().unwrap().is_empty());
    let before = hub.get("vault").await;
    // One extra byte after a valid multibyte title, with no other change.
    n["title"] = json!(format!("{}x", n["title"].as_str().unwrap()));
    let err = hub
        .http("POST", "vault", n, saved["etag"].as_str(), 413)
        .await;
    memory_error(&err, 413, "MEMORY.md exceeds 200 lines or 25000 bytes");
    assert_eq!(hub.get("vault").await, before);

    let vault = MemoryVault::new(hub.dir.path().join("direct")).unwrap();
    let mut meta = metadata("size", "initial");
    // Use a stable staleness policy so the index width does not depend on the test date.
    meta.staleness_days = Some(1);
    let first = vault.save(&meta, "中文", None).unwrap();
    let path = vault.root().join("global/MEMORY.md");
    let overhead = fs::read(&path).unwrap().len() - meta.title.len();
    meta.title = title_of_bytes(25_000 - overhead);
    let exact = vault.save(&meta, "中文", Some(&first.etag)).unwrap();
    assert_eq!(fs::read(&path).unwrap().len(), 25_000);
    meta.title.push('x');
    let err = vault.save(&meta, "changed", Some(&exact.etag)).unwrap_err();
    assert!(matches!(
        err,
        vault::VaultError::IndexLimit {
            lines: 1,
            bytes: 25_001
        }
    ));
    assert_eq!(fs::read(&path).unwrap().len(), 25_000);
    assert_eq!(
        vault
            .load(MemoryScope::Global, None, MemoryType::User, "size")
            .unwrap(),
        exact
    );
}

const LOCAL: &str = "nodeId nodeName peerPrefix";
const PAGE: &str =
    "operation total truncated candidateCapped candidate_capped queryTruncated query_truncated";
const CARDS: &str = "cards totalChars estimatedTokens";
const DEGRADATION: &str = "degraded vectorStatus vector_status degradedReason degraded_reason";

#[tokio::test]
async fn local_status_matches_explicit_node_and_query_status() {
    let hub = Hub::indexed();
    let status = hub.get("status").await;
    keys(
        &status,
        &format!(
            "{LOCAL} operation indexed indexPath schemaVersion sessions liveSessions entries digests workspaces indexedAt bytes bySource"
        ),
    );
    assert_eq!(status["nodeId"], "local");
    assert_eq!(status["schemaVersion"], 7);
    assert_eq!(status["sessions"], 3);
    keys(&status["bySource"][0], "source sessions entries digests");
    for suffix in ["?node=local", "?node=", "?node=%20%20"] {
        assert_eq!(status, hub.get(&format!("status{suffix}")).await);
    }
    assert_eq!(
        status,
        hub.post("query", json!({"operation":"status","node":"local"}))
            .await
    );
    assert_eq!(
        status,
        hub.post("query", json!({"operation":"status"})).await
    );
    assert_eq!(
        status,
        hub.post("query", json!({"operation":"status","node":"  "}))
            .await
    );
    let all = hub
        .post("query", json!({"operation":"status","node":"all"}))
        .await;
    assert_eq!(all["remoteNodes"], json!([]));
    assert_eq!(all, hub.get("status?node=all").await);
}

#[tokio::test]
async fn query_pages_keep_precise_hit_card_and_degradation_fields() {
    let hub = Hub::indexed();
    for (op, collection) in [("search", "hits"), ("recall", "cards")] {
        let input = json!({"operation":op,"query":"migration","limit":1});
        let first = hub.post("query", input.clone()).await;
        let fields = if op == "recall" { CARDS } else { "hits" };
        keys(&first, &format!("{LOCAL} {PAGE} {fields}"));
        assert_eq!(first["nodeId"], "local");
        assert_eq!(first["operation"], op);
        assert_eq!(first["total"], 3);
        assert_eq!(first["truncated"], true);
        for name in [
            "candidateCapped",
            "candidate_capped",
            "queryTruncated",
            "query_truncated",
        ] {
            assert_eq!(first[name], false);
        }
        let mut next = input;
        next["node"] = json!("  ");
        assert_eq!(first, hub.post("query", next.clone()).await);
        next["node"] = json!("local");
        assert_eq!(first, hub.post("query", next.clone()).await);
        next["offset"] = json!(2);
        let last = hub.post("query", next).await;
        assert_eq!(last["truncated"], false);
        assert_eq!(first[collection].as_array().unwrap().len(), 1);
        let item = &first[collection][0];
        assert_ne!(item["sessionId"], last[collection][0]["sessionId"]);
        if op == "search" {
            keys(
                item,
                "nodeId nodeName peerPrefix sessionId source title workspace time kind seq score turn snippet length",
            );
        } else {
            keys(
                item,
                "nodeId nodeName peerPrefix sessionId source title workspace time score chunkIdx startSeq endSeq startTurn endTurn digest files matchSignals",
            );
            keys(
                &item["matchSignals"],
                "bm25Rank vecScore exactAnd termCoverage",
            );
        }
    }
    let conn = Connection::open(hub.state.sessiongraph.index_path()).unwrap();
    conn.execute(
        "UPDATE meta SET value='previous' WHERE key='embedder_model_id'",
        [],
    )
    .unwrap();
    let fallback = hub
        .post("query", json!({"query":"migration","mode":"cards"}))
        .await;
    keys(&fallback, &format!("{LOCAL} {PAGE} {CARDS} {DEGRADATION}"));
    assert_eq!(fallback["operation"], "recall");
    assert_eq!(fallback["degraded"], true);
    assert_eq!(fallback["vectorStatus"], "model_mismatch");
    assert_eq!(fallback["vector_status"], fallback["vectorStatus"]);
    assert_eq!(
        fallback["degradedReason"],
        "missing or incompatible embedder_model_id"
    );
    assert_eq!(fallback["degraded_reason"], fallback["degradedReason"]);
    assert!(fallback["cards"][0]["matchSignals"]["vecScore"].is_null());
}

#[tokio::test]
async fn candidate_cap_is_distinct_from_query_truncation_and_http_input_limits() {
    let hub = Hub::indexed();
    Connection::open(hub.state.sessiongraph.index_path())
        .unwrap()
        .execute_batch(
            "WITH RECURSIVE n(i) AS (VALUES(1) UNION ALL SELECT i+1 FROM n WHERE i<501)
         INSERT INTO entry(session_id,seq,time,turn,kind,text)
            SELECT 'first',i+10,i,1,'user','overflow' FROM n;
         INSERT INTO entry_fts(rowid,tokens) SELECT id,text FROM entry WHERE text='overflow';",
        )
        .unwrap();
    let capped = hub
        .post("query", json!({"query":"overflow","dedupeBySession":false}))
        .await;
    assert_eq!(capped["total"], 500);
    assert_eq!(capped["candidateCapped"], true);
    assert_eq!(capped["candidate_capped"], true);
    assert_eq!(capped["truncated"], true);
    assert_eq!(capped["queryTruncated"], false);
    let long = (0..49)
        .map(|i| format!("term{i}"))
        .collect::<Vec<_>>()
        .join(" ");
    let err = hub
        .http("POST", "query", json!({"query":long}), None, 400)
        .await;
    assert!(err["error"].as_str().unwrap().contains("48 tokens"));
    let result = hub
        .memory(json!({"action":"index","mode":"search","query":long}))
        .await;
    assert_eq!(result["queryTruncated"], true);
    assert_eq!(result["query_truncated"], true);
    assert_eq!(result["truncated"], true);
    assert_eq!(result["candidateCapped"], false);
}

#[tokio::test]
async fn mcp_progressive_actions_follow_real_session_anchors_and_pagination() {
    let hub = Hub::indexed();
    let page = hub
        .memory(json!({"action":"index","query":"migration","limit":1}))
        .await;
    assert_eq!(page["operation"], "recall");
    assert_eq!(page["nodeId"], "local");
    assert_eq!(page["hasMore"], true);
    assert_eq!(page["nextOffset"], 1);
    let id = page["cards"][0]["sessionId"].as_str().unwrap();
    let timeline = hub
        .memory(json!({"action":"timeline","node":"local","limit":2}))
        .await;
    assert_eq!(timeline["operation"], "timeline");
    assert_eq!(timeline["nextOffset"], 2);
    let details = hub
        .memory(json!({"action":"details","session_id":id,"seq":1}))
        .await;
    assert_eq!(details["operation"], "session");
    assert_eq!(details["window"]["aroundSeq"], 1);
    assert_eq!(details["window"]["foldTools"], true);
    let event = hub
        .memory(json!({"action":"evidence","session_id":id,"seq":1,"window_after":1}))
        .await;
    assert_eq!(event["operation"], "event");
    assert_eq!(event["event"]["seq"], 1);
    assert_eq!(event["after"][0]["seq"], 2);
}

#[tokio::test]
async fn real_query_and_mcp_failures_keep_machine_codes() {
    let hub = Hub::new();
    let mcp = FlockMcpServer::new(hub.state.clone());
    let check = async |input: Value, status: u16, code: &str, rpc: i32| {
        let err = mcp
            .flock_sessiongraph(Parameters(serde_json::from_value(input.clone()).unwrap()))
            .await
            .unwrap_err();
        assert_eq!(err.code.0, rpc);
        assert_eq!(err.data.as_ref().unwrap()["code"], code);
        assert_eq!(err.data.as_ref().unwrap()["http_status"], status);
        let response = hub.http("POST", "query", input, None, status).await;
        assert_eq!(response["code"], code);
        keys(&response, "error code retryable");
        assert_eq!(
            response["retryable"],
            err.data.as_ref().unwrap()["retryable"]
        );
        assert!(!response["error"].as_str().unwrap().is_empty());
    };
    let query = json!({"operation":"search","query":"migration"});
    check(query.clone(), 404, "SESSIONGRAPH_NOT_FOUND", -32004).await;
    check(
        json!({"operation":"unknown"}),
        400,
        "SESSIONGRAPH_INVALID_REQUEST",
        -32602,
    )
    .await;
    check(
        json!({"limit":201}),
        400,
        "SESSIONGRAPH_INVALID_REQUEST",
        -32602,
    )
    .await;
    for input in [
        json!({"operation":"index","force":true,"source":"unknown"}),
        json!({"source":"unknown"}),
    ] {
        check(input, 400, "SESSIONGRAPH_INVALID_REQUEST", -32602).await;
    }
    for (input, status) in [
        (json!({"limit":-1}), 400),
        (json!({"query":"中".repeat(1366)}), 413),
    ] {
        let error = hub.http("POST", "query", input, None, status).await;
        assert_eq!(error["code"], "SESSIONGRAPH_INVALID_REQUEST");
        assert_eq!(error["retryable"], false);
    }
    let path = hub.state.sessiongraph.index_path();
    let lock = fs::File::create(hub.dir.path().join("index.db.lock")).unwrap();
    lock.try_lock().unwrap();
    check(query.clone(), 503, "SESSIONGRAPH_BUSY", -32009).await;
    let busy = hub
        .http(
            "POST",
            "query",
            json!({"operation":"index","force":true}),
            None,
            503,
        )
        .await;
    assert_eq!(busy["code"], "SESSIONGRAPH_BUSY");
    assert_eq!(busy["retryable"], true);
    drop(lock);
    Connection::open(path).unwrap().execute_batch(
        "CREATE TABLE meta(key TEXT PRIMARY KEY,value TEXT); INSERT INTO meta VALUES('schema_version','8');"
    ).unwrap();
    check(query.clone(), 409, "SESSIONGRAPH_UNSUPPORTED_NEWER", -32010).await;
    let index_err = hub
        .http(
            "POST",
            "query",
            json!({"operation":"index","force":true}),
            None,
            409,
        )
        .await;
    assert_eq!(index_err["code"], "SESSIONGRAPH_UNSUPPORTED_NEWER");
    assert_eq!(index_err["retryable"], false);
    let status_err = hub.http("GET", "status", Value::Null, None, 409).await;
    assert_eq!(status_err["code"], "SESSIONGRAPH_UNSUPPORTED_NEWER");
    assert_eq!(status_err["retryable"], false);
    let maintenance = hub.post("maintenance", json!({"action":"vacuum"})).await;
    assert_eq!(maintenance["status"], "unsupported_newer");
    assert_eq!(maintenance["ok"], false);
    fs::write(path, b"damaged database fixture").unwrap();
    check(query, 500, "SESSIONGRAPH_CORRUPT", -32603).await;
    let index_err = hub
        .http(
            "POST",
            "query",
            json!({"operation":"index","force":true}),
            None,
            500,
        )
        .await;
    assert_eq!(index_err["code"], "SESSIONGRAPH_CORRUPT");
    assert_eq!(index_err["retryable"], false);
}

// Read what an MCP client actually receives. The streamable HTTP service uses SSE.
async fn advertised_tools(hub: &Hub) -> Value {
    let mut session = None;
    let mut tools = Value::Null;
    for message in [
        json!({"jsonrpc":"2.0","method":"initialize","id":1,"params":{
            "protocolVersion":"2025-06-18","capabilities":{},
            "clientInfo":{"name":"contracts","version":"1"}}}),
        json!({"jsonrpc":"2.0","method":"notifications/initialized"}),
        json!({"jsonrpc":"2.0","method":"tools/list","id":2,"params":{}}),
    ] {
        let mut builder =
            request("POST", "/mcp").header("accept", "application/json, text/event-stream");
        if let Some(id) = &session {
            builder = builder
                .header("mcp-session-id", id)
                .header("mcp-protocol-version", "2025-06-18");
        }
        let req = builder.body(Body::from(message.to_string())).unwrap();
        let response = oneshot(hub.router.clone(), req).await;
        assert!(
            response.status().is_success(),
            "{} {}",
            message["method"],
            response.status()
        );
        if message["id"].is_null() {
            continue;
        }
        if session.is_none() {
            session = Some(response.headers()["mcp-session-id"].clone());
        }
        let bytes = to_bytes(response.into_body(), 2_000_000).await.unwrap();
        let payload = std::str::from_utf8(&bytes)
            .unwrap()
            .lines()
            .filter_map(|line| line.strip_prefix("data:"))
            .filter_map(|line| serde_json::from_str::<Value>(line).ok())
            .find(|item| item["id"] == message["id"])
            .expect("SSE JSON-RPC response");
        assert!(payload.get("error").is_none());
        if message["id"] == 1 {
            let instructions = payload["result"]["instructions"].as_str().unwrap();
            for layer in [
                "L1 index/recall",
                "L2 timeline",
                "L3 details/session",
                "L4 evidence/event",
            ] {
                assert!(instructions.contains(layer));
            }
        } else {
            tools = payload["result"]["tools"].clone();
        }
    }
    tools
}

fn resolve<'a>(schema: &'a Value, field: &'a Value) -> &'a Value {
    if let Some(link) = field["$ref"].as_str() {
        return resolve(
            schema,
            schema.pointer(link.strip_prefix('#').unwrap()).unwrap(),
        );
    }
    if let Some(branches) = field["anyOf"].as_array() {
        return resolve(
            schema,
            branches.iter().find(|v| v["type"] != "null").unwrap(),
        );
    }
    field
}

#[tokio::test]
async fn mcp_tools_list_locks_input_schema_enums_types_bounds_and_defaults() {
    let hub = Hub::new();
    let tools = tokio::time::timeout(std::time::Duration::from_secs(10), advertised_tools(&hub))
        .await
        .unwrap();
    for (name, layers, extra) in [
        (
            "flock_sessiongraph",
            ["L1 recall", "L2 timeline", "L3 session", "L4 event"],
            "operation dedupe_by_session depth force has_errors file kinds",
        ),
        (
            "flock_memory",
            ["L1 index", "L2 timeline", "L3 details", "L4 evidence"],
            "action scope type agent id title content tags draft if_match staleness_days stale_only dry_run prune_stale max_tokens",
        ),
    ] {
        let tool = tools
            .as_array()
            .unwrap()
            .iter()
            .find(|v| v["name"] == name)
            .unwrap();
        for layer in layers {
            assert!(
                tool["description"].as_str().unwrap().contains(layer),
                "{name} {layer}"
            );
        }
        let root = &tool["inputSchema"];
        assert_eq!(root["type"], "object");
        assert_eq!(root["additionalProperties"], false);
        let props = &root["properties"];
        keys(
            props,
            &format!(
                "mode query session_id around_seq start_seq end_seq window_turns fold_tools max_chars workspace source since until limit offset seq window_before window_after max_snippet_chars before_seq node {extra}"
            ),
        );
        for (field, prop) in props.as_object().unwrap() {
            let expected = match field.as_str() {
                "fold_tools" | "force" | "dedupe_by_session" | "has_errors" | "draft"
                | "stale_only" | "dry_run" | "prune_stale" => "boolean",
                "tags" | "kinds" => "array",
                "around_seq" | "start_seq" | "end_seq" | "window_turns" | "max_chars" | "since"
                | "until" | "limit" | "offset" | "seq" | "window_before" | "window_after"
                | "max_snippet_chars" | "before_seq" | "depth" | "staleness_days"
                | "max_tokens" => "integer",
                _ => "string",
            };
            let ty = &resolve(root, prop)["type"];
            if let Some(types) = ty.as_array() {
                assert_eq!(types.len(), 2);
                assert!(types.contains(&json!("null")));
                assert!(types.contains(&json!(expected)), "{name} {field} {ty}");
            } else {
                assert_eq!(ty, expected, "{name} {field}");
            }
            if field != "node" {
                assert!(prop["default"].is_null(), "{name} {field}");
            }
        }
        let enumeration = |field: &str| resolve(root, &props[field])["enum"].clone();
        assert_eq!(
            enumeration("source"),
            json!([
                "dsh",
                "antigravity",
                "chatgpt",
                "claude",
                "grok",
                "codebuddy",
                "zcode",
                "qoder",
                "kimi",
                "flock_rooms"
            ])
        );
        assert_eq!(props["node"]["default"], "local");
        assert!(
            props["node"]["description"]
                .as_str()
                .unwrap()
                .contains("local")
        );
        assert_eq!(props["seq"]["minimum"].as_f64(), Some(0.0));
        let mut bounds = vec![
            ("limit", 1, 200),
            ("window_turns", 0, 20),
            ("window_before", 0, 20),
            ("window_after", 0, 20),
            ("max_chars", 1, 200_000),
            ("max_snippet_chars", 1, 280),
        ];
        if name == "flock_sessiongraph" {
            assert!(root.get("required").is_none_or(|r| r == &json!([])));
            assert_eq!(
                enumeration("operation"),
                json!([
                    "search",
                    "recall",
                    "timeline",
                    "session",
                    "event",
                    "trace",
                    "touched",
                    "workspaces",
                    "status",
                    "index"
                ])
            );
            assert_eq!(
                resolve(root, &props["kinds"]["items"])["enum"],
                json!([
                    "user",
                    "assistant",
                    "tool",
                    "tool_result",
                    "title",
                    "session_link"
                ])
            );
            assert_eq!(props["kinds"]["minItems"], 1);
            for (field, hint) in [
                ("limit", "5 for recall"),
                ("limit", "20 for local search"),
                ("limit", "50 for unwindowed session"),
                ("window_turns", "default 4"),
                ("fold_tools", "default true"),
                ("operation", "Omit to use search"),
            ] {
                assert!(props[field]["description"].as_str().unwrap().contains(hint));
            }
            bounds.push(("depth", 1, 64));
        } else {
            assert_eq!(root["required"], json!(["action"]));
            assert_eq!(
                enumeration("action"),
                json!([
                    "index",
                    "timeline",
                    "details",
                    "evidence",
                    "context",
                    "vault_list",
                    "vault_save",
                    "vault_delete",
                    "vault_consolidate"
                ])
            );
            assert_eq!(enumeration("scope"), json!(SCOPES));
            assert_eq!(enumeration("type"), json!(TYPES));
            assert_eq!(props["tags"]["items"]["type"], "string");
            assert!(
                props["max_chars"]["description"]
                    .as_str()
                    .unwrap()
                    .contains("default 10000")
            );
            bounds.push(("max_tokens", 2, 1000));
        }
        for (field, min, max) in bounds {
            assert_eq!(
                props[field]["minimum"].as_f64(),
                Some(f64::from(min)),
                "{name} {field}"
            );
            assert_eq!(
                props[field]["maximum"].as_f64(),
                Some(f64::from(max)),
                "{name} {field}"
            );
        }
    }
}

#[tokio::test]
async fn all_engine_and_remote_diagnostics_agree_across_http_and_json_rpc() {
    use SessionGraphError::{Corrupt, InvalidRequest, Io, NotFound};
    use axum::response::IntoResponse;
    use flock_hub::error::SessionGraphFailure;

    // Six engine codes. The Hub refines generic I/O for three remote failures.
    for (make, message, code, status, rpc, retryable) in [
        (
            InvalidRequest as fn(String) -> SessionGraphError,
            "bad request",
            "SESSIONGRAPH_INVALID_REQUEST",
            400,
            -32602,
            false,
        ),
        (
            NotFound,
            "no session",
            "SESSIONGRAPH_NOT_FOUND",
            404,
            -32004,
            false,
        ),
        (
            Corrupt,
            "unreadable index",
            "SESSIONGRAPH_CORRUPT",
            500,
            -32603,
            false,
        ),
        (
            Io,
            "missing permissions.md",
            "SESSIONGRAPH_IO",
            500,
            -32603,
            false,
        ),
        (
            Io,
            "SESSIONGRAPH_BUSY: timeout",
            "SESSIONGRAPH_BUSY",
            503,
            -32009,
            true,
        ),
        (
            Io,
            "SESSIONGRAPH_UNSUPPORTED_NEWER: schema 8",
            "SESSIONGRAPH_UNSUPPORTED_NEWER",
            409,
            -32010,
            false,
        ),
        (
            Io,
            "permission denied by remote",
            "SESSIONGRAPH_PERMISSION_DENIED",
            403,
            -32003,
            false,
        ),
        (
            Io,
            "federation RPC timed out",
            "SESSIONGRAPH_TIMEOUT",
            408,
            -32008,
            true,
        ),
        (
            Io,
            "service unavailable",
            "SESSIONGRAPH_UNAVAILABLE",
            503,
            -32009,
            true,
        ),
    ] {
        let engine = make(message.into());
        let original = if matches!(
            code,
            "SESSIONGRAPH_PERMISSION_DENIED" | "SESSIONGRAPH_TIMEOUT" | "SESSIONGRAPH_UNAVAILABLE"
        ) {
            "SESSIONGRAPH_IO"
        } else {
            code
        };
        assert_eq!(engine.code(), original);
        let response = SessionGraphFailure(engine).into_response();
        assert_eq!(response.status().as_u16(), status);
        let body: Value =
            serde_json::from_slice(&to_bytes(response.into_body(), 4096).await.unwrap()).unwrap();
        keys(&body, "code error retryable");
        assert_eq!(body["retryable"], retryable);
        assert_eq!(body["code"], code);
        let rendered = if message.starts_with(code) {
            message.to_owned()
        } else {
            format!("{code}: {message}")
        };
        assert_eq!(body["error"], rendered);
        let error = rmcp::ErrorData::from(SessionGraphFailure(make(message.into())));
        assert_eq!(error.code.0, rpc);
        assert_eq!(error.message, message);
        assert_eq!(
            error.data.unwrap(),
            json!({
                "code":code, "category":code.strip_prefix("SESSIONGRAPH_").unwrap().to_ascii_lowercase(),
                "http_status":status, "retryable":retryable,
            })
        );
    }
}

#[tokio::test]
async fn federation_diagnostic_code_takes_priority_over_display_name() {
    use axum::response::IntoResponse;
    use flock_hub::error::SessionGraphFailure;

    // graph_detail_error wraps the fixed graph_error object in Io.
    for (remote, status, summary, name, expected, http, rpc) in [
        (
            "FED_PERMISSION_DENIED",
            401,
            "authentication required",
            "timeout",
            "SESSIONGRAPH_PERMISSION_DENIED",
            403,
            -32003,
        ),
        (
            "timeout",
            504,
            "remote query timed out",
            "forbidden",
            "SESSIONGRAPH_TIMEOUT",
            408,
            -32008,
        ),
        (
            "remote_error",
            502,
            "remote query failed",
            "unavailable",
            "SESSIONGRAPH_IO",
            500,
            -32603,
        ),
    ] {
        let diagnostic = json!({"hubId":"east","displayName":name,"code":remote,
            "status":status,"error":summary,"retryable":status>=500})
        .to_string();
        let failure = || SessionGraphFailure(SessionGraphError::Io(diagnostic.clone()));
        let response = failure().into_response();
        let error = rmcp::ErrorData::from(failure());
        assert_eq!(response.status().as_u16(), http);
        assert_eq!(error.code.0, rpc);
        assert_eq!(error.data.unwrap()["code"], expected);
        let body: Value =
            serde_json::from_slice(&to_bytes(response.into_body(), 4096).await.unwrap()).unwrap();
        assert_eq!(body["code"], expected);
        assert!(body["error"].as_str().unwrap().starts_with(expected));
    }
}

#[tokio::test]
async fn explicit_remote_id_reaches_only_the_selected_hub_and_all_aggregates() {
    use axum::{Json, routing::post};
    use flock_core::federation::RemoteHubRecord;

    let hub = Hub::indexed();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let remote = Router::new().route(
        "/api/v1/federation/sessiongraph/query",
        post(|Json(input): Json<Value>| async move {
            assert_eq!(input["operation"], "status");
            Json(json!({"operation":"status","indexed":true,"sessions":17}))
        }),
    );
    let server = tokio::spawn(async move { axum::serve(listener, remote).await.unwrap() });
    hub.state
        .store
        .upsert_remote_hub(&RemoteHubRecord {
            id: "east".into(),
            remote_node_id: Some("node-east".into()),
            display_name: "East".into(),
            os: None,
            url: format!("http://{address}"),
            fallback_urls: vec![],
            auth_token: String::new(),
            peer_prefix: "branch".into(),
            mode: Default::default(),
            enabled: true,
            auto_sync_peers: false,
            exposed_remote_peers: None,
            last_seen_at: None,
            last_error: None,
            created_at: 1,
            updated_at: 1,
        })
        .unwrap();
    let status = hub.get("status").await;
    assert_eq!(status["sessions"], 3);
    assert!(status.get("unavailableNodes").is_none());
    let local = hub
        .post("query", json!({"operation":"status","node":" "}))
        .await;
    assert_eq!(status, local);
    // The stored peer has no active runtime link. Fanout reports it as offline,
    // while explicitly addressing its node id reaches the HTTP endpoint.
    let all = hub
        .post("query", json!({"operation":"status","node":"all"}))
        .await;
    assert_eq!(all, hub.get("status?node=all").await);
    assert_eq!(all["unavailableNodes"][0]["hubId"], "east");
    assert_eq!(all["unavailableNodes"][0]["reason"], "offline");
    let selected = hub
        .post("query", json!({"operation":"status","node":" node-east "}))
        .await;
    assert_eq!(selected["sessions"], 17);
    assert_eq!(selected["nodeId"], "east");
    assert_eq!(selected["peerPrefix"], "branch");
    assert_eq!(selected, hub.get("status?node=node-east").await);
    let unknown = hub
        .http("GET", "status?node=missing", Value::Null, None, 404)
        .await;
    assert_eq!(unknown["code"], "SESSIONGRAPH_NOT_FOUND");
    let blocked = hub
        .http(
            "POST",
            "query",
            json!({"operation":"index","node":"all"}),
            None,
            400,
        )
        .await;
    assert_eq!(blocked["code"], "SESSIONGRAPH_INVALID_REQUEST");
    server.abort();
}

#[tokio::test]
async fn malformed_diagnostics_do_not_promote_untrusted_text_to_retryable_failures() {
    use axum::response::IntoResponse;
    use flock_hub::error::SessionGraphFailure;

    for (message, code, retryable) in [
        (r#"{"displayName":"timeout"}"#, "SESSIONGRAPH_IO", false),
        (
            r#"{"code":null,"error":"permission denied"}"#,
            "SESSIONGRAPH_IO",
            false,
        ),
        (
            r#"{"code":17,"error":"unavailable"}"#,
            "SESSIONGRAPH_IO",
            false,
        ),
        (
            r#"{"code":"other","error":"timeout","retryable":true}"#,
            "SESSIONGRAPH_IO",
            false,
        ),
        (r#"{"code":"timeout""#, "SESSIONGRAPH_IO", false),
        (r#"[{"code":"timeout"}]"#, "SESSIONGRAPH_IO", false),
        (
            r#"{"code":"TiMeOuT","retryable":false}"#,
            "SESSIONGRAPH_TIMEOUT",
            true,
        ),
        (
            r#"{"code":"UNAVAILABLE"}"#,
            "SESSIONGRAPH_UNAVAILABLE",
            true,
        ),
        (
            r#"{"code":"fed_permission_denied","displayName":"timeout"}"#,
            "SESSIONGRAPH_PERMISSION_DENIED",
            false,
        ),
        ("permission", "SESSIONGRAPH_IO", false),
        (
            "permission_denied_file timeout_ms",
            "SESSIONGRAPH_IO",
            false,
        ),
        (
            "PERMISSION DENIED after timeout",
            "SESSIONGRAPH_PERMISSION_DENIED",
            false,
        ),
        ("connection REFUSED", "SESSIONGRAPH_UNAVAILABLE", true),
        ("RPC TIMEOUT", "SESSIONGRAPH_TIMEOUT", true),
    ] {
        let failure = || SessionGraphFailure(SessionGraphError::Io(message.into()));
        let data = rmcp::ErrorData::from(failure()).data.unwrap();
        assert_eq!(data["code"], code, "{message}");
        assert_eq!(data["retryable"], retryable, "{message}");
        let res = failure().into_response();
        assert_eq!(data["http_status"], res.status().as_u16());
        let body: Value =
            serde_json::from_slice(&to_bytes(res.into_body(), 4096).await.unwrap()).unwrap();
        assert_eq!(body["code"], code, "{message}");
        assert_eq!(body["retryable"], retryable, "{message}");
    }
}
