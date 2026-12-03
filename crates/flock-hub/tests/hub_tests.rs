use axum::{
    extract::State as AxumState,
    routing::post,
    Json, Router,
};
use flock_core::{
    now_unix_secs, DeliveryRecord, DeliveryStatus, PeerProfile, RunState, SendMessageRequest,
    SendMessageResponse, SessionRef, SessionStrategy, TargetRoute, WsAdapterMessage,
};
use flock_hub::{build_router, spawn_queue_worker, HubState};
use flock_store::FlockStore;
use futures_util::{SinkExt, StreamExt};
use serde_json::{json, Value};
use std::sync::{Arc, Mutex as StdMutex};
use std::time::Duration;
use tokio::net::TcpListener;
use tokio::sync::mpsc;
use tokio_tungstenite::{connect_async, tungstenite::Message as WsMsg};

async fn start_test_hub() -> (String, Arc<HubState>, tempfile::TempDir) {
    let dir = tempfile::tempdir().unwrap();
    let store = FlockStore::open(dir.path()).unwrap();
    let state = HubState::new(store);
    spawn_queue_worker(Arc::clone(&state));

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let app = build_router(Arc::clone(&state));
    tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });

    (format!("127.0.0.1:{addr}", addr = addr.port()), state, dir)
}

async fn connect_mock_adapter(
    base_ws: &str,
) -> (
    mpsc::Sender<WsAdapterMessage>,
    Arc<StdMutex<Vec<(String, Value)>>>,
) {
    let (ws_stream, _) = connect_async(base_ws).await.unwrap();
    let (mut write, mut read) = ws_stream.split();
    let (out_tx, mut out_rx) = mpsc::channel::<WsAdapterMessage>(64);
    let injected = Arc::new(StdMutex::new(Vec::<(String, Value)>::new()));
    let injected_clone = Arc::clone(&injected);
    let out_tx_clone = out_tx.clone();

    tokio::spawn(async move {
        while let Some(msg) = out_rx.recv().await {
            let txt = serde_json::to_string(&msg).unwrap();
            if write.send(WsMsg::Text(txt.into())).await.is_err() {
                break;
            }
        }
    });

    tokio::spawn(async move {
        while let Some(Ok(WsMsg::Text(txt))) = read.next().await {
            if let Ok(msg) = serde_json::from_str::<WsAdapterMessage>(&txt) {
                if let WsAdapterMessage::RpcRequest { id, method, params } = msg {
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
                                result: Some(json!([])),
                                error: None,
                            })
                            .await;
                    }
                }
            }
        }
    });

    (out_tx, injected)
}

#[tokio::test]
async fn test_busy_aware_3_msgs_debounce_reset_and_single_batch() {
    let (addr, state, _dir) = start_test_hub().await;
    let http = reqwest::Client::new();
    let ws_url = format!("ws://{addr}/ws/adapter/dsh");
    let (ws_tx, injected) = connect_mock_adapter(&ws_url).await;

    // Report sess-1 as Busy
    ws_tx
        .send(WsAdapterMessage::SessionsSnapshot {
            peer_id: "dsh".to_string(),
            sessions: vec![SessionRef {
                peer_id: "dsh".to_string(),
                session_id: "sess-1".to_string(),
                title: Some("Main".to_string()),
                workspace_path: None,
                run_state: RunState::Busy,
                updated_at: now_unix_secs(),
                summary: None,
            }],
        })
        .await
        .unwrap();
    tokio::time::sleep(Duration::from_millis(80)).await;

    // Send 3 messages while Busy
    let mut delivery_ids = Vec::new();
    let mut room_id = None;
    for i in 1..=3 {
        let resp = http
            .post(format!("http://{addr}/api/v1/messages"))
            .json(&SendMessageRequest {
                from_peer: Some("human".to_string()),
                from_session: None,
                room_id: room_id.clone(),
                targets: vec![TargetRoute {
                    peer_id: "dsh".to_string(),
                    session_strategy: SessionStrategy::Existing {
                        session_id: "sess-1".to_string(),
                    },
                }],
                content: format!("batch-part-{i}"),
                reply_to: None,
                attachments: None,
            })
            .send()
            .await
            .unwrap();
        assert!(resp.status().is_success());
        let body: SendMessageResponse = resp.json().await.unwrap();
        room_id = Some(body.room_id);
        delivery_ids.push(body.deliveries[0].id.clone());
    }

    tokio::time::sleep(Duration::from_millis(150)).await;
    assert_eq!(injected.lock().unwrap().len(), 0, "0 dispatched while Busy");
    for id in &delivery_ids {
        assert_eq!(
            state.store.get_delivery(id).unwrap().unwrap().status,
            DeliveryStatus::WaitingIdle
        );
    }

    // Transition to Idle for 1s (less than 2s default debounce)
    ws_tx
        .send(WsAdapterMessage::SessionStateChanged {
            peer_id: "dsh".to_string(),
            session_id: "sess-1".to_string(),
            run_state: RunState::Idle,
            title: None,
            workspace_path: None,
            summary: None,
        })
        .await
        .unwrap();
    tokio::time::sleep(Duration::from_millis(1000)).await;
    assert_eq!(
        injected.lock().unwrap().len(),
        0,
        "0 dispatched after only 1s Idle (< 2s debounce)"
    );
    for id in &delivery_ids {
        assert_eq!(
            state.store.get_delivery(id).unwrap().unwrap().status,
            DeliveryStatus::Debouncing
        );
    }

    // Transition back to Busy -> MUST reset debounce!
    ws_tx
        .send(WsAdapterMessage::SessionStateChanged {
            peer_id: "dsh".to_string(),
            session_id: "sess-1".to_string(),
            run_state: RunState::Busy,
            title: None,
            workspace_path: None,
            summary: None,
        })
        .await
        .unwrap();
    tokio::time::sleep(Duration::from_millis(150)).await;
    assert_eq!(injected.lock().unwrap().len(), 0);
    for id in &delivery_ids {
        let d = state.store.get_delivery(id).unwrap().unwrap();
        assert_eq!(d.status, DeliveryStatus::WaitingIdle);
        assert_eq!(d.debounce_until, None);
    }

    // Transition to Idle again and wait full 2s debounce
    ws_tx
        .send(WsAdapterMessage::SessionStateChanged {
            peer_id: "dsh".to_string(),
            session_id: "sess-1".to_string(),
            run_state: RunState::Idle,
            title: None,
            workspace_path: None,
            summary: None,
        })
        .await
        .unwrap();

    // Still 0 at 1.1s after second Idle
    tokio::time::sleep(Duration::from_millis(1100)).await;
    assert_eq!(
        injected.lock().unwrap().len(),
        0,
        "debounce must have reset to full 2s"
    );

    // Wait remaining ~1.3s for single batched delivery
    tokio::time::sleep(Duration::from_millis(1300)).await;
    let calls = injected.lock().unwrap().clone();
    assert_eq!(calls.len(), 1, "must dispatch ONE single batched prompt");
    let prompt_text = calls[0].1["text"].as_str().unwrap();
    assert!(prompt_text.contains("batch-part-1"));
    assert!(prompt_text.contains("batch-part-2"));
    assert!(prompt_text.contains("batch-part-3"));

    for id in &delivery_ids {
        assert_eq!(
            state.store.get_delivery(id).unwrap().unwrap().status,
            DeliveryStatus::Delivered
        );
    }
}

