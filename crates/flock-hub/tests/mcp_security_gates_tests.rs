//! Exercise per-request authorization through the real loopback MCP router.
use flock_assets::AssetPaths;
use flock_hub::{
    HubState, LiveHarnessManager,
    auth::AuthRole::{self, Admin, Peer},
    build_router, new_sessiongraph_engine,
};
use flock_sessiongraph::SessionGraphConfig;
use flock_store::FlockStore;
use reqwest::{Client, Response, header};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
    sync::Arc,
    time::{Duration, SystemTime},
};
use tempfile::TempDir;
use tokio::net::TcpListener;

const GRAPH: &str = "flock_sessiongraph";
const MEMORY: &str = "flock_memory";

struct Hub {
    home: TempDir,
    http: Client,
    url: String,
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
        let state = HubState::with_all_options_and_assets(
            FlockStore::open_in_memory().unwrap(),
            None,
            new_sessiongraph_engine(cfg),
            root.join("sessiongraph.json"),
            Arc::new(LiveHarnessManager),
            paths,
        );
        assert_eq!(state.asset_paths.flock_home(), root);
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/mcp", listener.local_addr().unwrap());
        let server = tokio::spawn(async move {
            let app =
                build_router(state).into_make_service_with_connect_info::<std::net::SocketAddr>();
            axum::serve(listener, app).await.unwrap();
        });
        let mut hub = Self {
            home,
            url,
            server,
            http: Client::builder()
                .no_proxy()
                .timeout(Duration::from_secs(15))
                .build()
                .unwrap(),
            session: String::new(),
        };
        let init = hub
            .post(
                Admin,
                json!({
                    "jsonrpc":"2.0", "id":1, "method":"initialize", "params":{
                        "protocolVersion":"2025-03-26", "capabilities":{},
                        "clientInfo":{"name":"gate-tests","version":"1"}
                    }
                }),
            )
            .await;
        hub.session = init.headers()["mcp-session-id"]
            .to_str()
            .unwrap()
            .to_owned();
        assert!(message(init, 1).await["result"]["capabilities"]["tools"].is_object());
        hub.post(
            Admin,
            json!({"jsonrpc":"2.0","method":"notifications/initialized"}),
        )
        .await;
        hub
    }

    async fn post(&self, role: AuthRole, body: Value) -> Response {
        let mut request = self
            .http
            .post(&self.url)
            .header(header::ACCEPT, "application/json, text/event-stream");
        // The isolated loopback hub assigns a role on every HTTP request.
        request = match role {
            Peer => request.header("x-flock-peer", "dsh"),
            Admin => request,
            AuthRole::Federation => unreachable!(),
        };
        if !self.session.is_empty() {
            request = request.header("mcp-session-id", &self.session);
        }
        request
            .json(&body)
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
    }

    async fn call(&self, role: AuthRole, tool: &str, args: Value) -> Value {
        let response = self
            .post(
                role,
                json!({
                    "jsonrpc":"2.0", "id":2, "method":"tools/call",
                    "params":{"name":tool, "arguments":args}
                }),
            )
            .await;
        message(response, 2).await
    }

    async fn denied(&self, tool: &str, args: Value) {
        let msg = self.call(Peer, tool, args.clone()).await;
        let response = msg.to_string();
        assert!(!response.contains(EVENT_TEXT) && !response.contains(NOTE_TEXT));
        assert!(
            msg.get("result").is_none(),
            "unexpected result for {tool} {args}"
        );
        assert_eq!(msg["error"]["code"], -32602, "{tool} {args}");
        assert_eq!(
            msg["error"]["data"]["code"], "permission_denied",
            "{tool} {args}"
        );
        assert!(!msg["error"]["message"].as_str().unwrap().is_empty());
    }
}

async fn message(response: Response, id: u64) -> Value {
    let body = response.text().await.unwrap();
    let msg: Value = serde_json::from_str(&body).unwrap_or_else(|_| {
        body.lines()
            .filter_map(|line| line.strip_prefix("data:"))
            .filter_map(|s| serde_json::from_str::<Value>(s).ok())
            .find(|v| v["id"] == id)
            .expect("missing JSON-RPC response")
    });
    assert_eq!(msg["jsonrpc"], "2.0");
    assert_eq!(msg["id"], id);
    msg
}

const EVENT_TEXT: &str = "inspection finished";
const NOTE_TEXT: &str = "pending review";

impl Hub {
    async fn ok(&self, role: AuthRole, tool: &str, args: Value) -> Value {
        let msg = self.call(role, tool, args).await;
        assert!(msg.get("error").is_none(), "{tool}: {}", msg["error"]);
        assert_ne!(msg["result"]["isError"], true);
        serde_json::from_str(msg["result"]["content"][0]["text"].as_str().unwrap()).unwrap()
    }

