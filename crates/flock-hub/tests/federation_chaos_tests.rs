//! Loopback-only fault injection at the federation RPC and SessionGraph boundaries.

use axum::{Json, Router, http::StatusCode, response::IntoResponse, routing::post};
use flock_core::{
    ChatMessage, FederationConfig, FederationFrame, FederationInboundToken, FederationRoomLink,
    FlockError, HarnessKind, PeerEndpoint, PeerProfile, ROOMS_READ, RemoteHubRecord, SESSIONGRAPH,
    WS, now_unix_ms,
};
use flock_hub::HubState;
use flock_hub::federation::{FederationCallerContext, HubRuntimeState, handle_federation_rpc};
use flock_sessiongraph::{IndexRequest, SessionGraphConfig, SessionGraphEngine, SessionGraphError};
use flock_store::FlockStore;
use futures_util::{SinkExt, StreamExt};
use rusqlite::{Connection, params};
use serde_json::{Value, json};
use std::{
    sync::{Arc, Mutex, atomic::Ordering},
    time::{Duration, Instant},
};
use tokio::{
    net::{TcpListener, TcpStream},
    task::JoinHandle,
    time::timeout,
};
use tokio_tungstenite::{
    MaybeTlsStream, WebSocketStream, connect_async, tungstenite::client::IntoClientRequest,
};

const METHOD: &str = "sessiongraph_query";
const GRAPH: &str = "/api/v1/federation/sessiongraph/query";
const READER: &str = "test-caller-alpha";

fn reader() -> FederationInboundToken {
    FederationInboundToken {
        id: READER.into(),
        label: "Reader".into(),
        token: "sample_tok_a".into(),
        created_at: 0,
        remote_node_id: None,
        scopes: vec![SESSIONGRAPH.into(), ROOMS_READ.into(), WS.into()],
        allowed_workspaces: None,
        allowed_sources: None,
    }
}

struct Node {
    state: Arc<HubState>,
    _dir: tempfile::TempDir,
}

impl Node {
    fn new(token: FederationInboundToken) -> Self {
        Self::with_tokens(vec![token])
    }

    fn with_tokens(inbound_tokens: Vec<FederationInboundToken>) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let home = root.join("flock");
        let store = FlockStore::open(&home).unwrap();
        let paths = flock_assets::AssetPaths::for_sandbox(
            root.join("home"),
            home.clone(),
            root.join("dsh"),
            root.join("gemini"),
            root.join("repo"),
        );
        let cfg = FederationConfig {
            enabled: true,
            discoverable: false,
            allow_lan_pairing: false,
            inbound_tokens,
            ..Default::default()
        };
        flock_core::save_federation_config(&home.join("federation.json"), &cfg).unwrap();
        let layout =
            flock_adapter_antigravity::AntigravityLayout::from_installer_paths(&paths.installer);
        let adapter = flock_adapter_antigravity::AntigravityRuntimeAdapter::with_layout(layout)
            .without_system_agy_probe();
        let mut config = SessionGraphConfig::isolated(root.join("graph.db"));
        config.flock_db_path = Some(home.join("flock.db"));
        config.num_threads = 1;
        let graph = SessionGraphEngine::new(config);
        graph.index(IndexRequest::default()).unwrap();
        let state = HubState::with_all_options_and_tokens(
            store,
            None,
            None,
            0,
            Arc::new(graph),
            root.join("graph.json"),
            Arc::new(flock_hub::state::LiveHarnessManager),
            paths,
            adapter,
        );
        Self { state, _dir: dir }
    }

    async fn inbound(&self, params: Value) -> flock_core::Result<Value> {
        let scopes = reader().scopes;
        let caller = FederationCallerContext {
            token_id: Some(READER),
            verified_node_id: None,
            scopes: Some(&scopes),
        };
        handle_federation_rpc(&self.state, true, caller, METHOD, params).await
    }
}

fn writes() -> [Value; 4] {
    [
        json!({"operation":"index"}),
        json!({"operation":"search","force":true}),
        json!({"operation":"rebuild"}),
        json!({"operation":"delete"}),
    ]
}

#[tokio::test]
async fn inbound_graph_rejects_writes_before_execution() {
    let node = Node::new(reader());
    assert_eq!(
        node.inbound(json!({"operation":"status"})).await.unwrap()["sessions"],
        0
    );
    for body in writes() {
        let err = node.inbound(body).await.unwrap_err();
        assert!(
            matches!(err, FlockError::PermissionDenied(ref msg) if msg.contains("read operations"))
        );
    }
}

struct Server {
    url: String,
    task: JoinHandle<()>,
}

impl Drop for Server {
    fn drop(&mut self) {
        self.task.abort();
    }
}

async fn serve(app: Router) -> Server {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let task = tokio::spawn(async move {
        axum::serve(
            listener,
            app.into_make_service_with_connect_info::<std::net::SocketAddr>(),
        )
        .await
        .unwrap();
    });
    Server { url, task }
}

fn remote(id: &str, url: &str) -> RemoteHubRecord {
    RemoteHubRecord {
        id: id.into(),
        display_name: format!("Node {id}"),
        peer_prefix: id.into(),
        remote_node_id: Some(id.into()),
        os: None,
        url: url.into(),
        fallback_urls: vec![],
        auth_token: reader().token,
        mode: Default::default(),
        enabled: true,
        auto_sync_peers: false,
        exposed_remote_peers: None,
        last_seen_at: None,
        last_error: None,
        created_at: 0,
        updated_at: 0,
    }
}

impl Node {
    async fn online(&self, id: &str, url: &str) {
        self.state
            .store
            .upsert_remote_hub(&remote(id, url))
            .unwrap();
        self.state.federation.hub_runtime.write().await.insert(
            id.into(),
            HubRuntimeState {
                online: true,
                ..Default::default()
            },
        );
    }

    async fn query(&self, target: &str, params: Value) -> Result<Value, SessionGraphError> {
        self.state
            .federation
            .query_federated_sessiongraph(
                &self.state,
                serde_json::from_value(params).unwrap(),
                Some(target),
            )
            .await
    }
}

type Socket = WebSocketStream<MaybeTlsStream<TcpStream>>;

async fn frame(socket: &mut Socket) -> FederationFrame {
    let msg = timeout(Duration::from_secs(3), socket.next())
        .await
        .expect("WS frame timeout")
        .expect("WS closed")
        .unwrap();
    serde_json::from_str(msg.to_text().unwrap()).unwrap()
}

// Use the hub's real bidirectional link. The bound peer completes the upgrade,
// reads Hello and stays silent unless the test explicitly delivers a reply.
struct SilentPeer {
    socket: Socket,
    _ws: Server,
    _http: Server,
    hub: RemoteHubRecord,
    requests: Arc<Mutex<Vec<Value>>>,
    node: Node,
}

