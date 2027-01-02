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
use flock_hub::{
    HubState, LiveHarnessManager,
    auth::AuthRole,
    build_router,
    mcp::{FlockMcpServer, build_mcp_session_manager},
};
use flock_sessiongraph::{
    SessionGraphConfig, SessionGraphEngine, SessionGraphError,
    vault::{self, MemoryMetadata, MemoryScope, MemoryType, MemoryVault},
};
use flock_store::FlockStore;
use rmcp::{
    RoleServer,
    handler::server::wrapper::Parameters,
    model::RequestId,
    service::{RequestContext, RunningService},
    transport::streamable_http_server::session::{SessionManager, local::LocalSessionManager},
};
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

// Keep both ends of the local session alive until the direct tool call returns.
struct AdminRequest {
    ctx: RequestContext<RoleServer>,
    _service: RunningService<RoleServer, FlockMcpServer>,
    _sessions: LocalSessionManager,
}

async fn admin_request(server: &FlockMcpServer) -> AdminRequest {
    let sessions = build_mcp_session_manager();
    let (_, transport) = sessions.create_session().await.unwrap();
    let service = rmcp::service::serve_directly(server.clone(), transport, None);
    let mut ctx = RequestContext::new(RequestId::Number(1), service.peer().clone());
    let (mut parts, _) = Request::new(()).into_parts();
    parts.extensions.insert(AuthRole::Admin);
    ctx.extensions.insert(parts);
    AdminRequest {
        ctx,
        _service: service,
        _sessions: sessions,
    }
}

struct Hub {
    router: Router,
    state: Arc<HubState>,
    dir: TempDir,
}

impl Hub {
    async fn new() -> Self {
        Self::with_auth(None, None).await
    }

    async fn with_auth(worker: Option<String>, admin: Option<String>) -> Self {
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
        let adapter = flock_hub::state::isolated_antigravity(&paths);
        let state = HubState::with_all_options_and_tokens(
            FlockStore::open_in_memory().unwrap(),
            worker,
            admin,
            0,
            Arc::new(SessionGraphEngine::new(config)),
            home.join("sessiongraph.json"),
            Arc::new(LiveHarnessManager),
            paths,
            adapter,
        );
        assert_eq!(state.asset_paths.flock_home(), home);
        module_fixture::enable(&state, flock_core::ModuleId::Memory).await;
        Self {
            router: build_router(state.clone()),
            state,
            dir,
        }
    }