#[tokio::test]
async fn test_kill_switch_pause_and_resume() {
    let (addr, state, _dir) = start_test_hub().await;
    // Speed up debounce for this test
    let mut dsh = state.store.get_peer("dsh").unwrap().unwrap();
    dsh.permissions.debounce_ms = 80;
    state.store.upsert_peer(&dsh).unwrap();

    let http = reqwest::Client::new();
    let (ws_tx, injected) = connect_mock_adapter(&format!("ws://{addr}/ws/adapter/dsh")).await;

    ws_tx
        .send(WsAdapterMessage::SessionsSnapshot {
            peer_id: "dsh".to_string(),
            sessions: vec![SessionRef {
                peer_id: "dsh".to_string(),
                session_id: "sess-ks".to_string(),
                title: None,
                workspace_path: None,
                run_state: RunState::Idle,
                updated_at: now_unix_secs(),
                summary: None,
            }],
        })
        .await
        .unwrap();
    tokio::time::sleep(Duration::from_millis(60)).await;

    // Activate Kill Switch
    let p_resp = http
        .post(format!("http://{addr}/api/v1/control/pause"))
        .send()
        .await
        .unwrap();
    assert!(p_resp.status().is_success());

    let send_resp = http
        .post(format!("http://{addr}/api/v1/messages"))
        .json(&SendMessageRequest {
            from_peer: Some("human".to_string()),
            from_session: None,
            room_id: None,
            targets: vec![TargetRoute {
                peer_id: "dsh".to_string(),
                session_strategy: SessionStrategy::Existing {
                    session_id: "sess-ks".to_string(),
                },
            }],
            content: "hold while paused".to_string(),
            reply_to: None,
            attachments: None,
        })
        .send()
        .await
        .unwrap();
    assert!(send_resp.status().is_success());
    let body: SendMessageResponse = send_resp.json().await.unwrap();

    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(injected.lock().unwrap().len(), 0, "must not dispatch while paused");

    // Resume
    let r_resp = http
        .post(format!("http://{addr}/api/v1/control/resume"))
        .send()
        .await
        .unwrap();
    assert!(r_resp.status().is_success());

    tokio::time::sleep(Duration::from_millis(250)).await;
    assert_eq!(injected.lock().unwrap().len(), 1);
    let del = state.store.get_delivery(&body.deliveries[0].id).unwrap().unwrap();
    assert_eq!(del.status, DeliveryStatus::Delivered);
}

#[tokio::test]
async fn test_hop_limit_permissions_and_echo_guard() {
    let (addr, state, _dir) = start_test_hub().await;
    let http = reqwest::Client::new();

    // Configure max_autonomous_hops = 2 on both peers
    for id in ["dsh", "antigravity"] {
        let mut p: PeerProfile = state.store.get_peer(id).unwrap().unwrap();
        p.permissions.max_autonomous_hops = 2;
        state.store.upsert_peer(&p).unwrap();
    }

    // Human message (hop 0)
    let r0: SendMessageResponse = http
        .post(format!("http://{addr}/api/v1/messages"))
        .json(&SendMessageRequest {
            from_peer: Some("human".to_string()),
            from_session: None,
            room_id: Some("hop-room".to_string()),
            targets: vec![TargetRoute {
                peer_id: "antigravity".to_string(),
                session_strategy: SessionStrategy::Auto,
            }],
            content: "start chain".to_string(),
            reply_to: None,
            attachments: None,
        })
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();

    // Hop 1: antigravity -> dsh (ok)
    let r1: SendMessageResponse = http
        .post(format!("http://{addr}/api/v1/messages"))
        .json(&SendMessageRequest {
            from_peer: Some("antigravity".to_string()),
            from_session: None,
            room_id: Some("hop-room".to_string()),
            targets: vec![TargetRoute {
                peer_id: "dsh".to_string(),
                session_strategy: SessionStrategy::Auto,
            }],
            content: "hop 1".to_string(),
            reply_to: Some(r0.message_id),
            attachments: None,
        })
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();

    // Hop 2: dsh -> antigravity (ok)
    let r2: SendMessageResponse = http
        .post(format!("http://{addr}/api/v1/messages"))
        .json(&SendMessageRequest {
            from_peer: Some("dsh".to_string()),
            from_session: None,
            room_id: Some("hop-room".to_string()),
            targets: vec![TargetRoute {
                peer_id: "antigravity".to_string(),
                session_strategy: SessionStrategy::Auto,
            }],
            content: "hop 2".to_string(),
            reply_to: Some(r1.message_id),
            attachments: None,
        })
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();

    // Hop 3: exceeds max_autonomous_hops=2 -> HTTP 429
    let r3 = http
        .post(format!("http://{addr}/api/v1/messages"))
        .json(&SendMessageRequest {
            from_peer: Some("antigravity".to_string()),
            from_session: None,
            room_id: Some("hop-room".to_string()),
            targets: vec![TargetRoute {
                peer_id: "dsh".to_string(),
                session_strategy: SessionStrategy::Auto,
            }],
            content: "hop 3".to_string(),
            reply_to: Some(r2.message_id),
            attachments: None,
        })
        .send()
        .await
        .unwrap();
    assert_eq!(r3.status().as_u16(), 429);

    // Echo guard: self-loop blocked
    let self_loop = http
        .post(format!("http://{addr}/api/v1/messages"))
        .json(&SendMessageRequest {
            from_peer: Some("dsh".to_string()),
            from_session: None,
            room_id: Some("echo-room".to_string()),
            targets: vec![TargetRoute {
                peer_id: "dsh".to_string(),
                session_strategy: SessionStrategy::Auto,
            }],
            content: "self".to_string(),
            reply_to: None,
            attachments: None,
        })
        .send()
        .await
        .unwrap();
    assert_eq!(self_loop.status().as_u16(), 403);

    // Echo guard: duplicate verbatim message in same room blocked
    let first_echo = http
        .post(format!("http://{addr}/api/v1/messages"))
        .json(&SendMessageRequest {
            from_peer: Some("dsh".to_string()),
            from_session: None,
            room_id: Some("echo-room-2".to_string()),
            targets: vec![TargetRoute {
                peer_id: "antigravity".to_string(),
                session_strategy: SessionStrategy::Auto,
            }],
            content: "ping-pong".to_string(),
            reply_to: None,
            attachments: None,
        })
        .send()
        .await
        .unwrap();
    assert!(first_echo.status().is_success());

    let dup = http
        .post(format!("http://{addr}/api/v1/messages"))
        .json(&SendMessageRequest {
            from_peer: Some("antigravity".to_string()),
            from_session: None,
            room_id: Some("echo-room-2".to_string()),
            targets: vec![TargetRoute {
                peer_id: "dsh".to_string(),
                session_strategy: SessionStrategy::Auto,
            }],
            content: "ping-pong".to_string(),
            reply_to: None,
            attachments: None,
        })
        .send()
        .await
        .unwrap();
    assert_eq!(dup.status().as_u16(), 403);

    // Permissions guard: can_be_called = false -> 403
    let mut dsh = state.store.get_peer("dsh").unwrap().unwrap();
    dsh.permissions.can_be_called = false;
    state.store.upsert_peer(&dsh).unwrap();
    let blocked = http
        .post(format!("http://{addr}/api/v1/messages"))
        .json(&SendMessageRequest {
            from_peer: Some("human".to_string()),
            from_session: None,
            room_id: Some("perm-room".to_string()),
            targets: vec![TargetRoute {
                peer_id: "dsh".to_string(),
                session_strategy: SessionStrategy::Auto,
            }],
            content: "blocked".to_string(),
            reply_to: None,
            attachments: None,
        })
        .send()
        .await
        .unwrap();
    assert_eq!(blocked.status().as_u16(), 403);
}

