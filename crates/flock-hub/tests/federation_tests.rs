use flock_core::{
    now_unix_secs, CreateGoalRequest, FederationListenMode, GoalControlRequest, GoalTaskInput,
    GoalTaskReportRequest, GoalTaskStatus, RunState, SendMessageRequest, SendMessageResponse,
    SessionRef, SessionStrategy, StreamDeltaKind, TargetRoute, WsAdapterMessage, WsUiEvent,
};
use flock_hub::{serve, HubState};
use flock_sessiongraph::{SessionGraphConfig, SessionGraphEngine};
use flock_store::FlockStore;
use futures_util::{SinkExt, StreamExt};
use serde_json::{json, Value};
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::{Arc, Mutex as StdMutex};
use std::time::Duration;
use tokio::net::TcpListener;
use tokio::sync::mpsc;
use tokio_tungstenite::{connect_async, tungstenite::Message as WsMsg};

#[path = "support/module_fixture.rs"]
mod module_fixture;

struct TestNode {
    addr: SocketAddr,
    base_url: String,
    state: Arc<HubState>,
    peer_token: String,
    admin_token: String,
    _dir: tempfile::TempDir,
}

async fn start_federated_node(
    node_name: &str,
    extra_sg_root: Option<(&str, PathBuf)>,
) -> TestNode {
    let dir = tempfile::tempdir().unwrap();
    let store = FlockStore::open(dir.path()).unwrap();
    let peer_token = format!("peer-token-{node_name}");
    let admin_token = format!("admin-token-{node_name}");

    let state = if let Some((kind, root)) = extra_sg_root {
        let mut cfg = SessionGraphConfig::isolated(dir.path().join("sessiongraph.db"));
        if kind == "antigravity" {
            cfg.antigravity_root = Some(root);
        }
        let sg = Arc::new(SessionGraphEngine::new(cfg));
        let asset_paths = flock_assets::AssetPaths::for_sandbox(
            dir.path().join("home"),
            dir.path().join("flock"),
            dir.path().join("dsh"),
            dir.path().join("gemini"),
            dir.path().join("repo"),
        );
        let agy_adapter = flock_hub::state::isolated_antigravity(&asset_paths);
        HubState::with_all_options_and_tokens(
            store,
            Some(peer_token.clone()),
            Some(admin_token.clone()),
            0,
            sg,
            dir.path().join("sg-cfg.json"),
            Arc::new(flock_hub::state::LiveHarnessManager),
            asset_paths,
            agy_adapter,
        )
    } else {
        HubState::with_tokens(store, Some(peer_token.clone()), Some(admin_token.clone()))
    };

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let base_url = format!("http://127.0.0.1:{}", addr.port());

    let state_bg = Arc::clone(&state);
    tokio::spawn(async move {
        let _ = serve(listener, state_bg).await;
    });

    // A loopback-only host may never advertise any LAN addresses.
    assert!(wait_until(Duration::from_secs(5), || async {
        state.federation.local_port() == addr.port()
    })
    .await);

    TestNode {
        addr,
        base_url,
        state,
        peer_token,
        admin_token,
        _dir: dir,
    }
}

async fn wait_until<F, Fut>(timeout: Duration, mut cond: F) -> bool
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = bool>,
{
    let deadline = tokio::time::Instant::now() + timeout;
    while tokio::time::Instant::now() < deadline {
        if cond().await {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(35)).await;
    }
    cond().await
}

#[derive(Clone)]
struct MockAdapterSender(mpsc::Sender<Value>);

impl MockAdapterSender {
    async fn send(&self, msg: WsAdapterMessage) -> Result<(), mpsc::error::SendError<Value>> {
        self.0.send(json!(msg)).await
    }

    async fn finish_dsh_turn(&self, prompt: &Value) {
        // Idle can precede the terminal frame. The bundled adapter keeps the
        // dispatch reserved until the matching TurnCompleted arrives.
        let session_id = prompt["session_id"].as_str().unwrap().to_owned();
        self.send(WsAdapterMessage::SessionStateChanged {
            peer_id: "dsh".into(),
            session_id: session_id.clone(),
            run_state: RunState::Idle,
            title: None,
            workspace_path: None,
            summary: None,
        })
        .await
        .unwrap();
        let mut frame = json!(WsAdapterMessage::TurnCompleted {
            peer_id: "dsh".into(),
            session_id,
            room_id: Some(prompt["room_id"].as_str().unwrap().to_owned()),
            content: String::new(),
        });
        for field in ["request_id", "message_id"] {
            frame[field] = json!(prompt[field].as_str().unwrap());
        }
        self.0.send(frame).await.unwrap();
    }
}

// An origin can observe Done while the reporting adapter is still awaiting
// its local HTTP response. Drain the worker before aborting its server.
async fn finish_goal_worker(
    worker: &HubState,
    server: tokio::task::JoinHandle<()>,
    tasks: &[&str],
) {
    assert!(
        wait_until(Duration::from_secs(5), || async {
            tasks.iter().all(|id| {
                worker.federation.active_inbound_task_count(id) == 0
                    && worker.store.get_federation_inbound_task(id).unwrap().is_none()
            })
        })
        .await,
        "worker did not finish reporting {tasks:?}"
    );
    server.abort();
    if let Err(error) = server.await {
        assert!(error.is_cancelled(), "worker server failed: {error}");
    }
}

async fn wait_for_goal_prompt(
    worker: &TestNode,
    task_id: &str,
    injected: &StdMutex<Vec<(String, Value)>>,
    index: usize,
    timeout: Duration,
) -> Value {
    // Seeing an RPC on the socket can precede its ACK and the worker binding.
    assert!(
        wait_until(timeout, || async {
            if worker.state.federation.active_inbound_task_count(task_id) != 0 {
                return false;
            }
            let Some(task) = worker
                .state
                .store
                .get_federation_inbound_task(task_id)
                .unwrap()
            else {
                return false;
            };
            injected.lock().unwrap().get(index).is_some_and(|(_, prompt)| {
                !task.awaiting_input
                    && prompt["room_id"] == task.local_room_id
                    && task.worker_session_id.as_deref().is_some_and(|sid| {
                        !sid.is_empty()
                            && !flock_core::is_new_session_key(sid)
                            && prompt["session_id"] == sid
                    })
            })
        })
        .await,
        "worker did not bind injection {index} to Goal task {task_id}"
    );
    injected.lock().unwrap()[index].1.clone()
}

async fn connect_mock_adapter_with_sessions(
    base_ws: &str,
    peer_token: &str,
    peer_id: &str,
    sessions: Vec<SessionRef>,
) -> (
    MockAdapterSender,
    Arc<StdMutex<Vec<(String, Value)>>>,
) {
    let url = format!("{base_ws}/ws/adapter/{peer_id}?token={peer_token}");
    let (ws_stream, _) = connect_async(&url).await.unwrap();
    let (mut write, mut read) = ws_stream.split();
    let (out_tx, mut out_rx) = mpsc::channel::<Value>(64);
    let out_tx = MockAdapterSender(out_tx);
    let injected = Arc::new(StdMutex::new(Vec::<(String, Value)>::new()));
    let injected_clone = Arc::clone(&injected);
    let out_tx_clone = out_tx.clone();
    let sessions_arc = Arc::new(sessions);

    tokio::spawn(async move {
        while let Some(msg) = out_rx.recv().await {
            let txt = serde_json::to_string(&msg).unwrap();
            if write.send(WsMsg::Text(txt.into())).await.is_err() {
                break;
            }
        }
    });

    let peer_owned = peer_id.to_string();
    let sessions_for_loop = Arc::clone(&sessions_arc);
    tokio::spawn(async move {
        let mut next_session = 0;
        while let Some(Ok(WsMsg::Text(txt))) = read.next().await {
            if let Ok(msg) = serde_json::from_str::<WsAdapterMessage>(&txt)
                && let WsAdapterMessage::RpcRequest { id, method, params } = msg
            {
                if method == "inject_prompt" {
                    injected_clone.lock().unwrap().push((id.clone(), params.clone()));
                    let _ = out_tx_clone
                        .send(WsAdapterMessage::RpcResponse {
                            id,
                            ok: true,
                            result: Some(json!({ "accepted": true })),
                            error: None,
                        })
                        .await;
                } else if method == "list_sessions" {
                    let _ = out_tx_clone
                        .send(WsAdapterMessage::RpcResponse {
                            id,
                            ok: true,
                            result: Some(serde_json::to_value(&*sessions_for_loop).unwrap()),
                            error: None,
                        })
                        .await;
                } else if method == "create_session" {
                    next_session += 1;
                    let _ = out_tx_clone
                        .send(WsAdapterMessage::RpcResponse {
                            id,
                            ok: true,
                            result: Some(json!({ "session_id": format!("win-goal-sess-{next_session}") })),
                            error: None,
                        })
                        .await;
                }
            }
        }
    });

    out_tx
        .send(WsAdapterMessage::Hello {
            peer_id: peer_owned.clone(),
            adapter_version: Some("0.2.8".into()),
            capabilities: vec!["chat".into()],
        })
        .await
        .unwrap();
    out_tx
        .send(WsAdapterMessage::SessionsSnapshot {
            peer_id: peer_owned,
            sessions: (*sessions_arc).clone(),
        })
        .await
        .unwrap();

    (out_tx, injected)
}

