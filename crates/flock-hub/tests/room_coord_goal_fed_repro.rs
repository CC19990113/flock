use axum::{Json, Router, extract::State as AxumState, routing::post};
use flock_core::{
    CreateGoalRequest, DispatchPreference, FederationInboundTask, FederationPushEvent,
    GoalControlRequest, GoalTaskInput, GoalTaskReportRequest, GoalTaskStatus, HarnessKind,
    PeerEndpoint, PeerPermissions, PeerProfile, RemoteHubMode, RemoteHubRecord, SessionStrategy,
    now_unix_ms,
};
use flock_hub::federation::{
    FederationCallerContext, handle_federation_push_event, handle_federation_rpc,
};
use flock_hub::goal::{
    CallerIdentity, handle_goal_control, handle_task_report, on_session_turn_completed,
    validate_and_create_goal,
};
use flock_hub::{HubState, build_router};
use flock_store::FlockStore;
use serde_json::{Value, json};
use std::sync::Arc;
use std::time::Duration;
use tokio::net::TcpListener;
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel};

async fn connect(local: &Arc<HubState>, remote: &Arc<HubState>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let token = flock_core::generate_federation_token();
    remote
        .federation
        .update_config(flock_core::UpdateFederationConfigRequest {
            enabled: Some(true),
            discoverable: Some(false),
            ..Default::default()
        })
        .await
        .unwrap();
    remote
        .federation
        .add_paired_inbound_token(
            "paired".into(),
            token.clone(),
            Some(local.federation.config_snapshot().await.node_id),
        )
        .await
        .unwrap();
    let router = build_router(remote.clone());
    tokio::spawn(async move {
        axum::serve(
            listener,
            router.into_make_service_with_connect_info::<std::net::SocketAddr>(),
        )
        .await
        .unwrap();
    });

    let hub = RemoteHubRecord {
        id: "other".into(),
        remote_node_id: Some(remote.federation.config_snapshot().await.node_id),
        display_name: "Other".into(),
        os: None,
        url,
        fallback_urls: vec![],
        auth_token: token,
        peer_prefix: "other".into(),
        mode: RemoteHubMode::Paired,
        enabled: true,
        auto_sync_peers: false,
        exposed_remote_peers: None,
        last_seen_at: None,
        last_error: None,
        created_at: 1,
        updated_at: 1,
    };
    local.store.upsert_remote_hub(&hub).unwrap();
    let mut peers = flock_hub::federation::build_local_peer_descriptors(remote).await;
    peers.retain(|p| matches!(p.id.as_str(), "chatgpt" | "antigravity"));
    for peer in &mut peers {
        peer.online = true;
    }
    local
        .federation
        .sync_remote_peers_to_store(local, &hub, &peers)
        .await;
    handle_federation_push_event(
        local,
        Some(&hub.id),
        None,
        None,
        FederationPushEvent::PeersSnapshot {
            node_id: hub.remote_node_id.clone().unwrap(),
            peers,
        },
    )
    .await
    .unwrap();
}

async fn pair() -> (Arc<HubState>, Arc<HubState>) {
    let hub = || {
        HubState::with_tokens(
            FlockStore::open_in_memory().unwrap(),
            Some("peer".into()),
            Some("admin".into()),
        )
    };
    let (a, b) = (hub(), hub());
    connect(&a, &b).await;
    connect(&b, &a).await;
    (a, b)
}

async fn dispatch(receiver: &Arc<HubState>, sender: &str, request: Value) -> Value {
    handle_federation_rpc(
        receiver,
        true,
        FederationCallerContext {
            verified_node_id: Some(sender),
            ..Default::default()
        },
        "dispatch_message",
        request,
    )
    .await
    .unwrap()
}

async fn send(
    hub: &Arc<HubState>,
    room: &str,
    parent: Option<&str>,
    content: &str,
) -> flock_core::ChatMessage {
    let sent = flock_hub::queue::validate_and_enqueue(
        hub,
        serde_json::from_value(json!({
            "from_peer": "human",
            "room_id": room,
            "targets": [{"peer_id": "other:chatgpt"}],
            "content": content,
            "reply_to": parent,
        }))
        .unwrap(),
    )
    .await
    .unwrap();
    let msg = hub.store.get_message(&sent.message_id).unwrap().unwrap();
    let peer = hub.store.get_peer("other:chatgpt").unwrap().unwrap();
    hub.federation
        .dispatch_message_to_remote(hub, &peer, &msg, &sent.deliveries[0], &msg.content)
        .await
        .unwrap();
    msg
}