impl SilentPeer {
    async fn start(stale: bool, hang_http: bool) -> Self {
        let mut token = reader();
        token.remote_node_id = Some("silent".into());
        let node = Node::new(token);
        let requests = Arc::new(Mutex::new(Vec::new()));
        let log = Arc::clone(&requests);
        let http = serve(Router::new().fallback(post(move |Json(body): Json<Value>| {
            log.lock().unwrap().push(body);
            async move {
                if hang_http {
                    std::future::pending::<()>().await;
                }
                Json(json!({"operation":"search","hits":[{"sessionId":"recovered"}]}))
            }
        })))
        .await;
        let hub = remote("silent", &http.url);
        let ws = serve(flock_hub::build_router(Arc::clone(&node.state))).await;
        let mut req = format!("{}/ws/federation", ws.url.replace("http://", "ws://"))
            .into_client_request()
            .unwrap();
        req.headers_mut()
            .insert("Authorization", "Bearer sample_tok_a".parse().unwrap());
        let (mut socket, _) = connect_async(req).await.unwrap();
        assert!(matches!(
            frame(&mut socket).await,
            FederationFrame::Hello { .. }
        ));
        let conn = node
            .state
            .federation
            .get_active_conn_for_hub(&hub)
            .await
            .unwrap();
        if stale {
            // Age only the idle timestamp, avoiding a race with the 22s watchdog.
            conn.last_inbound_ms
                .store(now_unix_ms() - 16_000, Ordering::Relaxed);
        }
        Self {
            socket,
            _ws: ws,
            _http: http,
            hub,
            requests,
            node,
        }
    }

    async fn call(
        &self,
        method: &str,
        body: &Value,
        budget: Duration,
    ) -> flock_core::Result<Value> {
        let state = &self.node.state;
        timeout(
            budget + Duration::from_millis(500),
            state.federation.rpc_to_hub(
                state,
                &self.hub,
                method,
                if method == METHOD {
                    GRAPH
                } else {
                    "/api/v1/federation/dispatch"
                },
                body,
                budget,
            ),
        )
        .await
        .expect("RPC exceeded the shared deadline")
    }

    async fn received(&mut self, expected: &str, body: &Value) -> String {
        let FederationFrame::RpcRequest {
            rpc_id,
            method,
            params,
        } = frame(&mut self.socket).await
        else {
            panic!("expected WS RPC")
        };
        assert_eq!(method, expected);
        assert_eq!(&params, body);
        rpc_id
    }
}

fn search() -> Value {
    json!({"operation":"search","query":"orchard"})
}

#[tokio::test]
async fn silent_after_upgrade_read_reaches_http_once() {
    let mut peer = SilentPeer::start(false, false).await;
    let body = search();
    let result = peer.call(METHOD, &body, Duration::from_secs(2)).await;
    peer.received(METHOD, &body).await;
    assert_eq!(result.unwrap()["hits"][0]["sessionId"], "recovered");
    assert_eq!(*peer.requests.lock().unwrap(), [body]);
    let manager = &peer.node.state.federation;
    let conn = manager
        .get_active_conn_for_hub(&peer.hub)
        .await
        .expect("fresh link retained");
    assert!(conn.pending_rpcs.lock().unwrap().is_empty());
}

#[tokio::test]
async fn stale_read_http_hang_cannot_restart_the_ws_budget() {
    let mut peer = SilentPeer::start(true, true).await;
    let body = search();
    let budget = Duration::from_secs(2);
    let start = Instant::now();
    let err = peer.call(METHOD, &body, budget).await.unwrap_err();
    let elapsed = start.elapsed();
    peer.received(METHOD, &body).await;
    assert!(err.to_string().contains("timed out"), "{err}");
    assert_eq!(*peer.requests.lock().unwrap(), [body]);
    assert!(
        elapsed >= budget - Duration::from_millis(100),
        "{elapsed:?}"
    );
    let manager = &peer.node.state.federation;
    assert!(manager.get_active_conn_for_hub(&peer.hub).await.is_none());
}

#[tokio::test]
async fn graph_writes_never_reach_either_transport_and_dispatch_is_not_replayed() {
    let mut peer = SilentPeer::start(true, false).await;
    let budget = Duration::from_millis(700);
    for body in writes() {
        assert!(matches!(
            peer.call(METHOD, &body, budget).await,
            Err(FlockError::PermissionDenied(_))
        ));
    }
    // A legitimate non-idempotent RPC is queued exactly once. It must be
    // the first request on the wire, with no HTTP retry after its timeout.
    let body = json!({"message":"sample"});
    let err = peer
        .call("dispatch_message", &body, budget)
        .await
        .unwrap_err();
    peer.received("dispatch_message", &body).await;
    assert!(err.to_string().contains("timed out"), "{err}");
    assert!(peer.requests.lock().unwrap().is_empty());
}

impl Node {
    async fn mock<F, Fut, R>(&self, id: &str, handler: F) -> Server
    where
        F: Fn(Value) -> Fut + Clone + Send + Sync + 'static,
        Fut: Future<Output = R> + Send + 'static,
        R: IntoResponse + 'static,
    {
        let app = Router::new().route(GRAPH, post(move |Json(q): Json<Value>| handler(q)));
        let server = serve(app).await;
        self.online(id, &server.url).await;
        server
    }
}

fn diagnostic(id: &str, code: &str, status: u16, retryable: bool, error: &str) -> Value {
    json!({"hubId":id,"displayName":format!("Node {id}"),"code":code,
           "status":status,"retryable":retryable,"error":error})
}

const PRIVATE_BODY: &str = "private report /var/private/records https://example.invalid/internal";

fn assert_scrubbed(value: &Value) {
    let text = value.to_string();
    for marker in [
        "private",
        "http://",
        "https://",
        "127.0.0.1",
        "example.invalid",
    ] {
        assert!(!text.contains(marker), "{text}");
    }
}