async fn parse_mcp_json_or_sse(resp: reqwest::Response) -> Value {
    let status = resp.status();
    let content_type = resp
        .headers()
        .get("content-type")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_string();
    let body = resp.text().await.unwrap();
    assert!(status.is_success(), "MCP HTTP {status}: {body}");
    if content_type.contains("application/json") {
        serde_json::from_str(&body).unwrap()
    } else {
        for line in body.lines() {
            let trimmed = line.trim();
            if let Some(data) = trimmed.strip_prefix("data:") {
                let data = data.trim();
                if !data.is_empty() {
                    if let Ok(val) = serde_json::from_str::<Value>(data) {
                        return val;
                    }
                }
            }
        }
        panic!("no JSON-RPC payload found in MCP SSE body: {body}");
    }
}

#[tokio::test]
async fn test_mcp_streamable_http_five_tools() {
    let (addr, _state, _dir) = start_test_hub().await;
    let http = reqwest::Client::new();
    let mcp_url = format!("http://{addr}/mcp?peer=antigravity");

    // 1. Initialize MCP session
    let init_resp = http
        .post(&mcp_url)
        .header("Content-Type", "application/json")
        .header("Accept", "application/json, text/event-stream")
        .json(&json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": {
                "protocolVersion": "2025-03-26",
                "capabilities": {},
                "clientInfo": { "name": "test-client", "version": "0.1.0" }
            }
        }))
        .send()
        .await
        .unwrap();
    assert!(init_resp.status().is_success());
    let session_id = init_resp
        .headers()
        .get("mcp-session-id")
        .unwrap()
        .to_str()
        .unwrap()
        .to_string();

    // 2. notifications/initialized
    let notif_resp = http
        .post(&mcp_url)
        .header("Content-Type", "application/json")
        .header("Accept", "application/json, text/event-stream")
        .header("Mcp-Session-Id", &session_id)
        .json(&json!({
            "jsonrpc": "2.0",
            "method": "notifications/initialized"
        }))
        .send()
        .await
        .unwrap();
    assert!(notif_resp.status().is_success());

    // 3. tools/list
    let list_resp = http
        .post(&mcp_url)
        .header("Content-Type", "application/json")
        .header("Accept", "application/json, text/event-stream")
        .header("Mcp-Session-Id", &session_id)
        .json(&json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "tools/list",
            "params": {}
        }))
        .send()
        .await
        .unwrap();
    let list_body = parse_mcp_json_or_sse(list_resp).await;
    let tool_names: Vec<&str> = list_body["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["name"].as_str().unwrap())
        .collect();
    for expected in [
        "flock_roster",
        "flock_list_sessions",
        "flock_send",
        "flock_room_history",
        "flock_report_status",
    ] {
        assert!(tool_names.contains(&expected), "missing tool {expected}");
    }

    // 4. Call flock_roster
    let roster_resp = http
        .post(&mcp_url)
        .header("Content-Type", "application/json")
        .header("Accept", "application/json, text/event-stream")
        .header("Mcp-Session-Id", &session_id)
        .json(&json!({
            "jsonrpc": "2.0",
            "id": 3,
            "method": "tools/call",
            "params": { "name": "flock_roster", "arguments": {} }
        }))
        .send()
        .await
        .unwrap();
    let roster_res = parse_mcp_json_or_sse(roster_resp).await;
    let roster_text = roster_res["result"]["content"][0]["text"].as_str().unwrap();
    let roster_json: Value = serde_json::from_str(roster_text).unwrap();
    assert_eq!(roster_json["global_paused"], false);
    assert!(roster_json["peers"].as_array().unwrap().len() >= 2);

    // 5. Call flock_report_status & flock_list_sessions
    let status_resp = http
        .post(&mcp_url)
        .header("Content-Type", "application/json")
        .header("Accept", "application/json, text/event-stream")
        .header("Mcp-Session-Id", &session_id)
        .json(&json!({
            "jsonrpc": "2.0",
            "id": 4,
            "method": "tools/call",
            "params": {
                "name": "flock_report_status",
                "arguments": {
                    "peer_id": "antigravity",
                    "session_id": "conv-mcp-1",
                    "run_state": "idle",
                    "title": "MCP Session"
                }
            }
        }))
        .send()
        .await
        .unwrap();
    let status_res = parse_mcp_json_or_sse(status_resp).await;
    assert!(status_res["result"]["isError"] != true);

    let list_sess_resp = http
        .post(&mcp_url)
        .header("Content-Type", "application/json")
        .header("Accept", "application/json, text/event-stream")
        .header("Mcp-Session-Id", &session_id)
        .json(&json!({
            "jsonrpc": "2.0",
            "id": 5,
            "method": "tools/call",
            "params": {
                "name": "flock_list_sessions",
                "arguments": { "peer_id": "antigravity" }
            }
        }))
        .send()
        .await
        .unwrap();
    let list_sess_res = parse_mcp_json_or_sse(list_sess_resp).await;
    let ls_text = list_sess_res["result"]["content"][0]["text"].as_str().unwrap();
    assert!(ls_text.contains("conv-mcp-1"));

    // 6. Call flock_send (inherits from_peer=antigravity from ?peer=antigravity!) & flock_room_history
    let send_resp = http
        .post(&mcp_url)
        .header("Content-Type", "application/json")
        .header("Accept", "application/json, text/event-stream")
        .header("Mcp-Session-Id", &session_id)
        .json(&json!({
            "jsonrpc": "2.0",
            "id": 6,
            "method": "tools/call",
            "params": {
                "name": "flock_send",
                "arguments": {
                    "room_id": "mcp-room",
                    "targets": [{ "peer_id": "dsh", "session_strategy": "auto" }],
                    "content": "hello from MCP"
                }
            }
        }))
        .send()
        .await
        .unwrap();
    let send_res = parse_mcp_json_or_sse(send_resp).await;
    let send_text = send_res["result"]["content"][0]["text"].as_str().unwrap();
    let send_json: Value = serde_json::from_str(send_text).unwrap();
    assert_eq!(send_json["room_id"], "mcp-room");
    let delivery_id = send_json["deliveries"][0]["id"].as_str().unwrap().to_string();

    // Cancel delivery via REST and verify room history via MCP
    let cancel_resp: DeliveryRecord = http
        .post(format!("http://{addr}/api/v1/deliveries/{delivery_id}/cancel"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(cancel_resp.status, DeliveryStatus::Cancelled);

    let hist_resp = http
        .post(&mcp_url)
        .header("Content-Type", "application/json")
        .header("Accept", "application/json, text/event-stream")
        .header("Mcp-Session-Id", &session_id)
        .json(&json!({
            "jsonrpc": "2.0",
            "id": 7,
            "method": "tools/call",
            "params": {
                "name": "flock_room_history",
                "arguments": { "room_id": "mcp-room" }
            }
        }))
        .send()
        .await
        .unwrap();
    let hist_res = parse_mcp_json_or_sse(hist_resp).await;
    let hist_text = hist_res["result"]["content"][0]["text"].as_str().unwrap();
    assert!(hist_text.contains("hello from MCP"));
}

#[tokio::test]
async fn test_antigravity_register_env_wait_inbox_and_zero_interference_ls() {
    let (addr, state, dir) = start_test_hub().await;
    let mut agy = state.store.get_peer("antigravity").unwrap().unwrap();
    agy.permissions.debounce_ms = 50;
    state.store.upsert_peer(&agy).unwrap();

    // Mock Antigravity ConversationService LS
    let recorded_create_bodies = Arc::new(StdMutex::new(Vec::<Value>::new()));
    let bodies_clone = Arc::clone(&recorded_create_bodies);

    let ls_app = Router::new()
        .route(
            "/product.v1.ConversationService/ListConversations",
            post(|| async {
                Json(json!({
                    "conversations": [{
                        "id": "conv-agy-1",
                        "annotations": { "title": "Main Agy" },
                        "state": { "runState": "RUN_STATE_IDLE", "summary": "Ready" }
                    }]
                }))
            }),
        )
        .route(
            "/product.v1.ConversationService/GetConversation",
            post(|| async {
                Json(json!({
                    "conversation": {
                        "id": "conv-agy-1",
                        "state": { "runState": "RUN_STATE_IDLE" }
                    }
                }))
            }),
        )
        .route(
            "/product.v1.ConversationService/CreateConversation",
            post(
                move |AxumState(bodies): AxumState<Arc<StdMutex<Vec<Value>>>>,
                      Json(body): Json<Value>| async move {
                    bodies.lock().unwrap().push(body);
                    Json(json!({ "conversation": { "id": "conv-agy-new" } }))
                },
            ),
        )
        .with_state(bodies_clone);

    let ls_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let ls_addr = ls_listener.local_addr().unwrap().to_string();
    tokio::spawn(async move {
        axum::serve(ls_listener, ls_app).await.unwrap();
    });

    let http = reqwest::Client::new();
    let secret_csrf = "super-secret-csrf-token-123";
    let reg_resp = http
        .post(format!("http://{addr}/api/v1/adapters/antigravity/register-env"))
        .json(&json!({
            "conversation_id": "conv-agy-1",
            "ls_address": ls_addr,
            "csrf_token": secret_csrf,
            "project_id": "proj-1"
        }))
        .send()
        .await
        .unwrap();
    assert!(reg_resp.status().is_success());

    // Verify CSRF token was NOT written anywhere in flock_home files
    for entry in std::fs::read_dir(dir.path()).unwrap().flatten() {
        if entry.path().is_file() {
            let bytes = std::fs::read(entry.path()).unwrap();
            let text = String::from_utf8_lossy(&bytes);
            assert!(
                !text.contains(secret_csrf),
                "CSRF token must never touch disk!"
            );
        }
    }

    // Start long-poll wait-inbox
    let wait_http = http.clone();
    let wait_url = format!(
        "http://{addr}/api/v1/adapters/antigravity/wait-inbox?session=conv-agy-1&timeout_secs=5"
    );
    let wait_handle = tokio::spawn(async move {
        wait_http
            .get(&wait_url)
            .send()
            .await
            .unwrap()
            .json::<Value>()
            .await
            .unwrap()
    });

    tokio::time::sleep(Duration::from_millis(50)).await;

    // Send message to conv-agy-1 -> released through wait-inbox after debounce
    http.post(format!("http://{addr}/api/v1/messages"))
        .json(&SendMessageRequest {
            from_peer: Some("dsh".to_string()),
            from_session: None,
            room_id: Some("agy-room".to_string()),
            targets: vec![TargetRoute {
                peer_id: "antigravity".to_string(),
                session_strategy: SessionStrategy::Existing {
                    session_id: "conv-agy-1".to_string(),
                },
            }],
            content: "reply from dsh".to_string(),
            reply_to: None,
            attachments: None,
        })
        .send()
        .await
        .unwrap();

    let wait_res = wait_handle.await.unwrap();
    assert_eq!(wait_res["timed_out"], false);
    assert_eq!(wait_res["messages"][0]["content"], "reply from dsh");

    // Test CreateConversation (New strategy) omits "model"
    http.post(format!("http://{addr}/api/v1/messages"))
        .json(&SendMessageRequest {
            from_peer: Some("human".to_string()),
            from_session: None,
            room_id: Some("agy-room".to_string()),
            targets: vec![TargetRoute {
                peer_id: "antigravity".to_string(),
                session_strategy: SessionStrategy::New {
                    title: Some("New Thread".to_string()),
                    cwd: None,
                },
            }],
            content: "spawn new agy conversation".to_string(),
            reply_to: None,
            attachments: None,
        })
        .send()
        .await
        .unwrap();

    tokio::time::sleep(Duration::from_millis(200)).await;
    let bodies = recorded_create_bodies.lock().unwrap();
    assert_eq!(bodies.len(), 1);
    assert!(
        bodies[0].get("model").is_none(),
        "CreateConversation must NOT set model (Zero-Interference)"
    );
}

#[tokio::test]
async fn test_room_affinity_routes_reply_to_origin_waiter() {
    let (addr, state, _dir) = start_test_hub().await;
    for id in ["antigravity", "dsh"] {
        let mut p = state.store.get_peer(id).unwrap().unwrap();
        p.permissions.debounce_ms = 50;
        state.store.upsert_peer(&p).unwrap();
    }

    // Two Antigravity sessions: conv-other (newer, Idle, no waiter) & conv-origin (older, Idle, waiter)
    let now = now_unix_secs();
    state
        .store
        .upsert_session(&SessionRef {
            peer_id: "antigravity".to_string(),
            session_id: "conv-other".to_string(),
            title: Some("Other Unrelated Chat".to_string()),
            workspace_path: None,
            run_state: RunState::Idle,
            updated_at: now + 100,
            summary: None,
        })
        .unwrap();
    state
        .store
        .upsert_session(&SessionRef {
            peer_id: "antigravity".to_string(),
            session_id: "conv-origin".to_string(),
            title: Some("Origin Chat".to_string()),
            workspace_path: None,
            run_state: RunState::Idle,
            updated_at: now,
            summary: None,
        })
        .unwrap();

    let (_ws_tx, _injected) = connect_mock_adapter(&format!("ws://{addr}/ws/adapter/dsh")).await;
    tokio::time::sleep(Duration::from_millis(50)).await;

    let http = reqwest::Client::new();

    // Start wait-inbox on conv-origin
    let wait_http = http.clone();
    let wait_url = format!(
        "http://{addr}/api/v1/adapters/antigravity/wait-inbox?session=conv-origin&timeout_secs=5"
    );
    let wait_handle = tokio::spawn(async move {
        wait_http
            .get(&wait_url)
            .send()
            .await
            .unwrap()
            .json::<Value>()
            .await
            .unwrap()
    });
    tokio::time::sleep(Duration::from_millis(50)).await;

    // conv-origin initiates message to dsh in room-affinity-1
    let init_resp: SendMessageResponse = http
        .post(format!("http://{addr}/api/v1/messages"))
        .json(&SendMessageRequest {
            from_peer: Some("antigravity".to_string()),
            from_session: Some("conv-origin".to_string()),
            room_id: Some("room-affinity-1".to_string()),
            targets: vec![TargetRoute {
                peer_id: "dsh".to_string(),
                session_strategy: SessionStrategy::New {
                    title: Some("Check".to_string()),
                    cwd: None,
                },
            }],
            content: "ping from conv-origin".to_string(),
            reply_to: None,
            attachments: None,
        })
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(init_resp.room_id, "room-affinity-1");

    // DSH replies to antigravity using SessionStrategy::Auto (without specifying session_id)
    let reply_resp: SendMessageResponse = http
        .post(format!("http://{addr}/api/v1/messages"))
        .json(&SendMessageRequest {
            from_peer: Some("dsh".to_string()),
            from_session: Some("dsh-sess-1".to_string()),
            room_id: Some("room-affinity-1".to_string()),
            targets: vec![TargetRoute {
                peer_id: "antigravity".to_string(),
                session_strategy: SessionStrategy::Auto,
            }],
            content: "pong back to origin".to_string(),
            reply_to: None,
            attachments: None,
        })
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();

    assert_eq!(
        reply_resp.deliveries[0].target_session.as_deref(),
        Some("conv-origin"),
        "Auto reply in room must route back to conv-origin rather than newer conv-other"
    );

    let wait_res = wait_handle.await.unwrap();
    assert_eq!(wait_res["timed_out"], false);
    assert_eq!(wait_res["messages"][0]["content"], "pong back to origin");
}

async fn start_hub_with_state(state: Arc<HubState>) -> String {
    spawn_queue_worker(Arc::clone(&state));
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let app = build_router(state);
    tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    format!("127.0.0.1:{}", addr.port())
}

#[tokio::test]
async fn test_auth_bearer_host_origin_and_cors() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    let dir = tempfile::tempdir().unwrap();
    let store = FlockStore::open(dir.path()).unwrap();
    let token = "test-secret-token-64chars".to_string();
    let state = HubState::with_auth_token(store, Some(token.clone()));
    let addr = start_hub_with_state(state).await;

    let http = reqwest::Client::new();

    // 1. GET /healthz requires no auth token
    let hz = http
        .get(format!("http://{addr}/healthz"))
        .send()
        .await
        .unwrap();
    assert_eq!(hz.status().as_u16(), 200);

    // 2. Protected route rejects missing or wrong token
    let unauth = http
        .get(format!("http://{addr}/api/v1/status"))
        .send()
        .await
        .unwrap();
    assert_eq!(unauth.status().as_u16(), 401);

    let wrong = http
        .get(format!("http://{addr}/api/v1/status"))
        .bearer_auth("wrong-token")
        .send()
        .await
        .unwrap();
    assert_eq!(wrong.status().as_u16(), 401);

    // 3. Bearer header and ?token= query succeed
    let ok_hdr = http
        .get(format!("http://{addr}/api/v1/status"))
        .bearer_auth(&token)
        .send()
        .await
        .unwrap();
    assert_eq!(ok_hdr.status().as_u16(), 200);

    let ok_q = http
        .get(format!("http://{addr}/api/v1/status?token={token}"))
        .send()
        .await
        .unwrap();
    assert_eq!(ok_q.status().as_u16(), 200);

    // 4. Disallowed Origin is rejected with 403
    let evil_origin = http
        .get(format!("http://{addr}/api/v1/status"))
        .bearer_auth(&token)
        .header("Origin", "https://evil.example.com")
        .send()
        .await
        .unwrap();
    assert_eq!(evil_origin.status().as_u16(), 403);

    // 5. Allowed Tauri & localhost Origins succeed with matching Access-Control-Allow-Origin
    for allowed_origin in [
        "tauri://localhost",
        "https://tauri.localhost",
        "http://127.0.0.1:1420",
        "http://localhost:5173",
    ] {
        let resp = http
            .get(format!("http://{addr}/api/v1/status"))
            .bearer_auth(&token)
            .header("Origin", allowed_origin)
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status().as_u16(), 200, "origin {allowed_origin} should succeed");
        assert_eq!(
            resp.headers()
                .get("access-control-allow-origin")
                .and_then(|v| v.to_str().ok()),
            Some(allowed_origin)
        );
    }

    // 6. CORS preflight OPTIONS does not require bearer token for allowed origin
    let preflight = http
        .request(reqwest::Method::OPTIONS, format!("http://{addr}/api/v1/rooms"))
        .header("Origin", "http://localhost:1420")
        .header("Access-Control-Request-Method", "PATCH")
        .send()
        .await
        .unwrap();
    assert!(preflight.status().is_success());
    assert_eq!(
        preflight
            .headers()
            .get("access-control-allow-origin")
            .and_then(|v| v.to_str().ok()),
        Some("http://localhost:1420")
    );

    // 7. Disallowed Host header is rejected with 403 (DNS rebinding guard)
    let mut stream = tokio::net::TcpStream::connect(&addr).await.unwrap();
    stream
        .write_all(b"GET /healthz HTTP/1.1\r\nHost: evil.attacker.test:47200\r\nConnection: close\r\n\r\n")
        .await
        .unwrap();
    let mut raw_resp = String::new();
    stream.read_to_string(&mut raw_resp).await.unwrap();
    assert!(
        raw_resp.starts_with("HTTP/1.1 403"),
        "expected 403 for evil Host header, got: {raw_resp}"
    );
}