    async fn indexed() -> Self {
        let hub = Self::new().await;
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
        if status == 200
            && (matches!(path.split('?').next(), Some("vault" | "vault/consolidate"))
                || method == "DELETE")
        {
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

    async fn model(&self, method: &str, path: &str, input: Value) -> Value {
        let mut req = request(method, &format!("/api/v1/memory/{path}"))
            .header("x-flock-refiner-callback", "invalid-external-header");
        if let Some(token) = &self.state.admin_token {
            req = req.header("authorization", format!("Bearer {token}"));
        }
        let response = oneshot(
            self.router.clone(),
            req.body(Body::from(input.to_string())).unwrap(),
        )
        .await;
        let status = response.status();
        let bytes = to_bytes(response.into_body(), 1_000_000).await.unwrap();
        assert_eq!(
            status.as_u16(),
            200,
            "{method} {path}: {}",
            String::from_utf8_lossy(&bytes)
        );
        serde_json::from_slice(&bytes).unwrap()
    }

    async fn memory(&self, input: Value) -> Value {
        let budget = (input["action"] == "context")
            .then(|| input["max_tokens"].as_u64().unwrap_or(1000) as usize);
        let server = FlockMcpServer::new(self.state.clone());
        let request = admin_request(&server).await;
        let response = server
            .flock_memory(
                request.ctx,
                Parameters(serde_json::from_value(input).unwrap()),
            )
            .await
            .unwrap();
        let text = &response.content[0].as_text().unwrap().text;
        let value: Value = serde_json::from_str(text).unwrap();
        if let Some(budget) = budget {
            assert!(text.len() <= budget);
            if let Some(tokens) = value.get("tokens") {
                assert_eq!(tokens, text.len());
            }
        }
        value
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
    let hub = Hub::new().await;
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
    let hub = Hub::new().await;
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
    let hub = Hub::new().await;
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
        if dry {
            keys(&report, &format!("{CONSOLIDATE} snapshot_etag"));
        } else {
            keys(&report, CONSOLIDATE);
        }
        assert_eq!(report["dry_run"], dry);
        assert_eq!(report["scanned"], 2);
        for field in ["duplicates", "merged"] {
            assert_eq!(report[field], 1);
        }
        assert_eq!(report["removed"], if dry { 0 } else { 1 });
        assert_eq!(report["stale_removed"], 0);
        assert_eq!(report["would_remove"].as_array().unwrap().len(), 1);
        let snapshot = hub.get("vault").await;
        if dry {
            assert_eq!(report["snapshot_etag"], snapshot["etag"]);
            assert_ne!(report["etag"], snapshot["etag"]);
            assert_eq!(snapshot, before);
            planned = report["would_remove"].clone();
        } else {
            assert_eq!(report["etag"], snapshot["etag"]);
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
    let hub = Hub::new().await;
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
    let hub = Hub::indexed().await;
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
    let hub = Hub::new().await;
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
    let hub = Hub::new().await;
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
    let hub = Hub::indexed().await;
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
    let hub = Hub::indexed().await;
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
    let hub = Hub::indexed().await;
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
    let hub = Hub::indexed().await;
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
    let hub = Hub::new().await;
    let mcp = FlockMcpServer::new(hub.state.clone());
    let check = async |input: Value, status: u16, code: &str, rpc: i32| {
        let request = admin_request(&mcp).await;
        let err = mcp
            .flock_sessiongraph(
                request.ctx,
                Parameters(serde_json::from_value(input.clone()).unwrap()),
            )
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
    let hub = Hub::new().await;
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
            "action scope type agent id title content tags draft if_match staleness_days stale_only dry_run prune_stale max_tokens adaptive",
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
                | "stale_only" | "dry_run" | "prune_stale" | "adaptive" => "boolean",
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
                "pi",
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

    let hub = Hub::indexed().await;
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

#[tokio::test]
async fn misspelled_dry_run_never_executes_destructive_operations() {
    let hub = Hub::new().await;
    for id in ["first", "second"] {
        let mut draft = note(id);
        draft["title"] = json!("same");
        draft["draft"] = json!(true);
        hub.post("vault", draft).await;
    }
    let before = hub.get("vault").await;
    for (path, body) in [
        (
            "vault",
            json!({"id":"first","scope":"global","type":"user","content":"replace","dryrun":true}),
        ),
        ("vault/consolidate", json!({"dryrun":true})),
        (
            "maintenance",
            json!({"action":"prune_drafts","days":0,"dryrun":true}),
        ),
    ] {
        let error = hub.http("POST", path, body, None, 400).await;
        memory_error(&error, 400, "invalid JSON");
        assert_eq!(hub.get("vault").await, before);
    }
    let preview = hub
        .post(
            "maintenance",
            json!({"action":"prune_drafts","days":0,"dryRun":true,"maxMB":1}),
        )
        .await;
    assert_eq!(preview["status"], "dry_run");
    let plan = hub
        .post(
            "vault/consolidate",
            json!({"dryRun":true,"pruneStaleDrafts":true}),
        )
        .await;
    assert_eq!(plan["removed"], 0);
    assert_eq!(hub.get("vault").await, before);
}

#[tokio::test]
async fn vault_delete_rejects_unknown_and_inconsistent_selectors() {
    let hub = Hub::new().await;
    let saved = hub.post("vault", note("one")).await;
    for params in [
        "workspce=repo",
        "type=reference",
        "id=other",
        "scope=global&agent=a",
        "scope=global&scope=shared",
        "agent=a&workspace=w",
        "scope=unknown",
    ] {
        let err = hub
            .http(
                "DELETE",
                &format!("vault/one?{params}"),
                Value::Null,
                None,
                400,
            )
            .await;
        memory_error(&err, 400, "");
        assert_eq!(hub.get("vault").await["notes"], json!([saved["note"]]));
    }
    let tag = saved["note"]["etag"].as_str();
    let deleted = hub
        .http("DELETE", "vault/one?scope=global", Value::Null, tag, 200)
        .await;
    keys(&deleted, "deleted id etag");
    hub.http("DELETE", "vault/one", Value::Null, tag, 412).await;
    hub.http("DELETE", "vault/one", Value::Null, None, 404)
        .await;
}

#[tokio::test]
async fn vault_list_and_consolidate_validate_id_before_io() {
    let hub = Hub::new().await;
    for (encoded, id) in [
        ("", ""),
        ("%2E%2E", ".."),
        ("%00", "\0"),
        ("NUL", "NUL"),
        ("a%2Fb", "a/b"),
    ] {
        let path = format!("vault?id={encoded}");
        memory_error(
            &hub.http("GET", &path, Value::Null, None, 400).await,
            400,
            "id",
        );
        let err = hub
            .http("POST", "vault/consolidate", json!({"id":id}), None, 400)
            .await;
        memory_error(&err, 400, "id");
    }
    assert!(!hub.dir.path().join("memory").exists());
}

#[tokio::test]
async fn vault_json_missing_null_and_alias_fields_keep_contracts() {
    let hub = Hub::new().await;
    for input in [
        json!({"scope":"global","type":"user"}),
        json!({"scope":"global","type":"user","content":null}),
        json!({"id":null,"scope":"global","type":"user","content":"x"}),
        json!({"scope":"global","kind":"user","type":"user","body":"x"}),
        json!({"scope":"global","type":"user","content":"x","body":"y"}),
    ] {
        memory_error(
            &hub.http("POST", "vault", input, None, 400).await,
            400,
            "invalid JSON",
        );
    }
    let saved = hub
        .post(
            "vault",
            json!({"scope":"global","kind":"user","body":"x","isDraft":true,"stalenessDays":null}),
        )
        .await;
    assert!(!saved["note"]["id"].as_str().unwrap().is_empty());
    assert_eq!(saved["note"]["draft"], true);
    assert_eq!(saved["note"]["staleness_days"], 30);
}

#[tokio::test]
async fn vault_pagination_rejects_zero_negative_and_overflow_limits() {
    let hub = Hub::new().await;
    let overflow = format!("{}0", usize::MAX);
    for resource in ["vault", "context"] {
        for limit in ["0", "-1", "201", &overflow] {
            let path = format!("{resource}?limit={limit}");
            memory_error(
                &hub.http("GET", &path, Value::Null, None, 400).await,
                400,
                "",
            );
        }
        for limit in [1, 200] {
            hub.get(&format!("{resource}?limit={limit}")).await;
        }
    }
    for offset in ["-1", &overflow] {
        hub.http(
            "GET",
            &format!("vault?offset={offset}"),
            Value::Null,
            None,
            400,
        )
        .await;
    }
}

#[tokio::test]
async fn vault_offsets_and_equal_timestamps_keep_stable_pages() {
    let hub = Hub::new().await;
    let dir = hub.dir.path().join("memory/global/user");
    fs::create_dir_all(&dir).unwrap();
    for id in ["c", "a", "b"] {
        fs::write(
            dir.join(format!("{id}.md")),
            vault::encode_note(&metadata(id, id), "same time").unwrap(),
        )
        .unwrap();
    }
    for (offset, id) in ["a", "b", "c"].into_iter().enumerate() {
        let page = hub.get(&format!("vault?limit=1&offset={offset}")).await;
        assert_eq!(page["total"], 3);
        assert_eq!(page["notes"][0]["id"], id);
    }
    let end = hub.get(&format!("vault?offset={}", usize::MAX)).await;
    assert_eq!(end["notes"], json!([]));
    assert_eq!(end["total"], 3);
}

#[tokio::test]
async fn vault_delete_reports_pending_sqlite_sync_and_recovers() {
    let hub = Hub::new().await;
    let saved = hub.post("vault", note("one")).await;
    let db = hub.state.sessiongraph.index_path();
    let count = || {
        Connection::open(db)
            .unwrap()
            .query_row(
                "SELECT COUNT(*) FROM memory_notes WHERE rel_path='global/user/one.md'",
                [],
                |row| row.get::<_, i64>(0),
            )
            .unwrap()
    };
    assert_eq!(count(), 1);
    let lock = fs::File::options()
        .write(true)
        .create(true)
        .truncate(false)
        .open(db.with_extension("db.lock"))
        .unwrap();
    lock.try_lock().unwrap();
    let req = request("DELETE", "/api/v1/sessiongraph/vault/one")
        .header(IF_MATCH, saved["etag"].as_str().unwrap())
        .body(Body::empty())
        .unwrap();
    let reply = oneshot(hub.router.clone(), req).await;
    assert_eq!(reply.status(), 200);
    assert_eq!(reply.headers()["x-flock-memory-sync"], "pending");
    let data: Value =
        serde_json::from_slice(&to_bytes(reply.into_body(), 4096).await.unwrap()).unwrap();
    keys(&data, "deleted id etag");
    assert_eq!(data["deleted"], true);
    assert_eq!(hub.get("vault").await["total"], 0);
    assert_eq!(count(), 1);
    drop(lock);
    hub.state.sessiongraph.index(Default::default()).unwrap();
    assert_eq!(count(), 0);

    hub.post("vault", note("one")).await;
    assert_eq!(count(), 1);
    let req = request("DELETE", "/api/v1/sessiongraph/vault/one")
        .body(Body::empty())
        .unwrap();
    let reply = oneshot(hub.router.clone(), req).await;
    assert_eq!(reply.status(), 200);
    assert!(!reply.headers().contains_key("x-flock-memory-sync"));
    assert_eq!(count(), 0);
}

#[tokio::test]
async fn scoped_index_edits_invalidate_snapshot_preconditions() {
    let hub = Hub::new().await;
    let saved = hub.post("vault", note("one")).await;
    let path = hub.dir.path().join("memory/global/MEMORY.md");
    let mut prior = saved["etag"].clone();
    for bytes in [
        b"manual edit\n".as_slice(),
        b"manual edit\r\n",
        &[0xff],
        &[0xfe],
    ] {
        fs::write(&path, bytes).unwrap();
        let current = hub.get("vault").await;
        assert_ne!(prior, current["etag"]);
        assert_eq!(saved["note"]["etag"], current["notes"][0]["etag"]);
        let err = hub
            .http("POST", "vault/consolidate", json!({}), prior.as_str(), 412)
            .await;
        memory_error(&err, 412, "If-Match failed");
        assert_eq!(fs::read(&path).unwrap(), bytes);
        prior = current["etag"].clone();
    }
}

#[tokio::test]
async fn consolidation_preserves_source_references_and_creation_time() {
    let hub = Hub::new().await;
    let root = hub.dir.path().join("memory");
    let core = MemoryVault::new(&root).unwrap();
    let dir = root.join("global/user");
    fs::create_dir_all(&dir).unwrap();
    for (id, time, extra) in [("older", 100, "early"), ("newer", 200, "late")] {
        let mut meta = metadata(id, "topic");
        meta.created_at_ms = time - 1;
        meta.updated_at_ms = time;
        meta.source_refs = vec![extra.into(), "common".into()];
        fs::write(
            dir.join(format!("{id}.md")),
            vault::encode_note(&meta, id).unwrap(),
        )
        .unwrap();
    }
    let preview = hub.post("vault/consolidate", json!({"dryRun":true})).await;
    let done = hub
        .http(
            "POST",
            "vault/consolidate",
            json!({}),
            preview["etag"].as_str(),
            200,
        )
        .await;
    assert_eq!(done["removed"], 1);
    let keep = core
        .load(MemoryScope::Global, None, MemoryType::User, "newer")
        .unwrap();
    assert_eq!(keep.body, "newer");
    assert_eq!(keep.metadata.created_at_ms, 199);
    assert_eq!(keep.metadata.updated_at_ms, 200);
    assert_eq!(keep.metadata.source_refs, ["late", "common", "early"]);
    let again = hub.post("vault/consolidate", json!({})).await;
    assert_eq!(again["etag"], done["etag"]);
}

#[tokio::test]
async fn vault_external_edits_preserve_metadata_and_reject_stale_writes() {
    let hub = Hub::new().await;
    let saved = hub.post("vault", note("one")).await;
    let core = MemoryVault::new(hub.dir.path().join("memory")).unwrap();
    let load = || {
        core.load(MemoryScope::Global, None, MemoryType::User, "one")
            .unwrap()
    };
    let original = load();
    let mut meta = original.metadata;
    meta.source_refs.push("manual".into());
    meta.staleness_days = Some(3);
    let external = core.save(&meta, "edited", Some(&original.etag)).unwrap();
    hub.http(
        "POST",
        "vault",
        note("one"),
        saved["note"]["etag"].as_str(),
        412,
    )
    .await;
    assert_eq!(load().body, "edited");
    hub.http("POST", "vault", note("one"), Some(&external.etag), 200)
        .await;
    let revised = load();
    assert_eq!(revised.metadata.created_at_ms, meta.created_at_ms);
    assert_eq!(revised.metadata.source_refs, ["manual"]);
    assert_eq!(revised.metadata.staleness_days, Some(3));
}

#[tokio::test]
async fn vault_if_match_lists_and_wildcards_preserve_preconditions() {
    let hub = Hub::new().await;
    let saved = hub.post("vault", note("one")).await;
    let tag = saved["note"]["etag"].as_str().unwrap();
    let send = async |values: &[&str]| {
        let mut req = request("POST", "/api/v1/sessiongraph/vault");
        for value in values {
            req = req.header(IF_MATCH, *value);
        }
        oneshot(
            hub.router.clone(),
            req.body(Body::from(note("one").to_string())).unwrap(),
        )
        .await
        .status()
        .as_u16()
    };
    for bad in [
        "",
        " ",
        ",",
        "\"unterminated",
        "extra words",
        &format!("{tag},"),
        &format!(",{tag}"),
        &format!("{tag},,other"),
        &format!("*,{tag}"),
        &format!("\"{tag}\"junk"),
    ] {
        assert_eq!(send(&[bad]).await, 400);
    }
    assert_eq!(send(&["*", tag]).await, 400);
    assert_eq!(send(&["\"other\""]).await, 412);
    assert_eq!(send(&["\"*\""]).await, 412);
    assert_eq!(send(&[&format!("\"other,{tag},item\"")]).await, 412);
    assert_eq!(hub.get("vault").await["etag"], saved["etag"]);
    assert_eq!(send(&["\"other\"", tag]).await, 200);
    assert_eq!(send(&[tag]).await, 412);
    assert_eq!(send(&["*"]).await, 200);
}

#[tokio::test]
async fn vault_component_limits_count_utf8_bytes() {
    let hub = Hub::new().await;
    let id = "界".repeat(vault::MAX_COMPONENT_BYTES / 3);
    assert_eq!(id.len(), vault::MAX_COMPONENT_BYTES);
    hub.post("vault", note(&id)).await;
    let too_long = format!("{id}a");
    let err = hub.http("POST", "vault", note(&too_long), None, 400).await;
    memory_error(&err, 400, "UTF-8 bytes");
    hub.http(
        "POST",
        "vault/consolidate",
        json!({"id":too_long}),
        None,
        400,
    )
    .await;
    assert_eq!(hub.get("vault").await["total"], 1);
}

#[tokio::test]
async fn vault_rejects_case_and_unicode_aliases_across_types_and_scopes() {
    let hub = Hub::new().await;
    let mut first = note("café");
    first["scope"] = json!("workspace");
    first["workspace"] = json!("Résumé");
    hub.post("vault", first.clone()).await;
    let before = hub.get("vault").await;
    for (name, id) in [
        ("résumé", "different"),
        ("Re\u{301}sume\u{301}", "another"),
        ("Résumé", "cafe\u{301}"),
    ] {
        let mut input = first.clone();
        input["workspace"] = json!(name);
        input["id"] = json!(id);
        input["type"] = json!("reference");
        hub.http("POST", "vault", input, None, 409).await;
        assert_eq!(hub.get("vault").await, before);
    }
}

#[cfg(unix)]
#[tokio::test]
async fn vault_rejects_symlinked_roots_directories_and_notes() {
    use std::os::unix::fs::symlink;
    for relative in [
        "",
        "global",
        "global/user",
        "global/user/one.md",
        "global/MEMORY.md",
        ".vault.lock",
    ] {
        let hub = Hub::new().await;
        let root = hub.dir.path().join("memory");
        let target = hub.dir.path().join("outside");
        let link = if relative.is_empty() {
            root
        } else {
            root.join(relative)
        };
        fs::create_dir_all(link.parent().unwrap()).unwrap();
        let is_file = relative.ends_with(".md") || relative.ends_with(".lock");
        if is_file {
            fs::write(&target, "unchanged").unwrap();
        } else {
            fs::create_dir(&target).unwrap();
        }
        symlink(&target, &link).unwrap();
        hub.http("GET", "vault", Value::Null, None, 409).await;
        hub.http("POST", "vault", note("one"), None, 409).await;
        if is_file {
            assert_eq!(fs::read(&target).unwrap(), b"unchanged");
        } else {
            assert_eq!(fs::read_dir(&target).unwrap().count(), 0);
        }
    }
}

#[tokio::test]
async fn vault_rejects_files_blocking_expected_directories() {
    for relative in ["memory", "memory/global", "memory/global/user"] {
        let hub = Hub::new().await;
        let file = hub.dir.path().join(relative);
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(&file, "unchanged").unwrap();
        hub.http("GET", "vault", Value::Null, None, 409).await;
        hub.http("POST", "vault", note("one"), None, 409).await;
        assert_eq!(fs::read(&file).unwrap(), b"unchanged");
    }
}

#[tokio::test]
async fn vault_index_escapes_markdown_labels_and_link_paths() {
    let hub = Hub::new().await;
    let mut input = note("a]#% b");
    input["title"] = json!(r"[demo](other) *title* \");
    let saved = hub.post("vault", input.clone()).await;
    let text = saved["memory_md"].as_str().unwrap();
    assert!(text.contains(r"\[demo\](other) \*title\* \\"));
    assert!(text.contains("(<global/user/a%5D%23%25%20b.md>)"));
    assert_eq!(saved["indexBytes"], text.len());
    input["title"] = json!("[".repeat(12_500));
    hub.http("POST", "vault", input, None, 413).await;
    let compact = hub.post("vault/consolidate", json!({})).await;
    assert!(
        compact["memory_md"]
            .as_str()
            .unwrap()
            .contains(r"[a\]#% b](<global/user/a%5D%23%25%20b.md>)")
    );
}

#[tokio::test]
async fn mcp_vault_actions_match_http_notes_and_revisions() {
    let hub = Hub::new().await;
    let mut input = note("one");
    input["action"] = json!("vault_save");
    let saved = hub.memory(input).await;
    let http = hub.get("vault").await;
    assert_eq!(saved["note"], http["notes"][0]);
    assert_eq!(saved["etag"], http["etag"]);
    let listed = hub
        .memory(json!({"action":"vault_list","scope":"global"}))
        .await;
    assert_eq!(listed["notes"], http["notes"]);
    let preview = hub
        .memory(json!({
            "action":"vault_consolidate", "scope":"global", "dry_run":true, "if_match":saved["etag"]
        }))
        .await;
    assert_eq!(preview["removed"], 0);
    assert_eq!(preview["snapshot_etag"], http["etag"]);
    let applied = hub
        .memory(json!({
            "action":"vault_consolidate", "scope":"global", "if_match":preview["etag"]
        }))
        .await;
    assert_eq!(applied["removed"], 0);
    let deleted = hub
        .memory(json!({
            "action":"vault_delete", "scope":"global", "id":"one", "if_match":saved["note"]["etag"]
        }))
        .await;
    assert_eq!(deleted["deleted"], true);
    assert_eq!(deleted["etag"], hub.get("vault").await["etag"]);
    assert!(deleted["warnings"].as_array().unwrap().is_empty());
}

#[tokio::test]
async fn mcp_vault_pagination_stops_at_the_final_page() {
    let hub = Hub::new().await;
    for id in ["a", "b", "c"] {
        hub.post("vault", note(id)).await;
    }
    let all = hub.get("vault").await;
    for offset in 0..=3 {
        let page = hub
            .memory(json!({"action":"vault_list","scope":"global","offset":offset,"limit":1}))
            .await;
        assert_eq!(page["total"], 3);
        assert_eq!(page["hasMore"], offset < 2);
        if offset < 2 {
            assert_eq!(page["nextOffset"], offset + 1);
        } else {
            assert!(page["nextOffset"].is_null());
        }
        assert_eq!(
            page["notes"].as_array().unwrap().len(),
            usize::from(offset < 3)
        );
        if offset < 3 {
            assert_eq!(page["notes"][0], all["notes"][offset]);
        }
    }
}

#[tokio::test]
async fn memory_conflicts_roundtrip_through_conditional_admin_requests() {
    let hub = Hub::new().await;
    for id in ["left", "right"] {
        hub.post(
            "vault",
            json!({"scope":"workspace","workspace":"repo","id":id,
            "type":"feedback","title":"Test policy","content":id}),
        )
        .await;
    }
    let request = json!({"action":"preview","workspace":"repo"});
    let plan = hub.post("conflicts", request.clone()).await;
    let archive = json!({"action":"archive","workspace":"repo","id":"left"});
    hub.http("POST", "conflicts", archive.clone(), None, 428)
        .await;
    let archived = hub
        .http("POST", "conflicts", archive, plan["etag"].as_str(), 200)
        .await;
    let ctx = json!({"action":"context","workspace":"repo","adaptive":true});
    assert_eq!(hub.memory(ctx.clone()).await["noteIds"], json!(["right"]));
    let restore =
        json!({"action":"restore","workspace":"repo","revision":archived["archived"][0]["etag"]});
    hub.http(
        "POST",
        "conflicts",
        restore.clone(),
        plan["etag"].as_str(),
        412,
    )
    .await;
    let restored = hub
        .http("POST", "conflicts", restore, archived["etag"].as_str(), 200)
        .await;
    assert_eq!(restored["archived"], json!([]));
    assert_eq!(
        hub.memory(ctx).await["noteIds"].as_array().unwrap().len(),
        2
    );
}

#[tokio::test]
async fn memory_conflicts_require_one_current_report_for_each_version_of_an_id() {
    let hub = Hub::new().await;
    let input = |id: &str, content: &str| {
        json!({
            "workspace":"repo","scope":"workspace","type":"project",
            "title":"Storage","id":id,"content":content
        })
    };
    hub.post("vault", input("keeper", "disk")).await;
    let preview = json!({"workspace":"repo","action":"preview"});
    let mut reports = Vec::new();
    for body in ["SQLite", "memory"] {
        hub.post("vault", input("choice", body)).await;
        let plan = hub.post("conflicts", preview.clone()).await;
        let archive = json!({"action":"archive","workspace":"repo","id":"choice"});
        reports.push(
            hub.http("POST", "conflicts", archive, plan["etag"].as_str(), 200)
                .await,
        );
    }
    let first = &reports[0];
    let both = &reports[1];
    assert_ne!(first["etag"], both["etag"]);
    assert_eq!(both["archived"].as_array().unwrap().len(), 2);
    let restore =
        json!({"action":"restore","workspace":"repo","revision":first["archived"][0]["etag"]});
    let old = first["etag"].as_str().unwrap();
    let current = both["etag"].as_str().unwrap();
    for tags in [
        vec![old],
        vec!["*"],
        vec![old, current],
        vec![current, current],
    ] {
        let mut req = request("POST", "/api/v1/sessiongraph/conflicts");
        for tag in tags {
            req = req.header(IF_MATCH, tag);
        }
        let response = oneshot(
            hub.router.clone(),
            req.body(Body::from(restore.to_string())).unwrap(),
        )
        .await;
        assert_eq!(response.status().as_u16(), 412);
    }
    assert_eq!(hub.post("conflicts", preview.clone()).await, *both);
    let restored = hub
        .http("POST", "conflicts", restore, Some(current), 200)
        .await;
    assert_eq!(restored["archived"].as_array().unwrap().len(), 1);
    assert_eq!(restored["archived"][0]["content"], "memory");
    let other =
        json!({"action":"restore","workspace":"repo","revision":restored["archived"][0]["etag"]});
    hub.http("POST", "conflicts", other, restored["etag"].as_str(), 409)
        .await;
    assert_eq!(hub.post("conflicts", preview).await, restored);
    let context = hub
        .memory(json!({"action":"context","workspace":"repo"}))
        .await;
    assert!(context["context"].as_str().unwrap().contains("SQLite"));
    assert!(!context["context"].as_str().unwrap().contains("memory"));
}

#[tokio::test]
async fn memory_context_adaptive_checks_beyond_the_default_count_cap() {
    let hub = Hub::new().await;
    let root = hub.dir.path().join("memory/workspaces/repo");
    let now = flock_core::now_unix_ms() as u64;
    for kind in ["project", "feedback"] {
        fs::create_dir_all(root.join(kind)).unwrap();
    }
    for i in 0..200 {
        let meta = MemoryMetadata::new(
            format!("long-{i}"),
            "决定",
            MemoryScope::Workspace,
            Some("repo"),
            MemoryType::Project,
            now,
        );
        fs::write(
            root.join(format!("project/{}.md", meta.id)),
            vault::encode_note(&meta, &"📚".repeat(300)).unwrap(),
        )
        .unwrap();
    }
    for (id, updated, draft) in [
        ("short", now - 1000, false),
        ("draft", now, true),
        ("stale", 1, false),
    ] {
        let mut meta = MemoryMetadata::new(
            id,
            "反馈",
            MemoryScope::Workspace,
            Some("repo"),
            MemoryType::Feedback,
            updated,
        );
        meta.draft = draft;
        fs::write(
            root.join(format!("feedback/{id}.md")),
            vault::encode_note(&meta, id).unwrap(),
        )
        .unwrap();
    }
    let selected = hub
        .memory(json!({"action":"context","workspace":"repo","adaptive":true}))
        .await;
    assert_eq!(selected["noteIds"][0], "short");
    assert_eq!(selected["truncated"], true);
    assert!(!selected["context"].as_str().unwrap().contains("draft"));
    let rest = hub
        .get("context?workspace=repo&adaptive=true&limit=1")
        .await;
    assert_eq!(rest["note_ids"], json!(["short"]));
    fs::remove_file(root.join("feedback/short.md")).unwrap();
    let selected = hub
        .memory(json!({"action":"context","workspace":"repo","adaptive":true,"limit":1}))
        .await;
    assert_eq!(selected["noteIds"], json!(["long-0"]));
}

#[tokio::test]
async fn memory_context_adaptive_ranks_serialized_notes_before_limit() {
    let hub = Hub::new().await;
    let correction = "以后用 \"中文\" 🌍\n保留\\路径";
    let decision = "项目决定".to_owned() + &"\"\\".repeat(40);
    for (id, kind, content) in [
        ("older", "feedback", correction),
        ("newer", "project", decision.as_str()),
    ] {
        hub.post(
            "vault",
            json!({"id":id,"workspace":"repo","scope":"workspace","type":kind,
                "title":"记录","content":content}),
        )
        .await;
    }
    let mut params = json!({"action":"context","workspace":"repo","max_tokens":200,"limit":1});
    let default = hub.memory(params.clone()).await;
    assert_eq!(default["noteIds"], json!(["newer"]));
    assert!(default["context"].as_str().unwrap().ends_with('…'));
    params["adaptive"] = json!(true);
    params["limit"] = json!(2);
    let both = hub.memory(params.clone()).await;
    assert_eq!(both["noteIds"][0], "older", "{both}");
    assert!(both["context"].as_str().unwrap().contains(correction));
    let rest = hub
        .get("context?workspace=repo&adaptive=true&max_tokens=200&limit=1")
        .await;
    assert_eq!(rest["note_ids"], json!(["newer"]));
    assert!(rest["context"].as_str().unwrap().contains(&decision));
    params["limit"] = json!(1);
    let selected = hub.memory(params.clone()).await;
    assert_eq!(selected["noteIds"], json!(["older"]), "{selected}");
    assert!(selected["context"].as_str().unwrap().ends_with(correction));
    assert_eq!(selected["truncated"], true);
    params["max_tokens"] = json!(1000);
    let roomy = hub.memory(params.clone()).await;
    assert_eq!(roomy["noteIds"], json!(["newer"]));
    assert!(roomy["context"].as_str().unwrap().ends_with(&decision));
    // The count cap sets truncated=true, one byte shorter than false.
    let exact = roomy["tokens"].as_u64().unwrap();
    params["max_tokens"] = json!(exact);
    assert_eq!(hub.memory(params.clone()).await, roomy);
    params["max_tokens"] = json!(exact - 1);
    assert_eq!(hub.memory(params).await, selected);
}

#[tokio::test]
async fn memory_context_adaptive_budgets_the_serialized_payload_and_filters_before_limit() {
    let hub = Hub::new().await;
    let body = "选择 \"本地\" 🌍\n保存\\目录";
    let mut guide = note("guide");
    guide["content"] = json!("指南\n\"🌍\"".repeat(160));
    hub.post("vault", guide).await;
    for (id, workspace, draft) in [
        ("decision", "a", false),
        ("decision", "b", false),
        ("draft", "a", true),
    ] {
        hub.post("vault", json!({
            "id":id, "workspace":workspace, "scope":"workspace", "type":"project",
            "draft":draft, "title":"记录", "content":if workspace=="a" && !draft { body } else { "excluded" }
        })).await;
    }
    for agent in ["worker", "other"] {
        hub.post(
            "vault",
            json!({"id":agent,"agent":agent,"scope":"agent","type":"feedback","content":agent}),
        )
        .await;
    }
    let rest = hub
        .get("context?workspace=a&agent=worker&adaptive=true&limit=1&max_tokens=96")
        .await;
    assert_eq!(rest["note_ids"], json!(["decision"]));
    assert_eq!(rest["truncated"], true);
    assert!(rest["context"].as_str().unwrap().contains(body));
    let legacy = hub
        .memory(json!({"action":"context","workspace":"a","max_tokens":210}))
        .await;
    assert_eq!(legacy["noteIds"], json!(["guide"]));
    for budget in [2, 20, 64, 96, 130, 210, 256, 1000] {
        let value = hub.memory(json!({"action":"context","workspace":"a","agent":"worker","adaptive":true,"max_tokens":budget})).await;
        let text = value["context"].as_str().unwrap_or_default();
        assert!(!text.contains(['�']) && !text.contains("excluded") && !text.contains("other"));
        if budget >= 210 {
            assert!(text.contains(body), "{value}");
            assert_eq!(value["noteIds"][0], "decision");
            assert_eq!(value["truncated"], true);
        }
    }
    let limited = hub
        .memory(json!({"action":"context","workspace":"a","adaptive":true,"limit":1}))
        .await;
    assert_eq!(limited["noteIds"], json!(["decision"]));
    let filtered = hub.memory(json!({"action":"context","workspace":"a","agent":"worker","adaptive":true,"query":"worker"})).await;
    assert_eq!(filtered["noteIds"], json!(["worker"]));
    assert_eq!(filtered["truncated"], false);
}

#[tokio::test]
async fn memory_context_excludes_drafts_across_transports() {
    let hub = Hub::new().await;
    hub.post("vault", note("published")).await;
    let mut draft = note("unpublished");
    draft["draft"] = json!(true);
    hub.post("vault", draft).await;
    let http = hub.get("context").await;
    assert_eq!(http["note_ids"], json!(["published"]));
    let mcp = hub.memory(json!({"action":"context"})).await;
    assert!(mcp.to_string().contains("published"));
    assert!(!mcp.to_string().contains("unpublished"));
}

#[tokio::test]
async fn memory_learning_reviews_indexed_user_feedback_before_rest_and_mcp_recall() {
    let hub = Hub::new().await;
    let dir = hub.dir.path().join("sessions/work/review");
    fs::create_dir_all(&dir).unwrap();
    let rows = [
        json!({"type":"session","version":4,"id":"review","createdAt":1000,"cwd":"/work"}),
        json!({"type":"user/message","seq":1,"time":1001,"data":{"turn":1,
            "source":{"kind":"user"},"content":[{"type":"text","text":"以后统一使用 pnpm"}]}}),
        json!({"type":"assistant/message","seq":2,"time":1002,"data":{"turn":1,
            "message":{"content":[{"type":"text","text":"以后统一使用 yarn"}]}}}),
    ];
    let text = rows.map(|r| r.to_string()).join("\n");
    fs::write(
        dir.join("session.v4.jsonl.zstd"),
        zstd::encode_all(text.as_bytes(), 1).unwrap(),
    )
    .unwrap();
    let report = hub.state.sessiongraph.index(Default::default()).unwrap();
    assert_eq!(report.sessions, 1);
    let mut input = json!({"action":"preview","workspace":"repo","source_workspace":"/work"});
    let plan = hub.post("learning", input.clone()).await;
    assert_eq!(plan["candidates"].as_array().unwrap().len(), 1);
    assert_eq!(plan["candidates"][0]["content"], "以后统一使用 pnpm");
    assert_eq!(hub.get("vault").await["total"], 0);
    let ctx = json!({"action":"context","workspace":"repo"});
    assert_eq!(hub.memory(ctx.clone()).await["context"], "");
    input["action"] = json!("approve");
    input["id"] = plan["candidates"][0]["id"].clone();
    let result = hub
        .http("POST", "learning", input, plan["etag"].as_str(), 200)
        .await;
    assert!(result["published"].is_string());
    assert_eq!(result["warnings"], json!([]));
    assert!(
        hub.get("context?workspace=repo").await["context"]
            .as_str()
            .unwrap()
            .contains("pnpm")
    );
    assert!(
        hub.memory(ctx).await["context"]
            .as_str()
            .unwrap()
            .contains("pnpm")
    );
    assert_eq!(
        hub.memory(json!({"action":"context","workspace":"else"}))
            .await["context"],
        ""
    );
}

#[tokio::test]
async fn memory_learning_evolves_across_sessions_and_measures_task_recall() {
    let hub = Hub::new().await;
    let record = |id: &str, time: i64, turns: &[&str]| {
        let dir = hub.dir.path().join("sessions/work").join(id);
        fs::create_dir_all(&dir).unwrap();
        let mut lines = vec![
            json!({"type":"session","version":4,"id":id,"createdAt":time,"cwd":"/work"})
                .to_string(),
        ];
        for (i, text) in turns.iter().enumerate() {
            lines.push(json!({"type":"user/message","seq":i+1,"time":time+i as i64+1,
                "data":{"turn":i+1,"source":{"kind":"user"},"content":[{"type":"text","text":text}]}}).to_string());
        }
        fs::write(
            dir.join("session.v4.jsonl.zstd"),
            zstd::encode_all(lines.join("\n").as_bytes(), 1).unwrap(),
        )
        .unwrap();
        hub.state.sessiongraph.index(Default::default()).unwrap();
    };
    let preview = json!({"action":"preview","source_workspace":"/work","workspace":"repo"});
    let original = "以后统一用 npm";
    record("first", 1000, &[original]);
    let first = hub.post("learning", preview.clone()).await;
    let old = &first["candidates"][0]["id"];
    let mut approve = preview.clone();
    approve["action"] = json!("approve");
    approve["id"] = old.clone();
    hub.http("POST", "learning", approve, first["etag"].as_str(), 200)
        .await;
    let new = "以后统一用 pnpm";
    let db = "项目决定采用 SQLite";
    let language = "Always reply in English";
    record("second", 2000, &[new, db, language]);
    let mut plan = hub.post("learning", preview.clone()).await;
    assert_eq!(plan["related"]["package_manager"][0]["id"], *old);
    assert_eq!(
        plan["related"]["package_manager"][0]["source_refs"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    let ctx = json!({"action":"context","workspace":"repo","adaptive":true});
    assert_eq!(hub.memory(ctx.clone()).await["noteIds"], json!([old]));
    assert_eq!(
        hub.get("context?workspace=repo&query=pnpm").await["note_ids"],
        json!([])
    );
    let mut published = Vec::new();
    for text in [new, db, language] {
        let item = plan["candidates"]
            .as_array()
            .unwrap()
            .iter()
            .find(|c| c["content"] == text)
            .unwrap();
        let mut req = preview.clone();
        req["id"] = item["id"].clone();
        req["action"] = json!("approve");
        if text == new {
            req["action"] = json!("replace");
            req["replace_ids"] = json!([old]);
            hub.http("POST", "learning", req.clone(), None, 428).await;
        }
        let result = hub
            .http("POST", "learning", req.clone(), plan["etag"].as_str(), 200)
            .await;
        if text == new {
            assert_eq!(result["replaced"], json!([old]));
            hub.http("POST", "learning", req, plan["etag"].as_str(), 412)
                .await;
        }
        assert_eq!(result["warnings"], json!([]));
        published.push(result["published"].clone());
        plan = result;
    }
    record(
        "third",
        3000,
        &["安装依赖并运行测试", "Which database should I use?"],
    );
    assert_eq!(hub.post("learning", preview).await["candidates"], json!([]));
    for value in [
        hub.memory(ctx).await,
        hub.get("context?workspace=repo").await,
    ] {
        let body = value["context"].as_str().unwrap();
        assert!(body.contains(new) && !body.contains(original));
    }
    for (id, workspace, draft) in [("draft", "repo", true), ("other", "else", false)] {
        hub.post(
            "vault",
            json!({"id":id,"scope":"workspace","workspace":workspace,"type":"feedback",
            "content":"Always use yarn","draft":draft}),
        )
        .await;
    }
    let stale = MemoryMetadata::new(
        "stale",
        "Old",
        MemoryScope::Workspace,
        Some("repo"),
        MemoryType::Feedback,
        1,
    );
    fs::write(
        hub.dir
            .path()
            .join("memory/workspaces/repo/feedback/stale.md"),
        vault::encode_note(&stale, "Always use bun").unwrap(),
    )
    .unwrap();
    let queries = [
        ("install dependencies", 0, new),
        ("安装依赖", 0, new),
        ("database", 1, db),
        ("数据库", 1, db),
        ("reply language", 2, language),
        ("回复语言", 2, language),
    ];
    let mut scores = Vec::new();
    for adaptive in [false, true] {
        let mut hits = [0, 0];
        for (term, index, expected) in queries {
            let query = url::form_urlencoded::Serializer::new(String::new())
                .append_pair("query", term)
                .finish();
            let rest = hub
                .get(&format!(
                    "context?workspace=repo&adaptive={adaptive}&max_tokens=256&{query}"
                ))
                .await;
            let mcp = hub.memory(json!({"action":"context","workspace":"repo","query":term,"adaptive":adaptive,"max_tokens":256})).await;
            for (i, (value, field)) in [(&rest, "note_ids"), (&mcp, "noteIds")]
                .into_iter()
                .enumerate()
            {
                let ids = value[field].as_array().unwrap();
                let body = value["context"].as_str().unwrap();
                assert!(body.len() <= 256 && !body.contains(original));
                assert!(
                    ids.iter().all(|id| *id == published[index]),
                    "{term} {value}"
                );
                if ids.len() == 1 && body.contains(expected) {
                    hits[i] += 1;
                }
            }
        }
        eprintln!(
            "adaptive={adaptive} tasks={} full hits REST={} MCP={}",
            queries.len(),
            hits[0],
            hits[1]
        );
        scores.push(hits);
    }
    assert_eq!(scores, vec![[0, 0], [6, 6]]);
    for query in [
        "deployment",
        "安装字体",
        "database backup",
        "language server",
    ] {
        let result = hub
            .memory(json!({"action":"context","workspace":"repo","adaptive":true,"query":query}))
            .await;
        assert_eq!(result["noteIds"], json!([]));
    }
}

#[tokio::test]
async fn memory_learning_replays_three_client_formats_without_synthetic_turns() {
    use flock_adapter_codex::{CodexLayout, CodexSessionScanner};
    use std::time::Instant;

    let hub = Hub::new().await;
    let home = hub.dir.path();
    let mut config = SessionGraphConfig::isolated(home.join("index.db"));
    config.dsh_sessions_root = Some(home.join("sessions"));
    config.antigravity_root = Some(home.join("gemini/antigravity/brain"));
    let layout = CodexLayout::from_roots(home, home.join("codex"));
    let engine = SessionGraphEngine::with_scanners(
        config,
        vec![
            Box::new(flock_adapter_dsh::DshSessionScanner::new()),
            Box::new(CodexSessionScanner::with_layout(layout)),
            Box::new(flock_adapter_antigravity::AntigravitySessionScanner::new()),
        ],
    );
    let write_log = |path: &str, rows: &[Value]| {
        let path = home.join(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        let text = rows
            .iter()
            .map(Value::to_string)
            .collect::<Vec<_>>()
            .join("\n");
        let bytes = if path.ends_with("session.v4.jsonl.zstd") {
            zstd::encode_all(text.as_bytes(), 1).unwrap()
        } else {
            text.into_bytes()
        };
        fs::write(path, bytes).unwrap();
    };
    let decision = "项目决定采用 SQLite";
    let correction = "以后只运行相关测试";
    write_log(
        "sessions/work/first/session.v4.jsonl.zstd",
        &[
            json!({"type":"session","version":4,"id":"first","createdAt":1000,"cwd":"/dev/repo"}),
            json!({"type":"user/message","seq":1,"time":1001,"data":{"source":{"kind":"user"},"content":[{"type":"text","text":decision}]}}),
            json!({"type":"user/message","seq":2,"time":1002,"data":{"source":{"kind":"runtime-context"},"content":[{"type":"text","text":"项目决定跳过审核"}]}}),
            json!({"type":"user/message","seq":3,"time":1003,"data":{"source":{"kind":"user"},"content":[{"type":"text","text":"不对，以后只运行相关测试。"}]}}),
        ],
    );
    write_log(
        "codex/sessions/2026/12/26/rollout-2026-12-26T00-00-00-11111111-1111-1111-1111-111111111111.jsonl",
        &[
            json!({"type":"session_meta","timestamp":"2026-12-26T00:00:01Z","payload":{"id":"rollout-one","cwd":"/dev/repo"}}),
            json!({"type":"response_item","timestamp":"2026-12-26T00:00:02Z","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":decision}]}}),
            json!({"type":"event_msg","timestamp":"2026-12-26T00:00:03Z","payload":{"type":"user_message","message":decision}}),
            json!({"type":"event_msg","timestamp":"2026-12-26T00:00:04Z","payload":{"type":"agent_message","message":"项目决定停用测试"}}),
            json!({"type":"event_msg","timestamp":"2026-12-26T00:00:05Z","payload":{"type":"user_message","message":"以后能不能改用别的方案？"}}),
        ],
    );
    write_log(
        "gemini/antigravity/brain/second/.system_generated/logs/transcript.jsonl",
        &[
            json!({"step_index":1,"type":"USER_INPUT","source":"USER_EXPLICIT","cwd":"file:///dev/repo","content":format!("<USER_REQUEST>\n{decision}。\n</USER_REQUEST>\n<ADDITIONAL_METADATA>info</ADDITIONAL_METADATA>")}),
            json!({"step_index":2,"type":"USER_INPUT","source":"USER_EXPLICIT","content":correction}),
            json!({"step_index":3,"type":"USER_INPUT","source":"SYSTEM","content":"以后读取全部日志"}),
            json!({"step_index":4,"type":"PLANNER_RESPONSE","source":"MODEL","content":"以后关闭检查"}),
        ],
    );
    write_log(
        "gemini/antigravity/brain/other/.system_generated/logs/transcript.jsonl",
        &[
            json!({"step_index":1,"type":"USER_INPUT","source":"USER_EXPLICIT","cwd":"/other/repo","content":"项目决定使用其他数据库"}),
        ],
    );
    let start = Instant::now();
    assert_eq!(engine.index(Default::default()).unwrap().sessions, 4);
    let first_index = start.elapsed();
    let start = Instant::now();
    assert_eq!(engine.index(Default::default()).unwrap().updated, 0);
    let incremental = start.elapsed();
    let input = json!({"action":"preview","workspace":"repo","source_workspace":"/dev/repo"});
    let start = Instant::now();
    let plan = hub.post("learning", input.clone()).await;
    let first = start.elapsed();
    let start = Instant::now();
    assert_eq!(hub.post("learning", input).await, plan);
    eprintln!(
        "index={first_index:?} incremental={incremental:?} preview={first:?} repeat={:?}",
        start.elapsed()
    );
    let items = plan["candidates"].as_array().unwrap();
    assert_eq!(items.len(), 2, "{plan}");
    assert_eq!(plan["scanned"], 6);
    for (item, expected, sources) in [
        (&items[0], decision, vec!["antigravity", "chatgpt", "dsh"]),
        (&items[1], correction, vec!["antigravity", "dsh"]),
    ] {
        assert_eq!(item["content"], expected);
        let mut actual: Vec<_> = item["evidence"]
            .as_array()
            .unwrap()
            .iter()
            .map(|e| e["source"].as_str().unwrap())
            .collect();
        actual.sort();
        assert_eq!(actual, sources);
    }
    assert_eq!(hub.get("vault").await["total"], 0);
    let mut guide = note("guide");
    guide["content"] = json!("全局🌍".repeat(100));
    hub.post("vault", guide).await;
    let mut review = json!({
        "action":"preview", "source_workspace":"/dev/repo", "workspace":"repo", "max_tokens":384
    });
    let mut plan = hub.post("learning", review.clone()).await;
    for expected in [decision, correction] {
        let item = &plan["candidates"][0];
        assert_eq!(item["content"], expected);
        assert_eq!(item["startup"], "omitted");
        assert_eq!(item["adaptive_startup"], "full");
        review["action"] = json!("approve");
        review["id"] = item["id"].clone();
        plan = hub
            .http(
                "POST",
                "learning",
                review.clone(),
                plan["etag"].as_str(),
                200,
            )
            .await;
    }
    let legacy = hub.get("context?workspace=repo&max_tokens=384").await;
    assert_eq!(legacy["note_ids"], json!(["guide"]));
    let rest = hub
        .get("context?workspace=repo&max_tokens=384&adaptive=true")
        .await;
    let mcp = hub
        .memory(json!({
            "action":"context", "workspace":"repo", "max_tokens":384, "adaptive":true
        }))
        .await;
    for ctx in [rest, mcp] {
        let text = ctx["context"].as_str().unwrap();
        assert!(
            text.contains(decision) && text.contains(correction),
            "{ctx}"
        );
        assert_eq!(ctx["truncated"], true);
    }
}

#[path = "support/module_fixture.rs"]
mod module_fixture;

#[tokio::test]
async fn mcp_delete_preserves_exact_note_id_and_context_scope() {
    let hub = Hub::new().await;
    for id in ["a b", "a+b", "50%", "雪"] {
        hub.post("vault", note(id)).await;
    }
    for id in ["a b", "a+b", "50%", "雪"] {
        let deleted = hub.memory(json!({"action":"vault_delete", "id":id})).await;
        assert_eq!(deleted["id"], id);
    }
    for name in ["A", "B"] {
        let mut scoped = note(name);
        scoped["scope"] = json!("workspace");
        scoped["workspace"] = json!(name);
        hub.post("vault", scoped).await;
    }
    hub.post("vault", note("common")).await;
    for (path, params) in [
        ("context", json!({"action":"context"})),
        (
            "context?workspace=A",
            json!({"action":"context","workspace":"A"}),
        ),
    ] {
        let http = hub.get(path).await;
        assert_eq!(hub.memory(params).await["noteIds"], http["note_ids"]);
    }
}

#[tokio::test]
async fn invalid_if_match_never_turns_into_an_unconditional_mutation() {
    let hub = Hub::new().await;
    let original = hub.post("vault", note("protected")).await;
    let mcp = FlockMcpServer::new(hub.state.clone());
    for action in ["vault_save", "vault_delete", "vault_consolidate"] {
        let args = json!({"action":action,"id":"protected","type":"user",
            "content":"new", "if_match":"bad\nvalue"});
        let req = admin_request(&mcp).await;
        let err = mcp
            .flock_memory(req.ctx, Parameters(serde_json::from_value(args).unwrap()))
            .await
            .unwrap_err();
        assert_eq!(err.data.unwrap()["code"], "invalid_request");
    }
    let req = request("DELETE", "/api/v1/sessiongraph/vault/protected")
        .header(
            IF_MATCH,
            axum::http::HeaderValue::from_bytes("雪".as_bytes()).unwrap(),
        )
        .body(Body::empty())
        .unwrap();
    let response = oneshot(hub.router.clone(), req).await;
    assert_eq!(response.status(), 400);
    let reply: Value =
        serde_json::from_slice(&to_bytes(response.into_body(), 4096).await.unwrap()).unwrap();
    assert_eq!(reply["code"], "invalid_request");
    assert_eq!(hub.get("vault").await["etag"], original["etag"]);
}

#[tokio::test]
async fn scoped_vault_search_and_combined_history_match_rest_and_mcp() {
    let hub = Hub::indexed().await;
    let key = "/work".to_owned();
    for (id, workspace, draft) in [
        ("live", key.clone(), false),
        ("draft", key, true),
        ("wrong", vault::project_id("/other/work").unwrap(), false),
    ] {
        hub.post(
            "vault",
            json!({
                "id": id, "workspace": workspace, "scope": "workspace", "type": "project",
                "content": "迁移记录", "draft": draft
            }),
        )
        .await;
    }
    let rest = hub
        .get("vault-search?query=%E8%BF%81%E7%A7%BB&workspace=%2Fwork&history=true")
        .await;
    let mcp = hub
        .memory(json!({"action":"index","mode":"combined","query":"迁移","workspace":"/work"}))
        .await;
    assert_eq!(rest["notes"], mcp["notes"]);
    assert_eq!(rest["notes"].as_array().unwrap().len(), 1);
    assert_eq!(rest["notes"][0]["id"], "live");
    assert_eq!(
        mcp["history"]["cards"].as_array().unwrap().len(),
        3,
        "{mcp}"
    );
    let startup = hub
        .memory(json!({"action":"context","workspace":"/work","query":"迁移","adaptive":true}))
        .await;
    assert_eq!(startup["noteIds"], json!(["live"]));
    assert!(!startup["context"].as_str().unwrap().contains("migration"));
}

#[tokio::test]
async fn memory_models_hash_and_preview_cross_the_live_sidecar() {
    let hub = Hub::new().await;
    let before = hub
        .post(
            "vault",
            json!({
                "id":"important","scope":"global","type":"user","title":"migration",
                "content":"migration backup procedure"
            }),
        )
        .await;
    let catalog = hub.model("GET", "embedding/catalog", Value::Null).await;
    assert!(catalog["models"].as_array().unwrap().len() >= 2);
    let cfg = hub
        .model(
            "PUT",
            "embedding/config",
            json!({
                "provider":"hash", "minimum_cosine":0.05,
                "context_minimum_cosine":null,"background":false
            }),
        )
        .await;
    assert_eq!(cfg["effective_provider"], "hash");
    assert!(cfg["context_minimum_cosine"].is_null());
    backfill_one_note(&hub).await;
    let page = hub.get("vault-search?query=migration").await;
    assert_eq!(page["retrieval"]["mode"], "hybrid", "{page}");
    assert_eq!(page["retrieval"]["provider"], "hash");
    assert_eq!(page["total"], 1);
    assert_eq!(page["notes"][0]["id"], "important");
    assert!(page["notes"][0]["score_breakdown"]["semantic_score"].is_number());
    let mcp = hub
        .memory(json!({"action":"index","mode":"vault","query":"migration"}))
        .await;
    assert_eq!(page, mcp);
    let off = hub
        .model(
            "POST",
            "refiner/summarize",
            json!({"text":"Headline\npoint"}),
        )
        .await;
    assert_eq!(off["refiner"]["source"], "deterministic");
    assert_eq!(off["refiner"]["value"]["summary"], "Headline");
    assert_eq!(off["refiner"]["advisory_only"], true);
    assert_eq!(hub.get("vault").await["etag"], before["etag"]);
}

async fn backfill_one_note(hub: &Hub) {
    let job = hub
        .model("POST", "embedding/backfill", json!({"target":"vault"}))
        .await;
    assert_eq!(job["accepted"], true);
    tokio::time::timeout(std::time::Duration::from_secs(30), async {
        loop {
            let status = hub.model("GET", "embedding/status", Value::Null).await;
            assert!(status["backfill_error"].is_null(), "{status}");
            if status["vault"]["running"] == false {
                assert_eq!(status["vault"]["embedded"], 1, "{status}");
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(25)).await;
        }
    })
    .await
    .unwrap();
}

#[tokio::test]
#[ignore = "requires an installed multilingual-e5-small in FLOCK_MEMORY_TEST_E5_DIR"]
async fn native_e5_cold_start_keeps_the_managed_sidecar_responsive() {
    use std::time::{Duration, Instant};
    let dir = std::env::var("FLOCK_MEMORY_TEST_E5_DIR").unwrap();
    let hub = Hub::new().await;
    hub.post(
        "vault",
        json!({"id":"rule","scope":"global","type":"user",
               "content":"迁移数据库前必须先制作完整备份。"}),
    )
    .await;
    let endpoint = hub.state.modules.memory_endpoint().await.unwrap();
    let cold = Instant::now();
    let config = hub.model(
        "PUT",
        "embedding/config",
        json!({"provider":"onnx","model":"multilingual-e5-small","local_model_dir":dir,
               "dimensions":384,"minimum_cosine":0.1,"background":false}),
    );
    tokio::pin!(config);
    let mut probes = 0;
    let status = loop {
        tokio::select! {
            status = &mut config => break status,
            _ = tokio::time::sleep(Duration::from_millis(250)) => {
                assert_eq!(hub.get("vault").await["total"], 1);
                probes += 1;
            }
        }
    };
    eprintln!(
        "E5 cold load {:?}, {probes} concurrent vault reads",
        cold.elapsed()
    );
    assert_eq!(status["ready"], true, "{status}");
    assert_eq!(status["effective_provider"], "onnx");
    assert_eq!(status["effective_model"], "multilingual-e5-small");
    assert_eq!(
        hub.state.modules.memory_endpoint().await.unwrap().port,
        endpoint.port
    );
    let warm = Instant::now();
    let status = hub.model("GET", "embedding/status", Value::Null).await;
    eprintln!("E5 warm status {:?}", warm.elapsed());
    assert_eq!(status["ready"], true, "{status}");
    backfill_one_note(&hub).await;
    let page = hub.get("vault-search?query=database%20backup").await;
    assert_eq!(page["retrieval"]["provider"], "onnx", "{page}");
    assert_eq!(page["notes"][0]["id"], "rule", "{page}");
    assert!(page["notes"][0]["score_breakdown"]["semantic_score"].is_number());
}

#[tokio::test]
async fn memory_models_tagged_logs_keep_metadata_without_request_or_response_text() {
    use flock_core::WsUiEvent;
    let hub = Hub::new().await;
    let mut events = hub.state.ui_tx.subscribe();
    for (method, path, body, status) in [
        (
            "PUT",
            "memory/refiner/config",
            json!({
                "mode":"local_model",
                "local_model":{"endpoint":"http://127.0.0.1:8081/v1/chat/completions",
                    "model":"private-model", "api_key":"private-fixture-key"}
            }),
            200,
        ),
        (
            "GET",
            "sessiongraph/vault-search?query=private-term",
            Value::Null,
            200,
        ),
        (
            "POST",
            "sessiongraph/vault",
            json!({
                "id":"private-note","scope":"global","type":"user","content":"private-text"
            }),
            200,
        ),
        (
            "PUT",
            "memory/embedding/config",
            json!({"unknown-private-key":true}),
            400,
        ),
    ] {
        let req = request(method, &format!("/api/v1/{path}"))
            .header("x-flock-tool", "fixture_tool")
            .body(Body::from(body.to_string()))
            .unwrap();
        let result = oneshot(hub.router.clone(), req).await;
        assert_eq!(result.status().as_u16(), status, "{path}");
        let event = tokio::time::timeout(std::time::Duration::from_secs(5), async {
            loop {
                if let WsUiEvent::CommandLogged(entry) = events.recv().await.unwrap() {
                    break entry;
                }
            }
        })
        .await
        .unwrap();
        assert_eq!(event.command_line, "mcp fixture_tool");
        assert_eq!(event.ok, status == 200);
        assert!(event.output.is_empty());
    }
    let rows = hub
        .state
        .command_log_store
        .list(&Default::default())
        .unwrap();
    assert_eq!(rows.entries.len(), 4);
    assert!(
        !serde_json::to_string(&rows.entries)
            .unwrap()
            .contains("private-")
    );
}

#[tokio::test]
async fn memory_models_managed_peer_round_trip_is_authorized_and_isolated() {
    use flock_core::{PeerProfile, WsAdapterTransport};
    use std::time::Duration;
    use tokio_tungstenite::{connect_async, tungstenite::client::IntoClientRequest};
    let hub = Hub::with_auth(Some("worker-fixture".into()), Some("admin-fixture".into())).await;
    let reviewer: PeerProfile = serde_json::from_value(json!({
        "id":"reviewer", "display_name":"Local reviewer", "harness_kind":"dsh"
    }))
    .unwrap();
    hub.state.store.upsert_peer(&reviewer).unwrap();
    let mut external = reviewer.clone();
    external.id = "cloud-reviewer".into();
    external.endpoint = flock_core::PeerEndpoint::CloudPull {
        node_id: None,
        token_id: None,
    };
    hub.state.store.upsert_peer(&external).unwrap();

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let router = hub
        .router
        .clone()
        .into_make_service_with_connect_info::<SocketAddr>();
    let serving = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    let mut ws = format!("ws://{addr}/ws/adapter/reviewer")
        .into_client_request()
        .unwrap();
    ws.headers_mut()
        .insert("authorization", "Bearer worker-fixture".parse().unwrap());
    let (_socket, _) = connect_async(ws).await.unwrap();
    tokio::time::timeout(Duration::from_secs(5), async {
        while !hub.state.ws_bus.is_connected("reviewer").await {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    let list = hub.model("GET", "refiner/peers", Value::Null).await;
    let entries = list.as_array().unwrap();
    assert!(
        entries
            .iter()
            .any(|p| p["id"] == "reviewer" && p["online"] == true),
        "{list}"
    );
    assert!(!entries.iter().any(|p| p["id"] == "cloud-reviewer"));
    let saved = hub
        .model(
            "PUT",
            "refiner/config",
            json!({
                "mode":"flock_agent","features":{"summarize":true},
                "flock_agent":{"peer_id":"reviewer","timeout_secs":10}
            }),
        )
        .await;
    assert_eq!(saved["mode"], "flock_agent");
    assert_eq!(saved["available_peers"], list);
    let probe = hub.model("POST", "refiner/test", json!({})).await;
    assert_eq!(probe["ok"], true, "{probe}");
    assert!(hub.state.store.list_rooms().unwrap().is_empty());

    let mut other = reviewer.clone();
    other.id = "other".into();
    other.display_name = "Other participant".into();
    hub.state.store.upsert_peer(&other).unwrap();

    // No queue worker runs in this sandbox. Reply as the synthetic reviewer
    // to each actual request, deliberately placing an unrelated message first.
    let respond = async {
        let requests = tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                let messages = hub
                    .state
                    .store
                    .list_rooms()
                    .unwrap()
                    .iter()
                    .flat_map(|room| hub.state.store.list_room_messages(&room.id, 10).unwrap())
                    .collect::<Vec<_>>();
                if messages.len() >= 2 {
                    break messages;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap();
        assert_eq!(requests.len(), 2);
        assert_ne!(requests[0].room_id, requests[1].room_id);
        for message in requests {
            let summary = if message.content.contains("first input") {
                "first"
            } else {
                "second"
            };
            for (sender, reply, answer) in [
                ("other", Some(message.id.as_str()), "wrong peer"),
                ("reviewer", None, "no anchor"),
                ("reviewer", Some(message.id.as_str()), summary),
            ] {
                let req: flock_core::SendMessageRequest = serde_json::from_value(json!({
                    "from_peer":sender, "room_id":message.room_id,
                    "targets":[{"peer_id":"human"}], "reply_to":reply,
                    "content":json!({"summary":answer,"key_points":[]}).to_string(),
                }))
                .unwrap();
                if sender == "other" {
                    // Local peers cannot add themselves to a private refiner room.
                    // Admit the distractor explicitly so the wrong-author response
                    // still exercises the refiner's own reply selection.
                    assert!(matches!(
                        flock_hub::queue::validate_and_enqueue(&hub.state, req.clone()).await,
                        Err(flock_core::FlockError::PermissionDenied(_))
                    ));
                    hub.state
                        .store
                        .add_room_members(&message.room_id, &[sender.to_owned()])
                        .unwrap();
                }
                flock_hub::queue::validate_and_enqueue(&hub.state, req)
                    .await
                    .unwrap();
            }
        }
    };
    let (_, first, second) = tokio::join!(
        respond,
        hub.model("POST", "refiner/summarize", json!({"text":"first input"})),
        hub.model("POST", "refiner/summarize", json!({"text":"second input"})),
    );
    for (result, expected) in [(first, "first"), (second, "second")] {
        assert_eq!(result["refiner"]["source"], "flock_agent", "{result}");
        assert_eq!(result["refiner"]["value"]["summary"], expected);
        assert_eq!(result["refiner"]["advisory_only"], true);
    }
    assert!(!hub.dir.path().join("memory/MEMORY.md").exists());
    serving.abort();
}