#[tokio::test]
async fn mixed_failures_keep_healthy_hits_and_safe_diagnostics_until_deadline() {
    let node = Node::new(reader());
    let good = node
        .mock("healthy", |_| async {
            Json(json!({"operation":"search","total":2,
            "hits":[{"sessionId":"first","seq":1},{"sessionId":"second","seq":2}],
            "remoteErrors":[{"error":PRIVATE_BODY}],"unavailableNodes":[{"reason":PRIVATE_BODY}]}))
        })
        .await;
    let _fail = node
        .mock("broken", |_| async {
            (StatusCode::INTERNAL_SERVER_ERROR, PRIVATE_BODY)
        })
        .await;
    let _malformed = node.mock("malformed", |_| async { "{\"hits\":[" }).await;
    let _missing = node
        .mock("missing", |_| async {
            Json(json!({"operation":"search","total":1}))
        })
        .await;
    let (started, mut requests) = tokio::sync::mpsc::unbounded_channel();
    let _slow = node
        .mock("slow", move |_| {
            started.send(()).unwrap();
            std::future::pending::<StatusCode>()
        })
        .await;
    for id in ["offline", "disabled"] {
        let mut hub = remote(id, &good.url);
        hub.enabled = id != "disabled";
        node.state.store.upsert_remote_hub(&hub).unwrap();
    }
    let result = timeout(Duration::from_secs(19), node.query("all", search()))
        .await
        .expect("search deadline was not enforced")
        .unwrap();
    requests
        .try_recv()
        .expect("the slow peer was actually contacted");
    assert_eq!(result["total"], 2);
    assert_eq!(ids(&result["hits"]), ["first", "second"]);
    for row in result["hits"].as_array().unwrap() {
        assert_eq!(row["nodeId"], "healthy");
    }
    assert_scrubbed(&result);
    let schema = |id| {
        diagnostic(
            id,
            "incompatible_schema",
            502,
            false,
            "incompatible sessiongraph response",
        )
    };
    // The hub maps an upstream 500 to a retryable gateway failure.
    assert_eq!(
        result["remoteErrors"],
        json!([
            diagnostic("broken", "remote_error", 502, true, "remote query failed"),
            schema("malformed"),
            schema("missing"),
            diagnostic("slow", "timeout", 504, true, "remote query timed out")
        ])
    );
    assert_eq!(
        result["unavailableNodes"],
        json!([
            {"hubId":"disabled","displayName":"Node disabled","reason":"disabled"},
            {"hubId":"offline","displayName":"Node offline","reason":"offline"}
        ])
    );
}

#[tokio::test]
async fn detail_failure_keeps_its_cause_after_a_local_miss_and_on_explicit_target() {
    let node = Node::new(reader());
    let _server = node
        .mock("away", |q| async move {
            let status = match q["operation"].as_str().unwrap() {
                "session" => StatusCode::FORBIDDEN,
                "event" => StatusCode::INTERNAL_SERVER_ERROR,
                "trace" => StatusCode::GATEWAY_TIMEOUT,
                _ => StatusCode::BAD_REQUEST,
            };
            (status, PRIVATE_BODY)
        })
        .await;
    for (op, expected) in [
        (
            "session",
            diagnostic(
                "away",
                "FED_PERMISSION_DENIED",
                403,
                false,
                "permission denied",
            ),
        ),
        (
            "event",
            diagnostic("away", "remote_error", 502, true, "remote query failed"),
        ),
        (
            "trace",
            diagnostic("away", "timeout", 504, true, "remote query timed out"),
        ),
    ] {
        for target in ["all", "away"] {
            let req = json!({"operation":op,"sessionId":"remote-only","seq":1});
            let err = node.query(target, req).await.unwrap_err();
            let SessionGraphError::Io(msg) = err else {
                panic!("{op} on {target}: {err:?}")
            };
            let info: Value = serde_json::from_str(&msg).unwrap();
            assert_eq!(info, expected);
            assert_scrubbed(&info);
        }
    }
}

fn ids(rows: &Value) -> Vec<&str> {
    rows.as_array()
        .unwrap()
        .iter()
        .map(|r| r["sessionId"].as_str().unwrap())
        .collect()
}

// Alternate which peer wins the network race. A tie on score and time
// should still be broken by the stable hub order.
#[tokio::test]
async fn rank_only_hits_use_zero_based_rrf_and_ignore_completion_order() {
    use std::sync::atomic::AtomicUsize;
    let node = Node::new(reader());
    let turn = Arc::new(AtomicUsize::new(0));
    let mut servers = Vec::new();
    for (idx, name) in ["east", "west"].into_iter().enumerate() {
        let turn = Arc::clone(&turn);
        servers.push(
            node.mock(name, move |_| {
                let delay = turn.load(Ordering::Relaxed) % 2 == idx;
                async move {
                    if delay {
                        tokio::time::sleep(Duration::from_millis(35)).await;
                    }
                    let hits = if name == "east" {
                        json!([{"sessionId":"strong","time":1},{"sessionId":"tie-east","time":2}])
                    } else {
                        json!([{"sessionId":"top","time":3},{"sessionId":"tie-west","time":2},
                           {"sessionId":"third"},{"sessionId":"fourth"},{"sessionId":"fifth"},
                           {"sessionId":"weak","time":99999}])
                    };
                    Json(json!({"hits":hits}))
                }
            })
            .await,
        );
    }
    for i in 0..4 {
        turn.store(i, Ordering::Relaxed);
        let value = node.query("all", search()).await.unwrap();
        assert_eq!(
            ids(&value["hits"]),
            [
                "top", "strong", "tie-east", "tie-west", "third", "fourth", "fifth", "weak"
            ]
        );
    }
    // A calibrated score strictly between 1/61 and 1/60 distinguishes
    // rank 0 from rank 1 without exposing a synthetic score to callers.
    let _boundary = node
        .mock("boundary", |_| async {
            Json(json!({"hits":[{"sessionId":"between","score":0.0165}]}))
        })
        .await;
    let value = node.query("all", search()).await.unwrap();
    assert_eq!(
        &ids(&value["hits"])[..4],
        ["top", "strong", "between", "tie-east"]
    );
}

#[tokio::test]
async fn finite_scores_are_calibrated_per_corpus_before_sorting() {
    let node = Node::new(reader());
    let _large = node
        .mock("large", |_| async {
            Json(json!({"hits":[{"sessionId":"low","score":20.0,"time":999},
                           {"sessionId":"high","score":100.0,"time":1}]}))
        })
        .await;
    let _unit = node
        .mock("unit", |_| async {
            Json(json!({"hits":[{"sessionId":"medium","score":0.9,"time":9},
                           {"sessionId":"newer","score":0.9,"time":11}]}))
        })
        .await;
    let out = node.query("all", search()).await.unwrap();
    assert_eq!(ids(&out["hits"]), ["high", "newer", "medium", "low"]);
}