    async fn index_session(&self) {
        let dir = self.home.path().join("sessions/ws/alpha");
        fs::create_dir_all(&dir).unwrap();
        let rows = [
            json!({"type":"session","version":4,"id":"alpha","createdAt":1000,"cwd":"/ws"}),
            json!({"type":"user/message","seq":1,"time":1001,"data":{"turn":1,"source":{"kind":"user"},
                "content":[{"type":"text","text":"inspect catalogue"}]}}),
            json!({"type":"tool/call","seq":2,"time":1002,"data":{"turn":1,"name":"edit_file",
                "arguments":{"path":"/ws/src/notes.rs"}}}),
            json!({"type":"tool/result","seq":3,"time":1003,"data":{"turn":1,"output":EVENT_TEXT}}),
        ];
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
        let report = self
            .ok(
                Admin,
                GRAPH,
                json!({"operation":"index","source":"dsh","force":true}),
            )
            .await;
        assert_eq!(report["sessions"], 1);
    }
}

#[tokio::test]
async fn peer_cannot_index_or_read_raw_evidence() {
    let hub = Hub::start().await;
    hub.index_session().await;
    let status = json!({"operation":"status"});
    let search = json!({"query":"catalogue"});
    let before = hub.ok(Peer, GRAPH, status.clone()).await;
    let hits = hub.ok(Peer, GRAPH, search.clone()).await;
    assert_eq!(before["sessions"], 1);
    assert_eq!(hits["total"], 1);
    // A force rebuild would no longer be able to reproduce the indexed session.
    let root = hub.home.path();
    fs::rename(root.join("sessions"), root.join("offline")).unwrap();
    for args in [
        json!({"operation":"index"}),
        json!({"operation":" InDeX ","source":"dsh","force":true}),
        json!({"operation":"index","node":"all","force":true}),
        json!({"operation":"event","sessionId":"alpha","seq":3}),
        json!({"operation":" EvEnT ","session_id":"alpha","seq":3,"node":"all"}),
        json!({"operation":"session","session_id":"alpha","mode":"raw"}),
        json!({"mode":" RaW ","query":"catalogue"}),
        json!({"operation":"status","mode":"raw","node":"remote"}),
        // Authorization precedes business validation.
        json!({"operation":"event"}),
        json!({"operation":"index","source":"unknown"}),
    ] {
        hub.denied(GRAPH, args).await;
    }
    hub.denied(
        MEMORY,
        json!({"action":"evidence","sessionId":"alpha","seq":3}),
    )
    .await;
    hub.denied(
        MEMORY,
        json!({"action":"evidence","sessionId":"alpha","seq":3,"mode":"raw","node":"all"}),
    )
    .await;
    let after = hub.ok(Peer, GRAPH, status).await;
    for key in ["sessions", "indexed", "schemaVersion"] {
        assert_eq!(before[key], after[key]);
    }
    assert_eq!(hub.ok(Peer, GRAPH, search).await["hits"], hits["hits"]);
}

#[tokio::test]
async fn admin_can_read_evidence_and_role_is_checked_per_request() {
    let hub = Hub::start().await;
    hub.index_session().await;
    let event = json!({"operation":"event","session_id":"alpha","seq":3});
    let evidence = json!({"action":"evidence","session_id":"alpha","seq":3});
    hub.denied(GRAPH, event.clone()).await;
    let direct = hub.ok(Admin, GRAPH, event.clone()).await;
    assert_eq!(direct["event"]["seq"], 3);
    assert!(direct["event"].to_string().contains(EVENT_TEXT));
    hub.denied(MEMORY, evidence.clone()).await;
    assert_eq!(
        hub.ok(Admin, MEMORY, evidence).await["event"],
        direct["event"]
    );
    let raw = hub
        .ok(
            Admin,
            GRAPH,
            json!({"operation":"session","sessionId":"alpha","mode":"raw"}),
        )
        .await;
    assert!(!raw["entries"].as_array().unwrap().is_empty());
    hub.denied(GRAPH, event).await;
}

#[tokio::test]
async fn peer_keeps_graph_and_memory_retrieval() {
    let hub = Hub::start().await;
    hub.index_session().await;
    for (args, field) in [
        (json!({"operation":"search","query":"catalogue"}), "hits"),
        (json!({"operation":"recall","query":"catalogue"}), "cards"),
        (json!({"operation":"timeline"}), "sessions"),
        (
            json!({"operation":"session","sessionId":"alpha"}),
            "entries",
        ),
        (json!({"operation":"trace","sessionId":"alpha"}), "target"),
        (json!({"operation":"touched","sessionId":"alpha"}), "files"),
        (json!({"operation":"workspaces"}), "workspaces"),
        (json!({"operation":"status"}), "indexed"),
    ] {
        assert!(!hub.ok(Peer, GRAPH, args).await[field].is_null(), "{field}");
    }
    for (args, field) in [
        (json!({"action":"index","query":"catalogue"}), "cards"),
        (
            json!({"action":"index","mode":"cards","query":"catalogue"}),
            "cards",
        ),
        (
            json!({"action":"index","mode":"search","query":"catalogue"}),
            "hits",
        ),
        (json!({"action":"timeline"}), "sessions"),
        (
            json!({"action":"details","sessionId":"alpha","seq":2}),
            "entries",
        ),
    ] {
        let value = hub.ok(Peer, MEMORY, args.clone()).await;
        assert!(!value[field].as_array().unwrap().is_empty(), "{field}");
        if args["action"] != "index" {
            // Only index consumes mode. Other actions do not forward it to Graph.
            let mut extra = args;
            extra["mode"] = json!("raw");
            assert_eq!(hub.ok(Peer, MEMORY, extra).await[field], value[field]);
        }
    }
    for mode in ["raw", " RAW ", "index"] {
        let msg = hub
            .call(Peer, MEMORY, json!({"action":"index","mode":mode}))
            .await;
        assert_eq!(msg["error"]["code"], -32602);
        assert_eq!(msg["error"]["data"]["code"], "SESSIONGRAPH_INVALID_REQUEST");
    }
}

