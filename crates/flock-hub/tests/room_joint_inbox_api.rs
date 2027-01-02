//! Exercise room ACK and durable Pull through wire-level MCP and REST.
use axum::{
    Extension,
    extract::{Path, State},
};
use flock_core::{
    Attachment, ChatMessage, DeliveryRecord, DeliveryStatus, DispatchPreference, HarnessKind,
    PeerEndpoint, PeerPermissions, PeerProfile, SendMessageRequest, SessionStrategy, TargetRoute,
};
use flock_hub::{
    HubState,
    auth::AuthRole,
    build_router,
    queue::{run_queue_tick, validate_and_enqueue},
    routes,
};
use flock_store::{FlockStore, LOCAL_PULL_PENDING, LOCAL_PULL_TAKEN};
use futures_util::{FutureExt, poll};
use serde_json::{Value, json};
use std::{sync::Arc, time::Duration};

fn open(store: FlockStore) -> Arc<HubState> {
    let mut state = HubState::new(store);
    Arc::get_mut(&mut state).unwrap().runtime_adapters.clear();
    state
}

fn seed(state: &HubState) {
    for (id, kind, mode) in [
        ("pi", HarnessKind::Pi, DispatchPreference::AppFirst),
        ("chatgpt", HarnessKind::ChatGpt, DispatchPreference::CliOnly),
    ] {
        state
            .store
            .upsert_peer(&PeerProfile {
                id: id.into(),
                display_name: id.into(),
                harness_kind: kind,
                aliases: vec![],
                capabilities: vec![],
                description: String::new(),
                endpoint: PeerEndpoint::Local,
                permissions: PeerPermissions {
                    dispatch_preference: mode,
                    debounce_ms: 0,
                    ..Default::default()
                },
            })
            .unwrap();
    }
    for room in ["R", "S"] {
        state.store.ensure_room(Some(room), None).unwrap();
        state
            .store
            .set_room_members(room, &["pi".into(), "chatgpt".into()])
            .unwrap();
    }
}

async fn send(state: &Arc<HubState>, room: &str, peer: &str, text: &str) -> DeliveryRecord {
    send_with_parent(state, room, peer, text, None).await
}

async fn send_with_parent(
    state: &Arc<HubState>,
    room: &str,
    peer: &str,
    text: &str,
    parent: Option<&str>,
) -> DeliveryRecord {
    let sent = validate_and_enqueue(
        state,
        SendMessageRequest {
            room_id: Some(room.into()),
            room_title: None,
            from_peer: Some("human".into()),
            from_session: None,
            reply_to: parent.map(str::to_owned),
            content: text.into(),
            targets: vec![TargetRoute {
                peer_id: peer.into(),
                model: None,
                session_strategy: SessionStrategy::Existing {
                    session_id: "C2".into(),
                    fallback_to_new: false,
                },
            }],
            attachments: Some(vec![Attachment {
                name: format!("{room}-{text}.txt"),
                mime_type: Some("text/plain".into()),
                text: Some(format!("attachment in {room}")),
                uri: None,
            }]),
        },
    )
    .await
    .unwrap();
    assert_eq!(sent.deliveries.len(), 1);
    sent.deliveries.into_iter().next().unwrap()
}

async fn pause(state: &Arc<HubState>, room: bool, on: bool) {
    let path = Path("R".into());
    let hub = State(state.clone());
    let auth = Extension(AuthRole::Admin);
    let result = match (room, on) {
        (true, true) => routes::pause_room(path, hub, auth).await,
        (true, false) => routes::resume_room(path, hub, auth).await,
        (false, true) => routes::control_pause(hub).await,
        (false, false) => routes::control_resume(hub).await,
    }
    .map_err(|e| e.0)
    .unwrap()
    .0;
    assert_eq!(result["paused"], on);
    run_queue_tick(state).await.unwrap();
}

async fn listen(state: &Arc<HubState>) -> String {
    let socket = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", socket.local_addr().unwrap());
    let app =
        build_router(state.clone()).into_make_service_with_connect_info::<std::net::SocketAddr>();
    tokio::spawn(async move { axum::serve(socket, app).await.unwrap() });
    url
}