fn assert_message_link(
    hub: &HubState,
    remote_hub: &str,
    local: &flock_core::ChatMessage,
    remote: &flock_core::ChatMessage,
) {
    assert_eq!(
        hub.store
            .federation_remote_message_id(remote_hub, &local.id, &local.room_id)
            .unwrap()
            .as_ref(),
        Some(&remote.id)
    );
    assert_eq!(
        hub.store
            .federation_local_message_id(remote_hub, &remote.id, &local.room_id)
            .unwrap()
            .as_ref(),
        Some(&local.id)
    );
}

fn local_test_peer(id: &str) -> PeerProfile {
    PeerProfile {
        id: id.to_string(),
        display_name: id.to_string(),
        aliases: Vec::new(),
        harness_kind: HarnessKind::Remote,
        capabilities: vec!["coding".to_string()],
        description: String::new(),
        endpoint: PeerEndpoint::Local,
        permissions: PeerPermissions {
            dispatch_preference: DispatchPreference::AppFirst,
            allow_new_session: true,
            ..PeerPermissions::default()
        },
    }
}

fn dispatch_body(
    origin_node_id: &str,
    origin_room_id: &str,
    target_peer_id: &str,
    origin_message_id: &str,
    origin_delivery_id: &str,
    content: &str,
) -> Value {
    json!({
        "origin_node_id": origin_node_id,
        "origin_room_id": origin_room_id,
        "target_room_id": null,
        "origin_peer_id": "human",
        "origin_session": null,
        "origin_room_title": "Dual Hub Repro",
        "origin_callback_url": null,
        "origin_callback_token": null,
        "target_peer_id": target_peer_id,
        "session_strategy": SessionStrategy::Auto,
        "content": content,
        "reply_to": null,
        "origin_message_id": origin_message_id,
        "origin_delivery_id": origin_delivery_id,
    })
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Snapshot {
    rooms: Vec<String>,
    messages: Vec<(String, String, String)>,
    deliveries: Vec<(String, String, String)>,
    links: Vec<(String, String, String, String)>,
}

fn snapshot(state: &HubState) -> Snapshot {
    let rooms = state.store.list_rooms().unwrap();
    let mut room_ids: Vec<_> = rooms.iter().map(|r| r.id.clone()).collect();
    room_ids.sort();
    let mut messages = Vec::new();
    let mut links = Vec::new();
    for room in &rooms {
        for message in state.store.list_room_messages(&room.id, 200).unwrap() {
            messages.push((message.id, message.room_id, message.content));
        }
        for link in state.store.find_room_links_by_local(&room.id).unwrap() {
            links.push((
                link.local_room_id,
                link.remote_hub_id,
                link.remote_room_id,
                link.remote_peer_id,
            ));
        }
    }
    messages.sort();
    links.sort();
    let mut deliveries: Vec<_> = state
        .store
        .list_deliveries(None, 500)
        .unwrap()
        .into_iter()
        .map(|d| (d.id, d.message_id, d.target_peer))
        .collect();
    deliveries.sort();
    Snapshot {
        rooms: room_ids,
        messages,
        deliveries,
        links,
    }
}

fn peer_reply(
    origin_room_id: &str,
    remote_room_id: &str,
    remote_peer_id: &str,
    content: &str,
    message: Option<flock_core::ChatMessage>,
    reply_to: Option<String>,
) -> FederationPushEvent {
    FederationPushEvent::PeerReply {
        origin_room_id: origin_room_id.to_string(),
        remote_room_id: remote_room_id.to_string(),
        remote_peer_id: remote_peer_id.to_string(),
        content: content.to_string(),
        from_session: None,
        reply_to,
        message,
        attachments: vec![],
    }
}

#[tokio::test]
async fn authorized_dispatch_and_peer_reply_keep_bidirectional_links() {
    let (a, b) = pair().await;
    let room = a.store.ensure_room(None, None).unwrap();
    let question = send(&a, &room.id, None, "question").await;
    let remote_room = b.store.list_rooms().unwrap().pop().unwrap();
    let received = b
        .store
        .list_room_messages(&remote_room.id, 10)
        .unwrap()
        .pop()
        .unwrap();

    assert_message_link(&a, "other", &question, &received);
    assert_message_link(&b, "other", &received, &question);

    let reply = flock_core::ChatMessage {
        id: "answer-1".into(),
        from_peer: "chatgpt".into(),
        content: "answer".into(),
        reply_to: Some(received.id.clone()),
        ..received.clone()
    };
    b.store.insert_message(&reply).unwrap();
    b.federation
        .mirror_local_message_to_federation(&b, &reply, &Default::default())
        .await;

    let origin_messages = a.store.list_room_messages(&room.id, 10).unwrap();
    assert_eq!(origin_messages.len(), 2);
    let answer = origin_messages.last().unwrap();
    assert_eq!(answer.reply_to.as_deref(), Some(question.id.as_str()));
    assert_message_link(&a, "other", answer, &reply);
    assert_message_link(&b, "other", &reply, answer);

    let followup = send(&a, &room.id, Some(&answer.id), "follow-up").await;
    let remote_followup = b
        .store
        .list_room_messages(&remote_room.id, 10)
        .unwrap()
        .pop()
        .unwrap();
    assert_eq!(remote_followup.reply_to.as_deref(), Some(reply.id.as_str()));
    assert_message_link(&a, "other", &followup, &remote_followup);
}

#[tokio::test]
async fn invalid_federation_contexts_are_denied_without_writes() {
    let (a, b) = pair().await;
    let node_a = a.federation.config_snapshot().await.node_id;
    let room = a.store.ensure_room(None, None).unwrap();
    let question = send(&a, &room.id, None, "linked").await;
    let remote_room = b.store.list_rooms().unwrap().pop().unwrap();
    let received = b
        .store
        .list_room_messages(&remote_room.id, 10)
        .unwrap()
        .pop()
        .unwrap();
    let private_room = a.store.ensure_room(None, Some("private")).unwrap();

    let before_missing = snapshot(&a);
    handle_federation_push_event(
        &a,
        None,
        Some("missing-node"),
        None,
        peer_reply(
            &private_room.id,
            "remote-missing",
            "chatgpt",
            "forged-missing",
            None,
            None,
        ),
    )
    .await
    .unwrap();
    assert_eq!(snapshot(&a), before_missing, "missing mapping wrote local state");

    let before_wrong_node = snapshot(&a);
    handle_federation_push_event(
        &a,
        None,
        Some("wrong-node"),
        None,
        peer_reply(
            &room.id,
            &remote_room.id,
            "chatgpt",
            "forged-wrong-node",
            Some(received.clone()),
            Some(question.id.clone()),
        ),
    )
    .await
    .unwrap();
    assert_eq!(
        snapshot(&a),
        before_wrong_node,
        "wrong verified node wrote local state"
    );

    let before_scope = snapshot(&b);
    let restricted = vec![flock_core::ROOMS_READ.to_string()];
    let error = handle_federation_rpc(
        &b,
        true,
        FederationCallerContext {
            verified_node_id: Some(&node_a),
            scopes: Some(&restricted),
            ..Default::default()
        },
        "dispatch_message",
        dispatch_body(
            &node_a,
            "scope-room",
            "chatgpt",
            "scope-message",
            "scope-delivery",
            "forged-scope",
        ),
    )
    .await
    .unwrap_err();
    assert!(error.to_string().contains("lacks required scope"));
    assert_eq!(snapshot(&b), before_scope, "scope rejection wrote local state");
}

#[tokio::test]
async fn dispatch_replay_target_and_peer_reply_room_rules() {
    let receiver = HubState::new(FlockStore::open_in_memory().unwrap());
    receiver.store.upsert_peer(&local_test_peer("chatgpt")).unwrap();
    receiver
        .store
        .upsert_peer(&local_test_peer("antigravity"))
        .unwrap();
    let node = "node-origin";

    let first = dispatch(
        &receiver,
        node,
        dispatch_body(
            node,
            "origin-room",
            "chatgpt",
            "origin-message-1",
            "origin-delivery-1",
            "same text",
        ),
    )
    .await;
    let room_id = first["remote_room_id"].as_str().unwrap().to_string();
    let first_message_id = first["message_id"].as_str().unwrap().to_string();
    let first_delivery_id = first["remote_delivery_id"].as_str().unwrap().to_string();

    let replay = dispatch(
        &receiver,
        node,
        dispatch_body(
            node,
            "origin-room",
            "chatgpt",
            "origin-message-1",
            "origin-delivery-1",
            "same text",
        ),
    )
    .await;
    assert_eq!(replay["message_id"].as_str(), Some(first_message_id.as_str()));
    assert_eq!(
        replay["remote_delivery_id"].as_str(),
        Some(first_delivery_id.as_str())
    );

    // A matching delivery key cannot authorize adding a new room member.
    let before = snapshot(&receiver);
    let denied = handle_federation_rpc(
        &receiver,
        true,
        FederationCallerContext { verified_node_id: Some(node), ..Default::default() },
        "dispatch_message",
        dispatch_body(node, "origin-room", "antigravity", "origin-message-1",
            "origin-delivery-2", "same text"),
    ).await.unwrap_err();
    assert!(matches!(denied, flock_core::FlockError::PermissionDenied(_)));
    assert_eq!(snapshot(&receiver), before);
    receiver.store.add_room_members(&room_id, &["antigravity".into()]).unwrap();
    let second_target = dispatch(
        &receiver,
        node,
        dispatch_body(
            node,
            "origin-room",
            "antigravity",
            "origin-message-1",
            "origin-delivery-2",
            "same text",
        ),
    )
    .await;
    assert_eq!(second_target["remote_room_id"].as_str(), Some(room_id.as_str()));
    assert_eq!(second_target["message_id"].as_str(), Some(first_message_id.as_str()));
    assert_ne!(
        second_target["remote_delivery_id"].as_str(),
        Some(first_delivery_id.as_str())
    );

    let new_message = dispatch(
        &receiver,
        node,
        dispatch_body(
            node,
            "origin-room",
            "chatgpt",
            "origin-message-2",
            "origin-delivery-3",
            "same text",
        ),
    )
    .await;
    assert_eq!(new_message["remote_room_id"].as_str(), Some(room_id.as_str()));
    assert_ne!(new_message["message_id"].as_str(), Some(first_message_id.as_str()));
    assert_eq!(
        receiver.store.list_room_messages(&room_id, 20).unwrap().len(),
        2
    );
    assert_eq!(receiver.store.list_deliveries(None, 20).unwrap().len(), 3);

    let before_wrong_room = snapshot(&receiver);
    let wrong_remote_message = flock_core::ChatMessage {
        id: "remote-reply-1".into(),
        room_id: "wrong-remote-room".into(),
        from_peer: "chatgpt".into(),
        from_session: None,
        content: "wrong room".into(),
        reply_to: Some(first_message_id),
        hop_count: 0,
        attachments: vec![],
        created_at: now_unix_ms(),
        token_usage: None,
    };
    let wrong_reply = handle_federation_push_event(
        &receiver,
        None,
        Some(node),
        None,
        peer_reply(
            &room_id,
            "wrong-remote-room",
            "chatgpt",
            "wrong room",
            Some(wrong_remote_message),
            None,
        ),
    )
    .await
    .unwrap_err();
    assert!(matches!(wrong_reply, flock_core::FlockError::PermissionDenied(_)));
    assert_eq!(
        snapshot(&receiver),
        before_wrong_room,
        "PeerReply with a mismatched remote room changed local state"
    );
}

async fn callback_server() -> (String, UnboundedReceiver<Value>) {
    async fn capture(
        AxumState(tx): AxumState<UnboundedSender<Value>>,
        Json(payload): Json<Value>,
    ) -> Json<Value> {
        let _ = tx.send(payload);
        Json(json!({"ok": true}))
    }

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let (tx, rx) = unbounded_channel();
    let app = Router::new()
        .route("/api/v1/federation/push", post(capture))
        .with_state(tx);
    tokio::spawn(async move {
        axum::serve(listener, app.into_make_service()).await.unwrap();
    });
    (url, rx)
}

async fn take_push(rx: &mut UnboundedReceiver<Value>) -> Option<Value> {
    tokio::time::timeout(Duration::from_millis(250), rx.recv())
        .await
        .ok()
        .flatten()
}

fn inbound_task(
    task_id: &str,
    room_id: &str,
    session_id: &str,
    callback_url: &str,
    created_at: i64,
) -> FederationInboundTask {
    FederationInboundTask {
        task_id: task_id.to_string(),
        origin_node_id: "origin-node".into(),
        origin_goal_id: "origin-goal".into(),
        origin_room_id: format!("origin-{room_id}"),
        origin_callback_url: Some(callback_url.to_string()),
        origin_callback_token: None,
        remote_peer_id: "worker".into(),
        local_room_id: room_id.to_string(),
        worker_session_id: Some(session_id.to_string()),
        workspace_path: None,
        verify_cmd: None,
        awaiting_input: false,
        created_at,
    }
}

#[tokio::test]
async fn inbound_turn_completion_requires_session_and_room_binding() {
    let (callback_url, mut pushed) = callback_server().await;
    let state = HubState::new(FlockStore::open_in_memory().unwrap());
    state
        .store
        .upsert_remote_hub(&RemoteHubRecord {
            id: "origin-hub".into(),
            remote_node_id: Some("origin-node".into()),
            display_name: "Origin".into(),
            os: None,
            url: callback_url.clone(),
            fallback_urls: vec![],
            auth_token: "unused".into(),
            peer_prefix: "origin".into(),
            mode: RemoteHubMode::Paired,
            enabled: true,
            auto_sync_peers: false,
            exposed_remote_peers: None,
            last_seen_at: None,
            last_error: None,
            created_at: 1,
            updated_at: 1,
        })
        .unwrap();
    for room_id in ["room-a", "room-b", "room-c"] {
        state.store.ensure_room(Some(room_id), Some(room_id)).unwrap();
    }
    let now = now_unix_ms();
    for (offset, task) in [
        inbound_task("inbound-a", "room-a", "session-a", &callback_url, now),
        inbound_task("inbound-b", "room-b", "session-b", &callback_url, now + 1),
        inbound_task("inbound-c", "room-c", "session-c", &callback_url, now + 2),
    ]
    .into_iter()
    .enumerate()
    {
        let _ = offset;
        state.store.upsert_federation_inbound_task(&task).unwrap();
    }

    let wrong_lookup = state
        .store
        .find_federation_inbound_task_by_worker_session("worker", "wrong-session", Some("room-a"))
        .unwrap();
    let fallback_lookup = state
        .store
        .find_federation_inbound_task_by_worker_session("worker", "session-b", Some("missing-room"))
        .unwrap();

    on_session_turn_completed(
        state.clone(),
        "worker",
        "wrong-session",
        Some("room-a"),
        "wrong same-room completion",
    )
    .await;
    let wrong_event = take_push(&mut pushed).await;

    on_session_turn_completed(
        state.clone(),
        "worker",
        "session-b",
        Some("missing-room"),
        "wrong cross-room completion",
    )
    .await;
    let cross_room_event = take_push(&mut pushed).await;

    on_session_turn_completed(
        state.clone(),
        "worker",
        "session-c",
        Some("room-c"),
        "valid completion",
    )
    .await;
    let valid_event = take_push(&mut pushed).await;

    assert!(
        wrong_lookup.is_none(),
        "room-scoped inbound lookup ignored worker_session_id"
    );
    assert!(
        fallback_lookup.is_none(),
        "session fallback ignored local_room_id"
    );
    assert!(
        wrong_event.is_none(),
        "wrong session in the right room emitted a completion callback"
    );
    assert!(
        cross_room_event.is_none(),
        "right session in the wrong room emitted a completion callback"
    );
    assert_eq!(
        valid_event
            .as_ref()
            .and_then(|event| event.get("task_id"))
            .and_then(Value::as_str),
        Some("inbound-c")
    );
}

#[tokio::test]
async fn retry_rebind_fences_old_federated_callbacks() {
    let (origin, _worker) = pair().await;
    let workspace = tempfile::tempdir().unwrap();
    let detail = validate_and_create_goal(
        &origin,
        &CallerIdentity::Human,
        CreateGoalRequest {
            title: "Federated retry".into(),
            description: "Fence stale callbacks".into(),
            acceptance: None,
            workspace_path: workspace.path().to_string_lossy().into_owned(),
            from_peer: None,
            from_session: None,
            callback_mode: None,
            lease_timeout_secs: Some(60),
            parent_goal_id: None,
            parent_task_id: None,
            tasks: vec![GoalTaskInput {
                loop_config: None,
                key: "work".into(),
                title: "Work".into(),
                instruction: "Do work".into(),
                assignee_peer: "other:chatgpt".into(),
                blocked_by: vec![],
                workspace_path: None,
                projection: None,
                lock_key: None,
                verify_cmd: None,
                model: None,
            }],
        },
    )
    .await
    .unwrap();
    let first = origin
        .store
        .claim_next_ready_tasks(now_unix_ms(), 1)
        .unwrap()
        .pop()
        .unwrap()
        .1;
    let first_dispatch_id = first.id.clone();
    origin
        .store
        .record_attempt_binding(
            &first.id,
            Some(first.attempt),
            Some("old-session"),
            Some("old-message"),
            Some(&first_dispatch_id),
        )
        .unwrap()
        .unwrap();
    handle_task_report(
        &origin,
        &CallerIdentity::Peer("other:chatgpt".into()),
        &first.id,
        GoalTaskReportRequest {
            handoff: None,
            status: GoalTaskStatus::Failed,
            summary: Some("old failed".into()),
            question: None,
            session_id: Some("old-session".into()),
            from_peer: None,
        },
    )
    .await
    .unwrap();
    handle_goal_control(
        &origin,
        &CallerIdentity::Human,
        &detail.goal.id,
        GoalControlRequest {
            action: "retry".into(),
            task_id: Some(first.id.clone()),
            text: None,
            from_peer: None,
        },
    )
    .await
    .unwrap();
    let second = origin
        .store
        .claim_next_ready_tasks(now_unix_ms(), 1)
        .unwrap()
        .pop()
        .unwrap()
        .1;
    assert_eq!(second.attempt, first.attempt + 1);
    let second_dispatch_id = format!("{}-attempt-{}", second.id, second.attempt);
    origin
        .store
        .record_attempt_binding(
            &second.id,
            Some(second.attempt),
            Some("new-session"),
            Some("new-message"),
            Some(&second_dispatch_id),
        )
        .unwrap()
        .unwrap();
    let before_late = origin.store.get_goal_detail(&detail.goal.id).unwrap().unwrap();

    flock_hub::goal::handle_remote_task_report(
        &origin,
        &first_dispatch_id,
        GoalTaskStatus::Done,
        Some("stale success".into()),
        None,
        None,
        Some("old-session".into()),
    )
    .await
    .unwrap();
    flock_hub::goal::handle_remote_task_turn_finished(
        &origin,
        &first_dispatch_id,
        Some("old-session"),
        None,
        Some("stale failure"),
    )
    .await;
    assert_eq!(
        origin.store.get_goal_detail(&detail.goal.id).unwrap().unwrap(),
        before_late,
        "old attempt callback changed the rebound attempt"
    );

    flock_hub::goal::handle_remote_task_report(
        &origin,
        &second_dispatch_id,
        GoalTaskStatus::Done,
        Some("current success".into()),
        None,
        None,
        Some("new-session".into()),
    )
    .await
    .unwrap();
    let completed = origin.store.get_goal_detail(&detail.goal.id).unwrap().unwrap();
    assert_eq!(completed.goal.status, flock_core::GoalStatus::Completed);
    assert_eq!(completed.tasks[0].attempt, second.attempt);
    assert_eq!(completed.tasks[0].worker_session_id.as_deref(), Some("new-session"));
    assert_eq!(completed.tasks[0].summary.as_deref(), Some("current success"));
}
