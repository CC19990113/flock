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
