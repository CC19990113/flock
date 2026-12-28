//! Drive rmcp over loopback, including session negotiation and wire errors.
use axum::{Json, response::IntoResponse};
use flock_assets::{AssetPaths, ManagedMcpServer, McpTransport, upsert_managed_mcp};
use flock_hub::{HubState, LiveHarnessManager, build_router, new_sessiongraph_engine};
use flock_sessiongraph::SessionGraphConfig;
use flock_store::FlockStore;
use reqwest::{Client, Response, header};
use serde_json::{Value, json};
use std::{fs, path::Path, sync::Arc, time::Duration};
use tempfile::TempDir;
use tokio::net::TcpListener;

const GRAPH: &str = "flock_sessiongraph";
const MEMORY: &str = "flock_memory";

struct Hub {
    state: Arc<HubState>,
    home: TempDir,
    http: Client,
    base: String,
    session: String,
    server: tokio::task::JoinHandle<()>,
}

impl Drop for Hub {
    fn drop(&mut self) {
        self.server.abort();
    }
}

impl Hub {
    async fn start() -> Self {
        let home = tempfile::tempdir().unwrap();
        let root = home.path();
        let paths = AssetPaths::for_sandbox(
            root.into(),
            root.into(),
            root.join("dsh"),
            root.join("gemini"),
            root.join("repo"),
        );
        let mut cfg = SessionGraphConfig::isolated(root.join("sessiongraph.db"));
        cfg.dsh_sessions_root = Some(root.join("sessions"));
        let mut state = HubState::with_all_options_and_assets(
            FlockStore::open_in_memory().unwrap(),
            None,
            new_sessiongraph_engine(cfg),
            root.join("sessiongraph.json"),
            Arc::new(LiveHarnessManager),
            paths,
        );
        assert_eq!(state.asset_paths.flock_home(), root);
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        Arc::get_mut(&mut state).unwrap().mcp_hub = flock_hub::mcp_hub::McpHubRuntime::new(
            state.asset_paths.clone(),
            Client::builder().no_proxy().build().unwrap(),
        );
        let router_state = state.clone();
        let server = tokio::spawn(async move {
            let app = build_router(router_state)
                .into_make_service_with_connect_info::<std::net::SocketAddr>();
            axum::serve(listener, app).await.unwrap();
        });
        let http = Client::builder()
            .no_proxy()
            .timeout(Duration::from_secs(15))
            .build()
            .unwrap();
        let mut hub = Self {
            state,
            home,
            http,
            base,
            session: String::new(),
            server,
        };
        let init = hub
            .post(
                json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{
                    "protocolVersion":"2025-03-26","capabilities":{},
                    "clientInfo":{"name":"flock-e2e","version":"1"}
                }}),
            )
            .await;
        hub.session = init.headers()["mcp-session-id"]
            .to_str()
            .unwrap()
            .to_owned();
        let handshake = rpc_message(init, 1).await;
        assert!(handshake["result"]["capabilities"]["tools"].is_object());
        hub.post(json!({"jsonrpc":"2.0","method":"notifications/initialized"}))
            .await;
        hub
    }

    async fn post(&self, body: Value) -> Response {
        let mut request = self
            .http
            .post(format!("{}/mcp", self.base))
            .header(header::ACCEPT, "application/json, text/event-stream");
        if !self.session.is_empty() {
            request = request.header("mcp-session-id", &self.session);
        }
        let response = request.json(&body).send().await.unwrap();
        let status = response.status();
        assert!(
            status.is_success(),
            "POST /mcp {status}: {}",
            response.text().await.unwrap()
        );
        response
    }

    async fn rpc(&self, method: &str, params: Value) -> Value {
        let response = self
            .post(json!({"jsonrpc":"2.0","id":2,"method":method,"params":params}))
            .await;
        rpc_message(response, 2).await
    }

    async fn call(&self, name: &str, args: Value) -> Value {
        let msg = self
            .rpc("tools/call", json!({"name":name,"arguments":args}))
            .await;
        assert!(msg.get("error").is_none(), "{name} {args}: {msg}");
        assert_ne!(msg["result"]["isError"], true, "{msg}");
        let text = msg["result"]["content"][0]["text"].as_str().unwrap();
        let value: Value = serde_json::from_str(text).unwrap();
        if args["action"] == "context" {
            assert!(text.len() <= args["max_tokens"].as_u64().unwrap_or(1000) as usize);
            if let Some(tokens) = value.get("tokens") {
                assert_eq!(tokens, text.len());
            }
        }
        value
    }

    async fn error(&self, name: &str, args: Value, code: i64, kind: &str, status: u16) {
        let msg = self
            .rpc("tools/call", json!({"name":name,"arguments":args}))
            .await;
        assert!(msg.get("result").is_none(), "{args}: {msg}");
        let error = &msg["error"];
        assert_eq!(error["code"], code, "{args}: {error}");
        assert_eq!(error["data"]["code"], kind, "{error}");
        assert_eq!(error["data"]["http_status"], status);
        assert_eq!(error["data"]["retryable"], false);
        assert!(!error["message"].as_str().unwrap().is_empty());
    }

    fn vault_url(&self) -> String {
        format!("{}/api/v1/sessiongraph/vault", self.base)
    }

    async fn index(&self) {
        for id in ["alpha", "beta", "gamma"] {
            let dir = self.home.path().join("sessions/ws").join(id);
            fs::create_dir_all(&dir).unwrap();
            let mut meta =
                json!({"type":"session","version":4,"id":id,"createdAt":1000,"cwd":"/ws"});
            if id == "beta" {
                meta["parentSession"] = json!("alpha");
            }
            let mut rows = vec![
                meta,
                json!({"type":"user/message","seq":1,"time":1001,"data":{"turn":1,"source":{"kind":"user"},
                    "content":[{"type":"text","text":"catalogue pagination for the release"}]}}),
                json!({"type":"tool/call","seq":2,"time":1002,"data":{"turn":1,"name":"edit_file",
                    "arguments":{"path":"/ws/src/lib.rs"}}}),
                json!({"type":"tool/result","seq":3,"time":1003,"data":{"turn":1,"output":"done"}}),
            ];
            // A single session with more matches than the entry candidate limit.
            if id == "gamma" {
                for seq in 4..=504 {
                    rows.push(json!({"type":"user/message","seq":seq,"time":1000+seq,"data":{
                        "turn":2,"source":{"kind":"user"},"content":[{"type":"text","text":"overflowprobe"}]}}));
                }
            }
            let text = rows
                .iter()
                .map(Value::to_string)
                .collect::<Vec<_>>()
                .join("\n");
            fs::write(
                dir.join("session.v4.jsonl.zstd"),
                zstd::encode_all(text.as_bytes(), 1).unwrap(),
            )
            .unwrap();
        }
        let report = self
            .call(
                GRAPH,
                json!({"operation":"index","source":"dsh","force":true}),
            )
            .await;
        assert_eq!(report["operation"], "index");
        assert_eq!(report["sessions"], 3, "{report}");
        let status = self.call(GRAPH, json!({"operation":"status"})).await;
        assert_eq!(status["schemaVersion"], 7, "{status}");
        assert_eq!(status["sessions"], 3);
        assert_eq!(status["indexed"], true);
    }
}