#[tokio::test]
async fn test_ws_sessions_batch_snapshot_cap_and_filtered_sessions_api() {
    use flock_core::WsUiEvent;

    let (addr, state, _dir) = start_test_hub().await;

    // Seed 65 sessions for dsh
    for i in 1..=65i64 {
        state
            .store
            .upsert_session(&SessionRef {
                peer_id: "dsh".to_string(),
                session_id: format!("sess-{i:03}"),
                title: Some(if i == 64 {
                    "Needle Alpha".to_string()
                } else {
                    format!("Session {i}")
                }),
                workspace_path: Some(if i % 2 == 0 {
                    "/work/flock".to_string()
                } else {
                    "/work/other".to_string()
                }),
                run_state: if i % 3 == 0 {
                    RunState::Busy
                } else {
                    RunState::Idle
                },
                updated_at: 1_000 + i,
                summary: None,
            })
            .unwrap();
    }

    // Connect /ws/ui -> initial Snapshot must cap sessions to top 50 recent per peer
    let (ws_ui, _) = connect_async(format!("ws://{addr}/ws/ui")).await.unwrap();
    let (_ui_write, mut ui_read) = ws_ui.split();

    let first_txt = match ui_read.next().await.unwrap().unwrap() {
        WsMsg::Text(t) => t,
        other => panic!("expected text snapshot, got {other:?}"),
    };
    let snap_ev: WsUiEvent = serde_json::from_str(&first_txt).unwrap();
    match snap_ev {
        WsUiEvent::Snapshot(snap) => {
            let dsh_count = snap.sessions.iter().filter(|s| s.peer_id == "dsh").count();
            assert_eq!(dsh_count, 50, "snapshot should cap to top 50 per peer");
            assert!(snap.sessions.iter().any(|s| s.session_id == "sess-065"));
            assert!(!snap.sessions.iter().any(|s| s.session_id == "sess-001"));
        }
        other => panic!("expected Snapshot, got {other:?}"),
    }

    // Send 80-session SessionsSnapshot on /ws/adapter/dsh -> /ws/ui receives ONE SessionsBatch event
    let (ws_tx, _) = connect_mock_adapter(&format!("ws://{addr}/ws/adapter/dsh")).await;
    let batch_sessions: Vec<SessionRef> = (1..=80i64)
        .map(|i| SessionRef {
            peer_id: "dsh".to_string(),
            session_id: format!("batch-{i:03}"),
            title: Some(format!("Batch {i}")),
            workspace_path: Some("/work/flock".to_string()),
            run_state: RunState::Idle,
            updated_at: 2_000 + i,
            summary: None,
        })
        .collect();
    ws_tx
        .send(WsAdapterMessage::SessionsSnapshot {
            peer_id: "dsh".to_string(),
            sessions: batch_sessions,
        })
        .await
        .unwrap();

    let mut saw_batch = false;
    let mut individual_session_updates = 0usize;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
    while tokio::time::Instant::now() < deadline {
        match tokio::time::timeout(Duration::from_millis(200), ui_read.next()).await {
            Ok(Some(Ok(WsMsg::Text(txt)))) => {
                if let Ok(ev) = serde_json::from_str::<WsUiEvent>(&txt) {
                    match ev {
                        WsUiEvent::SessionsBatch(b) => {
                            assert_eq!(b.peer_id, "dsh");
                            assert_eq!(b.sessions.len(), 80);
                            saw_batch = true;
                        }
                        WsUiEvent::SessionUpdated(_) => {
                            individual_session_updates += 1;
                        }
                        _ => {}
                    }
                }
            }
            _ => {
                if saw_batch {
                    break;
                }
            }
        }
    }
    assert!(saw_batch, "expected single SessionsBatch event on /ws/ui");
    assert_eq!(
        individual_session_updates, 0,
        "must not emit per-session SessionUpdated fanout on SessionsSnapshot"
    );

    // Filtered & paginated GET /api/v1/peers/dsh/sessions
    let http = reqwest::Client::new();
    let resp: Value = http
        .get(format!(
            "http://{addr}/api/v1/peers/dsh/sessions?workspace_path=flock&query=batch-07&limit=5&offset=0"
        ))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let sess_arr = resp["sessions"].as_array().unwrap();
    assert_eq!(sess_arr.len(), 5);
    assert_eq!(sess_arr[0]["session_id"], "batch-079");
}

