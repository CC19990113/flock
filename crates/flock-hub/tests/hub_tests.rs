#[cfg(feature = "bundled-adapters")]
use axum::extract::State as AxumState;
use axum::{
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
    let app = build_router(Arc::clone(&state))
        .into_make_service_with_connect_info::<std::net::SocketAddr>();
    tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });

    (format!("127.0.0.1:{addr}", addr = addr.port()), state, dir)
}

fn register_test_session(state: &HubState, peer: &str, session: &str) {
    state
        .store
        .upsert_session(&SessionRef {
            peer_id: peer.into(),
            session_id: session.into(),
            title: None,
            workspace_path: None,
            run_state: RunState::Idle,
            updated_at: now_unix_secs(),
            summary: None,
            stalled: false,
            busy_since: None,
        })
        .unwrap();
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
            if let Ok(WsAdapterMessage::RpcRequest { id, method, params }) =
                serde_json::from_str::<WsAdapterMessage>(&txt)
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
                            result: Some(json!([])),
                            error: None,
                        })
                        .await;
                }
            }
        }
    });

    (out_tx, injected)
}

#[tokio::test]
async fn test_busy_aware_3_msgs_debounce_reset_and_distinct_turns() {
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
            
                stalled: false,
                busy_since: None,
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
                    model: None,
                    peer_id: "dsh".to_string(),
                    session_strategy: SessionStrategy::Existing {
                        session_id: "sess-1".to_string(),
                    
                        fallback_to_new: false,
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

    // Each independent request owns a turn and a result, even when all
    // three crossed the same debounce deadline on one DSH session.
    for (index, id) in delivery_ids.iter().enumerate() {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        loop {
            let d = state.store.get_delivery(id).unwrap().unwrap();
            if d.status == DeliveryStatus::Delivered {
                assert_eq!(d.attempts, 1, "a busy sibling must not spend this turn's attempts");
                let calls = injected.lock().unwrap();
                assert_eq!(calls.len(), index + 1, "only one turn may be active");
                let params = &calls[index].1;
                assert_eq!(params["session_id"], "sess-1");
                assert_eq!(params["message_id"], d.message_id);
                assert_eq!(params["channel_id"], "main");
                let prompt = params["text"].as_str().unwrap();
                assert!(prompt.contains(&format!("batch-part-{}", index + 1)));
                break;
            }
            assert!(tokio::time::Instant::now() < deadline, "delivery stalled: {d:?}");
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        ws_tx
            .send(WsAdapterMessage::TurnCompleted {
                peer_id: "dsh".into(),
                session_id: "sess-1".into(),
                room_id: room_id.clone(),
                content: format!("finished part {}", index + 1),
            })
            .await
            .unwrap();
    }
    let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
    loop {
        let history = state
            .store
            .list_room_messages(room_id.as_deref().unwrap(), 10)
            .unwrap();
        if history.len() == 6 {
            for (index, reply) in history[3..].iter().enumerate() {
                assert_eq!(reply.from_peer, "dsh");
                assert_eq!(reply.reply_to.as_ref(), Some(&history[index].id));
                assert_eq!(reply.content, format!("finished part {}", index + 1));
            }
            break;
        }
        assert!(tokio::time::Instant::now() < deadline, "missing replies: {history:?}");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(injected.lock().unwrap().len(), 3);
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
            
                stalled: false,
                busy_since: None,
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
                model: None,
                peer_id: "dsh".to_string(),
                session_strategy: SessionStrategy::Existing {
                    session_id: "sess-ks".to_string(),
                
                    fallback_to_new: false,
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
                model: None,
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

    state
        .store
        .add_room_members("hop-room", &["dsh".into()])
        .unwrap();
    // Hop 1: antigravity -> dsh (ok)
    let r1: SendMessageResponse = http
        .post(format!("http://{addr}/api/v1/messages"))
        .json(&SendMessageRequest {
            from_peer: Some("antigravity".to_string()),
            from_session: None,
            room_id: Some("hop-room".to_string()),
            targets: vec![TargetRoute {
                model: None,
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
                model: None,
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
                model: None,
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
                model: None,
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
                model: None,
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
                model: None,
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
                model: None,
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
                if !data.is_empty()
                    && let Ok(val) = serde_json::from_str::<Value>(data)
                {
                    return val;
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
#[cfg(feature = "bundled-adapters")]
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
                model: None,
                peer_id: "antigravity".to_string(),
                session_strategy: SessionStrategy::Existing {
                    session_id: "conv-agy-1".to_string(),
                
                    fallback_to_new: false,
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
    assert_eq!(
        wait_res["messages"][0]["content"],
        "[Flock room=agy-room channel_id=main label=\"Main\"]\nreply from dsh"
    );

    // Test CreateConversation (New strategy) omits "model"
    http.post(format!("http://{addr}/api/v1/messages"))
        .json(&SendMessageRequest {
            from_peer: Some("human".to_string()),
            from_session: None,
            room_id: Some("agy-room".to_string()),
            targets: vec![TargetRoute {
                model: None,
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
        
            stalled: false,
            busy_since: None,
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
        
            stalled: false,
            busy_since: None,
        })
        .unwrap();

    let (_ws_tx, _injected) = connect_mock_adapter(&format!("ws://{addr}/ws/adapter/dsh")).await;
    tokio::time::sleep(Duration::from_millis(50)).await;

    let http = reqwest::Client::new();

    #[cfg(feature = "bundled-adapters")]
    let wait_handle = {
        // Start the native listener on conv-origin before routing any reply.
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
        let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
        while !state.antigravity_adapter().inbox().has_waiter("conv-origin").await {
            assert!(tokio::time::Instant::now() < deadline, "missing native listener");
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        wait_handle
    };

    // conv-origin initiates message to dsh in room-affinity-1
    let init_resp: SendMessageResponse = http
        .post(format!("http://{addr}/api/v1/messages"))
        .json(&SendMessageRequest {
            from_peer: Some("antigravity".to_string()),
            from_session: Some("conv-origin".to_string()),
            room_id: Some("room-affinity-1".to_string()),
            targets: vec![TargetRoute {
                model: None,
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

    // A minimal Hub has no native Antigravity worker. Its room listener must
    // still receive the reply for conv-origin, with the same Auto affinity.
    #[cfg(not(feature = "bundled-adapters"))]
    let wait_handle = {
        let wait_http = http.clone();
        let wait_url = format!(
            "http://{addr}/api/v1/rooms/room-affinity-1/wait?session_id=conv-origin&after_message_id={}&timeout_secs=5",
            init_resp.message_id
        );
        let wait_handle = tokio::spawn(async move {
            wait_http
                .get(wait_url)
                .header("x-flock-peer", "antigravity")
                .send()
                .await
                .unwrap()
                .error_for_status()
                .unwrap()
                .json::<Value>()
                .await
                .unwrap()
        });
        let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
        while !state.hub_inbox().has_room_waiter("room-affinity-1") {
            assert!(tokio::time::Instant::now() < deadline, "missing room listener");
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        wait_handle
    };

    // DSH replies to antigravity using SessionStrategy::Auto (without specifying session_id)
    register_test_session(&state, "dsh", "dsh-sess-1");
    let reply_resp: SendMessageResponse = http
        .post(format!("http://{addr}/api/v1/messages"))
        .header("x-flock-peer", "dsh")
        .json(&SendMessageRequest {
            from_peer: Some("dsh".to_string()),
            from_session: Some("dsh-sess-1".to_string()),
            room_id: Some("room-affinity-1".to_string()),
            targets: vec![TargetRoute {
                model: None,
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
    #[cfg(feature = "bundled-adapters")]
    assert_eq!(
        wait_res["messages"][0]["content"],
        "[Flock room=room-affinity-1 channel_id=main label=\"Main\"]\npong back to origin"
    );
    #[cfg(not(feature = "bundled-adapters"))]
    assert_eq!(wait_res["messages"][0]["content"], "pong back to origin");
}

async fn start_hub_with_state(state: Arc<HubState>) -> String {
    spawn_queue_worker(Arc::clone(&state));
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let app = build_router(state)
        .into_make_service_with_connect_info::<std::net::SocketAddr>();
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
            
                stalled: false,
                busy_since: None,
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
        
            stalled: false,
            busy_since: None,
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
            
                stalled: false,
                busy_since: None,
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
                model: None,
                peer_id: "dsh".to_string(),
                session_strategy: SessionStrategy::Existing {
                    session_id: "sess-retry".to_string(),
                
                    fallback_to_new: false,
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
                model: None,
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
                model: None,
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
            && let Ok(ev) = serde_json::from_str::<WsUiEvent>(&txt)
        {
            match ev {
                WsUiEvent::RoomUpdated(r) if r.id == "room-search-1" => saw_updated = true,
                WsUiEvent::RoomDeleted(d) if d.id == "room-search-1" => saw_deleted = true,
                _ => {}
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
    let antigravity_root = dir.path().join("antigravity_brain");
    let logs_dir = antigravity_root
        .join("sg-test-1")
        .join(".system_generated")
        .join("logs");
    std::fs::create_dir_all(&logs_dir).unwrap();
    std::fs::write(
        logs_dir.join("transcript.jsonl"),
        [
            r#"{"step_index":0,"type":"USER_INPUT","created_at":"2026-12-03T12:00:00Z","content":"跨端 SessionGraph 检索测试"}"#,
            r#"{"step_index":1,"type":"PLANNER_RESPONSE","created_at":"2026-12-03T12:00:05Z","content":"已完成索引与搜索集成。"}"#,
        ]
        .join("\n"),
    )
    .unwrap();

    let mut cfg = SessionGraphConfig::isolated(dir.path().join("sessiongraph.db"));
    cfg.antigravity_root = Some(antigravity_root);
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
                    "source": "antigravity",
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
async fn test_sessiongraph_v5_three_tier_http_and_mcp_e2e() {
    use flock_sessiongraph::{SessionGraphConfig, SessionGraphEngine};

    let dir = tempfile::tempdir().unwrap();
    let antigravity_root = dir.path().join("antigravity_brain");
    let logs_dir = antigravity_root
        .join("sg-v5-e2e")
        .join(".system_generated")
        .join("logs");
    std::fs::create_dir_all(&logs_dir).unwrap();

    let padding_init = "init-log-line\n".repeat(25);
    let heavy_tool_err_output = format!(
        "running 12 tests in crates/flock-sessiongraph/src/query.rs\n\
         test query::hybrid_rrf_anchor ... FAILED\n\
         error: assertion failed at FULL_UNFOLDED_MARKER_98765\n\
         {}\n\
         process exited with code 1",
        "stack-trace-frame\n".repeat(20)
    );

    let lines = vec![
        json!({
            "step_index": 0,
            "type": "USER_INPUT",
            "created_at": "2026-12-10T10:00:00Z",
            "cwd": "/tmp/ws-v5",
            "title": "Hybrid Recall V5 E2E",
            "content": "Turn one initial setup question"
        })
        .to_string(),
        json!({
            "step_index": 1,
            "type": "PLANNER_RESPONSE",
            "created_at": "2026-12-10T10:00:05Z",
            "content": "Turn one initial setup answer"
        })
        .to_string(),
        json!({
            "step_index": 2,
            "type": "USER_INPUT",
            "created_at": "2026-12-10T10:01:00Z",
            "content": "Inspect crates/flock-hub/src/routes.rs before refactor"
        })
        .to_string(),
        json!({
            "step_index": 3,
            "type": "TOOL_RESULT",
            "created_at": "2026-12-10T10:01:05Z",
            "tool_name": "read_file",
            "status": "DONE",
            "output": format!("crates/flock-hub/src/routes.rs\n{padding_init}")
        })
        .to_string(),
        json!({
            "step_index": 4,
            "type": "USER_INPUT",
            "created_at": "2026-12-10T10:02:00Z",
            "content": "Investigate hybrid rrf recall anchor in crates/flock-sessiongraph/src/query.rs"
        })
        .to_string(),
        json!({
            "step_index": 5,
            "type": "PLANNER_RESPONSE",
            "created_at": "2026-12-10T10:02:05Z",
            "content": "Found hybrid rrf recall anchor ranking issue in crates/flock-sessiongraph/src/query.rs and running tests."
        })
        .to_string(),
        json!({
            "step_index": 6,
            "type": "TOOL_RESULT",
            "created_at": "2026-12-10T10:02:10Z",
            "tool_name": "cargo_test",
            "is_error": true,
            "output": heavy_tool_err_output
        })
        .to_string(),
        json!({
            "step_index": 7,
            "type": "USER_INPUT",
            "created_at": "2026-12-10T10:03:00Z",
            "content": "Turn four follow up after fixing RRF anchor"
        })
        .to_string(),
        json!({
            "step_index": 8,
            "type": "PLANNER_RESPONSE",
            "created_at": "2026-12-10T10:03:05Z",
            "content": "Turn four follow up completed cleanly"
        })
        .to_string(),
        json!({
            "step_index": 9,
            "type": "USER_INPUT",
            "created_at": "2026-12-10T10:04:00Z",
            "content": "Final verification turn five boundary sentinel"
        })
        .to_string(),
        json!({
            "step_index": 10,
            "type": "PLANNER_RESPONSE",
            "created_at": "2026-12-10T10:04:05Z",
            "content": "Turn five final summary done"
        })
        .to_string(),
    ];
    std::fs::write(logs_dir.join("transcript.jsonl"), lines.join("\n")).unwrap();

    let mut cfg = SessionGraphConfig::isolated(dir.path().join("sessiongraph.db"));
    cfg.antigravity_root = Some(antigravity_root);
    let engine = Arc::new(SessionGraphEngine::new(cfg));

    let store = FlockStore::open(dir.path()).unwrap();
    let state = HubState::with_sessiongraph(store, engine);
    let addr = start_hub_with_state(state).await;
    let http = reqwest::Client::new();

    // 1. index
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

    // 2. recall (L2 thin cards + budget metrics + anchors)
    let recall_res: Value = http
        .post(format!("http://{addr}/api/v1/sessiongraph/query"))
        .json(&json!({
            "operation": "recall",
            "query": "hybrid rrf recall anchor",
            "limit": 5
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(recall_res["operation"], "recall");
    assert!(recall_res["total"].as_u64().unwrap() >= 1);
    assert!(recall_res["totalChars"].as_u64().unwrap() > 0);
    assert!(recall_res["estimatedTokens"].as_u64().unwrap() > 0);

    let cards = recall_res["cards"].as_array().expect("cards array");
    assert!(!cards.is_empty(), "expected at least one recall card");
    let card = &cards[0];
    assert_eq!(card["sessionId"], "sg-v5-e2e");
    assert_eq!(card["source"], "antigravity");
    assert!(card["chunkIdx"].is_u64());
    let start_seq = card["startSeq"].as_i64().unwrap();
    let end_seq = card["endSeq"].as_i64().unwrap();
    assert!(start_seq <= end_seq, "expected valid card seq anchor");
    assert!(!card["digest"].as_str().unwrap().is_empty());
    assert!(card["files"].is_array());
    assert!(card["score"].as_f64().unwrap() > 0.0);
    assert!(card["matchSignals"].is_object());

    // search with mode="cards" delegates to recall
    let mode_cards_res: Value = http
        .post(format!("http://{addr}/api/v1/sessiongraph/query"))
        .json(&json!({
            "operation": "search",
            "mode": "cards",
            "query": "hybrid rrf recall anchor",
            "limit": 5
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(mode_cards_res["operation"], "recall");
    assert!(!mode_cards_res["cards"].as_array().unwrap().is_empty());

    // 3a. session with around_seq + window_turns=1 + fold_tools=true
    let anchor_seq = 5_i64.clamp(start_seq, end_seq);
    let session_folded: Value = http
        .post(format!("http://{addr}/api/v1/sessiongraph/query"))
        .json(&json!({
            "operation": "session",
            "session_id": "sg-v5-e2e",
            "around_seq": anchor_seq,
            "window_turns": 1,
            "fold_tools": true,
            "max_chars": 10000
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(session_folded["operation"], "session");
    assert_eq!(session_folded["window"]["aroundSeq"], anchor_seq);
    assert_eq!(session_folded["window"]["windowTurns"], 1);
    assert_eq!(session_folded["window"]["foldTools"], true);
    assert_eq!(session_folded["budgetChars"], 10000);

    let entries = session_folded["entries"].as_array().expect("entries array");
    assert!(!entries.is_empty());
    // Turn 5 sentinel should be outside window_turns=1 around turn 3
    let joined_texts: String = entries
        .iter()
        .filter_map(|e| e["text"].as_str())
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        !joined_texts.contains("Final verification turn five boundary sentinel"),
        "window_turns=1 around turn 3 must exclude turn 5"
    );

    let folded_entry = entries
        .iter()
        .find(|e| {
            e["folded"].as_bool() == Some(true)
                && e["toolSummary"]["toolName"].as_str() == Some("cargo_test")
        })
        .expect("expected folded cargo_test tool_result entry");
    let folded_event_seq = folded_entry["eventSeq"].as_i64().unwrap();
    assert!(folded_entry["originalChars"].as_u64().unwrap() > 240);
    assert_eq!(folded_entry["toolSummary"]["status"], "error");
    assert_eq!(folded_entry["toolSummary"]["exitCode"], 1);
    let folded_text = folded_entry["text"].as_str().unwrap();
    assert!(folded_text.starts_with("[folded "));
    assert!(folded_text.contains("operation=\"event\""));
    assert!(!folded_text.contains("FULL_UNFOLDED_MARKER_98765"));

    // 3b. session with tight max_chars triggers truncation & nextSeq pagination
    let session_capped: Value = http
        .post(format!("http://{addr}/api/v1/sessiongraph/query"))
        .json(&json!({
            "operation": "session",
            "session_id": "sg-v5-e2e",
            "fold_tools": false,
            "max_chars": 350
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(session_capped["budgetChars"], 350);
    assert!(session_capped["usedChars"].as_u64().unwrap() <= 350);
    assert_eq!(session_capped["truncated"], true);
    let next_seq = session_capped["nextSeq"]
        .as_i64()
        .expect("expected nextSeq when capped by max_chars");

    let session_page2: Value = http
        .post(format!("http://{addr}/api/v1/sessiongraph/query"))
        .json(&json!({
            "operation": "session",
            "session_id": "sg-v5-e2e",
            "start_seq": next_seq,
            "fold_tools": false,
            "max_chars": 5000
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let page2_entries = session_page2["entries"].as_array().unwrap();
    assert!(!page2_entries.is_empty());
    assert!(page2_entries[0]["seq"].as_i64().unwrap() >= next_seq);

    // 4. event (expand full raw payload)
    let event_res: Value = http
        .post(format!("http://{addr}/api/v1/sessiongraph/query"))
        .json(&json!({
            "operation": "event",
            "session_id": "sg-v5-e2e",
            "seq": folded_event_seq,
            "window_before": 1,
            "window_after": 1
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(event_res["operation"], "event");
    assert_eq!(event_res["event"]["seq"], folded_event_seq);
    assert!(
        serde_json::to_string(&event_res["event"])
            .unwrap()
            .contains("FULL_UNFOLDED_MARKER_98765"),
        "event op must return full unfolded raw tool output"
    );

    // 5. MCP flock_sessiongraph end-to-end (SessionGraphParams: recall -> session -> event)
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
                "clientInfo": { "name": "sg-v5-test", "version": "0.1.0" }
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

    let mcp_recall_resp = http
        .post(&mcp_url)
        .header("Content-Type", "application/json")
        .header("Accept", "application/json, text/event-stream")
        .header("Mcp-Session-Id", &mcp_sid)
        .json(&json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "tools/call",
            "params": {
                "name": "flock_sessiongraph",
                "arguments": {
                    "operation": "recall",
                    "query": "hybrid rrf recall anchor",
                    "limit": 3,
                    "offset": 0,
                    "node": "local"
                }
            }
        }))
        .send()
        .await
        .unwrap();
    let mcp_recall_body = parse_mcp_json_or_sse(mcp_recall_resp).await;
    let mcp_recall_json: Value = serde_json::from_str(
        mcp_recall_body["result"]["content"][0]["text"]
            .as_str()
            .unwrap(),
    )
    .unwrap();
    assert_eq!(mcp_recall_json["operation"], "recall");
    assert!(!mcp_recall_json["cards"].as_array().unwrap().is_empty());
    assert!(mcp_recall_json["totalChars"].as_u64().unwrap() > 0);
    assert!(mcp_recall_json["estimatedTokens"].as_u64().unwrap() > 0);

    let mcp_session_resp = http
        .post(&mcp_url)
        .header("Content-Type", "application/json")
        .header("Accept", "application/json, text/event-stream")
        .header("Mcp-Session-Id", &mcp_sid)
        .json(&json!({
            "jsonrpc": "2.0",
            "id": 3,
            "method": "tools/call",
            "params": {
                "name": "flock_sessiongraph",
                "arguments": {
                    "operation": "session",
                    "session_id": "sg-v5-e2e",
                    "around_seq": anchor_seq,
                    "window_turns": 1,
                    "fold_tools": true,
                    "max_chars": 5000,
                    "node": "local"
                }
            }
        }))
        .send()
        .await
        .unwrap();
    let mcp_session_body = parse_mcp_json_or_sse(mcp_session_resp).await;
    let mcp_session_json: Value = serde_json::from_str(
        mcp_session_body["result"]["content"][0]["text"]
            .as_str()
            .unwrap(),
    )
    .unwrap();
    assert_eq!(mcp_session_json["operation"], "session");
    assert_eq!(mcp_session_json["budgetChars"], 5000);
    assert_eq!(mcp_session_json["window"]["foldTools"], true);
    assert!(
        mcp_session_json["entries"]
            .as_array()
            .unwrap()
            .iter()
            .any(|e| e["folded"].as_bool() == Some(true))
    );

    let mcp_event_resp = http
        .post(&mcp_url)
        .header("Content-Type", "application/json")
        .header("Accept", "application/json, text/event-stream")
        .header("Mcp-Session-Id", &mcp_sid)
        .json(&json!({
            "jsonrpc": "2.0",
            "id": 4,
            "method": "tools/call",
            "params": {
                "name": "flock_sessiongraph",
                "arguments": {
                    "operation": "event",
                    "session_id": "sg-v5-e2e",
                    "seq": folded_event_seq,
                    "node": "local"
                }
            }
        }))
        .send()
        .await
        .unwrap();
    let mcp_event_body = parse_mcp_json_or_sse(mcp_event_resp).await;
    let mcp_event_json: Value = serde_json::from_str(
        mcp_event_body["result"]["content"][0]["text"]
            .as_str()
            .unwrap(),
    )
    .unwrap();
    assert_eq!(mcp_event_json["operation"], "event");
    assert!(
        serde_json::to_string(&mcp_event_json["event"])
            .unwrap()
            .contains("FULL_UNFOLDED_MARKER_98765")
    );
}

#[tokio::test]
async fn test_sessiongraph_federation_cards_tagging_and_fanout() {
    use flock_core::{FederationListenMode, UpdateFederationConfigRequest};
    use flock_sessiongraph::{SessionGraphConfig, SessionGraphEngine};

    async fn spawn_fed_sg_node(
        name: &str,
        session_id: &str,
        content: &str,
    ) -> (String, Arc<HubState>, tempfile::TempDir) {
        let dir = tempfile::tempdir().unwrap();
        let agy_root = dir.path().join("antigravity_brain");
        let logs = agy_root
            .join(session_id)
            .join(".system_generated")
            .join("logs");
        std::fs::create_dir_all(&logs).unwrap();
        std::fs::write(
            logs.join("transcript.jsonl"),
            [
                json!({
                    "step_index": 0,
                    "type": "USER_INPUT",
                    "created_at": "2026-12-10T11:00:00Z",
                    "content": content
                })
                .to_string(),
                json!({
                    "step_index": 1,
                    "type": "PLANNER_RESPONSE",
                    "created_at": "2026-12-10T11:00:05Z",
                    "content": format!("Completed federated card task: {content}")
                })
                .to_string(),
            ]
            .join("\n"),
        )
        .unwrap();

        let mut cfg = SessionGraphConfig::isolated(dir.path().join("sessiongraph.db"));
        cfg.antigravity_root = Some(agy_root);
        let sg = Arc::new(SessionGraphEngine::new(cfg));
        let store = FlockStore::open(dir.path()).unwrap();
        let state = HubState::with_sessiongraph(store, sg);
        state
            .federation
            .update_config(UpdateFederationConfigRequest {
                display_name: Some(name.to_string()),
                enabled: Some(true),
                listen_mode: Some(FederationListenMode::LoopbackOnly),
                ..Default::default()
            })
            .await
            .unwrap();

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let state_bg = Arc::clone(&state);
        tokio::spawn(async move {
            let _ = flock_hub::serve(listener, state_bg).await;
        });

        let http = reqwest::Client::new();
        let base_url = format!("http://127.0.0.1:{port}");
        let idx = http
            .post(format!("{base_url}/api/v1/sessiongraph/query"))
            .json(&json!({ "operation": "index", "force": true }))
            .send()
            .await
            .unwrap();
        assert!(idx.status().is_success());
        (base_url, state, dir)
    }

    let (mac_url, mac_state, _mac_dir) = spawn_fed_sg_node(
        "Mac Local",
        "mac-fed-card-1",
        "federated hybrid card query on mac node",
    )
    .await;
    let (win_url, win_state, _win_dir) = spawn_fed_sg_node(
        "Windows Node",
        "win-fed-card-1",
        "federated hybrid card query on windows node",
    )
    .await;

    let http = reqwest::Client::new();
    let mac_node_id = mac_state.federation.config_snapshot().await.node_id;
    let tok_res: Value = http
        .post(format!("{win_url}/api/v1/federation/tokens"))
        .json(&json!({
            "label": "mac-sg-cards",
            "remote_node_id": mac_node_id,
            "preset": "full"
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let win_token = tok_res["token"].as_str().unwrap().to_string();

    let added_hub: Value = http
        .post(format!("{mac_url}/api/v1/federation/hubs"))
        .json(&json!({
            "display_name": "Windows Node",
            "url": win_url,
            "auth_token": win_token,
            "peer_prefix": "win",
            "auto_sync_peers": false
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let win_hub_id = added_hub["id"].as_str().unwrap().to_string();

    // Wait until WS connection to Windows Node is active so node="all" fans out cleanly
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    loop {
        if let Ok(Some(hub)) = mac_state.store.get_remote_hub(&win_hub_id)
            && mac_state.federation.get_active_conn_for_hub(&hub).await.is_some()
        {
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "timed out waiting for federation link to become active"
        );
        tokio::time::sleep(Duration::from_millis(30)).await;
    }

    // 1. Specific remote target tags top-level and every item in `cards`
    let win_only: Value = http
        .post(format!("{mac_url}/api/v1/sessiongraph/query"))
        .json(&json!({
            "operation": "recall",
            "query": "federated hybrid card",
            "node": "win",
            "limit": 5
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(win_only["operation"], "recall");
    assert_eq!(win_only["nodeId"], win_hub_id);
    assert_eq!(win_only["nodeName"], "Windows Node");
    assert_eq!(win_only["peerPrefix"], "win");
    let win_cards = win_only["cards"].as_array().unwrap();
    assert_eq!(win_cards.len(), 1);
    assert_eq!(win_cards[0]["sessionId"], "win-fed-card-1");
    assert_eq!(win_cards[0]["nodeId"], win_hub_id);
    assert_eq!(win_cards[0]["nodeName"], "Windows Node");
    assert_eq!(win_cards[0]["peerPrefix"], "win");

    // 2. Fan-out across node="all" merges and tags local + remote cards
    let all_recall: Value = http
        .post(format!("{mac_url}/api/v1/sessiongraph/query"))
        .json(&json!({
            "operation": "recall",
            "query": "federated hybrid card",
            "node": "all",
            "limit": 10
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(all_recall["operation"], "recall");
    assert_eq!(all_recall["nodeId"], "local");
    assert_eq!(all_recall["peerPrefix"], "local");
    assert_eq!(all_recall["total"], 2);
    assert!(all_recall["totalChars"].as_u64().unwrap() > 0);
    assert!(all_recall["estimatedTokens"].as_u64().unwrap() > 0);

    let all_cards = all_recall["cards"].as_array().unwrap();
    assert_eq!(all_cards.len(), 2);
    assert!(all_cards.iter().any(|c| {
        c["sessionId"] == "mac-fed-card-1"
            && c["nodeId"] == "local"
            && c["nodeName"] == "Mac Local"
            && c["peerPrefix"] == "local"
    }));
    assert!(all_cards.iter().any(|c| {
        c["sessionId"] == "win-fed-card-1"
            && c["nodeId"] == win_hub_id
            && c["nodeName"] == "Windows Node"
            && c["peerPrefix"] == "win"
    }));
    drop(win_state);
}

#[tokio::test]
async fn test_sessiongraph_first_run_gate_discover_and_streaming_sync() {
    use flock_core::{SessionGraphSetupResponse, SessionGraphSourceDiscovery, WsUiEvent};
    use flock_sessiongraph::{SessionGraphConfig, SessionGraphEngine};

    let dir = tempfile::tempdir().unwrap();
    let antigravity_root = dir.path().join("antigravity_brain");
    let logs_dir = antigravity_root
        .join("sg-sync-1")
        .join(".system_generated")
        .join("logs");
    std::fs::create_dir_all(&logs_dir).unwrap();
    std::fs::write(
        logs_dir.join("transcript.jsonl"),
        [
            r#"{"step_index":0,"type":"USER_INPUT","created_at":"2026-12-03T12:00:00Z","content":"流式索引同步测试"}"#,
            r#"{"step_index":1,"type":"PLANNER_RESPONSE","created_at":"2026-12-03T12:00:05Z","content":"已完成首次向导同步。"}"#,
        ]
        .join("\n"),
    )
    .unwrap();

    let sg_db_path = dir.path().join("sessiongraph.db");
    let sg_cfg_path = dir.path().join("sessiongraph.json");
    let mut cfg = SessionGraphConfig::isolated(sg_db_path.clone());
    cfg.antigravity_root = Some(antigravity_root);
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

    // 3. GET /api/v1/sessiongraph/discover -> all 3 sources, antigravity available with 1 session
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
    assert_eq!(sources.len(), 3);
    let agy_info = sources.iter().find(|s| s.source == "antigravity").unwrap();
    assert!(agy_info.available);
    assert_eq!(agy_info.session_count, 1);
    assert!(agy_info.total_bytes > 0);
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
        .json(&json!({ "sources": ["antigravity"], "force": true, "save_setup": true }))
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
            && let Ok(WsUiEvent::SessionGraphProgress(prog)) =
                serde_json::from_str::<WsUiEvent>(&txt)
        {
            assert_eq!(prog.run_id, run_id);
            if prog.phase == "done" {
                saw_done = true;
                done_report = prog.report;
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
    assert_eq!(setup_after.enabled_sources, vec!["antigravity".to_string()]);
    assert!(!setup_after.syncing);
    assert_eq!(
        setup_after.progress.as_ref().map(|p| p.phase.as_str()),
        Some("done")
    );

    // Upgrade safety: legacy removed sources persisted in sessiongraph.json must be filtered out
    std::fs::write(
        &sg_cfg_path,
        serde_json::to_string_pretty(&json!({
            "initialized": true,
            "enabled_sources": ["claude", "codex", "antigravity", "opencode", "gemini"]
        }))
        .unwrap(),
    )
    .unwrap();
    let setup_upgraded: SessionGraphSetupResponse = http
        .get(format!("http://{addr}/api/v1/sessiongraph/setup"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(setup_upgraded.initialized);
    assert_eq!(
        setup_upgraded.enabled_sources,
        vec!["antigravity".to_string()]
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

#[tokio::test]
async fn test_schedule_background_index_debounces_and_respects_initialization() {
    let dir = tempfile::tempdir().unwrap();
    let store = FlockStore::open(dir.path()).unwrap();
    let sg_db_path = dir.path().join("sessiongraph.db");
    let sg_cfg_path = dir.path().join("sessiongraph.json");

    let mut cfg = flock_sessiongraph::SessionGraphConfig::isolated(sg_db_path.clone());
    cfg.flock_db_path = Some(dir.path().join("flock.db"));
    let engine = flock_hub::new_sessiongraph_engine(cfg);

    let state = HubState::with_options(
        store.clone(),
        None,
        Arc::clone(&engine),
        sg_cfg_path.clone(),
        Arc::new(flock_hub::LiveHarnessManager),
    );

    // 1. Uninitialized: schedule_background_index_with_delay must do nothing
    state.schedule_background_index_with_delay(Duration::from_millis(10));
    tokio::time::sleep(Duration::from_millis(80)).await;
    assert!(!sg_db_path.exists());

    // 2. Initialize config and create a room in flock.db
    std::fs::write(
        &sg_cfg_path,
        serde_json::to_string_pretty(&json!({
            "initialized": true,
            "enabled_sources": ["flock_rooms"],
            "updated_at": 1
        }))
        .unwrap(),
    )
    .unwrap();
    let room = store
        .ensure_room(Some("room-auto-idx"), Some("Auto Index Room"))
        .unwrap();
    store
        .insert_message(&flock_core::ChatMessage {
            id: "msg-auto-1".to_string(),
            room_id: room.id.clone(),
            from_peer: "human".to_string(),
            from_session: None,
            content: "hello".to_string(),
            reply_to: None,
            hop_count: 0,
            attachments: Vec::new(),
            created_at: 1000,
            token_usage: None,
        })
        .unwrap();

    // Multiple rapid calls coalesce into a single scheduled run
    state.schedule_background_index_with_delay(Duration::from_millis(30));
    state.schedule_background_index_with_delay(Duration::from_millis(30));

    let mut found = false;
    for _ in 0..40 {
        tokio::time::sleep(Duration::from_millis(40)).await;
        if sg_db_path.is_file()
            && let Ok(res) = engine.query(flock_sessiongraph::SessionGraphQuery {
                operation: Some("session".to_string()),
                session_id: Some("room-auto-idx".to_string()),
                ..Default::default()
            })
            && res["session"]["sessionId"] == "room-auto-idx"
        {
            found = true;
            break;
        }
    }
    assert!(found, "schedule_background_index must index new room automatically");
}

#[tokio::test]
async fn test_peer_can_reply_directly_to_human_in_room() {
    let dir = tempfile::tempdir().unwrap();
    let store = FlockStore::open(dir.path()).unwrap();
    let state = HubState::new(store);
    let addr = start_hub_with_state(Arc::clone(&state)).await;
    let http = reqwest::Client::new();

    let room = state.store.ensure_room(Some("room-human-reply"), None).unwrap();
    state
        .store
        .add_room_members(&room.id, &["antigravity".into()])
        .unwrap();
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
        token_usage: None,
    };
    state.store.insert_message(&human_msg).unwrap();

    // Peer replies directly to "human" -> stored in room and marked Delivered immediately
    register_test_session(&state, "antigravity", "conv-123");
    let reply_resp: SendMessageResponse = http
        .post(format!("http://{addr}/api/v1/messages"))
        .header("x-flock-peer", "antigravity")
        .json(&SendMessageRequest {
            from_peer: Some("antigravity".to_string()),
            from_session: Some("conv-123".to_string()),
            room_id: Some(room.id.clone()),
            targets: vec![TargetRoute {
                model: None,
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
                model: None,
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
                model: None,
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
                model: None,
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
    register_test_session(&state, "antigravity", "conv-1");
    let resp: SendMessageResponse = http
        .post(format!("http://{addr}/api/v1/messages"))
        .header("x-flock-peer", "antigravity")
        .json(&SendMessageRequest {
            from_peer: Some("antigravity".to_string()),
            from_session: Some("conv-1".to_string()),
            room_id: Some("room-ai-named".to_string()),
            room_title: Some("上海周末天气查询".to_string()),
            targets: vec![TargetRoute {
                model: None,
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
    state
        .store
        .add_room_members("room-placeholder-1", &["antigravity".into()])
        .unwrap();
    let _resp2: SendMessageResponse = http
        .post(format!("http://{addr}/api/v1/messages"))
        .header("x-flock-peer", "antigravity")
        .json(&SendMessageRequest {
            from_peer: Some("antigravity".to_string()),
            from_session: Some("conv-1".to_string()),
            room_id: Some("room-placeholder-1".to_string()),
            room_title: Some("排查构建失败".to_string()),
            targets: vec![TargetRoute {
                model: None,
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

    let ag_root = dir.path().join("antigravity_brain");
    let logs_dir = ag_root
        .join("agy-wr-1")
        .join(".system_generated")
        .join("logs");
    std::fs::create_dir_all(&logs_dir).unwrap();
    let ag_log = [
        r#"{"step_index":0,"type":"USER_INPUT","created_at":"2026-12-04T10:00:00Z","content":"Inspect routes.rs"}"#,
        r#"{"step_index":1,"type":"PLANNER_RESPONSE","created_at":"2026-12-04T10:00:01Z","thinking":"Checking routes.rs endpoints","tool_calls":[{"name":"Read","args":{"file_path":"routes.rs"}}],"content":""}"#,
        r#"{"step_index":2,"type":"PLANNER_RESPONSE","created_at":"2026-12-04T10:00:03Z","thinking":"Done checking routes","tool_calls":[],"content":"All routes are healthy."}"#,
    ]
    .join("\n");
    std::fs::write(logs_dir.join("transcript.jsonl"), ag_log).unwrap();

    let mut sg_cfg = flock_sessiongraph::SessionGraphConfig::isolated(dir.path().join("sg.db"));
    sg_cfg.antigravity_root = Some(ag_root);
    let sg = Arc::new(flock_sessiongraph::SessionGraphEngine::new(sg_cfg));

    let state = HubState::with_sessiongraph(store, sg);
    let room = state
        .store
        .ensure_room(Some("room-wr-1"), Some("Work Record Test"))
        .unwrap();
    let msg = ChatMessage {
        id: "msg-wr-1".to_string(),
        room_id: room.id.clone(),
        from_peer: "antigravity".to_string(),
        from_session: Some("agy-wr-1".to_string()),
        content: "All routes are healthy.".to_string(),
        reply_to: None,
        hop_count: 1,
        attachments: Vec::new(),
        created_at: 1_796_378_403_000, // 2026-12-04T10:00:03Z
        token_usage: None,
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
    assert_eq!(resp.source.as_deref(), Some("antigravity"));
    assert_eq!(resp.session_id.as_deref(), Some("agy-wr-1"));
    assert_eq!(resp.steps.len(), 3);
    assert_eq!(resp.steps[0].kind, WorkStepKind::Thinking);
    assert_eq!(
        resp.steps[0].text.as_deref(),
        Some("Checking routes.rs endpoints")
    );
    assert_eq!(resp.steps[1].kind, WorkStepKind::ToolCall);
    assert_eq!(resp.steps[1].tool_name.as_deref(), Some("Read"));
    assert_eq!(resp.steps[2].kind, WorkStepKind::Thinking);
    assert_eq!(resp.steps[2].text.as_deref(), Some("Done checking routes"));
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

    // Seed two custom Remote peers so we test 4-peer hop progression alongside antigravity & dsh
    for remote_id in ["remote-c", "remote-d"] {
        state
            .store
            .upsert_peer(&PeerProfile {
                id: remote_id.to_string(),
                display_name: remote_id.to_string(),
                aliases: Vec::new(),
                harness_kind: flock_core::HarnessKind::Remote,
                capabilities: vec!["coding".to_string()],
                description: format!("Custom remote peer {remote_id}"),
                endpoint: flock_core::PeerEndpoint::Remote {
                    url: format!("http://127.0.0.1:9999/{remote_id}"),
                    auth_ref: None,
                    remote_hub_id: None,
                    remote_peer_id: None,
                    remote_harness_kind: None,
                },
                permissions: flock_core::PeerPermissions::default(),
            })
            .unwrap();
    }

    // Confirm default max_autonomous_hops is 20
    assert_eq!(
        state.store.get_peer("antigravity").unwrap().unwrap().permissions.max_autonomous_hops,
        20
    );

    let send_msg = |from: &str, targets: Vec<&str>, content: &str, reply_to: Option<String>| {
        let http = http.clone();
        let addr = addr.clone();
        let from = from.to_string();
        let targets: Vec<TargetRoute> = targets
            .into_iter()
            .map(|p| TargetRoute {
                model: None,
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
    let r1_a = send_msg("antigravity", vec!["dsh", "remote-c", "remote-d"], "R1 fanout", None).await;
    assert_eq!(r1_a.status().as_u16(), 200);
    let r1_a_body: SendMessageResponse = r1_a.json().await.unwrap();
    assert_eq!(r1_a_body.deliveries.len(), 3);
    assert_eq!(state.store.get_message(&r1_a_body.message_id).unwrap().unwrap().hop_count, 1);

    let r1_b = send_msg("dsh", vec!["remote-c"], "R1 B->C", Some(r1_a_body.message_id.clone())).await;
    assert_eq!(r1_b.status().as_u16(), 200);
    let r1_b_id = r1_b.json::<SendMessageResponse>().await.unwrap().message_id;
    assert_eq!(state.store.get_message(&r1_b_id).unwrap().unwrap().hop_count, 2);

    let r1_c = send_msg("remote-c", vec!["dsh"], "R1 C->B", Some(r1_b_id)).await;
    assert_eq!(r1_c.status().as_u16(), 200);
    let r1_c_id = r1_c.json::<SendMessageResponse>().await.unwrap().message_id;
    assert_eq!(state.store.get_message(&r1_c_id).unwrap().unwrap().hop_count, 3);

    // D replies to A with reply_to=r1_a -> stays at parent+1 = 2 (fan-out branch does not compound B<->C)
    let r1_d = send_msg("remote-d", vec!["antigravity"], "R1 D->A", Some(r1_a_body.message_id)).await;
    assert_eq!(r1_d.status().as_u16(), 200);
    let r1_d_id = r1_d.json::<SendMessageResponse>().await.unwrap().message_id;
    assert_eq!(state.store.get_message(&r1_d_id).unwrap().unwrap().hop_count, 2);

    // Continue rapid multi-round exchanges without reply_to (within < 90s) past old limit 8 up to 20
    let peers = ["antigravity", "dsh", "remote-c", "remote-d"];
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
    let over = send_msg("dsh", vec!["remote-c"], "Hop 21 should fail", None).await;
    assert_eq!(over.status().as_u16(), 429);
}

#[tokio::test]
#[cfg(feature = "bundled-adapters")]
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
                model: None,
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
        if let Some(d) = state.store.get_delivery(&del_id).unwrap()
            && d.status == DeliveryStatus::Delivered
        {
            assert_eq!(d.target_session.as_deref(), Some("agy-cli-conv-1"));
            delivered = true;
            break;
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
                model: None,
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
                model: None,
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
        if let Some(d) = state.store.get_delivery(&del_id3).unwrap()
            && d.status == DeliveryStatus::Delivered
        {
            assert_eq!(d.target_session.as_deref(), Some("agy-cli-conv-1"));
            delivered3 = true;
            break;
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

    // Unauthorized peer (dsh) is denied via REST with X-Flock-Peer: dsh
    let denied = http
        .post(format!("{base}/api/v1/mcp/tools/call"))
        .header("X-Flock-Peer", "dsh")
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
            "enabled_peers": ["antigravity"]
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
#[cfg(feature = "bundled-adapters")]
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
    register_test_session(&state, "dsh", "dsh-sess-1");
    let send_resp: SendMessageResponse = http
        .post(format!("http://{addr}/api/v1/messages"))
        .header("x-flock-peer", "dsh")
        .json(&SendMessageRequest {
            from_peer: Some("dsh".to_string()),
            from_session: Some("dsh-sess-1".to_string()),
            room_id: Some("room-hook-1".to_string()),
            targets: vec![TargetRoute {
                model: None,
                peer_id: "antigravity".to_string(),
                session_strategy: SessionStrategy::Existing {
                    session_id: "conv-hook-e2e".to_string(),
                
                    fallback_to_new: false,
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
        .error_for_status()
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
#[cfg(feature = "bundled-adapters")]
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
    for src in ["dsh", "antigravity", "flock_rooms"] {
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
    register_test_session(&state, "dsh", "dsh-thread-9");
    let sent: SendMessageResponse = http
        .post(format!("http://{addr}/api/v1/messages"))
        .header("x-flock-peer", "dsh")
        .json(&SendMessageRequest {
            from_peer: Some("dsh".to_string()),
            from_session: Some("dsh-thread-9".to_string()),
            room_id: Some("room-mcp-wake".to_string()),
            targets: vec![TargetRoute {
                model: None,
                peer_id: "antigravity".to_string(),
                session_strategy: SessionStrategy::Existing {
                    session_id: "conv-mcp-wait-1".to_string(),
                
                    fallback_to_new: false,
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
    assert_eq!(msgs[0]["from_peer"], "dsh");
    assert_eq!(msgs[0]["from_session"], "dsh-thread-9");
    assert_eq!(
        msgs[0]["content"],
        "[Flock room=room-mcp-wake channel_id=main label=\"Main\"]\nWake up via MCP flock_wait_inbox!"
    );
}

#[tokio::test]
#[cfg(feature = "bundled-adapters")]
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
                model: None,
                peer_id: "antigravity".to_string(),
                session_strategy: SessionStrategy::Existing {
                    session_id: "conv-unlistened-1".to_string(),
                
                    fallback_to_new: false,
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
#[cfg(feature = "bundled-adapters")]
async fn test_stop_hook_bridge_skips_when_waiter_active_and_respects_permissions() {
    // Start router without background queue worker so we test the Stop hook bridge deterministically.
    let dir = tempfile::tempdir().unwrap();
    let store = FlockStore::open(dir.path()).unwrap();
    let state = HubState::new(store);
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = format!("127.0.0.1:{}", listener.local_addr().unwrap().port());
    let app = build_router(Arc::clone(&state))
        .into_make_service_with_connect_info::<std::net::SocketAddr>();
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
                from_peer: "dsh".to_string(),
                from_session: None,
                content: format!("payload-{msg_id}"),
                reply_to: None,
                hop_count: 0,
                attachments: Vec::new(),
                created_at: now,
                token_usage: None,
            })
            .unwrap();
        state
            .store
            .insert_delivery(&flock_core::DeliveryRecord {
                id: del_id.to_string(),
                message_id: msg_id.to_string(),
                room_id: room_id.to_string(),
                from_peer: "dsh".to_string(),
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
                lease_until: None,
            
                wait_reason: None,
                remote_delivery_id: None,
                remote_status: None,
                remote_wait_reason: None,
                model: None,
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
        
            fallback_to_new: false,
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
        
            fallback_to_new: false,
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

    // A transcript has a single reply owner. An invocation may take exactly
    // one request from the bound session, never a removed member's request.
    agy.permissions.allow_reuse_session = true;
    state.store.upsert_peer(&agy).unwrap();
    let sid = "conv-single-owner";
    for (room, msg, delivery) in [
        ("room-removed", "msg-removed", "del-removed"),
        ("room-hook", "msg-first", "del-first"),
        ("room-hook", "msg-second", "del-second"),
    ] {
        seed_pending(
            room,
            msg,
            delivery,
            Some(sid),
            SessionStrategy::Existing {
                session_id: sid.into(),
                fallback_to_new: false,
            },
        );
    }
    state.store.set_room_members("room-removed", &["dsh".into()]).unwrap();
    let pre_invocation = || {
        http.post(&hook_url).json(&json!({
            "event": "PreInvocation",
            "payload": {
                "hookEventName": "PreInvocation",
                "conversationId": sid,
                "invocationNum": 0
            }
        }))
    };
    state.store.set_room_paused("room-hook", true).unwrap();
    let paused: Value = pre_invocation().send().await.unwrap().json().await.unwrap();
    assert_eq!(paused, json!({}));
    state.store.set_room_paused("room-hook", false).unwrap();
    let pre: Value = pre_invocation().send().await.unwrap().json().await.unwrap();
    let prompt = pre["injectSteps"][0]["systemMessage"]["systemMessage"].as_str().unwrap();
    assert_ne!(prompt.contains("payload-msg-first"), prompt.contains("payload-msg-second"));
    let (taken, pending) = if prompt.contains("payload-msg-first") {
        ("del-first", "del-second")
    } else {
        ("del-second", "del-first")
    };
    let receipt = state.store.get_delivery(taken).unwrap().unwrap();
    assert_eq!((receipt.status, receipt.attempts), (DeliveryStatus::Delivered, 1));
    let other = state.store.get_delivery(pending).unwrap().unwrap();
    assert!(other.status.is_pending());
    assert_eq!(other.attempts, 0);
    assert!(other.delivered_at.is_none());
    let next: Value = http.post(&hook_url).json(&json!({
        "event": "Stop",
        "payload": {"hookEventName": "Stop", "conversationId": sid, "continuationActive": false}
    })).send().await.unwrap().json().await.unwrap();
    assert_eq!(next["decision"], "continue");
    assert!(next.to_string().contains(&format!("payload-{}", other.message_id)));
    let second = state.store.get_delivery(pending).unwrap().unwrap();
    assert_eq!((second.status, second.attempts), (DeliveryStatus::Delivered, 1));
    assert_eq!(state.store.get_delivery(taken).unwrap().unwrap(), receipt);
    let foreign = state.store.get_delivery("del-removed").unwrap().unwrap();
    assert_eq!(foreign.attempts, 0);
    assert!(foreign.delivered_at.is_none());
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
            
                stalled: false,
                busy_since: None,
            }],
        })
        .await
        .unwrap();

    // Wait briefly for WS frames to be processed
    let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
    loop {
        if let Ok(Some(s)) = state.store.get_session("dsh", "dsh-ms-1")
            && s.updated_at == expected_secs
        {
            break;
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
                
                    stalled: false,
                    busy_since: None,
                },
                SessionRef {
                    peer_id: "dsh".to_string(),
                    session_id: "dsh-ws-b".to_string(),
                    title: Some("Repo B".to_string()),
                    workspace_path: Some("/work/repo-b".to_string()),
                    run_state: RunState::Idle,
                    updated_at: now,
                    summary: None,
                
                    stalled: false,
                    busy_since: None,
                },
            ],
        })
        .await
        .unwrap();
    tokio::time::sleep(Duration::from_millis(60)).await;

    // Seed caller sessions in store for antigravity (one in repo-a, one in repo-c)
    state
        .store
        .upsert_session(&SessionRef {
            peer_id: "antigravity".to_string(),
            session_id: "agy-a".to_string(),
            title: Some("Antigravity Repo A".to_string()),
            workspace_path: Some("/work/repo-a".to_string()),
            run_state: RunState::Idle,
            updated_at: now,
            summary: None,
        
            stalled: false,
            busy_since: None,
        })
        .unwrap();
    state
        .store
        .upsert_session(&SessionRef {
            peer_id: "antigravity".to_string(),
            session_id: "agy-c".to_string(),
            title: Some("Antigravity Repo C".to_string()),
            workspace_path: Some("/work/repo-c".to_string()),
            run_state: RunState::Idle,
            updated_at: now,
            summary: None,
        
            stalled: false,
            busy_since: None,
        })
        .unwrap();

    // Case 1: agy-a (/work/repo-a) -> dsh Auto must pick same-workspace `dsh-ws-a` (not newer `dsh-ws-b`)
    let resp1: SendMessageResponse = http
        .post(format!("http://{addr}/api/v1/messages"))
        .json(&SendMessageRequest {
            from_peer: Some("antigravity".to_string()),
            from_session: Some("agy-a".to_string()),
            room_id: Some("room-dsh-ws-match".to_string()),
            targets: vec![TargetRoute {
                model: None,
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

    // Case 2: agy-c (/work/repo-c, unmatched) -> dsh Auto must call create_session with caller_workspace cwd
    let resp2: SendMessageResponse = http
        .post(format!("http://{addr}/api/v1/messages"))
        .json(&SendMessageRequest {
            from_peer: Some("antigravity".to_string()),
            from_session: Some("agy-c".to_string()),
            room_id: Some("room-dsh-ws-new".to_string()),
            targets: vec![TargetRoute {
                model: None,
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
            
                stalled: false,
                busy_since: None,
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
                model: None,
                peer_id: "dsh".to_string(),
                session_strategy: SessionStrategy::Existing {
                    session_id: "dsh-turn-1".to_string(),
                
                    fallback_to_new: false,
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
                model: None,
                peer_id: "dsh".to_string(),
                session_strategy: SessionStrategy::Existing {
                    session_id: "dsh-turn-1".to_string(),
                
                    fallback_to_new: false,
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
                model: None,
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

    // The same parent, sender session, return route and final text identify a duplicate.
    ws_tx
        .send(WsAdapterMessage::TurnCompleted {
            peer_id: "dsh".to_string(),
            session_id: "dsh-turn-1".to_string(),
            room_id: Some("room-turn-dedup".to_string()),
            content: "Explicit flock_send reply".to_string(),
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
#[cfg(feature = "bundled-adapters")]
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
        token_usage: None,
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
        
            stalled: false,
            busy_since: None,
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
        
            stalled: false,
            busy_since: None,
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

#[tokio::test]
async fn test_mcp_list_tools_auto_warms_all_uncached_servers_without_filter() {
    use flock_assets::{upsert_managed_mcp, ManagedMcpServer, McpTransport};
    use std::collections::{BTreeMap, BTreeSet};

    async fn mock_mcp_endpoint(Json(req): Json<Value>) -> Json<Value> {
        let id = req.get("id").cloned().unwrap_or(json!(null));
        let method = req.get("method").and_then(Value::as_str).unwrap_or("");
        match method {
            "initialize" => Json(json!({
                "jsonrpc": "2.0",
                "id": id,
                "result": {
                    "protocolVersion": "2024-11-05",
                    "capabilities": { "tools": {} },
                    "serverInfo": { "name": "mock-mcp", "version": "0.1.0" }
                }
            })),
            "tools/list" => Json(json!({
                "jsonrpc": "2.0",
                "id": id,
                "result": {
                    "tools": [
                        {
                            "name": "ping_tool",
                            "description": "Returns pong",
                            "inputSchema": { "type": "object" }
                        }
                    ]
                }
            })),
            _ => Json(json!({ "jsonrpc": "2.0", "id": id, "result": {} })),
        }
    }

    let listener1 = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port1 = listener1.local_addr().unwrap().port();
    tokio::spawn(async move {
        let app = Router::new().route("/mcp", post(mock_mcp_endpoint));
        axum::serve(listener1, app).await.unwrap();
    });

    let listener2 = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port2 = listener2.local_addr().unwrap().port();
    tokio::spawn(async move {
        let app = Router::new().route("/mcp", post(mock_mcp_endpoint));
        axum::serve(listener2, app).await.unwrap();
    });

    let (_addr, state, _dir) = start_test_hub().await;
    let enabled: BTreeSet<String> = ["antigravity", "dsh"].into_iter().map(str::to_string).collect();
    for (srv_id, port) in [("mock_one", port1), ("mock_two", port2)] {
        upsert_managed_mcp(
            &state.asset_paths,
            ManagedMcpServer {
                id: srv_id.to_string(),
                scope: Default::default(),
                description: None,
                transport: McpTransport::Http {
                    url: format!("http://127.0.0.1:{port}/mcp"),
                    headers: BTreeMap::new(),
                },
                enabled_peers: enabled.clone(),
                keep_alive: false,
                idle_timeout_secs: 600,
                call_timeout_secs: 15,
                created_at: 0,
                updated_at: 0,
            },
        )
        .unwrap();
    }

    // Call unfiltered list_tools_for_peer(Some("antigravity"), None, None) — BOTH servers must auto-warm!
    let res = state
        .mcp_hub
        .list_tools_for_peer(Some("antigravity"), None, None)
        .await
        .unwrap();
    let servers = res["servers"].as_array().unwrap();
    assert_eq!(servers.len(), 2);
    assert!(servers.iter().all(|s| s["cached"] == json!(true) && s["tool_count"] == json!(1)));

    let tools = res["tools"].as_array().unwrap();
    let tool_servers: Vec<&str> = tools
        .iter()
        .filter_map(|t| t["server"].as_str())
        .collect();
    assert!(tool_servers.contains(&"mock_one"));
    assert!(tool_servers.contains(&"mock_two"));
}

#[tokio::test]
#[cfg(feature = "bundled-adapters")]
async fn hub_wires_chatgpt_across_installer_sessiongraph_assets_and_runtime() {
    let store = FlockStore::open_in_memory().unwrap();
    let state = HubState::new(store);

    // 1. Default peer seeded
    let chatgpt_peer = state.store.get_peer("chatgpt").unwrap().unwrap();
    assert_eq!(chatgpt_peer.display_name, "ChatGPT");
    assert_eq!(chatgpt_peer.harness_kind, flock_core::HarnessKind::ChatGpt);
    assert_eq!(
        chatgpt_peer.permissions.dispatch_preference,
        flock_core::DispatchPreference::AppFirst
    );

    // 2. Runtime adapter registered
    let adapter = state.runtime_adapter(flock_core::HarnessKind::ChatGpt).unwrap();
    assert_eq!(adapter.kind(), flock_core::HarnessKind::ChatGpt);
    assert!(adapter.capabilities().supports_cli);
    assert!(adapter.capabilities().supports_gui);
    assert!(adapter.capabilities().supports_live_stream);

    // 3. Installer adapter registered
    let installer_reg = flock_hub::default_installer_registry();
    let chatgpt_installer = installer_reg.get_by_id("chatgpt").unwrap();
    assert_eq!(
        chatgpt_installer.descriptor().target,
        flock_core::HarnessTarget::ChatGpt
    );

    // 4. SessionGraph scanner registered
    let scanner_ids: Vec<&str> = state
        .sessiongraph
        .scanners()
        .iter()
        .map(|s| s.source_id())
        .collect();
    assert!(
        scanner_ids.contains(&"chatgpt"),
        "scanners={scanner_ids:?}"
    );
    assert_eq!(
        flock_hub::sessiongraph_source_for_harness(flock_core::HarnessKind::ChatGpt),
        Some("chatgpt")
    );

    // 5. Asset provider registered
    assert!(state.asset_paths.provider_for("chatgpt").is_some());
    assert!(state.asset_paths.canonical_skill_dir("chatgpt").is_some());
}

#[tokio::test]
#[cfg(feature = "bundled-adapters")]
async fn hub_wires_claude_across_installer_sessiongraph_assets_and_runtime() {
    let store = FlockStore::open_in_memory().unwrap();
    let state = HubState::new(store);

    // 1. Default peer seeded
    let claude_peer = state.store.get_peer("claude").unwrap().unwrap();
    assert_eq!(claude_peer.display_name, "Claude");
    assert_eq!(claude_peer.harness_kind, flock_core::HarnessKind::Claude);
    assert_eq!(
        claude_peer.permissions.dispatch_preference,
        flock_core::DispatchPreference::AppFirst
    );

    // 2. Runtime adapter registered
    let adapter = state.runtime_adapter(flock_core::HarnessKind::Claude).unwrap();
    assert_eq!(adapter.kind(), flock_core::HarnessKind::Claude);
    assert!(adapter.capabilities().supports_cli);
    assert!(adapter.capabilities().supports_gui);
    assert!(adapter.capabilities().supports_live_stream);

    // 3. Installer adapter registered (replaces ExternalAdapter placeholder in HARNESS_REGISTRY)
    let installer_reg = flock_hub::default_installer_registry();
    let claude_installer = installer_reg.get_by_id("claude").unwrap();
    assert_eq!(
        claude_installer.descriptor().target,
        flock_core::HarnessTarget::Claude
    );
    assert!(!claude_installer.is_external_placeholder());

    // 4. SessionGraph scanner registered
    let scanner_ids: Vec<&str> = state
        .sessiongraph
        .scanners()
        .iter()
        .map(|s| s.source_id())
        .collect();
    assert!(
        scanner_ids.contains(&"claude"),
        "scanners={scanner_ids:?}"
    );
    assert_eq!(
        flock_hub::sessiongraph_source_for_harness(flock_core::HarnessKind::Claude),
        Some("claude")
    );

    // 5. Asset provider registered
    assert!(state.asset_paths.provider_for("claude").is_some());
    assert!(state.asset_paths.canonical_skill_dir("claude").is_some());
}

#[tokio::test]
#[cfg(feature = "bundled-adapters")]
async fn test_claude_work_record_and_session_enrichment_use_claude_session_scanner() {
    use flock_sessiongraph::SessionGraphConfig;

    let dir = tempfile::tempdir().unwrap();
    let sg_db_path = dir.path().join("sessiongraph.db");
    let projects_dir = dir
        .path()
        .join(".claude")
        .join("projects")
        .join("-Users-dev-flock");
    std::fs::create_dir_all(&projects_dir).unwrap();

    let jsonl = [
        r#"{"type":"user","uuid":"u1","sessionId":"claude-sess-1","cwd":"/Users/dev/flock","timestamp":"2026-12-09T10:00:00Z","message":{"role":"user","content":"check claude session logs"}}"#,
        r#"{"type":"assistant","uuid":"a1","sessionId":"claude-sess-1","cwd":"/Users/dev/flock","timestamp":"2026-12-09T10:00:02Z","message":{"role":"assistant","content":[{"type":"thinking","thinking":"Inspecting Claude JSONL"},{"type":"tool_use","id":"toolu_1","name":"Read","input":{"file_path":"Cargo.toml"}}]}}"#,
        r#"{"type":"user","uuid":"u2","sessionId":"claude-sess-1","cwd":"/Users/dev/flock","timestamp":"2026-12-09T10:00:03Z","message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"toolu_1","content":"ok","is_error":false}]}}"#,
        r#"{"type":"assistant","uuid":"a2","sessionId":"claude-sess-1","cwd":"/Users/dev/flock","timestamp":"2026-12-09T10:00:05Z","message":{"role":"assistant","content":[{"type":"text","text":"Claude log verified"}]}}"#,
    ]
    .join("\n");
    std::fs::write(projects_dir.join("claude-sess-1.jsonl"), jsonl).unwrap();

    let sg = flock_hub::new_sessiongraph_engine(SessionGraphConfig::isolated(sg_db_path));
    let report = sg
        .index(flock_sessiongraph::IndexRequest {
            force: true,
            sources: Some(vec!["claude".to_string()]),
            ..Default::default()
        })
        .unwrap();
    assert_eq!(report.sessions, 1, "ClaudeSessionScanner must index Claude JSONL log");

    let store = FlockStore::open(dir.path()).unwrap();
    let state = HubState::with_sessiongraph(store, sg);
    let addr = start_hub_with_state(Arc::clone(&state)).await;
    let http = reqwest::Client::new();

    // 1. /api/v1/peers/claude/sessions enriches with SessionGraph (`source="claude"`)
    let sessions_resp: Value = http
        .get(format!("http://{addr}/api/v1/peers/claude/sessions"))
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
            .any(|s| s["session_id"] == "claude-sess-1"),
        "Claude sessions endpoint must include SessionGraph-enriched session, got: {sessions:?}"
    );

    // 2. Work-record endpoint reads the Claude JSONL log via ClaudeSessionScanner
    state.store.ensure_room(Some("room-claude-wr"), None).unwrap();
    let msg = ChatMessage {
        id: "msg-claude-wr-1".to_string(),
        room_id: "room-claude-wr".to_string(),
        from_peer: "claude".to_string(),
        from_session: Some("claude-sess-1".to_string()),
        content: "Claude log verified".to_string(),
        reply_to: None,
        hop_count: 1,
        attachments: Vec::new(),
        created_at: 1_796_810_405_000, // 2026-12-09T10:00:05Z
        token_usage: None,
    };
    state.store.insert_message(&msg).unwrap();

    let wr: MessageWorkRecordResponse = http
        .get(format!(
            "http://{addr}/api/v1/rooms/room-claude-wr/messages/msg-claude-wr-1/work-record"
        ))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(wr.available, "work record should be available for Claude JSONL log: {wr:?}");
    assert_eq!(wr.source.as_deref(), Some("claude"));
    assert_eq!(wr.session_id.as_deref(), Some("claude-sess-1"));
    assert!(
        wr.steps.iter().any(|s| s.kind == WorkStepKind::Thinking),
        "expected Thinking step in Claude work record, got: {:?}",
        wr.steps
    );
    assert!(
        wr.steps.iter().any(|s| s.kind == WorkStepKind::ToolCall),
        "expected ToolCall step in Claude work record, got: {:?}",
        wr.steps
    );
}

#[tokio::test]
#[cfg(feature = "bundled-adapters")]
async fn hub_wires_grok_across_installer_sessiongraph_assets_and_runtime() {
    let store = FlockStore::open_in_memory().unwrap();
    let state = HubState::new(store);

    // 1. Default peer seeded
    let grok_peer = state.store.get_peer("grok").unwrap().unwrap();
    assert_eq!(grok_peer.display_name, "Grok Build");
    assert_eq!(grok_peer.harness_kind, flock_core::HarnessKind::Grok);
    assert_eq!(
        grok_peer.permissions.dispatch_preference,
        flock_core::DispatchPreference::AppFirst
    );

    // 2. Runtime adapter registered
    let adapter = state.runtime_adapter(flock_core::HarnessKind::Grok).unwrap();
    assert_eq!(adapter.kind(), flock_core::HarnessKind::Grok);
    assert!(adapter.capabilities().supports_cli);
    assert!(adapter.capabilities().supports_gui);
    assert!(adapter.capabilities().supports_live_stream);
    assert_eq!(
        flock_core::HarnessRuntimeAdapter::kind(state.grok_adapter().as_ref()),
        flock_core::HarnessKind::Grok
    );

    // 3. Installer adapter registered (replaces ExternalAdapter placeholder in HARNESS_REGISTRY)
    let installer_reg = flock_hub::default_installer_registry();
    let grok_installer = installer_reg.get_by_id("grok").unwrap();
    assert_eq!(
        grok_installer.descriptor().target,
        flock_core::HarnessTarget::Grok
    );
    assert!(!grok_installer.is_external_placeholder());

    // 4. SessionGraph scanner registered
    let scanner_ids: Vec<&str> = state
        .sessiongraph
        .scanners()
        .iter()
        .map(|s| s.source_id())
        .collect();
    assert!(scanner_ids.contains(&"grok"), "scanners={scanner_ids:?}");
    assert_eq!(
        flock_hub::sessiongraph_source_for_harness(flock_core::HarnessKind::Grok),
        Some("grok")
    );

    // 5. Asset provider registered and suppresses external:cursor probes
    assert!(state.asset_paths.provider_for("grok").is_some());
    assert!(state.asset_paths.canonical_skill_dir("grok").is_some());

    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().join("home");
    let cursor_dir = home.join(".cursor");
    let skill_dir = cursor_dir.join("skills").join("cursor-only-skill");
    std::fs::create_dir_all(&skill_dir).unwrap();
    std::fs::write(
        cursor_dir.join("mcp.json"),
        r#"{"mcpServers":{"demo":{"command":"npx","args":["demo-mcp"]}}}"#,
    )
    .unwrap();
    std::fs::write(skill_dir.join("SKILL.md"), "# Demo\n").unwrap();

    let raw_assets = flock_assets::AssetPaths::for_sandbox(
        home.clone(),
        home.join(".config").join("flock"),
        home.join(".dsh"),
        home.join(".gemini"),
        dir.path().join("repo"),
    );
    let external_before = flock_assets::list_external_sources(&raw_assets).unwrap();
    assert!(
        external_before
            .iter()
            .any(|s| s.id == "external:cursor" && s.kind == "mcp"),
        "expected external:cursor MCP probe when no grok provider is registered: {external_before:?}"
    );
    assert!(
        external_before
            .iter()
            .any(|s| s.id == "external:cursor" && s.kind == "skill"),
        "expected external:cursor skill probe when no grok provider is registered: {external_before:?}"
    );

    let hub_with_assets = HubState::with_all_options_and_assets(
        FlockStore::open_in_memory().unwrap(),
        None,
        flock_hub::new_sessiongraph_engine(flock_sessiongraph::SessionGraphConfig::isolated(
            dir.path().join("sg.db"),
        )),
        dir.path().join("sg.json"),
        Arc::new(flock_hub::LiveHarnessManager),
        raw_assets,
    );
    assert!(hub_with_assets.asset_paths.provider_for("grok").is_some());
    assert!(
        !hub_with_assets
            .asset_paths
            .mcp_scan_targets()
            .iter()
            .any(|t| t.harness == "external:cursor")
    );
    assert!(
        !hub_with_assets
            .asset_paths
            .skill_scan_targets()
            .iter()
            .any(|t| t.harness == "external:cursor")
    );
    let external_after =
        flock_assets::list_external_sources(&hub_with_assets.asset_paths).unwrap();
    assert!(
        !external_after.iter().any(|s| s.id == "external:cursor"),
        "GrokAssetProvider registered on HubState must suppress external:cursor: {external_after:?}"
    );
}

#[tokio::test]
#[cfg(feature = "bundled-adapters")]
async fn test_grok_work_record_and_session_enrichment_use_grok_session_scanner() {
    use flock_sessiongraph::SessionGraphConfig;

    let dir = tempfile::tempdir().unwrap();
    let sg_db_path = dir.path().join("sessiongraph.db");
    let proj_dir = dir
        .path()
        .join(".cursor")
        .join("projects")
        .join("Users-dev-flock");
    let tx_dir = proj_dir.join("agent-transcripts").join("grok-sess-1");
    std::fs::create_dir_all(&tx_dir).unwrap();
    std::fs::write(
        proj_dir.join("repo.json"),
        r#"{"id":"r1","cwd":"/Users/dev/flock"}"#,
    )
    .unwrap();

    let jsonl = [
        r#"{"role":"user","session_id":"grok-sess-1","timestamp":"2026-12-09T10:00:00Z","message":{"content":[{"type":"text","text":"check grok session logs"}]}}"#,
        r#"{"role":"assistant","session_id":"grok-sess-1","timestamp":"2026-12-09T10:00:02Z","message":{"content":[{"type":"thinking","thinking":"Inspecting Grok JSONL"},{"type":"tool_use","id":"call_1","name":"Read","input":{"file_path":"Cargo.toml"}},{"type":"text","text":"Grok log verified"}]}}"#,
        r#"{"role":"user","session_id":"grok-sess-1","timestamp":"2026-12-09T10:00:03Z","message":{"content":[{"type":"tool_result","tool_use_id":"call_1","content":"ok"}]}}"#,
        r#"{"type":"turn_ended","status":"success"}"#,
    ]
    .join("\n");
    std::fs::write(tx_dir.join("grok-sess-1.jsonl"), jsonl).unwrap();

    let sg = flock_hub::new_sessiongraph_engine(SessionGraphConfig::isolated(sg_db_path));
    let report = sg
        .index(flock_sessiongraph::IndexRequest {
            force: true,
            sources: Some(vec!["grok".to_string()]),
            ..Default::default()
        })
        .unwrap();
    assert_eq!(report.sessions, 1, "GrokSessionScanner must index Grok JSONL log");

    let store = FlockStore::open(dir.path()).unwrap();
    let state = HubState::with_sessiongraph(store, sg);
    let addr = start_hub_with_state(Arc::clone(&state)).await;
    let http = reqwest::Client::new();

    // 1. /api/v1/peers/grok/sessions enriches with SessionGraph (`source="grok"`)
    let sessions_resp: Value = http
        .get(format!("http://{addr}/api/v1/peers/grok/sessions"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let sessions = sessions_resp["sessions"].as_array().unwrap();
    assert!(
        sessions.iter().any(|s| s["session_id"] == "grok-sess-1"),
        "Grok sessions endpoint must include SessionGraph-enriched session, got: {sessions:?}"
    );

    // 2. Work-record endpoint reads the Grok JSONL log via GrokSessionScanner
    state.store.ensure_room(Some("room-grok-wr"), None).unwrap();
    let msg = ChatMessage {
        id: "msg-grok-wr-1".to_string(),
        room_id: "room-grok-wr".to_string(),
        from_peer: "grok".to_string(),
        from_session: Some("grok-sess-1".to_string()),
        content: "Grok log verified".to_string(),
        reply_to: None,
        hop_count: 1,
        attachments: Vec::new(),
        created_at: 1_765_274_405_000,
        token_usage: None,
    };
    state.store.insert_message(&msg).unwrap();

    let wr: MessageWorkRecordResponse = http
        .get(format!(
            "http://{addr}/api/v1/rooms/room-grok-wr/messages/msg-grok-wr-1/work-record"
        ))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(wr.available, "work record should be available for Grok JSONL log: {wr:?}");
    assert_eq!(wr.source.as_deref(), Some("grok"));
    assert_eq!(wr.session_id.as_deref(), Some("grok-sess-1"));
    assert!(
        wr.steps.iter().any(|s| s.kind == WorkStepKind::Thinking),
        "expected Thinking step in Grok work record, got: {:?}",
        wr.steps
    );
    assert!(
        wr.steps.iter().any(|s| s.kind == WorkStepKind::ToolCall),
        "expected ToolCall step in Grok work record, got: {:?}",
        wr.steps
    );
}

#[tokio::test]
#[cfg(feature = "bundled-adapters")]
async fn hub_wires_all_7_peers_and_8_sessiongraph_sources() {
    use flock_adapter_codebuddy::CodeBuddyVariant;

    let store = FlockStore::open_in_memory().unwrap();
    let state = HubState::new(store);

    // 1. All 10 default bidirectional peers seeded
    let peers = state.store.list_peers().unwrap();
    let mut peer_ids: Vec<&str> = peers.iter().map(|p| p.id.as_str()).collect();
    peer_ids.sort_unstable();
    let mut expected_peers = vec![
        "antigravity",
        "dsh",
        "chatgpt",
        "claude",
        "grok",
        "codebuddy_cn",
        "zcode",
        "qoder",
        "kimi",
        "pi",
    ];
    expected_peers.sort_unstable();
    assert_eq!(peer_ids, expected_peers);

    // 2. CodeBuddy CN runtime adapter registered with expected capabilities
    let peer = state.store.get_peer("codebuddy_cn").unwrap().unwrap();
    assert_eq!(peer.harness_kind, flock_core::HarnessKind::CodeBuddyCn);
    let adapter = state
        .runtime_adapter(flock_core::HarnessKind::CodeBuddyCn)
        .expect("runtime adapter missing for codebuddy_cn");
    assert_eq!(adapter.kind(), flock_core::HarnessKind::CodeBuddyCn);
    assert!(adapter.capabilities().supports_cli);
    assert!(adapter.capabilities().supports_gui);
    assert!(adapter.capabilities().supports_live_stream);
    for cb_variant in CodeBuddyVariant::ALL {
        assert!(state.codebuddy_adapter(cb_variant).is_some());
    }

    // 3. All 10 installer adapters registered (9 HARNESS_REGISTRY builtins + chatgpt; zero external placeholders)
    let installer_reg = flock_hub::default_installer_registry();
    assert_eq!(flock_installer::HARNESS_REGISTRY.len(), 9);
    assert_eq!(installer_reg.all().len(), 10);
    assert_eq!(
        installer_reg.all().len(),
        flock_installer::HARNESS_REGISTRY.len() + 1
    );
    for (id, target) in [
        ("antigravity", flock_core::HarnessTarget::Antigravity),
        ("dsh_desktop", flock_core::HarnessTarget::DshDesktop),
        ("chatgpt", flock_core::HarnessTarget::ChatGpt),
        ("claude", flock_core::HarnessTarget::Claude),
        ("grok", flock_core::HarnessTarget::Grok),
        ("codebuddy_cn", flock_core::HarnessTarget::CodeBuddyCn),
        ("zcode", flock_core::HarnessTarget::ZCode),
        ("qoder", flock_core::HarnessTarget::Qoder),
        ("kimi", flock_core::HarnessTarget::Kimi),
        ("pi", flock_core::HarnessTarget::Pi),
    ] {
        let adapter = installer_reg
            .get_by_id(id)
            .unwrap_or_else(|| panic!("installer adapter missing for {id}"));
        assert!(!adapter.is_external_placeholder(), "{id} must not be placeholder");
        assert_eq!(adapter.descriptor().target, target);
    }

    // 4. All 11 SessionGraph scanners registered & harness source mapping complete
    let mut scanner_ids: Vec<&str> = state
        .sessiongraph
        .scanners()
        .iter()
        .map(|s| s.source_id())
        .collect();
    scanner_ids.sort_unstable();
    assert_eq!(
        scanner_ids,
        vec![
            "antigravity",
            "chatgpt",
            "claude",
            "codebuddy",
            "dsh",
            "flock_rooms",
            "grok",
            "kimi",
            "pi",
            "qoder",
            "zcode",
        ]
    );
    assert_eq!(
        flock_hub::sessiongraph_source_for_harness(flock_core::HarnessKind::CodeBuddyCn),
        Some("codebuddy")
    );
    assert_eq!(
        flock_hub::sessiongraph_source_for_harness(flock_core::HarnessKind::Remote),
        None
    );

    // 5. CodeBuddy CN AssetProvider registered & suppresses external:codebuddy probe cleanly
    assert!(
        state.asset_paths.provider_for("codebuddy_cn").is_some(),
        "missing asset provider for codebuddy_cn"
    );
    assert!(
        state.asset_paths.canonical_skill_dir("codebuddy_cn").is_some(),
        "missing canonical skill dir for codebuddy_cn"
    );

    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().join("home");
    let root = home.join(".codebuddy");
    let skill_dir = root.join("skills").join("buddy-demo-skill");
    std::fs::create_dir_all(&skill_dir).unwrap();
    std::fs::write(
        root.join("mcp.json"),
        r#"{"mcpServers":{"demo":{"command":"npx","args":["demo-mcp"]}}}"#,
    )
    .unwrap();
    std::fs::write(skill_dir.join("SKILL.md"), "# Demo\n").unwrap();

    let raw_assets = flock_assets::AssetPaths::for_sandbox(
        home.clone(),
        home.join(".config").join("flock"),
        home.join(".dsh"),
        home.join(".gemini"),
        dir.path().join("repo"),
    );
    let external_before = flock_assets::list_external_sources(&raw_assets).unwrap();
    assert!(
        external_before
            .iter()
            .any(|s| s.id == "external:codebuddy" && s.kind == "mcp"),
        "expected external:codebuddy MCP probe before HubState registration: {external_before:?}"
    );
    assert!(
        external_before
            .iter()
            .any(|s| s.id == "external:codebuddy" && s.kind == "skill"),
        "expected external:codebuddy skill probe before HubState registration: {external_before:?}"
    );

    let hub_with_assets = HubState::with_all_options_and_assets(
        FlockStore::open_in_memory().unwrap(),
        None,
        flock_hub::new_sessiongraph_engine(flock_sessiongraph::SessionGraphConfig::isolated(
            dir.path().join("sg.db"),
        )),
        dir.path().join("sg.json"),
        Arc::new(flock_hub::LiveHarnessManager),
        raw_assets,
    );
    let external_after =
        flock_assets::list_external_sources(&hub_with_assets.asset_paths).unwrap();
    assert!(
        !external_after.iter().any(|s| s.id == "external:codebuddy"),
        "HubState AssetProviders must suppress external:codebuddy: {external_after:?}"
    );
    let mcp_paths: Vec<_> = hub_with_assets
        .asset_paths
        .mcp_scan_targets()
        .iter()
        .filter(|t| t.config_path.to_string_lossy().contains(".codebuddy"))
        .map(|t| t.config_path.clone())
        .collect();
    assert_eq!(
        mcp_paths.len(),
        1,
        "expected 1 deduplicated MCP target (.codebuddy), got: {mcp_paths:?}"
    );
    let skill_paths: Vec<_> = hub_with_assets
        .asset_paths
        .skill_scan_targets()
        .iter()
        .filter(|t| t.skills_dir.to_string_lossy().contains(".codebuddy"))
        .map(|t| t.skills_dir.clone())
        .collect();
    assert_eq!(
        skill_paths.len(),
        1,
        "expected 1 deduplicated skill target (.codebuddy), got: {skill_paths:?}"
    );
}

#[tokio::test]
#[cfg(feature = "bundled-adapters")]
async fn test_codebuddy_cn_work_records_and_session_enrichment() {
    use flock_sessiongraph::SessionGraphConfig;

    let dir = tempfile::tempdir().unwrap();
    let sg_db_path = dir.path().join("sessiongraph.db");

    let proj_dir = dir
        .path()
        .join(".codebuddy")
        .join("projects")
        .join("Users-dev-flock");
    std::fs::create_dir_all(&proj_dir).unwrap();
    let jsonl = [
        r#"{"type":"session-meta","timestamp":"2026-12-10T10:00:00Z","meta":{"cwd":"/Users/dev/flock","title":"cb-sess-1 title"}}"#,
        r#"{"type":"message","role":"user","timestamp":"2026-12-10T10:00:01Z","content":[{"type":"input_text","text":"inspect buddy session logs"}]}"#,
        r#"{"type":"reasoning","timestamp":"2026-12-10T10:00:02Z","content":"Checking Tencent JSONL transcript"}"#,
        r#"{"type":"function_call","timestamp":"2026-12-10T10:00:03Z","callId":"call_1","name":"Read","arguments":{"file_path":"Cargo.toml"}}"#,
        r#"{"type":"function_call_result","timestamp":"2026-12-10T10:00:04Z","callId":"call_1","name":"Read","output":"ok","status":"completed"}"#,
        r#"{"type":"message","role":"assistant","timestamp":"2026-12-10T10:00:05Z","content":[{"type":"output_text","text":"CodeBuddy log verified"}]}"#,
    ]
    .join("\n");
    std::fs::write(proj_dir.join("cb-sess-1.jsonl"), jsonl).unwrap();

    let sg = flock_hub::new_sessiongraph_engine(SessionGraphConfig::isolated(sg_db_path));
    let report = sg
        .index(flock_sessiongraph::IndexRequest {
            force: true,
            sources: Some(vec!["codebuddy".to_string()]),
            ..Default::default()
        })
        .unwrap();
    assert_eq!(
        report.sessions, 1,
        "CodeBuddy CN scanner must index 1 session"
    );

    let store = FlockStore::open(dir.path()).unwrap();
    let state = HubState::with_sessiongraph(store, sg);
    let addr = start_hub_with_state(Arc::clone(&state)).await;
    let http = reqwest::Client::new();

    state.store.ensure_room(Some("room-buddy-wr"), None).unwrap();

    let peer_id = "codebuddy_cn";
    let expected_source = "codebuddy";
    let session_id = "cb-sess-1";
    let reply_text = "CodeBuddy log verified";

    // 1. /api/v1/peers/codebuddy_cn/sessions enriches with SessionGraph
    let sessions_resp: Value = http
        .get(format!("http://{addr}/api/v1/peers/{peer_id}/sessions"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let sessions = sessions_resp["sessions"].as_array().unwrap();
    assert!(
        sessions.iter().any(|s| s["session_id"] == session_id),
        "{peer_id} sessions endpoint must include {session_id}, got: {sessions:?}"
    );

    // 2. Work-record endpoint reads Tencent JSONL via the mapped scanner
    let msg_id = "msg-buddy-wr-0".to_string();
    let msg = ChatMessage {
        id: msg_id.clone(),
        room_id: "room-buddy-wr".to_string(),
        from_peer: peer_id.to_string(),
        from_session: Some(session_id.to_string()),
        content: reply_text.to_string(),
        reply_to: None,
        hop_count: 1,
        attachments: Vec::new(),
        created_at: 1_765_360_805_000,
        token_usage: None,
    };
    state.store.insert_message(&msg).unwrap();

    let wr: MessageWorkRecordResponse = http
        .get(format!(
            "http://{addr}/api/v1/rooms/room-buddy-wr/messages/{msg_id}/work-record"
        ))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(wr.available, "work record missing for {peer_id}: {wr:?}");
    assert_eq!(wr.source.as_deref(), Some(expected_source));
    assert_eq!(wr.session_id.as_deref(), Some(session_id));
    assert!(
        wr.steps.iter().any(|s| s.kind == WorkStepKind::Thinking),
        "expected Thinking step for {peer_id}, got: {:?}",
        wr.steps
    );
    assert!(
        wr.steps.iter().any(|s| s.kind == WorkStepKind::ToolCall),
        "expected ToolCall step for {peer_id}, got: {:?}",
        wr.steps
    );
}

#[tokio::test]
async fn test_mcp_flock_wait_inbox_room_long_poll_and_fast_reply_no_race() {
    let (addr, state, _dir) = start_test_hub().await;
    let http = reqwest::Client::new();
    let mcp_url = format!("http://{addr}/mcp?peer=codebuddy_cn");

    // 1. Initialize MCP session as codebuddy_cn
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
                "clientInfo": { "name": "cbcn-test", "version": "0.2.0" }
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

    http.post(&mcp_url)
        .header("Content-Type", "application/json")
        .header("Accept", "application/json, text/event-stream")
        .header("Mcp-Session-Id", &mcp_session)
        .json(&json!({ "jsonrpc": "2.0", "method": "notifications/initialized" }))
        .send()
        .await
        .unwrap();

    // 2. codebuddy_cn sends outbound message into a room (targeting dsh)
    let room_id = "room-universal-wait-1";
    register_test_session(&state, "codebuddy_cn", "cbcn-gui-1");
    let sent1: SendMessageResponse = http
        .post(format!("http://{addr}/api/v1/messages"))
        .header("x-flock-peer", "codebuddy_cn")
        .json(&SendMessageRequest {
            from_peer: Some("codebuddy_cn".to_string()),
            from_session: Some("cbcn-gui-1".to_string()),
            room_id: Some(room_id.to_string()),
            targets: vec![TargetRoute {
                model: None,
                peer_id: "dsh".to_string(),
                session_strategy: SessionStrategy::Auto,
            }],
            content: "Hello DSH, please reply!".to_string(),
            reply_to: None,
            room_title: Some("Universal Wait Test".to_string()),
            attachments: None,
        })
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();

    state
        .store
        .add_room_members(room_id, &["claude".into()])
        .unwrap();
    // 3. Fast-reply race: DSH replies BEFORE codebuddy_cn calls flock_wait_inbox!
    let fast_reply_id = "msg-dsh-fast-reply-1";
    state
        .store
        .insert_message(&ChatMessage {
            id: fast_reply_id.to_string(),
            room_id: room_id.to_string(),
            from_peer: "dsh".to_string(),
            from_session: Some("dsh-sess-1".to_string()),
            content: "Fast reply before wait".to_string(),
            reply_to: Some(sent1.message_id.clone()),
            hop_count: 1,
            attachments: Vec::new(),
            created_at: now_unix_ms() + 10,
            token_usage: None,
        })
        .unwrap();
    state.hub_inbox().notify_room(room_id).await;

    let fast_resp = parse_mcp_json_or_sse(
        http.post(&mcp_url)
            .header("Content-Type", "application/json")
            .header("Accept", "application/json, text/event-stream")
            .header("Mcp-Session-Id", &mcp_session)
            .json(&json!({
                "jsonrpc": "2.0",
                "id": 2,
                "method": "tools/call",
                "params": {
                    "name": "flock_wait_inbox",
                    "arguments": {
                        "room_id": room_id,
                        "after_message_id": sent1.message_id,
                        "timeout_secs": 5
                    }
                }
            }))
            .send()
            .await
            .unwrap(),
    )
    .await;
    let fast_payload: Value = serde_json::from_str(
        fast_resp["result"]["content"][0]["text"]
            .as_str()
            .unwrap(),
    )
    .unwrap();
    assert_eq!(fast_payload["room_id"], room_id);
    assert_eq!(fast_payload["timed_out"], false);
    let fast_msgs = fast_payload["messages"].as_array().unwrap();
    assert_eq!(fast_msgs.len(), 1, "expected only messages strictly after after_message_id");
    assert_eq!(fast_msgs[0]["message_id"], fast_reply_id);
    assert_eq!(fast_msgs[0]["content"], "Fast reply before wait");

    // 4. Blocking long-poll: wait after fast_reply_id, then trigger a delayed reply via HTTP /wait & MCP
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
                        "room_id": room_id,
                        "after_message_id": fast_reply_id,
                        "timeout_secs": 5
                    }
                }
            }))
            .send()
            .await
            .unwrap();
        parse_mcp_json_or_sse(resp).await
    });

    for _ in 0..40 {
        if state.hub_inbox().has_room_waiter(room_id) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(state.hub_inbox().has_room_waiter(room_id));

    let delayed_reply_id = "msg-dsh-delayed-reply-2";
    state
        .store
        .insert_message(&ChatMessage {
            id: delayed_reply_id.to_string(),
            room_id: room_id.to_string(),
            from_peer: "claude".to_string(),
            from_session: Some("claude-1".to_string()),
            content: "Delayed wake reply!".to_string(),
            reply_to: Some(fast_reply_id.to_string()),
            hop_count: 2,
            attachments: Vec::new(),
            created_at: now_unix_ms() + 20,
            token_usage: None,
        })
        .unwrap();
    state.hub_inbox().notify_room(room_id).await;

    let blocked_resp = wait_task.await.unwrap();
    let blocked_payload: Value = serde_json::from_str(
        blocked_resp["result"]["content"][0]["text"]
            .as_str()
            .unwrap(),
    )
    .unwrap();
    assert_eq!(blocked_payload["timed_out"], false);
    let blocked_msgs = blocked_payload["messages"].as_array().unwrap();
    assert_eq!(blocked_msgs.len(), 1);
    assert_eq!(blocked_msgs[0]["message_id"], delayed_reply_id);
    assert_eq!(blocked_msgs[0]["from_peer"], "claude");

    // 5. REST GET /api/v1/rooms/:id/wait works identically for DSH/CLI callers
    let rest_wait: Value = http
        .get(format!(
            "http://{addr}/api/v1/rooms/{room_id}/wait?after_message_id={fast_reply_id}&exclude_peer=codebuddy_cn&timeout_secs=2"
        ))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(rest_wait["timed_out"], false);
    assert_eq!(rest_wait["messages"][0]["message_id"], delayed_reply_id);
}

#[tokio::test]
async fn test_pull_inbox_peer_delivery_skips_failing_cli_and_wakes_waiter() {
    let (addr, state, _dir) = start_test_hub().await;
    let http = reqwest::Client::new();

    // Force codebuddy_cn into AppOnly so can_push_inbound is deterministically false (PullInbox mode)
    let mut cbcn = state.store.get_peer("codebuddy_cn").unwrap().unwrap();
    cbcn.permissions.dispatch_preference = flock_core::DispatchPreference::AppOnly;
    cbcn.permissions.debounce_ms = 20;
    state.store.upsert_peer(&cbcn).unwrap();

    // Verify /api/v1/status reports inbound_mode = "pull_inbox", can_push_inbound = false, supports_pull_inbox = true
    let status: Value = http
        .get(format!("http://{addr}/api/v1/status"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let cbcn_summary = status["peers"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["id"] == "codebuddy_cn")
        .unwrap()
        .clone();
    assert_eq!(cbcn_summary["inbound_mode"], "pull_inbox");
    assert_eq!(cbcn_summary["can_push_inbound"], false);
    assert_eq!(cbcn_summary["supports_pull_inbox"], true);

    // Connect codebuddy_cn MCP and wait on room_id after its outbound post
    let room_id = "room-pull-inbox-1";
    register_test_session(&state, "codebuddy_cn", "cbcn-gui-session");
    let sent_out: SendMessageResponse = http
        .post(format!("http://{addr}/api/v1/messages"))
        .header("x-flock-peer", "codebuddy_cn")
        .json(&SendMessageRequest {
            from_peer: Some("codebuddy_cn".to_string()),
            from_session: Some("cbcn-gui-session".to_string()),
            room_id: Some(room_id.to_string()),
            targets: vec![TargetRoute {
                model: None,
                peer_id: "dsh".to_string(),
                session_strategy: SessionStrategy::Auto,
            }],
            content: "Question from CodeBuddy CN GUI".to_string(),
            reply_to: None,
            room_title: Some("Pull Inbox Delivery".to_string()),
            attachments: None,
        })
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();

    // The reply remains queued until the matching GUI session reads it.
    register_test_session(&state, "dsh", "dsh-1");
    let reply_res: SendMessageResponse = http
        .post(format!("http://{addr}/api/v1/messages"))
        .header("x-flock-peer", "dsh")
        .json(&SendMessageRequest {
            from_peer: Some("dsh".to_string()),
            from_session: Some("dsh-1".to_string()),
            room_id: Some(room_id.to_string()),
            targets: vec![TargetRoute {
                model: None,
                peer_id: "codebuddy_cn".to_string(),
                session_strategy: SessionStrategy::Auto,
            }],
            content: "Answer ready in Pull-Inbox!".to_string(),
            reply_to: Some(sent_out.message_id.clone()),
            room_title: None,
            attachments: None,
        })
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();

    assert_eq!(reply_res.deliveries.len(), 1);
    assert_eq!(reply_res.deliveries[0].target_peer, "codebuddy_cn");
    let pending = &reply_res.deliveries[0];
    assert_eq!(pending.status, DeliveryStatus::Queued);
    assert_eq!(pending.wait_reason.as_deref(), Some(flock_store::LOCAL_PULL_PENDING));
    assert_eq!(pending.attempts, 0);
    assert_eq!(pending.target_session.as_deref(), Some("cbcn-gui-session"));

    // Wait via /api/v1/rooms/:id/wait retrieves the Pull-Inbox reply cleanly
    let polled: Value = http
        .get(format!(
            "http://{addr}/api/v1/rooms/{room_id}/wait?after_message_id={}&exclude_peer=codebuddy_cn&session_id=cbcn-gui-session&timeout_secs=3",
            sent_out.message_id
        ))
        .header("x-flock-peer", "codebuddy_cn")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(polled["timed_out"], false);
    let msgs = polled["messages"].as_array().unwrap();
    assert_eq!(msgs.len(), 1);
    assert_eq!(msgs[0]["message_id"], reply_res.message_id);
    assert_eq!(msgs[0]["content"], "Answer ready in Pull-Inbox!");
    assert_eq!(msgs[0]["claimed_now"], true);
    assert_eq!(msgs[0]["deliveries"][0]["status"], "delivered");

    // Wait briefly and ensure queue worker did not turn it into Failed
    tokio::time::sleep(Duration::from_millis(80)).await;
    let stored: Vec<DeliveryRecord> = state
        .store
        .list_deliveries(None, 20)
        .unwrap()
        .into_iter()
        .filter(|d| d.room_id == room_id && d.target_peer == "codebuddy_cn")
        .collect();
    assert!(!stored.is_empty());
    assert!(
        stored.iter().all(|d| d.status == DeliveryStatus::Delivered),
        "no failed CLI deliveries expected for pull_inbox peer: {stored:?}"
    );
}

#[tokio::test]
async fn hub_resolves_peer_aliases_across_http_and_queue_and_rejects_conflicts() {
    let (addr, state, _tmp) = start_test_hub().await;
    let client = reqwest::Client::new();

    // Update codebuddy_cn with aliases ["cbcn", "buddy"]
    let mut cbcn = state.store.get_peer("codebuddy_cn").unwrap().unwrap();
    cbcn.permissions.dispatch_preference = flock_core::DispatchPreference::AppOnly;
    cbcn.aliases = vec![" @CBCN ".to_string(), "buddy".to_string()];
    let update_resp = client
        .put(format!("http://{addr}/api/v1/peers/codebuddy_cn"))
        .json(&cbcn)
        .send()
        .await
        .unwrap();
    assert_eq!(update_resp.status(), reqwest::StatusCode::OK);
    let updated_json: serde_json::Value = update_resp.json().await.unwrap();
    assert_eq!(updated_json["aliases"], serde_json::json!(["cbcn", "buddy"]));

    // Conflict: assigning "cbcn" to another peer returns 400
    let mut claude = state.store.get_peer("claude").unwrap().unwrap();
    claude.aliases = vec!["cbcn".to_string()];
    let conflict_resp = client
        .put(format!("http://{addr}/api/v1/peers/claude"))
        .json(&claude)
        .send()
        .await
        .unwrap();
    assert_eq!(conflict_resp.status(), reqwest::StatusCode::BAD_REQUEST);

    // List sessions via alias resolves to canonical peer_id
    let sess_resp: serde_json::Value = client
        .get(format!("http://{addr}/api/v1/peers/cbcn/sessions"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(sess_resp["peer_id"], "codebuddy_cn");

    // Send targeting alias "cbcn" canonicalizes target_peer -> "codebuddy_cn" and delivers to Pull-Inbox
    let send_res: SendMessageResponse = client
        .post(format!("http://{addr}/api/v1/messages"))
        .json(&serde_json::json!({
            "from_peer": "human",
            "room_title": "Alias routing room",
            "targets": [{ "peer_id": "cbcn", "session_strategy": { "kind": "auto" } }],
            "content": "Ping via alias"
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(send_res.deliveries.len(), 1);
    assert_eq!(send_res.deliveries[0].target_peer, "codebuddy_cn");
    let pending = &send_res.deliveries[0];
    assert_eq!(pending.status, DeliveryStatus::Queued);
    assert_eq!(pending.wait_reason.as_deref(), Some(flock_store::LOCAL_PULL_PENDING));
    let pulled = state.hub_inbox().wait_peer_inbox("codebuddy_cn", 2).await;
    assert!(!pulled.timed_out);
    assert_eq!(pulled.messages.len(), 1);
    assert_eq!(pulled.messages[0].id, send_res.message_id);
    let claimed = state.store.get_delivery(&pending.id).unwrap().unwrap();
    assert_eq!(claimed.status, DeliveryStatus::Dispatched);
    assert_eq!(claimed.wait_reason.as_deref(), Some(flock_store::LOCAL_PULL_TAKEN));

    // Reply using alias "buddy" as from_peer canonicalizes from_peer -> "codebuddy_cn"
    let reply_res: SendMessageResponse = client
        .post(format!("http://{addr}/api/v1/messages"))
        .json(&serde_json::json!({
            "from_peer": "buddy",
            "room_id": send_res.room_id,
            "targets": [{ "peer_id": "human" }],
            "content": "Reply from alias buddy"
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(reply_res.deliveries[0].target_peer, "human");
    let room_msgs = state
        .store
        .list_room_messages(&send_res.room_id, 10)
        .unwrap();
    let last_msg = room_msgs.last().unwrap();
    assert_eq!(last_msg.from_peer, "codebuddy_cn");
}

#[tokio::test]
#[cfg(feature = "bundled-adapters")]
async fn hub_wires_zcode_across_installer_sessiongraph_assets_and_runtime() {
    let store = FlockStore::open_in_memory().unwrap();
    let state = HubState::new(store);

    let zcode_peer = state.store.get_peer("zcode").unwrap().unwrap();
    assert_eq!(zcode_peer.display_name, "ZCode");
    assert_eq!(zcode_peer.aliases, vec!["zc".to_string()]);
    assert_eq!(zcode_peer.harness_kind, flock_core::HarnessKind::ZCode);
    assert_eq!(
        zcode_peer.permissions.dispatch_preference,
        flock_core::DispatchPreference::AppFirst
    );

    let adapter = state.runtime_adapter(flock_core::HarnessKind::ZCode).unwrap();
    assert_eq!(adapter.kind(), flock_core::HarnessKind::ZCode);
    assert!(adapter.capabilities().supports_cli);
    assert!(adapter.capabilities().supports_gui);
    assert!(adapter.capabilities().supports_live_stream);
    assert_eq!(
        flock_core::HarnessRuntimeAdapter::kind(state.zcode_adapter().as_ref()),
        flock_core::HarnessKind::ZCode
    );

    let installer_reg = flock_hub::default_installer_registry();
    let zcode_installer = installer_reg.get_by_id("zcode").unwrap();
    assert_eq!(
        zcode_installer.descriptor().target,
        flock_core::HarnessTarget::ZCode
    );
    assert!(!zcode_installer.is_external_placeholder());

    assert_eq!(
        flock_hub::sessiongraph_source_for_harness(flock_core::HarnessKind::ZCode),
        Some("zcode")
    );

    assert!(state.asset_paths.provider_for("zcode").is_some());
    assert!(state.asset_paths.canonical_skill_dir("zcode").is_some());
}

#[tokio::test]
#[cfg(feature = "bundled-adapters")]
async fn test_zcode_work_record_and_session_enrichment() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().join("home");
    let flock_home = home.join(".config").join("flock");
    let zcode_home = home.join(".zcode");
    let db_path = zcode_home.join("cli").join("db").join("db.sqlite");
    std::fs::create_dir_all(db_path.parent().unwrap()).unwrap();
    std::fs::create_dir_all(&flock_home).unwrap();

    {
        let conn = rusqlite::Connection::open(&db_path).unwrap();
        conn.execute_batch(
            r#"
            CREATE TABLE session (
                id TEXT PRIMARY KEY,
                project_id TEXT NOT NULL,
                workspace_id TEXT,
                parent_id TEXT,
                slug TEXT NOT NULL,
                directory TEXT NOT NULL,
                path TEXT,
                title TEXT NOT NULL,
                version TEXT NOT NULL,
                time_created INTEGER NOT NULL,
                time_updated INTEGER NOT NULL,
                time_deleted INTEGER,
                task_type TEXT NOT NULL DEFAULT 'interactive',
                owner_project_path TEXT
            );
            CREATE TABLE message (
                id TEXT PRIMARY KEY,
                session_id TEXT NOT NULL,
                time_created INTEGER NOT NULL,
                time_updated INTEGER NOT NULL,
                data TEXT NOT NULL,
                sequence INTEGER
            );
            CREATE TABLE part (
                id TEXT PRIMARY KEY,
                message_id TEXT NOT NULL,
                session_id TEXT NOT NULL,
                time_created INTEGER NOT NULL,
                time_updated INTEGER NOT NULL,
                data TEXT NOT NULL,
                sequence INTEGER
            );
            "#,
        )
        .unwrap();
        conn.execute(
            "INSERT INTO session (id, project_id, slug, directory, title, version, time_created, time_updated, time_deleted)
             VALUES ('zcode-sess-1', 'p1', 's1', '/tmp/ws-zcode', 'ZCode E2E Session', '1', 1797217000000, 1797217050000, NULL)",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO message VALUES ('m1', 'zcode-sess-1', 1797217001000, 1797217001000, ?1, 0)",
            [r#"{"role":"user","time":{"created":1797217001000}}"#],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO part VALUES ('p1', 'm1', 'zcode-sess-1', 1797217001000, 1797217001000, ?1, 0)",
            [r#"{"type":"text","text":"check zcode hub wiring"}"#],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO message VALUES ('m2', 'zcode-sess-1', 1797217002000, 1797217005000, ?1, 1)",
            [r#"{"role":"assistant","time":{"created":1797217002000}}"#],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO part VALUES ('p2', 'm2', 'zcode-sess-1', 1797217002100, 1797217002100, ?1, 0)",
            [r#"{"type":"reasoning","text":"Inspecting ZCode session state"}"#],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO part VALUES ('p3', 'm2', 'zcode-sess-1', 1797217003000, 1797217003000, ?1, 1)",
            [r#"{"type":"tool","callId":"tc_zc_1","tool":"mcp__flock__flock_roster","state":{"status":"completed","input":{},"output":"ok"}}"#],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO part VALUES ('p4', 'm2', 'zcode-sess-1', 1797217004000, 1797217004000, ?1, 2)",
            [r#"{"type":"text","text":"ZCode log verified"}"#],
        )
        .unwrap();
    }

    let sg_cfg = flock_sessiongraph::SessionGraphConfig::isolated(home.join("sg.db"));
    let engine = flock_hub::new_sessiongraph_engine(sg_cfg);
    engine
        .index(flock_sessiongraph::IndexRequest {
            sources: Some(vec!["zcode".to_string()]),
            force: true,
            ..Default::default()
        })
        .unwrap();

    let asset_paths = flock_assets::AssetPaths::for_sandbox(
        home.clone(),
        flock_home,
        home.join(".dsh"),
        home.join(".gemini"),
        dir.path().join("repo"),
    );
    let state = HubState::with_all_options_and_assets(
        FlockStore::open_in_memory().unwrap(),
        None,
        engine,
        home.join("sg.json"),
        Arc::new(flock_hub::LiveHarnessManager),
        asset_paths,
    );

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let app = build_router(Arc::clone(&state))
        .into_make_service_with_connect_info::<std::net::SocketAddr>();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    let http = reqwest::Client::new();
    let sess_resp: Value = http
        .get(format!("http://{addr}/api/v1/peers/zcode/sessions"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let sessions = sess_resp["sessions"].as_array().unwrap();
    assert!(
        sessions.iter().any(|s| s["session_id"] == "zcode-sess-1"),
        "expected zcode-sess-1 in /peers/zcode/sessions: {sess_resp}"
    );

    state.store.ensure_room(Some("room-zcode-wr"), None).unwrap();
    let msg = ChatMessage {
        id: "msg-zcode-wr-1".to_string(),
        room_id: "room-zcode-wr".to_string(),
        from_peer: "zcode".to_string(),
        from_session: Some("zcode-sess-1".to_string()),
        content: "ZCode log verified".to_string(),
        reply_to: None,
        hop_count: 1,
        attachments: Vec::new(),
        created_at: 1_797_217_005_000,
        token_usage: None,
    };
    state.store.insert_message(&msg).unwrap();

    let wr: MessageWorkRecordResponse = http
        .get(format!(
            "http://{addr}/api/v1/rooms/room-zcode-wr/messages/msg-zcode-wr-1/work-record"
        ))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(wr.available, "work record should be available for ZCode sqlite log: {wr:?}");
    assert_eq!(wr.source.as_deref(), Some("zcode"));
    assert_eq!(wr.session_id.as_deref(), Some("zcode-sess-1"));
    assert!(
        wr.steps.iter().any(|s| s.kind == WorkStepKind::Thinking),
        "expected Thinking step in ZCode work record, got: {:?}",
        wr.steps
    );
    assert!(
        wr.steps.iter().any(|s| s.kind == WorkStepKind::ToolCall),
        "expected ToolCall step in ZCode work record, got: {:?}",
        wr.steps
    );
}

#[tokio::test]
async fn test_mcp_service_disables_idle_kill_and_streams_sse() {
    let (addr, _state, _dir) = start_test_hub().await;
    let session_mgr = flock_hub::mcp::build_mcp_session_manager();
    assert!(
        session_mgr.session_config.keep_alive.is_none(),
        "rmcp session keep_alive must be disabled so >=300s flock_wait_inbox calls are never silently killed"
    );

    let http = reqwest::Client::new();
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
                "clientInfo": { "name": "sse-test", "version": "0.2.0" }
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

    http.post(&mcp_url)
        .header("Content-Type", "application/json")
        .header("Accept", "application/json, text/event-stream")
        .header("Mcp-Session-Id", &mcp_session)
        .json(&json!({ "jsonrpc": "2.0", "method": "notifications/initialized" }))
        .send()
        .await
        .unwrap();

    let call_resp = http
        .post(&mcp_url)
        .header("Content-Type", "application/json")
        .header("Accept", "application/json, text/event-stream")
        .header("Mcp-Session-Id", &mcp_session)
        .json(&json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "tools/call",
            "params": {
                "name": "flock_roster",
                "arguments": {}
            }
        }))
        .send()
        .await
        .unwrap();
    assert!(call_resp.status().is_success());
    let ct = call_resp
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_ascii_lowercase();
    assert!(
        ct.contains("text/event-stream"),
        "MCP tool response must use text/event-stream for SSE keep-alive streaming, got: {ct}"
    );
    let parsed = parse_mcp_json_or_sse(call_resp).await;
    assert!(parsed["result"]["content"][0]["text"].is_string());
}

#[tokio::test]
#[cfg(feature = "bundled-adapters")]
async fn test_mcp_wait_inbox_room_acks_delivery_and_prevents_stop_hook_replay() {
    let (addr, state, _dir) = start_test_hub().await;
    let http = reqwest::Client::new();
    let conv_id = "conv-dedupe-1";
    let room_id = "room-dedupe-1";

    // Seed Antigravity session & mark Busy (so incoming message stays queued/app_hook or WaitingIdle)
    http.post(format!("http://{addr}/api/v1/adapters/antigravity/hook"))
        .json(&json!({
            "event": "PreInvocation",
            "payload": {
                "conversationId": conv_id,
                "cwd": "/tmp"
            }
        }))
        .send()
        .await
        .unwrap();

    // Seed Antigravity's initial outbound message in this room so `after_message_id` can anchor before DSH's reply
    state
        .store
        .ensure_room(Some(room_id), Some("Dedupe Room"))
        .unwrap();
    state
        .store
        .set_room_members(room_id, &["antigravity".into(), "dsh".into()])
        .unwrap();
    let initial_q = flock_core::ChatMessage {
        id: "msg-dedupe-anchor-0".to_string(),
        room_id: room_id.to_string(),
        from_peer: "antigravity".to_string(),
        from_session: Some(conv_id.to_string()),
        content: "Initial question".to_string(),
        reply_to: None,
        hop_count: 0,
        attachments: Vec::new(),
        created_at: now_unix_ms() - 10,
        token_usage: None,
    };
    state.store.insert_message(&initial_q).unwrap();

    // Send a message from DSH to this Antigravity session while Busy
    register_test_session(&state, "dsh", "dsh-1");
    let sent: SendMessageResponse = http
        .post(format!("http://{addr}/api/v1/messages"))
        .header("x-flock-peer", "dsh")
        .json(&SendMessageRequest {
            from_peer: Some("dsh".to_string()),
            from_session: Some("dsh-1".to_string()),
            room_id: Some(room_id.to_string()),
            targets: vec![TargetRoute {
                model: None,
                peer_id: "antigravity".to_string(),
                session_strategy: SessionStrategy::Existing {
                    session_id: conv_id.to_string(),
                
                    fallback_to_new: false,
                },
            }],
            content: "Reply already read via room wait".to_string(),
            reply_to: Some(initial_q.id.clone()),
            room_title: Some("Dedupe Room".to_string()),
            attachments: None,
        })
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let del_id = sent.deliveries[0].id.clone();

    // Wait briefly so queue tick either stages app_hook or holds WaitingIdle
    tokio::time::sleep(Duration::from_millis(80)).await;

    // Initialize MCP as antigravity and consume via `room_id`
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
                "clientInfo": { "name": "dedupe-test", "version": "0.2.0" }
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

    let wait_resp = parse_mcp_json_or_sse(
        http.post(&mcp_url)
            .header("Content-Type", "application/json")
            .header("Accept", "application/json, text/event-stream")
            .header("Mcp-Session-Id", &mcp_sid)
            .json(&json!({
                "jsonrpc": "2.0",
                "id": 2,
                "method": "tools/call",
                "params": {
                    "name": "flock_wait_inbox",
                    "arguments": {
                        "room_id": room_id,
                        "after_message_id": initial_q.id,
                        "session_id": conv_id,
                        "timeout_secs": 2
                    }
                }
            }))
            .send()
            .await
            .unwrap(),
    )
    .await;
    let payload: Value = serde_json::from_str(
        wait_resp["result"]["content"][0]["text"].as_str().unwrap(),
    )
    .unwrap();
    assert_eq!(payload["timed_out"], false);
    assert_eq!(payload["messages"].as_array().unwrap().len(), 1);

    // Pending delivery must now be Delivered, and Antigravity inbox must be drained.
    let deliveries = state.store.list_deliveries(None, 50).unwrap();
    let d = deliveries.iter().find(|d| d.id == del_id).unwrap();
    assert_eq!(d.status, flock_core::DeliveryStatus::Delivered);
    assert_eq!(
        state.antigravity_adapter().inbox().pending_count(conv_id).await,
        0
    );

    // Subsequent Stop hook must NOT replay the same message again.
    let stop_resp: Value = http
        .post(format!("http://{addr}/api/v1/adapters/antigravity/hook"))
        .json(&json!({
            "event": "Stop",
            "payload": {
                "conversationId": conv_id,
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
    assert!(
        stop_resp.get("decision").is_none() || stop_resp["decision"].is_null(),
        "Stop hook must not replay an already-consumed room message: {stop_resp}"
    );
}

#[tokio::test]
#[cfg(feature = "bundled-adapters")]
async fn test_mcp_wait_inbox_timeout_includes_status_snapshot() {
    let (addr, state, _dir) = start_test_hub().await;
    let http = reqwest::Client::new();
    let mcp_url = format!("http://{addr}/mcp?peer=antigravity");

    // Seed an active DSH session and send an outbound message from Antigravity session `conv-snap-1`
    let dsh_sess = SessionRef {
        peer_id: "dsh".to_string(),
        session_id: "dsh-busy-snap".to_string(),
        title: Some("Busy Worker".to_string()),
        workspace_path: Some("/tmp/ws".to_string()),
        run_state: RunState::Busy,
        updated_at: now_unix_secs(),
        summary: None,
    
        stalled: false,
        busy_since: None,
    };
    state.store.upsert_session(&dsh_sess).unwrap();
    let room_id = "room-snap-1";
    register_test_session(&state, "antigravity", "conv-snap-1");
    let sent: SendMessageResponse = http
        .post(format!("http://{addr}/api/v1/messages"))
        .header("x-flock-peer", "antigravity")
        .json(&SendMessageRequest {
            from_peer: Some("antigravity".to_string()),
            from_session: Some("conv-snap-1".to_string()),
            room_id: Some(room_id.to_string()),
            targets: vec![TargetRoute {
                model: None,
                peer_id: "dsh".to_string(),
                session_strategy: SessionStrategy::Existing {
                    session_id: "dsh-busy-snap".to_string(),
                
                    fallback_to_new: false,
                },
            }],
            content: "Please work on this".to_string(),
            reply_to: None,
            room_title: Some("Snapshot Room".to_string()),
            attachments: None,
        })
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();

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
                "clientInfo": { "name": "snap-test", "version": "0.2.0" }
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

    // 1. Room mode timeout includes `status_snapshot` with busy peer + unresolved delivery
    let room_wait = parse_mcp_json_or_sse(
        http.post(&mcp_url)
            .header("Content-Type", "application/json")
            .header("Accept", "application/json, text/event-stream")
            .header("Mcp-Session-Id", &mcp_sid)
            .json(&json!({
                "jsonrpc": "2.0",
                "id": 2,
                "method": "tools/call",
                "params": {
                    "name": "flock_wait_inbox",
                    "arguments": {
                        "room_id": room_id,
                        "after_message_id": sent.message_id,
                        "timeout_secs": 1
                    }
                }
            }))
            .send()
            .await
            .unwrap(),
    )
    .await;
    let room_payload: Value = serde_json::from_str(
        room_wait["result"]["content"][0]["text"].as_str().unwrap(),
    )
    .unwrap();
    assert_eq!(room_payload["timed_out"], true);
    assert!(room_payload["status_snapshot"]["hint"].as_str().unwrap().contains("busy")
        || room_payload["status_snapshot"]["hint"].as_str().unwrap().contains("pending"));
    assert_eq!(
        room_payload["status_snapshot"]["room_peers"][0]["peer_id"],
        "dsh"
    );

    // 2. Session mode timeout includes `status_snapshot` with `recent_peers` and `hint`
    let sess_wait = parse_mcp_json_or_sse(
        http.post(&mcp_url)
            .header("Content-Type", "application/json")
            .header("Accept", "application/json, text/event-stream")
            .header("Mcp-Session-Id", &mcp_sid)
            .json(&json!({
                "jsonrpc": "2.0",
                "id": 3,
                "method": "tools/call",
                "params": {
                    "name": "flock_wait_inbox",
                    "arguments": {
                        "session_id": "conv-snap-1",
                        "timeout_secs": 1
                    }
                }
            }))
            .send()
            .await
            .unwrap(),
    )
    .await;
    let sess_payload: Value = serde_json::from_str(
        sess_wait["result"]["content"][0]["text"].as_str().unwrap(),
    )
    .unwrap();
    assert_eq!(sess_payload["timed_out"], true);
    assert_eq!(sess_payload["status_snapshot"]["session_id"], "conv-snap-1");
    assert_eq!(
        sess_payload["status_snapshot"]["recent_peers"][0]["peer_id"],
        "dsh"
    );
    assert!(sess_payload["status_snapshot"]["hint"].is_string());
}

#[tokio::test]
#[cfg(feature = "bundled-adapters")]
async fn hub_wires_qoder_and_kimi_across_installer_sessiongraph_assets_and_runtime() {
    let store = FlockStore::open_in_memory().unwrap();
    let state = HubState::new(store);
    let installer_reg = flock_hub::default_installer_registry();

    // 1. Qoder (GUI + CLI, skip_permissions supported)
    let qoder_peer = state.store.get_peer("qoder").unwrap().unwrap();
    assert_eq!(qoder_peer.display_name, "Qoder");
    assert_eq!(qoder_peer.aliases, vec!["qodercli".to_string()]);
    assert_eq!(qoder_peer.harness_kind, flock_core::HarnessKind::Qoder);
    assert!(qoder_peer.harness_kind.supports_cli_skip_permissions());
    assert_eq!(
        state.store.resolve_peer("qodercli").unwrap().map(|p| p.id),
        Some("qoder".to_string())
    );
    let qoder_rt = state.runtime_adapter(flock_core::HarnessKind::Qoder).unwrap();
    assert_eq!(qoder_rt.kind(), flock_core::HarnessKind::Qoder);
    assert!(qoder_rt.capabilities().supports_gui);
    assert!(qoder_rt.capabilities().supports_cli);
    assert!(qoder_rt.capabilities().supports_live_stream);
    assert_eq!(
        flock_core::HarnessRuntimeAdapter::kind(state.qoder_adapter().as_ref()),
        flock_core::HarnessKind::Qoder
    );
    let qoder_inst = installer_reg.get_by_id("qoder").unwrap();
    assert_eq!(
        qoder_inst.descriptor().target,
        flock_core::HarnessTarget::Qoder
    );
    assert!(!qoder_inst.is_external_placeholder());
    assert_eq!(
        flock_hub::sessiongraph_source_for_harness(flock_core::HarnessKind::Qoder),
        Some("qoder")
    );
    assert!(state.asset_paths.provider_for("qoder").is_some());
    assert!(state.asset_paths.canonical_skill_dir("qoder").is_some());

    // 2. Kimi Code CLI (CLI-only, skip_permissions intentionally false due to -p / --yolo mutual exclusion)
    let kimi_peer = state.store.get_peer("kimi").unwrap().unwrap();
    assert_eq!(kimi_peer.display_name, "Kimi Code");
    assert_eq!(kimi_peer.aliases, vec!["kimi-code".to_string()]);
    assert_eq!(kimi_peer.harness_kind, flock_core::HarnessKind::Kimi);
    assert!(!kimi_peer.harness_kind.supports_cli_skip_permissions());
    assert_eq!(
        state.store.resolve_peer("kimi-code").unwrap().map(|p| p.id),
        Some("kimi".to_string())
    );
    let kimi_rt = state.runtime_adapter(flock_core::HarnessKind::Kimi).unwrap();
    assert_eq!(kimi_rt.kind(), flock_core::HarnessKind::Kimi);
    assert!(!kimi_rt.capabilities().supports_gui);
    assert!(kimi_rt.capabilities().supports_cli);
    assert!(kimi_rt.capabilities().supports_live_stream);
    assert_eq!(
        flock_core::HarnessRuntimeAdapter::kind(state.kimi_adapter().as_ref()),
        flock_core::HarnessKind::Kimi
    );
    let kimi_inst = installer_reg.get_by_id("kimi").unwrap();
    assert_eq!(
        kimi_inst.descriptor().target,
        flock_core::HarnessTarget::Kimi
    );
    assert!(!kimi_inst.is_external_placeholder());
    assert_eq!(
        flock_hub::sessiongraph_source_for_harness(flock_core::HarnessKind::Kimi),
        Some("kimi")
    );
    assert!(state.asset_paths.provider_for("kimi").is_some());
    assert!(state.asset_paths.canonical_skill_dir("kimi").is_some());

    // 3. Pi Coding Agent CLI (CLI-only, skip_permissions intentionally false)
    let pi_peer = state.store.get_peer("pi").unwrap().unwrap();
    assert_eq!(pi_peer.display_name, "Pi");
    assert_eq!(
        pi_peer.aliases,
        vec![
            "pi-code".to_string(),
            "pi-agent".to_string(),
            "pi-coding-agent".to_string(),
        ]
    );
    assert_eq!(pi_peer.harness_kind, flock_core::HarnessKind::Pi);
    assert!(!pi_peer.harness_kind.supports_cli_skip_permissions());
    for alias in ["pi-code", "pi-agent", "pi-coding-agent"] {
        assert_eq!(
            state.store.resolve_peer(alias).unwrap().map(|p| p.id),
            Some("pi".to_string())
        );
    }
    let pi_rt = state.runtime_adapter(flock_core::HarnessKind::Pi).unwrap();
    assert_eq!(pi_rt.kind(), flock_core::HarnessKind::Pi);
    assert!(!pi_rt.capabilities().supports_gui);
    assert!(pi_rt.capabilities().supports_cli);
    assert!(pi_rt.capabilities().supports_live_stream);
    assert_eq!(
        flock_core::HarnessRuntimeAdapter::kind(state.pi_adapter().as_ref()),
        flock_core::HarnessKind::Pi
    );
    let pi_inst = installer_reg.get_by_id("pi").unwrap();
    assert_eq!(pi_inst.descriptor().target, flock_core::HarnessTarget::Pi);
    assert!(!pi_inst.is_external_placeholder());
    assert_eq!(
        flock_hub::sessiongraph_source_for_harness(flock_core::HarnessKind::Pi),
        Some("pi")
    );
    assert!(state.asset_paths.provider_for("pi").is_some());
    assert!(state.asset_paths.canonical_skill_dir("pi").is_some());
}

#[tokio::test]
async fn command_and_daemon_log_endpoints_require_admin_and_log_mcp_and_tools() {
    let store = FlockStore::open_in_memory().unwrap();
    let state = HubState::with_tokens(
        store,
        Some("peer-token-123".to_string()),
        Some("admin-token-456".to_string()),
    );
    // Verify test state is strictly isolated in temp_dir (never ~/.config/flock).
    let temp_dir = std::env::temp_dir();
    assert!(
        state.command_log_store.path().starts_with(&temp_dir),
        "expected isolated temp logs.db, got {}",
        state.command_log_store.path().display()
    );
    std::fs::create_dir_all(state.daemon_log_path.parent().unwrap()).unwrap();
    std::fs::write(
        &state.daemon_log_path,
        "2026-12-18T15:01:00.000+08:00  INFO boot ok\n\
         2026-12-18T15:02:00.000+08:00  WARN slow peer\n\
         2026-12-18T15:03:00.000+08:00  INFO ready\n",
    )
    .unwrap();

    let mut ui_rx = state.ui_tx.subscribe();
    let app = flock_hub::build_router(Arc::clone(&state))
        .into_make_service_with_connect_info::<std::net::SocketAddr>();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });

    let client = reqwest::Client::new();
    let base = format!("http://{addr}");

    // 1. Missing token (401) and Peer token (403) must be rejected on all log endpoints.
    for (method, path) in [
        (reqwest::Method::GET, "/api/v1/logs/commands"),
        (reqwest::Method::DELETE, "/api/v1/logs/commands"),
        (reqwest::Method::GET, "/api/v1/logs/daemon"),
    ] {
        let no_auth = client
            .request(method.clone(), format!("{base}{path}"))
            .send()
            .await
            .unwrap();
        assert_eq!(no_auth.status(), reqwest::StatusCode::UNAUTHORIZED);

        let peer_resp = client
            .request(method.clone(), format!("{base}{path}"))
            .bearer_auth("peer-token-123")
            .send()
            .await
            .unwrap();
        assert_eq!(
            peer_resp.status(),
            reqwest::StatusCode::FORBIDDEN,
            "peer token must get 403 on {method} {path}"
        );
    }

    // 2. Call an MCP tool (`flock_roster`) over `/mcp?peer=antigravity` and verify auto-logging.
    let init_resp = client
        .post(format!("{base}/mcp?peer=antigravity"))
        .bearer_auth("peer-token-123")
        .header("Accept", "application/json, text/event-stream")
        .json(&serde_json::json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": {
                "protocolVersion": "2025-03-26",
                "capabilities": {},
                "clientInfo": { "name": "test", "version": "1.0" }
            }
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(init_resp.status(), reqwest::StatusCode::OK);
    let session_id = init_resp
        .headers()
        .get("mcp-session-id")
        .and_then(|v| v.to_str().ok())
        .expect("mcp-session-id")
        .to_string();

    let call_resp = client
        .post(format!("{base}/mcp?peer=antigravity"))
        .bearer_auth("peer-token-123")
        .header("Accept", "application/json, text/event-stream")
        .header("mcp-session-id", &session_id)
        .json(&serde_json::json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "tools/call",
            "params": { "name": "flock_roster", "arguments": {} }
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(call_resp.status(), reqwest::StatusCode::OK);

    // 3. Call an HTTP endpoint tagged with `x-flock-tool` (simulating DSH native tool).
    let dsh_resp = client
        .get(format!("{base}/api/v1/status?check=1"))
        .bearer_auth("peer-token-123")
        .header("x-flock-tool", "flock_roster")
        .header("x-flock-peer", "dsh")
        .send()
        .await
        .unwrap();
    assert_eq!(dsh_resp.status(), reqwest::StatusCode::OK);

    // Wait briefly for async log persistence and verify WS CommandLogged events.
    let mut logged_commands = Vec::new();
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(3);
    while logged_commands.len() < 2 && tokio::time::Instant::now() < deadline {
        if let Ok(Ok(flock_core::WsUiEvent::CommandLogged(entry))) =
            tokio::time::timeout(std::time::Duration::from_millis(500), ui_rx.recv()).await
        {
            logged_commands.push(entry);
        }
    }
    assert!(
        logged_commands.iter().any(|e| e.source == "mcp:antigravity" && e.command == "flock_roster"),
        "expected mcp:antigravity CommandLogged event, got {logged_commands:?}"
    );
    assert!(
        logged_commands.iter().any(|e| e.source == "mcp:dsh" && e.command == "flock_roster"),
        "expected mcp:dsh CommandLogged event, got {logged_commands:?}"
    );

    // 4. Admin token succeeds on filtered GET /api/v1/logs/commands and pagination.
    let mcp_list = client
        .get(format!("{base}/api/v1/logs/commands?source=mcp&limit=1"))
        .bearer_auth("admin-token-456")
        .send()
        .await
        .unwrap();
    assert_eq!(mcp_list.status(), reqwest::StatusCode::OK);
    let page1: serde_json::Value = mcp_list.json().await.unwrap();
    assert_eq!(page1["retention_days"], 3);
    assert_eq!(page1["max_cli_entries"], 2000);
    assert_eq!(page1["max_hook_entries"], 300);
    assert_eq!(page1["filtered_count"], 2);
    assert_eq!(page1["has_more"], true);
    let first_seq = page1["entries"][0]["seq"].as_i64().unwrap();

    let page2: serde_json::Value = client
        .get(format!(
            "{base}/api/v1/logs/commands?source=mcp&limit=5&before_seq={first_seq}"
        ))
        .bearer_auth("admin-token-456")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(page2["has_more"], false);
    assert_eq!(page2["entries"].as_array().unwrap().len(), 1);

    // 5. Daemon logs endpoint reads isolated temp file and supports query filter.
    let daemon_resp = client
        .get(format!("{base}/api/v1/logs/daemon?lines=10&query=warn"))
        .bearer_auth("admin-token-456")
        .send()
        .await
        .unwrap();
    assert_eq!(daemon_resp.status(), reqwest::StatusCode::OK);
    let daemon_json: serde_json::Value = daemon_resp.json().await.unwrap();
    assert_eq!(daemon_json["total_lines"], 3);
    assert_eq!(daemon_json["matched_lines"], 1);
    assert_eq!(daemon_json["lines"].as_array().unwrap().len(), 1);

    // 6. DELETE /api/v1/logs/commands clears store and emits CommandLogsCleared WS event.
    let del_resp = client
        .delete(format!("{base}/api/v1/logs/commands"))
        .bearer_auth("admin-token-456")
        .send()
        .await
        .unwrap();
    assert_eq!(del_resp.status(), reqwest::StatusCode::OK);

    let mut saw_cleared = false;
    let clear_deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(2);
    while !saw_cleared && tokio::time::Instant::now() < clear_deadline {
        if let Ok(Ok(flock_core::WsUiEvent::CommandLogsCleared)) =
            tokio::time::timeout(std::time::Duration::from_millis(300), ui_rx.recv()).await
        {
            saw_cleared = true;
        }
    }
    assert!(saw_cleared, "expected WsUiEvent::CommandLogsCleared");

    let after_del: serde_json::Value = client
        .get(format!("{base}/api/v1/logs/commands"))
        .bearer_auth("admin-token-456")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(after_del["total_count"], 0);

    server.abort();
}

#[tokio::test]
async fn deep_sleep_auto_triggers_respects_blockers_ignores_passive_and_wakes_on_active_call() {
    let store = FlockStore::open_in_memory().unwrap();
    let state = HubState::with_tokens(
        store,
        Some("peer-token-123".to_string()),
        Some("admin-token-456".to_string()),
    );
    *state.idle_sleep_test_override.lock().unwrap() = Some(std::time::Duration::from_millis(80));
    state
        .last_activity_ms
        .store(flock_core::now_unix_ms() - 500, std::sync::atomic::Ordering::Release);

    let app = flock_hub::build_router(Arc::clone(&state))
        .into_make_service_with_connect_info::<std::net::SocketAddr>();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    flock_hub::spawn_idle_sleep_monitor(Arc::clone(&state));

    let client = reqwest::Client::new();
    let base = format!("http://{addr}");

    // 1. Auto-sleep triggers once idle timeout elapses with no blockers.
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(2);
    while !state.is_sleeping() && tokio::time::Instant::now() < deadline {
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    assert!(state.is_sleeping(), "expected daemon to enter auto-sleep");

    // 2. Passive probes (/healthz, GET /api/v1/control/sleep, GET /api/v1/status?passive=1, unauth 401)
    //    must NOT wake a sleeping daemon.
    let hz = client.get(format!("{base}/healthz")).send().await.unwrap();
    assert_eq!(hz.status(), reqwest::StatusCode::OK);
    assert!(state.is_sleeping());

    let sleep_st: serde_json::Value = client
        .get(format!("{base}/api/v1/control/sleep"))
        .bearer_auth("admin-token-456")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(sleep_st["sleeping"], true);
    assert!(state.is_sleeping());

    let passive_st: serde_json::Value = client
        .get(format!("{base}/api/v1/status?passive=1"))
        .bearer_auth("admin-token-456")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(passive_st["sleeping"], true);
    assert!(state.is_sleeping());

    let unauth_resp = client
        .get(format!("{base}/api/v1/rooms"))
        .send()
        .await
        .unwrap();
    assert_eq!(unauth_resp.status(), reqwest::StatusCode::UNAUTHORIZED);
    assert!(state.is_sleeping(), "unauthenticated request must not wake");

    // 3. Authenticated active request transparently wakes the daemon and succeeds.
    *state.idle_sleep_test_override.lock().unwrap() = Some(std::time::Duration::from_secs(60));
    let rooms_resp = client
        .get(format!("{base}/api/v1/rooms"))
        .bearer_auth("admin-token-456")
        .send()
        .await
        .unwrap();
    assert_eq!(rooms_resp.status(), reqwest::StatusCode::OK);
    assert!(!state.is_sleeping(), "active request must transparently wake");

    // 4. Active blocker prevents non-forced manual sleep; forced sleep succeeds.
    state
        .active_waiters
        .fetch_add(1, std::sync::atomic::Ordering::AcqRel);
    let blocked_resp = client
        .post(format!("{base}/api/v1/control/sleep"))
        .bearer_auth("admin-token-456")
        .json(&serde_json::json!({ "force": false }))
        .send()
        .await
        .unwrap();
    assert_eq!(blocked_resp.status(), reqwest::StatusCode::BAD_REQUEST);
    assert!(!state.is_sleeping());

    let forced_resp = client
        .post(format!("{base}/api/v1/control/sleep"))
        .bearer_auth("admin-token-456")
        .json(&serde_json::json!({ "force": true }))
        .send()
        .await
        .unwrap();
    assert_eq!(forced_resp.status(), reqwest::StatusCode::OK);
    assert!(state.is_sleeping());

    // 5. Explicit wake endpoint wakes immediately.
    let wake_resp: serde_json::Value = client
        .post(format!("{base}/api/v1/control/wake"))
        .bearer_auth("admin-token-456")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(wake_resp["sleeping"], false);
    assert!(!state.is_sleeping());

    server.abort();
}

#[tokio::test]
async fn status_and_deliveries_routes_expose_wait_reason_remote_waiting_and_stalled() {
    let dir = tempfile::TempDir::new().unwrap();
    let store = FlockStore::open(dir.path()).unwrap();
    let state = HubState::with_tokens(
        store,
        Some("peer-obs".to_string()),
        Some("admin-obs".to_string()),
    );

    state
        .store
        .upsert_session(&SessionRef {
            peer_id: "antigravity".to_string(),
            session_id: "stuck-1".to_string(),
            title: Some("Stuck session".to_string()),
            workspace_path: Some("/tmp/ws".to_string()),
            run_state: RunState::Busy,
            updated_at: 100,
            summary: None,
            stalled: true,
            busy_since: Some(50),
        })
        .unwrap();

    let room = state
        .store
        .ensure_room(Some("room-obs"), Some("Obs"))
        .unwrap();
    state
        .store
        .insert_message(&flock_core::ChatMessage {
            id: "msg-obs-1".to_string(),
            room_id: room.id.clone(),
            from_peer: "dsh".to_string(),
            from_session: None,
            content: "hello".to_string(),
            reply_to: None,
            hop_count: 1,
            attachments: Vec::new(),
            created_at: 1000,
            token_usage: None,
        })
        .unwrap();
    state
        .store
        .insert_delivery(&flock_core::DeliveryRecord {
            id: "del-obs-1".to_string(),
            message_id: "msg-obs-1".to_string(),
            room_id: room.id.clone(),
            from_peer: "dsh".to_string(),
            target_peer: "win:antigravity".to_string(),
            target_session: Some("f52e1d5e".to_string()),
            session_strategy: SessionStrategy::Existing {
                session_id: "f52e1d5e".to_string(),
                fallback_to_new: false,
            },
            status: DeliveryStatus::RemoteWaiting,
            attempts: 1,
            last_error: None,
            debounce_until: None,
            created_at: 1000,
            updated_at: 1000,
            delivered_at: None,
            next_retry_at: None,
            lease_until: None,
            wait_reason: Some("app_only_no_waiter: idle".to_string()),
            remote_delivery_id: Some("rem-1".to_string()),
            remote_status: Some(DeliveryStatus::WaitingIdle),
            remote_wait_reason: Some("app_only_no_waiter: idle".to_string()),
            model: None,
        })
        .unwrap();

    let app = flock_hub::build_router(Arc::clone(&state))
        .into_make_service_with_connect_info::<std::net::SocketAddr>();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let server = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    let client = reqwest::Client::new();
    let status: serde_json::Value = client
        .get(format!("{base}/api/v1/status?passive=1"))
        .bearer_auth("admin-obs")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(status["remote_waiting_deliveries"], 1);
    assert_eq!(status["stalled_sessions"].as_array().unwrap().len(), 1);
    assert_eq!(status["blocked_deliveries"].as_array().unwrap().len(), 1);
    assert_eq!(
        status["blocked_deliveries"][0]["remote_wait_reason"],
        "app_only_no_waiter: idle"
    );

    let filtered: serde_json::Value = client
        .get(format!(
            "{base}/api/v1/deliveries?pending_only=true&peer=win:antigravity&room_id=room-obs"
        ))
        .bearer_auth("admin-obs")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(filtered.as_array().unwrap().len(), 1);
    assert_eq!(filtered[0]["status"], "remote_waiting");

    server.abort();
}

#[tokio::test]
#[cfg(feature = "bundled-adapters")]
async fn test_antigravity_existing_idle_app_only_session_woken_by_real_sidecar_e2e() {
    use rusqlite::Connection;
    use std::process::Stdio;

    let tmp = tempfile::TempDir::new().unwrap();
    let gemini = tmp.path().join(".gemini");
    let db_path = gemini.join("antigravity").join("conversation_summaries.db");
    std::fs::create_dir_all(db_path.parent().unwrap()).unwrap();
    let conn = Connection::open(&db_path).unwrap();
    conn.execute(
        "CREATE TABLE IF NOT EXISTS conversation_summaries (conversation_id TEXT PRIMARY KEY)",
        [],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO conversation_summaries (conversation_id) VALUES (?1)",
        ["conv-e2e-app-only"],
    )
    .unwrap();
    drop(conn);

    let layout = flock_adapter_antigravity::AntigravityLayout::from_roots(tmp.path(), &gemini);
    let agy_adapter = flock_adapter_antigravity::AntigravityRuntimeAdapter::with_layout(layout)
        .without_system_agy_probe();
    // Simulate Antigravity Desktop running (live LS registered) while the target
    // conversation is idle without flock_wait_inbox or an active flock-wake sidecar.
    agy_adapter
        .register_env(flock_adapter_antigravity::RegisterAntigravityEnvRequest {
            conversation_id: "conv-e2e-app-only".to_string(),
            ls_address: "127.0.0.1:1".to_string(),
            csrf_token: "tok".to_string(),
            project_id: None,
        })
        .await
        .unwrap();

    let store_dir = tmp.path().join("store");
    let store = FlockStore::open(&store_dir).unwrap();
    let state = HubState::with_antigravity_adapter(store, agy_adapter);
    let mut agy_peer = state.store.get_peer("antigravity").unwrap().unwrap();
    agy_peer.permissions.debounce_ms = 20;
    agy_peer.permissions.dispatch_preference = flock_core::DispatchPreference::AppOnly;
    state.store.upsert_peer(&agy_peer).unwrap();

    // Start real queue worker + real loopback HTTP router
    flock_hub::spawn_queue_worker(Arc::clone(&state));
    let app = flock_hub::build_router(Arc::clone(&state))
        .into_make_service_with_connect_info::<std::net::SocketAddr>();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let base = format!("http://{addr}");
    let server = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    let http = reqwest::Client::new();

    // Step A: Enqueue Existing { fallback_to_new: false } BEFORE sidecar connects -> parks WaitingIdle
    register_test_session(&state, "dsh", "dsh-e2e");
    let send1: SendMessageResponse = http
        .post(format!("{base}/api/v1/messages"))
        .header("x-flock-peer", "dsh")
        .json(&SendMessageRequest {
            from_peer: Some("dsh".to_string()),
            from_session: Some("dsh-e2e".to_string()),
            room_id: Some("room-sidecar-e2e".to_string()),
            targets: vec![TargetRoute {
                model: None,
                peer_id: "antigravity".to_string(),
                session_strategy: SessionStrategy::Existing {
                    session_id: "conv-e2e-app-only".to_string(),
                    fallback_to_new: false,
                },
            }],
            content: "First wake ping".to_string(),
            reply_to: None,
            room_title: Some("Sidecar Wake E2E".to_string()),
            attachments: None,
        })
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let del1_id = send1.deliveries[0].id.clone();

    let wait_parked_deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    loop {
        let d = state.store.get_delivery(&del1_id).unwrap().unwrap();
        if d.status == DeliveryStatus::WaitingIdle {
            assert!(
                d.wait_reason
                    .as_deref()
                    .unwrap_or("")
                    .contains("app_only_no_waiter"),
                "unexpected wait_reason: {:?}",
                d.wait_reason
            );
            break;
        }
        assert!(
            tokio::time::Instant::now() < wait_parked_deadline,
            "delivery did not park in WaitingIdle: {d:?}"
        );
        tokio::time::sleep(Duration::from_millis(25)).await;
    }

    // Step B: Spawn REAL `node flock-sidecar.mjs` with a mock `agentapi` script that records args,
    // posts the woken conversation's reply back to the room, and fires `Stop`.
    let args_log = tmp.path().join("agentapi-calls.jsonl");
    let mock_agentapi = tmp.path().join("mock-agentapi.mjs");
    let mock_script = format!(
        r#"import {{ appendFileSync }} from 'node:fs';
const [cmd, convId, prompt] = process.argv.slice(2);
appendFileSync({args_log_json}, JSON.stringify({{ cmd, convId, prompt }}) + '\n');
const base = 'http://' + process.env.FLOCK_ADDR;
const msgIdMatch = /message_id:\s*(\S+?)\)/.exec(prompt || '');
const replyTo = msgIdMatch ? msgIdMatch[1] : undefined;
await fetch(base + '/api/v1/messages', {{
  method: 'POST',
  headers: {{ 'Content-Type': 'application/json' }},
  body: JSON.stringify({{
    from_peer: 'antigravity',
    from_session: convId,
    room_id: 'room-sidecar-e2e',
    reply_to: replyTo,
    targets: [{{ peer_id: 'dsh' }}],
    content: 'WOKEN_REPLY:' + (prompt || '').split('\n').slice(1, 2).join(' ')
  }})
}});
await fetch(base + '/api/v1/adapters/antigravity/hook', {{
  method: 'POST',
  headers: {{ 'Content-Type': 'application/json' }},
  body: JSON.stringify({{
    event: 'Stop',
    payload: {{ hookEventName: 'Stop', conversationId: convId, fullyIdle: true }}
  }})
}});
"#,
        args_log_json = serde_json::to_string(&args_log.to_string_lossy().to_string()).unwrap()
    );
    std::fs::write(&mock_agentapi, mock_script).unwrap();

    let sidecar_script = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../adapters/antigravity-flock/sidecars/flock-wake/flock-sidecar.mjs");
    let isolated_flock_home = tmp.path().join("flock-home-empty");
    std::fs::create_dir_all(&isolated_flock_home).unwrap();
    let child = std::process::Command::new("node")
        .arg(&sidecar_script)
        .env("FLOCK_ADDR", addr.to_string())
        .env("FLOCK_HOME", &isolated_flock_home)
        .env_remove("FLOCK_AUTH_TOKEN")
        .env("FLOCK_AGENTAPI_BIN", &mock_agentapi)
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn real node flock-sidecar.mjs");

    // Ensure child is always cleaned up on panic or completion.
    struct ChildGuard(Option<std::process::Child>);
    impl Drop for ChildGuard {
        fn drop(&mut self) {
            if let Some(mut c) = self.0.take() {
                let _ = c.kill();
                let out = c.wait_with_output().ok();
                if let Some(o) = out {
                    let se = String::from_utf8_lossy(&o.stderr);
                    if !se.trim().is_empty() {
                        eprintln!("[flock-sidecar stderr]\n{se}");
                    }
                }
            }
        }
    }
    let _child_guard = ChildGuard(Some(child));

    // Wait for real node sidecar to connect first.
    let conn_deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    while !state.antigravity_adapter().sidecar().is_connected() {
        assert!(
            tokio::time::Instant::now() < conn_deadline,
            "real node flock-sidecar.mjs never connected to {base}"
        );
        tokio::time::sleep(Duration::from_millis(25)).await;
    }

    // Wait for parked delivery #1 to wake up automatically, deliver, and receive reply!
    let wake_deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    loop {
        let d = state.store.get_delivery(&del1_id).unwrap().unwrap();
        let msgs = state
            .store
            .list_room_messages("room-sidecar-e2e", 20)
            .unwrap();
        let agy_replies = msgs
            .iter()
            .filter(|m| {
                m.from_peer == "antigravity"
                    && m.from_session.as_deref() == Some("conv-e2e-app-only")
            })
            .count();
        if d.status == DeliveryStatus::Delivered && agy_replies >= 1 {
            break;
        }
        assert!(
            tokio::time::Instant::now() < wake_deadline,
            "parked delivery #1 did not wake and reply in time: status={:?}, reason={:?}, replies={agy_replies}",
            d.status,
            d.wait_reason
        );
        tokio::time::sleep(Duration::from_millis(40)).await;
    }

    // Step C: Dispatch a SECOND Existing { fallback_to_new: false } while sidecar is already live.
    let send2: SendMessageResponse = http
        .post(format!("{base}/api/v1/messages"))
        .header("x-flock-peer", "dsh")
        .json(&SendMessageRequest {
            from_peer: Some("dsh".to_string()),
            from_session: Some("dsh-e2e".to_string()),
            room_id: Some("room-sidecar-e2e".to_string()),
            targets: vec![TargetRoute {
                model: None,
                peer_id: "antigravity".to_string(),
                session_strategy: SessionStrategy::Existing {
                    session_id: "conv-e2e-app-only".to_string(),
                    fallback_to_new: false,
                },
            }],
            content: "Second wake ping".to_string(),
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
    let del2_id = send2.deliveries[0].id.clone();

    let wake2_deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    loop {
        let d = state.store.get_delivery(&del2_id).unwrap().unwrap();
        let msgs = state
            .store
            .list_room_messages("room-sidecar-e2e", 20)
            .unwrap();
        let agy_replies = msgs
            .iter()
            .filter(|m| {
                m.from_peer == "antigravity"
                    && m.from_session.as_deref() == Some("conv-e2e-app-only")
            })
            .count();
        if d.status == DeliveryStatus::Delivered && agy_replies >= 2 {
            break;
        }
        assert!(
            tokio::time::Instant::now() < wake2_deadline,
            "delivery #2 did not wake and reply in time: status={:?}, reason={:?}, replies={agy_replies}",
            d.status,
            d.wait_reason
        );
        tokio::time::sleep(Duration::from_millis(40)).await;
    }

    let raw_calls = std::fs::read_to_string(&args_log).unwrap();
    let calls: Vec<serde_json::Value> = raw_calls
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    assert_eq!(calls.len(), 2);
    assert_eq!(calls[0]["cmd"], "send-message");
    assert_eq!(calls[0]["convId"], "conv-e2e-app-only");
    assert!(calls[0]["prompt"].as_str().unwrap().contains("First wake ping"));
    assert_eq!(calls[1]["cmd"], "send-message");
    assert_eq!(calls[1]["convId"], "conv-e2e-app-only");
    assert!(calls[1]["prompt"].as_str().unwrap().contains("Second wake ping"));

    server.abort();
}

#[tokio::test]
#[cfg(feature = "bundled-adapters")]
async fn test_antigravity_pre_invocation_hook_bridge_delivers_waiting_idle_without_sidecar() {
    let (addr, state, _dir) = start_test_hub().await;
    let mut agy = state.store.get_peer("antigravity").unwrap().unwrap();
    agy.permissions.debounce_ms = 20;
    agy.permissions.dispatch_preference = flock_core::DispatchPreference::AppOnly;
    state.store.upsert_peer(&agy).unwrap();

    let http = reqwest::Client::new();
    register_test_session(&state, "dsh", "dsh-pre");
    let send_resp: SendMessageResponse = http
        .post(format!("http://{addr}/api/v1/messages"))
        .header("x-flock-peer", "dsh")
        .json(&SendMessageRequest {
            from_peer: Some("dsh".to_string()),
            from_session: Some("dsh-pre".to_string()),
            room_id: Some("room-pre-bridge".to_string()),
            targets: vec![TargetRoute {
                model: None,
                peer_id: "antigravity".to_string(),
                session_strategy: SessionStrategy::Existing {
                    session_id: "conv-pre-bridge".to_string(),
                    fallback_to_new: false,
                },
            }],
            content: "Queued for PreInvocation".to_string(),
            reply_to: None,
            room_title: None,
            attachments: None,
        })
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let del_id = send_resp.deliveries[0].id.clone();

    let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
    loop {
        let d = state.store.get_delivery(&del_id).unwrap().unwrap();
        if d.status == DeliveryStatus::WaitingIdle {
            break;
        }
        assert!(tokio::time::Instant::now() < deadline, "did not wait idle: {d:?}");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    // invocationNum=1 must NOT consume queued delivery.
    let hook1: serde_json::Value = http
        .post(format!("http://{addr}/api/v1/adapters/antigravity/hook"))
        .json(&json!({
            "event": "PreInvocation",
            "payload": {
                "hookEventName": "PreInvocation",
                "conversationId": "conv-pre-bridge",
                "invocationNum": 1
            }
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(hook1, json!({}));
    assert_eq!(
        state.store.get_delivery(&del_id).unwrap().unwrap().status,
        DeliveryStatus::WaitingIdle
    );

    // invocationNum=0 drains queued delivery into injectSteps and marks delivery Delivered.
    let hook0: serde_json::Value = http
        .post(format!("http://{addr}/api/v1/adapters/antigravity/hook"))
        .json(&json!({
            "event": "PreInvocation",
            "payload": {
                "hookEventName": "PreInvocation",
                "conversationId": "conv-pre-bridge",
                "invocationNum": 0
            }
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let injected = hook0["injectSteps"][0]["systemMessage"]["systemMessage"]
        .as_str()
        .expect("must inject systemMessage");
    assert!(injected.contains("Queued for PreInvocation"));

    let updated = state.store.get_delivery(&del_id).unwrap().unwrap();
    assert_eq!(updated.status, DeliveryStatus::Delivered);
    assert!(updated.wait_reason.is_none());
}