async fn rpc_message(response: Response, id: u64) -> Value {
    let body = response.text().await.unwrap();
    let msg: Value = serde_json::from_str(&body).unwrap_or_else(|_| {
        body.lines()
            .filter_map(|line| line.strip_prefix("data:"))
            .filter_map(|s| serde_json::from_str::<Value>(s).ok())
            .find(|v| v["id"] == id)
            .unwrap_or_else(|| panic!("missing JSON-RPC response {id}: {body}"))
    });
    assert_eq!(msg["jsonrpc"], "2.0");
    assert_eq!(msg["id"], id);
    msg
}

fn schema_enum<'a>(root: &'a Value, mut field: &'a Value) -> &'a Value {
    if let Some(reference) = field["$ref"].as_str() {
        field = root.pointer(reference.strip_prefix('#').unwrap()).unwrap();
    }
    &field["enum"]
}

#[tokio::test]
async fn tools_list_describes_both_public_contracts() {
    let hub = Hub::start().await;
    let list = hub.rpc("tools/list", json!({})).await;
    let schema = |name: &str| {
        &list["result"]["tools"]
            .as_array()
            .unwrap()
            .iter()
            .find(|tool| tool["name"] == name)
            .unwrap()["inputSchema"]
    };
    let sg = schema(GRAPH);
    let props = &sg["properties"];
    assert_eq!(
        schema_enum(sg, &props["operation"]),
        &json!([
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
    assert_eq!(props["node"]["default"], "local");
    for (key, min, max) in [
        ("limit", 1, 200),
        ("depth", 1, 64),
        ("max_chars", 1, 200000),
        ("max_snippet_chars", 1, 280),
        ("window_before", 0, 20),
        ("window_after", 0, 20),
    ] {
        assert_eq!(
            props[key]["minimum"].as_f64(),
            Some(f64::from(min)),
            "{key}"
        );
        assert_eq!(
            props[key]["maximum"].as_f64(),
            Some(f64::from(max)),
            "{key}"
        );
    }
    let memory = schema(MEMORY);
    let props = &memory["properties"];
    assert_eq!(memory["required"], json!(["action"]));
    assert_eq!(
        schema_enum(memory, &props["action"]),
        &json!([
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
    for key in ["if_match", "dry_run", "type", "content"] {
        assert!(props[key].is_object(), "{key}");
    }
    assert_eq!(props["max_tokens"]["maximum"].as_f64(), Some(1000.0));
}

#[tokio::test]
async fn sessiongraph_paging_lineage_and_memory_retrieval() {
    let hub = Hub::start().await;
    hub.index().await;
    for (op, key) in [
        ("search", "hits"),
        ("recall", "cards"),
        ("timeline", "sessions"),
    ] {
        let mut args = json!({"operation":op,"limit":1,"offset":0});
        if op != "timeline" {
            args["query"] = json!("catalogue");
        }
        let first = hub.call(GRAPH, args.clone()).await;
        assert_eq!(first["operation"], op);
        assert_eq!(first[key].as_array().unwrap().len(), 1);
        assert_eq!(first["hasMore"], true, "{first}");
        assert_eq!(first["nextOffset"], 1);
        assert_eq!(first["truncated"], true);
        assert_eq!(first["candidateCapped"], false);
        assert!(first["hint"].as_str().unwrap().contains("nextOffset"));
        args["offset"] = first["nextOffset"].clone();
        args["limit"] = json!(10);
        let last = hub.call(GRAPH, args).await;
        assert!(
            last[key]
                .as_array()
                .unwrap()
                .iter()
                .all(|v| v["sessionId"] != first[key][0]["sessionId"])
        );
        assert_eq!(last["hasMore"], false);
        assert_eq!(last.get("nextOffset"), Some(&Value::Null));
        assert!(!last[key].as_array().unwrap().is_empty());
    }
    let capped = hub
        .call(
            GRAPH,
            json!({"operation":"search","query":"overflowprobe","dedupe_by_session":true}),
        )
        .await;
    assert_eq!(capped["total"], 1);
    assert_eq!(capped["hasMore"], false);
    assert_eq!(capped["candidateCapped"], true, "{capped}");
    assert_eq!(capped["truncated"], true);
    assert!(capped["hint"].as_str().unwrap().contains("Narrow"));
    let clipped = hub
        .call(
            GRAPH,
            json!({"operation":"recall","query":"catalogue","max_snippet_chars":4}),
        )
        .await;
    assert_eq!(clipped["truncated"], true);
    assert_eq!(clipped["hasMore"], false);
    assert!(clipped["hint"].as_str().unwrap().contains("event"));

    let trace = hub
        .call(
            GRAPH,
            json!({"operation":"trace","session_id":"beta","depth":1}),
        )
        .await;
    assert_eq!(trace["target"]["sessionId"], "beta");
    assert_eq!(trace["ancestors"][0]["sessionId"], "alpha");
    let files = hub
        .call(GRAPH, json!({"operation":"touched","session_id":"alpha"}))
        .await;
    assert_eq!(files["files"][0]["path"], "/ws/src/lib.rs", "{files}");
    let ws = hub.call(GRAPH, json!({"operation":"workspaces"})).await;
    assert_eq!(ws["workspaces"][0]["sessions"], 3, "{ws}");
    for page in [files, ws] {
        assert_eq!(page["hasMore"], false);
        assert_eq!(page.get("nextOffset"), Some(&Value::Null));
        assert_eq!(page["truncated"], false);
        assert_eq!(page["candidateCapped"], false);
        assert_eq!(page["hint"], "");
    }

    let cards = hub
        .call(MEMORY, json!({"action":"index","query":"catalogue"}))
        .await;
    let card = cards["cards"]
        .as_array()
        .unwrap()
        .iter()
        .find(|v| v["sessionId"] == "alpha")
        .unwrap();
    assert!(card["startSeq"].as_i64().unwrap() <= 1);
    assert!(card["endSeq"].as_i64().unwrap() >= 2);
    let timeline = hub
        .call(MEMORY, json!({"action":"timeline","limit":2}))
        .await;
    assert_eq!(timeline["sessions"].as_array().unwrap().len(), 2);
    assert_eq!(timeline["nextOffset"], 2);
    let session = hub
        .call(
            GRAPH,
            json!({"operation":"session","session_id":card["sessionId"],"around_seq":2,
        "fold_tools":true,"max_chars":10000}),
        )
        .await;
    let details = hub
        .call(
            MEMORY,
            json!({"action":"details","sessionId":card["sessionId"],"seq":2}),
        )
        .await;
    assert_eq!(details["window"]["foldTools"], true);
    assert_eq!(details["window"]["aroundSeq"], 2);
    assert_eq!(details["entries"], session["entries"]);
    assert!(!details["entries"].as_array().unwrap().is_empty());
    for (tool, mut args) in [
        (GRAPH, json!({"operation":"event"})),
        (MEMORY, json!({"action":"evidence"})),
    ] {
        args["session_id"] = card["sessionId"].clone();
        args["seq"] = json!(2);
        args["window_before"] = json!(1);
        args["window_after"] = json!(1);
        let evidence = hub.call(tool, args).await;
        assert_eq!(evidence["event"]["seq"], 2);
        assert_eq!(evidence["before"][0]["seq"], 1);
        assert_eq!(evidence["after"][0]["seq"], 3);
        assert!(evidence["event"].to_string().contains("/ws/src/lib.rs"));
    }
}

#[tokio::test]
async fn invalid_rpc_parameters_never_clear_an_existing_index() {
    let hub = Hub::start().await;
    hub.index().await;
    let lookup = json!({"operation":"search","query":"catalogue"});
    let before = hub.call(GRAPH, lookup.clone()).await;
    assert_eq!(before["total"], 3);
    // Remove the input. A mistaken force rebuild can no longer reproduce the hits.
    fs::rename(
        hub.home.path().join("sessions"),
        hub.home.path().join("offline"),
    )
    .unwrap();
    for args in [
        json!({"operation":""}),
        json!({"operation":"unknown"}),
        json!({"operation":null}),
        json!({"operation":"index","source":"unknown","force":true}),
        json!({"operation":"index","source":null,"force":true}),
        json!({"operation":"timeline","limit":0}),
        json!({"operation":"timeline","limit":201}),
        json!({"operation":"timeline","limit":-1}),
        json!({"operation":"timeline","limit":"1"}),
        json!({"operation":"index","source":["dsh"],"force":true}),
        json!({"operation":"index","sources":["dsh"],"force":true}),
        json!({"operation":"trace","session_id":"alpha","depth":0}),
        json!({"operation":"trace","session_id":"alpha","depth":65}),
        json!({"operation":"session","session_id":"alpha","max_chars":0}),
        json!({"operation":"event","session_id":"alpha"}),
    ] {
        hub.error(GRAPH, args, -32602, "SESSIONGRAPH_INVALID_REQUEST", 400)
            .await;
    }
    hub.error(
        GRAPH,
        json!({"operation":"session","session_id":"absent"}),
        -32004,
        "SESSIONGRAPH_NOT_FOUND",
        404,
    )
    .await;
    // Omitting operation and optional filters must continue to mean search.
    let after = hub.call(GRAPH, json!({"query":"catalogue"})).await;
    assert_eq!(before["hits"], after["hits"]);
}

fn disk_image(
    root: &Path,
) -> std::collections::BTreeMap<std::path::PathBuf, (std::time::SystemTime, Vec<u8>)> {
    let mut image = std::collections::BTreeMap::new();
    for item in fs::read_dir(root).unwrap() {
        let path = item.unwrap().path();
        let bytes = if path.is_dir() {
            image.extend(disk_image(&path));
            vec![]
        } else {
            fs::read(&path).unwrap()
        };
        image.insert(
            path.clone(),
            (path.metadata().unwrap().modified().unwrap(), bytes),
        );
    }
    image
}

#[tokio::test]
async fn vault_etags_cross_transports_and_preview_never_writes() {
    let hub = Hub::start().await;
    let root = hub.home.path().join("memory");
    let preview = json!({"action":"vault_consolidate","dry_run":true});
    assert_eq!(hub.call(MEMORY, preview.clone()).await["scanned"], 0);
    assert!(!root.exists());

    let mut save = json!({"action":"vault_save","type":"project","id":"brief","title":"计划","content":"草稿"});
    let saved = hub.call(MEMORY, save.clone()).await;
    let get = hub
        .http
        .get(hub.vault_url())
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();
    let etag = get.headers()[header::ETAG].to_str().unwrap().to_owned();
    assert_eq!(etag, format!("\"{}\"", saved["etag"].as_str().unwrap()));
    let http: Value = get.json().await.unwrap();
    let listed = hub.call(MEMORY, json!({"action":"vault_list"})).await;
    for key in [
        "notes",
        "total",
        "indexBytes",
        "indexLines",
        "memory_md",
        "etag",
        "warnings",
    ] {
        assert_eq!(http.get(key).unwrap(), &listed[key], "{key}");
    }
    assert_eq!(listed["notes"][0], saved["note"]);
    assert_eq!(
        listed["memory_md"],
        fs::read_to_string(root.join("MEMORY.md")).unwrap()
    );
    let note = json!({"scope":"global","type":"project","id":"brief","title":"计划","content":"中文🪶".repeat(400)});
    let updated = hub
        .http
        .post(hub.vault_url())
        .header(header::IF_MATCH, &etag)
        .json(&note)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();
    let latest = updated.headers()[header::ETAG].to_str().unwrap().to_owned();
    assert_ne!(latest, etag);
    let updated: Value = updated.json().await.unwrap();
    assert_eq!(updated["note"]["content"], note["content"]);
    let image = disk_image(&root);
    save["if_match"] = json!(etag);
    hub.error(MEMORY, save.clone(), -32010, "MEMORY_ETAG_MISMATCH", 412)
        .await;
    let stale = hub
        .http
        .delete(format!("{}/brief", hub.vault_url()))
        .header(header::IF_MATCH, &etag)
        .send()
        .await
        .unwrap();
    assert_eq!(stale.status(), 412);
    assert_eq!(disk_image(&root), image);

    for budget in [127, 128, 129, 999, 1000] {
        let context = hub
            .call(MEMORY, json!({"action":"context","max_tokens":budget}))
            .await;
        assert_eq!(context["truncated"], true);
        assert_eq!(context["noteIds"], json!(["brief"]));
        let text = context["context"].as_str().unwrap();
        assert!(text.ends_with('…') && !text.contains('�'), "{text}");
        if budget == 1000 {
            assert!(text.contains("中文🪶"));
        }
    }
    save["id"] = json!("duplicate");
    save["if_match"] = json!(latest);
    let duplicate = hub.call(MEMORY, save).await;
    let before = disk_image(&root);
    let plan = hub.call(MEMORY, preview).await;
    assert_eq!(plan["dry_run"], true);
    assert_eq!(plan["would_remove"].as_array().unwrap().len(), 1);
    assert_eq!(plan["removed"], 0);
    assert_eq!(plan["etag"], duplicate["etag"]);
    assert_eq!(plan["duplicates"], 1);
    assert_eq!(plan["stale_removed"], 0);
    let response = hub
        .http
        .post(format!("{}/consolidate", hub.vault_url()))
        .header(header::IF_MATCH, duplicate["etag"].as_str().unwrap())
        .json(&json!({"dry_run":true}))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();
    assert_eq!(
        response.headers()[header::ETAG],
        format!("\"{}\"", plan["etag"].as_str().unwrap())
    );
    let http_plan: Value = response.json().await.unwrap();
    for field in [
        "would_remove",
        "duplicates",
        "dry_run",
        "removed",
        "stale_removed",
        "etag",
        "index_bytes",
        "index_lines",
    ] {
        assert_eq!(http_plan.get(field).unwrap(), &plan[field], "{field}");
    }
    assert_eq!(disk_image(&root), before);
    let deleted = hub
        .call(
            MEMORY,
            json!({"action":"vault_delete","id":"duplicate","if_match":duplicate["note"]["etag"]}),
        )
        .await;
    assert_eq!(deleted["deleted"], true);
    assert_eq!(deleted["indexLines"], 1);
    assert_eq!(
        hub.call(MEMORY, json!({"action":"vault_list"})).await["notes"][0],
        updated["note"]
    );
}

#[tokio::test]
async fn vault_limits_are_inclusive_and_rejections_are_atomic() {
    let hub = Hub::start().await;
    let root = hub.home.path().join("memory");
    let mut save =
        json!({"action":"vault_save","id":"fit","type":"reference","title":"a","content":"正文"});
    let first = hub.call(MEMORY, save.clone()).await;
    let len = 25001 - first["indexBytes"].as_u64().unwrap() as usize;
    let title = "x".repeat(len);
    save["title"] = json!(title);
    assert_eq!(hub.call(MEMORY, save.clone()).await["indexBytes"], 25000);
    let before = disk_image(&root);
    save["title"] = json!(format!("{title}x"));
    hub.error(MEMORY, save.clone(), -32013, "MEMORY_INDEX_LIMIT", 413)
        .await;
    assert_eq!(disk_image(&root), before);

    // Seed the interior of the range using real Markdown. Only the boundary
    // writes need to make the full trip through JSON-RPC and index publication.
    save["title"] = json!("small");
    hub.call(MEMORY, save.clone()).await;
    let notes = root.join("global/reference");
    let template = fs::read_to_string(notes.join("fit.md")).unwrap();
    assert!(template.contains("id: \"fit\""));
    for n in 1..199 {
        let text = template.replace("id: \"fit\"", &format!("id: \"row{n}\""));
        fs::write(notes.join(format!("row{n}.md")), text).unwrap();
    }
    save["id"] = json!("last");
    assert_eq!(hub.call(MEMORY, save.clone()).await["indexLines"], 200);
    assert_eq!(
        fs::read_to_string(root.join("MEMORY.md"))
            .unwrap()
            .lines()
            .count(),
        200
    );
    let before = disk_image(&root);
    save["id"] = json!("excess");
    hub.error(MEMORY, save, -32013, "MEMORY_INDEX_LIMIT", 413)
        .await;
    assert_eq!(disk_image(&root), before);
}

#[tokio::test]
async fn doctor_checks_actual_wal_mode_index_without_creating_sidecars() {
    use flock_installer::{InstallerPaths, doctor_with_paths};
    let hub = Hub::start().await;
    hub.index().await;
    let home = hub.home.path();
    let db = home.join("sessiongraph.db");
    let paths = InstallerPaths::for_sandbox(
        home.into(),
        home.into(),
        home.join("dsh"),
        home.join("gemini"),
        home.join("repo"),
    );
    let diagnose = || {
        let before = disk_image(home);
        let report = doctor_with_paths(&paths).unwrap();
        assert!(
            disk_image(home) == before,
            "doctor changed database, sidecars, files or mtimes"
        );
        report
            .checks
            .into_iter()
            .map(|c| (c.name, (c.ok, c.message)))
            .collect::<std::collections::HashMap<_, _>>()
    };
    // An explicit FLOCK_SQLITE3 is a testable promise. On machines without
    // the optional shell the file checks and graceful degradation still run.
    let sqlite = std::env::var_os("FLOCK_SQLITE3").is_some_and(|s| !s.is_empty())
        || std::process::Command::new("sqlite3")
            .arg("-version")
            .output()
            .is_ok();
    for (version, hint) in [
        (7, "Schema 7"),
        (6, "rebuild"),
        (8, "SESSIONGRAPH_UNSUPPORTED_NEWER"),
    ] {
        let conn = rusqlite::Connection::open(&db).unwrap();
        conn.pragma_update(None, "journal_mode", "WAL").unwrap();
        assert_eq!(
            conn.execute(
                "UPDATE meta SET value=? WHERE key='schema_version'",
                [version.to_string()]
            )
            .unwrap(),
            1
        );
        drop(conn);
        assert!(!home.join("sessiongraph.db-wal").exists());
        let report = diagnose();
        assert!(report["sessiongraph_db"].0);
        let (ok, message) = &report["sessiongraph_schema"];
        if sqlite {
            assert!(report["sessiongraph_quick_check"].0, "{report:?}");
            assert_eq!(*ok, version == 7);
            assert!(message.contains(hint), "{message}");
        } else {
            assert!(!ok && message.contains("sqlite3 unavailable"));
        }
    }
    // The database alone still says 8. The new schema value exists only in
    // committed WAL frames until this connection closes.
    let writer = rusqlite::Connection::open(&db).unwrap();
    writer.pragma_update(None, "wal_autocheckpoint", 0).unwrap();
    writer
        .execute("UPDATE meta SET value='7' WHERE key='schema_version'", [])
        .unwrap();
    assert!(home.join("sessiongraph.db-wal").metadata().unwrap().len() > 32);
    assert!(home.join("sessiongraph.db-shm").metadata().unwrap().len() > 0);
    let report = diagnose();
    if sqlite {
        assert!(report["sessiongraph_quick_check"].0);
        assert_eq!(report["sessiongraph_schema"], (true, "Schema 7".into()));
    }
    drop(writer);
    // A detached shared-memory file must not be rewritten or cause a WAL
    // to be created alongside the original database.
    let shm = home.join("sessiongraph.db-shm");
    fs::write(&shm, [0; 32]).unwrap();
    let report = diagnose();
    if sqlite {
        assert!(report["sessiongraph_schema"].0);
    }
    fs::remove_file(shm).unwrap();
    fs::write(&db, b"not a database").unwrap();
    let report = diagnose();
    assert!(!report["sessiongraph_quick_check"].0);
    assert!(!report["sessiongraph_schema"].0);
    if sqlite {
        assert!(report["sessiongraph_quick_check"].1.contains("failed"));
        assert!(report["sessiongraph_schema"].1.contains("Cannot read"));
    }
}

struct Downstream(tokio::task::JoinHandle<()>);

impl Drop for Downstream {
    fn drop(&mut self) {
        self.0.abort();
    }
}

impl Hub {
    async fn downstream(
        &self,
        reply: impl Fn(Value) -> axum::response::Response + Clone + Send + Sync + 'static,
    ) -> Downstream {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/rpc", listener.local_addr().unwrap());
        let app = axum::Router::new().route(
            "/rpc",
            axum::routing::post(move |Json(req): Json<Value>| {
                let reply = reply.clone();
                async move {
                    match req["method"].as_str() {
                        Some("initialize") => rpc_result(&req, json!({"capabilities":{}})),
                        Some("notifications/initialized") => {
                            axum::http::StatusCode::ACCEPTED.into_response()
                        }
                        _ => reply(req),
                    }
                }
            }),
        );
        upsert_managed_mcp(
            &self.state.asset_paths,
            ManagedMcpServer {
                id: "local".into(),
                scope: Default::default(),
                description: None,
                transport: McpTransport::Http {
                    url,
                    headers: Default::default(),
                },
                enabled_peers: Default::default(),
                keep_alive: false,
                idle_timeout_secs: 60,
                call_timeout_secs: 10,
                created_at: 0,
                updated_at: 0,
            },
        )
        .unwrap();
        Downstream(tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap()
        }))
    }
}

fn rpc_result(req: &Value, result: Value) -> axum::response::Response {
    Json(json!({"jsonrpc":"2.0","id":req["id"],"result":result})).into_response()
}

#[tokio::test]
async fn gateway_preserves_downstream_tool_error_and_payload() {
    let hub = Hub::start().await;
    let failure = json!({"isError":true,"content":[{"type":"text","text":"failed"}],
                         "structuredContent":{"reason":"unavailable"}});
    let response = failure.clone();
    let _server = hub
        .downstream(move |req| rpc_result(&req, response.clone()))
        .await;
    let msg = hub
        .rpc(
            "tools/call",
            json!({
                "name":"flock_mcp_call","arguments":{"server":"local","tool":"probe"}
            }),
        )
        .await;
    assert_eq!(msg["result"]["isError"], true, "{msg}");
    let text = msg["result"]["content"][0]["text"].as_str().unwrap();
    assert_eq!(serde_json::from_str::<Value>(text).unwrap(), failure);
}

#[tokio::test]
async fn gateway_never_replays_an_uncertain_call_and_next_request_reconnects() {
    use std::sync::atomic::{AtomicUsize, Ordering};

    let hub = Hub::start().await;
    let calls = Arc::new(AtomicUsize::new(0));
    let count = calls.clone();
    let _server = hub
        .downstream(move |req| {
            if count.fetch_add(1, Ordering::SeqCst) == 0 {
                return axum::http::StatusCode::BAD_GATEWAY.into_response();
            }
            rpc_result(&req, json!({"content":[]}))
        })
        .await;
    let call = || {
        hub.state
            .mcp_hub
            .call_tool_for_peer(None, "local", "probe", json!({}))
    };
    let first = call().await;
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    assert!(first.is_err());
    assert_eq!(call().await.unwrap(), json!({"content":[]}));
    assert_eq!(calls.load(Ordering::SeqCst), 2);
}

fn event_stream(data: String, keep_open: bool) -> axum::response::Response {
    use futures_util::StreamExt;

    let frames = futures_util::stream::iter([Ok::<_, std::convert::Infallible>(data)]);
    let body = if keep_open {
        axum::body::Body::from_stream(frames.chain(futures_util::stream::pending()))
    } else {
        axum::body::Body::from_stream(frames)
    };
    ([(header::CONTENT_TYPE, "text/event-stream")], body).into_response()
}

#[tokio::test]
async fn gateway_matches_only_the_requested_id_and_never_needs_sse_eof() {
    let hub = Hub::start().await;
    let _server = hub
        .downstream(|req| {
            let wrong = json!({"jsonrpc":"2.0","id":0,"result":{"other":true}});
            let notification = json!({"jsonrpc":"2.0","method":"notifications/progress"});
            let events = format!("data: {wrong}\n\ndata: {notification}\n\n");
            match req["params"]["name"].as_str().unwrap() {
                "wrong" => Json(wrong).into_response(),
                "missing" => Json(json!({"jsonrpc":"2.0","id":req["id"]})).into_response(),
                "empty" => axum::http::StatusCode::NO_CONTENT.into_response(),
                "unrelated" => event_stream(events, false),
                "stream" => {
                    let target = json!({"jsonrpc":"2.0","id":req["id"],"result":{"text":"完成"}});
                    event_stream(format!("{events}data: {target}\r\n\r\n"), true)
                }
                _ => rpc_result(&req, Value::Null),
            }
        })
        .await;
    for name in ["wrong", "missing", "empty", "unrelated"] {
        let result = hub
            .state
            .mcp_hub
            .call_tool_for_peer(None, "local", name, json!({}))
            .await;
        assert!(result.is_err(), "{name}: {result:?}");
    }
    let result = tokio::time::timeout(
        Duration::from_secs(3),
        hub.state
            .mcp_hub
            .call_tool_for_peer(None, "local", "stream", json!({})),
    )
    .await
    .expect("waited for SSE EOF")
    .unwrap();
    assert_eq!(result, json!({"text":"完成"}));
    assert_eq!(
        hub.state
            .mcp_hub
            .call_tool_for_peer(None, "local", "null", json!({}))
            .await
            .unwrap(),
        Value::Null
    );
}

#[tokio::test]
async fn gateway_refresh_retries_cold_failure_and_preserves_last_complete_page_set() {
    use std::sync::atomic::{AtomicUsize, Ordering};

    let hub = Hub::start().await;
    let pages = Arc::new(AtomicUsize::new(0));
    let count = pages.clone();
    let _server = hub
        .downstream(move |req| {
            let step = count.fetch_add(1, Ordering::SeqCst);
            let page = match step {
                0 => return axum::http::StatusCode::BAD_GATEWAY.into_response(),
                1 => json!({"tools":[{"name":"one"}],"nextCursor":"second"}),
                2 if req["params"]["cursor"] == "second" => json!({"tools":[{"name":"two"}]}),
                3 => json!({"unexpected":[]}),
                4 | 6 => json!({"tools":[{"name":"partial"}],"nextCursor":"a"}),
                5 => json!({"tools":[],"nextCursor":"b"}),
                7 => json!({"tools":[],"nextCursor":"  "}),
                8 => json!({"tools":[{"name":"bad","inputSchema":[]}]}),
                9 => json!({"tools":[{"name":"bad","input_schema":null}]}),
                // A regression must fail promptly rather than looping in the test.
                _ => return axum::http::StatusCode::BAD_GATEWAY.into_response(),
            };
            rpc_result(&req, page)
        })
        .await;
    let gateway = &hub.state.mcp_hub;
    assert!(gateway.refresh_server_tools("local").await.is_err());
    let list = || gateway.list_tools_for_peer(None, Some("local"), None);
    let good = list().await.unwrap();
    assert_eq!(good["tools"][0]["tool"], "one");
    assert_eq!(good["tools"][1]["tool"], "two");
    for reason in ["tools", "cursor", "cursor", "schema", "schema"] {
        let error = gateway.refresh_server_tools("local").await.unwrap_err();
        assert!(error.to_string().to_lowercase().contains(reason), "{error}");
        assert_eq!(list().await.unwrap()["tools"], good["tools"]);
    }
    assert_eq!(pages.load(Ordering::SeqCst), 10);
}

#[tokio::test]
async fn gateway_retries_legacy_empty_error_cache_on_list_and_schema_lookup() {
    use flock_assets::{load_mcp_cache, save_mcp_cache};

    let hub = Hub::start().await;
    let _server = hub
        .downstream(|req| {
            let schema = json!({"type":"object","title":"Probe"});
            rpc_result(
                &req,
                json!({"tools":[{"name":"probe","input_schema":schema}]}),
            )
        })
        .await;
    let paths = &hub.state.asset_paths;
    let gateway = &hub.state.mcp_hub;
    let mut legacy = load_mcp_cache(paths).unwrap();
    legacy.servers.entry("local".into()).or_default().last_error = Some("offline".into());

    save_mcp_cache(paths, &legacy).unwrap();
    let list = gateway
        .list_tools_for_peer(None, Some("local"), None)
        .await
        .unwrap();
    assert_eq!(list["tools"][0]["tool"], "probe");

    save_mcp_cache(paths, &legacy).unwrap();
    let schema = gateway
        .get_tool_schema_for_peer(None, "local", "probe")
        .await
        .unwrap();
    assert_eq!(schema["inputSchema"]["title"], "Probe");
}