#[tokio::test]
async fn test_delivery_retry_backoff_and_manual_retry() {
    let (addr, state, _dir) = start_test_hub().await;
    let mut dsh = state.store.get_peer("dsh").unwrap().unwrap();
    dsh.permissions.debounce_ms = 20;
    dsh.permissions.max_retries = 3;
    dsh.permissions.retry_backoff_ms = 80;
    state.store.upsert_peer(&dsh).unwrap();

    // Connect adapter that ALWAYS rejects inject_prompt
    let (ws_stream, _) = connect_async(format!("ws://{addr}/ws/adapter/dsh"))
        .await
        .unwrap();
    let (mut write, mut read) = ws_stream.split();
    let (out_tx, mut out_rx) = mpsc::channel::<WsAdapterMessage>(32);
    let attempts_seen = Arc::new(StdMutex::new(0usize));
    let attempts_clone = Arc::clone(&attempts_seen);
    let out_tx_clone = out_tx.clone();

    tokio::spawn(async move {
        while let Some(msg) = out_rx.recv().await {
            let txt = serde_json::to_string(&msg).unwrap();
            if write.send(WsMsg::Text(txt.into())).await.is_err() {
                break;
            }
        }
    });
    tokio::spawn(async move {
        while let Some(Ok(WsMsg::Text(txt))) = read.next().await {
            if let Ok(WsAdapterMessage::RpcRequest { id, method, .. }) =
                serde_json::from_str::<WsAdapterMessage>(&txt)
            {
                if method == "inject_prompt" {
                    *attempts_clone.lock().unwrap() += 1;
                    let _ = out_tx_clone
                        .send(WsAdapterMessage::RpcResponse {
                            id,
                            ok: false,
                            result: None,
                            error: Some("transient error".to_string()),
                        })
                        .await;
                }
            }
        }
    });

    out_tx
        .send(WsAdapterMessage::SessionsSnapshot {
            peer_id: "dsh".to_string(),
            sessions: vec![SessionRef {
                peer_id: "dsh".to_string(),
                session_id: "sess-retry".to_string(),
                title: None,
                workspace_path: None,
                run_state: RunState::Idle,
                updated_at: now_unix_secs(),
                summary: None,
            }],
        })
        .await
        .unwrap();
    tokio::time::sleep(Duration::from_millis(40)).await;

    let http = reqwest::Client::new();
    let send_resp: SendMessageResponse = http
        .post(format!("http://{addr}/api/v1/messages"))
        .json(&SendMessageRequest {
            from_peer: Some("human".to_string()),
            from_session: None,
            room_id: None,
            targets: vec![TargetRoute {
                peer_id: "dsh".to_string(),
                session_strategy: SessionStrategy::Existing {
                    session_id: "sess-retry".to_string(),
                },
            }],
            content: "retry test".to_string(),
            reply_to: None,
            attachments: None,
        })
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let del_id = send_resp.deliveries[0].id.clone();

    // Wait for 3 attempts with backoff (80ms + 160ms + debounces)
    let deadline = tokio::time::Instant::now() + Duration::from_secs(4);
    let mut final_del = None;
    while tokio::time::Instant::now() < deadline {
        let d = state.store.get_delivery(&del_id).unwrap().unwrap();
        if d.status == DeliveryStatus::Failed {
            final_del = Some(d);
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }

    let final_del = final_del.expect("delivery should become Failed after max_retries=3");
    assert_eq!(final_del.attempts, 3);
    assert_eq!(*attempts_seen.lock().unwrap(), 3);
    assert!(final_del.last_error.as_deref().unwrap_or("").contains("transient error"));

    // Pause deliveries, then manually retry via POST /api/v1/deliveries/{id}/retry
    http.post(format!("http://{addr}/api/v1/control/pause"))
        .send()
        .await
        .unwrap();
    let retried: DeliveryRecord = http
        .post(format!("http://{addr}/api/v1/deliveries/{del_id}/retry"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(retried.status, DeliveryStatus::Queued);
    assert_eq!(retried.last_error, None);
    assert_eq!(retried.next_retry_at, None);
}

#[tokio::test]
async fn test_room_update_delete_and_message_search() {
    use flock_core::{MessageSearchHit, Room, WsUiEvent};

    let (addr, _state, _dir) = start_test_hub().await;
    let http = reqwest::Client::new();

    // Connect /ws/ui to verify RoomUpdated and RoomDeleted events
    let (ws_ui, _) = connect_async(format!("ws://{addr}/ws/ui")).await.unwrap();
    let (_ui_write, mut ui_read) = ws_ui.split();
    let _ = ui_read.next().await; // consume Snapshot

    // Create two rooms with messages
    let r1: SendMessageResponse = http
        .post(format!("http://{addr}/api/v1/messages"))
        .json(&SendMessageRequest {
            from_peer: Some("human".to_string()),
            from_session: None,
            room_id: Some("room-search-1".to_string()),
            targets: vec![TargetRoute {
                peer_id: "antigravity".to_string(),
                session_strategy: SessionStrategy::Auto,
            }],
            content: "请优化广告投放预算分配".to_string(),
            reply_to: None,
            attachments: None,
        })
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(r1.room_id, "room-search-1");

    http.post(format!("http://{addr}/api/v1/messages"))
        .json(&SendMessageRequest {
            from_peer: Some("human".to_string()),
            from_session: None,
            room_id: Some("room-search-2".to_string()),
            targets: vec![TargetRoute {
                peer_id: "antigravity".to_string(),
                session_strategy: SessionStrategy::Auto,
            }],
            content: "Run search benchmark suite".to_string(),
            reply_to: None,
            attachments: None,
        })
        .send()
        .await
        .unwrap();

    // Search CJK messages
    let cjk_hits: Vec<MessageSearchHit> = http
        .get(format!(
            "http://{addr}/api/v1/messages/search?q={}",
            "广告投放"
        ))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(cjk_hits.len(), 1);
    assert_eq!(cjk_hits[0].message.room_id, "room-search-1");
    assert!(cjk_hits[0].snippet.contains("广告投放"));

    // Search filtered by room_id
    let en_hits: Vec<MessageSearchHit> = http
        .get(format!(
            "http://{addr}/api/v1/messages/search?q=benchmark&room_id=room-search-2&limit=10"
        ))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(en_hits.len(), 1);
    assert_eq!(en_hits[0].message.room_id, "room-search-2");

    // PATCH /api/v1/rooms/{id}
    let updated_room: Room = http
        .patch(format!("http://{addr}/api/v1/rooms/room-search-1"))
        .json(&json!({ "title": "广告投放专室", "archived": true }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(updated_room.title, "广告投放专室");
    assert!(updated_room.archived);

    // DELETE /api/v1/rooms/{id}
    let del_resp: Value = http
        .delete(format!("http://{addr}/api/v1/rooms/room-search-1"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(del_resp["deleted"], true);

    let after_del = http
        .get(format!("http://{addr}/api/v1/rooms/room-search-1/messages"))
        .send()
        .await
        .unwrap();
    assert_eq!(after_del.status().as_u16(), 404);

    // Verify RoomUpdated & RoomDeleted reached /ws/ui
    let mut saw_updated = false;
    let mut saw_deleted = false;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
    while tokio::time::Instant::now() < deadline && !(saw_updated && saw_deleted) {
        if let Ok(Some(Ok(WsMsg::Text(txt)))) =
            tokio::time::timeout(Duration::from_millis(200), ui_read.next()).await
        {
            if let Ok(ev) = serde_json::from_str::<WsUiEvent>(&txt) {
                match ev {
                    WsUiEvent::RoomUpdated(r) if r.id == "room-search-1" => saw_updated = true,
                    WsUiEvent::RoomDeleted(d) if d.id == "room-search-1" => saw_deleted = true,
                    _ => {}
                }
            }
        }
    }
    assert!(saw_updated, "expected RoomUpdated broadcast");
    assert!(saw_deleted, "expected RoomDeleted broadcast");
}

#[tokio::test]
async fn test_sessiongraph_rest_and_mcp_tool() {
    use flock_sessiongraph::{SessionGraphConfig, SessionGraphEngine};

    let dir = tempfile::tempdir().unwrap();
    let claude_root = dir.path().join("claude_projects");
    let proj_dir = claude_root.join("-Users-dev-flock");
    std::fs::create_dir_all(&proj_dir).unwrap();
    std::fs::write(
        proj_dir.join("sg-test-1.jsonl"),
        [
            r#"{"type":"user","cwd":"/Users/dev/flock","sessionId":"sg-test-1","timestamp":"2026-12-03T12:00:00Z","message":{"role":"user","content":"跨端 SessionGraph 检索测试"}}"#,
            r#"{"type":"assistant","cwd":"/Users/dev/flock","sessionId":"sg-test-1","timestamp":"2026-12-03T12:00:05Z","message":{"role":"assistant","content":[{"type":"text","text":"已完成索引与搜索集成。"}]}}"#,
        ]
        .join("\n"),
    )
    .unwrap();

    let mut cfg = SessionGraphConfig::isolated(dir.path().join("sessiongraph.db"));
    cfg.claude_root = Some(claude_root);
    let engine = Arc::new(SessionGraphEngine::new(cfg));

    let store = FlockStore::open(dir.path()).unwrap();
    let state = HubState::with_sessiongraph(store, engine);
    let addr = start_hub_with_state(state).await;

    let http = reqwest::Client::new();

    // 1. GET /api/v1/sessiongraph/status (before indexing)
    let st_before: Value = http
        .get(format!("http://{addr}/api/v1/sessiongraph/status"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(st_before["indexed"], false);

    // 2. POST /api/v1/sessiongraph/query (index)
    let idx_res: Value = http
        .post(format!("http://{addr}/api/v1/sessiongraph/query"))
        .json(&json!({ "operation": "index", "force": true }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(idx_res["operation"], "index");
    assert_eq!(idx_res["sessions"], 1);

    // 3. POST /api/v1/sessiongraph/query (search)
    let search_res: Value = http
        .post(format!("http://{addr}/api/v1/sessiongraph/query"))
        .json(&json!({ "query": "检索测试", "limit": 5 }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(search_res["operation"], "search");
    assert_eq!(search_res["total"], 1);

    // 4. MCP flock_sessiongraph tool + flock_list_sessions filter
    let mcp_url = format!("http://{addr}/mcp?peer=antigravity");
    let init_resp = http
        .post(&mcp_url)
        .header("Content-Type", "application/json")
        .header("Accept", "application/json, text/event-stream")
        .json(&json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": {
                "protocolVersion": "2025-03-26",
                "capabilities": {},
                "clientInfo": { "name": "sg-test", "version": "0.1.0" }
            }
        }))
        .send()
        .await
        .unwrap();
    let session_id = init_resp
        .headers()
        .get("mcp-session-id")
        .unwrap()
        .to_str()
        .unwrap()
        .to_string();

    http.post(&mcp_url)
        .header("Content-Type", "application/json")
        .header("Accept", "application/json, text/event-stream")
        .header("Mcp-Session-Id", &session_id)
        .json(&json!({ "jsonrpc": "2.0", "method": "notifications/initialized" }))
        .send()
        .await
        .unwrap();

    let list_resp = http
        .post(&mcp_url)
        .header("Content-Type", "application/json")
        .header("Accept", "application/json, text/event-stream")
        .header("Mcp-Session-Id", &session_id)
        .json(&json!({ "jsonrpc": "2.0", "id": 2, "method": "tools/list", "params": {} }))
        .send()
        .await
        .unwrap();
    let list_body = parse_mcp_json_or_sse(list_resp).await;
    let tool_names: Vec<&str> = list_body["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["name"].as_str().unwrap())
        .collect();
    assert!(tool_names.contains(&"flock_sessiongraph"));

    let sg_mcp_resp = http
        .post(&mcp_url)
        .header("Content-Type", "application/json")
        .header("Accept", "application/json, text/event-stream")
        .header("Mcp-Session-Id", &session_id)
        .json(&json!({
            "jsonrpc": "2.0",
            "id": 3,
            "method": "tools/call",
            "params": {
                "name": "flock_sessiongraph",
                "arguments": {
                    "operation": "search",
                    "query": "索引与搜索",
                    "source": "claude",
                    "limit": 5
                }
            }
        }))
        .send()
        .await
        .unwrap();
    let sg_mcp_body = parse_mcp_json_or_sse(sg_mcp_resp).await;
    let sg_text = sg_mcp_body["result"]["content"][0]["text"].as_str().unwrap();
    let sg_json: Value = serde_json::from_str(sg_text).unwrap();
    assert_eq!(sg_json["total"], 1);
    assert_eq!(sg_json["hits"][0]["sessionId"], "sg-test-1");
}

#[tokio::test]
async fn test_sessiongraph_first_run_gate_discover_and_streaming_sync() {
    use flock_core::{SessionGraphSetupResponse, SessionGraphSourceDiscovery, WsUiEvent};
    use flock_sessiongraph::{SessionGraphConfig, SessionGraphEngine};

    let dir = tempfile::tempdir().unwrap();
    let claude_root = dir.path().join("claude_projects");
    let proj_dir = claude_root.join("-Users-dev-flock");
    std::fs::create_dir_all(&proj_dir).unwrap();
    std::fs::write(
        proj_dir.join("sg-sync-1.jsonl"),
        [
            r#"{"type":"user","cwd":"/Users/dev/flock","sessionId":"sg-sync-1","timestamp":"2026-12-03T12:00:00Z","message":{"role":"user","content":"流式索引同步测试"}}"#,
            r#"{"type":"assistant","cwd":"/Users/dev/flock","sessionId":"sg-sync-1","timestamp":"2026-12-03T12:00:05Z","message":{"role":"assistant","content":[{"type":"text","text":"已完成首次向导同步。"}]}}"#,
        ]
        .join("\n"),
    )
    .unwrap();

    let sg_db_path = dir.path().join("sessiongraph.db");
    let sg_cfg_path = dir.path().join("sessiongraph.json");
    let mut cfg = SessionGraphConfig::isolated(sg_db_path.clone());
    cfg.claude_root = Some(claude_root);
    let engine = Arc::new(SessionGraphEngine::new(cfg));

    let store = FlockStore::open(dir.path()).unwrap();
    let state = HubState::with_options(
        store,
        None,
        engine,
        sg_cfg_path.clone(),
        Arc::new(flock_hub::LiveHarnessManager),
    );

    // 1. Uninitialized boot MUST NOT auto-index
    state.spawn_background_index();
    tokio::time::sleep(Duration::from_millis(120)).await;
    assert!(
        !sg_db_path.exists(),
        "spawn_background_index must NOT create index DB before first-run setup"
    );

    let addr = start_hub_with_state(Arc::clone(&state)).await;
    let http = reqwest::Client::new();

    // 2. GET /api/v1/sessiongraph/setup -> initialized: false
    let setup_before: SessionGraphSetupResponse = http
        .get(format!("http://{addr}/api/v1/sessiongraph/setup"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(!setup_before.initialized);
    assert!(setup_before.enabled_sources.is_empty());
    assert!(!setup_before.syncing);

    // 3. GET /api/v1/sessiongraph/discover -> all 5 sources, claude available with 1 session
    let discover_val: Value = http
        .get(format!("http://{addr}/api/v1/sessiongraph/discover"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let sources: Vec<SessionGraphSourceDiscovery> =
        serde_json::from_value(discover_val["sources"].clone()).unwrap();
    assert_eq!(sources.len(), 5);
    let claude_info = sources.iter().find(|s| s.source == "claude").unwrap();
    assert!(claude_info.available);
    assert_eq!(claude_info.session_count, 1);
    assert!(claude_info.total_bytes > 0);
    assert!(!sg_db_path.exists(), "discover must be strictly read-only");

    // 4. Empty sources rejected with 400
    let bad_sync = http
        .post(format!("http://{addr}/api/v1/sessiongraph/sync"))
        .json(&json!({ "sources": [], "force": false, "save_setup": true }))
        .send()
        .await
        .unwrap();
    assert_eq!(bad_sync.status().as_u16(), 400);

    // 5. Connect /ws/ui and trigger POST /api/v1/sessiongraph/sync
    let (ws_ui, _) = connect_async(format!("ws://{addr}/ws/ui")).await.unwrap();
    let (_ui_write, mut ui_read) = ws_ui.split();
    let _ = ui_read.next().await; // consume Snapshot

    let sync_resp: Value = http
        .post(format!("http://{addr}/api/v1/sessiongraph/sync"))
        .json(&json!({ "sources": ["claude"], "force": true, "save_setup": true }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(sync_resp["started"], true);
    let run_id = sync_resp["run_id"].as_str().unwrap().to_string();
    assert!(run_id.starts_with("sg-"));

    let mut saw_done = false;
    let mut done_report = None;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    while tokio::time::Instant::now() < deadline && !saw_done {
        if let Ok(Some(Ok(WsMsg::Text(txt)))) =
            tokio::time::timeout(Duration::from_millis(250), ui_read.next()).await
        {
            if let Ok(WsUiEvent::SessionGraphProgress(prog)) = serde_json::from_str::<WsUiEvent>(&txt)
            {
                assert_eq!(prog.run_id, run_id);
                if prog.phase == "done" {
                    saw_done = true;
                    done_report = prog.report;
                }
            }
        }
    }
    assert!(saw_done, "expected SessionGraphProgress phase=done over /ws/ui");
    let report = done_report.expect("done event should carry report");
    assert_eq!(report["sessions"], 1);

    // 6. Setup config saved and /setup + /sync-status reflect initialized state
    assert!(sg_cfg_path.is_file());
    let setup_after: SessionGraphSetupResponse = http
        .get(format!("http://{addr}/api/v1/sessiongraph/setup"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(setup_after.initialized);
    assert_eq!(setup_after.enabled_sources, vec!["claude".to_string()]);
    assert!(!setup_after.syncing);
    assert_eq!(
        setup_after.progress.as_ref().map(|p| p.phase.as_str()),
        Some("done")
    );

    let sync_status: Value = http
        .get(format!("http://{addr}/api/v1/sessiongraph/sync-status"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(sync_status["syncing"], false);
    assert_eq!(sync_status["progress"]["phase"], "done");
}