#[tokio::test]
async fn session_seq_is_node_scoped_but_explicit_ids_deduplicate_globally() {
    let node = Node::new(reader());
    let _left = node
        .mock("left", |_| async {
            Json(json!({"hits":[
            {"sessionId":"shared","seq":1,"source":"dsh","nodeId":"right"},
            {"sessionId":"shared","seq":1,"source":"dsh"},
            {"sessionId":"shared","seq":2,"source":"dsh"},
            {"sessionId":"left-msg","messageId":"same","time":1},
            {"sessionId":"left-event","eventId":"same","time":4}
        ],"total":5}))
        })
        .await;
    let _right = node
        .mock("right", |_| async {
            Json(json!({"hits":[
            {"sessionId":"shared","seq":1,"source":"dsh","nodeId":"left"},
            {"sessionId":"right-msg","messageId":"same","time":3},
            {"sessionId":"right-event","eventId":"same","time":2}
        ],"total":3}))
        })
        .await;
    let out = node.query("all", search()).await.unwrap();
    assert_eq!(out["total"], 5);
    assert_eq!(out["hasMore"], false);
    let hits = out["hits"].as_array().unwrap();
    assert_eq!(hits.len(), 5);
    for (id, seq) in [("left", 1), ("left", 2), ("right", 1)] {
        assert_eq!(
            hits.iter()
                .filter(|row| row["nodeId"] == id
                    && row["sessionId"] == "shared"
                    && row["seq"] == seq)
                .count(),
            1
        );
    }
    assert!(ids(&out["hits"]).contains(&"right-msg"));
    assert!(ids(&out["hits"]).contains(&"left-event"));
}

fn assert_flags(out: &Value, more: bool, capped: bool, clipped: bool) {
    assert_eq!(out["hasMore"], more);
    assert_eq!(out["candidateCapped"], capped);
    assert_eq!(out["snippetsClipped"], clipped);
    assert_eq!(out["truncated"], more || capped || clipped);
}

#[tokio::test]
async fn offset_crosses_200_per_node_and_merges_before_slicing() {
    let node = Node::new(reader());
    let mut servers = Vec::new();
    for (i, name) in ["even", "odd"].into_iter().enumerate() {
        servers.push(
            node.mock(name, move |q| async move {
                let start = q["offset"].as_u64().unwrap() as usize;
                let limit = q["limit"].as_u64().unwrap() as usize;
                let end = (start + limit).min(205);
                let rows: Vec<_> = (start..end)
                    .map(|n| {
                        let k = 2 * n + i;
                        json!({"sessionId":k.to_string(),"lastAt":500-k})
                    })
                    .collect();
                // Legacy timeline protocol has no total.
                Json(json!({"sessions":rows,"truncated":end<205}))
            })
            .await,
        );
    }
    for (offset, limit, more) in [(398, 6, true), (406, 10, false), (410, 5, false)] {
        let out = node
            .query(
                "all",
                json!({"operation":"timeline","offset":offset,"limit":limit}),
            )
            .await
            .unwrap();
        let expected: Vec<_> = (offset..410.min(offset + limit))
            .map(|i| i.to_string())
            .collect();
        assert_eq!(ids(&out["sessions"]), expected);
        assert_eq!(out["total"], 410);
        assert_flags(&out, more, false, false);
    }
}

#[tokio::test]
async fn candidate_limit_is_distinct_from_clipped_snippets_and_pagination() {
    let node = Node::new(reader());
    let _server = node
        .mock("full", |q| async move {
            let count = if q["query"] == "clipped" { 1 } else { 2001 };
            let start = q["offset"].as_u64().unwrap();
            let end = (start + q["limit"].as_u64().unwrap()).min(count);
            let hits: Vec<_> = (start..end)
                .map(|n| json!({"sessionId":n.to_string(),"seq":1}))
                .collect();
            Json(json!({"hits":hits,"total":count,"hasMore":end<count,
                    "snippetsClipped":count==1,"truncated":true}))
        })
        .await;
    let out = node
        .query("all", json!({"query":"capped","offset":1998,"limit":5}))
        .await
        .unwrap();
    assert_eq!(out["total"], 2001);
    assert_eq!(ids(&out["hits"]), ["1998", "1999"]);
    assert_flags(&out, true, true, false);
    let out = node.query("all", json!({"query":"clipped"})).await.unwrap();
    assert_eq!(out["total"], 1);
    assert_flags(&out, false, false, true);
}

const VISIBLE: &str = "group-visible";
const HIDDEN: &str = "group-hidden";
const UNLINKED: &str = "group-unlinked";