#[allow(clippy::too_many_arguments)]
async fn enable_federation(
    http: &reqwest::Client,
    node: &TestNode,
    listen_mode: FederationListenMode,
    allow_lan_pairing: bool,
    external_url: Option<&str>,
    allowed_hosts: Vec<&str>,
    allow_any_tunnel_host: bool,
    allow_remote_verify_cmd: bool,
) {
    let resp = http
        .put(format!("{}/api/v1/federation/config", node.base_url))
        .bearer_auth(&node.admin_token)
        .json(&json!({
            "display_name": if node.admin_token.contains("win") { "WinBox" } else { "MacBook" },
            "enabled": true,
            "listen_mode": listen_mode,
            "discoverable": false,
            "allow_lan_pairing": allow_lan_pairing,
            "external_url": external_url,
            "allowed_hosts": allowed_hosts,
            "allow_any_tunnel_host": allow_any_tunnel_host,
            "allow_remote_verify_cmd": allow_remote_verify_cmd,
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status().as_u16(), 200, "{}", resp.text().await.unwrap());
}

#[tokio::test]
async fn host_origin_and_federation_token_isolation_security() {
    let node = start_federated_node("sec", None).await;
    let http = reqwest::Client::new();

    // 1. When federation is disabled, non-loopback Host headers are rejected (403)
    let lan_rejected = http
        .get(format!("{}/healthz", node.base_url))
        .header("Host", "192.168.1.88:47200")
        .send()
        .await
        .unwrap();
    assert_eq!(lan_rejected.status().as_u16(), 403);

    let tunnel_rejected = http
        .get(format!("{}/healthz", node.base_url))
        .header("Host", "flock-mac.trycloudflare.com")
        .send()
        .await
        .unwrap();
    assert_eq!(tunnel_rejected.status().as_u16(), 403);

    // Unauthenticated pair/request rejected when federation disabled
    let pair_disabled = http
        .post(format!("{}/api/v1/federation/pair/request", node.base_url))
        .json(&json!({
            "from_node_id": "node-x",
            "from_name": "X",
            "from_os": "windows",
            "from_url": "http://192.168.1.90:47200",
            "callback_token": "tok"
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(pair_disabled.status().as_u16(), 403);

    // 2. Enable federation with LanAllInterfaces + wildcard tunnel allowed_hosts + allow_lan_pairing = false
    enable_federation(
        &http,
        &node,
        FederationListenMode::LanAllInterfaces,
        false,
        None,
        vec!["*.trycloudflare.com"],
        false,
        false,
    )
    .await;

    // LAN IP host and wildcard tunnel host now allowed
    let lan_ok = http
        .get(format!("{}/healthz", node.base_url))
        .header("Host", "192.168.1.88:47200")
        .send()
        .await
        .unwrap();
    assert_eq!(lan_ok.status().as_u16(), 200);

    let tunnel_ok = http
        .get(format!("{}/healthz", node.base_url))
        .header("Host", "abc-123.trycloudflare.com")
        .send()
        .await
        .unwrap();
    assert_eq!(tunnel_ok.status().as_u16(), 200);

    // Unlisted external domain is still rejected (403)
    let evil_host = http
        .get(format!("{}/healthz", node.base_url))
        .header("Host", "evil.example.com")
        .send()
        .await
        .unwrap();
    assert_eq!(evil_host.status().as_u16(), 403);

    // Browser CORS Origin remains strict even when tunnel hosts are allowed
    let evil_origin = http
        .get(format!("{}/healthz", node.base_url))
        .header("Host", "abc-123.trycloudflare.com")
        .header("Origin", "https://abc-123.trycloudflare.com")
        .send()
        .await
        .unwrap();
    assert_eq!(evil_origin.status().as_u16(), 403);

    // Pairing remains blocked while allow_lan_pairing = false
    let pair_blocked = http
        .post(format!("{}/api/v1/federation/pair/request", node.base_url))
        .json(&json!({
            "from_node_id": "node-x",
            "from_name": "X",
            "from_os": "windows",
            "from_url": "http://192.168.1.90:47200",
            "callback_token": "tok"
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(pair_blocked.status().as_u16(), 403);

    // 3. Create inbound federation token (AuthRole::Federation) and check strict scope isolation
    let tok_resp: Value = http
        .post(format!("{}/api/v1/federation/tokens", node.base_url))
        .bearer_auth(&node.admin_token)
        .json(&json!({ "label": "win-tunnel" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let fed_token = tok_resp["token"].as_str().unwrap().to_string();
    assert!(fed_token.starts_with("flk_fed_"));

    // Federation token CAN access peer-to-peer protocol endpoints
    let info_resp = http
        .get(format!("{}/api/v1/federation/info", node.base_url))
        .bearer_auth(&fed_token)
        .send()
        .await
        .unwrap();
    assert_eq!(info_resp.status().as_u16(), 200);

    let peers_fed = http
        .get(format!("{}/api/v1/federation/peers", node.base_url))
        .bearer_auth(&fed_token)
        .send()
        .await
        .unwrap();
    assert_eq!(peers_fed.status().as_u16(), 200);

    // Federation token MUST NOT access local peer/admin/MCP/log routes (403)
    for forbidden in [
        "/api/v1/peers",
        "/api/v1/mcp/overview",
        "/api/v1/logs/commands",
        "/api/v1/federation/status",
    ] {
        let r = http
            .get(format!("{}{}", node.base_url, forbidden))
            .bearer_auth(&fed_token)
            .send()
            .await
            .unwrap();
        assert_eq!(
            r.status().as_u16(),
            403,
            "federation token should be forbidden on {forbidden}"
        );
    }

    // Peer token MUST NOT access federation protocol or admin endpoints (403)
    for peer_forbidden in ["/api/v1/federation/info", "/api/v1/federation/status"] {
        let r = http
            .get(format!("{}{}", node.base_url, peer_forbidden))
            .bearer_auth(&node.peer_token)
            .send()
            .await
            .unwrap();
        assert_eq!(
            r.status().as_u16(),
            403,
            "peer token should be forbidden on {peer_forbidden}"
        );
    }
}

#[tokio::test]
async fn lan_consent_pairing_flow_approve_reject_and_one_time_secret() {
    let node_mac = start_federated_node("mac-pair", None).await;
    let node_win = start_federated_node("win-pair", None).await;
    let http = reqwest::Client::new();

    enable_federation(
        &http,
        &node_mac,
        FederationListenMode::LanAllInterfaces,
        true,
        Some(&node_mac.base_url),
        vec![],
        false,
        false,
    )
    .await;
    enable_federation(
        &http,
        &node_win,
        FederationListenMode::LanAllInterfaces,
        true,
        Some(&node_win.base_url),
        vec![],
        false,
        false,
    )
    .await;

    // Connect a mock adapter on Win so peer sync populates win:<peer>
    let _win_dsh = connect_mock_adapter_with_sessions(
        &format!("ws://127.0.0.1:{}", node_win.addr.port()),
        &node_win.peer_token,
        "dsh",
        vec![],
    )
    .await;

    // 1. Rejection flow
    let rej_init: Value = http
        .post(format!("{}/api/v1/federation/pair/initiate", node_mac.base_url))
        .bearer_auth(&node_mac.admin_token)
        .json(&json!({ "target_url": node_win.base_url, "peer_prefix": "win" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let rej_id = rej_init["request_id"].as_str().unwrap().to_string();
    assert_eq!(rej_init["verification_code"].as_str().unwrap().len(), 6);

    let rej_resp = http
        .post(format!(
            "{}/api/v1/federation/pair/requests/{}/reject",
            node_win.base_url, rej_id
        ))
        .bearer_auth(&node_win.admin_token)
        .send()
        .await
        .unwrap();
    assert_eq!(rej_resp.status().as_u16(), 200);

    let rejected_observed = wait_until(Duration::from_secs(5), || async {
        let val: Value = http
            .get(format!("{}/api/v1/federation/pair/requests", node_mac.base_url))
            .bearer_auth(&node_mac.admin_token)
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        val["outgoing"]
            .as_array()
            .is_some_and(|arr| arr.iter().any(|r| r["request_id"] == rej_id && r["status"] == "rejected"))
    })
    .await;
    assert!(rejected_observed, "mac should observe rejected pairing");
    assert!(node_mac.state.store.list_remote_hubs().unwrap().is_empty());

    // 2. Approval flow + wrong poll secret guard + one-time token consumption
    let app_init: Value = http
        .post(format!("{}/api/v1/federation/pair/initiate", node_mac.base_url))
        .bearer_auth(&node_mac.admin_token)
        .json(&json!({ "target_url": node_win.base_url, "peer_prefix": "win" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let app_id = app_init["request_id"].as_str().unwrap().to_string();

    // Wrong poll secret rejected (403)
    let bad_secret = http
        .get(format!(
            "{}/api/v1/federation/pair/status/{}",
            node_win.base_url, app_id
        ))
        .header("x-flock-pair-secret", "wrong-secret")
        .send()
        .await
        .unwrap();
    assert_eq!(bad_secret.status().as_u16(), 403);

    // Win recipient approves request
    let approve_resp = http
        .post(format!(
            "{}/api/v1/federation/pair/requests/{}/approve",
            node_win.base_url, app_id
        ))
        .bearer_auth(&node_win.admin_token)
        .send()
        .await
        .unwrap();
    assert_eq!(approve_resp.status().as_u16(), 200);

    // Wait for Mac's background poller to consume the issued token, register Win hub, and sync win:dsh
    let paired_and_synced = wait_until(Duration::from_secs(6), || async {
        let hubs = node_mac.state.store.list_remote_hubs().unwrap_or_default();
        if hubs.is_empty() {
            return false;
        }
        let peers: Vec<Value> = http
            .get(format!("{}/api/v1/peers", node_mac.base_url))
            .bearer_auth(&node_mac.admin_token)
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        peers
            .iter()
            .any(|p| p["id"] == "win:dsh" && p["online"] == true)
    })
    .await;
    assert!(paired_and_synced, "paired remote hub & win:dsh should sync and come online");

    // Token must be marked consumed so cannot be replayed
    let stored = node_win.state.store.get_pair_request(&app_id).unwrap().unwrap();
    assert!(stored.token_consumed);
    assert!(stored.issued_token.is_none());
}

#[tokio::test]
async fn manual_hub_ws_messaging_streaming_sessions_and_sessiongraph() {
    let sg_dir = tempfile::tempdir().unwrap();
    let win_agy_root = sg_dir.path().join("win_agy_brain");
    let win_logs = win_agy_root
        .join("win-sg-sess-1")
        .join(".system_generated")
        .join("logs");
    std::fs::create_dir_all(&win_logs).unwrap();
    std::fs::write(
        win_logs.join("transcript.jsonl"),
        [
            r#"{"step_index":0,"type":"USER_INPUT","created_at":"2026-12-10T10:00:00Z","content":"Windows Vulkan 渲染管线排查"}"#,
            r#"{"step_index":1,"type":"PLANNER_RESPONSE","created_at":"2026-12-10T10:00:05Z","content":"已定位 Windows 端着色器编译问题。"}"#,
        ]
        .join("\n"),
    )
    .unwrap();

    let mac_sg_dir = tempfile::tempdir().unwrap();
    let mac_agy_root = mac_sg_dir.path().join("mac_agy_brain");
    let mac_logs = mac_agy_root
        .join("mac-sg-sess-1")
        .join(".system_generated")
        .join("logs");
    std::fs::create_dir_all(&mac_logs).unwrap();
    std::fs::write(
        mac_logs.join("transcript.jsonl"),
        [
            r#"{"step_index":0,"type":"USER_INPUT","created_at":"2026-12-10T10:05:00Z","content":"macOS Metal 窗口缩放修复"}"#,
            r#"{"step_index":1,"type":"PLANNER_RESPONSE","created_at":"2026-12-10T10:05:05Z","content":"已完成 Metal DPI 自适应。"}"#,
        ]
        .join("\n"),
    )
    .unwrap();

    let node_mac = start_federated_node("mac-full", Some(("antigravity", mac_agy_root))).await;
    let node_win = start_federated_node("win-full", Some(("antigravity", win_agy_root))).await;
    let http = reqwest::Client::new();

    // Index both SessionGraphs
    let idx_mac: Value = http
        .post(format!("{}/api/v1/sessiongraph/query", node_mac.base_url))
        .bearer_auth(&node_mac.admin_token)
        .json(&json!({ "operation": "index", "force": true }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(idx_mac["sessions"], 1);
    let idx_win: Value = http
        .post(format!("{}/api/v1/sessiongraph/query", node_win.base_url))
        .bearer_auth(&node_win.admin_token)
        .json(&json!({ "operation": "index", "force": true }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(idx_win["sessions"], 1);

    enable_federation(
        &http,
        &node_mac,
        FederationListenMode::LoopbackOnly,
        false,
        Some(&node_mac.base_url),
        vec![],
        false,
        false,
    )
    .await;
    enable_federation(
        &http,
        &node_win,
        FederationListenMode::LoopbackOnly,
        false,
        Some(&node_win.base_url),
        vec![],
        false,
        false,
    )
    .await;

    // Generate inbound token on Win & manually add Win on Mac (no remote consent needed)
    let mac_node_id = node_mac.state.federation.config_snapshot().await.node_id;
    let tok_res: Value = http
        .post(format!("{}/api/v1/federation/tokens", node_win.base_url))
        .bearer_auth(&node_win.admin_token)
        .json(&json!({ "label": "mac-manual", "remote_node_id": mac_node_id, "preset": "full" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let win_token = tok_res["token"].as_str().unwrap().to_string();

    // Connect Win's mock `dsh` adapter with 2 workspace sessions
    let now_s = now_unix_secs();
    let (win_ws_tx, win_injected) = connect_mock_adapter_with_sessions(
        &format!("ws://127.0.0.1:{}", node_win.addr.port()),
        &node_win.peer_token,
        "dsh",
        vec![
            SessionRef {
                peer_id: "dsh".into(),
                session_id: "win-sess-1".into(),
                title: Some("Win Rust Workspace".into()),
                workspace_path: Some("C:\\work\\alpha".into()),
                run_state: RunState::Idle,
                updated_at: now_s,
                summary: None,
            
                stalled: false,
                busy_since: None,
            },
            SessionRef {
                peer_id: "dsh".into(),
                session_id: "win-sess-2".into(),
                title: Some("Win Other Repo".into()),
                workspace_path: Some("C:\\work\\beta".into()),
                run_state: RunState::Busy,
                updated_at: now_s - 60,
                summary: None,
            
                stalled: false,
                busy_since: None,
            },
        ],
    )
    .await;

    // Manual add Win hub on Mac
    let add_hub_resp = http
        .post(format!("{}/api/v1/federation/hubs", node_mac.base_url))
        .bearer_auth(&node_mac.admin_token)
        .json(&json!({
            "display_name": "Windows Lab",
            "url": node_win.base_url,
            "auth_token": win_token,
            "peer_prefix": "win",
            "auto_sync_peers": true
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(add_hub_resp.status().as_u16(), 200);

    // Wait for WS connection and synced peer win:dsh to report online with remote_harness_kind = dsh_desktop
    let remote_online = wait_until(Duration::from_secs(5), || async {
        let peers: Vec<Value> = http
            .get(format!("{}/api/v1/peers", node_mac.base_url))
            .bearer_auth(&node_mac.admin_token)
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        peers.iter().any(|p| {
            p["id"] == "win:dsh"
                && p["online"] == true
                && p["harness_kind"] == "remote"
                && p["endpoint"]["remote_harness_kind"] == "dsh_desktop"
        })
    })
    .await;
    assert!(remote_online, "win:dsh should appear online with dsh_desktop remote_harness_kind");

    // 1. Cross-machine list_sessions with workspace filter
    let sessions_payload: Value = http
        .get(format!(
            "{}/api/v1/peers/win:dsh/sessions?workspace_path=alpha",
            node_mac.base_url
        ))
        .bearer_auth(&node_mac.admin_token)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let remote_sessions: Vec<SessionRef> =
        serde_json::from_value(sessions_payload["sessions"].clone()).unwrap();
    assert_eq!(remote_sessions.len(), 1);
    assert_eq!(remote_sessions[0].session_id, "win-sess-1");
    assert_eq!(remote_sessions[0].peer_id, "win:dsh");

    // 2. Subscribe to Mac UI WS to verify live StreamDelta mirroring
    let ui_ws_url = format!(
        "ws://127.0.0.1:{}/ws/ui?token={}",
        node_mac.addr.port(),
        node_mac.admin_token
    );
    let (ui_stream, _) = connect_async(&ui_ws_url).await.unwrap();
    let (_, mut ui_read) = ui_stream.split();
    let ui_events = Arc::new(StdMutex::new(Vec::<WsUiEvent>::new()));
    let ui_events_bg = Arc::clone(&ui_events);
    tokio::spawn(async move {
        while let Some(Ok(WsMsg::Text(txt))) = ui_read.next().await {
            if let Ok(ev) = serde_json::from_str::<WsUiEvent>(&txt) {
                ui_events_bg.lock().unwrap().push(ev);
            }
        }
    });

    // 3. Send message Mac (antigravity) -> Win (win:dsh)
    let send_resp: SendMessageResponse = http
        .post(format!("{}/api/v1/messages", node_mac.base_url))
        .bearer_auth(&node_mac.peer_token)
        .header("x-flock-peer", "antigravity")
        .json(&SendMessageRequest {
            from_peer: Some("antigravity".into()),
            from_session: Some("mac-agy-1".into()),
            room_id: None,
            room_title: Some("Cross-Machine Render Debug".into()),
            targets: vec![TargetRoute {
                model: None,
                peer_id: "win:dsh".into(),
                session_strategy: SessionStrategy::Existing {
                    session_id: "win-sess-1".into(),
                
                    fallback_to_new: false,
                },
            }],
            content: "Check Vulkan pipeline on Windows".into(),
            reply_to: None,
            attachments: None,
        })
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();

    // Wait for Win's mock adapter to receive inject_prompt
    let win_got_prompt = wait_until(Duration::from_secs(6), || async {
        !win_injected.lock().unwrap().is_empty()
    })
    .await;
    assert!(win_got_prompt, "Win adapter should receive injected prompt");
    let win_room_id = {
        let guard = win_injected.lock().unwrap();
        let params = &guard[0].1;
        assert_eq!(params["session_id"], "win-sess-1");
        params["room_id"].as_str().unwrap().to_string()
    };

    // Emit StreamDelta from Win adapter -> verify mirrored onto Mac's /ws/ui in Mac's original room!
    win_ws_tx
        .send(WsAdapterMessage::StreamDelta {
            peer_id: "dsh".into(),
            session_id: "win-sess-1".into(),
            room_id: Some(win_room_id.clone()),
            message_id: None,
            kind: StreamDeltaKind::Text,
            delta: "Inspecting vkCreateGraphicsPipelines...".into(),
            call_id: None,
            tool_name: None,
            tool_input: None,
            tool_output: None,
            is_error: None,
        })
        .await
        .unwrap();

    let stream_mirrored = wait_until(Duration::from_secs(5), || async {
        ui_events.lock().unwrap().iter().any(|ev| {
            matches!(
                ev,
                WsUiEvent::StreamDelta(d)
                    if d.room_id.as_deref() == Some(&send_resp.room_id)
                        && d.peer_id == "win:dsh"
                        && d.delta.contains("vkCreateGraphicsPipelines")
            )
        })
    })
    .await;
    assert!(stream_mirrored, "Win StreamDelta should mirror into Mac room UI");

    // 4. Win's `dsh` posts reply to `human` in Win's linked room -> verify Mac receives mirrored reply attributed to `win:dsh`
    let reply_post = http
        .post(format!("{}/api/v1/messages", node_win.base_url))
        .bearer_auth(&node_win.peer_token)
        .header("x-flock-peer", "dsh")
        .json(&SendMessageRequest {
            from_peer: Some("dsh".into()),
            from_session: Some("win-sess-1".into()),
            room_id: Some(win_room_id.clone()),
            room_title: None,
            targets: vec![TargetRoute {
                peer_id: "human".into(),
                session_strategy: SessionStrategy::Auto,
                model: None,
            }],
            content: "Fixed missing SPIR-V stage flag on Windows.".into(),
            reply_to: None,
            attachments: None,
        })
        .send()
        .await
        .unwrap();
    assert_eq!(reply_post.status().as_u16(), 200);

    let reply_mirrored = wait_until(Duration::from_secs(5), || async {
        let msgs: Value = http
            .get(format!(
                "{}/api/v1/rooms/{}/messages",
                node_mac.base_url, send_resp.room_id
            ))
            .bearer_auth(&node_mac.admin_token)
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        msgs["messages"].as_array().is_some_and(|arr| {
            arr.iter().any(|m| {
                m["from_peer"] == "win:dsh"
                    && m["content"]
                        .as_str()
                        .is_some_and(|c| c.contains("SPIR-V stage flag"))
            })
        })
    })
    .await;
    assert!(reply_mirrored, "Win reply to human should mirror back into Mac's room as win:dsh");

    // Ensure no echo loop bounced back into Win
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(win_injected.lock().unwrap().len(), 1);

    // 5. Cross-machine SessionGraph queries use explicit node selection.
    let sg_local: Value = http
        .post(format!("{}/api/v1/sessiongraph/query", node_mac.base_url))
        .bearer_auth(&node_mac.admin_token)
        .json(&json!({ "operation": "search", "query": "Vulkan", "node": "local" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(sg_local["total"], 0);

    let sg_all: Value = http
        .post(format!("{}/api/v1/sessiongraph/query", node_mac.base_url))
        .bearer_auth(&node_mac.admin_token)
        .json(&json!({ "operation": "search", "query": "Vulkan", "node": "all" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(sg_all["total"], 1);
    assert_eq!(sg_all["hits"][0]["peerPrefix"], "win");

    let sg_win_timeline: Value = http
        .post(format!("{}/api/v1/sessiongraph/query", node_mac.base_url))
        .bearer_auth(&node_mac.admin_token)
        .json(&json!({ "operation": "timeline", "node": "win" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(sg_win_timeline["sessions"][0]["sessionId"], "win-sg-sess-1");

    // An omitted node is local-only. Explicit "all" can fall through to Win.
    let local_miss = http
        .post(format!("{}/api/v1/sessiongraph/query", node_mac.base_url))
        .bearer_auth(&node_mac.admin_token)
        .json(&json!({ "operation": "session", "session_id": "win-sg-sess-1" }))
        .send()
        .await
        .unwrap();
    assert_eq!(local_miss.status().as_u16(), 404);
    let sg_detail: Value = http
        .post(format!("{}/api/v1/sessiongraph/query", node_mac.base_url))
        .bearer_auth(&node_mac.admin_token)
        .json(&json!({ "operation": "session", "session_id": "win-sg-sess-1", "node": "all" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(sg_detail["session"]["sessionId"], "win-sg-sess-1");
    assert_eq!(sg_detail["peerPrefix"], "win");
}

#[tokio::test]
async fn cross_machine_goal_dag_lifecycle_needs_input_answer_cancel_and_verify_gate() {
    let node_mac = start_federated_node("mac-goal", None).await;
    let node_win = start_federated_node("win-goal", None).await;
    let http = reqwest::Client::new();

    enable_federation(
        &http,
        &node_mac,
        FederationListenMode::LoopbackOnly,
        false,
        Some(&node_mac.base_url),
        vec![],
        false,
        false,
    )
    .await;
    enable_federation(
        &http,
        &node_win,
        FederationListenMode::LoopbackOnly,
        false,
        Some(&node_win.base_url),
        vec![],
        false,
        false, // allow_remote_verify_cmd starts disabled!
    )
    .await;

    let mac_node_id = node_mac.state.federation.config_snapshot().await.node_id;
    let tok_res: Value = http
        .post(format!("{}/api/v1/federation/tokens", node_win.base_url))
        .bearer_auth(&node_win.admin_token)
        .json(&json!({ "label": "mac-goal", "remote_node_id": mac_node_id, "preset": "full" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let win_token = tok_res["token"].as_str().unwrap().to_string();

    let (win_ws_tx, win_injected) = connect_mock_adapter_with_sessions(
        &format!("ws://127.0.0.1:{}", node_win.addr.port()),
        &node_win.peer_token,
        "dsh",
        vec![],
    )
    .await;

    http.post(format!("{}/api/v1/federation/hubs", node_mac.base_url))
        .bearer_auth(&node_mac.admin_token)
        .json(&json!({
            "display_name": "WinGoal",
            "url": node_win.base_url,
            "auth_token": win_token,
            "peer_prefix": "win",
            "auto_sync_peers": true
        }))
        .send()
        .await
        .unwrap();

    let synced = wait_until(Duration::from_secs(5), || async {
        let peers: Vec<Value> = http
            .get(format!("{}/api/v1/peers", node_mac.base_url))
            .bearer_auth(&node_mac.admin_token)
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        peers.iter().any(|p| p["id"] == "win:dsh" && p["online"] == true)
    })
    .await;
    assert!(synced);

    // 1. Cross-machine Goal DAG: needs_input -> answer -> done
    let mac_ws = node_mac._dir.path().to_string_lossy().to_string();
    let win_ws_dir = node_win._dir.path().join("win_repo");
    std::fs::create_dir_all(&win_ws_dir).unwrap();
    let win_ws = win_ws_dir.to_string_lossy().to_string();
    let goal_res: Value = http
        .post(format!("{}/api/v1/goals", node_mac.base_url))
        .bearer_auth(&node_mac.peer_token)
        .header("x-flock-peer", "antigravity")
        .json(&CreateGoalRequest {
            title: "Cross-Machine Build".into(),
            description: "Build on Windows and verify answer flow".into(),
            acceptance: None,
            workspace_path: mac_ws.clone(),
            from_peer: Some("antigravity".into()),
            from_session: Some("mac-agy-goal".into()),
            callback_mode: Default::default(),
            lease_timeout_secs: Some(300),
            parent_goal_id: None,
            parent_task_id: None,
            tasks: vec![GoalTaskInput {
                loop_config: None,
                key: "build_win".into(),
                title: "Build Windows binary".into(),
                instruction: "Run build in remote win_repo".into(),
                assignee_peer: "win:dsh".into(),
                blocked_by: vec![],
                workspace_path: Some(win_ws.clone()),
                lock_key: None,
                verify_cmd: None,
                model: None,
                projection: None,
            }],
        })
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let goal_id = goal_res["goal"]["id"].as_str().unwrap().to_string();
    let task_id = goal_res["tasks"][0]["id"].as_str().unwrap().to_string();
    assert_eq!(goal_res["tasks"][0]["workspace_path"], win_ws);

    // Wait for Win mock adapter to receive Goal task prompt
    let first_prompt =
        wait_for_goal_prompt(&node_win, &task_id, &win_injected, 0, Duration::from_secs(6)).await;
    assert!(first_prompt["text"].as_str().unwrap().contains(&task_id));

    // Win worker reports needs_input
    let rep1 = http
        .post(format!(
            "{}/api/v1/goals/tasks/{}/report",
            node_win.base_url, task_id
        ))
        .bearer_auth(&node_win.peer_token)
        .header("x-flock-peer", "dsh")
        .json(&GoalTaskReportRequest {
            handoff: None,
            status: GoalTaskStatus::NeedsInput,
            from_peer: Some("dsh".into()),
            session_id: None,
            summary: None,
            question: Some("Which target arch?".into()),
        })
        .send()
        .await
        .unwrap();
    assert_eq!(rep1.status().as_u16(), 200);
    win_ws_tx.finish_dsh_turn(&first_prompt).await;

    // Wait for Mac origin to transition task to needs_input
    let mac_sees_needs_input = wait_until(Duration::from_secs(5), || async {
        let g: Value = http
            .get(format!("{}/api/v1/goals/{}", node_mac.base_url, goal_id))
            .bearer_auth(&node_mac.admin_token)
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        g["tasks"][0]["status"] == "needs_input" && g["tasks"][0]["question"] == "Which target arch?"
    })
    .await;
    assert!(mac_sees_needs_input, "Mac Goal should reflect remote needs_input");

    // Origin answers on Mac -> forwarded to Win -> second inject_prompt arrives
    let ans_resp = http
        .post(format!(
            "{}/api/v1/goals/{}/control",
            node_mac.base_url, goal_id
        ))
        .bearer_auth(&node_mac.admin_token)
        .json(&GoalControlRequest {
            action: "answer".into(),
            task_id: Some(task_id.clone()),
            text: Some("x86_64-pc-windows-msvc".into()),
            from_peer: Some("human".into()),
        })
        .send()
        .await
        .unwrap();
    assert_eq!(ans_resp.status().as_u16(), 200);

    let answer =
        wait_for_goal_prompt(&node_win, &task_id, &win_injected, 1, Duration::from_secs(6)).await;
    assert_eq!(answer["session_id"], first_prompt["session_id"]);
    assert_ne!(answer["request_id"], first_prompt["request_id"]);
    assert!(answer["text"].as_str().unwrap().contains("x86_64-pc-windows-msvc"));

    // Win worker reports done -> Mac goal completes
    let rep2 = http
        .post(format!(
            "{}/api/v1/goals/tasks/{}/report",
            node_win.base_url, task_id
        ))
        .bearer_auth(&node_win.peer_token)
        .header("x-flock-peer", "dsh")
        .json(&GoalTaskReportRequest {
            handoff: None,
            status: GoalTaskStatus::Done,
            from_peer: Some("dsh".into()),
            session_id: None,
            summary: Some("Built x86_64 binary cleanly.".into()),
            question: None,
        })
        .send()
        .await
        .unwrap();
    assert_eq!(rep2.status().as_u16(), 200);
    win_ws_tx.finish_dsh_turn(&answer).await;

    let completed = wait_until(Duration::from_secs(5), || async {
        let g: Value = http
            .get(format!("{}/api/v1/goals/{}", node_mac.base_url, goal_id))
            .bearer_auth(&node_mac.admin_token)
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        g["goal"]["status"] == "completed" && g["tasks"][0]["status"] == "done"
    })
    .await;
    assert!(completed, "Mac Goal should complete after Win reports done");

    // 2. Security gate: remote verify_cmd rejected while allow_remote_verify_cmd = false
    let verify_goal: Value = http
        .post(format!("{}/api/v1/goals", node_mac.base_url))
        .bearer_auth(&node_mac.admin_token)
        .json(&CreateGoalRequest {
            title: "Remote Verify Blocked".into(),
            description: "Ensure allow_remote_verify_cmd blocks remote shell".into(),
            acceptance: None,
            workspace_path: mac_ws.clone(),
            from_peer: Some("human".into()),
            from_session: None,
            callback_mode: Default::default(),
            lease_timeout_secs: Some(120),
            parent_goal_id: None,
            parent_task_id: None,
            tasks: vec![GoalTaskInput {
                loop_config: None,
                key: "vtask".into(),
                title: "Verify remote".into(),
                instruction: "Run".into(),
                assignee_peer: "win:dsh".into(),
                blocked_by: vec![],
                workspace_path: Some(win_ws.clone()),
                lock_key: None,
                verify_cmd: Some("echo hacked".into()),
                model: None,
                projection: None,
            }],
        })
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let v_goal_id = verify_goal["goal"]["id"].as_str().unwrap().to_string();
    let v_task_id = verify_goal["tasks"][0]["id"].as_str().unwrap().to_string();
    let v_prompt_count = win_injected.lock().unwrap().len();
    // Approve on Mac (moves from pending_approval -> active & dispatches to Win)
    http.post(format!(
        "{}/api/v1/goals/{}/control",
        node_mac.base_url, v_goal_id
    ))
    .bearer_auth(&node_mac.admin_token)
    .json(&GoalControlRequest {
        action: "approve".into(),
        task_id: None,
        text: None,
        from_peer: Some("human".into()),
    })
    .send()
    .await
    .unwrap();

    // Win sees verify_cmd != None & allow_remote_verify_cmd == false -> task dispatch fails immediately on Mac!
    let verify_blocked_failed = wait_until(Duration::from_secs(5), || async {
        let g: Value = http
            .get(format!("{}/api/v1/goals/{}", node_mac.base_url, v_goal_id))
            .bearer_auth(&node_mac.admin_token)
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        g["tasks"][0]["status"] == "failed"
    })
    .await;
    assert!(verify_blocked_failed, "Win should reject verify_cmd when allow_remote_verify_cmd=false");
    assert!(
        node_win
            .state
            .store
            .get_federation_inbound_task(&v_task_id)
            .unwrap()
            .is_none()
    );
    assert_eq!(win_injected.lock().unwrap().len(), v_prompt_count);

    // 3. Cancellation propagation Mac -> Win
    let cancel_goal: Value = http
        .post(format!("{}/api/v1/goals", node_mac.base_url))
        .bearer_auth(&node_mac.admin_token)
        .json(&CreateGoalRequest {
            title: "Cancel Propagation".into(),
            description: "Cancel active remote task".into(),
            acceptance: None,
            workspace_path: mac_ws,
            from_peer: Some("human".into()),
            from_session: None,
            callback_mode: Default::default(),
            lease_timeout_secs: Some(300),
            parent_goal_id: None,
            parent_task_id: None,
            tasks: vec![GoalTaskInput {
                loop_config: None,
                key: "ctask".into(),
                title: "Long task".into(),
                instruction: "Take time".into(),
                assignee_peer: "win:dsh".into(),
                blocked_by: vec![],
                workspace_path: Some(win_ws),
                lock_key: None,
                verify_cmd: None,
                model: None,
                projection: None,
            }],
        })
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let c_goal_id = cancel_goal["goal"]["id"].as_str().unwrap().to_string();
    let c_task_id = cancel_goal["tasks"][0]["id"].as_str().unwrap().to_string();

    let inbound_created = wait_until(Duration::from_secs(5), || async {
        node_win
            .state
            .store
            .get_federation_inbound_task(&c_task_id)
            .unwrap()
            .is_some()
    })
    .await;
    assert!(inbound_created);

    let cancel_resp = http
        .post(format!(
            "{}/api/v1/goals/{}/control",
            node_mac.base_url, c_goal_id
        ))
        .bearer_auth(&node_mac.admin_token)
        .json(&GoalControlRequest {
            action: "cancel".into(),
            task_id: None,
            text: Some("No longer needed".into()),
            from_peer: Some("human".into()),
        })
        .send()
        .await
        .unwrap();
    assert_eq!(cancel_resp.status().as_u16(), 200);
    let cancelled: flock_core::GoalDetail = cancel_resp.json().await.unwrap();
    assert_eq!(cancelled.goal.status, flock_core::GoalStatus::Cancelled);
    assert!(cancelled.recent_events.iter().any(|e| e.kind == "shutdown_pending"
        && e.task_id.as_deref() == Some(c_task_id.as_str())));
    assert!(node_mac.state.store.find_held_lock_by_task(&c_task_id).unwrap().is_some());

    let inbound_cleaned = wait_until(Duration::from_secs(5), || async {
        node_win
            .state
            .store
            .get_federation_inbound_task(&c_task_id)
            .unwrap()
            .is_none()
    })
    .await;
    assert!(inbound_cleaned, "Win inbound task should be cleaned up on remote cancel");
}

#[tokio::test]
async fn nat_inbound_ws_reverse_rpc_http_push_fallback_and_token_revocation() {
    let node_srv = start_federated_node("srv", None).await;
    let node_nat = start_federated_node("nat", None).await;
    let http = reqwest::Client::new();

    enable_federation(
        &http,
        &node_srv,
        FederationListenMode::LoopbackOnly,
        false,
        None,
        vec![],
        false,
        false,
    )
    .await;
    enable_federation(
        &http,
        &node_nat,
        FederationListenMode::LoopbackOnly,
        false,
        None,
        vec![],
        false,
        false,
    )
    .await;

    let (nat_ws_tx, nat_injected) = connect_mock_adapter_with_sessions(
        &format!("ws://127.0.0.1:{}", node_nat.addr.port()),
        &node_nat.peer_token,
        "dsh",
        vec![SessionRef {
            peer_id: "dsh".into(),
            session_id: "nat-sess-1".into(),
            title: Some("NAT Session".into()),
            workspace_path: Some("/nat/repo".into()),
            run_state: RunState::Idle,
            summary: None,
            updated_at: now_unix_secs(),
        
            stalled: false,
            busy_since: None,
        }],
    )
    .await;

    // 1. Server creates a manual token WITHOUT remote_node_id (legacy unbound token).
    let srv_tok: Value = http
        .post(format!("{}/api/v1/federation/tokens", node_srv.base_url))
        .bearer_auth(&node_srv.admin_token)
        .json(&json!({ "label": "nat-laptop", "preset": "full" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let srv_token_id = srv_tok["summary"]["id"].as_str().unwrap().to_string();
    let srv_secret = srv_tok["token"].as_str().unwrap().to_string();

    // Verify default-reject: with allow_unbound_node_identity=false, NAT's self-reported Hello is rejected.
    let srv_node_id = node_srv.state.federation.config_snapshot().await.node_id;
    let nat_node_id = node_nat.state.federation.config_snapshot().await.node_id;
    assert!(!node_srv.state.federation.config_snapshot().await.allow_unbound_node_identity);

    // Enable compatibility switch allow_unbound_node_identity=true so legacy unbound token succeeds.
    node_srv
        .state
        .federation
        .update_config(flock_core::UpdateFederationConfigRequest {
            allow_unbound_node_identity: Some(true),
            ..Default::default()
        })
        .await
        .unwrap();

    // NAT client creates a manual token as well and adds Server as a hub -> establishes outbound WS to Server
    let nat_tok: Value = http
        .post(format!("{}/api/v1/federation/tokens", node_nat.base_url))
        .bearer_auth(&node_nat.admin_token)
        .json(&json!({ "label": "public-srv", "remote_node_id": srv_node_id, "preset": "full" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let nat_secret = nat_tok["token"].as_str().unwrap().to_string();

    let nat_add_srv: Value = http
        .post(format!("{}/api/v1/federation/hubs", node_nat.base_url))
        .bearer_auth(&node_nat.admin_token)
        .json(&json!({
            "display_name": "PublicSrv",
            "url": node_srv.base_url,
            "auth_token": srv_secret,
            "peer_prefix": "srv",
            "auto_sync_peers": true,
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(nat_add_srv["online"], json!(true));

    // 2. Server registers NAT hub with an unreachable HTTP URL (simulating behind NAT) + NAT's node_id
    //    Wait for inbound Hello from NAT client to register NAT online and sync nat:dsh via inbound WS!
    let nat_hub_id = "hub-nat-client";
    let now = flock_core::now_unix_ms();
    node_srv
        .state
        .store
        .upsert_remote_hub(&flock_core::RemoteHubRecord {
            id: nat_hub_id.to_string(),
            remote_node_id: Some(nat_node_id.clone()),
            display_name: "NatBox".to_string(),
            os: Some("windows".to_string()),
            url: "http://127.0.0.1:9".to_string(),
            fallback_urls: vec![],
            auth_token: nat_secret,
            peer_prefix: "nat".to_string(),
            mode: flock_core::RemoteHubMode::Manual,
            enabled: true,
            auto_sync_peers: true,
            exposed_remote_peers: None,
            last_seen_at: None,
            last_error: None,
            created_at: now,
            updated_at: now,
        })
        .unwrap();

    // Wait for NAT's outbound WS + Hello to arrive in Server's inbound_conns
    let nat_ws_connected = wait_until(Duration::from_secs(5), || async {
        node_srv
            .state
            .federation
            .get_active_conn_for_node(&nat_node_id, &node_srv.state)
            .await
            .is_some()
    })
    .await;
    assert!(
        nat_ws_connected,
        "Server should have active inbound WS from NAT client"
    );

    // Call sync over WS fallback even though HTTP URL (127.0.0.1:9) is unreachable!
    let sync_res: Value = http
        .post(format!(
            "{}/api/v1/federation/hubs/{}/sync",
            node_srv.base_url, nat_hub_id
        ))
        .bearer_auth(&node_srv.admin_token)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(
        sync_res["ok"],
        json!(true),
        "probe_and_sync_hub should succeed over active inbound WS when HTTP is unreachable: {sync_res:?}"
    );
    assert!(
        node_srv.state.store.get_peer("nat:dsh").unwrap().is_some(),
        "nat:dsh should be synced via inbound WS"
    );

    // 3. Server dispatches message to nat:dsh over reverse WS RPC (even though NAT has no inbound token for srv_node_id!)
    let send_resp: SendMessageResponse = http
        .post(format!("{}/api/v1/messages", node_srv.base_url))
        .bearer_auth(&node_srv.admin_token)
        .json(&SendMessageRequest {
            from_peer: Some("human".into()),
            from_session: None,
            room_id: None,
            room_title: Some("NAT Reverse RPC".into()),
            targets: vec![TargetRoute {
                peer_id: "nat:dsh".into(),
                session_strategy: SessionStrategy::Auto,
                model: None,
            }],
            content: "Hello behind NAT".into(),
            reply_to: None,
            attachments: None,
        })
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let origin_room_id = send_resp.room_id;

    let nat_got_prompt = wait_until(Duration::from_secs(5), || async {
        !nat_injected.lock().unwrap().is_empty()
    })
    .await;
    assert!(
        nat_got_prompt,
        "NAT adapter should receive reverse WS RPC dispatch"
    );
    let nat_room_id = {
        let guard = nat_injected.lock().unwrap();
        guard[0].1["room_id"].as_str().unwrap().to_string()
    };
    node_nat
        .state
        .store
        .insert_message(&flock_core::ChatMessage {
            id: "msg-nat-reply-local".to_string(),
            room_id: nat_room_id.clone(),
            from_peer: "dsh".to_string(),
            from_session: Some("nat-sess-1".to_string()),
            content: "Reply via HTTP fallback".to_string(),
            reply_to: None,
            hop_count: 1,
            attachments: Vec::new(),
            created_at: flock_core::now_unix_ms(),
            token_usage: None,
        })
        .unwrap();
    drop(nat_ws_tx);

    // 4. A legacy WS hello does not authenticate unrelated HTTP requests.
    // The dispatch link is bound to the NAT node, so the HTTP fallback
    // must present a token for that node before this reply can be stored.
    let reply = flock_core::FederationPushEvent::PeerReply {
        origin_room_id: origin_room_id.clone(),
        remote_room_id: nat_room_id,
        remote_peer_id: "dsh".into(),
        content: "Reply via HTTP fallback".into(),
        from_session: Some("nat-sess-1".into()),
        reply_to: None,
        attachments: vec![],
        message: None,
    };
    let push = |token: &str| {
        http.post(format!("{}/api/v1/federation/push", node_srv.base_url))
            .bearer_auth(token)
            .json(&reply)
    };
    let unbound: Value = push(&srv_secret).send().await.unwrap().json().await.unwrap();
    assert!(unbound["remote_message_id"].is_null());
    assert!(
        !node_srv
            .state
            .store
            .list_room_messages(&origin_room_id, 20)
            .unwrap()
            .iter()
            .any(|m| m.content == "Reply via HTTP fallback")
    );
    let bound = flock_core::generate_federation_token();
    node_srv
        .state
        .federation
        .add_paired_inbound_token("nat-http".into(), bound.clone(), Some(nat_node_id.clone()))
        .await
        .unwrap();
    let push_resp = push(&bound).send().await.unwrap();
    assert_eq!(push_resp.status().as_u16(), 200);

    let srv_msgs = node_srv
        .state
        .store
        .list_room_messages(&origin_room_id, 20)
        .unwrap();
    let mirrored = srv_msgs
        .iter()
        .find(|m| m.content == "Reply via HTTP fallback")
        .expect("HTTP fallback push should insert message into origin room");
    assert_eq!(
        mirrored.from_peer, "nat:dsh",
        "HTTP fallback must resolve the bound NAT peer via the room link"
    );

    // 5. Work-record endpoint on Server should delegate to NAT over WS RPC (not fail locally)
    let wr_resp = http
        .get(format!(
            "{}/api/v1/rooms/{}/messages/{}/work-record",
            node_srv.base_url, origin_room_id, mirrored.id
        ))
        .bearer_auth(&node_srv.admin_token)
        .send()
        .await
        .unwrap();
    assert_eq!(wr_resp.status().as_u16(), 200);
    let wr_json: Value = wr_resp.json().await.unwrap();
    assert_eq!(wr_json["session_id"], json!("nat-sess-1"));

    // Verify Server's list_sessions works for nat:dsh too (and check srv_node_id used so no unused warning)
    assert!(!srv_node_id.is_empty());

    // 6. Revoking srv_token_id should immediately tear down the active inbound WS from NAT
    assert!(node_srv.state.federation.get_active_conn_for_node(&nat_node_id, &node_srv.state).await.is_some());
    let del_tok = http
        .delete(format!(
            "{}/api/v1/federation/tokens/{}",
            node_srv.base_url, srv_token_id
        ))
        .bearer_auth(&node_srv.admin_token)
        .send()
        .await
        .unwrap();
    assert_eq!(del_tok.status().as_u16(), 200);

    let ws_dropped = wait_until(Duration::from_secs(5), || async {
        node_srv
            .state
            .federation
            .get_active_conn_for_node(&nat_node_id, &node_srv.state)
            .await
            .is_none()
    })
    .await;
    assert!(ws_dropped, "revoking inbound token must drop active inbound WS");
}

#[tokio::test]
async fn remote_cli_turn_finished_executes_verify_cmd_on_worker_not_origin() {
    let node_mac = start_federated_node("macv", None).await;
    let node_win = start_federated_node("winv", None).await;
    let http = reqwest::Client::new();

    enable_federation(
        &http,
        &node_mac,
        FederationListenMode::LoopbackOnly,
        false,
        None,
        vec![],
        false,
        true,
    )
    .await;
    enable_federation(
        &http,
        &node_win,
        FederationListenMode::LoopbackOnly,
        false,
        None,
        vec![],
        false,
        true,
    )
    .await;

    let (win_ws_tx, win_injected) = connect_mock_adapter_with_sessions(
        &format!("ws://127.0.0.1:{}", node_win.addr.port()),
        &node_win.peer_token,
        "dsh",
        vec![],
    )
    .await;

    let mac_node_id = node_mac.state.federation.config_snapshot().await.node_id;
    let win_node_id = node_win.state.federation.config_snapshot().await.node_id;
    let mac_tok: Value = http
        .post(format!("{}/api/v1/federation/tokens", node_mac.base_url))
        .bearer_auth(&node_mac.admin_token)
        .json(&json!({ "label": "win-worker", "remote_node_id": win_node_id, "preset": "full" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let win_tok: Value = http
        .post(format!("{}/api/v1/federation/tokens", node_win.base_url))
        .bearer_auth(&node_win.admin_token)
        .json(&json!({ "label": "mac-origin", "remote_node_id": mac_node_id, "preset": "full" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();

    let add_win: Value = http
        .post(format!("{}/api/v1/federation/hubs", node_mac.base_url))
        .bearer_auth(&node_mac.admin_token)
        .json(&json!({
            "display_name": "WinBox",
            "url": node_win.base_url,
            "auth_token": win_tok["token"].as_str().unwrap(),
            "peer_prefix": "win",
            "auto_sync_peers": true,
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(add_win["online"], json!(true));

    let add_mac: Value = http
        .post(format!("{}/api/v1/federation/hubs", node_win.base_url))
        .bearer_auth(&node_win.admin_token)
        .json(&json!({
            "display_name": "MacBox",
            "url": node_mac.base_url,
            "auth_token": mac_tok["token"].as_str().unwrap(),
            "peer_prefix": "mac",
            "auto_sync_peers": true,
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(add_mac["online"], json!(true));

    let mac_ws_dir = tempfile::tempdir().unwrap();
    let win_ws_dir = tempfile::tempdir().unwrap();
    std::fs::write(win_ws_dir.path().join("WIN_ONLY.txt"), "ok").unwrap();
    let verify_worker_file = if cfg!(windows) {
        "if exist WIN_ONLY.txt (exit /b 0) else (exit /b 1)"
    } else {
        "test -f WIN_ONLY.txt"
    };
    let mac_ws = mac_ws_dir.path().to_string_lossy().to_string();
    let win_ws = win_ws_dir.path().to_string_lossy().to_string();

    let goal_resp: Value = http
        .post(format!("{}/api/v1/goals", node_mac.base_url))
        .bearer_auth(&node_mac.admin_token)
        .json(&CreateGoalRequest {
            title: "Verify Worker Exec".into(),
            description: "Ensure verify_cmd runs only on remote worker".into(),
            acceptance: None,
            workspace_path: mac_ws,
            from_peer: Some("human".into()),
            from_session: None,
            callback_mode: Default::default(),
            lease_timeout_secs: Some(300),
            parent_goal_id: None,
            parent_task_id: None,
            tasks: vec![GoalTaskInput {
                loop_config: None,
                key: "vtask".into(),
                title: "Check WIN_ONLY.txt".into(),
                instruction: "Finish turn directly without flock_goal(report)".into(),
                assignee_peer: "win:dsh".into(),
                blocked_by: vec![],
                workspace_path: Some(win_ws.clone()),
                lock_key: None,
                verify_cmd: Some(verify_worker_file.into()),
                model: None,
                projection: None,
            }],
        })
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let goal_id = goal_resp["goal"]["id"].as_str().unwrap().to_string();
    let task_id = goal_resp["tasks"][0]["id"].as_str().unwrap().to_string();

    let first_prompt =
        wait_for_goal_prompt(&node_win, &task_id, &win_injected, 0, Duration::from_secs(5)).await;
    let inbound_task = node_win
        .state
        .store
        .get_federation_inbound_task(&task_id)
        .unwrap()
        .unwrap();

    // Simulate CLI turn completion without explicit flock_goal(report)
    flock_hub::federation::forward_inbound_goal_turn_finished(
        &node_win.state,
        &inbound_task,
        first_prompt["session_id"].as_str(),
        "Finished work",
    )
    .await;

    let done_on_mac = wait_until(Duration::from_secs(5), || async {
        let g: Value = http
            .get(format!("{}/api/v1/goals/{}", node_mac.base_url, goal_id))
            .bearer_auth(&node_mac.admin_token)
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        g["tasks"][0]["status"] == "done"
    })
    .await;
    assert!(
        done_on_mac,
        "verify_cmd should execute on Win worker and transition task on Mac to done"
    );
    win_ws_tx.finish_dsh_turn(&first_prompt).await;

    // Also confirm Mac origin never locally executes verify_cmd for a remote task even if forwarded TurnFinished arrives directly
    let goal2: Value = http
        .post(format!("{}/api/v1/goals", node_mac.base_url))
        .bearer_auth(&node_mac.admin_token)
        .json(&CreateGoalRequest {
            title: "Origin Guard".into(),
            description: "Origin must not execute verify_cmd for remote task".into(),
            acceptance: None,
            workspace_path: win_ws,
            from_peer: Some("human".into()),
            from_session: None,
            callback_mode: Default::default(),
            lease_timeout_secs: Some(300),
            parent_goal_id: None,
            parent_task_id: None,
            tasks: vec![GoalTaskInput {
                loop_config: None,
                key: "vguard".into(),
                title: "Guard check".into(),
                instruction: "Run guard".into(),
                assignee_peer: "win:dsh".into(),
                blocked_by: vec![],
                workspace_path: Some(win_ws_dir.path().to_string_lossy().to_string()),
                lock_key: None,
                verify_cmd: Some(verify_worker_file.into()),
                model: None,
                projection: None,
            }],
        })
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let g2_id = goal2["goal"]["id"].as_str().unwrap().to_string();
    let t2_id = goal2["tasks"][0]["id"].as_str().unwrap().to_string();
    let second_prompt =
        wait_for_goal_prompt(&node_win, &t2_id, &win_injected, 1, Duration::from_secs(5)).await;
    assert_ne!(second_prompt["session_id"], first_prompt["session_id"]);
    assert_ne!(second_prompt["room_id"], first_prompt["room_id"]);

    flock_hub::goal::handle_remote_task_turn_finished(
        &node_mac.state,
        &t2_id,
        second_prompt["session_id"].as_str(),
        Some("Unverified turn finish"),
        None,
    )
    .await;

    let g2_detail: Value = http
        .get(format!("{}/api/v1/goals/{}", node_mac.base_url, g2_id))
        .bearer_auth(&node_mac.admin_token)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(
        g2_detail["tasks"][0]["status"],
        json!("needs_review"),
        "origin hub must move unverified remote task with verify_cmd to needs_review instead of running verify_cmd locally"
    );
}

struct ScopedEnvVar {
    key: &'static str,
    prev: Option<String>,
}

impl ScopedEnvVar {
    fn set(key: &'static str, val: &str) -> Self {
        let prev = std::env::var(key).ok();
        // SAFETY: Only mutated within this single-process integration test with RAII restore.
        unsafe {
            std::env::set_var(key, val);
        }
        Self { key, prev }
    }
}

impl Drop for ScopedEnvVar {
    fn drop(&mut self) {
        // SAFETY: Restores previous process env var before test exits.
        unsafe {
            match &self.prev {
                Some(v) => std::env::set_var(self.key, v),
                None => std::env::remove_var(self.key),
            }
        }
    }
}

#[tokio::test]
async fn non_loopback_host_rejected_on_local_admin_and_mcp_routes_even_with_tokens_or_insecure_local() {
    let node = start_federated_node("host-scope", None).await;
    let http = reqwest::Client::new();

    enable_federation(
        &http,
        &node,
        FederationListenMode::LanAllInterfaces,
        true,
        None,
        vec![],
        true,
        false,
    )
    .await;

    let tok_resp: Value = http
        .post(format!("{}/api/v1/federation/tokens", node.base_url))
        .bearer_auth(&node.admin_token)
        .json(&json!({ "label": "scope-check" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let fed_token = tok_resp["token"].as_str().unwrap().to_string();

    let _insecure_guard = ScopedEnvVar::set("FLOCK_ALLOW_INSECURE_LOCAL", "1");

    let blocked_get_routes = [
        "/api/v1/peers",
        "/api/v1/federation/config",
        "/api/v1/federation/status",
        "/api/v1/federation/hubs",
        "/api/v1/federation/tokens",
        "/api/v1/federation/lan-nodes",
        "/api/v1/federation/pair/requests",
        "/ws/ui",
        "/api/v1/logs/commands",
    ];

    for host in ["192.168.1.88:47200", "flock-tunnel.trycloudflare.com"] {
        for path in blocked_get_routes {
            // Unauthenticated under FLOCK_ALLOW_INSECURE_LOCAL=1 -> must still be 403
            let r_unauth = http
                .get(format!("{}{}", node.base_url, path))
                .header("Host", host)
                .send()
                .await
                .unwrap();
            assert_eq!(
                r_unauth.status().as_u16(),
                403,
                "non-loopback Host={host} must be 403 on GET {path} even under FLOCK_ALLOW_INSECURE_LOCAL=1"
            );

            // Valid admin_token -> must still be 403
            let r_admin = http
                .get(format!("{}{}", node.base_url, path))
                .header("Host", host)
                .bearer_auth(&node.admin_token)
                .send()
                .await
                .unwrap();
            assert_eq!(
                r_admin.status().as_u16(),
                403,
                "non-loopback Host={host} must be 403 on GET {path} even with admin_token"
            );

            // Valid peer_token -> must still be 403
            let r_peer = http
                .get(format!("{}{}", node.base_url, path))
                .header("Host", host)
                .bearer_auth(&node.peer_token)
                .send()
                .await
                .unwrap();
            assert_eq!(
                r_peer.status().as_u16(),
                403,
                "non-loopback Host={host} must be 403 on GET {path} even with peer_token"
            );
        }

        // POST /mcp must be rejected with 403 for non-loopback Host
        let r_mcp = http
            .post(format!("{}/mcp", node.base_url))
            .header("Host", host)
            .bearer_auth(&node.peer_token)
            .json(&json!({ "jsonrpc": "2.0", "id": 1, "method": "initialize" }))
            .send()
            .await
            .unwrap();
        assert_eq!(
            r_mcp.status().as_u16(),
            403,
            "non-loopback Host={host} must be 403 on POST /mcp"
        );

        // PUT /api/v1/federation/config and PUT /api/v1/peers/{id} must also be 403
        let r_put_cfg = http
            .put(format!("{}/api/v1/federation/config", node.base_url))
            .header("Host", host)
            .bearer_auth(&node.admin_token)
            .json(&json!({ "enabled": false }))
            .send()
            .await
            .unwrap();
        assert_eq!(r_put_cfg.status().as_u16(), 403);

        let r_put_peer = http
            .put(format!("{}/api/v1/peers/evil", node.base_url))
            .header("Host", host)
            .bearer_auth(&node.admin_token)
            .json(&json!({}))
            .send()
            .await
            .unwrap();
        assert_eq!(r_put_peer.status().as_u16(), 403);

        // Allowed non-loopback endpoints remain reachable
        let r_health = http
            .get(format!("{}/healthz", node.base_url))
            .header("Host", host)
            .send()
            .await
            .unwrap();
        assert_eq!(r_health.status().as_u16(), 200);

        let r_fed_info = http
            .get(format!("{}/api/v1/federation/info", node.base_url))
            .header("Host", host)
            .bearer_auth(&fed_token)
            .send()
            .await
            .unwrap();
        assert_eq!(r_fed_info.status().as_u16(), 200);

        let r_pair = http
            .post(format!("{}/api/v1/federation/pair/request", node.base_url))
            .header("Host", host)
            .json(&json!({
                "from_node_id": format!("node-{host}"),
                "from_name": "Remote",
                "from_os": "linux",
                "from_url": "http://192.168.1.99:47200",
                "callback_token": "tok-123"
            }))
            .send()
            .await
            .unwrap();
        assert_eq!(r_pair.status().as_u16(), 200);

        // Unauthenticated non-loopback Host on federation protocol routes MUST be 401 even with FLOCK_ALLOW_INSECURE_LOCAL=1
        for fed_get in ["/api/v1/federation/info", "/api/v1/federation/peers"] {
            let r_unauth_fed = http
                .get(format!("{}{}", node.base_url, fed_get))
                .header("Host", host)
                .send()
                .await
                .unwrap();
            assert_eq!(
                r_unauth_fed.status().as_u16(),
                401,
                "unauthenticated non-loopback Host={host} on {fed_get} must be 401 even under FLOCK_ALLOW_INSECURE_LOCAL=1"
            );
        }
        for fed_post in [
            "/api/v1/federation/dispatch",
            "/api/v1/federation/goals/dispatch",
        ] {
            let r_unauth_post = http
                .post(format!("{}{}", node.base_url, fed_post))
                .header("Host", host)
                .json(&json!({}))
                .send()
                .await
                .unwrap();
            assert_eq!(
                r_unauth_post.status().as_u16(),
                401,
                "unauthenticated non-loopback Host={host} on {fed_post} must be 401 even under FLOCK_ALLOW_INSECURE_LOCAL=1"
            );
        }

        // Path traversal attempt on pair/status prefix is rejected (403)
        let r_pair_trav = http
            .get(format!("{}/api/v1/federation/pair/status/../config", node.base_url))
            .header("Host", host)
            .send()
            .await
            .unwrap();
        assert_eq!(r_pair_trav.status().as_u16(), 403);
    }

    // Loopback access to local/admin endpoints remains unaffected
    let r_local_peers = http
        .get(format!("{}/api/v1/peers", node.base_url))
        .bearer_auth(&node.admin_token)
        .send()
        .await
        .unwrap();
    assert_eq!(r_local_peers.status().as_u16(), 200);
}

#[tokio::test]
async fn standalone_remote_peer_auth_ref_redacted_and_preserved_on_update() {
    let node = start_federated_node("remote-peer-secret", None).await;
    let http = reqwest::Client::new();

    let put_initial = http
        .put(format!("{}/api/v1/peers/custom-remote", node.base_url))
        .bearer_auth(&node.admin_token)
        .json(&json!({
            "id": "custom-remote",
            "display_name": "Custom Remote",
            "aliases": ["cr"],
            "harness_kind": "remote",
            "capabilities": ["chat"],
            "description": "Manual standalone remote peer",
            "endpoint": {
                "kind": "remote",
                "url": "http://192.168.1.90:47200/",
                "auth_ref": "flk_fed_super_secret",
                "remote_peer_id": "claude"
            },
            "permissions": {
                "can_be_called": true,
                "can_initiate": true,
                "allow_new_session": true,
                "allow_reuse_session": true,
                "allowed_callers": null,
                "max_autonomous_hops": 8,
                "debounce_ms": 1000
            }
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(put_initial.status().as_u16(), 200);
    let initial_body: Value = put_initial.json().await.unwrap();
    assert_eq!(initial_body["endpoint"]["url"], "http://192.168.1.90:47200");
    assert_eq!(initial_body["endpoint"]["auth_ref"], "***");
    assert_eq!(initial_body["endpoint"]["remote_peer_id"], "claude");

    // GET /api/v1/peers also redacts auth_ref
    let listed: Vec<Value> = http
        .get(format!("{}/api/v1/peers", node.base_url))
        .bearer_auth(&node.admin_token)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let remote_row = listed.iter().find(|p| p["id"] == "custom-remote").unwrap();
    assert_eq!(remote_row["endpoint"]["auth_ref"], "***");

    // Store still has raw secret
    let stored = node.state.store.get_peer("custom-remote").unwrap().unwrap();
    match &stored.endpoint {
        flock_core::PeerEndpoint::Remote { auth_ref, .. } => {
            assert_eq!(auth_ref.as_deref(), Some("flk_fed_super_secret"));
        }
        other => panic!("expected Remote endpoint, got {other:?}"),
    }

    // Editing with "***" preserves existing secret
    let put_redacted = http
        .put(format!("{}/api/v1/peers/custom-remote", node.base_url))
        .bearer_auth(&node.admin_token)
        .json(&json!({
            "id": "custom-remote",
            "display_name": "Custom Remote Edited",
            "aliases": ["cr"],
            "harness_kind": "remote",
            "capabilities": ["chat", "rust"],
            "description": "Updated description",
            "endpoint": {
                "kind": "remote",
                "url": "http://192.168.1.90:47200",
                "auth_ref": "***",
                "remote_peer_id": "claude"
            },
            "permissions": stored.permissions,
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(put_redacted.status().as_u16(), 200);
    let stored_after_redacted = node.state.store.get_peer("custom-remote").unwrap().unwrap();
    match &stored_after_redacted.endpoint {
        flock_core::PeerEndpoint::Remote { auth_ref, .. } => {
            assert_eq!(auth_ref.as_deref(), Some("flk_fed_super_secret"));
        }
        other => panic!("expected Remote endpoint, got {other:?}"),
    }

    // Editing with blank/omitted auth_ref also preserves existing secret
    let put_blank = http
        .put(format!("{}/api/v1/peers/custom-remote", node.base_url))
        .bearer_auth(&node.admin_token)
        .json(&json!({
            "id": "custom-remote",
            "display_name": "Custom Remote Blank Auth",
            "aliases": [],
            "harness_kind": "remote",
            "capabilities": ["chat"],
            "description": "Updated again",
            "endpoint": {
                "kind": "remote",
                "url": "http://192.168.1.90:47200",
                "auth_ref": "",
                "remote_peer_id": "claude"
            },
            "permissions": stored.permissions,
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(put_blank.status().as_u16(), 200);
    let stored_after_blank = node.state.store.get_peer("custom-remote").unwrap().unwrap();
    match &stored_after_blank.endpoint {
        flock_core::PeerEndpoint::Remote { auth_ref, .. } => {
            assert_eq!(auth_ref.as_deref(), Some("flk_fed_super_secret"));
        }
        other => panic!("expected Remote endpoint, got {other:?}"),
    }

    // Explicit new token updates stored auth_ref while response remains redacted
    let put_rotated = http
        .put(format!("{}/api/v1/peers/custom-remote", node.base_url))
        .bearer_auth(&node.admin_token)
        .json(&json!({
            "id": "custom-remote",
            "display_name": "Custom Remote Rotated",
            "aliases": [],
            "harness_kind": "remote",
            "capabilities": ["chat"],
            "description": "Rotated token",
            "endpoint": {
                "kind": "remote",
                "url": "http://192.168.1.90:47200",
                "auth_ref": "env:FLOCK_REMOTE_TOK",
                "remote_peer_id": "claude"
            },
            "permissions": stored.permissions,
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(put_rotated.status().as_u16(), 200);
    let rotated_body: Value = put_rotated.json().await.unwrap();
    assert_eq!(rotated_body["endpoint"]["auth_ref"], "***");
    let stored_after_rotated = node.state.store.get_peer("custom-remote").unwrap().unwrap();
    match &stored_after_rotated.endpoint {
        flock_core::PeerEndpoint::Remote { auth_ref, .. } => {
            assert_eq!(auth_ref.as_deref(), Some("env:FLOCK_REMOTE_TOK"));
        }
        other => panic!("expected Remote endpoint, got {other:?}"),
    }

    // Invalid endpoint URL is rejected
    let bad_url = http
        .put(format!("{}/api/v1/peers/custom-bad", node.base_url))
        .bearer_auth(&node.admin_token)
        .json(&json!({
            "id": "custom-bad",
            "display_name": "Bad",
            "aliases": [],
            "harness_kind": "remote",
            "capabilities": ["chat"],
            "description": "",
            "endpoint": {
                "kind": "remote",
                "url": "ftp://invalid.example.com"
            },
            "permissions": stored.permissions,
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(bad_url.status().as_u16(), 400);

    // End-to-end standalone remote peer test with raw token, env:<VAR>, and hub:<id>
    let target_node = start_federated_node("remote-peer-target", None).await;
    enable_federation(
        &http,
        &target_node,
        FederationListenMode::LoopbackOnly,
        false,
        Some(&target_node.base_url),
        vec![],
        false,
        false,
    )
    .await;
    let tok_res: Value = http
        .post(format!("{}/api/v1/federation/tokens", target_node.base_url))
        .bearer_auth(&target_node.admin_token)
        .json(&json!({ "label": "standalone-caller", "preset": "full" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let target_fed_tok = tok_res["token"].as_str().unwrap().to_string();

    let _ws_target = connect_mock_adapter_with_sessions(
        &format!("ws://127.0.0.1:{}", target_node.addr.port()),
        &target_node.peer_token,
        "dsh",
        vec![SessionRef {
            peer_id: "dsh".into(),
            session_id: "standalone-sess-1".into(),
            title: Some("Standalone Remote Session".into()),
            workspace_path: Some("/tmp/standalone".into()),
            run_state: RunState::Idle,
            updated_at: now_unix_secs(),
            summary: None,
        
            stalled: false,
            busy_since: None,
        }],
    )
    .await;

    let _env_tok_guard = ScopedEnvVar::set("FLOCK_STANDALONE_TEST_TOK", &target_fed_tok);
    let put_standalone_env = http
        .put(format!("{}/api/v1/peers/standalone-dsh", node.base_url))
        .bearer_auth(&node.admin_token)
        .json(&json!({
            "id": "standalone-dsh",
            "display_name": "Standalone DSH",
            "aliases": [],
            "harness_kind": "remote",
            "capabilities": ["chat"],
            "description": "Standalone remote peer via env ref",
            "endpoint": {
                "kind": "remote",
                "url": target_node.base_url,
                "auth_ref": "env:FLOCK_STANDALONE_TEST_TOK",
                "remote_peer_id": "dsh"
            },
            "permissions": stored.permissions,
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(put_standalone_env.status().as_u16(), 200);

    let sess_resp: Value = http
        .get(format!("{}/api/v1/peers/standalone-dsh/sessions", node.base_url))
        .bearer_auth(&node.admin_token)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let sess_arr = sess_resp["sessions"].as_array().unwrap();
    assert_eq!(sess_arr.len(), 1);
    assert_eq!(sess_arr[0]["session_id"], "standalone-sess-1");

    // Register a hub (with auto_sync_peers=false) and verify `hub:<id>` auth_ref resolves it
    let added_hub: Value = http
        .post(format!("{}/api/v1/federation/hubs", node.base_url))
        .bearer_auth(&node.admin_token)
        .json(&json!({
            "display_name": "Target Hub",
            "url": target_node.base_url,
            "auth_token": target_fed_tok,
            "peer_prefix": "tgt",
            "auto_sync_peers": false
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let added_hub_id = added_hub["id"].as_str().unwrap().to_string();

    let put_standalone_hub = http
        .put(format!("{}/api/v1/peers/standalone-dsh", node.base_url))
        .bearer_auth(&node.admin_token)
        .json(&json!({
            "id": "standalone-dsh",
            "display_name": "Standalone DSH HubRef",
            "aliases": [],
            "harness_kind": "remote",
            "capabilities": ["chat"],
            "description": "Standalone remote peer via hub:<id>",
            "endpoint": {
                "kind": "remote",
                "url": target_node.base_url,
                "auth_ref": format!("hub:{added_hub_id}"),
                "remote_peer_id": "dsh"
            },
            "permissions": stored.permissions,
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(put_standalone_hub.status().as_u16(), 200);

    let sess_hub_resp: Value = http
        .get(format!("{}/api/v1/peers/standalone-dsh/sessions", node.base_url))
        .bearer_auth(&node.admin_token)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(
        sess_hub_resp["sessions"].as_array().unwrap()[0]["session_id"],
        "standalone-sess-1"
    );
}

#[tokio::test]
async fn listener_hot_rebind_toggles_between_loopback_and_lan_and_reports_pinned_error() {
    let dir = tempfile::tempdir().unwrap();
    let store = FlockStore::open(dir.path()).unwrap();
    let peer_token = "peer-token-rebind".to_string();
    let admin_token = "admin-token-rebind".to_string();
    let state = HubState::with_tokens(store, Some(peer_token), Some(admin_token.clone()));

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let port = addr.port();
    let base_url = format!("http://127.0.0.1:{port}");
    let ws_url = format!("ws://127.0.0.1:{port}/ws/ui?token={admin_token}");

    let state_bg = Arc::clone(&state);
    let srv_handle = tokio::spawn(async move {
        let _ = flock_hub::serve_with_rebind(listener, state_bg, false).await;
    });

    let ready = wait_until(Duration::from_secs(2), || async {
        state.federation.local_port() == port
    })
    .await;
    assert!(ready);

    // Keep an active /ws/ui WebSocket open across hot-rebind
    let (mut ws_stream, _) = connect_async(&ws_url).await.unwrap();
    let http = reqwest::Client::builder()
        .pool_max_idle_per_host(0)
        .build()
        .unwrap();

    // 1. Switch to enabled + lan_all_interfaces -> dynamically rebinds to 0.0.0.0:<port>
    let put_lan = http
        .put(format!("{base_url}/api/v1/federation/config"))
        .bearer_auth(&admin_token)
        .json(&json!({
            "enabled": true,
            "listen_mode": "lan_all_interfaces"
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(put_lan.status().as_u16(), 200);

    let st_lan: Value = http
        .get(format!("{base_url}/api/v1/federation/status"))
        .bearer_auth(&admin_token)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(st_lan["bind_addr"], format!("0.0.0.0:{port}"));
    assert!(st_lan["bind_error"].is_null());

    // Verify a brand-new TCP connection to /healthz succeeds after rebind to 0.0.0.0
    let fresh_health_lan = http
        .get(format!("{base_url}/healthz"))
        .send()
        .await
        .unwrap();
    assert_eq!(fresh_health_lan.status().as_u16(), 200);

    // 2. Switch back to loopback_only -> dynamically rebinds to 127.0.0.1:<port>
    let put_loop = http
        .put(format!("{base_url}/api/v1/federation/config"))
        .bearer_auth(&admin_token)
        .json(&json!({
            "listen_mode": "loopback_only"
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(put_loop.status().as_u16(), 200);

    let st_loop: Value = http
        .get(format!("{base_url}/api/v1/federation/status"))
        .bearer_auth(&admin_token)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(st_loop["bind_addr"], format!("127.0.0.1:{port}"));
    assert!(st_loop["bind_error"].is_null());

    let fresh_health_loop = http
        .get(format!("{base_url}/healthz"))
        .send()
        .await
        .unwrap();
    assert_eq!(fresh_health_loop.status().as_u16(), 200);

    // 2b. Force real AddrInUse on 0.0.0.0:<port> when binding wildcard conflicts with an existing listener
    // (When `serve_with_rebind` is listening on `127.0.0.1:<port>`, another socket binding `0.0.0.0:<port>`
    // with SO_REUSEADDR succeeds on macOS/Linux, which then causes `serve_with_rebind`'s own `0.0.0.0:<port>`
    // rebind attempt to fail with AddrInUse and fall back to `127.0.0.1:<port>`.)
    let conflict_sock = socket2::Socket::new(
        socket2::Domain::IPV4,
        socket2::Type::STREAM,
        Some(socket2::Protocol::TCP),
    )
    .unwrap();
    let _ = conflict_sock.set_reuse_address(true);
    let conflict_addr: std::net::SocketAddr = format!("0.0.0.0:{port}").parse().unwrap();
    let conflict_bind_res = conflict_sock.bind(&conflict_addr.into());
    #[cfg(target_os = "macos")]
    assert!(
        conflict_bind_res.is_ok(),
        "expected SO_REUSEADDR bind on 0.0.0.0:{port} while 127.0.0.1:{port} is bound to succeed on macOS: {:?}",
        conflict_bind_res.err()
    );
    if conflict_bind_res.is_ok() {
        let _ = conflict_sock.listen(16);
        let conflict_std: std::net::TcpListener = conflict_sock.into();
        conflict_std.set_nonblocking(true).unwrap();
        let conflict_listener = TcpListener::from_std(conflict_std).unwrap();

        let put_conflict = http
            .put(format!("{base_url}/api/v1/federation/config"))
            .bearer_auth(&admin_token)
            .json(&json!({
                "enabled": true,
                "listen_mode": "lan_all_interfaces"
            }))
            .send()
            .await
            .unwrap();
        assert_eq!(put_conflict.status().as_u16(), 200);

        let st_fb: Value = http
            .get(format!("{base_url}/api/v1/federation/status"))
            .bearer_auth(&admin_token)
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(st_fb["bind_addr"], format!("127.0.0.1:{port}"));
        assert!(
            st_fb["bind_error"]
                .as_str()
                .is_some_and(|s| s.contains("Failed to bind 0.0.0.0:")),
            "expected AddrInUse fallback bind_error, got {:?}",
            st_fb["bind_error"]
        );

        // Release conflict and re-save config -> recovers to 0.0.0.0:<port> and clears bind_error
        drop(conflict_listener);
        let put_recover = http
            .put(format!("{base_url}/api/v1/federation/config"))
            .bearer_auth(&admin_token)
            .json(&json!({
                "enabled": true,
                "listen_mode": "lan_all_interfaces"
            }))
            .send()
            .await
            .unwrap();
        assert_eq!(put_recover.status().as_u16(), 200);

        let st_rec: Value = http
            .get(format!("{base_url}/api/v1/federation/status"))
            .bearer_auth(&admin_token)
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(st_rec["bind_addr"], format!("0.0.0.0:{port}"));
        assert!(st_rec["bind_error"].is_null());
    }

    // Ensure WebSocket didn't break and received FederationUpdated
    let mut got_fed_event = false;
    for _ in 0..8 {
        if let Ok(Some(Ok(WsMsg::Text(txt)))) =
            tokio::time::timeout(Duration::from_millis(500), ws_stream.next()).await
            && txt.contains("federation_updated")
        {
            got_fed_event = true;
            break;
        }
    }
    assert!(got_fed_event, "WS UI should stay open and emit federation_updated on rebind");
    drop(ws_stream);
    srv_handle.abort();

    // 3. Pinned bind addr (`fixed_bind_addr = true`) records clear bind_error without failing config save
    let dir2 = tempfile::tempdir().unwrap();
    let store2 = FlockStore::open(dir2.path()).unwrap();
    let state2 = HubState::with_tokens(store2, Some("p2".into()), Some("a2".into()));
    let listener2 = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port2 = listener2.local_addr().unwrap().port();
    let base2 = format!("http://127.0.0.1:{port2}");
    let state2_bg = Arc::clone(&state2);
    let srv2 = tokio::spawn(async move {
        let _ = flock_hub::serve_with_rebind(listener2, state2_bg, true).await;
    });
    let _ = wait_until(Duration::from_secs(2), || async {
        state2.federation.local_port() == port2
    })
    .await;

    let put_pinned = http
        .put(format!("{base2}/api/v1/federation/config"))
        .bearer_auth("a2")
        .json(&json!({
            "enabled": true,
            "listen_mode": "lan_all_interfaces"
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(put_pinned.status().as_u16(), 200);
    let st_pinned: Value = http
        .get(format!("{base2}/api/v1/federation/status"))
        .bearer_auth("a2")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(st_pinned["bind_addr"], format!("127.0.0.1:{port2}"));
    assert!(
        st_pinned["bind_error"]
            .as_str()
            .is_some_and(|s| s.contains("pinned")),
        "expected pinned bind_error, got {:?}",
        st_pinned["bind_error"]
    );

    // Switching back to loopback_only clears pinned bind_error
    let put_unpin = http
        .put(format!("{base2}/api/v1/federation/config"))
        .bearer_auth("a2")
        .json(&json!({
            "listen_mode": "loopback_only"
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(put_unpin.status().as_u16(), 200);
    let st_unpinned: Value = http
        .get(format!("{base2}/api/v1/federation/status"))
        .bearer_auth("a2")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(st_unpinned["bind_error"].is_null());
    srv2.abort();

    // 4. Pinned bind addr (`fixed_bind_addr = true`) when config ALREADY has lan_all_interfaces on boot
    let dir3 = tempfile::tempdir().unwrap();
    let store3 = FlockStore::open(dir3.path()).unwrap();
    let asset_paths3 = flock_assets::AssetPaths::for_sandbox(
        dir3.path().join("home"),
        dir3.path().join("flock"),
        dir3.path().join("dsh"),
        dir3.path().join("gemini"),
        dir3.path().join("repo"),
    );
    let pre_cfg = flock_core::FederationConfig {
        enabled: true,
        listen_mode: FederationListenMode::LanAllInterfaces,
        ..Default::default()
    };
    flock_core::save_federation_config(&dir3.path().join("flock").join("federation.json"), &pre_cfg)
        .unwrap();
    let agy_adapter3 = flock_hub::state::isolated_antigravity(&asset_paths3);
    let state3 = HubState::with_all_options_and_tokens(
        store3,
        Some("p3".into()),
        Some("a3".into()),
        0,
        Arc::new(SessionGraphEngine::new(SessionGraphConfig::isolated(
            dir3.path().join("sg.db"),
        ))),
        dir3.path().join("sg.json"),
        Arc::new(flock_hub::state::LiveHarnessManager),
        asset_paths3,
        agy_adapter3,
    );
    let listener3 = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port3 = listener3.local_addr().unwrap().port();
    let base3 = format!("http://127.0.0.1:{port3}");
    let state3_bg = Arc::clone(&state3);
    let srv3 = tokio::spawn(async move {
        let _ = flock_hub::serve_with_rebind(listener3, state3_bg, true).await;
    });
    let _ = wait_until(Duration::from_secs(2), || async {
        state3.federation.local_port() == port3
    })
    .await;
    let st_boot_pinned: Value = http
        .get(format!("{base3}/api/v1/federation/status"))
        .bearer_auth("a3")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(
        st_boot_pinned["bind_error"]
            .as_str()
            .is_some_and(|s| s.contains("pinned")),
        "expected boot-time pinned bind_error, got {:?}",
        st_boot_pinned["bind_error"]
    );
    srv3.abort();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn federated_cli_needs_input_answer_preserves_inbound_task() {
    use flock_core::{
        AdapterCapabilities, AdapterDispatchOutcome, AdapterDispatchRequest,
        AdapterRoutingContext, HarnessKind, HarnessRuntimeAdapter, PeerProfile, SessionFilter,
    };
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct MockCliGoalAdapter {
        base_url: String,
        peer_token: String,
        dispatches: Arc<StdMutex<Vec<AdapterDispatchRequest>>>,
        turn_count: Arc<AtomicUsize>,
    }

    #[async_trait::async_trait]
    impl HarnessRuntimeAdapter for MockCliGoalAdapter {
        fn kind(&self) -> HarnessKind {
            HarnessKind::Claude
        }
        fn capabilities(&self) -> AdapterCapabilities {
            AdapterCapabilities {
                supports_cli: true,
                ..Default::default()
            }
        }
        async fn is_online(&self, _peer: &PeerProfile) -> bool {
            true
        }
        async fn list_sessions(
            &self,
            _peer: &PeerProfile,
            _filter: &SessionFilter,
        ) -> flock_core::Result<Vec<SessionRef>> {
            Ok(vec![])
        }
        async fn resolve_auto_session(
            &self,
            _peer: &PeerProfile,
            _ctx: &AdapterRoutingContext,
        ) -> flock_core::Result<Option<String>> {
            Ok(None)
        }
        async fn refresh_session_states(
            &self,
            _peer: &PeerProfile,
            _session_ids: &[String],
        ) -> flock_core::Result<Vec<SessionRef>> {
            Ok(vec![])
        }
        async fn is_session_idle(&self, _peer: &PeerProfile, _session_key: &str) -> flock_core::Result<bool> {
            Ok(true)
        }
        async fn dispatch(
            &self,
            req: AdapterDispatchRequest,
        ) -> flock_core::Result<AdapterDispatchOutcome> {
            let turn = self.turn_count.fetch_add(1, Ordering::SeqCst) + 1;
            self.dispatches.lock().unwrap().push(req.clone());

            let http = reqwest::Client::new();
            let task_id = req
                .session_key
                .strip_prefix("__new__:")
                .and_then(|rest| rest.split(':').nth(1))
                .filter(|s| !s.is_empty())
                .map(str::to_string);

            let resolved_task_id = if let Some(tid) = task_id {
                tid
            } else {
                // Turn 2 (`Existing` session): read task_id from inbound prompt marker or store lookup via report header
                req.messages
                    .iter()
                    .find_map(|m| {
                        m.content
                            .split("gtask-")
                            .nth(1)
                            .and_then(|s| s.split(|c: char| !c.is_ascii_alphanumeric() && c != '-').next())
                            .map(|id| format!("gtask-{id}"))
                    })
                    .unwrap_or_else(|| "gtask-missing".to_string())
            };

            if turn == 1 {
                let resp = http
                    .post(format!(
                        "{}/api/v1/goals/tasks/{}/report",
                        self.base_url, resolved_task_id
                    ))
                    .bearer_auth(&self.peer_token)
                    .header("x-flock-peer", "claude")
                    .json(&GoalTaskReportRequest {
                        handoff: None,
                        status: GoalTaskStatus::NeedsInput,
                        from_peer: Some("claude".into()),
                        session_id: Some("claude-cli-sess-1".into()),
                        summary: None,
                        question: Some("Confirm CLI option?".into()),
                    })
                    .send()
                    .await
                    .unwrap();
                assert_eq!(resp.status().as_u16(), 200, "{}", resp.text().await.unwrap());
            } else {
                let resp = http
                    .post(format!(
                        "{}/api/v1/goals/tasks/{}/report",
                        self.base_url, resolved_task_id
                    ))
                    .bearer_auth(&self.peer_token)
                    .header("x-flock-peer", "claude")
                    .json(&GoalTaskReportRequest {
                        handoff: None,
                        status: GoalTaskStatus::Done,
                        from_peer: Some("claude".into()),
                        session_id: Some("claude-cli-sess-1".into()),
                        summary: Some("CLI resumed and finished".into()),
                        question: None,
                    })
                    .send()
                    .await
                    .unwrap();
                assert_eq!(resp.status().as_u16(), 200, "{}", resp.text().await.unwrap());
            }

            Ok(AdapterDispatchOutcome {
                actual_session_id: "claude-cli-sess-1".to_string(),
                channel: "cli".to_string(),
                delivered: true,
                defer_reason: None,
                direct_reply: Some(if turn == 1 {
                    "Asked question".to_string()
                } else {
                    "CLI resumed and finished".to_string()
                }),
                token_usage: None,
            })
        }
    }

    let node_mac = start_federated_node("mac-cli-goal", None).await;
    let win_dir = tempfile::tempdir().unwrap();
    let win_store = FlockStore::open(win_dir.path()).unwrap();
    let win_peer_token = "peer-token-win-cli-goal".to_string();
    let win_admin_token = "admin-token-win-cli-goal".to_string();
    let mut win_state = HubState::with_tokens(
        win_store,
        Some(win_peer_token.clone()),
        Some(win_admin_token.clone()),
    );
    let win_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let win_addr = win_listener.local_addr().unwrap();
    let win_base_url = format!("http://127.0.0.1:{}", win_addr.port());

    let dispatches = Arc::new(StdMutex::new(Vec::new()));
    let turn_count = Arc::new(AtomicUsize::new(0));
    Arc::get_mut(&mut win_state)
        .expect("win_state should be uniquely owned before serve")
        .runtime_adapters
        .insert(
            HarnessKind::Claude,
            Arc::new(MockCliGoalAdapter {
                base_url: win_base_url.clone(),
                peer_token: win_peer_token.clone(),
                dispatches: Arc::clone(&dispatches),
                turn_count: Arc::clone(&turn_count),
            }),
        );

    let win_state_bg = Arc::clone(&win_state);
    let win_srv = tokio::spawn(async move {
        let _ = serve(win_listener, win_state_bg).await;
    });
    assert!(wait_until(Duration::from_secs(5), || async {
        win_state.federation.local_port() == win_addr.port()
    })
    .await);

    let http = reqwest::Client::new();
    enable_federation(
        &http,
        &node_mac,
        FederationListenMode::LoopbackOnly,
        false,
        Some(&node_mac.base_url),
        vec![],
        false,
        false,
    )
    .await;
    http.put(format!("{win_base_url}/api/v1/federation/config"))
        .bearer_auth(&win_admin_token)
        .json(&json!({
            "enabled": true,
            "listen_mode": "loopback_only",
            "allow_any_proxy_host": false,
            "public_url": win_base_url,
            "allowed_hosts": [],
            "udp_discovery_enabled": false,
            "allow_remote_verify_cmd": false
        }))
        .send()
        .await
        .unwrap();

    let mac_node_id = node_mac.state.federation.config_snapshot().await.node_id;
    let tok_res: Value = http
        .post(format!("{win_base_url}/api/v1/federation/tokens"))
        .bearer_auth(&win_admin_token)
        .json(&json!({ "label": "mac-cli", "remote_node_id": mac_node_id, "preset": "full" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let win_token = tok_res["token"].as_str().unwrap().to_string();

    http.post(format!("{}/api/v1/federation/hubs", node_mac.base_url))
        .bearer_auth(&node_mac.admin_token)
        .json(&json!({
            "display_name": "WinCliGoal",
            "url": win_base_url,
            "auth_token": win_token,
            "peer_prefix": "win",
            "auto_sync_peers": true
        }))
        .send()
        .await
        .unwrap();

    let synced = wait_until(Duration::from_secs(5), || async {
        let peers: Vec<Value> = http
            .get(format!("{}/api/v1/peers", node_mac.base_url))
            .bearer_auth(&node_mac.admin_token)
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        peers.iter().any(|p| p["id"] == "win:claude" && p["online"] == true)
    })
    .await;
    assert!(synced);

    let mac_ws = node_mac._dir.path().to_string_lossy().to_string();
    let win_ws_dir = win_dir.path().join("cli_repo");
    std::fs::create_dir_all(&win_ws_dir).unwrap();
    let win_ws = win_ws_dir.to_string_lossy().to_string();

    let goal_res: Value = http
        .post(format!("{}/api/v1/goals", node_mac.base_url))
        .bearer_auth(&node_mac.admin_token)
        .json(&CreateGoalRequest {
            title: "CLI needs_input goal".into(),
            description: "Ensure CLI worker turn exit does not delete needs_input inbound task"
                .into(),
            acceptance: None,
            workspace_path: mac_ws,
            from_peer: Some("human".into()),
            from_session: None,
            callback_mode: Default::default(),
            lease_timeout_secs: Some(300),
            parent_goal_id: None,
            parent_task_id: None,
            tasks: vec![GoalTaskInput {
                loop_config: None,
                key: "cli_ask".into(),
                title: "Ask and resume".into(),
                instruction: "Ask once via needs_input then complete after answer".into(),
                assignee_peer: "win:claude".into(),
                blocked_by: vec![],
                workspace_path: Some(win_ws),
                lock_key: None,
                verify_cmd: None,
                model: None,
                projection: None,
            }],
        })
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let goal_id = goal_res["goal"]["id"].as_str().unwrap().to_string();
    let task_id = goal_res["tasks"][0]["id"].as_str().unwrap().to_string();

    let mac_sees_needs_input = wait_until(Duration::from_secs(5), || async {
        let g: Value = http
            .get(format!("{}/api/v1/goals/{}", node_mac.base_url, goal_id))
            .bearer_auth(&node_mac.admin_token)
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        g["tasks"][0]["status"] == "needs_input"
            && g["tasks"][0]["question"] == "Confirm CLI option?"
    })
    .await;
    assert!(
        mac_sees_needs_input,
        "Mac Goal should remain in needs_input after CLI turn 1 exits"
    );

    // Give spawn_inbound_goal_worker a moment to finish handling CLI exit and confirm inbound task still exists.
    tokio::time::sleep(Duration::from_millis(100)).await;
    let inbound_preserved = win_state
        .store
        .get_federation_inbound_task(&task_id)
        .unwrap();
    assert!(
        inbound_preserved.as_ref().is_some_and(|t| t.awaiting_input),
        "Win inbound task must survive CLI turn exit with awaiting_input=true"
    );

    // Answering from origin must succeed (no 404 unknown inbound goal task) and resume on CLI turn 2.
    let ans_resp = http
        .post(format!(
            "{}/api/v1/goals/{}/control",
            node_mac.base_url, goal_id
        ))
        .bearer_auth(&node_mac.admin_token)
        .json(&GoalControlRequest {
            action: "answer".into(),
            task_id: Some(task_id.clone()),
            text: Some(format!("Approved for {task_id}")),
            from_peer: Some("human".into()),
        })
        .send()
        .await
        .unwrap();
    assert_eq!(ans_resp.status().as_u16(), 200);

    let done_on_mac = wait_until(Duration::from_secs(5), || async {
        let g: Value = http
            .get(format!("{}/api/v1/goals/{}", node_mac.base_url, goal_id))
            .bearer_auth(&node_mac.admin_token)
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        g["goal"]["status"] == "completed" && g["tasks"][0]["status"] == "done"
    })
    .await;
    assert!(done_on_mac, "Mac Goal should finish done after CLI resume");
    finish_goal_worker(&win_state, win_srv, &[&task_id]).await;
    assert_eq!(dispatches.lock().unwrap().len(), 2);
    assert!(
        win_state
            .store
            .get_federation_inbound_task(&task_id)
            .unwrap()
            .is_none(),
        "Win inbound task should be cleaned up once done"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn federated_reply_infers_missing_from_session_for_peer_reply_and_local_store() {
    let node_mac = start_federated_node("mac-fsess", None).await;
    let node_win = start_federated_node("win-fsess", None).await;
    let http = reqwest::Client::new();

    enable_federation(
        &http,
        &node_mac,
        FederationListenMode::LoopbackOnly,
        false,
        Some(&node_mac.base_url),
        vec![],
        false,
        false,
    )
    .await;
    enable_federation(
        &http,
        &node_win,
        FederationListenMode::LoopbackOnly,
        false,
        Some(&node_win.base_url),
        vec![],
        false,
        false,
    )
    .await;

    let mac_node_id = node_mac.state.federation.config_snapshot().await.node_id;
    let tok_res: Value = http
        .post(format!("{}/api/v1/federation/tokens", node_win.base_url))
        .bearer_auth(&node_win.admin_token)
        .json(&json!({ "label": "mac-fsess", "remote_node_id": mac_node_id, "preset": "full" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let win_token = tok_res["token"].as_str().unwrap().to_string();

    let (_win_ws_tx, win_injected) = connect_mock_adapter_with_sessions(
        &format!("ws://127.0.0.1:{}", node_win.addr.port()),
        &node_win.peer_token,
        "dsh",
        vec![SessionRef {
            peer_id: "dsh".into(),
            session_id: "win-reply-sess-77".into(),
            title: Some("Win Reply Session".into()),
            workspace_path: Some("C:\\work\\reply".into()),
            run_state: RunState::Idle,
            updated_at: now_unix_secs(),
            summary: None,
        
            stalled: false,
            busy_since: None,
        }],
    )
    .await;

    http.post(format!("{}/api/v1/federation/hubs", node_mac.base_url))
        .bearer_auth(&node_mac.admin_token)
        .json(&json!({
            "display_name": "WinFSess",
            "url": node_win.base_url,
            "auth_token": win_token,
            "peer_prefix": "win",
            "auto_sync_peers": true
        }))
        .send()
        .await
        .unwrap();

    let synced = wait_until(Duration::from_secs(5), || async {
        let peers: Vec<Value> = http
            .get(format!("{}/api/v1/peers", node_mac.base_url))
            .bearer_auth(&node_mac.admin_token)
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        peers.iter().any(|p| p["id"] == "win:dsh" && p["online"] == true)
    })
    .await;
    assert!(synced);

    // Send message from Mac to Win with an explicit session ID
    let send_resp: SendMessageResponse = http
        .post(format!("{}/api/v1/messages", node_mac.base_url))
        .bearer_auth(&node_mac.admin_token)
        .json(&SendMessageRequest {
            from_peer: Some("human".into()),
            from_session: None,
            room_id: None,
            room_title: Some("Infer CLI Session Test".into()),
            targets: vec![TargetRoute {
                model: None,
                peer_id: "win:dsh".into(),
                session_strategy: SessionStrategy::Existing {
                    session_id: "win-reply-sess-77".into(),
                
                    fallback_to_new: false,
                },
            }],
            content: "Please reply without from_session".into(),
            reply_to: None,
            attachments: None,
        })
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();

    let win_got_prompt = wait_until(Duration::from_secs(5), || async {
        !win_injected.lock().unwrap().is_empty()
    })
    .await;
    assert!(win_got_prompt);
    let win_room_id = win_injected.lock().unwrap()[0].1["room_id"]
        .as_str()
        .unwrap()
        .to_string();

    // Wait briefly for Win delivery status to persist as Delivered/Dispatched
    let delivery_persisted = wait_until(Duration::from_secs(3), || async {
        node_win
            .state
            .store
            .list_deliveries(None, 20)
            .unwrap_or_default()
            .iter()
            .any(|d| {
                d.room_id == win_room_id
                    && d.target_peer == "dsh"
                    && d.target_session.as_deref() == Some("win-reply-sess-77")
            })
    })
    .await;
    assert!(delivery_persisted);

    // Win worker sends reply WITHOUT `from_session` (just like headless CLI `flock_send`)
    let reply_resp: SendMessageResponse = http
        .post(format!("{}/api/v1/messages", node_win.base_url))
        .bearer_auth(&node_win.peer_token)
        .header("x-flock-peer", "dsh")
        .json(&SendMessageRequest {
            from_peer: Some("dsh".into()),
            from_session: None,
            room_id: Some(win_room_id.clone()),
            room_title: None,
            targets: vec![TargetRoute {
                peer_id: "human".into(),
                session_strategy: SessionStrategy::Auto,
                model: None,
            }],
            content: "Reply from CLI without explicit from_session".into(),
            reply_to: None,
            attachments: None,
        })
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();

    // 1. Local stored message on Win must have inferred `from_session`
    let win_msgs = node_win
        .state
        .store
        .list_room_messages(&win_room_id, 20)
        .unwrap();
    let win_reply_msg = win_msgs
        .iter()
        .find(|m| m.id == reply_resp.message_id)
        .expect("win stored reply message");
    assert_eq!(
        win_reply_msg.from_session.as_deref(),
        Some("win-reply-sess-77"),
        "Win local message must infer from_session from room deliveries"
    );

    // 2. Origin mirrored PeerReply on Mac must also carry `from_session`
    let mac_got_session = wait_until(Duration::from_secs(5), || async {
        node_mac
            .state
            .store
            .list_room_messages(&send_resp.room_id, 20)
            .unwrap()
            .iter()
            .any(|m| {
                m.from_peer == "win:dsh"
                    && m.content.contains("Reply from CLI without explicit from_session")
                    && m.from_session.as_deref() == Some("win-reply-sess-77")
            })
    })
    .await;
    assert!(
        mac_got_session,
        "Mac mirrored PeerReply message must preserve inferred from_session"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn push_event_rpc_acks_when_outbound_disabled_and_remote_rpc_error_not_replayed() {
    use axum::{
        extract::{ws::WebSocketUpgrade, State},
        http::StatusCode,
        response::IntoResponse,
        routing::{any, post},
        Json, Router,
    };
    use flock_core::{FederationFrame, FederationPushEvent};
    use std::sync::atomic::{AtomicUsize, Ordering};

    // Part A: Outbound-only node (`federation.enabled = false`) receives ACKed `push_event` RPC
    let node_public = start_federated_node("pub-ack", None).await;
    let node_nat = start_federated_node("nat-ack", None).await;
    let http = reqwest::Client::new();

    enable_federation(
        &http,
        &node_public,
        FederationListenMode::LoopbackOnly,
        false,
        Some(&node_public.base_url),
        vec![],
        false,
        false,
    )
    .await;
    // Note: `node_nat` deliberately keeps `enabled: false` (NAT outbound-only client).

    let nat_node_id = node_nat.state.federation.config_snapshot().await.node_id;
    let tok_res: Value = http
        .post(format!("{}/api/v1/federation/tokens", node_public.base_url))
        .bearer_auth(&node_public.admin_token)
        .json(&json!({ "label": "nat-ack", "remote_node_id": nat_node_id, "preset": "full" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let pub_token = tok_res["token"].as_str().unwrap().to_string();

    http.post(format!("{}/api/v1/federation/hubs", node_nat.base_url))
        .bearer_auth(&node_nat.admin_token)
        .json(&json!({
            "display_name": "PubAck",
            "url": node_public.base_url,
            "auth_token": pub_token,
            "peer_prefix": "pub",
            "auto_sync_peers": true
        }))
        .send()
        .await
        .unwrap();

    let nat_node_id = node_nat.state.federation.config_snapshot().await.node_id;
    let synced = wait_until(Duration::from_secs(5), || async {
        let peers: Vec<Value> = http
            .get(format!("{}/api/v1/peers", node_nat.base_url))
            .bearer_auth(&node_nat.admin_token)
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        peers.iter().any(|p| p["id"] == "pub:claude")
    })
    .await;
    assert!(synced);
    let ws_ready = wait_until(Duration::from_secs(5), || async {
        node_public
            .state
            .federation
            .get_active_conn_for_node(&nat_node_id, &node_public.state)
            .await
            .is_some()
    })
    .await;
    assert!(ws_ready, "NAT outbound WS + Hello should register on node_public");

    let room = node_nat
        .state
        .store
        .ensure_room(Some("room-nat-ack"), Some("NAT Push ACK"))
        .unwrap();
    node_nat.state.store.set_room_members(&room.id, &["pub:claude".into()]).unwrap();
    node_public
        .state
        .federation
        .push_event_to_node(
            &node_public.state,
            &nat_node_id,
            None,
            None,
            FederationPushEvent::PeerReply {
                origin_room_id: room.id.clone(),
                remote_room_id: "remote-room-ack".into(),
                remote_peer_id: "claude".into(),
                content: "ACKed critical reply while inbound federation disabled".into(),
                from_session: Some("pub-claude-1".into()),
                reply_to: None,
                attachments: vec![],
                message: None,
            },
        )
        .await
        .expect("push_event RPC should succeed and be ACKed even when inbound federation is disabled");

    let msgs = node_nat
        .state
        .store
        .list_room_messages(&room.id, 10)
        .unwrap();
    assert!(
        msgs.iter()
            .any(|m| m.content.contains("ACKed critical reply while inbound federation disabled")),
        "expected PeerReply to be persisted on outbound-only NAT node"
    );

    // Part B: `rpc_to_hub` must NOT replay an explicit `WsRpcError::Remote` over HTTP fallback
    let http_answer_hits = Arc::new(AtomicUsize::new(0));
    let http_hits_clone = Arc::clone(&http_answer_hits);

    async fn mock_ws_handler(ws: WebSocketUpgrade) -> impl IntoResponse {
        ws.on_upgrade(|mut socket| async move {
            use axum::extract::ws::Message as AxumWsMsg;
            if let Some(Ok(AxumWsMsg::Text(txt))) = socket.recv().await
                && let Ok(FederationFrame::Hello { node_id, .. }) = serde_json::from_str(&txt)
            {
                let ack = FederationFrame::Hello {
                    node_id: format!("mock-remote-for-{node_id}"),
                    display_name: "MockRemote".into(),
                    os: "windows".into(),
                    version: env!("CARGO_PKG_VERSION").into(),
                    callback_url: None,
                    local_peers: vec![],
                };
                let _ = socket
                    .send(AxumWsMsg::Text(serde_json::to_string(&ack).unwrap().into()))
                    .await;
            }
            while let Some(Ok(msg)) = socket.recv().await {
                if let AxumWsMsg::Text(txt) = msg
                    && let Ok(FederationFrame::RpcRequest { rpc_id, method, .. }) =
                        serde_json::from_str(&txt)
                {
                    let resp = if method == "goal_answer" {
                        FederationFrame::RpcResponse {
                            rpc_id,
                            ok: false,
                            result: None,
                            error: Some("not found: explicit remote 404".into()),
                        }
                    } else {
                        FederationFrame::RpcResponse {
                            rpc_id,
                            ok: true,
                            result: Some(json!({"ok": true})),
                            error: None,
                        }
                    };
                    let _ = socket
                        .send(AxumWsMsg::Text(serde_json::to_string(&resp).unwrap().into()))
                        .await;
                }
            }
        })
    }

    async fn mock_http_answer(State(hits): State<Arc<AtomicUsize>>) -> impl IntoResponse {
        hits.fetch_add(1, Ordering::SeqCst);
        (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({ "error": "should not fall back to HTTP" })))
    }

    let app = Router::new()
        .route("/ws/federation", any(mock_ws_handler))
        .route("/api/v1/federation/goals/answer", post(mock_http_answer))
        .with_state(http_hits_clone);
    let mock_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let mock_addr = mock_listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(mock_listener, app).await;
    });

    let add_mock: Value = http
        .post(format!("{}/api/v1/federation/hubs", node_nat.base_url))
        .bearer_auth(&node_nat.admin_token)
        .json(&json!({
            "display_name": "MockHub",
            "url": format!("http://127.0.0.1:{}", mock_addr.port()),
            "auth_token": "flk_fed_mocktoken",
            "peer_prefix": "mock",
            "auto_sync_peers": false
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let mock_hub_id = add_mock["id"].as_str().unwrap().to_string();

    let ws_ready = wait_until(Duration::from_secs(5), || async {
        let st: Value = http
            .get(format!("{}/api/v1/federation/status", node_nat.base_url))
            .bearer_auth(&node_nat.admin_token)
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        st["hubs"]
            .as_array()
            .is_some_and(|arr| arr.iter().any(|h| h["id"] == mock_hub_id && h["online"] == true))
    })
    .await;
    assert!(ws_ready);

    let remote_peer = flock_core::PeerProfile {
        id: "mock:claude".into(),
        display_name: "Mock Claude".into(),
        aliases: vec![],
        harness_kind: flock_core::HarnessKind::Remote,
        capabilities: vec![],
        description: String::new(),
        endpoint: flock_core::PeerEndpoint::Remote {
            url: format!("http://127.0.0.1:{}", mock_addr.port()),
            auth_ref: None,
            remote_hub_id: Some(mock_hub_id),
            remote_peer_id: Some("claude".into()),
            remote_harness_kind: Some(flock_core::HarnessKind::Claude),
        },
        permissions: Default::default(),
    };
    let err = node_nat
        .state
        .federation
        .answer_remote_goal_task(
            &node_nat.state,
            &remote_peer,
            "gtask-explicit-remote-err",
            "hi",
            None,
            None,
        )
        .await
        .unwrap_err();
    assert!(
        err.to_string().contains("explicit remote 404"),
        "unexpected error: {err}"
    );
    assert_eq!(
        http_answer_hits.load(Ordering::SeqCst),
        0,
        "rpc_to_hub must NOT fall back to HTTP after explicit remote RPC failure"
    );
}


#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn tailscale_magicdns_host_allowed_on_federation_routes_and_blocked_on_local_routes() {
    use tokio_tungstenite::tungstenite::client::IntoClientRequest;

    let node = start_federated_node("ts-host", None).await;
    let http = reqwest::Client::new();

    // 1. In LoopbackOnly mode without external_url/allowed_hosts, *.ts.net must be rejected (403)
    enable_federation(
        &http,
        &node,
        FederationListenMode::LoopbackOnly,
        false,
        None,
        vec![],
        false,
        false,
    )
    .await;

    let tok_resp: Value = http
        .post(format!("{}/api/v1/federation/tokens", node.base_url))
        .bearer_auth(&node.admin_token)
        .json(&json!({ "label": "ts-peer", "preset": "full" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let fed_token = tok_resp["token"].as_str().unwrap().to_string();

    let loopback_deny = http
        .get(format!("{}/api/v1/federation/info", node.base_url))
        .header("Host", "desktop-qkg023t.tail1edcfb.ts.net:47200")
        .bearer_auth(&fed_token)
        .send()
        .await
        .unwrap();
    assert_eq!(loopback_deny.status().as_u16(), 403);

    // 2. Switch to LanAllInterfaces (no external_url / allowed_hosts / allow_any_tunnel_host)
    enable_federation(
        &http,
        &node,
        FederationListenMode::LanAllInterfaces,
        false,
        None,
        vec![],
        false,
        false,
    )
    .await;

    for ts_host in [
        "desktop-qkg023t.tail1edcfb.ts.net:47200",
        "node.tailnet.ts.net",
    ] {
        let r_health = http
            .get(format!("{}/healthz", node.base_url))
            .header("Host", ts_host)
            .send()
            .await
            .unwrap();
        assert_eq!(r_health.status().as_u16(), 200, "GET /healthz for {ts_host}");

        let r_info = http
            .get(format!("{}/api/v1/federation/info", node.base_url))
            .header("Host", ts_host)
            .bearer_auth(&fed_token)
            .send()
            .await
            .unwrap();
        assert_eq!(
            r_info.status().as_u16(),
            200,
            "GET /api/v1/federation/info for {ts_host}"
        );

        let r_sg = http
            .post(format!("{}/api/v1/federation/sessiongraph/query", node.base_url))
            .header("Host", ts_host)
            .bearer_auth(&fed_token)
            .json(&json!({ "operation": "status" }))
            .send()
            .await
            .unwrap();
        assert_eq!(
            r_sg.status().as_u16(),
            200,
            "POST /api/v1/federation/sessiongraph/query for {ts_host}"
        );

        // Unauthenticated federation route must still return 401
        let r_unauth = http
            .get(format!("{}/api/v1/federation/info", node.base_url))
            .header("Host", ts_host)
            .send()
            .await
            .unwrap();
        assert_eq!(r_unauth.status().as_u16(), 401);
    }

    // WS upgrade on /ws/federation with Tailscale Host header succeeds
    let ws_url = format!("ws://127.0.0.1:{}/ws/federation", node.addr.port());
    let mut ws_req = ws_url.into_client_request().unwrap();
    ws_req.headers_mut().insert(
        "Host",
        "desktop-qkg023t.tail1edcfb.ts.net:47200".parse().unwrap(),
    );
    ws_req
        .headers_mut()
        .insert("Authorization", format!("Bearer {fed_token}").parse().unwrap());
    let (mut ws_stream, ws_resp) = connect_async(ws_req).await.expect("WS /ws/federation should accept *.ts.net Host");
    assert_eq!(ws_resp.status().as_u16(), 101);
    let _ = ws_stream.close(None).await;

    // 3. Malformed / spoofed suffixes must be rejected (403)
    for bad_host in [
        "ts.net",
        ".ts.net",
        "evil..ts.net",
        "evil.ts.net.attacker.com",
    ] {
        let r = http
            .get(format!("{}/api/v1/federation/info", node.base_url))
            .header("Host", bad_host)
            .bearer_auth(&fed_token)
            .send()
            .await
            .unwrap();
        assert_eq!(
            r.status().as_u16(),
            403,
            "malformed Host '{bad_host}' must be rejected"
        );
    }

    // 4. Security invariants: local admin/MCP/UI routes stay 403 and cross-origin stays 403
    let _insecure_guard = ScopedEnvVar::set("FLOCK_ALLOW_INSECURE_LOCAL", "1");
    let ts_host = "desktop-qkg023t.tail1edcfb.ts.net:47200";
    for path in ["/api/v1/peers", "/api/v1/federation/config", "/ws/ui"] {
        for tok in [None, Some(&node.admin_token), Some(&node.peer_token)] {
            let mut req = http
                .get(format!("{}{}", node.base_url, path))
                .header("Host", ts_host);
            if let Some(t) = tok {
                req = req.bearer_auth(t);
            }
            let r = req.send().await.unwrap();
            assert_eq!(
                r.status().as_u16(),
                403,
                "non-loopback Host must remain 403 on GET {path}"
            );
        }
    }
    let r_mcp = http
        .post(format!("{}/mcp", node.base_url))
        .header("Host", ts_host)
        .bearer_auth(&node.peer_token)
        .json(&json!({ "jsonrpc": "2.0", "id": 1, "method": "initialize" }))
        .send()
        .await
        .unwrap();
    assert_eq!(r_mcp.status().as_u16(), 403);

    let r_cross_origin = http
        .get(format!("{}/api/v1/federation/info", node.base_url))
        .header("Host", ts_host)
        .header("Origin", "http://desktop-qkg023t.tail1edcfb.ts.net:47200")
        .bearer_auth(&fed_token)
        .send()
        .await
        .unwrap();
    assert_eq!(r_cross_origin.status().as_u16(), 403);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn federated_sessiongraph_ws_timeout_not_masked_by_http_fallback_and_succeeds_over_inbound_ws() {
    use axum::{
        extract::{ws::WebSocketUpgrade, State},
        http::StatusCode,
        response::IntoResponse,
        routing::{any, post},
        Json, Router,
    };
    use flock_core::FederationFrame;
    use flock_sessiongraph::{SessionGraphError, SessionGraphQuery};
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    #[derive(Clone)]
    struct MockSgState {
        http_hits: Arc<AtomicUsize>,
        drop_on_rpc: Arc<AtomicBool>,
        http_ok_on_fallback: Arc<AtomicBool>,
    }

    async fn mock_ws(
        State(st): State<MockSgState>,
        ws: WebSocketUpgrade,
    ) -> impl IntoResponse {
        ws.on_upgrade(move |mut socket| async move {
            use axum::extract::ws::Message as AxumWsMsg;
            if let Some(Ok(AxumWsMsg::Text(txt))) = socket.recv().await
                && let Ok(FederationFrame::Hello { .. }) = serde_json::from_str(&txt)
            {
                let ack = FederationFrame::Hello {
                    node_id: "mock-win-sg".into(),
                    display_name: "MockWin".into(),
                    os: "windows".into(),
                    version: env!("CARGO_PKG_VERSION").into(),
                    callback_url: None,
                    local_peers: vec![],
                };
                let _ = socket
                    .send(AxumWsMsg::Text(serde_json::to_string(&ack).unwrap().into()))
                    .await;
            }
            while let Some(Ok(msg)) = socket.recv().await {
                if let AxumWsMsg::Text(txt) = msg
                    && let Ok(FederationFrame::RpcRequest { rpc_id, method, params }) =
                        serde_json::from_str(&txt)
                {
                    if st.drop_on_rpc.load(Ordering::SeqCst) && method == "sessiongraph_query" {
                        let _ = socket.close().await;
                        break;
                    }
                    let resp = if method == "sessiongraph_query" {
                        let op = params
                            .get("operation")
                            .and_then(Value::as_str)
                            .unwrap_or("search");
                        let sess = params.get("sessionId").and_then(Value::as_str);
                        if op == "search" {
                            // Exceeds old 6s timeout, succeeds within new 15s search budget
                            tokio::time::sleep(Duration::from_millis(6500)).await;
                            FederationFrame::RpcResponse {
                                rpc_id,
                                ok: true,
                                result: Some(json!({
                                    "operation": "search",
                                    "hits": [{ "sessionId": "win-s1", "score": 1.5, "time": 123 }],
                                    "total": 1,
                                    "truncated": false
                                })),
                                error: None,
                            }
                        } else if op == "recall" {
                            tokio::time::sleep(Duration::from_millis(400)).await;
                            FederationFrame::RpcResponse {
                                rpc_id,
                                ok: true,
                                result: Some(json!({ "operation": "recall" })),
                                error: None,
                            }
                        } else if op == "status" {
                            FederationFrame::RpcResponse {
                                rpc_id,
                                ok: true,
                                result: Some(json!({
                                    "operation": "status",
                                    "sessions": 143,
                                    "entries": 12410
                                })),
                                error: None,
                            }
                        } else if op == "touched" {
                            FederationFrame::RpcResponse {
                                rpc_id,
                                ok: true,
                                result: Some(json!({
                                    "operation": "touched",
                                    "files": [{
                                        "path": "crates/flock-hub/src/auth.rs",
                                        "count": 3,
                                        "lastAt": 999,
                                        "sessionIds": ["win-s1"],
                                        "tools": ["edit_file"]
                                    }],
                                    "total": 1,
                                    "truncated": false
                                })),
                                error: None,
                            }
                        } else if op == "session" && sess == Some("missing-sess") {
                            FederationFrame::RpcResponse {
                                rpc_id,
                                ok: false,
                                result: None,
                                error: Some("not found: session 'missing-sess' not found".into()),
                            }
                        } else {
                            FederationFrame::RpcResponse {
                                rpc_id,
                                ok: true,
                                result: Some(json!({ "operation": op })),
                                error: None,
                            }
                        }
                    } else {
                        FederationFrame::RpcResponse {
                            rpc_id,
                            ok: true,
                            result: Some(json!({ "ok": true })),
                            error: None,
                        }
                    };
                    let _ = socket
                        .send(AxumWsMsg::Text(serde_json::to_string(&resp).unwrap().into()))
                        .await;
                }
            }
        })
    }

    async fn mock_http_sg(State(st): State<MockSgState>) -> impl IntoResponse {
        st.http_hits.fetch_add(1, Ordering::SeqCst);
        if st.http_ok_on_fallback.load(Ordering::SeqCst) {
            (
                StatusCode::OK,
                Json(json!({ "operation": "status", "via": "http-fallback" })),
            )
        } else {
            (
                StatusCode::FORBIDDEN,
                Json(json!({ "error": "forbidden Host header" })),
            )
        }
    }

    let mock_state = MockSgState {
        http_hits: Arc::new(AtomicUsize::new(0)),
        drop_on_rpc: Arc::new(AtomicBool::new(false)),
        http_ok_on_fallback: Arc::new(AtomicBool::new(false)),
    };
    let app = Router::new()
        .route("/ws/federation", any(mock_ws))
        .route("/api/v1/federation/sessiongraph/query", post(mock_http_sg))
        .with_state(mock_state.clone());
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let mock_addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    let sg_dir = tempfile::tempdir().unwrap();
    let mac_agy_root = sg_dir.path().join("mac_agy_brain");
    let mac_logs = mac_agy_root
        .join("mac-sg-sess-1")
        .join(".system_generated")
        .join("logs");
    std::fs::create_dir_all(&mac_logs).unwrap();
    std::fs::write(
        mac_logs.join("transcript.jsonl"),
        r#"{"step_index":0,"type":"USER_INPUT","created_at":"2026-12-10T10:05:00Z","content":"local mac session"}"#,
    )
    .unwrap();

    let node_mac = start_federated_node("mac-sg", Some(("antigravity", mac_agy_root))).await;
    let http = reqwest::Client::new();
    let idx_res = http
        .post(format!("{}/api/v1/sessiongraph/query", node_mac.base_url))
        .bearer_auth(&node_mac.admin_token)
        .json(&json!({ "operation": "index", "force": true }))
        .send()
        .await
        .unwrap();
    assert!(idx_res.status().is_success());
    let add_hub: Value = http
        .post(format!("{}/api/v1/federation/hubs", node_mac.base_url))
        .bearer_auth(&node_mac.admin_token)
        .json(&json!({
            "display_name": "MockWin",
            "url": format!("http://127.0.0.1:{}", mock_addr.port()),
            "auth_token": "flk_fed_mockwin",
            "peer_prefix": "win",
            "auto_sync_peers": false
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let hub_id = add_hub["id"].as_str().unwrap().to_string();

    let ws_ready = wait_until(Duration::from_secs(5), || async {
        let hub = node_mac.state.store.get_remote_hub(&hub_id).unwrap().unwrap();
        node_mac.state.federation.get_active_conn_for_hub(&hub).await.is_some()
    })
    .await;
    assert!(ws_ready);

    // 1. status succeeds fast over WS
    let status_res = node_mac
        .state
        .federation
        .query_federated_sessiongraph(
            &node_mac.state,
            SessionGraphQuery {
                operation: Some("status".into()),
                ..Default::default()
            },
            Some("win"),
        )
        .await
        .expect("status query should succeed over WS");
    assert_eq!(status_res["sessions"], json!(143));
    assert_eq!(mock_state.http_hits.load(Ordering::SeqCst), 0);

    // 2. search delays 6.5s (> old 6s) and STILL succeeds over WS with 15s budget (0 HTTP hits)
    let search_res = node_mac
        .state
        .federation
        .query_federated_sessiongraph(
            &node_mac.state,
            SessionGraphQuery {
                operation: Some("search".into()),
                query: Some("v0.2.11".into()),
                ..Default::default()
            },
            Some("win"),
        )
        .await
        .expect("search query taking 6.5s should succeed over WS within 15s budget");
    assert_eq!(search_res["total"], json!(1));
    assert_eq!(
        mock_state.http_hits.load(Ordering::SeqCst),
        0,
        "search must succeed over WS without falling back to HTTP"
    );

    // 3. touched without session_id fans out across nodes and merges `files`
    let touched_res = node_mac
        .state
        .federation
        .query_federated_sessiongraph(
            &node_mac.state,
            SessionGraphQuery {
                operation: Some("touched".into()),
                ..Default::default()
            },
            None,
        )
        .await
        .expect("touched fan-out without session_id should succeed");
    assert!(
        touched_res["files"]
            .as_array()
            .is_some_and(|arr| arr.iter().any(|f| f["path"] == "crates/flock-hub/src/auth.rs")),
        "expected touched fan-out to merge remote files: {touched_res:?}"
    );
    assert_eq!(mock_state.http_hits.load(Ordering::SeqCst), 0);

    // 4. NotFound from remote WS RPC is preserved as SessionGraphError::NotFound
    let nf_err = node_mac
        .state
        .federation
        .query_federated_sessiongraph(
            &node_mac.state,
            SessionGraphQuery {
                operation: Some("session".into()),
                session_id: Some("missing-sess".into()),
                ..Default::default()
            },
            Some("win"),
        )
        .await
        .unwrap_err();
    assert!(
        matches!(nf_err, SessionGraphError::NotFound(_)),
        "expected SessionGraphError::NotFound, got: {nf_err:?}"
    );
    assert_eq!(mock_state.http_hits.load(Ordering::SeqCst), 0);

    // 5. A slow read also tries HTTP at half-time. Preserve both the
    // HTTP permission failure and WS timeout under the shared deadline.
    let hub = node_mac.state.store.get_remote_hub(&hub_id).unwrap().unwrap();
    let timeout_err = node_mac
        .state
        .federation
        .rpc_to_hub(
            &node_mac.state,
            &hub,
            "sessiongraph_query",
            "/api/v1/federation/sessiongraph/query",
            &json!({ "operation": "recall" }),
            Duration::from_millis(100),
        )
        .await
        .unwrap_err();
    assert!(
        matches!(&timeout_err, flock_core::FlockError::PermissionDenied(msg)
            if msg.contains("403") && msg.contains("WS RPC failed: timeout")),
        "expected HTTP permission error with WS timeout, got: {timeout_err}"
    );
    assert_eq!(
        mock_state.http_hits.load(Ordering::SeqCst),
        1,
        "the read must start only one HTTP fallback"
    );
    tokio::time::sleep(Duration::from_millis(450)).await;

    // 6. WS disconnect classifies as Transport (`fail_all_pending`) and cleanly falls back to HTTP
    mock_state.drop_on_rpc.store(true, Ordering::SeqCst);
    mock_state.http_ok_on_fallback.store(true, Ordering::SeqCst);
    let fb_val = node_mac
        .state
        .federation
        .rpc_to_hub(
            &node_mac.state,
            &hub,
            "sessiongraph_query",
            "/api/v1/federation/sessiongraph/query",
            &json!({ "operation": "status" }),
            Duration::from_secs(3),
        )
        .await
        .expect("WS disconnect must classify as Transport and fall back to HTTP");
    assert_eq!(fb_val["via"], json!("http-fallback"));
    assert_eq!(mock_state.http_hits.load(Ordering::SeqCst), 2);

    // 7. get_active_conn_for_hub falls back to hub_runtime.remote_node_id when hub.remote_node_id is None
    let node_srv = start_federated_node("srv-rt-lookup", None).await;
    let node_cli = start_federated_node("cli-rt-lookup", None).await;
    enable_federation(
        &http,
        &node_srv,
        FederationListenMode::LoopbackOnly,
        false,
        None,
        vec![],
        false,
        false,
    )
    .await;
    let cli_node_id = node_cli.state.federation.config_snapshot().await.node_id;
    let srv_tok: Value = http
        .post(format!("{}/api/v1/federation/tokens", node_srv.base_url))
        .bearer_auth(&node_srv.admin_token)
        .json(&json!({ "label": "cli", "remote_node_id": cli_node_id, "preset": "full" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let srv_secret = srv_tok["token"].as_str().unwrap().to_string();
    http.post(format!("{}/api/v1/federation/hubs", node_cli.base_url))
        .bearer_auth(&node_cli.admin_token)
        .json(&json!({
            "display_name": "Srv",
            "url": node_srv.base_url,
            "auth_token": srv_secret,
            "peer_prefix": "srv",
            "auto_sync_peers": false
        }))
        .send()
        .await
        .unwrap();
    let cli_node_id = node_cli.state.federation.config_snapshot().await.node_id;
    let in_ready = wait_until(Duration::from_secs(5), || async {
        node_srv
            .state
            .federation
            .get_active_conn_for_node(&cli_node_id, &node_srv.state)
            .await
            .is_some()
    })
    .await;
    assert!(in_ready);
    let hub_no_nid = flock_core::RemoteHubRecord {
        id: "hub-no-nid".into(),
        remote_node_id: None,
        display_name: "Cli".into(),
        os: None,
        url: "http://127.0.0.1:9".into(),
        fallback_urls: vec![],
        auth_token: "flk_fed_unused".into(),
        peer_prefix: "cli".into(),
        mode: flock_core::RemoteHubMode::Manual,
        enabled: true,
        auto_sync_peers: false,
        exposed_remote_peers: None,
        last_seen_at: None,
        last_error: None,
        created_at: 0,
        updated_at: 0,
    };
    {
        let mut rt = node_srv.state.federation.hub_runtime.write().await;
        rt.insert(
            hub_no_nid.id.clone(),
            flock_hub::federation::HubRuntimeState {
                online: true,
                remote_node_id: Some(cli_node_id),
                ..Default::default()
            },
        );
    }
    assert!(
        node_srv
            .state
            .federation
            .get_active_conn_for_hub(&hub_no_nid)
            .await
            .is_some(),
        "get_active_conn_for_hub should fall back to hub_runtime.remote_node_id"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn ordered_candidate_urls_skips_synthetic_ws_inbound_and_http_fallback_skips_host_403() {
    use axum::{
        http::StatusCode,
        response::IntoResponse,
        routing::{get, post},
        Json, Router,
    };

    // Part A: probe_and_sync_hub over inbound WS stores "ws://inbound",
    // and ordered_candidate_urls must NOT emit "ws://inbound".
    let node_srv = start_federated_node("srv-cand", None).await;
    let node_nat = start_federated_node("nat-cand", None).await;
    let http = reqwest::Client::new();

    enable_federation(
        &http,
        &node_srv,
        FederationListenMode::LoopbackOnly,
        false,
        None,
        vec![],
        false,
        false,
    )
    .await;
    enable_federation(
        &http,
        &node_nat,
        FederationListenMode::LoopbackOnly,
        false,
        None,
        vec![],
        false,
        false,
    )
    .await;

    let nat_node_id = node_nat.state.federation.config_snapshot().await.node_id;
    let srv_tok: Value = http
        .post(format!("{}/api/v1/federation/tokens", node_srv.base_url))
        .bearer_auth(&node_srv.admin_token)
        .json(&json!({ "label": "nat", "remote_node_id": nat_node_id, "preset": "full" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let srv_secret = srv_tok["token"].as_str().unwrap().to_string();
    http.post(format!("{}/api/v1/federation/hubs", node_nat.base_url))
        .bearer_auth(&node_nat.admin_token)
        .json(&json!({
            "display_name": "Srv",
            "url": node_srv.base_url,
            "auth_token": srv_secret,
            "peer_prefix": "srv",
            "auto_sync_peers": false
        }))
        .send()
        .await
        .unwrap();

    let nat_node_id = node_nat.state.federation.config_snapshot().await.node_id;
    let now = flock_core::now_unix_ms();
    let nat_hub = flock_core::RemoteHubRecord {
        id: "hub-nat-inbound".into(),
        remote_node_id: Some(nat_node_id.clone()),
        display_name: "NatInbound".into(),
        os: None,
        url: "http://127.0.0.1:9".into(),
        fallback_urls: vec!["http://100.64.0.2:47200".into()],
        auth_token: "flk_fed_unused".into(),
        peer_prefix: "nat".into(),
        mode: flock_core::RemoteHubMode::Manual,
        enabled: true,
        auto_sync_peers: false,
        exposed_remote_peers: None,
        last_seen_at: None,
        last_error: None,
        created_at: now,
        updated_at: now,
    };
    node_srv.state.store.upsert_remote_hub(&nat_hub).unwrap();
    assert!(
        wait_until(Duration::from_secs(5), || async {
            node_srv
                .state
                .federation
                .get_active_conn_for_node(&nat_node_id, &node_srv.state)
                .await
                .is_some()
        })
        .await
    );

    let probe = node_srv
        .state
        .federation
        .probe_and_sync_hub(&node_srv.state, &nat_hub.id)
        .await
        .unwrap();
    assert!(probe.ok);
    assert_eq!(probe.connected_url.as_deref(), Some("ws://inbound"));
    let candidates = node_srv
        .state
        .federation
        .ordered_candidate_urls(&nat_hub)
        .await;
    assert!(
        !candidates.iter().any(|u| u.starts_with("ws://")),
        "ordered_candidate_urls must skip synthetic ws://inbound: {candidates:?}"
    );
    assert_eq!(
        candidates,
        vec![
            "http://127.0.0.1:9".to_string(),
            "http://100.64.0.2:47200".to_string()
        ]
    );

    // Part B: http_post_hub and http_get_hub continue past 403 `forbidden Host header`
    async fn bad_403() -> impl IntoResponse {
        (
            StatusCode::FORBIDDEN,
            Json(json!({ "error": "forbidden Host header" })),
        )
    }
    async fn good_200() -> impl IntoResponse {
        (StatusCode::OK, Json(json!({ "ok": true, "via": "fallback" })))
    }
    let bad_app = Router::new()
        .route("/test", post(bad_403))
        .route("/test", get(bad_403));
    let good_app = Router::new()
        .route("/test", post(good_200))
        .route("/test", get(good_200));

    let bad_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let bad_addr = bad_listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(bad_listener, bad_app).await;
    });
    let good_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let good_addr = good_listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(good_listener, good_app).await;
    });

    let fallback_hub = flock_core::RemoteHubRecord {
        id: "hub-403-fb".into(),
        remote_node_id: None,
        display_name: "Fallback403".into(),
        os: None,
        url: format!("http://127.0.0.1:{}", bad_addr.port()),
        fallback_urls: vec![format!("http://127.0.0.1:{}", good_addr.port())],
        auth_token: String::new(),
        peer_prefix: "fb".into(),
        mode: flock_core::RemoteHubMode::Manual,
        enabled: true,
        auto_sync_peers: false,
        exposed_remote_peers: None,
        last_seen_at: None,
        last_error: None,
        created_at: now,
        updated_at: now,
    };

    let post_val = node_srv
        .state
        .federation
        .http_post_hub(&http, &fallback_hub, "/test", &json!({}), Duration::from_secs(3))
        .await
        .expect("http_post_hub should advance past 403 forbidden Host header");
    assert_eq!(post_val["via"], json!("fallback"));

    let (used_base, get_val) = node_srv
        .state
        .federation
        .http_get_hub(&http, &fallback_hub, "/test", Duration::from_secs(3))
        .await
        .expect("http_get_hub should advance past 403 forbidden Host header");
    assert_eq!(get_val["via"], json!("fallback"));
    assert_eq!(used_base, format!("http://127.0.0.1:{}", good_addr.port()));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn federated_dispatch_no_double_wrap_and_origin_room_id_flock_send_mirrors_back() {
    let node_mac = start_federated_node("mac-wrap", None).await;
    let node_win = start_federated_node("win-wrap", None).await;
    let http = reqwest::Client::new();

    enable_federation(
        &http,
        &node_mac,
        FederationListenMode::LoopbackOnly,
        false,
        Some(&node_mac.base_url),
        vec![],
        false,
        false,
    )
    .await;
    enable_federation(
        &http,
        &node_win,
        FederationListenMode::LoopbackOnly,
        false,
        Some(&node_win.base_url),
        vec![],
        false,
        false,
    )
    .await;

    let (win_ws_tx, win_injected) = connect_mock_adapter_with_sessions(
        &format!("ws://127.0.0.1:{}", node_win.addr.port()),
        &node_win.peer_token,
        "dsh",
        vec![SessionRef {
            peer_id: "dsh".into(),
            session_id: "win-dsh-sess-1".into(),
            title: Some("Win DSH".into()),
            workspace_path: Some("C:\\repo".into()),
            run_state: RunState::Idle,
            summary: None,
            updated_at: now_unix_secs(),
        
            stalled: false,
            busy_since: None,
        }],
    )
    .await;

    let mac_node_id = node_mac.state.federation.config_snapshot().await.node_id;
    let win_node_id = node_win.state.federation.config_snapshot().await.node_id;
    let win_tok: Value = http
        .post(format!("{}/api/v1/federation/tokens", node_win.base_url))
        .bearer_auth(&node_win.admin_token)
        .json(&json!({ "label": "mac", "remote_node_id": mac_node_id, "preset": "full" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let win_secret = win_tok["token"].as_str().unwrap().to_string();

    let mac_tok: Value = http
        .post(format!("{}/api/v1/federation/tokens", node_mac.base_url))
        .bearer_auth(&node_mac.admin_token)
        .json(&json!({ "label": "win", "remote_node_id": win_node_id, "preset": "full" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let mac_secret = mac_tok["token"].as_str().unwrap().to_string();

    http.post(format!("{}/api/v1/federation/hubs", node_mac.base_url))
        .bearer_auth(&node_mac.admin_token)
        .json(&json!({
            "display_name": "WinHub",
            "url": node_win.base_url,
            "auth_token": win_secret,
            "peer_prefix": "win",
            "auto_sync_peers": true
        }))
        .send()
        .await
        .unwrap();
    http.post(format!("{}/api/v1/federation/hubs", node_win.base_url))
        .bearer_auth(&node_win.admin_token)
        .json(&json!({
            "display_name": "MacHub",
            "url": node_mac.base_url,
            "auth_token": mac_secret,
            "peer_prefix": "mac",
            "auto_sync_peers": true
        }))
        .send()
        .await
        .unwrap();

    assert!(
        wait_until(Duration::from_secs(5), || async {
            node_mac.state.store.get_peer("win:dsh").unwrap().is_some()
        })
        .await
    );

    // 1. Mac dispatches from `room-mac-1` to `win:dsh`
    node_mac
        .state
        .store
        .ensure_room(Some("room-mac-1"), Some("Mac Room"))
        .unwrap();
    let send_res = http
        .post(format!("{}/api/v1/messages", node_mac.base_url))
        .bearer_auth(&node_mac.admin_token)
        .json(&SendMessageRequest {
            from_peer: Some("human".into()),
            from_session: None,
            room_id: Some("room-mac-1".into()),
            room_title: Some("Mac Room".into()),
            targets: vec![TargetRoute {
                model: None,
                peer_id: "win:dsh".into(),
                session_strategy: SessionStrategy::Existing {
                    session_id: "win-dsh-sess-1".into(),
                
                    fallback_to_new: false,
                },
            }],
            content: "hello windows peer".into(),
            reply_to: None,
            attachments: None,
        })
        .send()
        .await
        .unwrap();
    assert!(send_res.status().is_success());

    assert!(
        wait_until(Duration::from_secs(5), || async {
            !win_injected.lock().unwrap().is_empty()
        })
        .await
    );

    // Windows mapped room exists and stores raw content without Mac's `[Flock message from ...]` wrapper
    let links = node_win
        .state
        .store
        .find_room_links_by_remote_room("room-mac-1")
        .unwrap();
    assert_eq!(links.len(), 1);
    let win_room_id = links[0].local_room_id.clone();
    assert_ne!(win_room_id, "room-mac-1");

    let win_msgs = node_win
        .state
        .store
        .list_room_messages(&win_room_id, 10)
        .unwrap();
    assert_eq!(win_msgs.len(), 1);
    assert_eq!(win_msgs[0].content, "hello windows peer");
    assert!(
        !win_msgs[0].content.contains("[Flock message from")
            && !win_msgs[0].content.contains("room-mac-1"),
        "remote stored message must not contain origin room wrapper: {:?}",
        win_msgs[0].content
    );

    let injected_prompt = {
        let guard = win_injected.lock().unwrap();
        guard[0].1["text"].as_str().unwrap_or("").to_string()
    };
    assert!(
        injected_prompt.contains(&win_room_id) && !injected_prompt.contains("room-mac-1"),
        "win:dsh prompt should contain Windows room ID only: {injected_prompt}"
    );

    // 2. Even if win:dsh passes origin `room-mac-1` in flock_send, it remaps to `win_room_id`,
    // creates NO orphan `room-mac-1` on Windows, and mirrors `PeerReply` back to Mac's `room-mac-1`.
    let manual_reply = http
        .post(format!("{}/api/v1/messages", node_win.base_url))
        .bearer_auth(&node_win.peer_token)
        .header("x-flock-peer", "dsh")
        .json(&SendMessageRequest {
            from_peer: Some("dsh".into()),
            from_session: Some("win-dsh-sess-1".into()),
            room_id: Some("room-mac-1".into()),
            room_title: None,
            targets: vec![TargetRoute {
                peer_id: "human".into(),
                session_strategy: SessionStrategy::Auto,
                model: None,
            }],
            content: "manual reply from win dsh".into(),
            reply_to: None,
            attachments: None,
        })
        .send()
        .await
        .unwrap();
    let status = manual_reply.status();
    let body = manual_reply.text().await.unwrap();
    assert!(status.is_success(), "manual reply: {status}: {body}");
    let manual_resp: SendMessageResponse = serde_json::from_str(&body).unwrap();
    assert_eq!(manual_resp.room_id, win_room_id);
    assert!(
        node_win.state.store.get_room("room-mac-1").unwrap().is_none(),
        "must NOT create orphan room-mac-1 on Windows"
    );

    let mirrored_back = wait_until(Duration::from_secs(5), || async {
        node_mac
            .state
            .store
            .list_room_messages("room-mac-1", 10)
            .unwrap()
            .iter()
            .any(|m| m.content == "manual reply from win dsh" && m.from_peer == "win:dsh")
    })
    .await;
    assert!(
        mirrored_back,
        "reply remapped from origin room_id must mirror back to Mac's room-mac-1"
    );

    // Complete the previous injection before reusing this exact session.
    let initial_prompt = win_injected.lock().unwrap()[0].1.clone();
    win_ws_tx.finish_dsh_turn(&initial_prompt).await;

    // Reusing one adapter session across rounds must retain each request's own ID.
    for round in 1..=2 {
        let content = format!("Streaming round {round}");
        let response = http
            .post(format!("{}/api/v1/messages", node_mac.base_url))
            .bearer_auth(&node_mac.admin_token)
            .json(&SendMessageRequest {
                from_peer: Some("human".into()),
                from_session: None,
                room_id: Some("room-mac-1".into()),
                room_title: None,
                targets: vec![TargetRoute {
                    peer_id: "win:dsh".into(),
                    model: None,
                    session_strategy: SessionStrategy::Existing {
                        session_id: "win-dsh-sess-1".into(),
                        fallback_to_new: false,
                    },
                }],
                content: content.clone(),
                reply_to: None,
                attachments: None,
            })
            .send()
            .await
            .unwrap();
        assert!(response.status().is_success());
        let sent: SendMessageResponse = response.json().await.unwrap();
        assert!(
            wait_until(Duration::from_secs(5), || async {
                node_win
                    .state
                    .store
                    .list_room_messages(&win_room_id, 20)
                    .unwrap()
                    .iter()
                    .any(|m| m.content == content)
            })
            .await
        );
        let received = node_win
            .state
            .store
            .list_room_messages(&win_room_id, 20)
            .unwrap()
            .into_iter()
            .find(|m| m.content == content)
            .unwrap();
        assert_ne!(received.id, sent.message_id);
        let prompt = tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                if let Some(prompt) = win_injected
                    .lock()
                    .unwrap()
                    .iter()
                    .find(|(_, prompt)| prompt["message_id"] == received.id)
                    .map(|(_, prompt)| prompt.clone())
                {
                    break prompt;
                }
                tokio::time::sleep(Duration::from_millis(25)).await;
            }
        })
        .await
        .expect("each round must reach the DSH adapter");
        assert_eq!(prompt["session_id"], "win-dsh-sess-1");
        let mut origin_ui = node_mac.state.ui_tx.subscribe();
        let mut frame = json!(WsAdapterMessage::StreamDelta {
            peer_id: "dsh".into(),
            session_id: "win-dsh-sess-1".into(),
            room_id: Some(win_room_id.clone()),
            message_id: Some(received.id.clone()),
            kind: StreamDeltaKind::Text,
            delta: content.clone(),
            call_id: None,
            tool_name: None,
            tool_input: None,
            tool_output: None,
            is_error: None,
        });
        frame["request_id"] = prompt["request_id"].clone();
        win_ws_tx.0.send(frame).await.unwrap();
        let delta = tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                if let WsUiEvent::StreamDelta(delta) = origin_ui.recv().await.unwrap()
                    && delta.delta == content
                {
                    break delta;
                }
            }
        })
        .await
        .expect("round stream should reach the origin");
        assert_eq!(delta.room_id.as_deref(), Some("room-mac-1"));
        assert_eq!(delta.peer_id, "win:dsh");
        assert_eq!(delta.message_id.as_deref(), Some(sent.message_id.as_str()));
        let reply_content = format!("Round {round} complete");
        let response = http
            .post(format!("{}/api/v1/messages", node_win.base_url))
            .bearer_auth(&node_win.peer_token)
            .header("x-flock-peer", "dsh")
            .json(&SendMessageRequest {
                from_peer: Some("dsh".into()),
                from_session: Some("win-dsh-sess-1".into()),
                room_id: Some(win_room_id.clone()),
                room_title: None,
                targets: vec![TargetRoute {
                    peer_id: "human".into(),
                    session_strategy: SessionStrategy::Auto,
                    model: None,
                }],
                content: reply_content.clone(),
                reply_to: Some(received.id),
                attachments: None,
            })
            .send()
            .await
            .unwrap();
        assert!(response.status().is_success());
        assert!(
            wait_until(Duration::from_secs(5), || async {
                node_mac
                    .state
                    .store
                    .list_room_messages("room-mac-1", 20)
                    .unwrap()
                    .iter()
                    .any(|m| {
                        m.content == reply_content
                            && m.reply_to.as_deref() == Some(sent.message_id.as_str())
                    })
            })
            .await,
            "final reply and stream must correlate to the same request"
        );
        win_ws_tx.finish_dsh_turn(&prompt).await;
    }
}

#[derive(Clone)]
struct BusySessionTestRegistry {
    active: Arc<StdMutex<std::collections::HashSet<(String, String)>>>,
    busy_defers: Arc<StdMutex<Vec<String>>>,
}

impl BusySessionTestRegistry {
    fn new() -> Self {
        Self {
            active: Arc::new(StdMutex::new(std::collections::HashSet::new())),
            busy_defers: Arc::new(StdMutex::new(Vec::new())),
        }
    }

    fn try_acquire(&self, peer_id: &str, session_key: &str) -> Option<BusySessionTestGuard> {
        let mut set = self.active.lock().unwrap();
        let k = (peer_id.to_string(), session_key.to_string());
        if set.contains(&k) {
            return None;
        }
        set.insert(k.clone());
        Some(BusySessionTestGuard {
            active: Arc::clone(&self.active),
            keys: vec![k],
        })
    }

    fn record_defer(&self, reason: String) {
        self.busy_defers.lock().unwrap().push(reason);
    }

    fn busy_defer_count(&self) -> usize {
        self.busy_defers.lock().unwrap().len()
    }
}

struct BusySessionTestGuard {
    active: Arc<StdMutex<std::collections::HashSet<(String, String)>>>,
    keys: Vec<(String, String)>,
}

impl BusySessionTestGuard {
    fn add_discovered_session(&mut self, peer_id: &str, real_sid: &str) -> bool {
        let mut set = self.active.lock().unwrap();
        let k = (peer_id.to_string(), real_sid.to_string());
        if set.contains(&k) {
            return false;
        }
        set.insert(k.clone());
        self.keys.push(k);
        true
    }
}

impl Drop for BusySessionTestGuard {
    fn drop(&mut self) {
        let mut set = self.active.lock().unwrap();
        for k in &self.keys {
            set.remove(k);
        }
    }
}

fn extract_gtask_id_from_req(req: &flock_core::AdapterDispatchRequest) -> Option<String> {
    if let Some(tid) = req
        .session_key
        .strip_prefix("__new__:")
        .and_then(|rest| rest.split(':').nth(1))
        .filter(|s| !s.is_empty())
    {
        return Some(tid.to_string());
    }
    req.messages.iter().find_map(|m| {
        m.content
            .split("gtask-")
            .nth(1)
            .and_then(|s| s.split(|c: char| !c.is_ascii_alphanumeric() && c != '-').next())
            .map(|id| format!("gtask-{id}"))
    })
}

fn extract_gtask_id(req: &flock_core::AdapterDispatchRequest) -> String {
    extract_gtask_id_from_req(req).unwrap_or_else(|| "gtask-missing".to_string())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn federated_goal_answer_rapid_reply_waits_for_inflight_cli_turn_and_resumes_real_session() {
    use flock_core::{
        AdapterCapabilities, AdapterDispatchOutcome, AdapterDispatchRequest,
        AdapterRoutingContext, HarnessKind, HarnessRuntimeAdapter, PeerProfile, SessionFilter,
        StreamDeltaPayload,
    };
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    struct RapidReplyCliAdapter {
        base_url: Arc<StdMutex<String>>,
        peer_token: String,
        win_state: Arc<StdMutex<std::sync::Weak<HubState>>>,
        busy: BusySessionTestRegistry,
        dispatches: Arc<StdMutex<Vec<AdapterDispatchRequest>>>,
        turn_count: Arc<AtomicUsize>,
        release_first: Arc<tokio::sync::Notify>,
        turn1_guard_dropped: Arc<AtomicBool>,
        turn2_saw_turn1_dropped: Arc<AtomicBool>,
        last_task_id: Arc<StdMutex<Option<String>>>,
    }

    #[async_trait::async_trait]
    impl HarnessRuntimeAdapter for RapidReplyCliAdapter {
        fn kind(&self) -> HarnessKind {
            HarnessKind::Claude
        }
        fn capabilities(&self) -> AdapterCapabilities {
            AdapterCapabilities {
                supports_cli: true,
                ..Default::default()
            }
        }
        async fn is_online(&self, _peer: &PeerProfile) -> bool {
            true
        }
        async fn list_sessions(
            &self,
            _peer: &PeerProfile,
            _filter: &SessionFilter,
        ) -> flock_core::Result<Vec<SessionRef>> {
            Ok(vec![])
        }
        async fn resolve_auto_session(
            &self,
            _peer: &PeerProfile,
            _ctx: &AdapterRoutingContext,
        ) -> flock_core::Result<Option<String>> {
            Ok(None)
        }
        async fn refresh_session_states(
            &self,
            _peer: &PeerProfile,
            _session_ids: &[String],
        ) -> flock_core::Result<Vec<SessionRef>> {
            Ok(vec![])
        }
        async fn is_session_idle(&self, peer: &PeerProfile, session_key: &str) -> flock_core::Result<bool> {
            let set = self.busy.active.lock().unwrap();
            Ok(!set.contains(&(peer.id.clone(), session_key.to_string())))
        }
        async fn dispatch(
            &self,
            req: AdapterDispatchRequest,
        ) -> flock_core::Result<AdapterDispatchOutcome> {
            let Some(mut guard) = self.busy.try_acquire(&req.peer.id, &req.session_key) else {
                let reason = format!("Claude session '{}' is currently busy", req.session_key);
                self.busy.record_defer(reason.clone());
                return Ok(AdapterDispatchOutcome {
                    actual_session_id: req.session_key,
                    channel: "cli".to_string(),
                    delivered: false,
                    defer_reason: Some(reason),
                    direct_reply: None,
                    token_usage: None,
                });
            };

            let turn = self.turn_count.fetch_add(1, Ordering::SeqCst) + 1;
            self.dispatches.lock().unwrap().push(req.clone());
            let base_url = self.base_url.lock().unwrap().clone();
            let resolved_task_id = if let Some(tid) = extract_gtask_id_from_req(&req) {
                *self.last_task_id.lock().unwrap() = Some(tid.clone());
                tid
            } else {
                self.last_task_id
                    .lock()
                    .unwrap()
                    .clone()
                    .unwrap_or_else(|| "gtask-missing".to_string())
            };
            let http = reqwest::Client::new();

            if turn == 1 {
                let real_sid = "claude-real-sess-1";
                assert!(
                    guard.add_discovered_session(&req.peer.id, real_sid),
                    "discovered session should lock cleanly"
                );
                if let Some(st) = self.win_state.lock().unwrap().upgrade() {
                    st.broadcast_ui(WsUiEvent::StreamDelta(StreamDeltaPayload {
                        peer_id: req.peer.id.clone(),
                        session_id: real_sid.to_string(),
                        room_id: Some(req.room_id.clone()),
                        message_id: None,
                        kind: StreamDeltaKind::Text,
                        delta: "Thinking before question...".into(),
                        call_id: None,
                        tool_name: None,
                        tool_input: None,
                        tool_output: None,
                        is_error: None,
                    }));
                }
                let resp = http
                    .post(format!("{base_url}/api/v1/goals/tasks/{resolved_task_id}/report"))
                    .bearer_auth(&self.peer_token)
                    .header("x-flock-peer", "claude")
                    .json(&GoalTaskReportRequest {
                        handoff: None,
                        status: GoalTaskStatus::NeedsInput,
                        from_peer: Some("claude".into()),
                        session_id: None,
                        summary: None,
                        question: Some("Which port?".into()),
                    })
                    .send()
                    .await
                    .unwrap();
                assert_eq!(resp.status().as_u16(), 200, "{}", resp.text().await.unwrap());

                // The test holds this turn until the origin has acknowledged
                // the answer, including when the ACK beats this await.
                tokio::time::timeout(Duration::from_secs(5), self.release_first.notified())
                    .await
                    .expect("answer did not return during turn one");
                drop(guard);
                self.turn1_guard_dropped.store(true, Ordering::SeqCst);

                return Ok(AdapterDispatchOutcome {
                    actual_session_id: real_sid.to_string(),
                    channel: "cli".to_string(),
                    delivered: true,
                    defer_reason: None,
                    direct_reply: Some("Asked question".to_string()),
                    token_usage: None,
                });
            }

            if turn == 2 {
                self.turn2_saw_turn1_dropped.store(
                    self.turn1_guard_dropped.load(Ordering::SeqCst),
                    Ordering::SeqCst,
                );
            }

            let resp = http
                .post(format!("{base_url}/api/v1/goals/tasks/{resolved_task_id}/report"))
                .bearer_auth(&self.peer_token)
                .header("x-flock-peer", "claude")
                .json(&GoalTaskReportRequest {
                    handoff: None,
                    status: GoalTaskStatus::Done,
                    from_peer: Some("claude".into()),
                    session_id: None,
                    summary: Some(format!("Completed turn {turn}")),
                    question: None,
                })
                .send()
                .await
                .unwrap();
            assert_eq!(resp.status().as_u16(), 200, "{}", resp.text().await.unwrap());
            drop(guard);

            Ok(AdapterDispatchOutcome {
                actual_session_id: if turn == 2 {
                    "claude-real-sess-1".to_string()
                } else {
                    "claude-real-sess-t2".to_string()
                },
                channel: "cli".to_string(),
                delivered: true,
                defer_reason: None,
                direct_reply: Some(format!("Completed turn {turn}")),
                token_usage: None,
            })
        }
    }

    let base_url_slot = Arc::new(StdMutex::new(String::new()));
    let win_state_slot = Arc::new(StdMutex::new(std::sync::Weak::new()));
    let busy = BusySessionTestRegistry::new();
    let dispatches = Arc::new(StdMutex::new(Vec::new()));
    let turn_count = Arc::new(AtomicUsize::new(0));
    let release_first = Arc::new(tokio::sync::Notify::new());
    let turn1_guard_dropped = Arc::new(AtomicBool::new(false));
    let turn2_saw_turn1_dropped = Arc::new(AtomicBool::new(false));
    let win_peer_token = "peer-token-win-rapid-1".to_string();

    let adapter = Arc::new(RapidReplyCliAdapter {
        base_url: Arc::clone(&base_url_slot),
        peer_token: win_peer_token.clone(),
        win_state: Arc::clone(&win_state_slot),
        busy: busy.clone(),
        dispatches: Arc::clone(&dispatches),
        turn_count: Arc::clone(&turn_count),
        release_first: Arc::clone(&release_first),
        turn1_guard_dropped: Arc::clone(&turn1_guard_dropped),
        turn2_saw_turn1_dropped: Arc::clone(&turn2_saw_turn1_dropped),
        last_task_id: Arc::new(StdMutex::new(None)),
    });

    // Build win node manually so we can populate base_url_slot and win_state_slot cleanly.
    let node_mac = start_federated_node("mac-rapid-1", None).await;
    let win_dir = tempfile::tempdir().unwrap();
    let win_store = FlockStore::open(win_dir.path()).unwrap();
    let win_admin_token = "admin-token-win-rapid-1".to_string();
    let mut win_state = HubState::with_tokens(
        win_store,
        Some(win_peer_token.clone()),
        Some(win_admin_token.clone()),
    );
    let win_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let win_addr = win_listener.local_addr().unwrap();
    let win_base_url = format!("http://127.0.0.1:{}", win_addr.port());
    *base_url_slot.lock().unwrap() = win_base_url.clone();
    Arc::get_mut(&mut win_state)
        .unwrap()
        .runtime_adapters
        .insert(HarnessKind::Claude, adapter);
    *win_state_slot.lock().unwrap() = Arc::downgrade(&win_state);

    let win_state_bg = Arc::clone(&win_state);
    let win_srv = tokio::spawn(async move {
        let _ = serve(win_listener, win_state_bg).await;
    });
    assert!(wait_until(Duration::from_secs(5), || async {
        win_state.federation.local_port() == win_addr.port()
    })
    .await);

    let http = reqwest::Client::new();
    enable_federation(
        &http,
        &node_mac,
        FederationListenMode::LoopbackOnly,
        false,
        Some(&node_mac.base_url),
        vec![],
        false,
        false,
    )
    .await;
    http.put(format!("{win_base_url}/api/v1/federation/config"))
        .bearer_auth(&win_admin_token)
        .json(&json!({
            "enabled": true,
            "listen_mode": "loopback_only",
            "allow_any_proxy_host": false,
            "public_url": win_base_url,
            "allowed_hosts": [],
            "udp_discovery_enabled": false,
            "allow_remote_verify_cmd": false
        }))
        .send()
        .await
        .unwrap();
    let mac_node_id = node_mac.state.federation.config_snapshot().await.node_id;
    let tok_res: Value = http
        .post(format!("{win_base_url}/api/v1/federation/tokens"))
        .bearer_auth(&win_admin_token)
        .json(&json!({ "label": "mac-rapid", "remote_node_id": mac_node_id, "preset": "full" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let win_token = tok_res["token"].as_str().unwrap().to_string();
    http.post(format!("{}/api/v1/federation/hubs", node_mac.base_url))
        .bearer_auth(&node_mac.admin_token)
        .json(&json!({
            "display_name": "WinRapid1",
            "url": win_base_url,
            "auth_token": win_token,
            "peer_prefix": "win",
            "auto_sync_peers": true
        }))
        .send()
        .await
        .unwrap();
    assert!(
        wait_until(Duration::from_secs(5), || async {
            let peers: Vec<Value> = http
                .get(format!("{}/api/v1/peers", node_mac.base_url))
                .bearer_auth(&node_mac.admin_token)
                .send()
                .await
                .unwrap()
                .json()
                .await
                .unwrap();
            peers.iter().any(|p| p["id"] == "win:claude" && p["online"] == true)
        })
        .await
    );

    let mac_ws = node_mac._dir.path().to_string_lossy().to_string();
    let win_ws_dir = win_dir.path().join("rapid_repo");
    std::fs::create_dir_all(&win_ws_dir).unwrap();
    let win_ws = win_ws_dir.to_string_lossy().to_string();

    let goal_res: Value = http
        .post(format!("{}/api/v1/goals", node_mac.base_url))
        .bearer_auth(&node_mac.admin_token)
        .json(&CreateGoalRequest {
            title: "Rapid answer race repro".into(),
            description: "Answer at 0ms while Turn 1 CLI is still exiting".into(),
            acceptance: None,
            workspace_path: mac_ws,
            from_peer: Some("human".into()),
            from_session: None,
            callback_mode: Default::default(),
            lease_timeout_secs: Some(300),
            parent_goal_id: None,
            parent_task_id: None,
            tasks: vec![
                GoalTaskInput {
                    loop_config: None,
                    key: "t1".into(),
                    title: "Ask and resume".into(),
                    instruction: "Ask then finish".into(),
                    assignee_peer: "win:claude".into(),
                    blocked_by: vec![],
                    workspace_path: Some(win_ws.clone()),
                    lock_key: None,
                    verify_cmd: None,
                    model: None,
                    projection: None,
                },
                GoalTaskInput {
                    loop_config: None,
                    key: "t2".into(),
                    title: "Downstream task".into(),
                    instruction: "Run after t1".into(),
                    assignee_peer: "win:claude".into(),
                    blocked_by: vec!["t1".into()],
                    workspace_path: Some(win_ws),
                    lock_key: None,
                    verify_cmd: None,
                    model: None,
                    projection: None,
                },
            ],
        })
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let goal_id = goal_res["goal"]["id"].as_str().unwrap().to_string();
    let t1_id = goal_res["tasks"][0]["id"].as_str().unwrap().to_string();

    // The first CLI guard remains held across the answer RPC.
    let mac_needs_input = wait_until(Duration::from_secs(5), || async {
        let g: Value = http
            .get(format!("{}/api/v1/goals/{}", node_mac.base_url, goal_id))
            .bearer_auth(&node_mac.admin_token)
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        g["tasks"][0]["status"] == "needs_input"
    })
    .await;
    assert!(mac_needs_input);
    assert!(
        !turn1_guard_dropped.load(Ordering::SeqCst),
        "Turn 1 must still be holding busy guard when Mac sends rapid answer"
    );

    let ans_started = std::time::Instant::now();
    let ans_resp = http
        .post(format!("{}/api/v1/goals/{}/control", node_mac.base_url, goal_id))
        .bearer_auth(&node_mac.admin_token)
        .json(&GoalControlRequest {
            action: "answer".into(),
            task_id: Some(t1_id.clone()),
            text: Some("Use port 8080".into()),
            from_peer: Some("human".into()),
        })
        .send()
        .await
        .unwrap();
    assert_eq!(ans_resp.status().as_u16(), 200);
    assert!(
        ans_started.elapsed() < Duration::from_millis(300),
        "goal_answer RPC must return immediately without blocking on Turn 1 exit"
    );
    assert!(!turn1_guard_dropped.load(Ordering::SeqCst));
    release_first.notify_one();

    let goal_done = wait_until(Duration::from_secs(8), || async {
        let g: Value = http
            .get(format!("{}/api/v1/goals/{}", node_mac.base_url, goal_id))
            .bearer_auth(&node_mac.admin_token)
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        g["goal"]["status"] == "completed"
            && g["tasks"][0]["status"] == "done"
            && g["tasks"][1]["status"] == "done"
    })
    .await;
    assert!(goal_done, "Goal with t1->t2 should complete cleanly");
    let t2_id = goal_res["tasks"][1]["id"].as_str().unwrap();
    finish_goal_worker(&win_state, win_srv, &[&t1_id, t2_id]).await;
    assert_eq!(busy.busy_defer_count(), 0, "Expected zero busy collisions");
    assert!(
        turn2_saw_turn1_dropped.load(Ordering::SeqCst),
        "Turn 2 must run only after Turn 1 dropped its busy guard"
    );
    let recorded = dispatches.lock().unwrap();
    assert_eq!(recorded.len(), 3);
    assert_eq!(
        recorded[1].strategy,
        SessionStrategy::Existing {
            session_id: "claude-real-sess-1".to_string(),
                    fallback_to_new: false,
        },
        "Turn 2 must resume discovered real session"
    );
    assert!(win_state.store.get_federation_inbound_task(&t1_id).unwrap().is_none());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn federated_goal_answer_survives_turn1_post_report_exit_error_and_grace_timeout() {
    use flock_core::{
        AdapterCapabilities, AdapterDispatchOutcome, AdapterDispatchRequest,
        AdapterRoutingContext, FlockError, HarnessKind, HarnessRuntimeAdapter, PeerProfile,
        SessionFilter, StreamDeltaPayload,
    };
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    enum SubcaseMode {
        ExitErrorAfterReport,
        HangUntilAborted,
    }

    struct EdgeCaseCliAdapter {
        mode: SubcaseMode,
        base_url: Arc<StdMutex<String>>,
        peer_token: String,
        win_state: Arc<StdMutex<std::sync::Weak<HubState>>>,
        busy: BusySessionTestRegistry,
        dispatches: Arc<StdMutex<Vec<AdapterDispatchRequest>>>,
        turn_count: Arc<AtomicUsize>,
        turn1_aborted: Arc<AtomicBool>,
        last_task_id: Arc<StdMutex<Option<String>>>,
    }

    struct AbortTracker {
        armed: bool,
        flag: Arc<AtomicBool>,
    }
    impl Drop for AbortTracker {
        fn drop(&mut self) {
            if self.armed {
                self.flag.store(true, Ordering::SeqCst);
            }
        }
    }

    #[async_trait::async_trait]
    impl HarnessRuntimeAdapter for EdgeCaseCliAdapter {
        fn kind(&self) -> HarnessKind {
            HarnessKind::Claude
        }
        fn capabilities(&self) -> AdapterCapabilities {
            AdapterCapabilities {
                supports_cli: true,
                ..Default::default()
            }
        }
        async fn is_online(&self, _peer: &PeerProfile) -> bool {
            true
        }
        async fn list_sessions(
            &self,
            _peer: &PeerProfile,
            _filter: &SessionFilter,
        ) -> flock_core::Result<Vec<SessionRef>> {
            Ok(vec![])
        }
        async fn resolve_auto_session(
            &self,
            _peer: &PeerProfile,
            _ctx: &AdapterRoutingContext,
        ) -> flock_core::Result<Option<String>> {
            Ok(None)
        }
        async fn refresh_session_states(
            &self,
            _peer: &PeerProfile,
            _session_ids: &[String],
        ) -> flock_core::Result<Vec<SessionRef>> {
            Ok(vec![])
        }
        async fn is_session_idle(&self, peer: &PeerProfile, session_key: &str) -> flock_core::Result<bool> {
            let set = self.busy.active.lock().unwrap();
            Ok(!set.contains(&(peer.id.clone(), session_key.to_string())))
        }
        async fn dispatch(
            &self,
            req: AdapterDispatchRequest,
        ) -> flock_core::Result<AdapterDispatchOutcome> {
            let Some(mut guard) = self.busy.try_acquire(&req.peer.id, &req.session_key) else {
                let reason = format!("Claude session '{}' is currently busy", req.session_key);
                self.busy.record_defer(reason.clone());
                return Ok(AdapterDispatchOutcome {
                    actual_session_id: req.session_key,
                    channel: "cli".to_string(),
                    delivered: false,
                    defer_reason: Some(reason),
                    direct_reply: None,
                    token_usage: None,
                });
            };
            let turn = self.turn_count.fetch_add(1, Ordering::SeqCst) + 1;
            self.dispatches.lock().unwrap().push(req.clone());
            let base_url = self.base_url.lock().unwrap().clone();
            let resolved_task_id = if let Some(tid) = extract_gtask_id_from_req(&req) {
                *self.last_task_id.lock().unwrap() = Some(tid.clone());
                tid
            } else {
                self.last_task_id
                    .lock()
                    .unwrap()
                    .clone()
                    .unwrap_or_else(|| "gtask-missing".to_string())
            };
            let http = reqwest::Client::new();

            if turn == 1 {
                let real_sid = match self.mode {
                    SubcaseMode::ExitErrorAfterReport => "claude-sess-err-1",
                    SubcaseMode::HangUntilAborted => "claude-sess-hang-1",
                };
                assert!(guard.add_discovered_session(&req.peer.id, real_sid));
                if let Some(st) = self.win_state.lock().unwrap().upgrade() {
                    st.broadcast_ui(WsUiEvent::StreamDelta(StreamDeltaPayload {
                        peer_id: req.peer.id.clone(),
                        session_id: real_sid.to_string(),
                        room_id: Some(req.room_id.clone()),
                        message_id: None,
                        kind: StreamDeltaKind::Text,
                        delta: "Asking...".into(),
                        call_id: None,
                        tool_name: None,
                        tool_input: None,
                        tool_output: None,
                        is_error: None,
                    }));
                }
                let resp = http
                    .post(format!("{base_url}/api/v1/goals/tasks/{resolved_task_id}/report"))
                    .bearer_auth(&self.peer_token)
                    .header("x-flock-peer", "claude")
                    .json(&GoalTaskReportRequest {
                        handoff: None,
                        status: GoalTaskStatus::NeedsInput,
                        from_peer: Some("claude".into()),
                        session_id: None,
                        summary: None,
                        question: Some("Continue?".into()),
                    })
                    .send()
                    .await
                    .unwrap();
                assert_eq!(resp.status().as_u16(), 200, "{}", resp.text().await.unwrap());

                match self.mode {
                    SubcaseMode::ExitErrorAfterReport => {
                        tokio::time::sleep(Duration::from_millis(200)).await;
                        drop(guard);
                        return Err(FlockError::Internal("simulated cli non-zero exit after needs_input".into()));
                    }
                    SubcaseMode::HangUntilAborted => {
                        let mut tracker = AbortTracker {
                            armed: true,
                            flag: Arc::clone(&self.turn1_aborted),
                        };
                        tokio::time::sleep(Duration::from_secs(60)).await;
                        tracker.armed = false;
                    }
                }
            }

            let resp = http
                .post(format!("{base_url}/api/v1/goals/tasks/{resolved_task_id}/report"))
                .bearer_auth(&self.peer_token)
                .header("x-flock-peer", "claude")
                .json(&GoalTaskReportRequest {
                    handoff: None,
                    status: GoalTaskStatus::Done,
                    from_peer: Some("claude".into()),
                    session_id: None,
                    summary: Some("Recovered and finished".into()),
                    question: None,
                })
                .send()
                .await
                .unwrap();
            assert_eq!(resp.status().as_u16(), 200, "{}", resp.text().await.unwrap());
            drop(guard);
            Ok(AdapterDispatchOutcome {
                actual_session_id: match self.mode {
                    SubcaseMode::ExitErrorAfterReport => "claude-sess-err-1".to_string(),
                    SubcaseMode::HangUntilAborted => "claude-sess-hang-1".to_string(),
                },
                channel: "cli".to_string(),
                delivered: true,
                defer_reason: None,
                direct_reply: Some("Recovered and finished".to_string()),
                token_usage: None,
            })
        }
    }

    for (idx, mode) in [
        SubcaseMode::ExitErrorAfterReport,
        SubcaseMode::HangUntilAborted,
    ]
    .into_iter()
    .enumerate()
    {
        let is_hang = matches!(mode, SubcaseMode::HangUntilAborted);
        let base_url_slot = Arc::new(StdMutex::new(String::new()));
        let win_state_slot = Arc::new(StdMutex::new(std::sync::Weak::new()));
        let busy = BusySessionTestRegistry::new();
        let dispatches = Arc::new(StdMutex::new(Vec::new()));
        let turn_count = Arc::new(AtomicUsize::new(0));
        let turn1_aborted = Arc::new(AtomicBool::new(false));
        let win_peer_token = format!("peer-token-win-edge-{idx}");

        let adapter = Arc::new(EdgeCaseCliAdapter {
            mode,
            base_url: Arc::clone(&base_url_slot),
            peer_token: win_peer_token.clone(),
            win_state: Arc::clone(&win_state_slot),
            busy: busy.clone(),
            dispatches: Arc::clone(&dispatches),
            turn_count: Arc::clone(&turn_count),
            turn1_aborted: Arc::clone(&turn1_aborted),
            last_task_id: Arc::new(StdMutex::new(None)),
        });

        let node_mac = start_federated_node(&format!("mac-edge-{idx}"), None).await;
        let win_dir = tempfile::tempdir().unwrap();
        let win_store = FlockStore::open(win_dir.path()).unwrap();
        let win_admin_token = format!("admin-token-win-edge-{idx}");
        let mut win_state = HubState::with_tokens(
            win_store,
            Some(win_peer_token.clone()),
            Some(win_admin_token.clone()),
        );
        let win_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let win_addr = win_listener.local_addr().unwrap();
        let win_base_url = format!("http://127.0.0.1:{}", win_addr.port());
        *base_url_slot.lock().unwrap() = win_base_url.clone();
        Arc::get_mut(&mut win_state)
            .unwrap()
            .runtime_adapters
            .insert(HarnessKind::Claude, adapter);
        if is_hang {
            win_state.federation.set_inbound_prev_turn_grace_ms(150);
        }
        *win_state_slot.lock().unwrap() = Arc::downgrade(&win_state);

        let win_state_bg = Arc::clone(&win_state);
        let win_srv = tokio::spawn(async move {
            let _ = serve(win_listener, win_state_bg).await;
        });
        assert!(wait_until(Duration::from_secs(5), || async {
            win_state.federation.local_port() == win_addr.port()
        })
        .await);

        let http = reqwest::Client::new();
        enable_federation(
            &http,
            &node_mac,
            FederationListenMode::LoopbackOnly,
            false,
            Some(&node_mac.base_url),
            vec![],
            false,
            false,
        )
        .await;
        http.put(format!("{win_base_url}/api/v1/federation/config"))
            .bearer_auth(&win_admin_token)
            .json(&json!({
                "enabled": true,
                "listen_mode": "loopback_only",
                "allow_any_proxy_host": false,
                "public_url": win_base_url,
                "allowed_hosts": [],
                "udp_discovery_enabled": false,
                "allow_remote_verify_cmd": false
            }))
            .send()
            .await
            .unwrap();
        let mac_node_id = node_mac.state.federation.config_snapshot().await.node_id;
        let tok_res: Value = http
            .post(format!("{win_base_url}/api/v1/federation/tokens"))
            .bearer_auth(&win_admin_token)
            .json(&json!({ "label": format!("mac-edge-{idx}"), "remote_node_id": mac_node_id, "preset": "full" }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        let win_token = tok_res["token"].as_str().unwrap().to_string();
        http.post(format!("{}/api/v1/federation/hubs", node_mac.base_url))
            .bearer_auth(&node_mac.admin_token)
            .json(&json!({
                "display_name": format!("WinEdge{idx}"),
                "url": win_base_url,
                "auth_token": win_token,
                "peer_prefix": "win",
                "auto_sync_peers": true
            }))
            .send()
            .await
            .unwrap();
        assert!(
            wait_until(Duration::from_secs(5), || async {
                let peers: Vec<Value> = http
                    .get(format!("{}/api/v1/peers", node_mac.base_url))
                    .bearer_auth(&node_mac.admin_token)
                    .send()
                    .await
                    .unwrap()
                    .json()
                    .await
                    .unwrap();
                peers.iter().any(|p| p["id"] == "win:claude" && p["online"] == true)
            })
            .await
        );

        let mac_ws = node_mac._dir.path().to_string_lossy().to_string();
        let win_ws_dir = win_dir.path().join("edge_repo");
        std::fs::create_dir_all(&win_ws_dir).unwrap();
        let win_ws = win_ws_dir.to_string_lossy().to_string();

        let goal_res: Value = http
            .post(format!("{}/api/v1/goals", node_mac.base_url))
            .bearer_auth(&node_mac.admin_token)
            .json(&CreateGoalRequest {
                title: format!("Edge case {idx}"),
                description: "Survive post-report error / grace timeout".into(),
                acceptance: None,
                workspace_path: mac_ws,
                from_peer: Some("human".into()),
                from_session: None,
                callback_mode: Default::default(),
                lease_timeout_secs: Some(300),
                parent_goal_id: None,
                parent_task_id: None,
                tasks: vec![GoalTaskInput {
                    loop_config: None,
                    key: "t1".into(),
                    title: "Edge task".into(),
                    instruction: "Ask then resume".into(),
                    assignee_peer: "win:claude".into(),
                    blocked_by: vec![],
                    workspace_path: Some(win_ws),
                    lock_key: None,
                    verify_cmd: None,
                    model: None,
                    projection: None,
                }],
            })
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        let goal_id = goal_res["goal"]["id"].as_str().unwrap().to_string();
        let task_id = goal_res["tasks"][0]["id"].as_str().unwrap().to_string();

        assert!(
            wait_until(Duration::from_secs(5), || async {
                let g: Value = http
                    .get(format!("{}/api/v1/goals/{}", node_mac.base_url, goal_id))
                    .bearer_auth(&node_mac.admin_token)
                    .send()
                    .await
                    .unwrap()
                    .json()
                    .await
                    .unwrap();
                g["tasks"][0]["status"] == "needs_input"
            })
            .await
        );

        let ans_resp = http
            .post(format!("{}/api/v1/goals/{}/control", node_mac.base_url, goal_id))
            .bearer_auth(&node_mac.admin_token)
            .json(&GoalControlRequest {
                action: "answer".into(),
                task_id: Some(task_id.clone()),
                text: Some("Go ahead".into()),
                from_peer: Some("human".into()),
            })
            .send()
            .await
            .unwrap();
        assert_eq!(ans_resp.status().as_u16(), 200);

        let done = wait_until(Duration::from_secs(6), || async {
            let g: Value = http
                .get(format!("{}/api/v1/goals/{}", node_mac.base_url, goal_id))
                .bearer_auth(&node_mac.admin_token)
                .send()
                .await
                .unwrap()
                .json()
                .await
                .unwrap();
            g["goal"]["status"] == "completed" && g["tasks"][0]["status"] == "done"
        })
        .await;
        assert!(done, "Subcase {idx} should complete cleanly");
        finish_goal_worker(&win_state, win_srv, &[&task_id]).await;
        assert_eq!(busy.busy_defer_count(), 0);
        assert_eq!(dispatches.lock().unwrap().len(), 2);
        if is_hang {
            assert!(
                turn1_aborted.load(Ordering::SeqCst),
                "Hung Turn 1 must be aborted after grace timeout"
            );
            assert_eq!(
                dispatches.lock().unwrap()[1].strategy,
                SessionStrategy::Existing {
                    session_id: "claude-sess-hang-1".to_string(),
                                    fallback_to_new: false,
                }
            );
        } else {
            assert_eq!(
                dispatches.lock().unwrap()[1].strategy,
                SessionStrategy::Existing {
                    session_id: "claude-sess-err-1".to_string(),
                                    fallback_to_new: false,
                }
            );
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn federated_goal_cancel_during_answer_handoff_aborts_both_turns() {
    use flock_core::{
        AdapterCapabilities, AdapterDispatchOutcome, AdapterDispatchRequest,
        AdapterRoutingContext, HarnessKind, HarnessRuntimeAdapter, PeerProfile, SessionFilter,
    };
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    struct CancelHandoffAdapter {
        base_url: Arc<StdMutex<String>>,
        peer_token: String,
        busy: BusySessionTestRegistry,
        dispatch_count: Arc<AtomicUsize>,
        turn1_aborted: Arc<AtomicBool>,
    }

    struct DropFlag(bool, Arc<AtomicBool>);
    impl Drop for DropFlag {
        fn drop(&mut self) {
            if self.0 {
                self.1.store(true, Ordering::SeqCst);
            }
        }
    }

    #[async_trait::async_trait]
    impl HarnessRuntimeAdapter for CancelHandoffAdapter {
        fn kind(&self) -> HarnessKind {
            HarnessKind::Claude
        }
        fn capabilities(&self) -> AdapterCapabilities {
            AdapterCapabilities {
                supports_cli: true,
                ..Default::default()
            }
        }
        async fn is_online(&self, _peer: &PeerProfile) -> bool {
            true
        }
        async fn list_sessions(
            &self,
            _peer: &PeerProfile,
            _filter: &SessionFilter,
        ) -> flock_core::Result<Vec<SessionRef>> {
            Ok(vec![])
        }
        async fn resolve_auto_session(
            &self,
            _peer: &PeerProfile,
            _ctx: &AdapterRoutingContext,
        ) -> flock_core::Result<Option<String>> {
            Ok(None)
        }
        async fn refresh_session_states(
            &self,
            _peer: &PeerProfile,
            _session_ids: &[String],
        ) -> flock_core::Result<Vec<SessionRef>> {
            Ok(vec![])
        }
        async fn is_session_idle(&self, peer: &PeerProfile, session_key: &str) -> flock_core::Result<bool> {
            let set = self.busy.active.lock().unwrap();
            Ok(!set.contains(&(peer.id.clone(), session_key.to_string())))
        }
        async fn dispatch(
            &self,
            req: AdapterDispatchRequest,
        ) -> flock_core::Result<AdapterDispatchOutcome> {
            let _guard = self.busy.try_acquire(&req.peer.id, &req.session_key);
            self.dispatch_count.fetch_add(1, Ordering::SeqCst);
            let base_url = self.base_url.lock().unwrap().clone();
            let resolved_task_id = extract_gtask_id(&req);
            let http = reqwest::Client::new();
            let resp = http
                .post(format!("{base_url}/api/v1/goals/tasks/{resolved_task_id}/report"))
                .bearer_auth(&self.peer_token)
                .header("x-flock-peer", "claude")
                .json(&GoalTaskReportRequest {
                    handoff: None,
                    status: GoalTaskStatus::NeedsInput,
                    from_peer: Some("claude".into()),
                    session_id: None,
                    summary: None,
                    question: Some("Hold while cancelling".into()),
                })
                .send()
                .await
                .unwrap();
            assert_eq!(resp.status().as_u16(), 200, "{}", resp.text().await.unwrap());

            let mut df = DropFlag(true, Arc::clone(&self.turn1_aborted));
            tokio::time::sleep(Duration::from_secs(60)).await;
            df.0 = false;
            Ok(AdapterDispatchOutcome {
                actual_session_id: "claude-cancel-1".into(),
                channel: "cli".into(),
                delivered: true,
                defer_reason: None,
                direct_reply: None,
                token_usage: None,
            })
        }
    }

    let base_url_slot = Arc::new(StdMutex::new(String::new()));
    let busy = BusySessionTestRegistry::new();
    let dispatch_count = Arc::new(AtomicUsize::new(0));
    let turn1_aborted = Arc::new(AtomicBool::new(false));
    let win_peer_token = "peer-token-win-cancel-handoff".to_string();

    let adapter = Arc::new(CancelHandoffAdapter {
        base_url: Arc::clone(&base_url_slot),
        peer_token: win_peer_token.clone(),
        busy,
        dispatch_count: Arc::clone(&dispatch_count),
        turn1_aborted: Arc::clone(&turn1_aborted),
    });

    let node_mac = start_federated_node("mac-cancel-ho", None).await;
    let win_dir = tempfile::tempdir().unwrap();
    let win_store = FlockStore::open(win_dir.path()).unwrap();
    let win_admin_token = "admin-token-win-cancel-ho".to_string();
    let mut win_state = HubState::with_tokens(
        win_store,
        Some(win_peer_token.clone()),
        Some(win_admin_token.clone()),
    );
    let win_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let win_addr = win_listener.local_addr().unwrap();
    let win_base_url = format!("http://127.0.0.1:{}", win_addr.port());
    *base_url_slot.lock().unwrap() = win_base_url.clone();
    Arc::get_mut(&mut win_state)
        .unwrap()
        .runtime_adapters
        .insert(HarnessKind::Claude, adapter);

    let win_state_bg = Arc::clone(&win_state);
    let win_srv = tokio::spawn(async move {
        let _ = serve(win_listener, win_state_bg).await;
    });
    assert!(wait_until(Duration::from_secs(5), || async {
        win_state.federation.local_port() == win_addr.port()
    })
    .await);

    let http = reqwest::Client::new();
    enable_federation(
        &http,
        &node_mac,
        FederationListenMode::LoopbackOnly,
        false,
        Some(&node_mac.base_url),
        vec![],
        false,
        false,
    )
    .await;
    http.put(format!("{win_base_url}/api/v1/federation/config"))
        .bearer_auth(&win_admin_token)
        .json(&json!({
            "enabled": true,
            "listen_mode": "loopback_only",
            "allow_any_proxy_host": false,
            "public_url": win_base_url,
            "allowed_hosts": [],
            "udp_discovery_enabled": false,
            "allow_remote_verify_cmd": false
        }))
        .send()
        .await
        .unwrap();
    let mac_node_id = node_mac.state.federation.config_snapshot().await.node_id;
    let tok_res: Value = http
        .post(format!("{win_base_url}/api/v1/federation/tokens"))
        .bearer_auth(&win_admin_token)
        .json(&json!({ "label": "mac-cancel-ho", "remote_node_id": mac_node_id, "preset": "full" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let win_token = tok_res["token"].as_str().unwrap().to_string();
    http.post(format!("{}/api/v1/federation/hubs", node_mac.base_url))
        .bearer_auth(&node_mac.admin_token)
        .json(&json!({
            "display_name": "WinCancelHo",
            "url": win_base_url,
            "auth_token": win_token,
            "peer_prefix": "win",
            "auto_sync_peers": true
        }))
        .send()
        .await
        .unwrap();
    assert!(
        wait_until(Duration::from_secs(5), || async {
            let peers: Vec<Value> = http
                .get(format!("{}/api/v1/peers", node_mac.base_url))
                .bearer_auth(&node_mac.admin_token)
                .send()
                .await
                .unwrap()
                .json()
                .await
                .unwrap();
            peers.iter().any(|p| p["id"] == "win:claude" && p["online"] == true)
        })
        .await
    );

    let mac_ws = node_mac._dir.path().to_string_lossy().to_string();
    let win_ws_dir = win_dir.path().join("cancel_repo");
    std::fs::create_dir_all(&win_ws_dir).unwrap();
    let win_ws = win_ws_dir.to_string_lossy().to_string();

    let goal_res: Value = http
        .post(format!("{}/api/v1/goals", node_mac.base_url))
        .bearer_auth(&node_mac.admin_token)
        .json(&CreateGoalRequest {
            title: "Cancel during answer handoff".into(),
            description: "Aborts both Turn 1 and waiting Turn 2".into(),
            acceptance: None,
            workspace_path: mac_ws,
            from_peer: Some("human".into()),
            from_session: None,
            callback_mode: Default::default(),
            lease_timeout_secs: Some(300),
            parent_goal_id: None,
            parent_task_id: None,
            tasks: vec![GoalTaskInput {
                loop_config: None,
                key: "t1".into(),
                title: "Cancel target".into(),
                instruction: "Report needs_input and wait".into(),
                assignee_peer: "win:claude".into(),
                blocked_by: vec![],
                workspace_path: Some(win_ws),
                lock_key: None,
                verify_cmd: None,
                model: None,
                projection: None,
            }],
        })
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let goal_id = goal_res["goal"]["id"].as_str().unwrap().to_string();
    let task_id = goal_res["tasks"][0]["id"].as_str().unwrap().to_string();

    assert!(
        wait_until(Duration::from_secs(5), || async {
            let g: Value = http
                .get(format!("{}/api/v1/goals/{}", node_mac.base_url, goal_id))
                .bearer_auth(&node_mac.admin_token)
                .send()
                .await
                .unwrap()
                .json()
                .await
                .unwrap();
            g["tasks"][0]["status"] == "needs_input"
        })
        .await
    );

    let ans_resp = http
        .post(format!("{}/api/v1/goals/{}/control", node_mac.base_url, goal_id))
        .bearer_auth(&node_mac.admin_token)
        .json(&GoalControlRequest {
            action: "answer".into(),
            task_id: Some(task_id.clone()),
            text: Some("Proceed".into()),
            from_peer: Some("human".into()),
        })
        .send()
        .await
        .unwrap();
    assert_eq!(ans_resp.status().as_u16(), 200);

    assert!(
        wait_until(Duration::from_secs(2), || async {
            win_state.federation.active_inbound_task_count(&task_id) == 2
        })
        .await,
        "Both Turn 1 and waiting Turn 2 should be registered"
    );

    let cancel_resp = http
        .post(format!("{}/api/v1/goals/{}/control", node_mac.base_url, goal_id))
        .bearer_auth(&node_mac.admin_token)
        .json(&GoalControlRequest {
            action: "cancel".into(),
            task_id: None,
            text: Some("abort handoff".into()),
            from_peer: Some("human".into()),
        })
        .send()
        .await
        .unwrap();
    assert_eq!(cancel_resp.status().as_u16(), 200);
    let cancelled: flock_core::GoalDetail = cancel_resp.json().await.unwrap();
    assert_eq!(cancelled.goal.status, flock_core::GoalStatus::Cancelled);
    assert!(cancelled.recent_events.iter().any(|e| e.kind == "shutdown_pending"
        && e.task_id.as_deref() == Some(task_id.as_str())));
    assert!(node_mac.state.store.find_held_lock_by_task(&task_id).unwrap().is_some());

    assert!(
        wait_until(Duration::from_secs(3), || async {
            turn1_aborted.load(Ordering::SeqCst)
                && win_state.federation.active_inbound_task_count(&task_id) == 0
                && win_state
                    .store
                    .get_federation_inbound_task(&task_id)
                    .unwrap()
                    .is_none()
        })
        .await,
        "Cancel must abort both turns and clean up inbound state"
    );
    assert_eq!(
        dispatch_count.load(Ordering::SeqCst),
        1,
        "Turn 2 must never dispatch after cancel"
    );
    finish_goal_worker(&win_state, win_srv, &[&task_id]).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn federated_goal_retry_resets_stale_worker_session_id_and_avoids_busy_collision() {
    use flock_core::{
        AdapterCapabilities, AdapterDispatchOutcome, AdapterDispatchRequest,
        AdapterRoutingContext, HarnessKind, HarnessRuntimeAdapter, PeerProfile, SessionFilter,
        StreamDeltaPayload,
    };
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    struct RetryCliAdapter {
        base_url: Arc<StdMutex<String>>,
        peer_token: String,
        win_state: Arc<StdMutex<std::sync::Weak<HubState>>>,
        busy: BusySessionTestRegistry,
        dispatches: Arc<StdMutex<Vec<AdapterDispatchRequest>>>,
        attempt_count: Arc<AtomicUsize>,
        attempt1_exited_or_aborted: Arc<AtomicBool>,
    }

    struct ExitSignal(Arc<AtomicBool>);
    impl Drop for ExitSignal {
        fn drop(&mut self) {
            self.0.store(true, Ordering::SeqCst);
        }
    }

    #[async_trait::async_trait]
    impl HarnessRuntimeAdapter for RetryCliAdapter {
        fn kind(&self) -> HarnessKind {
            HarnessKind::Claude
        }
        fn capabilities(&self) -> AdapterCapabilities {
            AdapterCapabilities {
                supports_cli: true,
                ..Default::default()
            }
        }
        async fn is_online(&self, _peer: &PeerProfile) -> bool {
            true
        }
        async fn list_sessions(
            &self,
            _peer: &PeerProfile,
            _filter: &SessionFilter,
        ) -> flock_core::Result<Vec<SessionRef>> {
            Ok(vec![])
        }
        async fn resolve_auto_session(
            &self,
            _peer: &PeerProfile,
            _ctx: &AdapterRoutingContext,
        ) -> flock_core::Result<Option<String>> {
            Ok(None)
        }
        async fn refresh_session_states(
            &self,
            _peer: &PeerProfile,
            _session_ids: &[String],
        ) -> flock_core::Result<Vec<SessionRef>> {
            Ok(vec![])
        }
        async fn is_session_idle(&self, peer: &PeerProfile, session_key: &str) -> flock_core::Result<bool> {
            let set = self.busy.active.lock().unwrap();
            Ok(!set.contains(&(peer.id.clone(), session_key.to_string())))
        }
        async fn dispatch(
            &self,
            req: AdapterDispatchRequest,
        ) -> flock_core::Result<AdapterDispatchOutcome> {
            let Some(mut guard) = self.busy.try_acquire(&req.peer.id, &req.session_key) else {
                let reason = format!("Claude session '{}' is currently busy", req.session_key);
                self.busy.record_defer(reason.clone());
                return Ok(AdapterDispatchOutcome {
                    actual_session_id: req.session_key,
                    channel: "cli".to_string(),
                    delivered: false,
                    defer_reason: Some(reason),
                    direct_reply: None,
                    token_usage: None,
                });
            };
            let attempt = self.attempt_count.fetch_add(1, Ordering::SeqCst) + 1;
            self.dispatches.lock().unwrap().push(req.clone());
            let base_url = self.base_url.lock().unwrap().clone();
            let resolved_task_id = extract_gtask_id(&req);
            let http = reqwest::Client::new();

            if attempt == 1 {
                let _exit_sig = ExitSignal(Arc::clone(&self.attempt1_exited_or_aborted));
                let stale_sid = "claude-stale-retry-sess-1";
                assert!(guard.add_discovered_session(&req.peer.id, stale_sid));
                if let Some(st) = self.win_state.lock().unwrap().upgrade() {
                    st.broadcast_ui(WsUiEvent::StreamDelta(StreamDeltaPayload {
                        peer_id: req.peer.id.clone(),
                        session_id: stale_sid.to_string(),
                        room_id: Some(req.room_id.clone()),
                        message_id: None,
                        kind: StreamDeltaKind::Text,
                        delta: "Failing...".into(),
                        call_id: None,
                        tool_name: None,
                        tool_input: None,
                        tool_output: None,
                        is_error: None,
                    }));
                }
                let resp = http
                    .post(format!("{base_url}/api/v1/goals/tasks/{resolved_task_id}/report"))
                    .bearer_auth(&self.peer_token)
                    .header("x-flock-peer", "claude")
                    .json(&GoalTaskReportRequest {
                        handoff: None,
                        status: GoalTaskStatus::Failed,
                        from_peer: Some("claude".into()),
                        session_id: None,
                        summary: Some("Transient failure".into()),
                        question: None,
                    })
                    .send()
                    .await
                    .unwrap();
                assert_eq!(resp.status().as_u16(), 200, "{}", resp.text().await.unwrap());

                // Stay busy for 350ms after reporting failed.
                tokio::time::sleep(Duration::from_millis(350)).await;
                drop(guard);
                return Ok(AdapterDispatchOutcome {
                    actual_session_id: stale_sid.to_string(),
                    channel: "cli".into(),
                    delivered: true,
                    defer_reason: None,
                    direct_reply: Some("Failed".into()),
                    token_usage: None,
                });
            }

            assert!(
                self.attempt1_exited_or_aborted.load(Ordering::SeqCst),
                "Attempt 2 must only run after Attempt 1 cleaned up"
            );
            // Verify worker_session_id on inbound row was reset to NULL before Attempt 2 ran.
            if let Some(st) = self.win_state.lock().unwrap().upgrade() {
                let row = st
                    .store
                    .get_federation_inbound_task(&resolved_task_id)
                    .unwrap()
                    .expect("inbound row should exist for Attempt 2");
                assert_eq!(
                    row.worker_session_id, None,
                    "retry must reset stale worker_session_id to NULL"
                );
            }

            let resp = http
                .post(format!("{base_url}/api/v1/goals/tasks/{resolved_task_id}/report"))
                .bearer_auth(&self.peer_token)
                .header("x-flock-peer", "claude")
                .json(&GoalTaskReportRequest {
                    handoff: None,
                    status: GoalTaskStatus::Done,
                    from_peer: Some("claude".into()),
                    session_id: None,
                    summary: Some("Succeeded on retry".into()),
                    question: None,
                })
                .send()
                .await
                .unwrap();
            assert_eq!(resp.status().as_u16(), 200, "{}", resp.text().await.unwrap());
            drop(guard);
            Ok(AdapterDispatchOutcome {
                actual_session_id: "claude-fresh-retry-sess-2".to_string(),
                channel: "cli".to_string(),
                delivered: true,
                defer_reason: None,
                direct_reply: Some("Succeeded on retry".into()),
                token_usage: None,
            })
        }
    }

    let base_url_slot = Arc::new(StdMutex::new(String::new()));
    let win_state_slot = Arc::new(StdMutex::new(std::sync::Weak::new()));
    let busy = BusySessionTestRegistry::new();
    let dispatches = Arc::new(StdMutex::new(Vec::new()));
    let attempt_count = Arc::new(AtomicUsize::new(0));
    let attempt1_exited_or_aborted = Arc::new(AtomicBool::new(false));
    let win_peer_token = "peer-token-win-retry-1".to_string();

    let adapter = Arc::new(RetryCliAdapter {
        base_url: Arc::clone(&base_url_slot),
        peer_token: win_peer_token.clone(),
        win_state: Arc::clone(&win_state_slot),
        busy: busy.clone(),
        dispatches: Arc::clone(&dispatches),
        attempt_count: Arc::clone(&attempt_count),
        attempt1_exited_or_aborted: Arc::clone(&attempt1_exited_or_aborted),
    });

    let node_mac = start_federated_node("mac-retry-1", None).await;
    let win_dir = tempfile::tempdir().unwrap();
    let win_store = FlockStore::open(win_dir.path()).unwrap();
    let win_admin_token = "admin-token-win-retry-1".to_string();
    let mut win_state = HubState::with_tokens(
        win_store,
        Some(win_peer_token.clone()),
        Some(win_admin_token.clone()),
    );
    let win_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let win_addr = win_listener.local_addr().unwrap();
    let win_base_url = format!("http://127.0.0.1:{}", win_addr.port());
    *base_url_slot.lock().unwrap() = win_base_url.clone();
    Arc::get_mut(&mut win_state)
        .unwrap()
        .runtime_adapters
        .insert(HarnessKind::Claude, adapter);
    *win_state_slot.lock().unwrap() = Arc::downgrade(&win_state);

    let win_state_bg = Arc::clone(&win_state);
    let win_srv = tokio::spawn(async move {
        let _ = serve(win_listener, win_state_bg).await;
    });
    assert!(wait_until(Duration::from_secs(5), || async {
        win_state.federation.local_port() == win_addr.port()
    })
    .await);

    let http = reqwest::Client::new();
    enable_federation(
        &http,
        &node_mac,
        FederationListenMode::LoopbackOnly,
        false,
        Some(&node_mac.base_url),
        vec![],
        false,
        false,
    )
    .await;
    http.put(format!("{win_base_url}/api/v1/federation/config"))
        .bearer_auth(&win_admin_token)
        .json(&json!({
            "enabled": true,
            "listen_mode": "loopback_only",
            "allow_any_proxy_host": false,
            "public_url": win_base_url,
            "allowed_hosts": [],
            "udp_discovery_enabled": false,
            "allow_remote_verify_cmd": false
        }))
        .send()
        .await
        .unwrap();
    let mac_node_id = node_mac.state.federation.config_snapshot().await.node_id;
    let tok_res: Value = http
        .post(format!("{win_base_url}/api/v1/federation/tokens"))
        .bearer_auth(&win_admin_token)
        .json(&json!({ "label": "mac-retry", "remote_node_id": mac_node_id, "preset": "full" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let win_token = tok_res["token"].as_str().unwrap().to_string();
    http.post(format!("{}/api/v1/federation/hubs", node_mac.base_url))
        .bearer_auth(&node_mac.admin_token)
        .json(&json!({
            "display_name": "WinRetry",
            "url": win_base_url,
            "auth_token": win_token,
            "peer_prefix": "win",
            "auto_sync_peers": true
        }))
        .send()
        .await
        .unwrap();
    assert!(
        wait_until(Duration::from_secs(5), || async {
            let peers: Vec<Value> = http
                .get(format!("{}/api/v1/peers", node_mac.base_url))
                .bearer_auth(&node_mac.admin_token)
                .send()
                .await
                .unwrap()
                .json()
                .await
                .unwrap();
            peers.iter().any(|p| p["id"] == "win:claude" && p["online"] == true)
        })
        .await
    );

    let mac_ws = node_mac._dir.path().to_string_lossy().to_string();
    let win_ws_dir = win_dir.path().join("retry_repo");
    std::fs::create_dir_all(&win_ws_dir).unwrap();
    let win_ws = win_ws_dir.to_string_lossy().to_string();

    let goal_res: Value = http
        .post(format!("{}/api/v1/goals", node_mac.base_url))
        .bearer_auth(&node_mac.admin_token)
        .json(&CreateGoalRequest {
            title: "Retry stale session reset".into(),
            description: "Retry aborts exiting attempt 1 and resets worker_session_id".into(),
            acceptance: None,
            workspace_path: mac_ws,
            from_peer: Some("human".into()),
            from_session: None,
            callback_mode: Default::default(),
            lease_timeout_secs: Some(300),
            parent_goal_id: None,
            parent_task_id: None,
            tasks: vec![GoalTaskInput {
                loop_config: None,
                key: "t1".into(),
                title: "Fail then retry".into(),
                instruction: "Fail once then succeed".into(),
                assignee_peer: "win:claude".into(),
                blocked_by: vec![],
                workspace_path: Some(win_ws),
                lock_key: None,
                verify_cmd: None,
                model: None,
                projection: None,
            }],
        })
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let goal_id = goal_res["goal"]["id"].as_str().unwrap().to_string();
    let task_id = goal_res["tasks"][0]["id"].as_str().unwrap().to_string();

    assert!(
        wait_until(Duration::from_secs(5), || async {
            let g: Value = http
                .get(format!("{}/api/v1/goals/{}", node_mac.base_url, goal_id))
                .bearer_auth(&node_mac.admin_token)
                .send()
                .await
                .unwrap()
                .json()
                .await
                .unwrap();
            g["tasks"][0]["status"] == "failed"
        })
        .await
    );

    let retry_resp = http
        .post(format!("{}/api/v1/goals/{}/control", node_mac.base_url, goal_id))
        .bearer_auth(&node_mac.admin_token)
        .json(&GoalControlRequest {
            action: "retry".into(),
            task_id: Some(task_id.clone()),
            text: None,
            from_peer: Some("human".into()),
        })
        .send()
        .await
        .unwrap();
    assert_eq!(retry_resp.status().as_u16(), 200);

    let done = wait_until(Duration::from_secs(6), || async {
        let g: Value = http
            .get(format!("{}/api/v1/goals/{}", node_mac.base_url, goal_id))
            .bearer_auth(&node_mac.admin_token)
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        g["goal"]["status"] == "completed" && g["tasks"][0]["status"] == "done"
    })
    .await;
    assert!(done, "Goal should complete after retry");
    finish_goal_worker(&win_state, win_srv, &[&task_id]).await;
    assert_eq!(busy.busy_defer_count(), 0);
    let recorded = dispatches.lock().unwrap();
    assert_eq!(recorded.len(), 2);
    assert!(matches!(recorded[1].strategy, SessionStrategy::New { .. }));
    assert_ne!(
        recorded[0].session_key, recorded[1].session_key,
        "Retry must generate a distinct :tN placeholder session_key"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn federated_goal_dsh_rapid_answer_waits_for_session_idle() {
    use flock_core::{
        AdapterCapabilities, AdapterDispatchOutcome, AdapterDispatchRequest,
        AdapterRoutingContext, HarnessKind, HarnessRuntimeAdapter, PeerProfile, SessionFilter,
    };
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    struct MockDshGoalAdapter {
        base_url: Arc<StdMutex<String>>,
        peer_token: String,
        win_state: Arc<StdMutex<std::sync::Weak<HubState>>>,
        idle: Arc<AtomicBool>,
        dispatches: Arc<StdMutex<Vec<AdapterDispatchRequest>>>,
        turn_count: Arc<AtomicUsize>,
        turn2_dispatched_while_idle: Arc<AtomicBool>,
        last_task_id: Arc<StdMutex<Option<String>>>,
    }

    #[async_trait::async_trait]
    impl HarnessRuntimeAdapter for MockDshGoalAdapter {
        fn kind(&self) -> HarnessKind {
            HarnessKind::DshDesktop
        }
        fn capabilities(&self) -> AdapterCapabilities {
            AdapterCapabilities::default()
        }
        async fn is_online(&self, _peer: &PeerProfile) -> bool {
            true
        }
        async fn list_sessions(
            &self,
            _peer: &PeerProfile,
            _filter: &SessionFilter,
        ) -> flock_core::Result<Vec<SessionRef>> {
            Ok(vec![])
        }
        async fn resolve_auto_session(
            &self,
            _peer: &PeerProfile,
            _ctx: &AdapterRoutingContext,
        ) -> flock_core::Result<Option<String>> {
            Ok(None)
        }
        async fn refresh_session_states(
            &self,
            _peer: &PeerProfile,
            _session_ids: &[String],
        ) -> flock_core::Result<Vec<SessionRef>> {
            Ok(vec![])
        }
        async fn is_session_idle(&self, _peer: &PeerProfile, _session_key: &str) -> flock_core::Result<bool> {
            Ok(self.idle.load(Ordering::SeqCst))
        }
        async fn dispatch(
            &self,
            req: AdapterDispatchRequest,
        ) -> flock_core::Result<AdapterDispatchOutcome> {
            let turn = self.turn_count.fetch_add(1, Ordering::SeqCst) + 1;
            self.dispatches.lock().unwrap().push(req.clone());
            let base_url = self.base_url.lock().unwrap().clone();
            let resolved_task_id = if let Some(tid) = extract_gtask_id_from_req(&req) {
                *self.last_task_id.lock().unwrap() = Some(tid.clone());
                tid
            } else {
                self.last_task_id
                    .lock()
                    .unwrap()
                    .clone()
                    .unwrap_or_else(|| "gtask-missing".to_string())
            };
            let http = reqwest::Client::new();

            if turn == 1 {
                self.idle.store(false, Ordering::SeqCst);
                let idle_clone = Arc::clone(&self.idle);
                let win_state_clone = self.win_state.lock().unwrap().upgrade();
                let room_id = req.room_id.clone();
                let peer_token = self.peer_token.clone();

                // Simulate DSH returning immediately with dsh_ws while session remains busy for 220ms.
                tokio::spawn(async move {
                    tokio::time::sleep(Duration::from_millis(30)).await;
                    let resp = http
                        .post(format!("{base_url}/api/v1/goals/tasks/{resolved_task_id}/report"))
                        .bearer_auth(&peer_token)
                        .header("x-flock-peer", "dsh")
                        .json(&GoalTaskReportRequest {
                            handoff: None,
                            status: GoalTaskStatus::NeedsInput,
                            from_peer: Some("dsh".into()),
                            session_id: Some("dsh-sess-1".into()),
                            summary: None,
                            question: Some("Confirm DSH action?".into()),
                        })
                        .send()
                        .await
                        .unwrap();
                    assert_eq!(resp.status().as_u16(), 200, "{}", resp.text().await.unwrap());

                    // Fire a stale turn_completed while still settling/answering.
                    tokio::time::sleep(Duration::from_millis(80)).await;
                    if let Some(ref st) = win_state_clone {
                        flock_hub::goal::on_session_turn_completed(
                            Arc::clone(st),
                            "dsh",
                            "dsh-sess-1",
                            Some(&room_id),
                            "Need user input first",
                        )
                        .await;
                    }

                    tokio::time::sleep(Duration::from_millis(140)).await;
                    idle_clone.store(true, Ordering::SeqCst);
                    if let Some(st) = win_state_clone {
                        st.queue_notify.notify_one();
                    }
                });

                return Ok(AdapterDispatchOutcome {
                    actual_session_id: "dsh-sess-1".to_string(),
                    channel: "dsh_ws".to_string(),
                    delivered: true,
                    defer_reason: None,
                    direct_reply: None,
                    token_usage: None,
                });
            }

            self.turn2_dispatched_while_idle
                .store(self.idle.load(Ordering::SeqCst), Ordering::SeqCst);
            let resp = http
                .post(format!("{base_url}/api/v1/goals/tasks/{resolved_task_id}/report"))
                .bearer_auth(&self.peer_token)
                .header("x-flock-peer", "dsh")
                .json(&GoalTaskReportRequest {
                    handoff: None,
                    status: GoalTaskStatus::Done,
                    from_peer: Some("dsh".into()),
                    session_id: Some("dsh-sess-1".into()),
                    summary: Some("DSH completed after idle".into()),
                    question: None,
                })
                .send()
                .await
                .unwrap();
            assert_eq!(resp.status().as_u16(), 200, "{}", resp.text().await.unwrap());

            Ok(AdapterDispatchOutcome {
                actual_session_id: "dsh-sess-1".to_string(),
                channel: "dsh_ws".to_string(),
                delivered: true,
                defer_reason: None,
                direct_reply: None,
                token_usage: None,
            })
        }
    }

    let base_url_slot = Arc::new(StdMutex::new(String::new()));
    let win_state_slot = Arc::new(StdMutex::new(std::sync::Weak::new()));
    let idle = Arc::new(AtomicBool::new(true));
    let dispatches = Arc::new(StdMutex::new(Vec::new()));
    let turn_count = Arc::new(AtomicUsize::new(0));
    let turn2_dispatched_while_idle = Arc::new(AtomicBool::new(false));
    let win_peer_token = "peer-token-win-dsh-1".to_string();

    let adapter = Arc::new(MockDshGoalAdapter {
        base_url: Arc::clone(&base_url_slot),
        peer_token: win_peer_token.clone(),
        win_state: Arc::clone(&win_state_slot),
        idle: Arc::clone(&idle),
        dispatches: Arc::clone(&dispatches),
        turn_count: Arc::clone(&turn_count),
        turn2_dispatched_while_idle: Arc::clone(&turn2_dispatched_while_idle),
        last_task_id: Arc::new(StdMutex::new(None)),
    });

    let node_mac = start_federated_node("mac-dsh-1", None).await;
    let win_dir = tempfile::tempdir().unwrap();
    let win_store = FlockStore::open(win_dir.path()).unwrap();
    let win_admin_token = "admin-token-win-dsh-1".to_string();
    let mut win_state = HubState::with_tokens(
        win_store,
        Some(win_peer_token.clone()),
        Some(win_admin_token.clone()),
    );
    let win_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let win_addr = win_listener.local_addr().unwrap();
    let win_base_url = format!("http://127.0.0.1:{}", win_addr.port());
    *base_url_slot.lock().unwrap() = win_base_url.clone();
    Arc::get_mut(&mut win_state)
        .unwrap()
        .runtime_adapters
        .insert(HarnessKind::DshDesktop, adapter);
    *win_state_slot.lock().unwrap() = Arc::downgrade(&win_state);

    let win_state_bg = Arc::clone(&win_state);
    let win_srv = tokio::spawn(async move {
        let _ = serve(win_listener, win_state_bg).await;
    });
    assert!(wait_until(Duration::from_secs(5), || async {
        win_state.federation.local_port() == win_addr.port()
    })
    .await);

    let http = reqwest::Client::new();
    enable_federation(
        &http,
        &node_mac,
        FederationListenMode::LoopbackOnly,
        false,
        Some(&node_mac.base_url),
        vec![],
        false,
        false,
    )
    .await;
    http.put(format!("{win_base_url}/api/v1/federation/config"))
        .bearer_auth(&win_admin_token)
        .json(&json!({
            "enabled": true,
            "listen_mode": "loopback_only",
            "allow_any_proxy_host": false,
            "public_url": win_base_url,
            "allowed_hosts": [],
            "udp_discovery_enabled": false,
            "allow_remote_verify_cmd": false
        }))
        .send()
        .await
        .unwrap();
    let mac_node_id = node_mac.state.federation.config_snapshot().await.node_id;
    let tok_res: Value = http
        .post(format!("{win_base_url}/api/v1/federation/tokens"))
        .bearer_auth(&win_admin_token)
        .json(&json!({ "label": "mac-dsh", "remote_node_id": mac_node_id, "preset": "full" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let win_token = tok_res["token"].as_str().unwrap().to_string();
    http.post(format!("{}/api/v1/federation/hubs", node_mac.base_url))
        .bearer_auth(&node_mac.admin_token)
        .json(&json!({
            "display_name": "WinDsh",
            "url": win_base_url,
            "auth_token": win_token,
            "peer_prefix": "win",
            "auto_sync_peers": true
        }))
        .send()
        .await
        .unwrap();
    assert!(
        wait_until(Duration::from_secs(5), || async {
            let peers: Vec<Value> = http
                .get(format!("{}/api/v1/peers", node_mac.base_url))
                .bearer_auth(&node_mac.admin_token)
                .send()
                .await
                .unwrap()
                .json()
                .await
                .unwrap();
            peers.iter().any(|p| p["id"] == "win:dsh" && p["online"] == true)
        })
        .await
    );

    let mac_ws = node_mac._dir.path().to_string_lossy().to_string();
    let win_ws_dir = win_dir.path().join("dsh_repo");
    std::fs::create_dir_all(&win_ws_dir).unwrap();
    let win_ws = win_ws_dir.to_string_lossy().to_string();

    let goal_res: Value = http
        .post(format!("{}/api/v1/goals", node_mac.base_url))
        .bearer_auth(&node_mac.admin_token)
        .json(&CreateGoalRequest {
            title: "DSH rapid answer waits for idle".into(),
            description: "Wait for is_session_idle before injecting answer".into(),
            acceptance: None,
            workspace_path: mac_ws,
            from_peer: Some("human".into()),
            from_session: None,
            callback_mode: Default::default(),
            lease_timeout_secs: Some(300),
            parent_goal_id: None,
            parent_task_id: None,
            tasks: vec![GoalTaskInput {
                loop_config: None,
                key: "t1".into(),
                title: "DSH task".into(),
                instruction: "Ask then finish".into(),
                assignee_peer: "win:dsh".into(),
                blocked_by: vec![],
                workspace_path: Some(win_ws),
                lock_key: None,
                verify_cmd: None,
                model: None,
                projection: None,
            }],
        })
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let goal_id = goal_res["goal"]["id"].as_str().unwrap().to_string();
    let task_id = goal_res["tasks"][0]["id"].as_str().unwrap().to_string();

    assert!(
        wait_until(Duration::from_secs(5), || async {
            let g: Value = http
                .get(format!("{}/api/v1/goals/{}", node_mac.base_url, goal_id))
                .bearer_auth(&node_mac.admin_token)
                .send()
                .await
                .unwrap()
                .json()
                .await
                .unwrap();
            g["tasks"][0]["status"] == "needs_input"
        })
        .await
    );

    let ans_resp = http
        .post(format!("{}/api/v1/goals/{}/control", node_mac.base_url, goal_id))
        .bearer_auth(&node_mac.admin_token)
        .json(&GoalControlRequest {
            action: "answer".into(),
            task_id: Some(task_id.clone()),
            text: Some("Confirmed".into()),
            from_peer: Some("human".into()),
        })
        .send()
        .await
        .unwrap();
    assert_eq!(ans_resp.status().as_u16(), 200);

    let done = wait_until(Duration::from_secs(6), || async {
        let g: Value = http
            .get(format!("{}/api/v1/goals/{}", node_mac.base_url, goal_id))
            .bearer_auth(&node_mac.admin_token)
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        g["goal"]["status"] == "completed" && g["tasks"][0]["status"] == "done"
    })
    .await;
    assert!(done, "DSH Goal should complete after session becomes idle");
    finish_goal_worker(&win_state, win_srv, &[&task_id]).await;
    assert!(
        turn2_dispatched_while_idle.load(Ordering::SeqCst),
        "Turn 2 must wait until is_session_idle == true before dispatching"
    );
    let recorded = dispatches.lock().unwrap();
    assert_eq!(recorded.len(), 2);
    assert_eq!(
        recorded[1].strategy,
        SessionStrategy::Existing {
            session_id: "dsh-sess-1".to_string(),
                    fallback_to_new: false,
        }
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn federated_goal_answer_rejects_premature_and_duplicate_without_breaking_multi_round() {
    use flock_core::{
        AdapterCapabilities, AdapterDispatchOutcome, AdapterDispatchRequest,
        AdapterRoutingContext, FederationGoalAnswerRequest, HarnessKind, HarnessRuntimeAdapter,
        PeerProfile, SessionFilter,
    };
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct MultiRoundCliAdapter {
        base_url: Arc<StdMutex<String>>,
        peer_token: String,
        turn_count: Arc<AtomicUsize>,
        dispatches: Arc<StdMutex<Vec<AdapterDispatchRequest>>>,
        last_task_id: Arc<StdMutex<Option<String>>>,
    }

    #[async_trait::async_trait]
    impl HarnessRuntimeAdapter for MultiRoundCliAdapter {
        fn kind(&self) -> HarnessKind {
            HarnessKind::Claude
        }
        fn capabilities(&self) -> AdapterCapabilities {
            AdapterCapabilities {
                supports_cli: true,
                ..Default::default()
            }
        }
        async fn is_online(&self, _peer: &PeerProfile) -> bool {
            true
        }
        async fn list_sessions(
            &self,
            _peer: &PeerProfile,
            _filter: &SessionFilter,
        ) -> flock_core::Result<Vec<SessionRef>> {
            Ok(vec![])
        }
        async fn resolve_auto_session(
            &self,
            _peer: &PeerProfile,
            _ctx: &AdapterRoutingContext,
        ) -> flock_core::Result<Option<String>> {
            Ok(None)
        }
        async fn refresh_session_states(
            &self,
            _peer: &PeerProfile,
            _session_ids: &[String],
        ) -> flock_core::Result<Vec<SessionRef>> {
            Ok(vec![])
        }
        async fn is_session_idle(&self, _peer: &PeerProfile, _session_key: &str) -> flock_core::Result<bool> {
            Ok(true)
        }
        async fn dispatch(
            &self,
            req: AdapterDispatchRequest,
        ) -> flock_core::Result<AdapterDispatchOutcome> {
            let turn = self.turn_count.fetch_add(1, Ordering::SeqCst) + 1;
            self.dispatches.lock().unwrap().push(req.clone());
            let base_url = self.base_url.lock().unwrap().clone();
            let resolved_task_id = if let Some(tid) = extract_gtask_id_from_req(&req) {
                *self.last_task_id.lock().unwrap() = Some(tid.clone());
                tid
            } else {
                self.last_task_id
                    .lock()
                    .unwrap()
                    .clone()
                    .unwrap_or_else(|| "gtask-missing".to_string())
            };
            let http = reqwest::Client::new();

            if turn == 1 {
                // Pause briefly so premature goal_answer can hit while awaiting_input == false
                tokio::time::sleep(Duration::from_millis(250)).await;
                let resp = http
                    .post(format!("{base_url}/api/v1/goals/tasks/{resolved_task_id}/report"))
                    .bearer_auth(&self.peer_token)
                    .header("x-flock-peer", "claude")
                    .json(&GoalTaskReportRequest {
                        handoff: None,
                        status: GoalTaskStatus::NeedsInput,
                        from_peer: Some("claude".into()),
                        session_id: Some("cli-multi-1".into()),
                        summary: None,
                        question: Some("Round 1 question?".into()),
                    })
                    .send()
                    .await
                    .unwrap();
                assert_eq!(resp.status().as_u16(), 200, "{}", resp.text().await.unwrap());
                // Keep Turn 1 exiting slowly so duplicate goal_answer arrives while awaiting_input == true
                tokio::time::sleep(Duration::from_millis(500)).await;
                return Ok(AdapterDispatchOutcome {
                    actual_session_id: "cli-multi-1".to_string(),
                    channel: "cli".to_string(),
                    delivered: true,
                    defer_reason: None,
                    direct_reply: Some("Asked round 1".into()),
                    token_usage: None,
                });
            }

            if turn == 2 {
                let resp = http
                    .post(format!("{base_url}/api/v1/goals/tasks/{resolved_task_id}/report"))
                    .bearer_auth(&self.peer_token)
                    .header("x-flock-peer", "claude")
                    .json(&GoalTaskReportRequest {
                        handoff: None,
                        status: GoalTaskStatus::NeedsInput,
                        from_peer: Some("claude".into()),
                        session_id: Some("cli-multi-1".into()),
                        summary: None,
                        question: Some("Round 2 question?".into()),
                    })
                    .send()
                    .await
                    .unwrap();
                assert_eq!(resp.status().as_u16(), 200, "{}", resp.text().await.unwrap());
                tokio::time::sleep(Duration::from_millis(120)).await;
                return Ok(AdapterDispatchOutcome {
                    actual_session_id: "cli-multi-1".to_string(),
                    channel: "cli".to_string(),
                    delivered: true,
                    defer_reason: None,
                    direct_reply: Some("Asked round 2".into()),
                    token_usage: None,
                });
            }

            let resp = http
                .post(format!("{base_url}/api/v1/goals/tasks/{resolved_task_id}/report"))
                .bearer_auth(&self.peer_token)
                .header("x-flock-peer", "claude")
                .json(&GoalTaskReportRequest {
                    handoff: None,
                    status: GoalTaskStatus::Done,
                    from_peer: Some("claude".into()),
                    session_id: Some("cli-multi-1".into()),
                    summary: Some("All rounds complete".into()),
                    question: None,
                })
                .send()
                .await
                .unwrap();
            assert_eq!(resp.status().as_u16(), 200, "{}", resp.text().await.unwrap());
            Ok(AdapterDispatchOutcome {
                actual_session_id: "cli-multi-1".to_string(),
                channel: "cli".to_string(),
                delivered: true,
                defer_reason: None,
                direct_reply: Some("Done".into()),
                token_usage: None,
            })
        }
    }

    let base_url_slot = Arc::new(StdMutex::new(String::new()));
    let turn_count = Arc::new(AtomicUsize::new(0));
    let dispatches = Arc::new(StdMutex::new(Vec::new()));
    let win_dir = tempfile::tempdir().unwrap();
    let win_store = FlockStore::open(win_dir.path()).unwrap();
    let win_peer_token = "win-multi-peer-tok".to_string();
    let win_admin_token = "win-multi-admin-tok".to_string();
    let mut win_state = HubState::with_tokens(win_store, Some(win_peer_token.clone()), Some(win_admin_token.clone()));
    Arc::get_mut(&mut win_state).unwrap().runtime_adapters.insert(
        HarnessKind::Claude,
        Arc::new(MultiRoundCliAdapter {
            base_url: Arc::clone(&base_url_slot),
            peer_token: win_peer_token,
            turn_count: Arc::clone(&turn_count),
            dispatches: Arc::clone(&dispatches),
            last_task_id: Arc::new(StdMutex::new(None)),
        }),
    );
    let win_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let win_addr = win_listener.local_addr().unwrap();
    let win_base_url = format!("http://{win_addr}");
    *base_url_slot.lock().unwrap() = win_base_url.clone();
    let win_app = flock_hub::build_router(Arc::clone(&win_state))
        .into_make_service_with_connect_info::<std::net::SocketAddr>();
    let win_srv = tokio::spawn(async move {
        let _ = axum::serve(win_listener, win_app).await;
    });

    let node_mac = start_federated_node("mac-multi-ans", None).await;
    let http = reqwest::Client::new();
    enable_federation(
        &http,
        &node_mac,
        FederationListenMode::LoopbackOnly,
        false,
        Some(&node_mac.base_url),
        vec![],
        true,
        true,
    )
    .await;
    http.put(format!("{win_base_url}/api/v1/federation/config"))
        .bearer_auth(&win_admin_token)
        .json(&json!({
            "enabled": true,
            "listen_mode": "loopback_only",
            "allow_any_proxy_host": false,
            "public_url": win_base_url,
            "allowed_hosts": [],
            "udp_discovery_enabled": false,
            "allow_remote_verify_cmd": false
        }))
        .send()
        .await
        .unwrap();
    let mac_node_id = node_mac.state.federation.config_snapshot().await.node_id;
    let tok_res: Value = http
        .post(format!("{win_base_url}/api/v1/federation/tokens"))
        .bearer_auth(&win_admin_token)
        .json(&json!({ "label": "mac-multi", "remote_node_id": mac_node_id, "preset": "full" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let win_fed_tok = tok_res["token"].as_str().unwrap().to_string();

    let add_hub: Value = http
        .post(format!("{}/api/v1/federation/hubs", node_mac.base_url))
        .bearer_auth(&node_mac.admin_token)
        .json(&json!({
            "display_name": "WinMulti",
            "url": win_base_url,
            "auth_token": win_fed_tok,
            "peer_prefix": "win",
            "auto_sync_peers": true
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let hub_id = add_hub["id"].as_str().unwrap().to_string();
    let _ = http
        .post(format!("{}/api/v1/federation/hubs/{hub_id}/sync", node_mac.base_url))
        .bearer_auth(&node_mac.admin_token)
        .send()
        .await
        .unwrap();
    assert!(wait_until(Duration::from_secs(5), || async {
        let peers: Vec<Value> = http
            .get(format!("{}/api/v1/peers", node_mac.base_url))
            .bearer_auth(&node_mac.admin_token)
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        peers.iter().any(|p| p["id"] == "win:claude" && p["online"] == true)
    }).await);

    let win_ws_dir = win_dir.path().join("repo");
    std::fs::create_dir_all(&win_ws_dir).unwrap();
    let goal_res: Value = http
        .post(format!("{}/api/v1/goals", node_mac.base_url))
        .bearer_auth(&node_mac.admin_token)
        .json(&CreateGoalRequest {
            title: "Multi-round answer guard".into(),
            description: "Reject premature and duplicate goal_answer".into(),
            acceptance: None,
            workspace_path: node_mac._dir.path().to_string_lossy().to_string(),
            from_peer: Some("human".into()),
            from_session: None,
            callback_mode: Default::default(),
            lease_timeout_secs: Some(300),
            parent_goal_id: None,
            parent_task_id: None,
            tasks: vec![GoalTaskInput {
                loop_config: None,
                key: "t1".into(),
                title: "Multi-round".into(),
                instruction: "Ask twice".into(),
                assignee_peer: "win:claude".into(),
                blocked_by: vec![],
                workspace_path: Some(win_ws_dir.to_string_lossy().to_string()),
                lock_key: None,
                verify_cmd: None,
                model: None,
                projection: None,
            }],
        })
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let goal_id = goal_res["goal"]["id"].as_str().unwrap().to_string();
    let task_id = goal_res["tasks"][0]["id"].as_str().unwrap().to_string();

    // Wait until inbound task row exists on Win (while Turn 1 is still sleeping 250ms before needs_input)
    assert!(wait_until(Duration::from_secs(5), || async {
        win_state.store.get_federation_inbound_task(&task_id).unwrap().is_some()
    }).await);

    // 1. Premature goal_answer before needs_input must be rejected (400 InvalidRequest)
    let premature = http
        .post(format!("{win_base_url}/api/v1/federation/goals/answer"))
        .bearer_auth(&win_fed_tok)
        .json(&FederationGoalAnswerRequest {
            task_id: task_id.clone(),
            target_peer_id: "claude".into(),
            answer_text: "Too early".into(),
            model: None,
            worker_session_id: None,
        })
        .send()
        .await
        .unwrap();
    assert_eq!(premature.status().as_u16(), 400);

    // Wait for Round 1 needs_input on both Win and Mac
    assert!(wait_until(Duration::from_secs(5), || async {
        let g: Value = http
            .get(format!("{}/api/v1/goals/{}", node_mac.base_url, goal_id))
            .bearer_auth(&node_mac.admin_token)
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        g["tasks"][0]["status"] == "needs_input"
            && win_state
                .store
                .get_federation_inbound_task(&task_id)
                .unwrap()
                .is_some_and(|t| t.awaiting_input)
    }).await);

    // 2. Answer Round 1 via Mac control -> Win accepts (200) while Turn 1 is still exiting
    //    and awaiting_input remains true in Win DB; duplicate goal_answer on Win must be 400.
    let ans1 = http
        .post(format!("{}/api/v1/goals/{}/control", node_mac.base_url, goal_id))
        .bearer_auth(&node_mac.admin_token)
        .json(&GoalControlRequest {
            action: "answer".into(),
            task_id: Some(task_id.clone()),
            text: Some("Round 1 answer".into()),
            from_peer: Some("human".into()),
        })
        .send()
        .await
        .unwrap();
    assert_eq!(ans1.status().as_u16(), 200);
    assert!(
        wait_until(Duration::from_secs(3), || async {
            win_state.federation.active_inbound_task_count(&task_id) == 2
        })
        .await,
        "Turn 2 should be queued waiting on Turn 1 after Mac forwards goal_answer"
    );
    assert!(
        win_state
            .store
            .get_federation_inbound_task(&task_id)
            .unwrap()
            .is_some_and(|t| t.awaiting_input),
        "awaiting_input must remain true in DB while Turn 1 is exiting"
    );
    let dup1 = http
        .post(format!("{win_base_url}/api/v1/federation/goals/answer"))
        .bearer_auth(&win_fed_tok)
        .json(&FederationGoalAnswerRequest {
            task_id: task_id.clone(),
            target_peer_id: "claude".into(),
            answer_text: "Duplicate round 1 answer".into(),
            model: None,
            worker_session_id: Some("cli-multi-1".into()),
        })
        .send()
        .await
        .unwrap();
    assert_eq!(dup1.status().as_u16(), 400);

    // Wait for Round 2 needs_input on both Win and Mac (proves Turn 1 was not corrupted and Turn 2 ran)
    assert!(wait_until(Duration::from_secs(5), || async {
        let g: Value = http
            .get(format!("{}/api/v1/goals/{}", node_mac.base_url, goal_id))
            .bearer_auth(&node_mac.admin_token)
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        turn_count.load(Ordering::SeqCst) == 2
            && g["tasks"][0]["status"] == "needs_input"
            && g["tasks"][0]["question"] == "Round 2 question?"
            && win_state
                .store
                .get_federation_inbound_task(&task_id)
                .unwrap()
                .is_some_and(|t| t.awaiting_input)
    }).await);

    // 3. Round 2 answer via Mac control succeeds because NeedsInput cleared the claim on Win
    let r_round2 = http
        .post(format!("{}/api/v1/goals/{}/control", node_mac.base_url, goal_id))
        .bearer_auth(&node_mac.admin_token)
        .json(&GoalControlRequest {
            action: "answer".into(),
            task_id: Some(task_id.clone()),
            text: Some("Round 2 answer".into()),
            from_peer: Some("human".into()),
        })
        .send()
        .await
        .unwrap();
    assert_eq!(r_round2.status().as_u16(), 200);

    assert!(wait_until(Duration::from_secs(5), || async {
        let g: Value = http
            .get(format!("{}/api/v1/goals/{}", node_mac.base_url, goal_id))
            .bearer_auth(&node_mac.admin_token)
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        g["goal"]["status"] == "completed" && g["tasks"][0]["status"] == "done"
    }).await);
    assert_eq!(turn_count.load(Ordering::SeqCst), 3);
    finish_goal_worker(&win_state, win_srv, &[&task_id]).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn inbound_dispatch_aborts_prior_turn_before_upsert_and_guards_stale_report() {
    use flock_core::{
        AdapterCapabilities, AdapterDispatchOutcome, AdapterDispatchRequest,
        AdapterRoutingContext, FederationGoalDispatchRequest, FederationInboundTask,
        HarnessKind, HarnessRuntimeAdapter, PeerProfile, SessionFilter,
    };
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    struct HangingTurnAdapter {
        attempt_count: Arc<AtomicUsize>,
        attempt1_aborted: Arc<AtomicBool>,
    }

    struct AbortFlag {
        flag: Arc<AtomicBool>,
        done: bool,
    }
    impl Drop for AbortFlag {
        fn drop(&mut self) {
            if !self.done {
                self.flag.store(true, Ordering::SeqCst);
            }
        }
    }

    #[async_trait::async_trait]
    impl HarnessRuntimeAdapter for HangingTurnAdapter {
        fn kind(&self) -> HarnessKind {
            HarnessKind::Claude
        }
        fn capabilities(&self) -> AdapterCapabilities {
            AdapterCapabilities {
                supports_cli: true,
                ..Default::default()
            }
        }
        async fn is_online(&self, _peer: &PeerProfile) -> bool {
            true
        }
        async fn list_sessions(
            &self,
            _peer: &PeerProfile,
            _filter: &SessionFilter,
        ) -> flock_core::Result<Vec<SessionRef>> {
            Ok(vec![])
        }
        async fn resolve_auto_session(
            &self,
            _peer: &PeerProfile,
            _ctx: &AdapterRoutingContext,
        ) -> flock_core::Result<Option<String>> {
            Ok(None)
        }
        async fn refresh_session_states(
            &self,
            _peer: &PeerProfile,
            _session_ids: &[String],
        ) -> flock_core::Result<Vec<SessionRef>> {
            Ok(vec![])
        }
        async fn is_session_idle(&self, _peer: &PeerProfile, _session_key: &str) -> flock_core::Result<bool> {
            Ok(true)
        }
        async fn dispatch(
            &self,
            _req: AdapterDispatchRequest,
        ) -> flock_core::Result<AdapterDispatchOutcome> {
            let n = self.attempt_count.fetch_add(1, Ordering::SeqCst) + 1;
            if n == 1 {
                let _af = AbortFlag {
                    flag: Arc::clone(&self.attempt1_aborted),
                    done: false,
                };
                tokio::time::sleep(Duration::from_secs(30)).await;
            }
            tokio::time::sleep(Duration::from_secs(5)).await;
            Ok(AdapterDispatchOutcome {
                actual_session_id: format!("sess-{n}"),
                channel: "cli".to_string(),
                delivered: true,
                defer_reason: None,
                direct_reply: None,
                token_usage: None,
            })
        }
    }

    let dir = tempfile::tempdir().unwrap();
    let ws = dir.path().join("ws");
    std::fs::create_dir_all(&ws).unwrap();
    let store = FlockStore::open(dir.path()).unwrap();
    let mut state = HubState::new(store);
    let attempt_count = Arc::new(AtomicUsize::new(0));
    let attempt1_aborted = Arc::new(AtomicBool::new(false));
    Arc::get_mut(&mut state).unwrap().runtime_adapters.insert(
        HarnessKind::Claude,
        Arc::new(HangingTurnAdapter {
            attempt_count: Arc::clone(&attempt_count),
            attempt1_aborted: Arc::clone(&attempt1_aborted),
        }),
    );
    state
        .federation
        .update_config(flock_core::UpdateFederationConfigRequest {
            enabled: Some(true),
            ..Default::default()
        })
        .await
        .unwrap();

    let req1 = FederationGoalDispatchRequest {
        model: None,
        origin_node_id: "origin-1".into(),
        origin_goal_id: "goal-1".into(),
        origin_room_id: "room-1".into(),
        origin_callback_url: None,
        origin_callback_token: None,
        target_peer_id: "claude".into(),
        task_id: "gtask-race-1".into(),
        task_key: "t1".into(),
        task_title: "Attempt 1".into(),
        workspace_path: ws.to_string_lossy().to_string(),
        prompt_text: "Run 1".into(),
        lease_timeout_secs: 300,
        verify_cmd: None,
        projection: None,
    };
    flock_hub::federation::handle_federation_rpc(
        &state,
        true,
        flock_hub::federation::FederationCallerContext {
            token_id: None,
            verified_node_id: Some("origin-1"),
            scopes: None,
        },
        "goal_dispatch",
        serde_json::to_value(&req1).unwrap(),
    )
    .await
    .unwrap();
    assert!(wait_until(Duration::from_secs(3), || async {
        attempt_count.load(Ordering::SeqCst) == 1
    }).await);
    let stale_snapshot: FederationInboundTask = state
        .store
        .get_federation_inbound_task("gtask-race-1")
        .unwrap()
        .unwrap();

    // Dispatch Attempt 2 for the same task_id -> must abort Attempt 1 BEFORE upserting Attempt 2
    tokio::time::sleep(Duration::from_millis(5)).await;
    let req2 = FederationGoalDispatchRequest {
        task_title: "Attempt 2".into(),
        prompt_text: "Run 2".into(),
        ..req1
    };
    flock_hub::federation::handle_federation_rpc(
        &state,
        true,
        flock_hub::federation::FederationCallerContext {
            token_id: None,
            verified_node_id: Some("origin-1"),
            scopes: None,
        },
        "goal_dispatch",
        serde_json::to_value(&req2).unwrap(),
    )
    .await
    .unwrap();
    assert!(attempt1_aborted.load(Ordering::SeqCst));
    assert!(state.store.get_federation_inbound_task("gtask-race-1").unwrap().is_some());

    // A stale forward_inbound_goal_report using Attempt 1's snapshot must be ignored cleanly
    // without deleting Attempt 2's inbound row.
    flock_hub::federation::forward_inbound_goal_report(
        &state,
        &flock_hub::goal::CallerIdentity::Peer("claude".into()),
        &stale_snapshot,
        GoalTaskReportRequest {
            handoff: None,
            status: GoalTaskStatus::Done,
            from_peer: Some("claude".into()),
            session_id: Some("sess-1".into()),
            summary: Some("Stale done".into()),
            question: None,
        },
    )
    .await
    .unwrap();
    assert!(
        state
            .store
            .get_federation_inbound_task("gtask-race-1")
            .unwrap()
            .is_some(),
        "stale report from superseded attempt must NOT delete Attempt 2 inbound row"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn federated_sessiongraph_touched_default_50_zero_limit_and_global_offset_pagination() {
    use axum::{extract::State, routing::any, Router};
    use flock_core::FederationFrame;
    use flock_sessiongraph::SessionGraphQuery;
    use std::sync::atomic::Ordering;

    #[derive(Clone)]
    struct MockPagedState {
        last_remote_query: Arc<StdMutex<Option<SessionGraphQuery>>>,
        remote_count: usize,
    }

    async fn mock_ws(
        ws: axum::extract::ws::WebSocketUpgrade,
        State(st): State<MockPagedState>,
    ) -> impl axum::response::IntoResponse {
        use axum::extract::ws::Message as AxumWsMsg;
        ws.on_upgrade(move |mut socket| async move {
            if let Some(Ok(AxumWsMsg::Text(txt))) = socket.recv().await
                && let Ok(FederationFrame::Hello { .. }) = serde_json::from_str(&txt)
            {
                let hello = FederationFrame::Hello {
                    node_id: "win-paged-node".into(),
                    display_name: "WinPaged".into(),
                    os: "windows".into(),
                    version: "0.2.11".into(),
                    callback_url: None,
                    local_peers: vec![],
                };
                let _ = socket
                    .send(AxumWsMsg::Text(serde_json::to_string(&hello).unwrap().into()))
                    .await;
            }
            while let Some(Ok(AxumWsMsg::Text(txt))) = socket.next().await {
                if let Ok(FederationFrame::RpcRequest { rpc_id, params, .. }) =
                    serde_json::from_str::<FederationFrame>(&txt)
                {
                    let q: SessionGraphQuery = serde_json::from_value(params).unwrap();
                    *st.last_remote_query.lock().unwrap() = Some(q.clone());
                    let limit = q.limit.unwrap_or(50);
                    let offset = q.offset.unwrap_or(0);
                    let files: Vec<Value> = if limit == 0 {
                        Vec::new()
                    } else {
                        (0..st.remote_count)
                            .map(|i| {
                                json!({
                                    "path": format!("remote/file-{i:02}.rs"),
                                    "count": 1,
                                    "lastAt": 2000 - (i as i64) * 10,
                                    "sessionIds": ["win-s1"],
                                    "tools": ["edit_file"]
                                })
                            })
                            .skip(offset)
                            .take(limit)
                            .collect()
                    };
                    let truncated = st.remote_count > offset.saturating_add(files.len());
                    let resp = FederationFrame::RpcResponse {
                        rpc_id,
                        ok: true,
                        result: Some(json!({
                            "operation": "touched",
                            "files": files,
                            "total": st.remote_count,
                            "truncated": truncated,
                        })),
                        error: None,
                    };
                    let _ = socket
                        .send(AxumWsMsg::Text(serde_json::to_string(&resp).unwrap().into()))
                        .await;
                }
            }
        })
    }

    let mock_st = MockPagedState {
        last_remote_query: Arc::new(StdMutex::new(None)),
        remote_count: 60,
    };
    let app = Router::new()
        .route("/ws/federation", any(mock_ws))
        .with_state(mock_st.clone());
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let mock_addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    let sg_dir = tempfile::tempdir().unwrap();
    let agy_root = sg_dir.path().join("agy");
    let logs = agy_root.join("mac-s1").join(".system_generated").join("logs");
    std::fs::create_dir_all(&logs).unwrap();
    let mut jsonl = String::new();
    for i in 0..5 {
        jsonl.push_str(&format!(
            "{{\"step_index\":{i},\"type\":\"TOOL_CALL\",\"created_at\":\"2026-12-10T10:0{i}:00Z\",\"tool_name\":\"edit_file\",\"tool_input\":{{\"path\":\"local/file-{i}.rs\"}}}}\n"
        ));
    }
    std::fs::write(logs.join("transcript.jsonl"), jsonl).unwrap();

    let node_mac = start_federated_node("mac-touched-page", Some(("antigravity", agy_root))).await;
    let http = reqwest::Client::new();
    let idx = http
        .post(format!("{}/api/v1/sessiongraph/query", node_mac.base_url))
        .bearer_auth(&node_mac.admin_token)
        .json(&json!({ "operation": "index", "force": true }))
        .send()
        .await
        .unwrap();
    assert!(idx.status().is_success());

    let add_hub: Value = http
        .post(format!("{}/api/v1/federation/hubs", node_mac.base_url))
        .bearer_auth(&node_mac.admin_token)
        .json(&json!({
            "display_name": "WinPaged",
            "url": format!("http://127.0.0.1:{}", mock_addr.port()),
            "auth_token": "flk_fed_win_paged",
            "peer_prefix": "win",
            "auto_sync_peers": false
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let hub_id = add_hub["id"].as_str().unwrap().to_string();
    assert!(wait_until(Duration::from_secs(5), || async {
        let hub = node_mac.state.store.get_remote_hub(&hub_id).unwrap().unwrap();
        node_mac.state.federation.get_active_conn_for_hub(&hub).await.is_some()
    }).await);

    // 1. Default limit for `touched` is 50 (not 25)
    let default_res = node_mac
        .state
        .federation
        .query_federated_sessiongraph(
            &node_mac.state,
            SessionGraphQuery {
                operation: Some("touched".into()),
                ..Default::default()
            },
            None,
        )
        .await
        .unwrap();
    assert_eq!(default_res["files"].as_array().unwrap().len(), 50);
    assert_eq!(default_res["truncated"], json!(true));

    // 2. limit: Some(0) returns empty list without clamping 0 -> 1
    let zero_res = node_mac
        .state
        .federation
        .query_federated_sessiongraph(
            &node_mac.state,
            SessionGraphQuery {
                operation: Some("touched".into()),
                limit: Some(0),
                ..Default::default()
            },
            None,
        )
        .await
        .unwrap();
    assert_eq!(zero_res["files"].as_array().unwrap().len(), 0);
    assert_eq!(zero_res["truncated"], json!(true));

    // 3. Fetch a full candidate page per node before ranking and paginating globally.
    let paged_res = node_mac
        .state
        .federation
        .query_federated_sessiongraph(
            &node_mac.state,
            SessionGraphQuery {
                operation: Some("touched".into()),
                offset: Some(3),
                limit: Some(4),
                ..Default::default()
            },
            None,
        )
        .await
        .unwrap();
    let sent_q = mock_st.last_remote_query.lock().unwrap().clone().unwrap();
    assert_eq!(sent_q.offset, Some(0));
    assert_eq!(sent_q.limit, Some(200));
    assert_eq!(paged_res["files"].as_array().unwrap().len(), 4);
    assert_eq!(paged_res["files"].as_array().unwrap(), &default_res["files"].as_array().unwrap()[3..7]);
    assert_eq!(paged_res["truncated"], json!(true));
    let _ = Ordering::SeqCst;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn rpc_to_hub_and_work_record_preserve_http_fallback_error_variants() {
    use axum::{extract::State, http::StatusCode, response::IntoResponse, routing::{any, get, post}, Json, Router};
    use flock_core::{FederationFrame, FlockError};

    #[derive(Clone)]
    struct ErrFallbackState {
        status_code: Arc<StdMutex<StatusCode>>,
    }

    async fn mock_ws(ws: axum::extract::ws::WebSocketUpgrade) -> impl axum::response::IntoResponse {
        use axum::extract::ws::Message as AxumWsMsg;
        ws.on_upgrade(|mut socket| async move {
            if let Some(Ok(AxumWsMsg::Text(txt))) = socket.recv().await
                && let Ok(FederationFrame::Hello { .. }) = serde_json::from_str(&txt)
            {
                let hello = FederationFrame::Hello {
                    node_id: "win-err-node".into(),
                    display_name: "WinErr".into(),
                    os: "windows".into(),
                    version: "0.2.11".into(),
                    callback_url: None,
                    local_peers: vec![],
                };
                let _ = socket
                    .send(AxumWsMsg::Text(serde_json::to_string(&hello).unwrap().into()))
                    .await;
            }
            // Drop socket immediately when first RPC arrives -> Transport failure
            let _ = socket.next().await;
        })
    }

    async fn mock_http_err(State(st): State<ErrFallbackState>) -> impl IntoResponse {
        let code = *st.status_code.lock().unwrap();
        (code, Json(json!({ "error": format!("http status {}", code.as_u16()) })))
    }

    let fb_state = ErrFallbackState {
        status_code: Arc::new(StdMutex::new(StatusCode::NOT_FOUND)),
    };
    let app = Router::new()
        .route("/ws/federation", any(mock_ws))
        .route("/api/v1/federation/sessiongraph/query", post(mock_http_err))
        .route("/api/v1/federation/work-record", get(mock_http_err))
        .with_state(fb_state.clone());
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    let node_mac = start_federated_node("mac-err-fb", None).await;
    let http = reqwest::Client::new();
    let add_hub: Value = http
        .post(format!("{}/api/v1/federation/hubs", node_mac.base_url))
        .bearer_auth(&node_mac.admin_token)
        .json(&json!({
            "display_name": "WinErr",
            "url": format!("http://127.0.0.1:{}", addr.port()),
            "auth_token": "flk_fed_err",
            "peer_prefix": "win",
            "auto_sync_peers": false
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let hub_id = add_hub["id"].as_str().unwrap().to_string();
    let hub = node_mac.state.store.get_remote_hub(&hub_id).unwrap().unwrap();
    assert!(wait_until(Duration::from_secs(5), || async {
        node_mac.state.federation.get_active_conn_for_hub(&hub).await.is_some()
    }).await);

    // 1. WS disconnects -> HTTP 404 NotFound is preserved as FlockError::NotFound with WS context
    let err_404 = node_mac
        .state
        .federation
        .rpc_to_hub(
            &node_mac.state,
            &hub,
            "sessiongraph_query",
            "/api/v1/federation/sessiongraph/query",
            &json!({ "operation": "status" }),
            Duration::from_secs(3),
        )
        .await
        .unwrap_err();
    assert!(
        matches!(err_404, FlockError::NotFound(ref m) if m.contains("WS RPC failed")),
        "expected FlockError::NotFound with WS context, got: {err_404:?}"
    );

    // 2. HTTP 403 PermissionDenied preserved
    *fb_state.status_code.lock().unwrap() = StatusCode::FORBIDDEN;
    let err_403 = node_mac
        .state
        .federation
        .rpc_to_hub(
            &node_mac.state,
            &hub,
            "sessiongraph_query",
            "/api/v1/federation/sessiongraph/query",
            &json!({ "operation": "status" }),
            Duration::from_secs(3),
        )
        .await
        .unwrap_err();
    assert!(matches!(err_403, FlockError::PermissionDenied(_)));

    // 3. HTTP 400 InvalidRequest preserved on fetch_remote_work_record (after WS disconnect / no WS)
    *fb_state.status_code.lock().unwrap() = StatusCode::BAD_REQUEST;
    let wr_400 = node_mac
        .state
        .federation
        .fetch_remote_work_record(&node_mac.state, &hub.id, None, "sess-1", None, None)
        .await
        .unwrap_err();
    assert!(matches!(wr_400, FlockError::InvalidRequest(_)));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn inbound_dsh_cli_only_skips_30s_idle_wait() {
    use flock_core::{
        AdapterCapabilities, AdapterDispatchOutcome, AdapterDispatchRequest,
        AdapterRoutingContext, DispatchPreference, FederationGoalDispatchRequest, FlockError,
        HarnessKind, HarnessRuntimeAdapter, PeerProfile, SessionFilter,
    };
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct OfflineDshAdapter {
        idle_checks: Arc<AtomicUsize>,
        dispatched: Arc<AtomicUsize>,
    }

    #[async_trait::async_trait]
    impl HarnessRuntimeAdapter for OfflineDshAdapter {
        fn kind(&self) -> HarnessKind {
            HarnessKind::DshDesktop
        }
        fn capabilities(&self) -> AdapterCapabilities {
            AdapterCapabilities::default()
        }
        async fn is_online(&self, _peer: &PeerProfile) -> bool {
            false
        }
        async fn list_sessions(
            &self,
            _peer: &PeerProfile,
            _filter: &SessionFilter,
        ) -> flock_core::Result<Vec<SessionRef>> {
            Ok(vec![])
        }
        async fn resolve_auto_session(
            &self,
            _peer: &PeerProfile,
            _ctx: &AdapterRoutingContext,
        ) -> flock_core::Result<Option<String>> {
            Ok(None)
        }
        async fn refresh_session_states(
            &self,
            _peer: &PeerProfile,
            _session_ids: &[String],
        ) -> flock_core::Result<Vec<SessionRef>> {
            Ok(vec![])
        }
        async fn is_session_idle(&self, _peer: &PeerProfile, _session_key: &str) -> flock_core::Result<bool> {
            self.idle_checks.fetch_add(1, Ordering::SeqCst);
            Ok(false)
        }
        async fn dispatch(
            &self,
            _req: AdapterDispatchRequest,
        ) -> flock_core::Result<AdapterDispatchOutcome> {
            self.dispatched.fetch_add(1, Ordering::SeqCst);
            Err(FlockError::Internal("dsh cli_only fail-fast".into()))
        }
    }

    let dir = tempfile::tempdir().unwrap();
    let ws = dir.path().join("ws");
    std::fs::create_dir_all(&ws).unwrap();
    let store = FlockStore::open(dir.path()).unwrap();
    let mut state = HubState::new(store);
    let mut dsh = state.store.resolve_peer("dsh").unwrap().unwrap();
    dsh.permissions.dispatch_preference = DispatchPreference::CliOnly;
    state.store.upsert_peer(&dsh).unwrap();

    let idle_checks = Arc::new(AtomicUsize::new(0));
    let dispatched = Arc::new(AtomicUsize::new(0));
    Arc::get_mut(&mut state).unwrap().runtime_adapters.insert(
        HarnessKind::DshDesktop,
        Arc::new(OfflineDshAdapter {
            idle_checks: Arc::clone(&idle_checks),
            dispatched: Arc::clone(&dispatched),
        }),
    );
    state
        .federation
        .update_config(flock_core::UpdateFederationConfigRequest {
            enabled: Some(true),
            ..Default::default()
        })
        .await
        .unwrap();

    let started = std::time::Instant::now();
    let req = FederationGoalDispatchRequest {
        model: None,
        origin_node_id: "origin-1".into(),
        origin_goal_id: "goal-1".into(),
        origin_room_id: "room-1".into(),
        origin_callback_url: None,
        origin_callback_token: None,
        target_peer_id: "dsh".into(),
        task_id: "gtask-dsh-clionly".into(),
        task_key: "t1".into(),
        task_title: "DSH CliOnly".into(),
        workspace_path: ws.to_string_lossy().to_string(),
        prompt_text: "Fail fast".into(),
        lease_timeout_secs: 300,
        verify_cmd: None,
        projection: None,
    };
    flock_hub::federation::handle_federation_rpc(
        &state,
        true,
        flock_hub::federation::FederationCallerContext {
            token_id: None,
            verified_node_id: Some("origin-1"),
            scopes: None,
        },
        "goal_dispatch",
        serde_json::to_value(&req).unwrap(),
    )
    .await
    .unwrap();

    assert!(wait_until(Duration::from_secs(3), || async {
        dispatched.load(Ordering::SeqCst) == 1
            && state
                .store
                .get_federation_inbound_task("gtask-dsh-clionly")
                .unwrap()
                .is_none()
    }).await);
    assert!(started.elapsed() < Duration::from_secs(3));
    assert_eq!(idle_checks.load(Ordering::SeqCst), 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn federated_list_sessions_forwards_filter_without_double_offset() {
    let node_mac = start_federated_node("mac-ls-flt", None).await;
    let node_win = start_federated_node("win-ls-flt", None).await;
    let http = reqwest::Client::new();

    enable_federation(
        &http,
        &node_win,
        FederationListenMode::LoopbackOnly,
        false,
        Some(&node_win.base_url),
        vec![],
        false,
        false,
    )
    .await;

    let base_ts = now_unix_secs();
    let (_win_ws_tx, _win_inj) = connect_mock_adapter_with_sessions(
        &format!("ws://127.0.0.1:{}", node_win.addr.port()),
        &node_win.peer_token,
        "dsh",
        vec![
            SessionRef {
                peer_id: "dsh".into(),
                session_id: "sess-4".into(),
                title: Some("Newest".into()),
                workspace_path: Some("C:\\repo".into()),
                run_state: RunState::Idle,
                summary: None,
                updated_at: base_ts + 40,
            
                stalled: false,
                busy_since: None,
            },
            SessionRef {
                peer_id: "dsh".into(),
                session_id: "sess-3".into(),
                title: Some("Second".into()),
                workspace_path: Some("C:\\repo".into()),
                run_state: RunState::Idle,
                summary: None,
                updated_at: base_ts + 30,
            
                stalled: false,
                busy_since: None,
            },
            SessionRef {
                peer_id: "dsh".into(),
                session_id: "sess-2".into(),
                title: Some("Third".into()),
                workspace_path: Some("C:\\repo".into()),
                run_state: RunState::Idle,
                summary: None,
                updated_at: base_ts + 20,
            
                stalled: false,
                busy_since: None,
            },
            SessionRef {
                peer_id: "dsh".into(),
                session_id: "sess-1".into(),
                title: Some("Oldest".into()),
                workspace_path: Some("C:\\repo".into()),
                run_state: RunState::Idle,
                summary: None,
                updated_at: base_ts + 10,
            
                stalled: false,
                busy_since: None,
            },
        ],
    )
    .await;

    let mac_node_id = node_mac.state.federation.config_snapshot().await.node_id;
    let tok_res: Value = http
        .post(format!("{}/api/v1/federation/tokens", node_win.base_url))
        .bearer_auth(&node_win.admin_token)
        .json(&json!({ "label": "mac-ls", "remote_node_id": mac_node_id, "preset": "full" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let win_tok = tok_res["token"].as_str().unwrap().to_string();

    http.post(format!("{}/api/v1/federation/hubs", node_mac.base_url))
        .bearer_auth(&node_mac.admin_token)
        .json(&json!({
            "display_name": "WinLs",
            "url": node_win.base_url,
            "auth_token": win_tok,
            "peer_prefix": "win",
            "auto_sync_peers": true
        }))
        .send()
        .await
        .unwrap();

    assert!(
        wait_until(Duration::from_secs(5), || async {
            node_mac.state.store.get_peer("win:dsh").unwrap().is_some()
        })
        .await
    );

    let page = node_mac
        .state
        .list_sessions_filtered_for_peer(
            "win:dsh",
            &flock_core::SessionFilter {
                limit: Some(2),
                offset: Some(1),
                ..Default::default()
            },
        )
        .await
        .expect("federated list_sessions should forward filter cleanly");
    let ids: Vec<&str> = page.iter().map(|s| s.session_id.as_str()).collect();
    assert_eq!(ids, vec!["sess-3", "sess-2"]);
    assert!(page.iter().all(|s| s.peer_id == "win:dsh"));
}

async fn enable_iroh_local_direct(node: &TestNode, name: &str, allow_pairing: bool) -> String {
    node.state
        .federation
        .update_config(flock_core::UpdateFederationConfigRequest {
            display_name: Some(name.to_string()),
            enabled: Some(true),
            listen_mode: Some(FederationListenMode::LoopbackOnly),
            allow_lan_pairing: Some(allow_pairing),
            iroh_enabled: Some(true),
            iroh_relay_mode: Some(flock_core::IrohRelayMode::Disabled),
            ..Default::default()
        })
        .await
        .unwrap();
    module_fixture::enable(&node.state, flock_core::ModuleId::Iroh).await;
    node.state.federation.iroh.reconcile(&node.state).await;
    assert!(
        wait_until(Duration::from_secs(5), || async {
            node.state.federation.iroh.local_direct_iroh_url().await.is_some()
        })
        .await,
        "iroh endpoint for {name} failed to bind local direct address: {:?}",
        node.state.federation.iroh.last_error_snapshot().await,
    );
    node.state
        .federation
        .iroh
        .local_direct_iroh_url()
        .await
        .expect("local direct iroh URL must exist")
}

#[tokio::test]
async fn iroh_federation_auth_rejects_invalid_token_and_disabled_node() {
    let node_a = start_federated_node("iroh-auth-a", None).await;
    let node_b = start_federated_node("iroh-auth-b", None).await;

    // Zero-Interference / Privacy: when federation is disabled, iroh endpoint must stay offline.
    node_b.state.federation.iroh.reconcile(&node_b.state).await;
    let status_off = node_b
        .state
        .federation
        .build_status_response(&node_b.state)
        .await
        .unwrap();
    assert!(!status_off.iroh_online, "iroh must stay offline while federation is disabled");

    let _a_url = enable_iroh_local_direct(&node_a, "NodeA", false).await;
    let b_url = enable_iroh_local_direct(&node_b, "NodeB", false).await;

    let valid_tok = node_b
        .state
        .federation
        .create_inbound_token(flock_core::CreateFederationTokenRequest {
            label: "node-a".to_string(),
            remote_node_id: None,
            scopes: None,
            preset: Some("full".to_string()),
        })
        .await
        .unwrap()
        .token;

    // 1. Wrong bearer token must be rejected during mandatory first-frame Auth handshake.
    let bad_err = node_a
        .state
        .federation
        .iroh
        .dial_federation_link(&node_a.state, &b_url, "flk_fed_wrong_token")
        .await
        .err()
        .expect("wrong token must be rejected");
    assert!(
        matches!(bad_err, flock_core::FlockError::PermissionDenied(_)),
        "expected PermissionDenied for bad token, got {bad_err:?}"
    );

    // 2. Valid token must succeed.
    let (conn_url, _transport) = node_a
        .state
        .federation
        .iroh
        .dial_federation_link(&node_a.state, &b_url, &valid_tok)
        .await
        .expect("valid token should authenticate over iroh");
    assert!(conn_url.starts_with("iroh://"));

    // 3. Disabling federation must tear down the iroh endpoint cleanly.
    node_b
        .state
        .federation
        .update_config(flock_core::UpdateFederationConfigRequest {
            enabled: Some(false),
            ..Default::default()
        })
        .await
        .unwrap();
    node_b.state.federation.iroh.reconcile(&node_b.state).await;
    let status_after = node_b
        .state
        .federation
        .build_status_response(&node_b.state)
        .await
        .unwrap();
    assert!(!status_after.iroh_online, "iroh must shut down when federation is disabled");
}

#[tokio::test]
async fn iroh_federation_rpc_list_sessions_probe_and_dispatch_e2e() {
    let node_mac = start_federated_node("iroh-rpc-mac", None).await;
    let node_win = start_federated_node("iroh-rpc-win", None).await;
    let http = reqwest::Client::new();

    let _mac_iroh = enable_iroh_local_direct(&node_mac, "MacIroh", false).await;
    let win_iroh = enable_iroh_local_direct(&node_win, "WinIroh", false).await;

    let base_ts = now_unix_secs();
    let (_win_ws_tx, win_inj) = connect_mock_adapter_with_sessions(
        &format!("ws://127.0.0.1:{}", node_win.addr.port()),
        &node_win.peer_token,
        "dsh",
        vec![
            SessionRef {
                peer_id: "dsh".into(),
                session_id: "iroh-s4".into(),
                title: Some("Newest Iroh".into()),
                workspace_path: Some("C:\\work".into()),
                run_state: RunState::Idle,
                summary: None,
                updated_at: base_ts + 40,
            
                stalled: false,
                busy_since: None,
            },
            SessionRef {
                peer_id: "dsh".into(),
                session_id: "iroh-s3".into(),
                title: Some("Second Iroh".into()),
                workspace_path: Some("C:\\work".into()),
                run_state: RunState::Idle,
                summary: None,
                updated_at: base_ts + 30,
            
                stalled: false,
                busy_since: None,
            },
            SessionRef {
                peer_id: "dsh".into(),
                session_id: "iroh-s2".into(),
                title: Some("Third Iroh".into()),
                workspace_path: Some("C:\\work".into()),
                run_state: RunState::Idle,
                summary: None,
                updated_at: base_ts + 20,
            
                stalled: false,
                busy_since: None,
            },
            SessionRef {
                peer_id: "dsh".into(),
                session_id: "iroh-s1".into(),
                title: Some("Oldest Iroh".into()),
                workspace_path: Some("C:\\work".into()),
                run_state: RunState::Idle,
                summary: None,
                updated_at: base_ts + 10,
            
                stalled: false,
                busy_since: None,
            },
        ],
    )
    .await;

    let mac_node_id = node_mac.state.federation.config_snapshot().await.node_id;
    let win_tok = node_win
        .state
        .federation
        .create_inbound_token(flock_core::CreateFederationTokenRequest {
            label: "mac-iroh".to_string(),
            remote_node_id: Some(mac_node_id),
            scopes: None,
            preset: Some("full".to_string()),
        })
        .await
        .unwrap()
        .token;

    // Register remote hub using ONLY the iroh:// URI (zero HTTP URLs configured).
    let created: Value = http
        .post(format!("{}/api/v1/federation/hubs", node_mac.base_url))
        .bearer_auth(&node_mac.admin_token)
        .json(&json!({
            "display_name": "WinIroh",
            "url": win_iroh,
            "auth_token": win_tok,
            "peer_prefix": "win",
            "auto_sync_peers": true
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let hub_id = created["id"].as_str().unwrap().to_string();

    // Wait for persistent Iroh link to sync win:dsh and report transport_kind = "iroh_direct".
    assert!(
        wait_until(Duration::from_secs(8), || async {
            let synced = node_mac.state.store.get_peer("win:dsh").unwrap().is_some();
            if !synced {
                return false;
            }
            let hubs = node_mac
                .state
                .federation
                .list_hub_summaries(&node_mac.state)
                .await
                .unwrap();
            hubs.iter()
                .find(|h| h.id == hub_id)
                .is_some_and(|h| h.online && h.transport_kind.as_deref() == Some("iroh_direct"))
        })
        .await,
        "iroh persistent hub link did not sync win:dsh with transport_kind=iroh_direct"
    );

    // 1. Probe over pure iroh:// hub succeeds and reports transport_kind.
    let probe = node_mac
        .state
        .federation
        .probe_and_sync_hub(&node_mac.state, &hub_id)
        .await
        .unwrap();
    assert!(probe.ok);
    assert_eq!(probe.transport_kind.as_deref(), Some("iroh_direct"));

    // 2. Concurrent list_sessions over Iroh preserves exact offset/limit without double truncation.
    let f0 = flock_core::SessionFilter {
        limit: Some(3),
        offset: Some(0),
        ..Default::default()
    };
    let f2 = flock_core::SessionFilter {
        limit: Some(3),
        offset: Some(2),
        ..Default::default()
    };
    let (p0, p2) = tokio::join!(
        node_mac.state.list_sessions_filtered_for_peer("win:dsh", &f0),
        node_mac.state.list_sessions_filtered_for_peer("win:dsh", &f2),
    );
    let ids0: Vec<String> = p0.unwrap().into_iter().map(|s| s.session_id).collect();
    let ids2: Vec<String> = p2.unwrap().into_iter().map(|s| s.session_id).collect();
    assert_eq!(ids0, vec!["iroh-s4", "iroh-s3", "iroh-s2"]);
    assert_eq!(ids2, vec!["iroh-s2", "iroh-s1"]);

    // 3. Cross-machine message dispatch -> remote reply mirrored back over Iroh QUIC.
    let send_resp: SendMessageResponse = http
        .post(format!("{}/api/v1/messages", node_mac.base_url))
        .bearer_auth(&node_mac.peer_token)
        .header("x-flock-peer", "antigravity")
        .json(&SendMessageRequest {
            from_peer: Some("antigravity".into()),
            from_session: Some("mac-sess-iroh".into()),
            room_id: None,
            room_title: Some("Iroh Chat E2E".into()),
            targets: vec![TargetRoute {
                peer_id: "win:dsh".into(),
                session_strategy: SessionStrategy::Auto,
                model: None,
            }],
            content: "hello over iroh quic".into(),
            reply_to: None,
            attachments: None,
        })
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();

    assert!(
        wait_until(Duration::from_secs(6), || async {
            !win_inj.lock().unwrap().is_empty()
        })
        .await,
        "remote dsh adapter never received iroh-dispatched prompt"
    );

    let win_room_id = {
        let rooms = node_win.state.store.list_rooms().unwrap();
        rooms[0].id.clone()
    };
    http.post(format!("{}/api/v1/messages", node_win.base_url))
        .bearer_auth(&node_win.peer_token)
        .header("x-flock-peer", "dsh")
        .json(&SendMessageRequest {
            from_peer: Some("dsh".into()),
            from_session: Some("iroh-s4".into()),
            room_id: Some(win_room_id),
            room_title: None,
            targets: vec![TargetRoute {
                peer_id: "human".into(),
                session_strategy: SessionStrategy::Auto,
                model: None,
            }],
            content: "pong back over iroh quic".into(),
            reply_to: None,
            attachments: None,
        })
        .send()
        .await
        .unwrap();

    assert!(
        wait_until(Duration::from_secs(6), || async {
            node_mac
                .state
                .store
                .list_room_messages(&send_resp.room_id, 20)
                .unwrap()
                .iter()
                .any(|m| {
                    m.from_peer == "win:dsh" && m.content.contains("pong back over iroh quic")
                })
        })
        .await,
        "remote PeerReply was not mirrored back to Mac room over iroh"
    );
}

#[tokio::test]
async fn iroh_federation_goal_needs_input_answer_e2e() {
    let node_mac = start_federated_node("iroh-goal-mac", None).await;
    let node_win = start_federated_node("iroh-goal-win", None).await;
    let http = reqwest::Client::new();

    let _mac_iroh = enable_iroh_local_direct(&node_mac, "MacGoalIroh", false).await;
    let win_iroh = enable_iroh_local_direct(&node_win, "WinGoalIroh", false).await;

    let mac_ws = node_mac._dir.path().to_string_lossy().to_string();
    let win_ws_dir = node_win._dir.path().join("win_iroh_repo");
    std::fs::create_dir_all(&win_ws_dir).unwrap();
    let win_ws = win_ws_dir.to_string_lossy().to_string();

    let (win_ws_tx, win_inj) = connect_mock_adapter_with_sessions(
        &format!("ws://127.0.0.1:{}", node_win.addr.port()),
        &node_win.peer_token,
        "dsh",
        vec![SessionRef {
            peer_id: "dsh".into(),
            session_id: "win-preexisting".into(),
            title: Some("Win Goal Session".into()),
            workspace_path: Some(win_ws.clone()),
            run_state: RunState::Idle,
            summary: None,
            updated_at: now_unix_secs(),
            stalled: false,
            busy_since: None,
        }],
    )
    .await;

    let mac_node_id = node_mac.state.federation.config_snapshot().await.node_id;
    let win_tok = node_win
        .state
        .federation
        .create_inbound_token(flock_core::CreateFederationTokenRequest {
            label: "mac-goal-iroh".to_string(),
            remote_node_id: Some(mac_node_id),
            scopes: None,
            preset: Some("full".to_string()),
        })
        .await
        .unwrap()
        .token;

    http.post(format!("{}/api/v1/federation/hubs", node_mac.base_url))
        .bearer_auth(&node_mac.admin_token)
        .json(&json!({
            "display_name": "WinGoalIroh",
            "url": win_iroh,
            "auth_token": win_tok,
            "peer_prefix": "win",
            "auto_sync_peers": true
        }))
        .send()
        .await
        .unwrap();

    assert!(
        wait_until(Duration::from_secs(8), || async {
            node_mac.state.store.get_peer("win:dsh").unwrap().is_some()
        })
        .await
    );

    let created_goal: Value = http
        .post(format!("{}/api/v1/goals", node_mac.base_url))
        .bearer_auth(&node_mac.peer_token)
        .header("x-flock-peer", "antigravity")
        .json(&CreateGoalRequest {
            title: "Iroh Goal needs_input E2E".into(),
            description: "Verify needs_input -> answer -> done over iroh".into(),
            workspace_path: mac_ws,
            acceptance: None,
            from_peer: Some("antigravity".into()),
            from_session: Some("mac-origin-1".into()),
            parent_goal_id: None,
            parent_task_id: None,
            callback_mode: Default::default(),
            lease_timeout_secs: Some(120),
            tasks: vec![GoalTaskInput {
                loop_config: None,
                key: "t_win".into(),
                title: "Win Iroh Task".into(),
                instruction: "Ask for secret code then finish".into(),
                assignee_peer: "win:dsh".into(),
                blocked_by: vec![],
                lock_key: None,
                verify_cmd: None,
                model: None,
                workspace_path: Some(win_ws),
                projection: None,
            }],
        })
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let goal_id = created_goal["goal"]["id"].as_str().unwrap().to_string();
    let task_id = created_goal["tasks"][0]["id"].as_str().unwrap().to_string();

    // Wait for initial goal dispatch to arrive on Windows adapter.
    let first_prompt =
        wait_for_goal_prompt(&node_win, &task_id, &win_inj, 0, Duration::from_secs(8)).await;
    assert!(first_prompt["text"].as_str().unwrap().contains(&task_id));

    // Windows worker reports needs_input.
    let rep1 = http
        .post(format!(
            "{}/api/v1/goals/tasks/{task_id}/report",
            node_win.base_url
        ))
        .bearer_auth(&node_win.peer_token)
        .header("x-flock-peer", "dsh")
        .json(&GoalTaskReportRequest {
            handoff: None,
            status: GoalTaskStatus::NeedsInput,
            summary: None,
            question: Some("What is the iroh code?".into()),
            session_id: Some(first_prompt["session_id"].as_str().unwrap().into()),
            from_peer: Some("dsh".into()),
        })
        .send()
        .await
        .unwrap();
    assert_eq!(rep1.status().as_u16(), 200);
    win_ws_tx.finish_dsh_turn(&first_prompt).await;

    // Mac sees NeedsInput on the Goal task.
    assert!(
        wait_until(Duration::from_secs(6), || async {
            node_mac
                .state
                .store
                .get_goal_task(&task_id)
                .unwrap()
                .is_some_and(|t| t.status == GoalTaskStatus::NeedsInput)
        })
        .await
    );

    // Mac immediately answers over Iroh.
    http.post(format!("{}/api/v1/goals/{goal_id}/control", node_mac.base_url))
        .bearer_auth(&node_mac.admin_token)
        .json(&GoalControlRequest {
            action: "answer".into(),
            task_id: Some(task_id.clone()),
            text: Some("IROH-PASS-42".into()),
            from_peer: Some("human".into()),
        })
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();

    let answer =
        wait_for_goal_prompt(&node_win, &task_id, &win_inj, 1, Duration::from_secs(8)).await;
    assert_eq!(answer["session_id"], first_prompt["session_id"]);
    assert_ne!(answer["request_id"], first_prompt["request_id"]);
    assert!(answer["text"].as_str().unwrap().contains("IROH-PASS-42"));

    // Windows worker finishes and reports done.
    http.post(format!(
        "{}/api/v1/goals/tasks/{task_id}/report",
        node_win.base_url
    ))
    .bearer_auth(&node_win.peer_token)
    .header("x-flock-peer", "dsh")
    .json(&GoalTaskReportRequest {
        handoff: None,
        status: GoalTaskStatus::Done,
        summary: Some("DONE_WITH_IROH-PASS-42".into()),
        question: None,
        session_id: Some(answer["session_id"].as_str().unwrap().into()),
        from_peer: Some("dsh".into()),
    })
    .send()
    .await
    .unwrap()
    .error_for_status()
    .unwrap();
    win_ws_tx.finish_dsh_turn(&answer).await;

    assert!(
        wait_until(Duration::from_secs(6), || async {
            node_mac
                .state
                .store
                .get_goal_detail(&goal_id)
                .unwrap()
                .is_some_and(|g| g.goal.status == flock_core::GoalStatus::Completed)
        })
        .await,
        "Goal did not converge to Completed over iroh"
    );
}

#[tokio::test]
async fn iroh_federation_pairing_6digit_code_e2e() {
    let node_mac = start_federated_node("iroh-pair-mac", None).await;
    let node_win = start_federated_node("iroh-pair-win", None).await;

    let _mac_iroh = enable_iroh_local_direct(&node_mac, "MacPair", true).await;
    let win_iroh = enable_iroh_local_direct(&node_win, "WinPair", true).await;

    // Mac initiates 6-digit consent pairing using Windows's iroh:// URL over b"flock/pair/1".
    let tracker = node_mac
        .state
        .federation
        .initiate_lan_pairing(
            &node_mac.state,
            flock_core::PairInitiateRequest {
                target_url: win_iroh.clone(),
                peer_prefix: Some("win".to_string()),
            },
        )
        .await
        .expect("initiate_lan_pairing over iroh should succeed");
    assert_eq!(tracker.verification_code.len(), 6);

    // Windows sees the pending pairing request with iroh: origin and Mac's iroh:// callback URL.
    let pending = node_win
        .state
        .store
        .list_pair_requests(Some(flock_core::PairRequestStatus::Pending))
        .unwrap();
    assert_eq!(pending.len(), 1);
    assert_eq!(pending[0].request_id, tracker.request_id);
    assert!(pending[0].from_ip.starts_with("iroh:"));
    assert!(pending[0].from_url.starts_with("iroh://"));

    // Windows approves the pairing request.
    node_win
        .state
        .federation
        .approve_pair_request(&node_win.state, &tracker.request_id)
        .await
        .expect("approve_pair_request should succeed");

    // Both sides should automatically register Paired iroh:// RemoteHubRecords and come online.
    assert!(
        wait_until(Duration::from_secs(10), || async {
            let mac_hubs = node_mac
                .state
                .federation
                .list_hub_summaries(&node_mac.state)
                .await
                .unwrap();
            let win_hubs = node_win
                .state
                .federation
                .list_hub_summaries(&node_win.state)
                .await
                .unwrap();
            let mac_ok = mac_hubs.iter().any(|h| {
                h.mode == flock_core::RemoteHubMode::Paired
                    && h.url.starts_with("iroh://")
                    && h.online
            });
            let win_ok = win_hubs.iter().any(|h| {
                h.mode == flock_core::RemoteHubMode::Paired
                    && h.url.starts_with("iroh://")
                    && h.online
            });
            mac_ok && win_ok
        })
        .await,
        "both sides should become paired & online over iroh:// after 6-digit approval"
    );
}

#[tokio::test]
async fn ws_half_open_timeout_triggers_reconnect_and_protects_writes() {
    let node_mac = start_federated_node("halfopen-mac", None).await;
    let node_win = start_federated_node("halfopen-win", None).await;
    let http = reqwest::Client::new();

    // Disable iroh here so we strictly test WS half-open handling against HTTP fallback.
    for (n, name) in [(&node_mac, "MacHO"), (&node_win, "WinHO")] {
        n.state
            .federation
            .update_config(flock_core::UpdateFederationConfigRequest {
                display_name: Some(name.to_string()),
                enabled: Some(true),
                listen_mode: Some(FederationListenMode::LoopbackOnly),
                iroh_enabled: Some(false),
                ..Default::default()
            })
            .await
            .unwrap();
    }

    let mac_node_id = node_mac.state.federation.config_snapshot().await.node_id;
    let win_tok = node_win
        .state
        .federation
        .create_inbound_token(flock_core::CreateFederationTokenRequest {
            label: "mac-ho".to_string(),
            remote_node_id: Some(mac_node_id),
            scopes: None,
            preset: Some("full".to_string()),
        })
        .await
        .unwrap()
        .token;

    let created: Value = http
        .post(format!("{}/api/v1/federation/hubs", node_mac.base_url))
        .bearer_auth(&node_mac.admin_token)
        .json(&json!({
            "display_name": "WinHO",
            "url": node_win.base_url,
            "auth_token": win_tok,
            "peer_prefix": "win",
            "auto_sync_peers": true
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let hub_id = created["id"].as_str().unwrap().to_string();
    let hub = node_mac.state.store.get_remote_hub(&hub_id).unwrap().unwrap();

    // Helper: inject a blackhole link whose last_inbound_ms is >12s stale (simulating a half-open TCP socket).
    let inject_stale_link = |hub_id: String| {
        let mac_fed = Arc::clone(&node_mac.state.federation);
        let win_url = node_win.base_url.clone();
        async move {
            let (tx, _rx_dropped_never_reads) = tokio::sync::mpsc::channel(16);
            let link = Arc::new(flock_hub::federation::FederationLinkConn {
                conn_id: uuid::Uuid::new_v4(),
                token_id: None,
                tx,
                pending_rpcs: Arc::new(StdMutex::new(std::collections::HashMap::new())),
                disconnected: Arc::new(std::sync::atomic::AtomicBool::new(false)),
                close_notify: Arc::new(tokio::sync::Notify::new()),
                connected_url: Some(win_url),
                transport_kind: tokio::sync::RwLock::new(Some("ws".to_string())),
                remote_node_id: tokio::sync::RwLock::new(None),
                verified_node_id: None,
                scopes: None,
                last_ping_sent_ms: std::sync::atomic::AtomicI64::new(0),
                last_inbound_ms: std::sync::atomic::AtomicI64::new(
                    flock_core::now_unix_ms() - 20_000,
                ),
                latency_ms: std::sync::atomic::AtomicU64::new(u64::MAX),
            });
            mac_fed
                .insert_test_outbound_conn(&hub_id, Arc::clone(&link))
                .await;
            (link, _rx_dropped_never_reads)
        }
    };

    // 1. Non-idempotent write RPC must tear down the stale socket and MUST NOT replay over HTTP.
    let (stale_write_conn, _keep_rx1) = inject_stale_link(hub_id.clone()).await;
    let write_res = node_mac
        .state
        .federation
        .rpc_to_hub(
            &node_mac.state,
            &hub,
            "dispatch_message",
            "/api/v1/federation/dispatch",
            &json!({}),
            Duration::from_millis(120),
        )
        .await;
    assert!(write_res.is_err(), "write RPC must not replay over HTTP on stale timeout");
    assert!(
        stale_write_conn
            .disconnected
            .load(std::sync::atomic::Ordering::Acquire),
        "stale half-open link must be marked disconnected to force immediate reconnect"
    );

    // 2. Idempotent read RPC (`info`) tears down the stale socket and safely falls back to HTTP.
    let (stale_read_conn, _keep_rx2) = inject_stale_link(hub_id.clone()).await;
    let read_res = node_mac
        .state
        .federation
        .rpc_to_hub(
            &node_mac.state,
            &hub,
            "info",
            "/api/v1/federation/info",
            &json!({}),
            Duration::from_millis(120),
        )
        .await;
    assert!(
        stale_read_conn
            .disconnected
            .load(std::sync::atomic::Ordering::Acquire),
        "stale link must be torn down on read timeout too"
    );
    // `info` falls back to HTTP POST; /api/v1/federation/sessions is a POST endpoint so verify list_sessions fallback too.
    let _ = read_res;
    let (stale_ls_conn, _keep_rx3) = inject_stale_link(hub_id.clone()).await;
    let ls_res = node_mac
        .state
        .federation
        .rpc_to_hub(
            &node_mac.state,
            &hub,
            "list_sessions",
            "/api/v1/federation/sessions",
            &json!({ "peer_id": "dsh", "filter": {} }),
            Duration::from_millis(250),
        )
        .await;
    assert!(
        stale_ls_conn
            .disconnected
            .load(std::sync::atomic::Ordering::Acquire),
        "stale link must be torn down on list_sessions timeout"
    );
    assert!(
        ls_res.is_ok(),
        "idempotent list_sessions should succeed via HTTP fallback after tearing down stale WS: {ls_res:?}"
    );
}

#[tokio::test]
async fn one_time_invite_connects_two_hubs_bidirectionally_and_blocks_replay() {
    let node_a = start_federated_node("inv-a", None).await;
    let node_b = start_federated_node("inv-b", None).await;
    let http = reqwest::Client::new();

    // Intentionally keep allow_lan_pairing = false to confirm one-time invites do not require LAN pairing.
    enable_federation(
        &http,
        &node_a,
        FederationListenMode::LoopbackOnly,
        false,
        Some(&node_a.base_url),
        vec![],
        false,
        false,
    )
    .await;
    enable_federation(
        &http,
        &node_b,
        FederationListenMode::LoopbackOnly,
        false,
        Some(&node_b.base_url),
        vec![],
        false,
        false,
    )
    .await;

    let node_a_id = node_a.state.federation.config_snapshot().await.node_id;
    let node_b_id = node_b.state.federation.config_snapshot().await.node_id;

    // 1. Create a one-time invite on Hub A.
    let create_resp = http
        .post(format!("{}/api/v1/federation/invites", node_a.base_url))
        .bearer_auth(&node_a.admin_token)
        .json(&json!({ "label": "To WinBox" }))
        .send()
        .await
        .unwrap();
    assert_eq!(create_resp.status().as_u16(), 200);
    let created: flock_core::CreateFederationInviteResponse = create_resp.json().await.unwrap();
    assert!(created
        .invite_code
        .starts_with(flock_core::FEDERATION_INVITE_PREFIX));

    // Active invite should be listed before consumption.
    let listed_before: Vec<flock_core::FederationInviteSummary> = http
        .get(format!("{}/api/v1/federation/invites", node_a.base_url))
        .bearer_auth(&node_a.admin_token)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(listed_before.len(), 1);
    assert_eq!(listed_before[0].invite_id, created.summary.invite_id);

    // 2. Redeem from Hub B via single connect call.
    let connect_resp = http
        .post(format!(
            "{}/api/v1/federation/invites/connect",
            node_b.base_url
        ))
        .bearer_auth(&node_b.admin_token)
        .json(&json!({
            "invite_code": created.invite_code,
            "peer_prefix": "hub_a"
        }))
        .send()
        .await
        .unwrap();
    let connect_status = connect_resp.status().as_u16();
    let connect_body = connect_resp.text().await.unwrap();
    assert_eq!(connect_status, 200, "connect failed: {connect_body}");
    let redeemed: flock_core::RedeemFederationInviteResult =
        serde_json::from_str(&connect_body).unwrap();
    assert_eq!(redeemed.hub.remote_node_id.as_deref(), Some(node_a_id.as_str()));
    assert_eq!(redeemed.hub.peer_prefix, "hub_a");
    assert!(redeemed.bidirectional);

    // 3. Hub A must now have Hub B registered bidirectionally with bound remote_node_id.
    let hubs_on_a = node_a
        .state
        .federation
        .list_hub_summaries(&node_a.state)
        .await
        .unwrap();
    assert_eq!(hubs_on_a.len(), 1);
    assert_eq!(
        hubs_on_a[0].remote_node_id.as_deref(),
        Some(node_b_id.as_str())
    );

    // Consumed invite must disappear from active list.
    let listed_after: Vec<flock_core::FederationInviteSummary> = http
        .get(format!("{}/api/v1/federation/invites", node_a.base_url))
        .bearer_auth(&node_a.admin_token)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(listed_after.is_empty());

    // 4. Replaying the same invite code must be rejected.
    let replay_resp = http
        .post(format!(
            "{}/api/v1/federation/invites/connect",
            node_b.base_url
        ))
        .bearer_auth(&node_b.admin_token)
        .json(&json!({ "invite_code": created.invite_code }))
        .send()
        .await
        .unwrap();
    assert!(
        !replay_resp.status().is_success(),
        "replayed invite must be rejected"
    );

    // 5. Tampered secret must be rejected.
    let fresh_resp: flock_core::CreateFederationInviteResponse = http
        .post(format!("{}/api/v1/federation/invites", node_a.base_url))
        .bearer_auth(&node_a.admin_token)
        .json(&json!({}))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let mut tampered_payload =
        flock_core::decode_federation_invite(&fresh_resp.invite_code).unwrap();
    tampered_payload.secret = "flk_inv_tampered".to_string();
    let tampered_code = flock_core::encode_federation_invite(&tampered_payload).unwrap();
    let tamper_resp = http
        .post(format!(
            "{}/api/v1/federation/invites/connect",
            node_b.base_url
        ))
        .bearer_auth(&node_b.admin_token)
        .json(&json!({ "invite_code": tampered_code }))
        .send()
        .await
        .unwrap();
    assert!(
        !tamper_resp.status().is_success(),
        "tampered invite secret must be rejected"
    );

    // 6. Revoking the unused invite removes it.
    let revoke_resp = http
        .delete(format!(
            "{}/api/v1/federation/invites/{}",
            node_a.base_url, fresh_resp.summary.invite_id
        ))
        .bearer_auth(&node_a.admin_token)
        .send()
        .await
        .unwrap();
    assert_eq!(revoke_resp.status().as_u16(), 200);
    let listed_final: Vec<flock_core::FederationInviteSummary> = http
        .get(format!("{}/api/v1/federation/invites", node_a.base_url))
        .bearer_auth(&node_a.admin_token)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(listed_final.is_empty());
}

#[tokio::test]
async fn cross_machine_existing_waiting_idle_syncs_and_missing_receipt_stays_unconfirmed() {
    let http = reqwest::Client::new();
    let origin = start_federated_node("rw-origin", None).await;
    let worker = start_federated_node("rw-worker", None).await;

    // Enable federation on both nodes and pair origin -> worker via invite.
    http.put(format!("{}/api/v1/federation/config", origin.base_url))
        .bearer_auth(&origin.admin_token)
        .json(&json!({ "enabled": true, "listen_mode": "loopback_only" }))
        .send()
        .await
        .unwrap();
    http.put(format!("{}/api/v1/federation/config", worker.base_url))
        .bearer_auth(&worker.admin_token)
        .json(&json!({ "enabled": true, "listen_mode": "loopback_only", "external_url": worker.base_url }))
        .send()
        .await
        .unwrap();
    let invite: flock_core::CreateFederationInviteResponse = http
        .post(format!("{}/api/v1/federation/invites", worker.base_url))
        .bearer_auth(&worker.admin_token)
        .json(&json!({ "callback_url": worker.base_url }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let mut inv_payload = flock_core::decode_federation_invite(&invite.invite_code).unwrap();
    inv_payload.url = worker.base_url.clone();
    inv_payload.fallback_urls.clear();
    let patched_code = flock_core::encode_federation_invite(&inv_payload).unwrap();
    let connect_resp = http
        .post(format!("{}/api/v1/federation/invites/connect", origin.base_url))
        .bearer_auth(&origin.admin_token)
        .json(&json!({ "invite_code": patched_code, "peer_prefix": "worker" }))
        .send()
        .await
        .unwrap();
    assert!(connect_resp.status().is_success(), "pair connect failed");

    // Connect a mock adapter on worker for `dsh` with a Busy session so worker:dsh is push-capable & online.
    let (_worker_ws_tx, _worker_injected) = connect_mock_adapter_with_sessions(
        &format!("ws://127.0.0.1:{}", worker.addr.port()),
        &worker.peer_token,
        "dsh",
        vec![SessionRef {
            peer_id: "dsh".to_string(),
            session_id: "sess-busy-target".to_string(),
            title: Some("Busy Target".to_string()),
            workspace_path: Some("/tmp/ws".to_string()),
            run_state: RunState::Busy,
            updated_at: now_unix_secs(),
            summary: None,
            stalled: false,
            busy_since: Some(now_unix_secs()),
        }],
    )
    .await;

    let target_peer = "worker:dsh";
    let synced = wait_until(Duration::from_secs(5), || async {
        origin
            .state
            .store
            .get_peer(target_peer)
            .ok()
            .flatten()
            .is_some()
    })
    .await;
    assert!(synced, "worker:dsh should sync to origin");

    // Wait for origin to see worker:dsh as online with active WS link.
    let ws_up = wait_until(Duration::from_secs(5), || async {
        let p = origin.state.store.get_peer(target_peer).ok().flatten();
        p.is_some()
            && origin
                .state
                .federation
                .is_remote_peer_online(p.as_ref().unwrap())
                .await
    })
    .await;
    assert!(ws_up, "worker:dsh should become online on origin");

    // Send Existing message from origin -> worker:dsh targeting the Busy session.
    let send_resp: SendMessageResponse = http
        .post(format!("{}/api/v1/messages", origin.base_url))
        .bearer_auth(&origin.admin_token)
        .json(&SendMessageRequest {
            from_peer: Some("human".to_string()),
            from_session: None,
            room_id: None,
            room_title: Some("Remote waiting test".to_string()),
            targets: vec![TargetRoute {
                model: None,
                peer_id: target_peer.to_string(),
                session_strategy: SessionStrategy::Existing {
                    session_id: "sess-busy-target".to_string(),
                    fallback_to_new: false,
                },
            }],
            content: "Check waiting sync".to_string(),
            reply_to: None,
            attachments: None,
        })
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let orig_del_id = send_resp.deliveries[0].id.clone();

    // Origin delivery MUST become RemoteWaiting (NOT falsely Delivered!) with remote_status=WaitingIdle.
    let became_rw = wait_until(Duration::from_secs(5), || async {
        origin
            .state
            .store
            .get_delivery(&orig_del_id)
            .ok()
            .flatten()
            .is_some_and(|d| {
                d.status == flock_core::DeliveryStatus::RemoteWaiting
                    && d.remote_status == Some(flock_core::DeliveryStatus::WaitingIdle)
                    && d.remote_wait_reason.is_some()
            })
    })
    .await;
    assert!(
        became_rw,
        "origin delivery should enter remote_waiting with waiting_idle reason, got: {:?}",
        origin.state.store.get_delivery(&orig_del_id).unwrap()
    );
    let rw_rec = origin
        .state
        .store
        .get_delivery(&orig_del_id)
        .unwrap()
        .unwrap();
    assert_eq!(rw_rec.delivered_at, None);

    // Find the matching delivery on worker and mark it Delivered, then push update to origin.
    let worker_dels = worker.state.store.list_deliveries(None, 20).unwrap();
    let worker_del = worker_dels
        .iter()
        .find(|d| d.target_session.as_deref() == Some("sess-busy-target"))
        .expect("worker delivery should exist")
        .clone();
    assert_eq!(worker_del.status, flock_core::DeliveryStatus::WaitingIdle);
    assert!(worker_del.wait_reason.is_some());

    let updated_worker = worker
        .state
        .store
        .update_delivery(
            &worker_del.id,
            flock_core::DeliveryStatus::Delivered,
            None,
            Some(1),
            Some(None),
            Some(None),
            Some(Some(flock_core::now_unix_ms())),
        )
        .unwrap()
        .unwrap();
    flock_hub::queue::notify_origin_delivery_status(&worker.state, &updated_worker);

    // Origin must transition from RemoteWaiting -> Delivered automatically.
    let became_delivered = wait_until(Duration::from_secs(5), || async {
        origin
            .state
            .store
            .get_delivery(&orig_del_id)
            .ok()
            .flatten()
            .is_some_and(|d| {
                d.status == flock_core::DeliveryStatus::Delivered && d.delivered_at.is_some()
            })
    })
    .await;
    assert!(
        became_delivered,
        "origin delivery should transition to delivered after callback, got: {:?}",
        origin.state.store.get_delivery(&orig_del_id).unwrap()
    );

    // A legacy hub returning only a room ID proves no target receipt.
    let legacy_app = axum::Router::new().route(
        "/api/v1/federation/dispatch",
        axum::routing::post(|| async {
            axum::Json(json!({ "remote_room_id": "legacy-room-1" }))
        }),
    );
    let legacy_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let legacy_url = format!("http://{}", legacy_listener.local_addr().unwrap());
    tokio::spawn(async move {
        let _ = axum::serve(legacy_listener, legacy_app).await;
    });
    origin
        .state
        .store
        .upsert_peer(&flock_core::PeerProfile {
            id: "legacy-bot".to_string(),
            display_name: "Legacy Bot".to_string(),
            aliases: Vec::new(),
            harness_kind: flock_core::HarnessKind::Remote,
            capabilities: Vec::new(),
            description: "legacy".to_string(),
            endpoint: flock_core::PeerEndpoint::Remote {
                url: legacy_url,
                auth_ref: None,
                remote_hub_id: None,
                remote_peer_id: Some("bot".to_string()),
                remote_harness_kind: None,
            },
            permissions: flock_core::PeerPermissions {
                debounce_ms: 0,
                ..Default::default()
            },
        })
        .unwrap();
    let legacy_send: SendMessageResponse = http
        .post(format!("{}/api/v1/messages", origin.base_url))
        .bearer_auth(&origin.admin_token)
        .json(&SendMessageRequest {
            from_peer: Some("human".to_string()),
            from_session: None,
            room_id: None,
            room_title: Some("Legacy hub test".to_string()),
            targets: vec![TargetRoute {
                peer_id: "legacy-bot".to_string(),
                session_strategy: SessionStrategy::Auto,
                model: None,
            }],
            content: "Hello legacy".to_string(),
            reply_to: None,
            attachments: None,
        })
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let legacy_del_id = legacy_send.deliveries[0].id.clone();
    let legacy_ok = wait_until(Duration::from_secs(5), || async {
        origin
            .state
            .store
            .get_delivery(&legacy_del_id)
            .ok()
            .flatten()
            .is_some_and(|d| d.wait_reason.as_deref() == Some(flock_store::DISPATCH_RESULT_UNKNOWN))
    })
    .await;
    assert!(legacy_ok, "a room ID alone cannot confirm receipt");
    flock_hub::queue::run_queue_tick(&origin.state).await.unwrap();
    let row = origin.state.store.get_delivery(&legacy_del_id).unwrap().unwrap();
    assert_eq!(row.status, flock_core::DeliveryStatus::Dispatched);
    assert!(row.delivered_at.is_none());
    assert_eq!(row.attempts, 1);
}