fn disk_image(root: &Path) -> BTreeMap<PathBuf, (SystemTime, Vec<u8>)> {
    let mut image = BTreeMap::new();
    for item in fs::read_dir(root).unwrap() {
        let path = item.unwrap().path();
        let bytes = if path.is_dir() {
            image.extend(disk_image(&path));
            vec![]
        } else {
            fs::read(&path).unwrap()
        };
        let modified = path.metadata().unwrap().modified().unwrap();
        image.insert(path, (modified, bytes));
    }
    image
}

fn indexed_notes(home: &Path) -> Vec<(String, String, String)> {
    let db = rusqlite::Connection::open_with_flags(
        home.join("sessiongraph.db"),
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
    )
    .unwrap();
    db.prepare("SELECT rel_path, body, etag_sha256 FROM memory_notes ORDER BY rel_path")
        .unwrap()
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))
        .unwrap()
        .collect::<rusqlite::Result<_>>()
        .unwrap()
}

fn vault_changes() -> [Value; 6] {
    [
        json!({"action":"vault_save","type":"project","id":"brief","content":"replacement"}),
        json!({"action":"vault_delete","id":"brief"}),
        json!({"action":"vault_consolidate"}),
        json!({"action":"vault_consolidate","dry_run":false}),
        json!({"action":"vault_consolidate","dry_run":true}),
        json!({"action":"vault_consolidate","dryRun":true,"pruneStaleDrafts":true}),
    ]
}

#[tokio::test]
async fn peer_cannot_create_a_vault() {
    let hub = Hub::start().await;
    let root = hub.home.path().join("memory");
    assert!(!root.exists());
    for args in vault_changes() {
        hub.denied(MEMORY, args).await;
        assert!(!root.exists());
    }
}

#[tokio::test]
async fn only_admin_can_change_notes_or_preview_consolidation() {
    let hub = Hub::start().await;
    let root = hub.home.path().join("memory");
    let saved = hub
        .ok(
            Admin,
            MEMORY,
            json!({
                "action":"vault_save","type":"project","id":"brief","content":NOTE_TEXT
            }),
        )
        .await;
    let note = root.join("global/project/brief.md");
    assert!(note.is_file() && root.join("MEMORY.md").is_file());
    let list = json!({"action":"vault_list"});
    let before = hub.ok(Peer, MEMORY, list.clone()).await;
    assert_eq!(before["notes"][0]["content"], NOTE_TEXT);
    let context = hub.ok(Peer, MEMORY, json!({"action":"context"})).await;
    assert!(context["context"].as_str().unwrap().contains(NOTE_TEXT));
    let image = disk_image(&root);
    let indexed = indexed_notes(hub.home.path());
    assert_eq!(indexed.len(), 1);
    for args in vault_changes() {
        hub.denied(MEMORY, args).await;
        assert_eq!(disk_image(&root), image);
    }
    hub.denied(
        MEMORY,
        json!({
            "action":"vault_save", "id":"brief", "kind":"project",
            "body":"update", "ifMatch":saved["etag"]
        }),
    )
    .await;
    hub.denied(
        MEMORY,
        json!({"action":"vault_consolidate","prune_stale":true,"if_match":saved["etag"]}),
    )
    .await;
    assert_eq!(disk_image(&root), image);
    assert_eq!(indexed_notes(hub.home.path()), indexed);
    let after = hub.ok(Peer, MEMORY, list).await;
    assert_eq!(before["etag"], after["etag"]);
    assert_eq!(before["notes"], after["notes"]);
    let preview = hub
        .ok(
            Admin,
            MEMORY,
            json!({"action":"vault_consolidate","dryRun":true}),
        )
        .await;
    assert_eq!(preview["dry_run"], true);
    assert_eq!(disk_image(&root), image);
    let updated = hub
        .ok(
            Admin,
            MEMORY,
            json!({"action":"vault_save","id":"brief","type":"project","content":"approved"}),
        )
        .await;
    assert_eq!(updated["note"]["content"], "approved");
    for args in [
        json!({"action":"vault_consolidate"}),
        json!({"action":"vault_consolidate","dry_run":false}),
    ] {
        assert_eq!(hub.ok(Admin, MEMORY, args).await["dry_run"], false);
    }
    let deleted = hub
        .ok(Admin, MEMORY, json!({"action":"vault_delete","id":"brief"}))
        .await;
    assert_eq!(deleted["deleted"], true);
    assert!(!note.exists());
    assert!(indexed_notes(hub.home.path()).is_empty());
}