// Seed additional harness summaries without scanning any user directories.
fn seed_session(db: &Connection, id: &str, source: &str, workspace: &str, at: i64) {
    db.execute("INSERT INTO session(id,source,workspace,created_at,last_at,entries,source_path,source_mtime,source_size)
        VALUES(?1,?2,?3,?4,?4,1,'fixture/' || ?1,0,0)",params![id,source,workspace,at]).unwrap();
    db.execute(
        "INSERT INTO entry(session_id,seq,time,kind,text) VALUES(?1,1,?2,'user','orchard')",
        params![id, at],
    )
    .unwrap();
    db.execute(
        "INSERT INTO entry_fts(rowid,tokens) VALUES(?1,'orchard')",
        [db.last_insert_rowid()],
    )
    .unwrap();
}

const SECOND: &str = "test-caller-beta";

fn rooms(token: FederationInboundToken) -> Node {
    let second = FederationInboundToken {
        id: SECOND.into(),
        token: "sample_tok_b".into(),
        ..reader()
    };
    let node = Node::with_tokens(vec![token, second]);
    let store = &node.state.store;
    for (id, owner) in [
        (VISIBLE, Some(READER)),
        (HIDDEN, Some(SECOND)),
        (UNLINKED, None),
    ] {
        store
            .ensure_room(Some(id), Some(&format!("orchard {id}")))
            .unwrap();
        store
            .insert_message(&ChatMessage {
                id: format!("msg-{id}"),
                room_id: id.into(),
                from_peer: "writer".into(),
                from_session: None,
                content: format!("note for {id}"),
                reply_to: None,
                hop_count: 0,
                attachments: vec![],
                created_at: now_unix_ms(),
                token_usage: None,
            })
            .unwrap();
        if let Some(owner) = owner {
            store
                .upsert_federation_room_link(&FederationRoomLink {
                    local_room_id: id.into(),
                    remote_hub_id: "origin".into(),
                    remote_room_id: format!("remote-{id}"),
                    remote_peer_id: "writer".into(),
                    local_peer_id: "local".into(),
                    origin_token_id: Some(owner.into()),
                    verified_node_id: None,
                    updated_at: now_unix_ms(),
                })
                .unwrap();
        }
    }
    let graph = &node.state.sessiongraph;
    let report = graph.index(IndexRequest::default()).unwrap();
    assert_eq!(report.sessions, 3, "{report:?}");
    let db = Connection::open(graph.index_path()).unwrap();
    seed_session(&db, "group-local", "dsh", "flock", 100);
    // The room scanner doesn't emit file activity. Materialize one shared
    // path and one inaccessible path to test contributor-level aggregation.
    for (id, path, tool, count, last) in [
        (VISIBLE, "shared.rs", "read", 1, 100),
        ("group-local", "shared.rs", "write", 2, 110),
        (HIDDEN, "shared.rs", "hidden-tool", 20, 999),
        (UNLINKED, "unlinked.rs", "other", 42, 1000),
    ] {
        db.execute(
            "INSERT INTO session_file(path,session_id,source,workspace,tool_name,count,last_at)
            SELECT ?1,id,source,workspace,?2,?3,?4 FROM session WHERE id=?5",
            params![path, tool, count, last, id],
        )
        .unwrap();
    }
    node
}

fn assert_no_hidden(value: &Value) {
    for id in [HIDDEN, UNLINKED, "unlinked.rs", "hidden-tool"] {
        assert!(!value.to_string().contains(id), "{value}");
    }
}

#[tokio::test]
async fn room_counts_search_and_files_use_only_authorized_contributors() {
    let node = rooms(reader());
    let all = node.query("local", search()).await.unwrap();
    assert_eq!(all["total"], 4, "{all}");
    for (op, key, total) in [
        ("search", "hits", 2),
        ("timeline", "sessions", 2),
        ("workspaces", "workspaces", 1),
        ("touched", "files", 1),
    ] {
        let mut q = json!({"operation":op});
        if op == "search" {
            q["query"] = json!("orchard");
        }
        let out = node.inbound(q.clone()).await.unwrap();
        assert_no_hidden(&out);
        assert_eq!(out["total"], total, "{out}");
        assert_eq!(out[key].as_array().unwrap().len(), total);
        assert_flags(&out, false, false, false);
        match op {
            "workspaces" => {
                let ws = &out[key][0];
                assert_eq!(ws["sessions"], 2);
                assert_eq!(ws["entries"], 2);
                assert_eq!(ws["workspace"], "flock");
                assert_eq!(ws["sources"], json!(["dsh", "flock_rooms"]));
            }
            "touched" => assert_eq!(
                out[key],
                json!([{
                    "path":"shared.rs","count":3,"lastAt":110,"tools":["read","write"],
                    "sessionIds":["group-local",VISIBLE]
                }])
            ),
            _ => {
                let mut matched = ids(&out[key]);
                matched.sort_unstable();
                assert_eq!(matched, ["group-local", VISIBLE]);
            }
        }
        q["limit"] = json!(0);
        let counts = node.inbound(q).await.unwrap();
        assert_eq!(counts["total"], total);
        assert_eq!(counts[key], json!([]));
        assert_flags(&counts, true, false, false);
        assert_no_hidden(&counts);
    }
    let status = node.inbound(json!({"operation":"status"})).await.unwrap();
    assert_eq!(
        status,
        json!({"operation":"status","sessions":2,"entries":2,"workspaces":1,
        "indexed":true,"bySource":[{"source":"dsh","sessions":1,"entries":1},
                                    {"source":"flock_rooms","sessions":1,"entries":1}]})
    );
}

async fn denied(node: &Node, op: &str, id: &str) {
    let err = node
        .inbound(json!({"operation":op,"sessionId":id,"seq":1}))
        .await
        .unwrap_err();
    assert!(
        matches!(err,FlockError::PermissionDenied(ref msg)
        if msg=="session is not accessible to this federation caller"),
        "{err}"
    );
}

#[tokio::test]
async fn room_detail_reads_and_ambiguous_prefixes_do_not_enumerate_other_rooms() {
    let node = rooms(reader());
    for op in ["session", "event", "trace"] {
        let out = node
            .inbound(json!({"operation":op,"sessionId":VISIBLE,"seq":1}))
            .await
            .unwrap();
        assert_eq!(out["session"]["sessionId"], VISIBLE);
        assert_no_hidden(&out);
        for id in [HIDDEN, UNLINKED, "group-", "group-h", "absent"] {
            denied(&node, op, id).await;
        }
    }
    let out = node
        .inbound(json!({"operation":"search","query":"orchard","sessionId":"group-"}))
        .await
        .unwrap();
    assert_eq!(out["total"], 0);
    assert_no_hidden(&out);
}

fn register_cloud_peer(store: &FlockStore, id: &str, token_id: &str) {
    store
        .upsert_peer(&PeerProfile {
            id: id.into(),
            display_name: "Cloud".into(),
            aliases: vec![],
            harness_kind: HarnessKind::Cloud,
            capabilities: vec![],
            description: String::new(),
            endpoint: PeerEndpoint::CloudPull {
                node_id: None,
                token_id: Some(token_id.into()),
            },
            permissions: Default::default(),
        })
        .unwrap();
}

#[tokio::test]
async fn cloud_opt_in_and_withdrawal_take_effect_without_reindexing() {
    let node = rooms(reader());
    let store = &node.state.store;
    register_cloud_peer(store, "cloud-reader", READER);
    let timeline = json!({"operation":"timeline","source":"flock_rooms"});
    for enabled in [false, true, false] {
        let opt_in = if enabled {
            vec!["cloud-reader".into()]
        } else {
            vec![]
        };
        store.set_room_cloud_opt_in_peers(VISIBLE, &opt_in).unwrap();
        let out = node.inbound(timeline.clone()).await.unwrap();
        if enabled {
            assert_eq!(ids(&out["sessions"]), [VISIBLE]);
            assert!(
                node.inbound(json!({"operation":"session","sessionId":VISIBLE}))
                    .await
                    .is_ok()
            );
        } else {
            assert_eq!(out["total"], 0);
            denied(&node, "event", VISIBLE).await;
        }
        denied(&node, "session", HIDDEN).await;
    }
}

#[tokio::test]
async fn room_link_requires_rooms_read_in_the_stored_scopes() {
    let mut token = reader();
    token.scopes = vec![SESSIONGRAPH.into()];
    let node = rooms(token);
    let out = node.inbound(search()).await.unwrap();
    assert_eq!(ids(&out["hits"]), ["group-local"]);
    denied(&node, "trace", VISIBLE).await;
}

fn acl_node(token: FederationInboundToken) -> Node {
    let node = Node::new(token);
    let db = Connection::open(node.state.sessiongraph.index_path()).unwrap();
    for (id, source, workspace) in [
        ("root", "dsh", "/repo"),
        ("child", "dsh", "/repo/src"),
        ("sibling", "dsh", "/repository"),
        ("traversal", "dsh", "/repo/../outside"),
        ("nested", "dsh", r"C:\repo\src"),
        ("mixed", "dsh", r"c:\REPO\pkg"),
        ("unrelated", "dsh", r"C:\repository"),
        ("other", "claude", "/repo"),
    ] {
        seed_session(&db, id, source, workspace, 42);
    }
    node
}

#[tokio::test]
async fn workspace_segments_and_source_allowlists_intersect_before_counting() {
    let mut token = reader();
    token.allowed_workspaces = Some(vec!["/repo/".into(), "C:/repo".into()]);
    token.allowed_sources = Some(vec!["dsh".into()]);
    let node = acl_node(token);
    let mut expected = vec!["child", "nested", "root"];
    if cfg!(windows) {
        expected.insert(1, "mixed");
    }
    for (q, key) in [
        (search(), "hits"),
        (json!({"operation":"timeline"}), "sessions"),
    ] {
        let out = node.inbound(q).await.unwrap();
        let mut rows = ids(&out[key]);
        rows.sort_unstable();
        assert_eq!(rows, expected);
        assert_eq!(out["total"], expected.len());
    }
    for id in ["sibling", "unrelated", "traversal", "other"] {
        denied(&node, "session", id).await;
    }
}

#[tokio::test]
async fn empty_allowlists_and_a_revoked_token_fail_closed_on_existing_calls() {
    for field in ["workspaces", "sources", "revoked"] {
        let mut token = reader();
        match field {
            "workspaces" => token.allowed_workspaces = Some(vec![]),
            "sources" => token.allowed_sources = Some(vec![]),
            _ => {}
        }
        let node = acl_node(token);
        if field == "revoked" {
            assert_eq!(node.inbound(search()).await.unwrap()["total"], 8);
            assert!(
                node.state
                    .federation
                    .revoke_inbound_token(READER)
                    .await
                    .unwrap()
            );
        }
        assert_eq!(node.inbound(search()).await.unwrap()["total"], 0);
        let out = node.inbound(json!({"operation":"status"})).await.unwrap();
        assert_eq!(out["sessions"], 0);
        assert_eq!(out["indexed"], false);
        denied(&node, "session", "root").await;
    }
}

fn history() -> Node {
    let node = Node::new(reader());
    let db = Connection::open(node.state.sessiongraph.index_path()).unwrap();
    let now = now_unix_ms();
    seed_session(&db, "recent", "dsh", "/repo", now - 10_000);
    seed_session(&db, "older", "dsh", "/repo", now - 120_000);
    node
}

#[tokio::test]
async fn since_ago_zero_normal_and_maximum_override_a_conflicting_since() {
    let node = history();
    for (age, expected) in [
        (0, vec![]),
        (60_000, vec!["recent"]),
        (i64::MAX, vec!["recent", "older"]),
    ] {
        let out = node
            .inbound(json!({"operation":"timeline","since":0,"sinceAgoMs":age}))
            .await
            .unwrap();
        assert_eq!(ids(&out["sessions"]), expected);
        assert_eq!(out["total"], expected.len());
    }
    let err = node
        .inbound(json!({"operation":"timeline","sinceAgoMs":-1}))
        .await
        .unwrap_err();
    assert!(matches!(err, FlockError::InvalidRequest(_)));
}

#[tokio::test]
async fn concurrent_peers_use_their_own_clock_for_relative_windows() {
    let client = Node::new(reader());
    let fast = history();
    let slow = history();
    let fast_server = serve(flock_hub::build_router(Arc::clone(&fast.state))).await;
    let slow_server = serve(flock_hub::build_router(Arc::clone(&slow.state))).await;
    let state = &client.state;
    let read = |hub: RemoteHubRecord, skew: i64| async move {
        // Express client time in each peer's reference frame. This is
        // equivalent to shifting both the remote clock and its data by skew,
        // without mocking the production clock or modifying system time.
        let client_now = now_unix_ms() - skew;
        let mut body = json!({"operation":"timeline","since":client_now-60_000});
        for relative in [false, true] {
            if relative {
                body["sinceAgoMs"] = json!(60_000);
            }
            let out = state
                .federation
                .rpc_to_hub(state, &hub, METHOD, GRAPH, &body, Duration::from_secs(5))
                .await
                .unwrap();
            let rows = ids(&out["sessions"]);
            if relative {
                assert_eq!(rows, ["recent"]);
            } else if skew > 0 {
                assert_eq!(rows, ["recent", "older"]);
            } else {
                assert!(rows.is_empty());
            }
        }
    };
    const TWO_HOURS: i64 = 2 * 60 * 60 * 1000;
    tokio::join!(
        read(remote("fast", &fast_server.url), TWO_HOURS),
        read(remote("slow", &slow_server.url), -TWO_HOURS)
    );
}

async fn request_id(socket: &mut Socket) -> String {
    let FederationFrame::RpcRequest { rpc_id, method, .. } = frame(socket).await else {
        panic!("expected graph request")
    };
    assert_eq!(method, METHOD);
    rpc_id
}

async fn reply(socket: &mut Socket, rpc_id: String, response: Result<&str, &str>) {
    let msg = FederationFrame::RpcResponse {
        rpc_id,
        ok: response.is_ok(),
        result: response.ok().map(|id| json!({"hits":[{"sessionId":id}]})),
        error: response.err().map(str::to_owned),
    };
    socket
        .send(tokio_tungstenite::tungstenite::Message::Text(
            serde_json::to_string(&msg).unwrap().into(),
        ))
        .await
        .unwrap();
}

// Synchronize on the actual fallback, rather than guessing when the hub
// crosses the midpoint. The HTTP 500 arrives before the WS response.
async fn late_reply_after_http_failure(response: Result<&str, &str>) -> flock_core::Result<Value> {
    let mut peer = SilentPeer::start(false, false).await;
    let fallback = Arc::new(tokio::sync::Notify::new());
    let started = Arc::clone(&fallback);
    let server = serve(Router::new().route(
        GRAPH,
        post(move || {
            started.notify_one();
            async { (StatusCode::INTERNAL_SERVER_ERROR, PRIVATE_BODY) }
        }),
    ))
    .await;
    peer.hub.url.clone_from(&server.url);
    let body = search();
    let state = &peer.node.state;
    let budget = Duration::from_millis(1600);
    let start = Instant::now();
    let (result, ()) = tokio::join!(
        state
            .federation
            .rpc_to_hub(state, &peer.hub, METHOD, GRAPH, &body, budget),
        async {
            let id = request_id(&mut peer.socket).await;
            timeout(budget, fallback.notified())
                .await
                .expect("HTTP fallback never started");
            assert!(start.elapsed() >= budget / 2 - Duration::from_millis(50));
            tokio::time::sleep(Duration::from_millis(50)).await;
            reply(&mut peer.socket, id, response).await;
        }
    );
    let conn = state
        .federation
        .get_active_conn_for_hub(&peer.hub)
        .await
        .unwrap();
    assert!(conn.pending_rpcs.lock().unwrap().is_empty());
    result
}

#[tokio::test]
async fn slow_healthy_ws_can_finish_after_http_500() {
    let value = late_reply_after_http_failure(Ok("from-ws")).await.unwrap();
    assert_eq!(ids(&value["hits"]), ["from-ws"]);
}

#[tokio::test]
async fn slow_ws_denial_and_http_failure_preserve_both_causes_safely() {
    let err = late_reply_after_http_failure(Err("permission denied: private report"))
        .await
        .unwrap_err();
    assert!(matches!(err, FlockError::PermissionDenied(_)), "{err}");
    assert!(
        err.to_string().contains("WS") && err.to_string().contains("HTTP 500"),
        "{err}"
    );
    assert_scrubbed(&json!(err.to_string()));
}

#[tokio::test]
async fn stale_ws_without_http_candidate_gets_the_entire_budget() {
    let mut peer = SilentPeer::start(true, false).await;
    peer.hub.url.clear();
    let state = &peer.node.state;
    let body = search();
    let (result, ()) = tokio::join!(
        state.federation.rpc_to_hub(
            state,
            &peer.hub,
            METHOD,
            GRAPH,
            &body,
            Duration::from_millis(1600)
        ),
        async {
            let id = request_id(&mut peer.socket).await;
            tokio::time::sleep(Duration::from_millis(990)).await;
            reply(&mut peer.socket, id, Ok("ws-only")).await;
        }
    );
    assert_eq!(ids(&result.unwrap()["hits"]), ["ws-only"]);
    assert!(peer.requests.lock().unwrap().is_empty());
}

#[tokio::test]
async fn zero_and_sub_50ms_budgets_leave_no_outstanding_request() {
    let mut peer = SilentPeer::start(false, true).await;
    let err = peer
        .call(METHOD, &json!({"operation":"status"}), Duration::ZERO)
        .await
        .unwrap_err();
    assert!(err.to_string().contains("timed out"), "{err}");
    assert!(peer.requests.lock().unwrap().is_empty());
    let body = search();
    let err = peer
        .call(METHOD, &body, Duration::from_millis(40))
        .await
        .unwrap_err();
    assert!(err.to_string().contains("timed out"), "{err}");
    // The first WS frame must belong to the positive budget, not the zero one.
    peer.received(METHOD, &body).await;
    assert!(peer.requests.lock().unwrap().iter().all(|q| q == &body));
    let conn = peer
        .node
        .state
        .federation
        .get_active_conn_for_hub(&peer.hub)
        .await
        .unwrap();
    assert!(conn.pending_rpcs.lock().unwrap().is_empty());
}

#[tokio::test]
async fn late_ws_response_after_http_success_cannot_complete_a_new_call() {
    let mut peer = SilentPeer::start(false, false).await;
    let body = search();
    let value = peer
        .call(METHOD, &body, Duration::from_millis(1200))
        .await
        .unwrap();
    assert_eq!(ids(&value["hits"]), ["recovered"]);
    let expired = peer.received(METHOD, &body).await;
    let state = &peer.node.state;
    let conn = state
        .federation
        .get_active_conn_for_hub(&peer.hub)
        .await
        .unwrap();
    assert!(conn.pending_rpcs.lock().unwrap().is_empty());
    let (out, ()) = tokio::join!(
        state.federation.rpc_to_hub(
            state,
            &peer.hub,
            METHOD,
            GRAPH,
            &body,
            Duration::from_secs(3)
        ),
        async {
            let current = request_id(&mut peer.socket).await;
            assert_ne!(current, expired);
            reply(&mut peer.socket, expired, Ok("expired")).await;
            reply(&mut peer.socket, current, Ok("current")).await;
        }
    );
    assert_eq!(ids(&out.unwrap()["hits"]), ["current"]);
    assert!(conn.pending_rpcs.lock().unwrap().is_empty());
    assert_eq!(*peer.requests.lock().unwrap(), [body]);
}

#[tokio::test]
async fn cross_page_repeat_does_not_promote_the_last_hit_or_change_total() {
    let node = Node::new(reader());
    let _server = node
        .mock("repeated", |q| async move {
            let start = q["offset"].as_u64().unwrap();
            let end = (start + q["limit"].as_u64().unwrap()).min(202);
            let rows: Vec<_> = (start..end)
                .map(|n| {
                    let seq = if n >= 200 { n - 1 } else { n };
                    json!({"sessionId":"log","source":"dsh","seq":seq})
                })
                .collect();
            Json(json!({"total":202,"hits":rows}))
        })
        .await;
    let mut q = search();
    q["offset"] = json!(198);
    let result = node.query("all", q).await.unwrap();
    assert_eq!(result["total"], 201);
    assert_flags(&result, false, false, false);
    let seqs: Vec<_> = result["hits"]
        .as_array()
        .unwrap()
        .iter()
        .map(|h| h["seq"].as_u64().unwrap())
        .collect();
    assert_eq!(seqs, [198, 199, 200]);
}

#[tokio::test]
async fn repeated_message_gets_at_most_one_rrf_vote_per_hub() {
    let node = Node::new(reader());
    let _a = node
        .mock("a", |_| async {
            Json(json!({"hits":[
                {"sessionId":"mirror","source":"dsh","messageId":"shared"},
                {"sessionId":"copy","source":"dsh","messageId":"shared"},
                {"sessionId":"copy2","source":"dsh","messageId":"shared"},
                {"sessionId":"next"}
            ]}))
        })
        .await;
    let _b = node
        .mock("b", |_| async {
            Json(json!({"hits":[
                {"sessionId":"upper","score":0.04},
                {"sessionId":"mirror","source":"dsh","messageId":"shared"},
                {"sessionId":"lower","score":0.025},
                {"sessionId":"boundary","score":0.0162}
            ]}))
        })
        .await;
    let result = node.query("all", search()).await.unwrap();
    assert_eq!(result["total"], 5);
    // 1/60 + 1/61 lies between 0.025 and 0.04. Repeats must not demote
    // the next unique hit below 0.0162 either. Identical time/score ties
    // select the lexicographically first (node, source, session) replica.
    assert_eq!(result["hits"][1]["messageId"], "shared");
    assert_eq!(
        ids(&result["hits"]),
        ["upper", "copy", "lower", "next", "boundary"]
    );
}

#[tokio::test]
async fn equal_score_time_and_reversed_rows_have_a_stable_tie_break() {
    let node = Node::new(reader());
    let _server = node
        .mock("shuffled", |q| async move {
            let mut rows = vec![
                json!({"sessionId":"a","score":0.5,"time":42,"seq":1}),
                json!({"sessionId":"b","score":0.5,"time":42,"seq":1}),
            ];
            if q["query"] == "reverse" {
                rows.reverse();
            }
            Json(json!({"hits":rows}))
        })
        .await;
    let first = node.query("all", search()).await.unwrap();
    let second = node.query("all", json!({"query":"reverse"})).await.unwrap();
    assert_eq!(ids(&first["hits"]), ["a", "b"]);
    assert_eq!(second["hits"], first["hits"]);
}

#[tokio::test]
async fn six_inflight_hubs_hold_two_waiters_until_the_shared_status_deadline() {
    let node = Node::new(reader());
    let (entered, mut events) = tokio::sync::mpsc::unbounded_channel();
    let mut servers = Vec::new();
    for i in 0..8 {
        let started = entered.clone();
        servers.push(
            node.mock(&format!("hub-{i}"), move |_| {
                let (tx, rx) = tokio::sync::oneshot::channel::<()>();
                started.send((i, tx)).unwrap();
                async move {
                    if i < 6 {
                        // The test holds all six senders. The last two nodes are
                        // fast, but should never acquire a permit before expiry.
                        let _ = rx.await;
                    }
                    Json(json!({"operation":"status","indexed":true}))
                }
            })
            .await,
        );
    }
    let start = Instant::now();
    let out = timeout(
        Duration::from_secs(12),
        node.query("all", json!({"operation":"status"})),
    )
    .await
    .expect("queued hubs restarted the 8s status deadline")
    .unwrap();
    assert!(start.elapsed() >= Duration::from_millis(7800));
    assert_eq!(out["remoteNodes"], json!([]));
    let errors = out["remoteErrors"].as_array().unwrap();
    assert_eq!(errors.len(), 8);
    for (i, info) in errors.iter().enumerate() {
        assert_eq!(
            info,
            &diagnostic(
                &format!("hub-{i}"),
                "timeout",
                504,
                true,
                "remote query timed out"
            )
        );
    }
    let mut calls = Vec::new();
    while let Ok(item) = events.try_recv() {
        calls.push(item);
    }
    calls.sort_by_key(|(i, _)| *i);
    assert_eq!(
        calls.iter().map(|(i, _)| *i).collect::<Vec<_>>(),
        [0, 1, 2, 3, 4, 5]
    );
    timeout(Duration::from_secs(3), async {
        for (_, mut sender) in calls {
            sender.closed().await;
        }
    })
    .await
    .expect("HTTP handler remained alive after cancellation");
    assert!(events.try_recv().is_err());
}

#[tokio::test]
async fn ws_timeout_does_not_turn_a_fallback_401_into_a_403_or_504() {
    tokio::join!(check_fallback_401(true), check_fallback_401(false));
}

async fn check_fallback_401(stale: bool) {
    let mut peer = SilentPeer::start(stale, false).await;
    let server = serve(Router::new().route(
        GRAPH,
        post(|| async { (StatusCode::UNAUTHORIZED, PRIVATE_BODY) }),
    ))
    .await;
    peer.hub.url.clone_from(&server.url);
    peer.node.state.store.upsert_remote_hub(&peer.hub).unwrap();
    let out = peer
        .node
        .query("all", json!({"operation":"status"}))
        .await
        .unwrap();
    assert_eq!(
        out["remoteErrors"],
        json!([diagnostic(
            "silent",
            "FED_PERMISSION_DENIED",
            401,
            false,
            "authentication required"
        )])
    );
    assert_scrubbed(&out);
}

#[tokio::test]
async fn concurrent_cloud_identities_remain_isolated_across_opt_out_and_revocation() {
    let node = rooms(reader());
    let store = &node.state.store;
    register_cloud_peer(store, "cloud-alpha", READER);
    register_cloud_peer(store, "cloud-beta", SECOND);
    // Both rooms opt both peers in, but each caller only owns one room.
    for room in [VISIBLE, HIDDEN] {
        store
            .set_room_cloud_opt_in_peers(room, &["cloud-alpha".into(), "cloud-beta".into()])
            .unwrap();
    }
    let server = serve(flock_hub::build_router(Arc::clone(&node.state))).await;
    let client = reqwest::Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(5))
        .build()
        .unwrap();
    let timeline = |token: &'static str| {
        let request = client
            .post(format!("{}{GRAPH}", server.url))
            .bearer_auth(token)
            .json(&json!({"operation":"timeline","source":"flock_rooms"}));
        async move {
            let resp = request.send().await.unwrap().error_for_status().unwrap();
            resp.json::<Value>().await.unwrap()
        }
    };
    let (a, b) = tokio::join!(timeline("sample_tok_a"), timeline("sample_tok_b"));
    assert_eq!(ids(&a["sessions"]), [VISIBLE]);
    assert_eq!(ids(&b["sessions"]), [HIDDEN]);
    // A read racing the commit may observe either authorized snapshot.
    // After the commit it must see none, even though beta is still opted in.
    let (a, b, ()) = tokio::join!(timeline("sample_tok_a"), timeline("sample_tok_b"), async {
        tokio::task::yield_now().await;
        store
            .set_room_cloud_opt_in_peers(VISIBLE, &["cloud-beta".into()])
            .unwrap();
    });
    let rows = ids(&a["sessions"]);
    assert!(rows.is_empty() || rows == [VISIBLE]);
    assert_eq!(ids(&b["sessions"]), [HIDDEN]);
    let (a, b) = tokio::join!(timeline("sample_tok_a"), timeline("sample_tok_b"));
    assert_eq!(a["sessions"], json!([]));
    assert_eq!(a["total"], 0);
    assert_eq!(ids(&b["sessions"]), [HIDDEN]);
    denied(&node, "session", HIDDEN).await;
    denied(&node, "session", VISIBLE).await;
    let (revoked, b) = tokio::join!(
        node.state.federation.revoke_inbound_token(READER),
        timeline("sample_tok_b")
    );
    assert!(revoked.unwrap());
    assert_eq!(ids(&b["sessions"]), [HIDDEN]);
    let (a, b) = tokio::join!(
        client
            .post(format!("{}{GRAPH}", server.url))
            .bearer_auth("sample_tok_a")
            .json(&json!({"operation":"session","sessionId":VISIBLE}))
            .send(),
        timeline("sample_tok_b")
    );
    assert_eq!(a.unwrap().status(), StatusCode::UNAUTHORIZED);
    assert_eq!(ids(&b["sessions"]), [HIDDEN]);
}