fn client() -> reqwest::Client {
    reqwest::Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(15))
        .build()
        .unwrap()
}

async fn mcp(base: &str, peer: &str, tool: &str, args: Value) -> Value {
    let client = client();
    let post = || {
        client
            .post(format!("{base}/mcp?peer={peer}"))
            .header("Accept", "application/json, text/event-stream")
    };
    let init=post().json(&json!({"id":1,"jsonrpc":"2.0","method":"initialize","params":{
        "protocolVersion":"2025-03-26","capabilities":{},"clientInfo":{"name":"inbox","version":"1"}
    }})).send().await.unwrap().error_for_status().unwrap();
    let sid = init.headers()["mcp-session-id"].clone();
    init.bytes().await.unwrap();
    post()
        .header("mcp-session-id", sid.clone())
        .json(&json!({"jsonrpc":"2.0","method":"notifications/initialized"}))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();
    let result = post()
        .header("mcp-session-id", sid)
        .json(&json!({
            "jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":tool,"arguments":args}
        }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .text()
        .await
        .unwrap();
    let rpc: Value = serde_json::from_str(&result).unwrap_or_else(|_| {
        result
            .lines()
            .filter_map(|l| l.strip_prefix("data:"))
            .filter_map(|data| serde_json::from_str::<Value>(data.trim()).ok())
            .find(|value| value["id"] == 2)
            .expect("no MCP response")
    });
    assert!(
        rpc.get("error").is_none() && rpc["result"]["isError"] != true,
        "{rpc}"
    );
    serde_json::from_str(rpc["result"]["content"][0]["text"].as_str().unwrap()).unwrap()
}

#[tokio::test]
async fn t08_nested_pauses_survive_restart_and_resume_only_original_pull() {
    for room_first in [true, false] {
        let dir = tempfile::tempdir().unwrap();
        let state = open(FlockStore::open(dir.path()).unwrap());
        seed(&state);
        let mut rows = vec![send(&state, "R", "pi", "before").await];
        pause(&state, room_first, true).await;
        rows.push(send(&state, "R", "pi", "one pause").await);
        pause(&state, !room_first, true).await;
        rows.push(send(&state, "R", "pi", "both").await);
        let mut waiting = Box::pin(state.hub_inbox.wait_room_messages(
            &state.store,
            "R",
            Some("pi"),
            Some("C2"),
            None,
            60,
        ));
        assert!(poll!(&mut waiting).is_pending());
        drop(waiting);
        for row in &rows {
            let current = state.store.get_delivery(&row.id).unwrap().unwrap();
            assert_eq!(current.attempts, 0);
            assert!(current.delivered_at.is_none());
        }
        let old = Arc::downgrade(&state);
        drop(state);
        tokio::time::timeout(Duration::from_secs(5), async {
            while old.strong_count() > 0 {
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
        let state = open(FlockStore::open(dir.path()).unwrap());
        state.store.recover_deliveries_on_boot().unwrap();
        let base = listen(&state).await;
        let poll = json!({"session_id":"C2","timeout_secs":1});
        for released in [false, true] {
            if released {
                pause(&state, room_first, false).await;
            }
            let held = mcp(&base, "pi", "flock_wait_inbox", poll.clone()).await;
            assert_eq!(held["messages"], json!([]));
            assert_eq!(held["timed_out"], true);
            for row in &rows {
                let current = state.store.get_delivery(&row.id).unwrap().unwrap();
                assert_eq!(current.attempts, 0);
                assert!(current.delivered_at.is_none());
            }
        }
        pause(&state, !room_first, false).await;
        for row in &rows {
            let d = state.store.get_delivery(&row.id).unwrap().unwrap();
            assert_eq!(
                d.wait_reason.as_deref(),
                Some(LOCAL_PULL_PENDING),
                "lost pull mode"
            );
            assert_eq!(d.status, DeliveryStatus::Queued);
        }
        assert!(
            state
                .hub_inbox
                .wait_peer_inbox("pi", 60)
                .now_or_never()
                .is_none()
        );
        let wrong = mcp(
            &base,
            "pi",
            "flock_wait_inbox",
            json!({"session_id":"C1","timeout_secs":1}),
        )
        .await;
        assert_eq!(wrong["messages"], json!([]));
        let taken = mcp(&base, "pi", "flock_wait_inbox", poll.clone()).await;
        assert_eq!(taken["messages"].as_array().unwrap().len(), 3);
        for (i, row) in rows.iter().enumerate() {
            assert_eq!(taken["messages"][i]["message_id"], row.message_id);
            let d = state.store.get_delivery(&row.id).unwrap().unwrap();
            assert_eq!(d.attempts, 1);
            assert_eq!(d.wait_reason.as_deref(), Some(LOCAL_PULL_TAKEN));
            assert_eq!(d.target_session.as_deref(), Some("C2"));
            assert_eq!(d.status, DeliveryStatus::Dispatched);
            assert_eq!(d.delivered_at, None);
        }
        let again = mcp(&base, "pi", "flock_wait_inbox", poll).await;
        assert_eq!(again["messages"], json!([]));
    }
}

fn assert_direction(message: &Value, row: &DeliveryRecord, claimed: bool, pending: bool) {
    assert_eq!(message["message_id"], row.message_id);
    assert_eq!(message["room_id"], row.room_id);
    assert_eq!(message["targets"], json!([row.target_peer]));
    assert_eq!(message["expected_reply_to"], "human");
    assert_eq!(
        message["action_required"], claimed,
        "action is specific to the caller and this claim"
    );
    assert_eq!(message["claimed_now"], claimed);
    assert_eq!(
        message["pending_for"],
        if pending {
            json!([row.target_peer])
        } else {
            json!([])
        }
    );
    assert_eq!(message["channel_id"], "main");
    assert_eq!(
        message["attachments"][0]["text"],
        format!("attachment in {}", row.room_id)
    );
}

#[tokio::test]
async fn t12_mcp_cross_room_pull_reports_actions_after_receipt() {
    let state = open(FlockStore::open_in_memory().unwrap());
    seed(&state);
    let r = send(&state, "R", "pi", "left").await;
    let s = send(&state, "S", "pi", "right").await;
    let base = listen(&state).await;
    let pull = mcp(
        &base,
        "pi",
        "flock_wait_inbox",
        json!({"session_id":"C2","timeout_secs":1}),
    )
    .await;
    let messages = pull["messages"].as_array().unwrap();
    assert_eq!(messages.len(), 2);
    // Start with S to catch projections that only query the page's first room.
    assert_direction(&messages[1], &s, true, false);
    assert_direction(&messages[0], &r, true, false);
    for row in [&r, &s] {
        let history = mcp(
            &base,
            "pi",
            "flock_room_history",
            json!({"room_id":row.room_id}),
        )
        .await;
        assert_direction(&history["messages"][0], row, false, false);
    }
}

#[tokio::test]
async fn t12_rest_and_mcp_distinguish_receipts_from_history_beyond_1000_deliveries() {
    let state = open(FlockStore::open_in_memory().unwrap());
    seed(&state);
    let cursor = send(&state, "R", "pi", "anchor").await;
    let old = send(&state, "R", "chatgpt", "old").await;
    let newer = send(&state, "R", "chatgpt", "newer").await;
    // More than 1000 newer deliveries but an old cursor must still preserve
    // the full direction and attachment of the first two actionable rows.
    for i in 0..1001 {
        let id = format!("noise-{i}");
        let m = ChatMessage {
            id: id.clone(),
            room_id: "R".into(),
            from_peer: "human".into(),
            from_session: None,
            content: id.clone(),
            reply_to: None,
            hop_count: 0,
            attachments: vec![],
            created_at: newer.created_at + 1,
            token_usage: None,
        };
        let mut d = cursor.clone();
        d.id = format!("d-{id}");
        d.message_id = id;
        d.created_at = m.created_at;
        d.updated_at = m.created_at;
        state.store.insert_message(&m).unwrap();
        state.store.insert_delivery(&d).unwrap();
    }
    let base = listen(&state).await;
    let url = format!(
        "{base}/api/v1/rooms/R/wait?exclude_peer=chatgpt&after_message_id={}&timeout_secs=1",
        cursor.message_id
    );
    let read = |suffix: &str| {
        client()
            .get(format!("{url}{suffix}"))
            .header("x-flock-peer", "chatgpt")
    };
    let observation = read("")
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json::<Value>()
        .await
        .unwrap();
    assert_direction(&observation["messages"][0], &old, false, true);
    assert_eq!(state.store.get_delivery(&old.id).unwrap().unwrap(), old);
    let result = read("&session_id=C2")
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json::<Value>()
        .await
        .unwrap();
    assert_direction(&result["messages"][0], &old, true, false);
    assert_direction(&result["messages"][1], &newer, true, false);
    assert_eq!(
        state.store.get_delivery(&old.id).unwrap().unwrap().status,
        DeliveryStatus::Delivered
    );
    let duplicate=mcp(&base,"chatgpt","flock_wait_inbox",json!({"room_id":"R","session_id":"C2","after_message_id":cursor.message_id,"timeout_secs":1})).await;
    assert_direction(&duplicate["messages"][0], &old, false, false);
    // An observer sees the same target and never acquires an instruction.
    let observer=mcp(&base,"pi","flock_wait_inbox",json!({"room_id":"R","session_id":"C1","after_message_id":cursor.message_id,"timeout_secs":1})).await;
    assert_direction(&observer["messages"][0], &old, false, false);
    let s_anchor = send(&state, "S", "pi", "anchor").await;
    let owned = send(&state, "S", "chatgpt", "mcp").await;
    let claimed=mcp(&base,"chatgpt","flock_wait_inbox",json!({"room_id":"S","session_id":"C2","after_message_id":s_anchor.message_id,"timeout_secs":1})).await;
    assert_direction(&claimed["messages"][0], &owned, true, false);
    assert_eq!(
        state.store.get_delivery(&owned.id).unwrap().unwrap().status,
        DeliveryStatus::Delivered
    );
}

#[tokio::test(flavor = "current_thread")]
async fn t08_resume_wakes_the_bound_wait_already_observing_a_paused_reply() {
    for room_first in [false, true] {
        let state = open(FlockStore::open_in_memory().unwrap());
        seed(&state);
        let parent: ChatMessage = serde_json::from_value(json!({
            "id":"question","room_id":"R","from_peer":"pi","from_session":"C2",
            "content":"need review","created_at":1
        }))
        .unwrap();
        state.store.insert_message(&parent).unwrap();
        pause(&state, room_first, true).await;
        pause(&state, !room_first, true).await;
        let mut room = Box::pin(state.hub_inbox.wait_room_messages(
            &state.store,
            "R",
            Some("pi"),
            Some("C2"),
            Some("question"),
            60,
        ));
        let mut pull = Box::pin(state.hub_inbox.wait_peer_inbox_for_session("pi", "C2", 60));
        assert!(poll!(&mut room).is_pending());
        assert!(poll!(&mut pull).is_pending());

        let d = send_with_parent(&state, "R", "pi", "review", Some("question")).await;
        let row = || state.store.get_delivery(&d.id).unwrap().unwrap();
        assert!(poll!(&mut room).is_pending());
        assert!(poll!(&mut pull).is_pending());
        assert_eq!(row().attempts, 0);
        assert_eq!(row().delivered_at, None);
        pause(&state, room_first, false).await;
        assert!(poll!(&mut room).is_pending());
        assert!(poll!(&mut pull).is_pending());
        assert_eq!(row().attempts, 0);
        assert_eq!(row().delivered_at, None);
        pause(&state, !room_first, false).await;

        // Poll the competing Pull first. Only the exact room waiter can act.
        assert!(poll!(&mut pull).is_pending());
        let std::task::Poll::Ready(Ok(page)) = poll!(&mut room) else {
            panic!("the pending reply did not wake after the last pause was released");
        };
        assert_eq!(page.messages.len(), 1);
        assert_eq!(page.messages[0].id, d.message_id);
        assert_eq!(page.formatted(&state.store)[0]["action_required"], true);
        assert_eq!(row().status, DeliveryStatus::Delivered);
        assert_eq!(row().target_session.as_deref(), Some("C2"));
        assert!(poll!(&mut pull).is_pending());
    }
}
