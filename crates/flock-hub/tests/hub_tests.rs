use axum::{
    extract::State as AxumState,
    routing::post,
    Json, Router,
};
use flock_core::{
    now_unix_ms, now_unix_secs, ChatMessage, DeliveryRecord, DeliveryStatus,
    MessageWorkRecordResponse, PeerProfile, RunState, SendMessageRequest, SendMessageResponse,
    SessionRef, SessionStrategy, StreamDeltaKind, TargetRoute, WorkStepKind, WsAdapterMessage,
    WsAdapterTransport, WsUiEvent,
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
                room_title: None,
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
            room_title: None,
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
            room_title: None,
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
            room_title: None,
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
            room_title: None,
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
            room_title: None,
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
            room_title: None,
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
            room_title: None,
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
            room_title: None,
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
            room_title: None,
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
            room_title: None,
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
            room_title: None,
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
            room_title: None,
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
            room_title: None,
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
            room_title: None,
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
            room_title: None,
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
            room_title: None,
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

    // 3. GET /api/v1/sessiongraph/discover -> all 7 sources, claude available with 1 session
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
    assert_eq!(sources.len(), 7);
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

#[cfg(unix)]
fn write_mock_cli_script(dir: &std::path::Path, name: &str, body: &str) -> std::path::PathBuf {
    use std::os::unix::fs::PermissionsExt;
    let path = dir.join(name);
    let content = format!("#!/bin/sh\nset -eu\n{body}\n");
    std::fs::write(&path, content).unwrap();
    let mut perms = std::fs::metadata(&path).unwrap().permissions();
    perms.set_mode(0o755);
    std::fs::set_permissions(&path, perms).unwrap();
    path
}

fn make_cli_peer(id: &str, kind: flock_core::HarnessKind, debounce_ms: u64) -> PeerProfile {
    use flock_core::{PeerEndpoint, PeerPermissions};
    PeerProfile {
        id: id.to_string(),
        display_name: id.to_string(),
        harness_kind: kind,
        capabilities: vec!["coding".to_string(), "cli".to_string()],
        description: format!("{id} CLI peer"),
        endpoint: PeerEndpoint::Local,
        permissions: PeerPermissions {
            debounce_ms,
            max_retries: 3,
            retry_backoff_ms: 150,
            ..Default::default()
        },
    }
}

#[cfg(unix)]
#[tokio::test]
async fn test_cli_runner_new_session_posts_reply_and_discovers_session_id() {
    use flock_core::{HarnessKind, PeerStatusSummary};
    use flock_hub::CliRunner;
    use std::collections::HashMap;

    let dir = tempfile::tempdir().unwrap();
    let workspace = dir.path().join("my_project");
    std::fs::create_dir_all(&workspace).unwrap();
    let args_log = dir.path().join("args.log");
    let pwd_log = dir.path().join("pwd.log");

    let script = write_mock_cli_script(
        dir.path(),
        "mock-claude",
        &format!(
            r#"pwd > "{}"
printf '%s\n' "$@" > "{}"
printf '%s\n' '{{"type":"result","is_error":false,"result":"Hello from Claude mock!","session_id":"claude-new-99"}}'"#,
            pwd_log.display(),
            args_log.display()
        ),
    );

    let mut overrides = HashMap::new();
    overrides.insert(HarnessKind::ClaudeCode, script);
    let runner = Arc::new(CliRunner::with_overrides(
        overrides,
        false,
        Duration::from_secs(10),
    ));

    let store = FlockStore::open(dir.path()).unwrap();
    store
        .upsert_peer(&make_cli_peer("claude", HarnessKind::ClaudeCode, 60))
        .unwrap();
    let state = HubState::with_cli_runner(store, runner);
    let addr = start_hub_with_state(Arc::clone(&state)).await;
    let http = reqwest::Client::new();

    // Verify peer shows online via CLI runner availability (no WS adapter connected)
    let peers: Vec<PeerStatusSummary> = http
        .get(format!("http://{addr}/api/v1/peers"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let claude_summary = peers.iter().find(|p| p.profile.id == "claude").unwrap();
    assert!(claude_summary.online);

    // Send New { cwd, title } message to claude
    let resp = http
        .post(format!("http://{addr}/api/v1/messages"))
        .json(&SendMessageRequest {
            from_peer: Some("human".to_string()),
            from_session: None,
            room_id: Some("room-cli-new".to_string()),
            targets: vec![TargetRoute {
                peer_id: "claude".to_string(),
                session_strategy: SessionStrategy::New {
                    title: Some("M3 Audit".to_string()),
                    cwd: Some(workspace.to_string_lossy().into_owned()),
                },
            }],
            content: "Please inspect the repo".to_string(),
            reply_to: None,
            room_title: None,
            attachments: None,
        })
        .send()
        .await
        .unwrap();
    assert!(resp.status().is_success());
    let send_body: SendMessageResponse = resp.json().await.unwrap();
    let del_id = send_body.deliveries[0].id.clone();
    let orig_msg_id = send_body.message_id.clone();

    // Wait for Delivered
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    let mut final_del = None;
    while tokio::time::Instant::now() < deadline {
        if let Some(d) = state.store.get_delivery(&del_id).unwrap() {
            if d.status == DeliveryStatus::Delivered {
                final_del = Some(d);
                break;
            }
        }
        tokio::time::sleep(Duration::from_millis(40)).await;
    }
    let final_del = final_del.expect("expected delivery to reach Delivered");
    assert_eq!(final_del.target_session.as_deref(), Some("claude-new-99"));

    // Verify argv and cwd (and zero-interference: no --model / --provider / --api-key)
    let recorded_args = std::fs::read_to_string(&args_log).unwrap();
    let arg_lines: Vec<&str> = recorded_args.lines().collect();
    assert!(arg_lines.contains(&"-p"));
    assert!(arg_lines.contains(&"--output-format"));
    assert!(arg_lines.contains(&"stream-json"));
    assert!(arg_lines.contains(&"--verbose"));
    assert!(arg_lines.contains(&"--include-partial-messages"));
    assert!(arg_lines.contains(&"--name"));
    assert!(arg_lines.contains(&"M3 Audit"));
    assert!(!recorded_args.contains("--model"));
    assert!(!recorded_args.contains("--provider"));
    assert!(!recorded_args.contains("api-key"));
    assert!(recorded_args.contains("Please inspect the repo"));

    let recorded_pwd = std::fs::read_to_string(&pwd_log).unwrap();
    assert_eq!(
        std::fs::canonicalize(recorded_pwd.trim()).unwrap(),
        std::fs::canonicalize(&workspace).unwrap()
    );

    // Verify assistant reply posted to Room with no self-loop deliveries
    let msgs = state.store.list_room_messages("room-cli-new", 20).unwrap();
    assert_eq!(msgs.len(), 2);
    let reply = &msgs[1];
    assert_eq!(reply.from_peer, "claude");
    assert_eq!(reply.from_session.as_deref(), Some("claude-new-99"));
    assert_eq!(reply.reply_to.as_deref(), Some(orig_msg_id.as_str()));
    assert_eq!(reply.hop_count, 1);
    assert_eq!(reply.content, "Hello from Claude mock!");

    let all_deliveries = state.store.list_deliveries(None, 50).unwrap();
    assert_eq!(all_deliveries.len(), 1, "reply must never trigger self-loop deliveries");

    // Verify session upserted as Idle with workspace & summary
    let stored_sess = state
        .store
        .get_session("claude", "claude-new-99")
        .unwrap()
        .expect("discovered session should be stored");
    assert_eq!(stored_sess.run_state, RunState::Idle);
    assert_eq!(
        stored_sess.workspace_path.as_deref(),
        Some(workspace.to_string_lossy().as_ref())
    );
    assert_eq!(stored_sess.title.as_deref(), Some("M3 Audit"));
    assert_eq!(stored_sess.summary.as_deref(), Some("Hello from Claude mock!"));
}

#[cfg(unix)]
#[tokio::test]
async fn test_cli_runner_existing_session_resume_and_workspace_lookup() {
    use flock_core::HarnessKind;
    use flock_hub::CliRunner;
    use flock_sessiongraph::{IndexRequest, SessionGraphConfig, SessionGraphEngine};
    use std::collections::HashMap;

    let dir = tempfile::tempdir().unwrap();
    let real_workspace = dir.path().join("sg_workspace");
    std::fs::create_dir_all(&real_workspace).unwrap();
    let wp_str = real_workspace.to_string_lossy().into_owned();

    // Seed SessionGraph with a historical Claude session pointing to real_workspace
    let claude_root = dir.path().join("claude_projects");
    let proj_dir = claude_root.join("-tmp-sg-workspace");
    std::fs::create_dir_all(&proj_dir).unwrap();
    std::fs::write(
        proj_dir.join("claude-hist-42.jsonl"),
        format!(
            "{}\n{}\n",
            json!({
                "type": "user",
                "cwd": wp_str,
                "sessionId": "claude-hist-42",
                "timestamp": "2026-12-03T10:00:00Z",
                "message": { "role": "user", "content": "Initial task" }
            }),
            json!({
                "type": "assistant",
                "cwd": wp_str,
                "sessionId": "claude-hist-42",
                "timestamp": "2026-12-03T10:00:05Z",
                "message": { "role": "assistant", "content": [{ "type": "text", "text": "Done initial task" }] }
            })
        ),
    )
    .unwrap();

    let mut sg_cfg = SessionGraphConfig::isolated(dir.path().join("sessiongraph.db"));
    sg_cfg.claude_root = Some(claude_root);
    let sg_engine = Arc::new(SessionGraphEngine::new(sg_cfg));
    let report = sg_engine
        .index(IndexRequest {
            force: true,
            ..Default::default()
        })
        .unwrap();
    assert_eq!(report.sessions, 1);

    let args_log = dir.path().join("resume_args.log");
    let pwd_log = dir.path().join("resume_pwd.log");
    let script = write_mock_cli_script(
        dir.path(),
        "mock-claude-resume",
        &format!(
            r#"pwd > "{}"
printf '%s\n' "$@" > "{}"
printf '%s\n' '{{"type":"result","is_error":false,"result":"Resumed session reply","session_id":"claude-hist-42"}}'"#,
            pwd_log.display(),
            args_log.display()
        ),
    );

    let mut overrides = HashMap::new();
    overrides.insert(HarnessKind::ClaudeCode, script);
    let runner = Arc::new(CliRunner::with_overrides(
        overrides,
        false,
        Duration::from_secs(10),
    ));

    let store = FlockStore::open(dir.path()).unwrap();
    store
        .upsert_peer(&make_cli_peer("claude", HarnessKind::ClaudeCode, 60))
        .unwrap();
    let state = HubState::with_sessiongraph_and_cli_runner(store, sg_engine, runner);
    let addr = start_hub_with_state(Arc::clone(&state)).await;
    let http = reqwest::Client::new();

    // Target Existing { session_id: "claude-hist-42" } (NOT in flock-store yet; workspace comes from SessionGraph)
    let send_body: SendMessageResponse = http
        .post(format!("http://{addr}/api/v1/messages"))
        .json(&SendMessageRequest {
            from_peer: Some("human".to_string()),
            from_session: None,
            room_id: Some("room-cli-resume".to_string()),
            targets: vec![TargetRoute {
                peer_id: "claude".to_string(),
                session_strategy: SessionStrategy::Existing {
                    session_id: "claude-hist-42".to_string(),
                },
            }],
            content: "Continue from where we stopped".to_string(),
            reply_to: None,
            room_title: None,
            attachments: None,
        })
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let del_id = send_body.deliveries[0].id.clone();

    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    let mut delivered = false;
    while tokio::time::Instant::now() < deadline {
        if let Some(d) = state.store.get_delivery(&del_id).unwrap() {
            if d.status == DeliveryStatus::Delivered {
                delivered = true;
                break;
            }
        }
        tokio::time::sleep(Duration::from_millis(40)).await;
    }
    assert!(delivered, "expected resume delivery to complete");

    let recorded_args = std::fs::read_to_string(&args_log).unwrap();
    let lines: Vec<&str> = recorded_args.lines().collect();
    let resume_pos = lines
        .iter()
        .position(|l| *l == "--resume")
        .expect("expected --resume flag");
    assert_eq!(lines.get(resume_pos + 1).copied(), Some("claude-hist-42"));

    let recorded_pwd = std::fs::read_to_string(&pwd_log).unwrap();
    assert_eq!(
        std::fs::canonicalize(recorded_pwd.trim()).unwrap(),
        std::fs::canonicalize(&real_workspace).unwrap()
    );

    let msgs = state.store.list_room_messages("room-cli-resume", 20).unwrap();
    assert_eq!(msgs.len(), 2);
    assert_eq!(msgs[1].content, "Resumed session reply");
    assert_eq!(msgs[1].from_session.as_deref(), Some("claude-hist-42"));
}

#[cfg(unix)]
#[tokio::test]
async fn test_cli_runner_busy_aware_gating_queues_second_message_until_idle() {
    use flock_core::HarnessKind;
    use flock_hub::CliRunner;
    use std::collections::HashMap;

    let dir = tempfile::tempdir().unwrap();
    let count_file = dir.path().join("invocations.txt");
    let started_file = dir.path().join("run1.started");
    let events_file = dir.path().join("events.log");

    // Invocation 1 signals start and sleeps 0.5s; invocation 2 returns immediately.
    let script = write_mock_cli_script(
        dir.path(),
        "mock-claude-slow",
        &format!(
            r#"n=0
if [ -f "{count}" ]; then n=$(cat "{count}"); fi
n=$((n + 1))
printf '%s' "$n" > "{count}"
printf 'start-%s\n' "$n" >> "{events}"
if [ "$n" -eq 1 ]; then
  touch "{started}"
  sleep 0.5
fi
printf 'end-%s\n' "$n" >> "{events}"
printf '{{"type":"result","is_error":false,"result":"Reply #%s","session_id":"claude-busy-1"}}\n' "$n""#,
            count = count_file.display(),
            events = events_file.display(),
            started = started_file.display(),
        ),
    );

    let mut overrides = HashMap::new();
    overrides.insert(HarnessKind::ClaudeCode, script);
    let runner = Arc::new(CliRunner::with_overrides(
        overrides,
        false,
        Duration::from_secs(10),
    ));

    let store = FlockStore::open(dir.path()).unwrap();
    store
        .upsert_peer(&make_cli_peer("claude", HarnessKind::ClaudeCode, 80))
        .unwrap();
    let state = HubState::with_cli_runner(store, runner);
    let addr = start_hub_with_state(Arc::clone(&state)).await;
    let http = reqwest::Client::new();

    // Send message 1
    let resp1: SendMessageResponse = http
        .post(format!("http://{addr}/api/v1/messages"))
        .json(&SendMessageRequest {
            from_peer: Some("human".to_string()),
            from_session: None,
            room_id: Some("room-cli-busy".to_string()),
            targets: vec![TargetRoute {
                peer_id: "claude".to_string(),
                session_strategy: SessionStrategy::Existing {
                    session_id: "claude-busy-1".to_string(),
                },
            }],
            content: "First prompt".to_string(),
            reply_to: None,
            room_title: None,
            attachments: None,
        })
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let del1 = resp1.deliveries[0].id.clone();

    // Wait until invocation 1 is actively running
    let start_wait = tokio::time::Instant::now() + Duration::from_secs(3);
    while tokio::time::Instant::now() < start_wait && !started_file.exists() {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(started_file.exists(), "invocation 1 should have started");
    assert!(state.cli_runner.is_session_busy("claude", "claude-busy-1"));

    // Send message 2 while invocation 1 is Busy
    let resp2: SendMessageResponse = http
        .post(format!("http://{addr}/api/v1/messages"))
        .json(&SendMessageRequest {
            from_peer: Some("human".to_string()),
            from_session: None,
            room_id: Some("room-cli-busy".to_string()),
            targets: vec![TargetRoute {
                peer_id: "claude".to_string(),
                session_strategy: SessionStrategy::Existing {
                    session_id: "claude-busy-1".to_string(),
                },
            }],
            content: "Second prompt while busy".to_string(),
            reply_to: None,
            room_title: None,
            attachments: None,
        })
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let del2 = resp2.deliveries[0].id.clone();

    // Wait past debounce_ms (80ms) while invocation 1 is still sleeping -> del2 MUST be WaitingIdle!
    tokio::time::sleep(Duration::from_millis(180)).await;
    let d2_mid = state.store.get_delivery(&del2).unwrap().unwrap();
    assert_eq!(
        d2_mid.status,
        DeliveryStatus::WaitingIdle,
        "second message must stay WaitingIdle while CLI session is Busy"
    );
    assert_eq!(std::fs::read_to_string(&count_file).unwrap().trim(), "1");

    // Wait for both deliveries to finish
    let done_wait = tokio::time::Instant::now() + Duration::from_secs(5);
    while tokio::time::Instant::now() < done_wait {
        let s1 = state.store.get_delivery(&del1).unwrap().unwrap().status;
        let s2 = state.store.get_delivery(&del2).unwrap().unwrap().status;
        if s1 == DeliveryStatus::Delivered && s2 == DeliveryStatus::Delivered {
            break;
        }
        tokio::time::sleep(Duration::from_millis(40)).await;
    }
    assert_eq!(
        state.store.get_delivery(&del1).unwrap().unwrap().status,
        DeliveryStatus::Delivered
    );
    assert_eq!(
        state.store.get_delivery(&del2).unwrap().unwrap().status,
        DeliveryStatus::Delivered
    );

    // Confirm strict non-overlapping order: start-1 -> end-1 -> start-2 -> end-2
    let events: Vec<String> = std::fs::read_to_string(&events_file)
        .unwrap()
        .lines()
        .map(str::to_string)
        .collect();
    assert_eq!(events, vec!["start-1", "end-1", "start-2", "end-2"]);
    assert!(!state.cli_runner.is_session_busy("claude", "claude-busy-1"));
}

#[cfg(unix)]
#[tokio::test]
async fn test_cli_runner_failure_and_exponential_backoff_retry() {
    use flock_core::HarnessKind;
    use flock_hub::CliRunner;
    use std::collections::HashMap;

    let dir = tempfile::tempdir().unwrap();
    let attempt_file = dir.path().join("attempt.txt");

    // Attempt 1 exits 1 with stderr; attempt 2 succeeds with Codex JSONL output.
    let script = write_mock_cli_script(
        dir.path(),
        "mock-codex-flaky",
        &format!(
            r#"n=0
if [ -f "{attempt}" ]; then n=$(cat "{attempt}"); fi
n=$((n + 1))
printf '%s' "$n" > "{attempt}"
if [ "$n" -eq 1 ]; then
  echo "temporary rate limit" >&2
  exit 1
fi
printf '%s\n' '{{"type":"thread.started","thread_id":"codex-retry-1"}}'
printf '%s\n' '{{"type":"item.completed","item":{{"type":"agent_message","text":"Recovered on retry #2"}}}}'"#,
            attempt = attempt_file.display()
        ),
    );

    let mut overrides = HashMap::new();
    overrides.insert(HarnessKind::Codex, script);
    let runner = Arc::new(CliRunner::with_overrides(
        overrides,
        false,
        Duration::from_secs(10),
    ));

    let store = FlockStore::open(dir.path()).unwrap();
    store
        .upsert_peer(&make_cli_peer("codex", HarnessKind::Codex, 40))
        .unwrap();
    let state = HubState::with_cli_runner(store, runner);
    let addr = start_hub_with_state(Arc::clone(&state)).await;
    let http = reqwest::Client::new();

    let send_body: SendMessageResponse = http
        .post(format!("http://{addr}/api/v1/messages"))
        .json(&SendMessageRequest {
            from_peer: Some("human".to_string()),
            from_session: None,
            room_id: Some("room-cli-retry".to_string()),
            targets: vec![TargetRoute {
                peer_id: "codex".to_string(),
                session_strategy: SessionStrategy::Existing {
                    session_id: "codex-retry-1".to_string(),
                },
            }],
            content: "Run flaky check".to_string(),
            reply_to: None,
            room_title: None,
            attachments: None,
        })
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let del_id = send_body.deliveries[0].id.clone();

    // Observe retry scheduled after first failure AND final recovery on attempt 2
    let mut saw_retry_scheduled = false;
    let mut delivered = None;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(6);
    while tokio::time::Instant::now() < deadline {
        if let Some(d) = state.store.get_delivery(&del_id).unwrap() {
            if d.attempts == 1 && d.next_retry_at.is_some() {
                saw_retry_scheduled = true;
                assert!(
                    d.last_error
                        .as_deref()
                        .unwrap_or("")
                        .contains("temporary rate limit")
                );
                // Session must have transitioned back to Idle after failure
                let sess = state.store.get_session("codex", "codex-retry-1").unwrap();
                assert_eq!(sess.map(|s| s.run_state), Some(RunState::Idle));
            }
            if d.status == DeliveryStatus::Delivered {
                delivered = Some(d);
                break;
            }
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }

    let final_del = delivered.expect("expected delivery to recover after backoff retry");
    assert_eq!(final_del.attempts, 2);
    assert!(
        saw_retry_scheduled || final_del.attempts == 2,
        "expected failure -> backoff retry -> success"
    );

    let msgs = state.store.list_room_messages("room-cli-retry", 20).unwrap();
    assert_eq!(msgs.len(), 2);
    assert_eq!(msgs[1].from_peer, "codex");
    assert_eq!(msgs[1].content, "Recovered on retry #2");
}

#[cfg(unix)]
#[tokio::test]
async fn test_flock_list_sessions_merges_sessiongraph_history_for_cli_peer() {
    use flock_core::HarnessKind;
    use flock_hub::CliRunner;
    use flock_sessiongraph::{IndexRequest, SessionGraphConfig, SessionGraphEngine};
    use std::collections::HashMap;

    let dir = tempfile::tempdir().unwrap();
    let claude_root = dir.path().join("claude_projects");
    let proj_alpha = claude_root.join("-workspace-alpha");
    let proj_beta = claude_root.join("-workspace-beta");
    std::fs::create_dir_all(&proj_alpha).unwrap();
    std::fs::create_dir_all(&proj_beta).unwrap();

    std::fs::write(
        proj_alpha.join("claude-sg-alpha.jsonl"),
        [
            r#"{"type":"user","cwd":"/workspace/alpha","sessionId":"claude-sg-alpha","timestamp":"2026-12-03T10:00:00Z","message":{"role":"user","content":"Alpha build fix"}}"#,
            r#"{"type":"ai-title","aiTitle":"Alpha Build","sessionId":"claude-sg-alpha"}"#,
        ]
        .join("\n"),
    )
    .unwrap();
    std::fs::write(
        proj_beta.join("claude-sg-beta.jsonl"),
        [
            r#"{"type":"user","cwd":"/workspace/beta","sessionId":"claude-sg-beta","timestamp":"2026-12-03T11:00:00Z","message":{"role":"user","content":"Beta refactor"}}"#,
            r#"{"type":"ai-title","aiTitle":"Beta Refactor","sessionId":"claude-sg-beta"}"#,
        ]
        .join("\n"),
    )
    .unwrap();

    let mut sg_cfg = SessionGraphConfig::isolated(dir.path().join("sessiongraph.db"));
    sg_cfg.claude_root = Some(claude_root);
    let sg_engine = Arc::new(SessionGraphEngine::new(sg_cfg));
    let report = sg_engine
        .index(IndexRequest {
            force: true,
            ..Default::default()
        })
        .unwrap();
    assert_eq!(report.sessions, 2);

    let script = write_mock_cli_script(dir.path(), "mock-claude-list", "echo ok");
    let mut overrides = HashMap::new();
    overrides.insert(HarnessKind::ClaudeCode, script);
    let runner = Arc::new(CliRunner::with_overrides(
        overrides,
        false,
        Duration::from_secs(10),
    ));

    let store = FlockStore::open(dir.path()).unwrap();
    store
        .upsert_peer(&make_cli_peer("claude", HarnessKind::ClaudeCode, 60))
        .unwrap();
    store
        .upsert_session(&SessionRef {
            peer_id: "claude".to_string(),
            session_id: "claude-live-1".to_string(),
            title: Some("Live Session".to_string()),
            workspace_path: Some("/workspace/live".to_string()),
            run_state: RunState::Idle,
            updated_at: now_unix_secs(),
            summary: Some("Active in Flock".to_string()),
        })
        .unwrap();

    let state = HubState::with_sessiongraph_and_cli_runner(store, sg_engine, runner);
    let addr = start_hub_with_state(Arc::clone(&state)).await;
    let http = reqwest::Client::new();

    // 1. Initialize MCP session and call flock_list_sessions for peer "claude"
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
                "clientInfo": { "name": "cli-list-test", "version": "0.1.0" }
            }
        }))
        .send()
        .await
        .unwrap();
    let mcp_sid = init_resp
        .headers()
        .get("mcp-session-id")
        .unwrap()
        .to_str()
        .unwrap()
        .to_string();

    http.post(&mcp_url)
        .header("Content-Type", "application/json")
        .header("Accept", "application/json, text/event-stream")
        .header("Mcp-Session-Id", &mcp_sid)
        .json(&json!({ "jsonrpc": "2.0", "method": "notifications/initialized" }))
        .send()
        .await
        .unwrap();

    let list_all_resp = http
        .post(&mcp_url)
        .header("Content-Type", "application/json")
        .header("Accept", "application/json, text/event-stream")
        .header("Mcp-Session-Id", &mcp_sid)
        .json(&json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "tools/call",
            "params": {
                "name": "flock_list_sessions",
                "arguments": { "peer_id": "claude" }
            }
        }))
        .send()
        .await
        .unwrap();
    let list_all_body = parse_mcp_json_or_sse(list_all_resp).await;
    let all_val: Value =
        serde_json::from_str(list_all_body["result"]["content"][0]["text"].as_str().unwrap())
            .unwrap();
    let sessions = all_val["sessions"].as_array().unwrap();
    let ids: Vec<&str> = sessions
        .iter()
        .map(|s| s["session_id"].as_str().unwrap())
        .collect();
    assert!(ids.contains(&"claude-live-1"));
    assert!(ids.contains(&"claude-sg-alpha"));
    assert!(ids.contains(&"claude-sg-beta"));

    // Historical SessionGraph sessions should show as idle (resumable because CLI is available)
    let alpha = sessions
        .iter()
        .find(|s| s["session_id"] == "claude-sg-alpha")
        .unwrap();
    assert_eq!(alpha["workspace_path"], "/workspace/alpha");
    assert_eq!(alpha["title"], "Alpha Build");
    assert_eq!(alpha["run_state"], "idle");

    // 2. Verify workspace_path filter via MCP
    let filtered_resp = http
        .post(&mcp_url)
        .header("Content-Type", "application/json")
        .header("Accept", "application/json, text/event-stream")
        .header("Mcp-Session-Id", &mcp_sid)
        .json(&json!({
            "jsonrpc": "2.0",
            "id": 3,
            "method": "tools/call",
            "params": {
                "name": "flock_list_sessions",
                "arguments": { "peer_id": "claude", "workspace_path": "alpha" }
            }
        }))
        .send()
        .await
        .unwrap();
    let filtered_body = parse_mcp_json_or_sse(filtered_resp).await;
    let filtered_val: Value =
        serde_json::from_str(filtered_body["result"]["content"][0]["text"].as_str().unwrap())
            .unwrap();
    let filtered_sessions = filtered_val["sessions"].as_array().unwrap();
    assert_eq!(filtered_sessions.len(), 1);
    assert_eq!(filtered_sessions[0]["session_id"], "claude-sg-alpha");

    // 3. Verify REST GET /api/v1/peers/claude/sessions?query=beta also merges SessionGraph
    let rest_val: Value = http
        .get(format!("http://{addr}/api/v1/peers/claude/sessions?query=beta"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let rest_sessions = rest_val["sessions"].as_array().unwrap();
    assert_eq!(rest_sessions.len(), 1);
    assert_eq!(rest_sessions[0]["session_id"], "claude-sg-beta");
}

#[tokio::test]
async fn test_peer_can_reply_directly_to_human_in_room() {
    let dir = tempfile::tempdir().unwrap();
    let store = FlockStore::open(dir.path()).unwrap();
    let state = HubState::new(store);
    let addr = start_hub_with_state(Arc::clone(&state)).await;
    let http = reqwest::Client::new();

    let room = state.store.ensure_room(Some("room-human-reply"), None).unwrap();
    let human_msg = flock_core::ChatMessage {
        id: "msg-human-1".to_string(),
        room_id: room.id.clone(),
        from_peer: "human".to_string(),
        from_session: None,
        content: "hello antigravity".to_string(),
        reply_to: None,
        hop_count: 0,
        attachments: Vec::new(),
        created_at: flock_core::now_unix_ms(),
    };
    state.store.insert_message(&human_msg).unwrap();

    // Peer replies directly to "human" -> stored in room and marked Delivered immediately
    let reply_resp: SendMessageResponse = http
        .post(format!("http://{addr}/api/v1/messages"))
        .json(&SendMessageRequest {
            from_peer: Some("antigravity".to_string()),
            from_session: Some("conv-123".to_string()),
            room_id: Some(room.id.clone()),
            targets: vec![TargetRoute {
                peer_id: "human".to_string(),
                session_strategy: SessionStrategy::Auto,
            }],
            content: "hello human from room!".to_string(),
            reply_to: Some(human_msg.id.clone()),
            room_title: None,
            attachments: None,
        })
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();

    assert_eq!(reply_resp.room_id, room.id);
    assert_eq!(reply_resp.deliveries.len(), 1);
    assert_eq!(reply_resp.deliveries[0].target_peer, "human");
    assert_eq!(reply_resp.deliveries[0].status, DeliveryStatus::Delivered);
    assert_eq!(reply_resp.deliveries[0].attempts, 1);
    assert!(reply_resp.deliveries[0].delivered_at.is_some());

    let msgs = state.store.list_room_messages(&room.id, 10).unwrap();
    assert_eq!(msgs.len(), 2);
    assert_eq!(msgs[1].from_peer, "antigravity");
    assert_eq!(msgs[1].reply_to.as_deref(), Some("msg-human-1"));
    assert_eq!(msgs[1].hop_count, 1);

    // human -> human must still be rejected with 400
    let bad_resp = http
        .post(format!("http://{addr}/api/v1/messages"))
        .json(&SendMessageRequest {
            from_peer: Some("human".to_string()),
            from_session: None,
            room_id: Some(room.id),
            targets: vec![TargetRoute {
                peer_id: "human".to_string(),
                session_strategy: SessionStrategy::Auto,
            }],
            content: "self ping".to_string(),
            reply_to: None,
            room_title: None,
            attachments: None,
        })
        .send()
        .await
        .unwrap();
    assert_eq!(bad_resp.status().as_u16(), 400);
}

#[tokio::test]
async fn test_archived_room_rejects_messages_until_unarchived() {
    let dir = tempfile::tempdir().unwrap();
    let store = FlockStore::open(dir.path()).unwrap();
    let state = HubState::new(store);
    let addr = start_hub_with_state(Arc::clone(&state)).await;
    let http = reqwest::Client::new();

    let room = state.store.ensure_room(Some("room-archived-guard"), Some("Archive Test")).unwrap();
    state.store.update_room(&room.id, None, Some(true)).unwrap();

    let blocked = http
        .post(format!("http://{addr}/api/v1/messages"))
        .json(&SendMessageRequest {
            from_peer: Some("human".to_string()),
            from_session: None,
            room_id: Some(room.id.clone()),
            room_title: None,
            targets: vec![TargetRoute {
                peer_id: "dsh".to_string(),
                session_strategy: SessionStrategy::Auto,
            }],
            content: "should be blocked".to_string(),
            reply_to: None,
            attachments: None,
        })
        .send()
        .await
        .unwrap();
    assert_eq!(blocked.status().as_u16(), 400);
    let blocked_body: Value = blocked.json().await.unwrap();
    assert!(blocked_body["error"]
        .as_str()
        .unwrap_or("")
        .contains("archived"));

    state.store.update_room(&room.id, None, Some(false)).unwrap();
    let allowed = http
        .post(format!("http://{addr}/api/v1/messages"))
        .json(&SendMessageRequest {
            from_peer: Some("human".to_string()),
            from_session: None,
            room_id: Some(room.id.clone()),
            room_title: None,
            targets: vec![TargetRoute {
                peer_id: "dsh".to_string(),
                session_strategy: SessionStrategy::Auto,
            }],
            content: "now allowed".to_string(),
            reply_to: None,
            attachments: None,
        })
        .send()
        .await
        .unwrap();
    assert_eq!(allowed.status().as_u16(), 200);
}

#[tokio::test]
async fn test_ai_specified_room_title_on_create_and_placeholder_rename() {
    let dir = tempfile::tempdir().unwrap();
    let store = FlockStore::open(dir.path()).unwrap();
    let state = HubState::new(store);
    let addr = start_hub_with_state(Arc::clone(&state)).await;
    let http = reqwest::Client::new();

    // 1. AI specifies room_title when creating a new room
    let resp: SendMessageResponse = http
        .post(format!("http://{addr}/api/v1/messages"))
        .json(&SendMessageRequest {
            from_peer: Some("antigravity".to_string()),
            from_session: Some("conv-1".to_string()),
            room_id: Some("room-ai-named".to_string()),
            room_title: Some("上海周末天气查询".to_string()),
            targets: vec![TargetRoute {
                peer_id: "dsh".to_string(),
                session_strategy: SessionStrategy::Auto,
            }],
            content: "帮我查一下上海周末天气".to_string(),
            reply_to: None,
            attachments: None,
        })
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(resp.room_id, "room-ai-named");
    let created = state.store.get_room("room-ai-named").unwrap().unwrap();
    assert_eq!(created.title, "上海周末天气查询");

    // 2. Placeholder "Room ..." title gets renamed when AI supplies room_title
    state
        .store
        .ensure_room(Some("room-placeholder-1"), None)
        .unwrap();
    let _resp2: SendMessageResponse = http
        .post(format!("http://{addr}/api/v1/messages"))
        .json(&SendMessageRequest {
            from_peer: Some("antigravity".to_string()),
            from_session: Some("conv-1".to_string()),
            room_id: Some("room-placeholder-1".to_string()),
            room_title: Some("排查构建失败".to_string()),
            targets: vec![TargetRoute {
                peer_id: "human".to_string(),
                session_strategy: SessionStrategy::Auto,
            }],
            content: "构建问题已定位".to_string(),
            reply_to: None,
            attachments: None,
        })
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let renamed = state.store.get_room("room-placeholder-1").unwrap().unwrap();
    assert_eq!(renamed.title, "排查构建失败");
}

#[tokio::test]
async fn test_ws_drops_non_flock_stream_and_approval_without_room_id() {
    let (addr, state, _dir) = start_test_hub().await;
    let mut ui_rx = state.ui_tx.subscribe();

    let (adapter_tx, _) = connect_mock_adapter(&format!("ws://{addr}/ws/adapter/dsh")).await;

    // Give adapter WS a moment to register
    tokio::time::sleep(Duration::from_millis(60)).await;

    // 1. Non-Flock StreamDelta (no room_id) and ApprovalBlocked (no room_id) must NOT broadcast to UI
    adapter_tx
        .send(WsAdapterMessage::StreamDelta {
            peer_id: "dsh".to_string(),
            session_id: "local-sess-1".to_string(),
            room_id: None,
            message_id: None,
            kind: StreamDeltaKind::Text,
            delta: "private local text".to_string(),
            call_id: None,
            tool_name: None,
            tool_input: None,
            tool_output: None,
            is_error: None,
        })
        .await
        .unwrap();

    adapter_tx
        .send(WsAdapterMessage::ApprovalBlocked {
            peer_id: "dsh".to_string(),
            session_id: "local-sess-1".to_string(),
            room_id: None,
            reason: "local bash command".to_string(),
            request_id: Some("apr-local".to_string()),
        })
        .await
        .unwrap();

    // 2. Flock-bound StreamDelta (thinking + tool_call) and ApprovalBlocked WITH room_id MUST broadcast
    adapter_tx
        .send(WsAdapterMessage::StreamDelta {
            peer_id: "dsh".to_string(),
            session_id: "flock-sess-2".to_string(),
            room_id: Some("room-live-1".to_string()),
            message_id: Some("msg-1".to_string()),
            kind: StreamDeltaKind::Thinking,
            delta: "checking Cargo.toml".to_string(),
            call_id: None,
            tool_name: None,
            tool_input: None,
            tool_output: None,
            is_error: None,
        })
        .await
        .unwrap();

    adapter_tx
        .send(WsAdapterMessage::ApprovalBlocked {
            peer_id: "dsh".to_string(),
            session_id: "flock-sess-2".to_string(),
            room_id: Some("room-live-1".to_string()),
            reason: "run cargo test".to_string(),
            request_id: Some("apr-flock".to_string()),
        })
        .await
        .unwrap();

    let mut seen_events = Vec::new();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
    while tokio::time::Instant::now() < deadline {
        match tokio::time::timeout(Duration::from_millis(200), ui_rx.recv()).await {
            Ok(Ok(ev)) => seen_events.push(ev),
            _ => {
                if seen_events.iter().any(|e| matches!(e, WsUiEvent::ApprovalBlocked(_)))
                    && seen_events.iter().any(|e| matches!(e, WsUiEvent::StreamDelta(_)))
                {
                    break;
                }
            }
        }
    }

    assert!(!seen_events.iter().any(|e| matches!(
        e,
        WsUiEvent::StreamDelta(p) if p.session_id == "local-sess-1"
    )));
    assert!(!seen_events.iter().any(|e| matches!(
        e,
        WsUiEvent::ApprovalBlocked(p) if p.session_id == "local-sess-1"
    )));
    assert!(seen_events.iter().any(|e| matches!(
        e,
        WsUiEvent::StreamDelta(p)
            if p.session_id == "flock-sess-2"
                && p.room_id.as_deref() == Some("room-live-1")
                && p.kind == StreamDeltaKind::Thinking
                && p.delta == "checking Cargo.toml"
    )));
    assert!(seen_events.iter().any(|e| matches!(
        e,
        WsUiEvent::ApprovalBlocked(p)
            if p.session_id == "flock-sess-2" && p.room_id.as_deref() == Some("room-live-1")
    )));

    // Non-Flock session's run_state in store should still reflect WaitingApproval for queue safety
    let local_sess = state
        .store
        .get_session("dsh", "local-sess-1")
        .unwrap()
        .unwrap();
    assert_eq!(local_sess.run_state, RunState::WaitingApproval);
}

#[tokio::test]
async fn test_message_work_record_endpoint_reads_source_log() {
    let dir = tempfile::tempdir().unwrap();
    let store = FlockStore::open(dir.path()).unwrap();

    let claude_root = dir.path().join("claude_projects");
    std::fs::create_dir_all(claude_root.join("proj-1")).unwrap();
    let cl_log = [
        r#"{"type":"user","timestamp":"2026-12-04T10:00:00Z","message":{"content":"Inspect routes.rs"}}"#,
        r#"{"type":"assistant","timestamp":"2026-12-04T10:00:01Z","message":{"content":[{"type":"thinking","thinking":"Checking routes.rs endpoints"},{"type":"tool_use","id":"t-1","name":"Read","input":{"file_path":"routes.rs"}}]}}"#,
        r#"{"type":"user","timestamp":"2026-12-04T10:00:02Z","message":{"content":[{"type":"tool_result","tool_use_id":"t-1","content":"pub async fn healthz() {}"}]}}"#,
        r#"{"type":"assistant","timestamp":"2026-12-04T10:00:03Z","message":{"content":[{"type":"text","text":"All routes are healthy."}]}}"#,
    ]
    .join("\n");
    std::fs::write(claude_root.join("proj-1").join("claude-wr-1.jsonl"), cl_log).unwrap();

    let mut sg_cfg = flock_sessiongraph::SessionGraphConfig::isolated(dir.path().join("sg.db"));
    sg_cfg.claude_root = Some(claude_root);
    let sg = Arc::new(flock_sessiongraph::SessionGraphEngine::new(sg_cfg));

    let state = HubState::with_sessiongraph(store, sg);
    let room = state
        .store
        .ensure_room(Some("room-wr-1"), Some("Work Record Test"))
        .unwrap();
    let msg = ChatMessage {
        id: "msg-wr-1".to_string(),
        room_id: room.id.clone(),
        from_peer: "claude".to_string(),
        from_session: Some("claude-wr-1".to_string()),
        content: "All routes are healthy.".to_string(),
        reply_to: None,
        hop_count: 1,
        attachments: Vec::new(),
        created_at: now_unix_ms(),
    };
    state.store.insert_message(&msg).unwrap();

    let addr = start_hub_with_state(Arc::clone(&state)).await;
    let http = reqwest::Client::new();

    let resp: MessageWorkRecordResponse = http
        .get(format!(
            "http://{addr}/api/v1/rooms/room-wr-1/messages/msg-wr-1/work-record"
        ))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();

    assert!(resp.available);
    assert_eq!(resp.source.as_deref(), Some("claude"));
    assert_eq!(resp.session_id.as_deref(), Some("claude-wr-1"));
    assert_eq!(resp.steps.len(), 3);
    assert_eq!(resp.steps[0].kind, WorkStepKind::Thinking);
    assert_eq!(
        resp.steps[0].text.as_deref(),
        Some("Checking routes.rs endpoints")
    );
    assert_eq!(resp.steps[1].kind, WorkStepKind::ToolCall);
    assert_eq!(resp.steps[1].tool_name.as_deref(), Some("Read"));
    assert_eq!(resp.steps[2].kind, WorkStepKind::ToolResult);
    assert_eq!(
        resp.steps[2].tool_output.as_deref(),
        Some("pub async fn healthz() {}")
    );
}

#[tokio::test]
async fn test_auto_caller_workspace_affinity_reuses_matching_or_starts_new() {
    use flock_core::HarnessKind;
    use flock_hub::CliRunner;
    use flock_sessiongraph::{IndexRequest, SessionGraphConfig, SessionGraphEngine};
    use std::collections::HashMap;

    let dir = tempfile::tempdir().unwrap();
    let repo_a = dir.path().join("RepoA");
    let repo_other = dir.path().join("RepoOther");
    std::fs::create_dir_all(&repo_a).unwrap();
    std::fs::create_dir_all(&repo_other).unwrap();

    // Seed SessionGraph with a Codex Desktop session so Codex preserves its Desktop preference
    let codex_root = dir.path().join("codex_root");
    let codex_day_dir = codex_root.join("sessions").join("2026").join("12").join("04");
    std::fs::create_dir_all(&codex_day_dir).unwrap();
    std::fs::write(
        codex_day_dir.join("rollout-2026-12-04T10-00-00-codex-desktop-1.jsonl"),
        format!(
            "{}\n{}\n",
            json!({
                "timestamp": "2026-12-04T10:00:00Z",
                "type": "session_meta",
                "payload": {
                    "id": "codex-desktop-1",
                    "cwd": repo_other.to_string_lossy().as_ref(),
                    "originator": "Codex Desktop"
                }
            }),
            json!({
                "timestamp": "2026-12-04T10:00:01Z",
                "type": "response_item",
                "payload": {
                    "type": "message",
                    "role": "user",
                    "content": [{ "type": "input_text", "text": "Desktop thread" }]
                }
            })
        ),
    )
    .unwrap();

    let mut sg_cfg = SessionGraphConfig::isolated(dir.path().join("sg.db"));
    sg_cfg.codex_root = Some(codex_root);
    let sg = Arc::new(SessionGraphEngine::new(sg_cfg));
    let sg_report = sg
        .index(IndexRequest {
            force: true,
            ..Default::default()
        })
        .unwrap();
    assert_eq!(sg_report.sessions, 1);

    #[cfg(windows)]
    let mock_script = {
        let p = dir.path().join("mock-cli.cmd");
        std::fs::write(&p, "@echo off\r\necho ok\r\n").unwrap();
        p
    };
    #[cfg(unix)]
    let mock_script = write_mock_cli_script(dir.path(), "mock-cli", "echo ok");

    let mut overrides = HashMap::new();
    overrides.insert(HarnessKind::ClaudeCode, mock_script.clone());
    overrides.insert(HarnessKind::Codex, mock_script);
    let runner = Arc::new(CliRunner::with_overrides(
        overrides,
        false,
        Duration::from_secs(10),
    ));

    let store = FlockStore::open(dir.path()).unwrap();
    store
        .upsert_peer(&make_cli_peer("claude", HarnessKind::ClaudeCode, 60))
        .unwrap();
    store
        .upsert_peer(&make_cli_peer("codex", HarnessKind::Codex, 60))
        .unwrap();

    // Caller (antigravity) works in RepoA
    store
        .upsert_session(&SessionRef {
            peer_id: "antigravity".to_string(),
            session_id: "conv-repo-a".to_string(),
            title: Some("Agy RepoA".to_string()),
            workspace_path: Some(repo_a.to_string_lossy().into_owned()),
            run_state: RunState::Idle,
            updated_at: now_unix_secs(),
            summary: None,
        })
        .unwrap();

    // Claude currently only has an Idle session in an unrelated repo
    store
        .upsert_session(&SessionRef {
            peer_id: "claude".to_string(),
            session_id: "claude-other-repo".to_string(),
            title: Some("Other Repo".to_string()),
            workspace_path: Some(repo_other.to_string_lossy().into_owned()),
            run_state: RunState::Idle,
            updated_at: now_unix_secs() + 100,
            summary: None,
        })
        .unwrap();

    let state = HubState::with_sessiongraph_and_cli_runner(store, sg, runner);
    let addr = start_hub_with_state(Arc::clone(&state)).await;
    let http = reqwest::Client::new();

    // Pause queue so we only inspect initial session resolution on enqueue
    http.post(format!("http://{addr}/api/v1/control/pause"))
        .send()
        .await
        .unwrap();

    // 1. Mismatched workspace -> Auto MUST return None (__new__) instead of hijacking claude-other-repo
    let resp_new: SendMessageResponse = http
        .post(format!("http://{addr}/api/v1/messages"))
        .json(&SendMessageRequest {
            from_peer: Some("antigravity".to_string()),
            from_session: Some("conv-repo-a".to_string()),
            room_id: Some("room-aff-1".to_string()),
            targets: vec![TargetRoute {
                peer_id: "claude".to_string(),
                session_strategy: SessionStrategy::Auto,
            }],
            content: "Need help in RepoA".to_string(),
            reply_to: None,
            room_title: None,
            attachments: None,
        })
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(
        resp_new.deliveries[0].target_session, None,
        "Auto must not hijack an unrelated repo's idle Claude session"
    );

    // 2. Codex still preserves Desktop thread preference
    let resp_codex: SendMessageResponse = http
        .post(format!("http://{addr}/api/v1/messages"))
        .json(&SendMessageRequest {
            from_peer: Some("antigravity".to_string()),
            from_session: Some("conv-repo-a".to_string()),
            room_id: Some("room-aff-codex".to_string()),
            targets: vec![TargetRoute {
                peer_id: "codex".to_string(),
                session_strategy: SessionStrategy::Auto,
            }],
            content: "Check codex preference".to_string(),
            reply_to: None,
            room_title: None,
            attachments: None,
        })
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(
        resp_codex.deliveries[0].target_session.as_deref(),
        Some("rollout-2026-12-04T10-00-00-codex-desktop-1")
    );

    // 3. Matching workspace (with slash/case normalization on Windows) -> reused!
    let normalized_variant = if cfg!(windows) {
        format!("{}/", repo_a.to_string_lossy().replace('\\', "/").to_lowercase())
    } else {
        format!("{}/", repo_a.to_string_lossy())
    };
    state
        .store
        .upsert_session(&SessionRef {
            peer_id: "claude".to_string(),
            session_id: "claude-repo-a".to_string(),
            title: Some("Claude RepoA".to_string()),
            workspace_path: Some(normalized_variant),
            run_state: RunState::Idle,
            updated_at: now_unix_secs(),
            summary: None,
        })
        .unwrap();

    let resp_reuse: SendMessageResponse = http
        .post(format!("http://{addr}/api/v1/messages"))
        .json(&SendMessageRequest {
            from_peer: Some("antigravity".to_string()),
            from_session: Some("conv-repo-a".to_string()),
            room_id: Some("room-aff-2".to_string()),
            targets: vec![TargetRoute {
                peer_id: "claude".to_string(),
                session_strategy: SessionStrategy::Auto,
            }],
            content: "Reuse RepoA session".to_string(),
            reply_to: None,
            room_title: None,
            attachments: None,
        })
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(
        resp_reuse.deliveries[0].target_session.as_deref(),
        Some("claude-repo-a")
    );
}

#[tokio::test]
async fn test_new_session_default_cwd_fallback_uses_caller_workspace_then_home() {
    use flock_core::HarnessKind;
    use flock_hub::CliRunner;
    use std::collections::HashMap;

    let dir = tempfile::tempdir().unwrap();
    let caller_ws = dir.path().join("caller_repo");
    std::fs::create_dir_all(&caller_ws).unwrap();
    let pwd_log = dir.path().join("pwd.log");

    #[cfg(windows)]
    let script = {
        let p = dir.path().join("mock-claude-cwd.cmd");
        std::fs::write(
            &p,
            format!(
                "@echo off\r\necho %CD%> \"{}\"\r\necho {{\"type\":\"result\",\"is_error\":false,\"result\":\"ok\",\"session_id\":\"claude-cwd-1\"}}\r\n",
                pwd_log.display()
            ),
        )
        .unwrap();
        p
    };
    #[cfg(unix)]
    let script = write_mock_cli_script(
        dir.path(),
        "mock-claude-cwd",
        &format!(
            "pwd > \"{}\"\nprintf '%s\\n' '{{\"type\":\"result\",\"is_error\":false,\"result\":\"ok\",\"session_id\":\"claude-cwd-1\"}}'",
            pwd_log.display()
        ),
    );

    let mut overrides = HashMap::new();
    overrides.insert(HarnessKind::ClaudeCode, script);
    let runner = Arc::new(CliRunner::with_overrides(
        overrides,
        false,
        Duration::from_secs(10),
    ));

    let store = FlockStore::open(dir.path()).unwrap();
    store
        .upsert_peer(&make_cli_peer("claude", HarnessKind::ClaudeCode, 40))
        .unwrap();
    store
        .upsert_session(&SessionRef {
            peer_id: "antigravity".to_string(),
            session_id: "conv-ws-1".to_string(),
            title: Some("Caller".to_string()),
            workspace_path: Some(caller_ws.to_string_lossy().into_owned()),
            run_state: RunState::Idle,
            updated_at: now_unix_secs(),
            summary: None,
        })
        .unwrap();

    let state = HubState::with_cli_runner(store, runner);
    let addr = start_hub_with_state(Arc::clone(&state)).await;
    let http = reqwest::Client::new();

    // 1. New { cwd: None } from antigravity -> falls back to caller's workspace
    let resp1: SendMessageResponse = http
        .post(format!("http://{addr}/api/v1/messages"))
        .json(&SendMessageRequest {
            from_peer: Some("antigravity".to_string()),
            from_session: Some("conv-ws-1".to_string()),
            room_id: Some("room-cwd-1".to_string()),
            targets: vec![TargetRoute {
                peer_id: "claude".to_string(),
                session_strategy: SessionStrategy::New {
                    title: None,
                    cwd: None,
                },
            }],
            content: "Check caller cwd fallback".to_string(),
            reply_to: None,
            room_title: None,
            attachments: None,
        })
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let del1 = resp1.deliveries[0].id.clone();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    while tokio::time::Instant::now() < deadline {
        if state.store.get_delivery(&del1).unwrap().unwrap().status == DeliveryStatus::Delivered {
            break;
        }
        tokio::time::sleep(Duration::from_millis(30)).await;
    }
    assert_eq!(
        state.store.get_delivery(&del1).unwrap().unwrap().status,
        DeliveryStatus::Delivered
    );
    let pwd1 = std::fs::read_to_string(&pwd_log).unwrap();
    assert_eq!(
        std::fs::canonicalize(pwd1.trim()).unwrap(),
        std::fs::canonicalize(&caller_ws).unwrap()
    );

    // 2. New { cwd: None } from human (no caller workspace) -> falls back to user_home_dir()
    let resp2: SendMessageResponse = http
        .post(format!("http://{addr}/api/v1/messages"))
        .json(&SendMessageRequest {
            from_peer: Some("human".to_string()),
            from_session: None,
            room_id: Some("room-cwd-2".to_string()),
            targets: vec![TargetRoute {
                peer_id: "claude".to_string(),
                session_strategy: SessionStrategy::New {
                    title: None,
                    cwd: None,
                },
            }],
            content: "Check home cwd fallback".to_string(),
            reply_to: None,
            room_title: None,
            attachments: None,
        })
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let del2 = resp2.deliveries[0].id.clone();
    let deadline2 = tokio::time::Instant::now() + Duration::from_secs(5);
    while tokio::time::Instant::now() < deadline2 {
        if state.store.get_delivery(&del2).unwrap().unwrap().status == DeliveryStatus::Delivered {
            break;
        }
        tokio::time::sleep(Duration::from_millis(30)).await;
    }
    assert_eq!(
        state.store.get_delivery(&del2).unwrap().unwrap().status,
        DeliveryStatus::Delivered
    );
    let pwd2 = std::fs::read_to_string(&pwd_log).unwrap();
    let expected_home = flock_core::user_home_dir();
    if expected_home.is_dir() {
        assert_eq!(
            std::fs::canonicalize(pwd2.trim()).unwrap(),
            std::fs::canonicalize(&expected_home).unwrap()
        );
    }
}

#[tokio::test]
async fn test_concurrent_new_room_serialization_lock_and_early_session_discovery() {
    use flock_core::HarnessKind;
    use flock_hub::CliRunner;
    use std::collections::HashMap;

    let dir = tempfile::tempdir().unwrap();
    let started_file = dir.path().join("run1.started");
    let events_file = dir.path().join("events.log");

    #[cfg(windows)]
    let script = {
        let p = dir.path().join("mock-claude-lock.cmd");
        std::fs::write(
            &p,
            format!(
                "@echo off\r\nif not exist \"{started}\" (\r\n  echo started> \"{started}\"\r\n  echo start-1>> \"{events}\"\r\n  echo {{\"type\":\"system\",\"subtype\":\"init\",\"session_id\":\"claude-early-1\"}}\r\n  ping -n 2 127.0.0.1 >nul\r\n  echo end-1>> \"{events}\"\r\n  echo {{\"type\":\"result\",\"is_error\":false,\"result\":\"First done\",\"session_id\":\"claude-early-1\"}}\r\n  exit /b 0\r\n)\r\necho start-next>> \"{events}\"\r\necho end-next>> \"{events}\"\r\necho {{\"type\":\"result\",\"is_error\":false,\"result\":\"Next done\",\"session_id\":\"claude-early-1\"}}\r\n",
                started = started_file.display(),
                events = events_file.display(),
            ),
        )
        .unwrap();
        p
    };
    #[cfg(unix)]
    let script = write_mock_cli_script(
        dir.path(),
        "mock-claude-lock",
        &format!(
            r#"if [ ! -f "{started}" ]; then
  touch "{started}"
  printf 'start-1\n' >> "{events}"
  printf '{{"type":"system","subtype":"init","session_id":"claude-early-1"}}\n'
  sleep 0.7
  printf 'end-1\n' >> "{events}"
  printf '{{"type":"result","is_error":false,"result":"First done","session_id":"claude-early-1"}}\n'
  exit 0
fi
printf 'start-next\n' >> "{events}"
printf 'end-next\n' >> "{events}"
printf '{{"type":"result","is_error":false,"result":"Next done","session_id":"claude-early-1"}}\n'"#,
            started = started_file.display(),
            events = events_file.display(),
        ),
    );

    let mut overrides = HashMap::new();
    overrides.insert(HarnessKind::ClaudeCode, script);
    let runner = Arc::new(CliRunner::with_overrides(
        overrides,
        false,
        Duration::from_secs(10),
    ));

    let store = FlockStore::open(dir.path()).unwrap();
    store
        .upsert_peer(&make_cli_peer("claude", HarnessKind::ClaudeCode, 60))
        .unwrap();
    let state = HubState::with_cli_runner(store, runner);
    let addr = start_hub_with_state(Arc::clone(&state)).await;
    let http = reqwest::Client::new();

    // 1. Start first __new__ delivery in room-ser-1
    let resp1: SendMessageResponse = http
        .post(format!("http://{addr}/api/v1/messages"))
        .json(&SendMessageRequest {
            from_peer: Some("human".to_string()),
            from_session: None,
            room_id: Some("room-ser-1".to_string()),
            targets: vec![TargetRoute {
                peer_id: "claude".to_string(),
                session_strategy: SessionStrategy::New {
                    title: Some("Serialized".to_string()),
                    cwd: Some(dir.path().to_string_lossy().into_owned()),
                },
            }],
            content: "Turn 1".to_string(),
            reply_to: None,
            room_title: None,
            attachments: None,
        })
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let del1 = resp1.deliveries[0].id.clone();

    // Wait for invocation 1 to start and emit SessionDiscovered while still running
    let start_wait = tokio::time::Instant::now() + Duration::from_secs(3);
    while tokio::time::Instant::now() < start_wait && !started_file.exists() {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(started_file.exists(), "invocation 1 should have started");
    assert!(state.cli_runner.is_session_busy("claude", "__new__:room-ser-1"));

    let disc_wait = tokio::time::Instant::now() + Duration::from_secs(2);
    let mut early_sid = None;
    while tokio::time::Instant::now() < disc_wait {
        if let Some(d) = state.store.get_delivery(&del1).unwrap() {
            if d.target_session.is_some() {
                early_sid = d.target_session;
                break;
            }
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(
        early_sid.as_deref(),
        Some("claude-early-1"),
        "SessionDiscovered must persist target_session early while turn 1 is still in-flight"
    );

    // 2. While turn 1 is still running, send a concurrent New and a concurrent Auto in the same room
    let resp2: SendMessageResponse = http
        .post(format!("http://{addr}/api/v1/messages"))
        .json(&SendMessageRequest {
            from_peer: Some("dsh".to_string()),
            from_session: Some("dsh-1".to_string()),
            room_id: Some("room-ser-1".to_string()),
            targets: vec![TargetRoute {
                peer_id: "claude".to_string(),
                session_strategy: SessionStrategy::New {
                    title: None,
                    cwd: Some(dir.path().to_string_lossy().into_owned()),
                },
            }],
            content: "Concurrent New".to_string(),
            reply_to: None,
            room_title: None,
            attachments: None,
        })
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let del2 = resp2.deliveries[0].id.clone();

    let resp3: SendMessageResponse = http
        .post(format!("http://{addr}/api/v1/messages"))
        .json(&SendMessageRequest {
            from_peer: Some("codex".to_string()),
            from_session: Some("codex-1".to_string()),
            room_id: Some("room-ser-1".to_string()),
            targets: vec![TargetRoute {
                peer_id: "claude".to_string(),
                session_strategy: SessionStrategy::Auto,
            }],
            content: "Concurrent Auto".to_string(),
            reply_to: None,
            room_title: None,
            attachments: None,
        })
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let del3 = resp3.deliveries[0].id.clone();

    // Wait past debounce_ms while turn 1 is still sleeping -> both del2 and del3 must be WaitingIdle
    tokio::time::sleep(Duration::from_millis(160)).await;
    assert_eq!(
        state.store.get_delivery(&del2).unwrap().unwrap().status,
        DeliveryStatus::WaitingIdle,
        "concurrent __new__ in same room must wait for turn 1"
    );
    assert_eq!(
        state.store.get_delivery(&del3).unwrap().unwrap().status,
        DeliveryStatus::WaitingIdle,
        "concurrent Auto in same room must wait for discovered session"
    );

    // Wait for all 3 deliveries to finish
    let done_wait = tokio::time::Instant::now() + Duration::from_secs(8);
    while tokio::time::Instant::now() < done_wait {
        let s1 = state.store.get_delivery(&del1).unwrap().unwrap().status;
        let s2 = state.store.get_delivery(&del2).unwrap().unwrap().status;
        let s3 = state.store.get_delivery(&del3).unwrap().unwrap().status;
        if s1 == DeliveryStatus::Delivered
            && s2 == DeliveryStatus::Delivered
            && s3 == DeliveryStatus::Delivered
        {
            break;
        }
        tokio::time::sleep(Duration::from_millis(40)).await;
    }

    assert_eq!(
        state.store.get_delivery(&del1).unwrap().unwrap().status,
        DeliveryStatus::Delivered
    );
    assert_eq!(
        state.store.get_delivery(&del2).unwrap().unwrap().status,
        DeliveryStatus::Delivered
    );
    let final_d3 = state.store.get_delivery(&del3).unwrap().unwrap();
    assert_eq!(final_d3.status, DeliveryStatus::Delivered);
    assert_eq!(
        final_d3.target_session.as_deref(),
        Some("claude-early-1"),
        "Auto delivery must bind to early-discovered session"
    );

    let events: Vec<String> = std::fs::read_to_string(&events_file)
        .unwrap()
        .lines()
        .map(|l| l.trim().to_string())
        .collect();
    assert!(events.len() >= 4, "expected sequential turns: {events:?}");
    assert_eq!(events[0], "start-1");
    assert_eq!(events[1], "end-1");
    assert!(!state.cli_runner.is_session_busy("claude", "__new__:room-ser-1"));
    assert!(!state.cli_runner.is_session_busy("claude", "claude-early-1"));
}

#[tokio::test]
async fn test_multi_round_4_agent_hop_count_progression() {
    let dir = tempfile::tempdir().unwrap();
    let store = FlockStore::open(dir.path()).unwrap();
    let state = HubState::new(store);
    let addr = start_hub_with_state(Arc::clone(&state)).await;
    let http = reqwest::Client::new();

    // Pause queue so no background deliveries interfere while testing hop progression across 4 peers
    http.post(format!("http://{addr}/api/v1/control/pause"))
        .send()
        .await
        .unwrap();

    // Confirm default max_autonomous_hops is 20
    assert_eq!(
        state.store.get_peer("claude").unwrap().unwrap().permissions.max_autonomous_hops,
        20
    );

    let send_msg = |from: &str, targets: Vec<&str>, content: &str, reply_to: Option<String>| {
        let http = http.clone();
        let addr = addr.clone();
        let from = from.to_string();
        let targets: Vec<TargetRoute> = targets
            .into_iter()
            .map(|p| TargetRoute {
                peer_id: p.to_string(),
                session_strategy: SessionStrategy::Auto,
            })
            .collect();
        let content = content.to_string();
        async move {
            http.post(format!("http://{addr}/api/v1/messages"))
                .json(&SendMessageRequest {
                    from_peer: Some(from),
                    from_session: None,
                    room_id: Some("room-4agent-hops".to_string()),
                    targets,
                    content,
                    reply_to,
                    room_title: None,
                    attachments: None,
                })
                .send()
                .await
                .unwrap()
        }
    };

    // Round 1: A -> [B, C, D] fan-out, B <-> C cross-talk, D -> A reply_to
    let r1_a = send_msg("antigravity", vec!["dsh", "codex", "claude"], "R1 fanout", None).await;
    assert_eq!(r1_a.status().as_u16(), 200);
    let r1_a_body: SendMessageResponse = r1_a.json().await.unwrap();
    assert_eq!(r1_a_body.deliveries.len(), 3);
    assert_eq!(state.store.get_message(&r1_a_body.message_id).unwrap().unwrap().hop_count, 1);

    let r1_b = send_msg("dsh", vec!["codex"], "R1 B->C", Some(r1_a_body.message_id.clone())).await;
    assert_eq!(r1_b.status().as_u16(), 200);
    let r1_b_id = r1_b.json::<SendMessageResponse>().await.unwrap().message_id;
    assert_eq!(state.store.get_message(&r1_b_id).unwrap().unwrap().hop_count, 2);

    let r1_c = send_msg("codex", vec!["dsh"], "R1 C->B", Some(r1_b_id)).await;
    assert_eq!(r1_c.status().as_u16(), 200);
    let r1_c_id = r1_c.json::<SendMessageResponse>().await.unwrap().message_id;
    assert_eq!(state.store.get_message(&r1_c_id).unwrap().unwrap().hop_count, 3);

    // D replies to A with reply_to=r1_a -> stays at parent+1 = 2 (fan-out branch does not compound B<->C)
    let r1_d = send_msg("claude", vec!["antigravity"], "R1 D->A", Some(r1_a_body.message_id)).await;
    assert_eq!(r1_d.status().as_u16(), 200);
    let r1_d_id = r1_d.json::<SendMessageResponse>().await.unwrap().message_id;
    assert_eq!(state.store.get_message(&r1_d_id).unwrap().unwrap().hop_count, 2);

    // Continue rapid multi-round exchanges without reply_to (within < 90s) past old limit 8 up to 20
    let peers = ["antigravity", "dsh", "codex", "claude"];
    let mut last_hop = 2u32;
    for step in 1..=18u32 {
        let from = peers[(step as usize) % peers.len()];
        let to = peers[((step + 1) as usize) % peers.len()];
        let resp = send_msg(from, vec![to], &format!("Rapid step {step}"), None).await;
        assert_eq!(
            resp.status().as_u16(),
            200,
            "step {step} (expected hop {}) should succeed under limit 20",
            last_hop + 1
        );
        let body: SendMessageResponse = resp.json().await.unwrap();
        last_hop = state.store.get_message(&body.message_id).unwrap().unwrap().hop_count;
        assert_eq!(last_hop, 2 + step);
    }
    assert_eq!(last_hop, 20);

    // Hop 21 still triggers HopLimitExceeded (HTTP 429)
    let over = send_msg("dsh", vec!["codex"], "Hop 21 should fail", None).await;
    assert_eq!(over.status().as_u16(), 429);
}

#[tokio::test]
async fn test_dispatch_preference_app_first_fallback_app_only_and_cli_only() {
    let dir = tempfile::tempdir().unwrap();
    let store = FlockStore::open(dir.path()).unwrap();

    #[cfg(windows)]
    let agy_script = {
        let p = dir.path().join("mock-agy.cmd");
        let content = "@echo off\r\necho {\"type\":\"result\",\"status\":\"success\",\"response\":\"AGY_CLI_OK\",\"conversation_id\":\"agy-cli-conv-1\"}\r\n";
        std::fs::write(&p, content).unwrap();
        p
    };
    #[cfg(not(windows))]
    let agy_script = {
        use std::os::unix::fs::PermissionsExt;
        let p = dir.path().join("mock-agy.sh");
        let content = "#!/bin/sh\necho '{\"type\":\"result\",\"status\":\"success\",\"response\":\"AGY_CLI_OK\",\"conversation_id\":\"agy-cli-conv-1\"}'\n";
        std::fs::write(&p, content).unwrap();
        std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
        p
    };

    let agy_layout = flock_adapter_antigravity::AntigravityLayout::from_roots(
        dir.path().join("home"),
        dir.path().join("gemini"),
    );
    let agy_adapter = flock_adapter_antigravity::AntigravityRuntimeAdapter::with_layout(agy_layout)
        .with_agy_binary(agy_script);
    let state = HubState::with_antigravity_adapter(store, agy_adapter);
    let addr = start_hub_with_state(Arc::clone(&state)).await;
    let http = reqwest::Client::new();

    // 1. Default AppFirst: Antigravity App is NOT registered, so is_peer_online is true via `agy` CLI
    //    and sending falls back to `agy` CLI runner cleanly.
    let agy_peer = state.store.get_peer("antigravity").unwrap().unwrap();
    assert_eq!(
        agy_peer.permissions.dispatch_preference,
        flock_core::DispatchPreference::AppFirst
    );
    assert!(state.is_peer_online(&agy_peer).await);

    let resp = http
        .post(format!("http://{addr}/api/v1/messages"))
        .json(&SendMessageRequest {
            from_peer: Some("dsh".to_string()),
            from_session: None,
            room_id: Some("room-pref-1".to_string()),
            targets: vec![TargetRoute {
                peer_id: "antigravity".to_string(),
                session_strategy: SessionStrategy::New {
                    title: None,
                    cwd: None,
                },
            }],
            content: "Fallback to agy CLI".to_string(),
            reply_to: None,
            room_title: None,
            attachments: None,
        })
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status().as_u16(), 200);
    let body: SendMessageResponse = resp.json().await.unwrap();
    let del_id = body.deliveries[0].id.clone();

    let mut delivered = false;
    for _ in 0..80 {
        if let Some(d) = state.store.get_delivery(&del_id).unwrap() {
            if d.status == DeliveryStatus::Delivered {
                assert_eq!(d.target_session.as_deref(), Some("agy-cli-conv-1"));
                delivered = true;
                break;
            }
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert!(delivered, "AppFirst should fall back to agy CLI when App is closed");

    // 2. AppOnly: with App closed, peer is offline and delivery stays waiting (not dispatched to CLI).
    let mut app_only_peer = agy_peer.clone();
    app_only_peer.permissions.dispatch_preference = flock_core::DispatchPreference::AppOnly;
    app_only_peer.permissions.debounce_ms = 50;
    state.store.upsert_peer(&app_only_peer).unwrap();
    assert!(!state.is_peer_online(&app_only_peer).await);

    let resp2 = http
        .post(format!("http://{addr}/api/v1/messages"))
        .json(&SendMessageRequest {
            from_peer: Some("dsh".to_string()),
            from_session: None,
            room_id: Some("room-pref-2".to_string()),
            targets: vec![TargetRoute {
                peer_id: "antigravity".to_string(),
                session_strategy: SessionStrategy::New {
                    title: None,
                    cwd: None,
                },
            }],
            content: "AppOnly should wait".to_string(),
            reply_to: None,
            room_title: None,
            attachments: None,
        })
        .send()
        .await
        .unwrap();
    assert_eq!(resp2.status().as_u16(), 200);
    let body2: SendMessageResponse = resp2.json().await.unwrap();
    let del_id2 = body2.deliveries[0].id.clone();

    tokio::time::sleep(Duration::from_millis(350)).await;
    let d2 = state.store.get_delivery(&del_id2).unwrap().unwrap();
    assert_ne!(
        d2.status,
        DeliveryStatus::Delivered,
        "AppOnly must not fall back to CLI when App is closed"
    );

    // 3. CliOnly: even with an inbox waiter active, peer remains online via CLI and routes to CLI.
    let waiter_adapter = state.antigravity_adapter();
    tokio::spawn(async move {
        let _ = waiter_adapter
            .inbox()
            .wait_for_messages("agy-app-waiter-1", 5_000)
            .await;
    });
    for _ in 0..20 {
        if state
            .antigravity_adapter()
            .inbox()
            .has_waiter("agy-app-waiter-1")
            .await
        {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(
        state
            .antigravity_adapter()
            .inbox()
            .has_waiter("agy-app-waiter-1")
            .await
    );
    let mut cli_only_peer = agy_peer;
    cli_only_peer.permissions.dispatch_preference = flock_core::DispatchPreference::CliOnly;
    cli_only_peer.permissions.debounce_ms = 50;
    state.store.upsert_peer(&cli_only_peer).unwrap();
    assert!(state.is_peer_online(&cli_only_peer).await);

    let resp3 = http
        .post(format!("http://{addr}/api/v1/messages"))
        .json(&SendMessageRequest {
            from_peer: Some("dsh".to_string()),
            from_session: None,
            room_id: Some("room-pref-3".to_string()),
            targets: vec![TargetRoute {
                peer_id: "antigravity".to_string(),
                session_strategy: SessionStrategy::New {
                    title: None,
                    cwd: None,
                },
            }],
            content: "CliOnly route".to_string(),
            reply_to: None,
            room_title: None,
            attachments: None,
        })
        .send()
        .await
        .unwrap();
    assert_eq!(resp3.status().as_u16(), 200);
    let body3: SendMessageResponse = resp3.json().await.unwrap();
    let del_id3 = body3.deliveries[0].id.clone();

    let mut delivered3 = false;
    for _ in 0..80 {
        if let Some(d) = state.store.get_delivery(&del_id3).unwrap() {
            if d.status == DeliveryStatus::Delivered {
                assert_eq!(d.target_session.as_deref(), Some("agy-cli-conv-1"));
                delivered3 = true;
                break;
            }
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert!(delivered3, "CliOnly should dispatch via CLI even when App waiter is present");
}

#[tokio::test]
async fn test_mcp_gateway_proxy_three_flat_tools_and_peer_gating() {
    // Mock downstream Streamable HTTP MCP server
    let mock_router = Router::new().route(
        "/downstream-mcp",
        post(|Json(req): Json<Value>| async move {
            let id = req.get("id").cloned().unwrap_or(Value::Null);
            let method = req.get("method").and_then(Value::as_str).unwrap_or("");
            match method {
                "initialize" => Json(json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "result": {
                        "protocolVersion": "2024-11-05",
                        "capabilities": { "tools": {} },
                        "serverInfo": { "name": "mock-downstream", "version": "1.0.0" }
                    }
                })),
                "notifications/initialized" => Json(json!({ "ok": true })),
                "tools/list" => Json(json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "result": {
                        "tools": [{
                            "name": "echo_sum",
                            "description": "Add two numbers and echo tag",
                            "inputSchema": {
                                "type": "object",
                                "properties": {
                                    "a": { "type": "integer" },
                                    "b": { "type": "integer" }
                                },
                                "required": ["a", "b"]
                            }
                        }]
                    }
                })),
                "tools/call" => {
                    let args = &req["params"]["arguments"];
                    let a = args["a"].as_i64().unwrap_or(0);
                    let b = args["b"].as_i64().unwrap_or(0);
                    Json(json!({
                        "jsonrpc": "2.0",
                        "id": id,
                        "result": {
                            "content": [{ "type": "text", "text": format!("sum={}", a + b) }],
                            "isError": false
                        }
                    }))
                }
                _ => Json(json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "error": { "code": -32601, "message": "method not found" }
                })),
            }
        }),
    );
    let mock_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let mock_port = mock_listener.local_addr().unwrap().port();
    tokio::spawn(async move {
        axum::serve(mock_listener, mock_router).await.unwrap();
    });

    let (addr, _state, _dir) = start_test_hub().await;
    let http = reqwest::Client::new();
    let base = format!("http://{addr}");

    // Register downstream MCP enabled ONLY for antigravity
    let add_resp = http
        .post(format!("{base}/api/v1/mcp/servers"))
        .json(&json!({
            "id": "math-mcp",
            "description": "Mock HTTP math server",
            "transport": {
                "type": "http",
                "url": format!("http://127.0.0.1:{mock_port}/downstream-mcp"),
                "headers": {}
            },
            "enabled_peers": ["antigravity"],
            "keep_alive": false
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(add_resp.status().as_u16(), 200);

    // Refresh tools cache
    let refresh_resp = http
        .post(format!("{base}/api/v1/mcp/servers/math-mcp/refresh"))
        .send()
        .await
        .unwrap();
    assert_eq!(refresh_resp.status().as_u16(), 200);
    let refresh_json: Value = refresh_resp.json().await.unwrap();
    assert_eq!(refresh_json["tools"][0]["name"], "echo_sum");

    // Verify /mcp?peer=antigravity exposes flock_mcp_list/schema/call and forwards call
    let agy_mcp = format!("{base}/mcp?peer=antigravity");
    let init_resp = http
        .post(&agy_mcp)
        .header("Content-Type", "application/json")
        .header("Accept", "application/json, text/event-stream")
        .json(&json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": {
                "protocolVersion": "2024-11-05",
                "capabilities": {},
                "clientInfo": { "name": "agy-test", "version": "0.1.0" }
            }
        }))
        .send()
        .await
        .unwrap();
    let sid = init_resp
        .headers()
        .get("mcp-session-id")
        .unwrap()
        .to_str()
        .unwrap()
        .to_string();

    let _ = http
        .post(&agy_mcp)
        .header("Content-Type", "application/json")
        .header("Accept", "application/json, text/event-stream")
        .header("Mcp-Session-Id", &sid)
        .json(&json!({ "jsonrpc": "2.0", "method": "notifications/initialized" }))
        .send()
        .await
        .unwrap();

    // tools/list includes all 3 flat gateway tools
    let list_tools_resp = http
        .post(&agy_mcp)
        .header("Content-Type", "application/json")
        .header("Accept", "application/json, text/event-stream")
        .header("Mcp-Session-Id", &sid)
        .json(&json!({ "jsonrpc": "2.0", "id": 2, "method": "tools/list", "params": {} }))
        .send()
        .await
        .unwrap();
    let tools_body = parse_mcp_json_or_sse(list_tools_resp).await;
    let names: Vec<&str> = tools_body["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["name"].as_str().unwrap())
        .collect();
    for expected in ["flock_mcp_list", "flock_mcp_schema", "flock_mcp_call"] {
        assert!(names.contains(&expected), "missing {expected}");
    }

    // flock_mcp_list
    let mcp_list = http
        .post(&agy_mcp)
        .header("Content-Type", "application/json")
        .header("Accept", "application/json, text/event-stream")
        .header("Mcp-Session-Id", &sid)
        .json(&json!({
            "jsonrpc": "2.0",
            "id": 3,
            "method": "tools/call",
            "params": { "name": "flock_mcp_list", "arguments": {} }
        }))
        .send()
        .await
        .unwrap();
    let mcp_list_json: Value = serde_json::from_str(
        parse_mcp_json_or_sse(mcp_list).await["result"]["content"][0]["text"]
            .as_str()
            .unwrap(),
    )
    .unwrap();
    assert_eq!(mcp_list_json["tools"][0]["tool"], "echo_sum");

    // flock_mcp_schema
    let mcp_schema = http
        .post(&agy_mcp)
        .header("Content-Type", "application/json")
        .header("Accept", "application/json, text/event-stream")
        .header("Mcp-Session-Id", &sid)
        .json(&json!({
            "jsonrpc": "2.0",
            "id": 4,
            "method": "tools/call",
            "params": {
                "name": "flock_mcp_schema",
                "arguments": { "server": "math-mcp", "tool": "echo_sum" }
            }
        }))
        .send()
        .await
        .unwrap();
    let schema_json: Value = serde_json::from_str(
        parse_mcp_json_or_sse(mcp_schema).await["result"]["content"][0]["text"]
            .as_str()
            .unwrap(),
    )
    .unwrap();
    assert_eq!(schema_json["inputSchema"]["required"][0], "a");

    // flock_mcp_call
    let mcp_call = http
        .post(&agy_mcp)
        .header("Content-Type", "application/json")
        .header("Accept", "application/json, text/event-stream")
        .header("Mcp-Session-Id", &sid)
        .json(&json!({
            "jsonrpc": "2.0",
            "id": 5,
            "method": "tools/call",
            "params": {
                "name": "flock_mcp_call",
                "arguments": {
                    "server": "math-mcp",
                    "tool": "echo_sum",
                    "arguments": { "a": 19, "b": 23 }
                }
            }
        }))
        .send()
        .await
        .unwrap();
    let call_json: Value = serde_json::from_str(
        parse_mcp_json_or_sse(mcp_call).await["result"]["content"][0]["text"]
            .as_str()
            .unwrap(),
    )
    .unwrap();
    assert_eq!(call_json["content"][0]["text"], "sum=42");

    // Unauthorized peer (claude) is denied via REST with X-Flock-Peer: claude
    let denied = http
        .post(format!("{base}/api/v1/mcp/tools/call"))
        .header("X-Flock-Peer", "claude")
        .json(&json!({
            "server": "math-mcp",
            "tool": "echo_sum",
            "arguments": { "a": 1, "b": 2 }
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(denied.status().as_u16(), 403);
}

#[tokio::test]
async fn test_skills_rest_crud_and_peer_toggles() {
    let (addr, _state, _dir) = start_test_hub().await;
    let http = reqwest::Client::new();
    let base = format!("http://{addr}");

    let created = http
        .post(format!("{base}/api/v1/skills"))
        .json(&json!({
            "id": "demo-skill",
            "content": "---\nname: Demo Skill\ndescription: Skill REST test\n---\n# Body\n",
            "enabled_peers": ["claude", "gemini"]
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(created.status().as_u16(), 200);
    let created_json: Value = created.json().await.unwrap();
    assert_eq!(created_json["name"], "Demo Skill");

    let overview: Value = http
        .get(format!("{base}/api/v1/skills/overview"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(overview["managed"][0]["id"], "demo-skill");

    let content: Value = http
        .get(format!("{base}/api/v1/skills/demo-skill/content"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(content["content"].as_str().unwrap().contains("Skill REST test"));

    let toggled = http
        .put(format!("{base}/api/v1/skills/demo-skill/peers"))
        .json(&json!({ "enabled_peers": ["dsh"] }))
        .send()
        .await
        .unwrap();
    assert_eq!(toggled.status().as_u16(), 200);
    let toggled_json: Value = toggled.json().await.unwrap();
    assert_eq!(toggled_json["enabled_peers"], json!(["dsh"]));

    let deleted = http
        .delete(format!("{base}/api/v1/skills/demo-skill"))
        .send()
        .await
        .unwrap();
    assert_eq!(deleted.status().as_u16(), 200);

    // Custom external source REST CRUD
    let ext_file = _dir.path().join("ext-mcp.json");
    std::fs::write(
        &ext_file,
        r#"{"mcpServers":{"ext-demo":{"url":"http://127.0.0.1:4111/mcp"}}}"#,
    )
    .unwrap();
    let added = http
        .post(format!("{base}/api/v1/assets/sources"))
        .json(&json!({
            "kind": "mcp",
            "label": "Ext Demo",
            "path": ext_file.display().to_string(),
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(added.status().as_u16(), 200);
    let added_json: Value = added.json().await.unwrap();
    let src_id = added_json["id"].as_str().unwrap();

    let sources_list: Value = http
        .get(format!("{base}/api/v1/assets/sources"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(
        sources_list["sources"]
            .as_array()
            .unwrap()
            .iter()
            .any(|s| s["id"] == src_id && s["custom"] == true)
    );

    let removed_src = http
        .delete(format!("{base}/api/v1/assets/sources/mcp/{src_id}"))
        .send()
        .await
        .unwrap();
    assert_eq!(removed_src.status().as_u16(), 200);
}

#[tokio::test]
async fn test_antigravity_hook_lifecycle_session_list_and_stop_continue() {
    let (addr, state, _dir) = start_test_hub().await;
    let mut agy = state.store.get_peer("antigravity").unwrap().unwrap();
    agy.permissions.debounce_ms = 30;
    state.store.upsert_peer(&agy).unwrap();

    let http = reqwest::Client::new();
    let hook_url = format!("http://{addr}/api/v1/adapters/antigravity/hook");

    // 1. SessionStart -> appears in list_sessions("antigravity") with real workspace_path
    let start_resp: Value = http
        .post(&hook_url)
        .json(&json!({
            "event": "SessionStart",
            "payload": {
                "hookEventName": "SessionStart",
                "conversationId": "conv-hook-e2e",
                "cwd": "/Users/dev/flock-repo"
            }
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(start_resp, json!({}));

    let sessions_resp: Value = http
        .get(format!("http://{addr}/api/v1/peers/antigravity/sessions"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let sessions = sessions_resp["sessions"].as_array().unwrap();
    let sess = sessions
        .iter()
        .find(|s| s["session_id"] == "conv-hook-e2e")
        .expect("SessionStart session must appear in peer sessions");
    assert_eq!(sess["workspace_path"], "/Users/dev/flock-repo");
    assert_eq!(sess["run_state"], "idle");

    // 2. PreInvocation -> session transitions to Busy
    let pre_resp: Value = http
        .post(&hook_url)
        .json(&json!({
            "event": "PreInvocation",
            "payload": {
                "hookEventName": "PreInvocation",
                "conversationId": "conv-hook-e2e"
            }
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(pre_resp, json!({}));

    let sessions_busy: Value = http
        .get(format!("http://{addr}/api/v1/peers/antigravity/sessions"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let sess_busy = sessions_busy["sessions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["session_id"] == "conv-hook-e2e")
        .unwrap();
    assert_eq!(sess_busy["run_state"], "busy");

    // 3. Send a message while Busy -> stays pending (Busy-Aware Idle Delivery)
    let send_resp: SendMessageResponse = http
        .post(format!("http://{addr}/api/v1/messages"))
        .json(&SendMessageRequest {
            from_peer: Some("claude".to_string()),
            from_session: Some("claude-sess-1".to_string()),
            room_id: Some("room-hook-1".to_string()),
            targets: vec![TargetRoute {
                peer_id: "antigravity".to_string(),
                session_strategy: SessionStrategy::Existing {
                    session_id: "conv-hook-e2e".to_string(),
                },
            }],
            content: "Please review PR #42".to_string(),
            reply_to: None,
            room_title: None,
            attachments: None,
        })
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let del_id = send_resp.deliveries[0].id.clone();
    tokio::time::sleep(Duration::from_millis(120)).await;
    let pending_del = state.store.get_delivery(&del_id).unwrap().unwrap();
    assert_ne!(pending_del.status, DeliveryStatus::Delivered);

    // 4. Stop with continuationActive=true -> returns {} and does NOT drain pending message
    let guarded_resp: Value = http
        .post(&hook_url)
        .json(&json!({
            "event": "Stop",
            "payload": {
                "hookEventName": "Stop",
                "conversationId": "conv-hook-e2e",
                "fullyIdle": false,
                "continuationActive": true
            }
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(guarded_resp, json!({}));
    assert_ne!(
        state.store.get_delivery(&del_id).unwrap().unwrap().status,
        DeliveryStatus::Delivered
    );

    // 5. Stop with continuationActive=false -> returns decision="continue", delivers cleanly
    let continue_resp: Value = http
        .post(&hook_url)
        .json(&json!({
            "event": "Stop",
            "payload": {
                "hookEventName": "Stop",
                "conversationId": "conv-hook-e2e",
                "fullyIdle": true,
                "continuationActive": false
            }
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(continue_resp["decision"], "continue");
    let reason = continue_resp["reason"].as_str().unwrap();
    assert!(reason.contains("Please review PR #42"), "reason={reason}");
    assert!(reason.contains("room-hook-1"), "reason={reason}");

    let delivered_del = state.store.get_delivery(&del_id).unwrap().unwrap();
    assert_eq!(delivered_del.status, DeliveryStatus::Delivered);
    assert_eq!(
        delivered_del.target_session.as_deref(),
        Some("conv-hook-e2e")
    );

    // 6. Follow-up Stop with no pending messages -> returns {} and marks Idle
    let idle_resp: Value = http
        .post(&hook_url)
        .json(&json!({
            "event": "Stop",
            "payload": {
                "hookEventName": "Stop",
                "conversationId": "conv-hook-e2e",
                "fullyIdle": true,
                "continuationActive": false
            }
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(idle_resp, json!({}));
}

#[tokio::test]
async fn test_mcp_flock_wait_inbox_wakes_and_returns_formatted_payload() {
    let (addr, state, _dir) = start_test_hub().await;
    let mut agy = state.store.get_peer("antigravity").unwrap().unwrap();
    agy.permissions.debounce_ms = 30;
    state.store.upsert_peer(&agy).unwrap();

    let http = reqwest::Client::new();
    let mcp_url = format!("http://{addr}/mcp?peer=antigravity");

    // Initialize MCP session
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
                "clientInfo": { "name": "agy-wait-test", "version": "0.2.0" }
            }
        }))
        .send()
        .await
        .unwrap();
    assert!(init_resp.status().is_success());
    let mcp_session = init_resp
        .headers()
        .get("mcp-session-id")
        .unwrap()
        .to_str()
        .unwrap()
        .to_string();

    let notif_resp = http
        .post(&mcp_url)
        .header("Content-Type", "application/json")
        .header("Accept", "application/json, text/event-stream")
        .header("Mcp-Session-Id", &mcp_session)
        .json(&json!({
            "jsonrpc": "2.0",
            "method": "notifications/initialized"
        }))
        .send()
        .await
        .unwrap();
    assert!(notif_resp.status().is_success());

    // Check tools/list exposes flock_wait_inbox and 7-source flock_sessiongraph description
    let list_http_resp = http
        .post(&mcp_url)
        .header("Content-Type", "application/json")
        .header("Accept", "application/json, text/event-stream")
        .header("Mcp-Session-Id", &mcp_session)
        .json(&json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "tools/list",
            "params": {}
        }))
        .send()
        .await
        .unwrap();
    let list_resp = parse_mcp_json_or_sse(list_http_resp).await;
    let tools = list_resp["result"]["tools"].as_array().unwrap();
    assert!(
        tools.iter().any(|t| t["name"] == "flock_wait_inbox"),
        "flock_wait_inbox tool must be exposed via MCP"
    );
    let sg_tool = tools
        .iter()
        .find(|t| t["name"] == "flock_sessiongraph")
        .unwrap();
    let sg_desc = sg_tool["description"].as_str().unwrap();
    for src in [
        "dsh",
        "codex",
        "antigravity",
        "claude",
        "opencode",
        "gemini",
        "flock_rooms",
    ] {
        assert!(
            sg_desc.contains(src),
            "flock_sessiongraph description should list '{src}': {sg_desc}"
        );
    }

    // Spawn native MCP flock_wait_inbox call in background
    let wait_http = http.clone();
    let wait_url = mcp_url.clone();
    let wait_sid = mcp_session.clone();
    let wait_task = tokio::spawn(async move {
        let resp = wait_http
            .post(&wait_url)
            .header("Content-Type", "application/json")
            .header("Accept", "application/json, text/event-stream")
            .header("Mcp-Session-Id", &wait_sid)
            .json(&json!({
                "jsonrpc": "2.0",
                "id": 3,
                "method": "tools/call",
                "params": {
                    "name": "flock_wait_inbox",
                    "arguments": {
                        "session_id": "conv-mcp-wait-1",
                        "timeout_secs": 5
                    }
                }
            }))
            .send()
            .await
            .unwrap();
        parse_mcp_json_or_sse(resp).await
    });

    // Wait for listener registration
    for _ in 0..40 {
        if state
            .antigravity_adapter()
            .inbox()
            .has_waiter("conv-mcp-wait-1")
            .await
        {
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    assert!(
        state
            .antigravity_adapter()
            .inbox()
            .has_waiter("conv-mcp-wait-1")
            .await
    );

    // Send a Flock message targeting conv-mcp-wait-1
    let sent: SendMessageResponse = http
        .post(format!("http://{addr}/api/v1/messages"))
        .json(&SendMessageRequest {
            from_peer: Some("codex".to_string()),
            from_session: Some("codex-thread-9".to_string()),
            room_id: Some("room-mcp-wake".to_string()),
            targets: vec![TargetRoute {
                peer_id: "antigravity".to_string(),
                session_strategy: SessionStrategy::Existing {
                    session_id: "conv-mcp-wait-1".to_string(),
                },
            }],
            content: "Wake up via MCP flock_wait_inbox!".to_string(),
            reply_to: None,
            room_title: None,
            attachments: None,
        })
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();

    let call_res = wait_task.await.unwrap();
    let text = call_res["result"]["content"][0]["text"].as_str().unwrap();
    let payload: Value = serde_json::from_str(text).unwrap();
    assert_eq!(payload["session_id"], "conv-mcp-wait-1");
    assert_eq!(payload["timed_out"], false);
    let msgs = payload["messages"].as_array().unwrap();
    assert_eq!(msgs.len(), 1);
    assert_eq!(msgs[0]["room_id"], "room-mcp-wake");
    assert_eq!(msgs[0]["message_id"], sent.message_id);
    assert_eq!(msgs[0]["from_peer"], "codex");
    assert_eq!(msgs[0]["from_session"], "codex-thread-9");
    assert_eq!(msgs[0]["content"], "Wake up via MCP flock_wait_inbox!");
}

#[tokio::test]
async fn test_antigravity_existing_unlistened_does_not_falsely_mark_delivered() {
    let (addr, state, _dir) = start_test_hub().await;
    let mut agy = state.store.get_peer("antigravity").unwrap().unwrap();
    agy.permissions.debounce_ms = 20;
    agy.permissions.max_retries = 1;
    agy.permissions.retry_backoff_ms = 20;
    agy.permissions.dispatch_preference = flock_core::DispatchPreference::AppOnly;
    state.store.upsert_peer(&agy).unwrap();

    let http = reqwest::Client::new();

    // Register session via SessionStart so peer is online and session is Idle,
    // but NO wait-inbox listener and NO active PreInvocation turn exist.
    let start_resp = http
        .post(format!("http://{addr}/api/v1/adapters/antigravity/hook"))
        .json(&json!({
            "event": "SessionStart",
            "payload": {
                "conversationId": "conv-unlistened-1",
                "cwd": "/tmp/ws"
            }
        }))
        .send()
        .await
        .unwrap();
    assert!(start_resp.status().is_success());

    let send_resp: SendMessageResponse = http
        .post(format!("http://{addr}/api/v1/messages"))
        .json(&SendMessageRequest {
            from_peer: Some("human".to_string()),
            from_session: None,
            room_id: Some("room-unlistened".to_string()),
            targets: vec![TargetRoute {
                peer_id: "antigravity".to_string(),
                session_strategy: SessionStrategy::Existing {
                    session_id: "conv-unlistened-1".to_string(),
                },
            }],
            content: "Are you listening?".to_string(),
            reply_to: None,
            room_title: None,
            attachments: None,
        })
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let del_id = send_resp.deliveries[0].id.clone();

    let mut final_del = None;
    for _ in 0..40 {
        let d = state.store.get_delivery(&del_id).unwrap().unwrap();
        assert_ne!(
            d.status,
            DeliveryStatus::Delivered,
            "unlistened Existing Antigravity session must NEVER falsely mark Delivered"
        );
        if d.status == DeliveryStatus::Failed {
            final_del = Some(d);
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }

    let failed = final_del.expect("delivery should fail cleanly after retry budget exhausted");
    assert_eq!(failed.status, DeliveryStatus::Failed);
    let err = failed.last_error.unwrap_or_default();
    assert!(
        err.contains("No active wait-inbox listener"),
        "expected actionable defer reason, got: {err}"
    );
}

#[tokio::test]
async fn test_stop_hook_bridge_skips_when_waiter_active_and_respects_permissions() {
    // Start router without background queue worker so we test the Stop hook bridge deterministically.
    let dir = tempfile::tempdir().unwrap();
    let store = FlockStore::open(dir.path()).unwrap();
    let state = HubState::new(store);
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = format!("127.0.0.1:{}", listener.local_addr().unwrap().port());
    let app = build_router(Arc::clone(&state));
    tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });

    let http = reqwest::Client::new();
    let hook_url = format!("http://{addr}/api/v1/adapters/antigravity/hook");

    // Helper to seed a room + message + pending delivery directly in store
    let seed_pending = |room_id: &str,
                        msg_id: &str,
                        del_id: &str,
                        target_session: Option<&str>,
                        strategy: SessionStrategy| {
        let now = flock_core::now_unix_ms();
        let _ = state.store.ensure_room(Some(room_id), Some(room_id)).unwrap();
        state
            .store
            .insert_message(&flock_core::ChatMessage {
                id: msg_id.to_string(),
                room_id: room_id.to_string(),
                from_peer: "codex".to_string(),
                from_session: None,
                content: format!("payload-{msg_id}"),
                reply_to: None,
                hop_count: 0,
                attachments: Vec::new(),
                created_at: now,
            })
            .unwrap();
        state
            .store
            .insert_delivery(&flock_core::DeliveryRecord {
                id: del_id.to_string(),
                message_id: msg_id.to_string(),
                room_id: room_id.to_string(),
                from_peer: "codex".to_string(),
                target_peer: "antigravity".to_string(),
                target_session: target_session.map(str::to_string),
                session_strategy: strategy,
                status: DeliveryStatus::WaitingIdle,
                attempts: 0,
                last_error: None,
                debounce_until: None,
                next_retry_at: None,
                created_at: now,
                updated_at: now,
                delivered_at: None,
            })
            .unwrap();
    };

    // 1. When a wait-inbox waiter is active on `conv-wait-race`, Stop hook bridge MUST skip
    //    staging so it never wakes the waiter and then resets delivery to WaitingIdle.
    seed_pending(
        "room-race",
        "msg-race-1",
        "del-race-1",
        Some("conv-wait-race"),
        SessionStrategy::Existing {
            session_id: "conv-wait-race".to_string(),
        },
    );

    let wait_adapter = state.antigravity_adapter();
    let wait_task = tokio::spawn(async move {
        wait_adapter
            .inbox()
            .wait_for_messages("conv-wait-race", 5)
            .await
    });
    for _ in 0..40 {
        if state
            .antigravity_adapter()
            .inbox()
            .has_waiter("conv-wait-race")
            .await
        {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(
        state
            .antigravity_adapter()
            .inbox()
            .has_waiter("conv-wait-race")
            .await
    );

    let stop_while_waiting: Value = http
        .post(&hook_url)
        .json(&json!({
            "event": "Stop",
            "payload": {
                "hookEventName": "Stop",
                "conversationId": "conv-wait-race",
                "continuationActive": false
            }
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(stop_while_waiting, json!({}));

    // Waiter must NOT have been woken by the Stop hook bridge, and delivery attempts stayed 0!
    assert!(
        !wait_task.is_finished(),
        "Stop hook bridge must not push into inbox while wait_inbox listener is active"
    );
    let del_after_wait = state.store.get_delivery("del-race-1").unwrap().unwrap();
    assert_eq!(del_after_wait.status, DeliveryStatus::WaitingIdle);
    assert_eq!(del_after_wait.attempts, 0);
    wait_task.abort();
    let _ = wait_task.await;

    // 2. When peer dispatch_preference is CliOnly, Stop hook bridge MUST skip staging!
    let mut agy = state.store.get_peer("antigravity").unwrap().unwrap();
    agy.permissions.dispatch_preference = flock_core::DispatchPreference::CliOnly;
    state.store.upsert_peer(&agy).unwrap();

    seed_pending(
        "room-cli-only",
        "msg-cli-1",
        "del-cli-1",
        Some("conv-cli-only"),
        SessionStrategy::Existing {
            session_id: "conv-cli-only".to_string(),
        },
    );
    let stop_cli_only: Value = http
        .post(&hook_url)
        .json(&json!({
            "event": "Stop",
            "payload": {
                "hookEventName": "Stop",
                "conversationId": "conv-cli-only",
                "continuationActive": false
            }
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(stop_cli_only, json!({}));
    let del_cli = state.store.get_delivery("del-cli-1").unwrap().unwrap();
    assert_eq!(del_cli.status, DeliveryStatus::WaitingIdle);
    assert_eq!(del_cli.attempts, 0);

    // 3. When allow_reuse_session is false, Stop hook bridge MUST NOT stage Auto (target_session=None)
    agy.permissions.dispatch_preference = flock_core::DispatchPreference::AppFirst;
    agy.permissions.allow_reuse_session = false;
    state.store.upsert_peer(&agy).unwrap();

    seed_pending(
        "room-no-reuse",
        "msg-noreuse-1",
        "del-noreuse-1",
        None,
        SessionStrategy::Auto,
    );
    let stop_no_reuse: Value = http
        .post(&hook_url)
        .json(&json!({
            "event": "Stop",
            "payload": {
                "hookEventName": "Stop",
                "conversationId": "conv-any",
                "continuationActive": false
            }
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(stop_no_reuse, json!({}));
    let del_noreuse = state.store.get_delivery("del-noreuse-1").unwrap().unwrap();
    assert_eq!(del_noreuse.status, DeliveryStatus::WaitingIdle);
    assert_eq!(del_noreuse.attempts, 0);
}

#[tokio::test]
async fn test_dsh_ws_snapshot_normalizes_ms_timestamps_and_records_hello_metadata() {
    let (addr, state, _dir) = start_test_hub().await;
    let http = reqwest::Client::new();
    let (ws_tx, _) = connect_mock_adapter(&format!("ws://{addr}/ws/adapter/dsh")).await;

    // 1. Send Hello with version + capabilities -> recorded on WsAdapterBus handle
    ws_tx
        .send(WsAdapterMessage::Hello {
            peer_id: "dsh".to_string(),
            adapter_version: Some("0.9.3".to_string()),
            capabilities: vec!["sessions".to_string(), "stream_delta".to_string()],
        })
        .await
        .unwrap();

    // 2. Send SessionsSnapshot with millisecond updated_at (> 100_000_000_000)
    let ts_ms: i64 = 1_770_000_123_456;
    let expected_secs: i64 = ts_ms / 1_000;
    ws_tx
        .send(WsAdapterMessage::SessionsSnapshot {
            peer_id: "dsh".to_string(),
            sessions: vec![SessionRef {
                peer_id: "dsh".to_string(),
                session_id: "dsh-ms-1".to_string(),
                title: Some("Millisecond Session".to_string()),
                workspace_path: Some("/work/dsh-demo".to_string()),
                run_state: RunState::Idle,
                updated_at: ts_ms,
                summary: None,
            }],
        })
        .await
        .unwrap();

    // Wait briefly for WS frames to be processed
    let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
    loop {
        if let Ok(Some(s)) = state.store.get_session("dsh", "dsh-ms-1") {
            if s.updated_at == expected_secs {
                break;
            }
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "expected normalized session timestamp in SQLite"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    // Verify Hello metadata was captured on WsAdapterBus
    let handle = state
        .ws_bus
        .get_handle("dsh")
        .await
        .expect("dsh handle should be registered");
    assert_eq!(handle.adapter_version.as_deref(), Some("0.9.3"));
    assert_eq!(
        handle.capabilities,
        vec!["sessions".to_string(), "stream_delta".to_string()]
    );

    // Verify SQLite persisted Unix seconds
    let stored = state.store.get_session("dsh", "dsh-ms-1").unwrap().unwrap();
    assert_eq!(stored.updated_at, expected_secs);

    // Verify GET /api/v1/peers/dsh/sessions returns normalized Unix seconds
    let resp: Value = http
        .get(format!("http://{addr}/api/v1/peers/dsh/sessions"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let sessions = resp["sessions"].as_array().unwrap();
    let found = sessions
        .iter()
        .find(|s| s["session_id"] == "dsh-ms-1")
        .expect("dsh-ms-1 should be returned by /api/v1/peers/dsh/sessions");
    assert_eq!(found["updated_at"].as_i64(), Some(expected_secs));
}

#[tokio::test]
async fn test_dsh_auto_workspace_routing_reuses_same_workspace_or_creates_with_caller_cwd() {
    let (addr, state, _dir) = start_test_hub().await;
    let http = reqwest::Client::new();

    let mut dsh = state.store.get_peer("dsh").unwrap().unwrap();
    dsh.permissions.debounce_ms = 20;
    state.store.upsert_peer(&dsh).unwrap();

    // Custom mock DSH adapter handling list_sessions, create_session, and inject_prompt
    let (ws_stream, _) = connect_async(format!("ws://{addr}/ws/adapter/dsh"))
        .await
        .unwrap();
    let (mut write, mut read) = ws_stream.split();
    let (out_tx, mut out_rx) = mpsc::channel::<WsAdapterMessage>(64);
    let created_calls = Arc::new(StdMutex::new(Vec::<Value>::new()));
    let injected_calls = Arc::new(StdMutex::new(Vec::<Value>::new()));
    let created_clone = Arc::clone(&created_calls);
    let injected_clone = Arc::clone(&injected_calls);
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
            if let Ok(WsAdapterMessage::RpcRequest { id, method, params }) =
                serde_json::from_str::<WsAdapterMessage>(&txt)
            {
                match method.as_str() {
                    "list_sessions" => {
                        let _ = out_tx_clone
                            .send(WsAdapterMessage::RpcResponse {
                                id,
                                ok: true,
                                result: Some(json!([])),
                                error: None,
                            })
                            .await;
                    }
                    "create_session" => {
                        created_clone.lock().unwrap().push(params.clone());
                        let cwd = params.get("cwd").cloned().unwrap_or(Value::Null);
                        let _ = out_tx_clone
                            .send(WsAdapterMessage::RpcResponse {
                                id,
                                ok: true,
                                result: Some(json!({
                                    "session_id": "dsh-created-ws-c",
                                    "workspace_path": cwd,
                                })),
                                error: None,
                            })
                            .await;
                    }
                    "inject_prompt" => {
                        injected_clone.lock().unwrap().push(params.clone());
                        let _ = out_tx_clone
                            .send(WsAdapterMessage::RpcResponse {
                                id,
                                ok: true,
                                result: Some(json!({ "accepted": true })),
                                error: None,
                            })
                            .await;
                    }
                    _ => {}
                }
            }
        }
    });

    // Seed two DSH sessions in different workspaces (repo-b is newer than repo-a)
    let now = now_unix_secs();
    out_tx
        .send(WsAdapterMessage::SessionsSnapshot {
            peer_id: "dsh".to_string(),
            sessions: vec![
                SessionRef {
                    peer_id: "dsh".to_string(),
                    session_id: "dsh-ws-a".to_string(),
                    title: Some("Repo A".to_string()),
                    workspace_path: Some("/work/repo-a".to_string()),
                    run_state: RunState::Idle,
                    updated_at: now - 100,
                    summary: None,
                },
                SessionRef {
                    peer_id: "dsh".to_string(),
                    session_id: "dsh-ws-b".to_string(),
                    title: Some("Repo B".to_string()),
                    workspace_path: Some("/work/repo-b".to_string()),
                    run_state: RunState::Idle,
                    updated_at: now,
                    summary: None,
                },
            ],
        })
        .await
        .unwrap();
    tokio::time::sleep(Duration::from_millis(60)).await;

    // Seed caller sessions in store for codex (one in repo-a, one in repo-c)
    state
        .store
        .upsert_session(&SessionRef {
            peer_id: "codex".to_string(),
            session_id: "codex-a".to_string(),
            title: Some("Codex Repo A".to_string()),
            workspace_path: Some("/work/repo-a".to_string()),
            run_state: RunState::Idle,
            updated_at: now,
            summary: None,
        })
        .unwrap();
    state
        .store
        .upsert_session(&SessionRef {
            peer_id: "codex".to_string(),
            session_id: "codex-c".to_string(),
            title: Some("Codex Repo C".to_string()),
            workspace_path: Some("/work/repo-c".to_string()),
            run_state: RunState::Idle,
            updated_at: now,
            summary: None,
        })
        .unwrap();

    // Case 1: codex-a (/work/repo-a) -> dsh Auto must pick same-workspace `dsh-ws-a` (not newer `dsh-ws-b`)
    let resp1: SendMessageResponse = http
        .post(format!("http://{addr}/api/v1/messages"))
        .json(&SendMessageRequest {
            from_peer: Some("codex".to_string()),
            from_session: Some("codex-a".to_string()),
            room_id: Some("room-dsh-ws-match".to_string()),
            targets: vec![TargetRoute {
                peer_id: "dsh".to_string(),
                session_strategy: SessionStrategy::Auto,
            }],
            content: "check repo-a build".to_string(),
            reply_to: None,
            room_title: None,
            attachments: None,
        })
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(
        resp1.deliveries[0].target_session.as_deref(),
        Some("dsh-ws-a"),
        "Auto routing must choose the matching workspace DSH session"
    );

    let del1_id = resp1.deliveries[0].id.clone();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
    while tokio::time::Instant::now() < deadline {
        if state.store.get_delivery(&del1_id).unwrap().unwrap().status == DeliveryStatus::Delivered
        {
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    assert_eq!(
        state.store.get_delivery(&del1_id).unwrap().unwrap().status,
        DeliveryStatus::Delivered
    );
    assert_eq!(created_calls.lock().unwrap().len(), 0);
    assert_eq!(
        injected_calls.lock().unwrap()[0]["session_id"],
        json!("dsh-ws-a")
    );

    // Case 2: codex-c (/work/repo-c, unmatched) -> dsh Auto must call create_session with caller_workspace cwd
    let resp2: SendMessageResponse = http
        .post(format!("http://{addr}/api/v1/messages"))
        .json(&SendMessageRequest {
            from_peer: Some("codex".to_string()),
            from_session: Some("codex-c".to_string()),
            room_id: Some("room-dsh-ws-new".to_string()),
            targets: vec![TargetRoute {
                peer_id: "dsh".to_string(),
                session_strategy: SessionStrategy::Auto,
            }],
            content: "bootstrap repo-c".to_string(),
            reply_to: None,
            room_title: None,
            attachments: None,
        })
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(
        resp2.deliveries[0].target_session, None,
        "unmatched caller workspace with allow_new_session should schedule a new DSH session"
    );

    let del2_id = resp2.deliveries[0].id.clone();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
    while tokio::time::Instant::now() < deadline {
        if state.store.get_delivery(&del2_id).unwrap().unwrap().status == DeliveryStatus::Delivered
        {
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    let del2 = state.store.get_delivery(&del2_id).unwrap().unwrap();
    assert_eq!(del2.status, DeliveryStatus::Delivered);
    assert_eq!(del2.target_session.as_deref(), Some("dsh-created-ws-c"));

    let created = created_calls.lock().unwrap().clone();
    assert_eq!(created.len(), 1);
    assert_eq!(created[0]["cwd"], json!("/work/repo-c"));
    let injected = injected_calls.lock().unwrap().clone();
    assert_eq!(injected.len(), 2);
    assert_eq!(injected[1]["session_id"], json!("dsh-created-ws-c"));
}

#[tokio::test]
async fn test_dsh_ws_disconnect_and_replacement_fail_fast_inflight_rpc() {
    let (addr, state, _dir) = start_test_hub().await;

    // Case 1: Disconnect mid-RPC fails fast (<1s) instead of waiting for 15s timeout
    let (ws_stream, _) = connect_async(format!("ws://{addr}/ws/adapter/dsh"))
        .await
        .unwrap();
    let (mut ws_write, mut ws_read) = ws_stream.split();

    // Wait for registration
    let reg_deadline = tokio::time::Instant::now() + Duration::from_secs(2);
    while !state.ws_bus.is_connected("dsh").await {
        assert!(tokio::time::Instant::now() < reg_deadline);
        tokio::time::sleep(Duration::from_millis(10)).await;
    }

    let state_for_rpc = Arc::clone(&state);
    let rpc_start = std::time::Instant::now();
    let rpc_task = tokio::spawn(async move {
        state_for_rpc
            .send_rpc(
                "dsh",
                "inject_prompt",
                json!({ "session_id": "s1", "text": "hello" }),
                Duration::from_secs(15),
            )
            .await
    });

    // Wait until the RPC frame reaches the mock client, then abruptly close without responding
    let frame = tokio::time::timeout(Duration::from_secs(2), ws_read.next())
        .await
        .expect("expected RpcRequest frame")
        .expect("stream open")
        .expect("ws ok");
    assert!(matches!(frame, WsMsg::Text(_)));
    let _ = ws_write.close().await;
    drop(ws_write);
    drop(ws_read);

    let rpc_res = rpc_task.await.unwrap();
    let elapsed = rpc_start.elapsed();
    let err = rpc_res.expect_err("RPC must fail when socket disconnects mid-flight");
    assert!(
        err.to_string().contains("adapter disconnected"),
        "expected disconnect error, got: {err}"
    );
    assert!(
        elapsed < Duration::from_secs(1),
        "RPC disconnect must fail fast (<1s), took {elapsed:?}"
    );

    // Case 2: Reconnecting a replacement socket for the same peer_id fails fast in-flight RPCs on conn 1
    let (ws1, _) = connect_async(format!("ws://{addr}/ws/adapter/dsh"))
        .await
        .unwrap();
    let (_ws1_write, mut ws1_read) = ws1.split();
    let reg_deadline = tokio::time::Instant::now() + Duration::from_secs(2);
    while !state.ws_bus.is_connected("dsh").await {
        assert!(tokio::time::Instant::now() < reg_deadline);
        tokio::time::sleep(Duration::from_millis(10)).await;
    }

    let state_for_rpc2 = Arc::clone(&state);
    let replace_start = std::time::Instant::now();
    let rpc_task2 = tokio::spawn(async move {
        state_for_rpc2
            .send_rpc("dsh", "inject_prompt", json!({}), Duration::from_secs(15))
            .await
    });
    let _ = tokio::time::timeout(Duration::from_secs(2), ws1_read.next())
        .await
        .expect("expected RpcRequest on conn 1");

    // Open replacement socket for `dsh` while conn 1 still has an unanswered RPC
    let (_ws2, _) = connect_async(format!("ws://{addr}/ws/adapter/dsh"))
        .await
        .unwrap();

    let rpc_res2 = rpc_task2.await.unwrap();
    let replace_elapsed = replace_start.elapsed();
    let err2 = rpc_res2.expect_err("RPC on replaced socket must fail fast");
    assert!(
        err2.to_string().contains("adapter disconnected"),
        "expected disconnect error on replacement, got: {err2}"
    );
    assert!(
        replace_elapsed < Duration::from_secs(1),
        "RPC replacement must fail fast (<1s), took {replace_elapsed:?}"
    );
    assert!(
        state.ws_bus.is_connected("dsh").await,
        "peer must stay connected on replacement socket"
    );
}

#[tokio::test]
async fn test_dsh_turn_completed_fallback_reply_persists_once_and_skips_when_already_sent() {
    let (addr, state, _dir) = start_test_hub().await;
    let http = reqwest::Client::new();

    let mut dsh = state.store.get_peer("dsh").unwrap().unwrap();
    dsh.permissions.debounce_ms = 20;
    state.store.upsert_peer(&dsh).unwrap();

    let (ws_tx, injected) = connect_mock_adapter(&format!("ws://{addr}/ws/adapter/dsh")).await;
    ws_tx
        .send(WsAdapterMessage::SessionsSnapshot {
            peer_id: "dsh".to_string(),
            sessions: vec![SessionRef {
                peer_id: "dsh".to_string(),
                session_id: "dsh-turn-1".to_string(),
                title: Some("DSH Turn Session".to_string()),
                workspace_path: Some("/work/flock".to_string()),
                run_state: RunState::Idle,
                updated_at: now_unix_secs(),
                summary: None,
            }],
        })
        .await
        .unwrap();
    tokio::time::sleep(Duration::from_millis(60)).await;

    // --- Scenario A: DSH does NOT call flock_send -> TurnCompleted persists fallback reply ---
    let send_a: SendMessageResponse = http
        .post(format!("http://{addr}/api/v1/messages"))
        .json(&SendMessageRequest {
            from_peer: Some("human".to_string()),
            from_session: None,
            room_id: Some("room-turn-fallback".to_string()),
            targets: vec![TargetRoute {
                peer_id: "dsh".to_string(),
                session_strategy: SessionStrategy::Existing {
                    session_id: "dsh-turn-1".to_string(),
                },
            }],
            content: "summarize status".to_string(),
            reply_to: None,
            room_title: None,
            attachments: None,
        })
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();

    let del_a = send_a.deliveries[0].id.clone();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
    while tokio::time::Instant::now() < deadline {
        if state.store.get_delivery(&del_a).unwrap().unwrap().status == DeliveryStatus::Delivered {
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    assert_eq!(injected.lock().unwrap().len(), 1);
    assert_eq!(
        state
            .store
            .get_session("dsh", "dsh-turn-1")
            .unwrap()
            .unwrap()
            .run_state,
        RunState::Busy,
        "DshRuntimeAdapter should optimistically mark session Busy after inject_prompt"
    );

    ws_tx
        .send(WsAdapterMessage::TurnCompleted {
            peer_id: "dsh".to_string(),
            session_id: "dsh-turn-1".to_string(),
            room_id: Some("room-turn-fallback".to_string()),
            content: "Fallback answer from DSH turn".to_string(),
        })
        .await
        .unwrap();

    let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
    loop {
        let msgs = state
            .store
            .list_room_messages("room-turn-fallback", 20)
            .unwrap();
        if msgs.len() == 2 {
            assert_eq!(msgs[1].from_peer, "dsh");
            assert_eq!(msgs[1].from_session.as_deref(), Some("dsh-turn-1"));
            assert_eq!(msgs[1].content, "Fallback answer from DSH turn");
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "expected TurnCompleted fallback reply to be persisted"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(
        state
            .store
            .get_session("dsh", "dsh-turn-1")
            .unwrap()
            .unwrap()
            .run_state,
        RunState::Idle
    );

    // --- Scenario B: DSH ALREADY called flock_send -> TurnCompleted must NOT duplicate ---
    let send_b: SendMessageResponse = http
        .post(format!("http://{addr}/api/v1/messages"))
        .json(&SendMessageRequest {
            from_peer: Some("human".to_string()),
            from_session: None,
            room_id: Some("room-turn-dedup".to_string()),
            targets: vec![TargetRoute {
                peer_id: "dsh".to_string(),
                session_strategy: SessionStrategy::Existing {
                    session_id: "dsh-turn-1".to_string(),
                },
            }],
            content: "reply via flock_send".to_string(),
            reply_to: None,
            room_title: None,
            attachments: None,
        })
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();

    let del_b = send_b.deliveries[0].id.clone();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
    while tokio::time::Instant::now() < deadline {
        if state.store.get_delivery(&del_b).unwrap().unwrap().status == DeliveryStatus::Delivered {
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    assert_eq!(injected.lock().unwrap().len(), 2);

    // DSH explicitly replies via flock_send (POST /api/v1/messages -> human)
    let explicit_reply_resp = http
        .post(format!("http://{addr}/api/v1/messages"))
        .json(&SendMessageRequest {
            from_peer: Some("dsh".to_string()),
            from_session: Some("dsh-turn-1".to_string()),
            room_id: Some("room-turn-dedup".to_string()),
            targets: vec![TargetRoute {
                peer_id: "human".to_string(),
                session_strategy: SessionStrategy::Auto,
            }],
            content: "Explicit flock_send reply".to_string(),
            reply_to: Some(send_b.message_id.clone()),
            room_title: None,
            attachments: None,
        })
        .send()
        .await
        .unwrap();
    assert!(explicit_reply_resp.status().is_success());

    // Now DSH emits TurnCompleted with non-empty content -> must NOT insert a duplicate message
    ws_tx
        .send(WsAdapterMessage::TurnCompleted {
            peer_id: "dsh".to_string(),
            session_id: "dsh-turn-1".to_string(),
            room_id: Some("room-turn-dedup".to_string()),
            content: "TurnCompleted trailing summary that must not duplicate".to_string(),
        })
        .await
        .unwrap();

    // Wait until session flips back to Idle, then verify room still has ONLY 2 messages
    let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
    while state
        .store
        .get_session("dsh", "dsh-turn-1")
        .unwrap()
        .unwrap()
        .run_state
        != RunState::Idle
    {
        assert!(tokio::time::Instant::now() < deadline);
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    tokio::time::sleep(Duration::from_millis(60)).await;

    let msgs_b = state
        .store
        .list_room_messages("room-turn-dedup", 20)
        .unwrap();
    assert_eq!(
        msgs_b.len(),
        2,
        "TurnCompleted must not duplicate reply when DSH already called flock_send"
    );
    assert_eq!(msgs_b[1].content, "Explicit flock_send reply");
}

#[tokio::test]
async fn test_dsh_work_record_and_session_enrichment_use_dsh_session_scanner() {
    use flock_sessiongraph::SessionGraphConfig;

    let dir = tempfile::tempdir().unwrap();
    let dsh_sessions_root = dir.path().join("dsh_sessions");
    let ws_dir = dsh_sessions_root.join("--Users-dev-flock--");
    // Colon-encoded session dir (`lark-link:dm:oc_42:0` -> `lark-link~003Adm~003Aoc_42~003A0`)
    // with legacy v0 `session.jsonl.zstd` log file!
    let encoded_sess_dir = ws_dir.join("lark-link~003Adm~003Aoc_42~003A0");
    std::fs::create_dir_all(&encoded_sess_dir).unwrap();

    let jsonl = [
        r#"{"type":"session","id":"lark-link:dm:oc_42:0","cwd":"/Users/dev/flock","createdAt":1770000000000}"#,
        r#"{"type":"turn/start","seq":1,"time":1770000000000,"data":{"turn":1}}"#,
        r#"{"type":"user/message","seq":2,"time":1770000001000,"data":{"turn":1,"source":{"kind":"user"},"content":[{"type":"text","text":"check dsh logs"}]}}"#,
        r#"{"type":"assistant/message","seq":3,"time":1770000002000,"data":{"turn":1,"message":{"content":[{"type":"reasoning","text":"Inspecting zstd session log"},{"type":"text","text":"DSH v0 log verified"}]}}}"#,
        r#"{"type":"tool/call","seq":4,"time":1770000003000,"data":{"turn":1,"callId":"call-1","name":"read_file","arguments":{"path":"Cargo.toml"}}}"#,
        r#"{"type":"tool/result","seq":5,"time":1770000004000,"data":{"turn":1,"message":{"toolCallId":"call-1","content":[{"type":"text","text":"ok"}]}}}"#,
    ]
    .join("\n");
    let compressed = zstd::stream::encode_all(jsonl.as_bytes(), 0).unwrap();
    std::fs::write(encoded_sess_dir.join("session.jsonl.zstd"), compressed).unwrap();

    let mut cfg = SessionGraphConfig::isolated(dir.path().join("sessiongraph.db"));
    cfg.dsh_sessions_root = Some(dsh_sessions_root);
    let sg = flock_hub::new_sessiongraph_engine(cfg);
    let report = sg
        .index(flock_sessiongraph::IndexRequest {
            force: true,
            ..Default::default()
        })
        .unwrap();
    assert_eq!(report.sessions, 1, "DshSessionScanner must index v0 + ~003A log");

    let store = FlockStore::open(dir.path()).unwrap();
    let state = HubState::with_sessiongraph(store, sg);
    // Verify all 4 DSH adapter pieces are registered on HubState & installer registry
    assert!(state.runtime_adapter(flock_core::HarnessKind::DshDesktop).is_some());
    assert!(state.asset_paths.provider_for("dsh").is_some());
    assert!(flock_hub::default_installer_registry()
        .get_by_id("dsh_desktop")
        .is_some());

    let addr = start_hub_with_state(Arc::clone(&state)).await;
    let http = reqwest::Client::new();

    // 1. /api/v1/peers/dsh/sessions enriches with SessionGraph (`source="dsh"`)
    let sessions_resp: Value = http
        .get(format!("http://{addr}/api/v1/peers/dsh/sessions"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let sessions = sessions_resp["sessions"].as_array().unwrap();
    assert!(
        sessions
            .iter()
            .any(|s| s["session_id"] == "lark-link:dm:oc_42:0"),
        "DSH sessions endpoint must include SessionGraph-enriched v0/~003A session, got: {sessions:?}"
    );

    // 2. Work-record endpoint reads the DSH v0 + ~003A zstd log via DshSessionScanner
    state.store.ensure_room(Some("room-dsh-wr"), None).unwrap();
    let msg = ChatMessage {
        id: "msg-dsh-wr-1".to_string(),
        room_id: "room-dsh-wr".to_string(),
        from_peer: "dsh".to_string(),
        from_session: Some("lark-link:dm:oc_42:0".to_string()),
        content: "DSH v0 log verified".to_string(),
        reply_to: None,
        hop_count: 1,
        attachments: Vec::new(),
        created_at: 1_770_000_005_000,
    };
    state.store.insert_message(&msg).unwrap();

    let wr: MessageWorkRecordResponse = http
        .get(format!(
            "http://{addr}/api/v1/rooms/room-dsh-wr/messages/msg-dsh-wr-1/work-record"
        ))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(wr.available, "work record should be available for DSH v0/~003A log: {wr:?}");
    assert_eq!(wr.source.as_deref(), Some("dsh"));
    assert_eq!(wr.session_id.as_deref(), Some("lark-link:dm:oc_42:0"));
    assert!(
        wr.steps.iter().any(|s| s.kind == WorkStepKind::Thinking),
        "expected Thinking step in DSH work record, got: {:?}",
        wr.steps
    );
    assert!(
        wr.steps.iter().any(|s| s.kind == WorkStepKind::ToolCall),
        "expected ToolCall step in DSH work record, got: {:?}",
        wr.steps
    );
}

#[tokio::test]
async fn test_ws_send_rpc_cancel_cleans_pending_rpcs_and_stale_socket_frames_are_ignored() {
    let (addr, state, _dir) = start_test_hub().await;

    // 1. Connect socket #1 for `dsh`.
    let (ws1, _) = connect_async(format!("ws://{addr}/ws/adapter/dsh"))
        .await
        .unwrap();
    let (mut ws1_write, mut ws1_read) = ws1.split();

    let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
    while !state.ws_bus.is_connected("dsh").await {
        assert!(tokio::time::Instant::now() < deadline);
        tokio::time::sleep(Duration::from_millis(10)).await;
    }

    let handle1 = state.ws_bus.get_handle("dsh").await.expect("handle1");

    // Start an RPC that will never get a reply, wait until the frame reaches ws1, then drop/abort the future.
    let state_rpc = Arc::clone(&state);
    let rpc_task = tokio::spawn(async move {
        state_rpc
            .send_rpc(
                "dsh",
                "inject_prompt",
                json!({ "session_id": "s-cancel", "text": "drop me" }),
                Duration::from_secs(30),
            )
            .await
    });

    let frame = tokio::time::timeout(Duration::from_secs(2), ws1_read.next())
        .await
        .expect("expected RpcRequest frame")
        .expect("stream open")
        .expect("ws ok");
    assert!(matches!(frame, WsMsg::Text(_)));
    assert_eq!(
        handle1.pending_rpcs.lock().unwrap().len(),
        1,
        "expected 1 in-flight pending RPC before cancellation"
    );

    rpc_task.abort();
    let _ = rpc_task.await;
    assert_eq!(
        handle1.pending_rpcs.lock().unwrap().len(),
        0,
        "dropping send_rpc future mid-await must immediately remove rpc_id from pending_rpcs"
    );

    // 2. Open replacement socket #2 for `dsh` and publish its canonical SessionsSnapshot.
    let (ws2, _) = connect_async(format!("ws://{addr}/ws/adapter/dsh"))
        .await
        .unwrap();
    let (mut ws2_write, _ws2_read) = ws2.split();

    let replace_deadline = tokio::time::Instant::now() + Duration::from_secs(2);
    while state
        .ws_bus
        .get_handle("dsh")
        .await
        .is_none_or(|h| h.conn_id == handle1.conn_id)
    {
        assert!(tokio::time::Instant::now() < replace_deadline);
        tokio::time::sleep(Duration::from_millis(10)).await;
    }

    let fresh_snap = WsAdapterMessage::SessionsSnapshot {
        peer_id: "dsh".to_string(),
        sessions: vec![SessionRef {
            peer_id: "dsh".to_string(),
            session_id: "fresh-sess-2".to_string(),
            title: Some("Fresh Socket 2".to_string()),
            workspace_path: Some("/work/fresh".to_string()),
            run_state: RunState::Idle,
            updated_at: now_unix_secs(),
            summary: None,
        }],
    };
    ws2_write
        .send(WsMsg::Text(
            serde_json::to_string(&fresh_snap).unwrap().into(),
        ))
        .await
        .unwrap();

    let snap_deadline = tokio::time::Instant::now() + Duration::from_secs(2);
    while state.store.get_session("dsh", "fresh-sess-2").unwrap().is_none() {
        assert!(tokio::time::Instant::now() < snap_deadline);
        tokio::time::sleep(Duration::from_millis(10)).await;
    }

    // Attempt to send a stale SessionsSnapshot over socket #1 (already replaced).
    let stale_snap = WsAdapterMessage::SessionsSnapshot {
        peer_id: "dsh".to_string(),
        sessions: vec![SessionRef {
            peer_id: "dsh".to_string(),
            session_id: "stale-sess-1".to_string(),
            title: Some("Stale Socket 1".to_string()),
            workspace_path: Some("/work/stale".to_string()),
            run_state: RunState::Idle,
            updated_at: now_unix_secs(),
            summary: None,
        }],
    };
    let _ = ws1_write
        .send(WsMsg::Text(
            serde_json::to_string(&stale_snap).unwrap().into(),
        ))
        .await;
    tokio::time::sleep(Duration::from_millis(80)).await;

    let stored = state.store.list_sessions(Some("dsh")).unwrap();
    assert_eq!(stored.len(), 1);
    assert_eq!(
        stored[0].session_id, "fresh-sess-2",
        "stale replaced socket SessionsSnapshot must be ignored"
    );
}
