use axum::{Json, Router, routing::post};
use flock_core::{
    ChatMessage, FEDERATION_HISTORY_BYTES, FEDERATION_HISTORY_ID_PREFIX, FEDERATION_HISTORY_LIMIT,
    FederationDispatchRequest, FederationFrame, FederationHistoryMessage, FederationPushEvent,
    FederationRoomLink, RemoteHubMode, RemoteHubRecord, StreamDeltaKind, StreamDeltaPayload,
    UpdateFederationConfigRequest, WsUiEvent, generate_federation_token, now_unix_ms,
};
use flock_hub::{
    HubState,
    federation::{FederationCallerContext, handle_federation_push_event, handle_federation_rpc},
    federation_room_sync::{
        BOUNDARY_CAPABILITY, CHANNELS_CAPABILITY, ChannelPublication, MAIN_CHANNEL_ID, RoomSummary,
        RoomSync, UNMATCHED_MESSAGE_ID,
    },
};
use flock_store::FlockStore;
use futures_util::{SinkExt, StreamExt};
use serde_json::{Value, json};
use std::{
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};
use tokio::{
    net::{TcpListener, TcpStream},
    time::timeout,
};
use tokio_tungstenite::{
    MaybeTlsStream, WebSocketStream, connect_async,
    tungstenite::{Message, client::IntoClientRequest},
};

fn hub() -> Arc<HubState> {
    HubState::with_tokens(
        FlockStore::open_in_memory().unwrap(),
        Some(generate_federation_token()),
        Some(generate_federation_token()),
    )
}

fn request(node: &str, mid: &str, did: &str) -> Value {
    json!({
        "origin_node_id":node, "origin_room_id":"there", "origin_peer_id":"human",
        "origin_message_id":mid, "origin_delivery_id":did,
        "target_peer_id":"chatgpt", "content":"live question"
    })
}

async fn dispatch(receiver: &Arc<HubState>, node: &str, body: Value) -> flock_core::Result<Value> {
    handle_federation_rpc(
        receiver,
        true,
        FederationCallerContext {
            verified_node_id: Some(node),
            ..Default::default()
        },
        "dispatch_message",
        body,
    )
    .await
}

fn message(room: &str, id: &str, text: &str) -> ChatMessage {
    ChatMessage {
        id: id.into(),
        room_id: room.into(),
        from_peer: "human".into(),
        content: text.into(),
        from_session: Some("local-session".into()),
        created_at: 1,
        hop_count: 0,
        reply_to: None,
        attachments: vec![],
        token_usage: None,
    }
}

fn remote(id: &str, node: &str, url: &str, token: String) -> RemoteHubRecord {
    RemoteHubRecord {
        id: id.into(),
        display_name: id.into(),
        remote_node_id: Some(node.into()),
        peer_prefix: id.into(),
        mode: RemoteHubMode::Paired,
        url: url.into(),
        auth_token: token,
        os: None,
        fallback_urls: vec![],
        enabled: true,
        auto_sync_peers: false,
        exposed_remote_peers: None,
        last_seen_at: None,
        last_error: None,
        created_at: 1,
        updated_at: 1,
    }
}

fn link(state: &HubState, room: &str, hub: &RemoteHubRecord) {
    state.store.upsert_remote_hub(hub).unwrap();
    state
        .store
        .upsert_federation_room_link(&FederationRoomLink {
            local_room_id: room.into(),
            remote_hub_id: hub.id.clone(),
            remote_room_id: "there".into(),
            remote_peer_id: "chatgpt".into(),
            local_peer_id: "human".into(),
            origin_token_id: None,
            verified_node_id: hub.remote_node_id.clone(),
            updated_at: 1,
        })
        .unwrap();
}

fn delta(id: &str, kind: StreamDeltaKind) -> StreamDeltaPayload {
    StreamDeltaPayload {
        peer_id: "chatgpt".into(),
        session_id: "one-session".into(),
        room_id: Some("there".into()),
        message_id: Some(id.into()),
        kind,
        delta: String::new(),
        call_id: Some("call-1".into()),
        tool_name: None,
        tool_input: None,
        tool_output: None,
        is_error: None,
    }
}

async fn receive_delta(
    state: &Arc<HubState>,
    source: &str,
    room: &str,
    id: &str,
    kind: StreamDeltaKind,
) -> String {
    receive_frame(state, source, room, None, delta(id, kind)).await
}

async fn receive_frame(
    state: &Arc<HubState>,
    source: &str,
    room: &str,
    origin_delivery_id: Option<String>,
    frame: StreamDeltaPayload,
) -> String {
    let kind = frame.kind;
    let mut rx = state.ui_tx.subscribe();
    handle_federation_push_event(
        state,
        Some(source),
        None,
        None,
        FederationPushEvent::StreamDelta {
            origin_room_id: room.into(),
            remote_peer_id: "chatgpt".into(),
            origin_delivery_id,
            delta: frame,
        },
    )
    .await
    .unwrap();
    let WsUiEvent::StreamDelta(d) = rx.try_recv().unwrap() else {
        panic!("missing stream frame")
    };
    assert_eq!(d.room_id.as_deref(), Some(room));
    assert_eq!(d.kind, kind);
    assert_eq!(d.call_id.as_deref(), Some("call-1"));
    d.message_id.unwrap()
}

#[tokio::test]
async fn late_tool_result_stays_on_its_own_turn_even_after_reply_and_next_question() {
    let state = hub();
    let room = state.store.ensure_room(None, None).unwrap().id;
    let a = remote(
        "a",
        "node-a",
        "http://127.0.0.1:1",
        generate_federation_token(),
    );
    link(&state, &room, &a);
    state
        .store
        .set_room_members(&room, &["a:chatgpt".into()])
        .unwrap();
    state
        .store
        .insert_message(&message(&room, "first", "question one"))
        .unwrap();
    state
        .store
        .link_federation_message("a", "m1", "first", &room)
        .unwrap();
    assert_eq!(
        receive_delta(&state, "a", &room, "m1", StreamDeltaKind::ToolCall).await,
        "first"
    );
    let mut reply = message("there", "answer", "remote answer");
    reply.from_peer = "chatgpt".into();
    reply.from_session = Some("one-session".into());
    reply.reply_to = Some("m1".into());
    handle_federation_push_event(
        &state,
        Some("a"),
        None,
        None,
        FederationPushEvent::PeerReply {
            origin_room_id: room.clone(),
            remote_room_id: "there".into(),
            remote_peer_id: reply.from_peer.clone(),
            content: reply.content.clone(),
            from_session: reply.from_session.clone(),
            reply_to: reply.reply_to.clone(),
            message: Some(reply),
            attachments: vec![],
        },
    )
    .await
    .unwrap();
    assert_eq!(state.store.list_room_messages(&room, 10).unwrap().len(), 2);
    state
        .store
        .insert_message(&message(&room, "second", "question two"))
        .unwrap();
    assert_eq!(
        receive_delta(&state, "a", &room, "m2", StreamDeltaKind::Text).await,
        UNMATCHED_MESSAGE_ID
    );
    state
        .store
        .link_federation_message("a", "m2", "second", &room)
        .unwrap();
    assert_eq!(
        receive_delta(&state, "a", &room, "m2", StreamDeltaKind::Text).await,
        "second"
    );
    assert_eq!(
        receive_delta(&state, "a", &room, "m1", StreamDeltaKind::ToolResult).await,
        "first"
    );
}

#[tokio::test]
async fn early_and_replayed_replies_only_confirm_the_persisted_source_turn() {
    use flock_core::{DeliveryRecord, DeliveryStatus};
    let state = hub();
    let store = &state.store;
    let a = remote(
        "a",
        "node-a",
        "http://127.0.0.1:1",
        generate_federation_token(),
    );
    store.ensure_room(Some("r"), None).unwrap();
    store.set_room_members("r", &["a:chatgpt".into()]).unwrap();
    store.upsert_remote_hub(&a).unwrap();
    for (id, attempts) in [
        ("first", 1),
        ("early", 1),
        ("prior", 1),
        ("unrelated", 1),
        ("retried", 2),
        ("retried-ack", 2),
        ("legacy-ack", 1),
        ("reserved", 0),
    ] {
        let mut route: DeliveryRecord = serde_json::from_value(json!({
            "id":id, "message_id":id, "room_id":"r", "from_peer":"human",
            "target_peer":"a:chatgpt","target_session":"C2","attempts":attempts,
            "session_strategy":{"kind":"existing","session_id":"C2"},
            "status":"dispatched","created_at":1,"updated_at":1
        }))
        .unwrap();
        if id.ends_with("-ack") {
            route.status = DeliveryStatus::Delivered;
            route.delivered_at = Some(1);
            if id == "legacy-ack" {
                route.target_session = None;
            }
        }
        store
            .publish_federated_message(Some(&message("r", id, id)), None, &[route], None)
            .unwrap();
    }
    let reply = |id: &str, parent: &str, session: Option<&str>| FederationPushEvent::PeerReply {
        origin_room_id: "r".into(),
        remote_room_id: "there".into(),
        remote_peer_id: "chatgpt".into(),
        content: "answer".into(),
        from_session: session.map(str::to_owned),
        reply_to: Some(parent.into()),
        message: Some(message("there", id, "answer")),
        attachments: vec![],
    };
    let push = |event| handle_federation_push_event(&state, Some("a"), None, None, event);
    let route = |id| store.get_delivery(id).unwrap().unwrap();
    push(reply("unlinked", "first", Some("C2"))).await.unwrap();
    assert_eq!(route("first").status, DeliveryStatus::Dispatched);
    let mut worker = store.get_peer("dsh").unwrap().unwrap();
    worker.id = "a:chatgpt".into();
    worker.aliases.clear();
    worker.endpoint = flock_core::PeerEndpoint::Remote {
        url: a.url.clone(),
        auth_ref: None,
        remote_hub_id: Some(a.id.clone()),
        remote_peer_id: Some("chatgpt".into()),
        remote_harness_kind: None,
    };
    store.upsert_peer(&worker).unwrap();
    push(reply("first-answer", "first", Some("C2")))
        .await
        .unwrap();
    assert_eq!(route("first").status, DeliveryStatus::Delivered);
    assert!(store.find_room_links_by_local("r").unwrap().is_empty());
    link(&state, "r", &a);
    for _ in 0..2 {
        push(reply("ambiguous-ack", "retried-ack", Some("C2")))
            .await
            .unwrap();
        push(reply("legacy-wrong", "legacy-ack", Some("C1")))
            .await
            .unwrap();
    }
    let outcomes = || {
        store
            .room_request_outcomes("r", &["retried-ack", "legacy-ack"])
            .unwrap()
    };
    assert_eq!(outcomes()["retried-ack"].status, "unconfirmed");
    assert_eq!(outcomes()["legacy-ack"].status, "pending_answer");
    assert_eq!(route("legacy-ack").target_session, None);
    for _ in 0..2 {
        push(reply("legacy-right", "legacy-ack", Some("C2")))
            .await
            .unwrap();
    }
    assert_eq!(route("legacy-ack").target_session.as_deref(), Some("C2"));
    assert_eq!(route("legacy-ack").remote_delivery_id, None);
    assert_eq!(outcomes()["legacy-ack"].status, "delivered");
    for (remote, count) in [("ambiguous-ack", 0), ("legacy-wrong", 0), ("legacy-right", 1)] {
        let local = store
            .federation_local_message_id("a", remote, "r")
            .unwrap()
            .unwrap();
        assert_eq!(store.list_deliveries_for_message(&local).unwrap().len(), count);
    }
    for (id, parent, session) in [
        ("none", "early", None),
        ("wrong", "early", Some("C1")),
        ("ambiguous", "retried", Some("C2")),
        ("unstarted", "reserved", Some("C2")),
    ] {
        push(reply(id, parent, session)).await.unwrap();
        assert_eq!(route(parent).status, DeliveryStatus::Dispatched);
        let local = store
            .federation_local_message_id("a", id, "r")
            .unwrap()
            .unwrap();
        assert!(
            store
                .list_deliveries_for_message(&local)
                .unwrap()
                .is_empty()
        );
    }
    push(reply("answer", "early", Some("C2"))).await.unwrap();
    let early = route("early");
    assert_eq!(early.status, DeliveryStatus::Delivered);
    assert_eq!(early.remote_delivery_id, None);
    assert_eq!(early.remote_status, Some(DeliveryStatus::Delivered));
    assert!(
        store
            .apply_remote_delivery_status(
                "early",
                "late-rpc",
                DeliveryStatus::Queued,
                Some("C2"),
                None,
                None
            )
            .unwrap()
            .is_none()
    );
    assert_eq!(route("early"), early);
    let local = store
        .federation_local_message_id("a", "answer", "r")
        .unwrap()
        .unwrap();
    let delivery = store.list_deliveries_for_message(&local).unwrap();
    assert_eq!(delivery.len(), 1);
    assert_eq!(delivery[0].target_peer, "human");
    // Simulate an older transaction which committed the reply and mapping
    // before the acknowledgement. A forged retry parent cannot redirect it.
    let mut persisted = message("r", "persisted", "answer");
    persisted.from_peer = "a:chatgpt".into();
    persisted.from_session = Some("C2".into());
    persisted.reply_to = Some("prior".into());
    store
        .publish_federated_message(Some(&persisted), Some(("a", "old")), &[], None)
        .unwrap();
    assert_eq!(route("prior").status, DeliveryStatus::Dispatched);
    let count = store.list_room_messages("r", 40).unwrap().len();
    push(reply("old", "unrelated", Some("C1"))).await.unwrap();
    let prior = route("prior");
    assert_eq!(prior.status, DeliveryStatus::Delivered);
    push(reply("old", "unrelated", Some("C2"))).await.unwrap();
    assert_eq!(route("prior"), prior);
    assert_eq!(route("unrelated").status, DeliveryStatus::Dispatched);
    assert_eq!(store.list_room_messages("r", 40).unwrap().len(), count);
}

#[tokio::test]
async fn replies_and_receipts_cannot_ack_other_turns_or_rehome_a_subset_message() {
    use flock_core::{DeliveryRecord, DeliveryStatus, RoomChannelKey};
    let state = hub();
    let store = &state.store;
    let a = remote(
        "a",
        "node-a",
        "http://127.0.0.1:1",
        generate_federation_token(),
    );
    for room in ["r", "s"] {
        store.ensure_room(Some(room), None).unwrap();
        store.set_room_members(room, &["a:chatgpt".into()]).unwrap();
        link(&state, room, &a);
    }
    for id in ["one", "two"] {
        let route: DeliveryRecord = serde_json::from_value(json!({
            "id":id, "message_id":id, "room_id":"r", "from_peer":"human",
            "target_peer":"a:chatgpt","target_session":"C2","attempts":1,
            "session_strategy":{"kind":"existing","session_id":"C2"},
            "remote_delivery_id":format!("remote-{id}"),"status":"remote_waiting",
            "created_at":1,"updated_at":1
        }))
        .unwrap();
        store
            .insert_message_and_deliveries(&message("r", id, id), &[route])
            .unwrap();
    }
    let push = |event| handle_federation_push_event(&state, Some("a"), None, None, event);
    let receipt = |room: &str, peer: &str, did: &str| FederationPushEvent::DeliveryStatusChanged {
        origin_room_id: room.into(),
        origin_delivery_id: "two".into(),
        remote_delivery_id: did.into(),
        remote_peer_id: peer.into(),
        status: DeliveryStatus::Delivered,
        target_session: Some("C2".into()),
        wait_reason: None,
        last_error: None,
    };
    let status = |id| store.get_delivery(id).unwrap().unwrap().status;
    let mut wrong_session = receipt("r", "chatgpt", "remote-two");
    if let FederationPushEvent::DeliveryStatusChanged { target_session, .. } = &mut wrong_session {
        *target_session = Some("C1".into());
    }
    push(wrong_session).await.unwrap();
    assert_eq!(status("two"), DeliveryStatus::RemoteWaiting);
    for (room, peer, did) in [
        ("s", "chatgpt", "remote-two"),
        ("r", "other", "remote-two"),
        ("r", "chatgpt", "remote-one"),
    ] {
        push(receipt(room, peer, did)).await.unwrap();
        assert_eq!(status("two"), DeliveryStatus::RemoteWaiting);
    }
    let reply = |sid: &str, parent: Option<&str>| FederationPushEvent::PeerReply {
        origin_room_id: "r".into(),
        remote_room_id: "there".into(),
        remote_peer_id: "chatgpt".into(),
        content: "answer".into(),
        from_session: Some(sid.into()),
        reply_to: parent.map(str::to_owned),
        message: None,
        attachments: vec![],
    };
    push(reply("C2", None)).await.unwrap();
    push(reply("C1", Some("one"))).await.unwrap();
    assert_eq!(status("one"), DeliveryStatus::RemoteWaiting);
    push(reply("C2", Some("one"))).await.unwrap();
    assert_eq!(status("one"), DeliveryStatus::Delivered);
    assert_eq!(status("two"), DeliveryStatus::RemoteWaiting);
    push(receipt("r", "chatgpt", "remote-two")).await.unwrap();
    assert_eq!(status("two"), DeliveryStatus::Delivered);

    let key = RoomChannelKey::new(&[
        ("local".into(), "pi".into()),
        ("local".into(), "dsh".into()),
    ])
    .unwrap();
    let subset = store
        .ensure_room_channel(
            "r",
            &key,
            "subset",
            "pi",
            flock_store::RoomChannelRole::Authority,
            None,
        )
        .unwrap();
    store
        .insert_message_in_channel(&message("r", "child", "local"), &subset.channel_id)
        .unwrap();
    let count = store.list_room_messages("r", 20).unwrap().len();
    assert!(push(reply("C2", Some("child"))).await.is_err());
    assert_eq!(store.list_room_messages("r", 20).unwrap().len(), count);
    store
        .link_federation_message("a", "child-remote", "child", "r")
        .unwrap();
    let mut rx = state.ui_tx.subscribe();
    let mut legacy = delta("child-remote", StreamDeltaKind::Text);
    legacy.message_id = None;
    assert!(
        push(FederationPushEvent::StreamDelta {
            origin_delivery_id: None,
            origin_room_id: "r".into(),
            remote_peer_id: "chatgpt".into(),
            delta: legacy,
        })
        .await
        .is_err()
    );
    assert!(
        push(FederationPushEvent::StreamDelta {
            origin_delivery_id: None,
            origin_room_id: "r".into(),
            remote_peer_id: "chatgpt".into(),
            delta: delta("child-remote", StreamDeltaKind::Text),
        })
        .await
        .is_err()
    );
    assert!(rx.try_recv().is_err());
}

#[test]
fn a_stream_hint_is_only_emitted_to_the_correct_room_and_adapter() {
    let state = hub();
    let store = &state.store;
    store.ensure_room(Some("r"), None).unwrap();
    let route = serde_json::from_value(json!({
        "id":"local-route", "message_id":"incoming", "room_id":"r", "from_peer":"human",
        "target_peer":"chatgpt", "target_session":"one-session", "attempts":1,
        "session_strategy":{"kind":"existing","session_id":"one-session"},
        "status":"dispatched", "created_at":1, "updated_at":1
    }))
    .unwrap();
    store
        .publish_federated_message(
            Some(&message("r", "incoming", "hello")),
            Some(("a", "question")),
            &[route],
            Some(("a", "source-route", "other-room")),
        )
        .unwrap();
    let hint = |worker, hub, room| {
        store
            .stream_origin_delivery("incoming", worker, hub, room)
            .unwrap()
    };
    assert_eq!(
        hint("chatgpt", "a", "other-room").as_deref(),
        Some("source-route")
    );
    assert!(hint("dsh", "a", "other-room").is_none());
    assert!(hint("chatgpt", "b", "other-room").is_none());
    assert!(hint("chatgpt", "a", "r").is_none());
}

#[tokio::test]
async fn early_streams_require_a_matching_dispatched_delivery_before_ack() {
    let state = hub();
    let store = &state.store;
    let a = remote(
        "a",
        "node-a",
        "http://127.0.0.1:1",
        generate_federation_token(),
    );
    let b = remote(
        "b",
        "node-b",
        "http://127.0.0.1:2",
        generate_federation_token(),
    );
    store.ensure_room(Some("r"), None).unwrap();
    store
        .set_room_members("r", &["a:chatgpt".into(), "b:chatgpt".into()])
        .unwrap();
    link(&state, "r", &a);
    link(&state, "r", &b);
    let mut worker = store.get_peer("dsh").unwrap().unwrap();
    worker.id = "a:chatgpt".into();
    worker.aliases.clear();
    worker.endpoint = flock_core::PeerEndpoint::Remote {
        url: a.url.clone(),
        auth_ref: None,
        remote_hub_id: Some(a.id.clone()),
        remote_peer_id: Some("chatgpt".into()),
        remote_harness_kind: None,
    };
    store.upsert_peer(&worker).unwrap();
    for (id, attempts) in [("first", 1), ("next", 1), ("retry", 2)] {
        let route = serde_json::from_value(json!({
            "id":format!("delivery-{id}"), "message_id":id, "room_id":"r", "from_peer":"human",
            "target_peer":"a:chatgpt", "target_session":"one-session", "attempts":attempts,
            "session_strategy":{"kind":"existing","session_id":"one-session"},
            "status":"dispatched", "created_at":1, "updated_at":1
        }))
        .unwrap();
        store
            .publish_federated_message(Some(&message("r", id, id)), None, &[route], None)
            .unwrap();
        let frame = delta(&format!("remote-{id}"), StreamDeltaKind::Text);
        let hint = Some(format!("delivery-{id}"));
        assert_eq!(
            receive_frame(&state, "b", "r", hint.clone(), frame.clone()).await,
            UNMATCHED_MESSAGE_ID
        );
        let mut wrong_session = frame.clone();
        wrong_session.session_id = "other".into();
        assert_eq!(
            receive_frame(&state, "a", "r", hint.clone(), wrong_session).await,
            UNMATCHED_MESSAGE_ID
        );
        let expected = if attempts == 1 {
            id
        } else {
            UNMATCHED_MESSAGE_ID
        };
        assert_eq!(
            receive_frame(&state, "a", "r", hint, frame.clone()).await,
            expected
        );
        assert!(
            store
                .federation_remote_message_id("a", id, "r")
                .unwrap()
                .is_none()
        );
        store
            .link_federation_message("a", frame.message_id.as_deref().unwrap(), id, "r")
            .unwrap();
        assert_eq!(receive_frame(&state, "a", "r", None, frame).await, id);
    }
}

#[tokio::test]
async fn delta_ids_are_scoped_to_the_authenticated_source_and_local_room() {
    let state = hub();
    let r = state.store.ensure_room(None, None).unwrap().id;
    let other = state.store.ensure_room(None, None).unwrap().id;
    for name in ["a", "b"] {
        let peer = remote(
            name,
            &format!("node-{name}"),
            "http://127.0.0.1:1",
            generate_federation_token(),
        );
        link(&state, &r, &peer);
        link(&state, &other, &peer);
        state
            .store
            .insert_message(&message(&r, name, "local"))
            .unwrap();
        if name == "b" {
            assert_eq!(
                receive_delta(&state, "b", &r, "shared", StreamDeltaKind::Text).await,
                UNMATCHED_MESSAGE_ID
            );
        }
        state
            .store
            .link_federation_message(name, "shared", name, &r)
            .unwrap();
        assert_eq!(
            receive_delta(&state, name, &r, "shared", StreamDeltaKind::Text).await,
            name
        );
        assert_eq!(
            receive_delta(&state, name, &other, "shared", StreamDeltaKind::Text).await,
            UNMATCHED_MESSAGE_ID
        );
    }
    // Neither a local message id nor a foreign id is a fallback lookup key.
    assert_eq!(
        receive_delta(&state, "b", &r, "a", StreamDeltaKind::Text).await,
        UNMATCHED_MESSAGE_ID
    );
}

#[tokio::test]
async fn delivery_only_replay_and_conflicting_retries_cannot_inject_twice() {
    let state = hub();
    let mut body = request("origin", "m", "d");
    body.as_object_mut().unwrap().remove("origin_message_id");
    let (a, b) = tokio::join!(
        dispatch(&state, "origin", body.clone()),
        dispatch(&state, "origin", body.clone())
    );
    let first = a.unwrap();
    assert_eq!(
        first["remote_delivery_id"],
        b.unwrap()["remote_delivery_id"]
    );
    assert!(
        dispatch(&state, "origin", request("origin", "different", "d"))
            .await
            .is_err()
    );
    body["target_peer_id"] = json!("antigravity");
    assert!(dispatch(&state, "origin", body).await.is_err());
    assert_eq!(state.store.list_deliveries(None, 10).unwrap().len(), 1);
    let other = dispatch(&state, "another", request("another", "different", "d"))
        .await
        .unwrap();
    assert_ne!(other["remote_delivery_id"], first["remote_delivery_id"]);
    assert_eq!(state.store.list_deliveries(None, 10).unwrap().len(), 2);
}

fn history() -> Value {
    json!([
        {"id":"h1","from_peer":"human","content":"first context","created_at":1},
        {"id":"h2","from_peer":"pi","content":"second context","created_at":2,"reply_to":"h1"}
    ])
}

#[tokio::test]
async fn first_dispatch_imports_only_read_only_context_and_replays_do_not_append() {
    let state = hub();
    let mut req = request("a", "live", "delivery");
    req["initial_history"] = history();
    req["reply_to"] = json!("h2");
    let first = dispatch(&state, "a", req.clone()).await.unwrap();
    let room = first["remote_room_id"].as_str().unwrap();
    let replay = dispatch(&state, "a", req.clone()).await.unwrap();
    assert_eq!(first["remote_delivery_id"], replay["remote_delivery_id"]);
    let rows = state.store.list_room_messages(room, 20).unwrap();
    assert_eq!(rows.len(), 3);
    for (row, id) in rows.iter().zip(["h1", "h2"]) {
        assert!(row.id.starts_with(FEDERATION_HISTORY_ID_PREFIX));
        assert!(row.from_peer.starts_with("remote:"));
        assert!(row.from_session.is_none() && row.attachments.is_empty());
        assert_eq!(
            state
                .store
                .federation_local_message_id("a", id, room)
                .unwrap()
                .as_ref(),
            Some(&row.id)
        );
    }
    assert_eq!(rows[1].reply_to.as_ref(), Some(&rows[0].id));
    assert_eq!(rows[2].reply_to.as_ref(), Some(&rows[1].id));
    let deliveries = state.store.list_deliveries(None, 20).unwrap();
    assert_eq!(deliveries.len(), 1);
    assert_eq!(deliveries[0].message_id, rows[2].id);
    for peer in [None, Some("pi")] {
        let wait = state
            .hub_inbox
            .wait_room_messages(&state.store, room, peer, None, Some(&rows[0].id), 1)
            .await
            .unwrap();
        assert_eq!(wait.messages, rows[2..]);
    }
    assert!(
        dispatch(&state, "a", request("a", "h1", "injection"))
            .await
            .is_err()
    );
    let mut later = request("a", "next", "next-delivery");
    later["initial_history"] = history();
    later["initial_history"][1]["id"] = json!("late-injection");
    dispatch(&state, "a", later).await.unwrap();
    assert_eq!(state.store.list_room_messages(room, 20).unwrap().len(), 4);
    assert!(
        state
            .store
            .federation_local_message_id("a", "late-injection", room)
            .unwrap()
            .is_none()
    );
    assert_eq!(state.store.list_deliveries(None, 20).unwrap().len(), 2);
}

#[test]
fn history_links_are_atomic_idempotent_and_source_scoped() {
    let store = FlockStore::open_in_memory().unwrap();
    let room = store.ensure_room(None, None).unwrap().id;
    let rows: Vec<FederationHistoryMessage> = serde_json::from_value(history()).unwrap();
    for source in ["a", "b", "b", "a"] {
        store
            .import_federation_history(source, &room, &rows)
            .unwrap();
    }
    let local = |source: &str, id: &str| {
        store
            .federation_local_message_id(source, id, &room)
            .unwrap()
            .unwrap()
    };
    assert_ne!(local("a", "h1"), local("b", "h1"));
    for source in ["a", "b"] {
        assert_eq!(
            store
                .get_message(&local(source, "h2"))
                .unwrap()
                .unwrap()
                .reply_to,
            Some(local(source, "h1"))
        );
    }
    assert_eq!(store.list_room_messages(&room, 10).unwrap().len(), 4);
    assert!(store.list_deliveries(None, 10).unwrap().is_empty());
    assert!(store.get_room(&room).unwrap().unwrap().members.is_empty());
    let another = store.ensure_room(None, None).unwrap().id;
    let mut collision = rows;
    collision[0].id = "new".into();
    assert!(
        store
            .import_federation_history("a", &another, &collision)
            .is_err()
    );
    assert!(store.list_room_messages(&another, 10).unwrap().is_empty());
    assert!(
        store
            .federation_local_message_id("a", "new", &another)
            .unwrap()
            .is_none()
    );
}

#[test]
fn snapshot_is_recent_text_only_bounded_and_strictly_before_the_send() {
    let store = FlockStore::open_in_memory().unwrap();
    let room = store.ensure_room(None, None).unwrap().id;
    for i in 0..FEDERATION_HISTORY_LIMIT + 2 {
        store
            .insert_message(&message(&room, &format!("old-{i}"), "text"))
            .unwrap();
    }
    let key = flock_core::RoomChannelKey::new(&[("n".into(), "pi".into())]).unwrap();
    let subset = store
        .ensure_room_channel(
            &room,
            &key,
            "Private",
            "pi",
            flock_store::RoomChannelRole::Authority,
            None,
        )
        .unwrap();
    for i in 0..FEDERATION_HISTORY_LIMIT {
        store
            .insert_message_in_channel(
                &message(&room, &format!("subset-{i}"), "other stream"),
                &subset.channel_id,
            )
            .unwrap();
    }
    store
        .insert_message(&message(&room, "current", "question"))
        .unwrap();
    store
        .insert_message(&message(&room, "later", "not context"))
        .unwrap();
    let rows = store
        .federation_history_before(&room, "current", "dest")
        .unwrap()
        .unwrap();
    assert_eq!(rows.len(), FEDERATION_HISTORY_LIMIT);
    assert_eq!(rows[0].id, "old-2");
    assert!(rows.iter().all(|m| m.id.starts_with("old-")));
    assert!(
        !serde_json::to_string(&rows)
            .unwrap()
            .contains("local-session")
    );
    store
        .insert_message(&message(
            &room,
            "large",
            &"\n".repeat(FEDERATION_HISTORY_BYTES / 3),
        ))
        .unwrap();
    store
        .insert_message(&message(
            &room,
            "large2",
            &"x".repeat(FEDERATION_HISTORY_BYTES / 2),
        ))
        .unwrap();
    store
        .insert_message(&message(&room, "last", "last"))
        .unwrap();
    let rows = store
        .federation_history_before(&room, "last", "dest")
        .unwrap()
        .unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].id, "large2");
    assert!(serde_json::to_vec(&rows).unwrap().len() <= FEDERATION_HISTORY_BYTES);
}

#[tokio::test]
async fn malformed_or_excessive_snapshots_fail_before_room_creation_and_legacy_still_works() {
    let state = hub();
    let mut req = request("origin", "live", "delivery");
    let legacy: FederationDispatchRequest = serde_json::from_value(req.clone()).unwrap();
    assert!(legacy.initial_history.is_none());
    assert!(
        serde_json::to_value(legacy)
            .unwrap()
            .get("initial_history")
            .is_none()
    );
    for bad in [
        json!(vec![history()[0].clone(); FEDERATION_HISTORY_LIMIT + 1]),
        json!([{"id":"h","from_peer":"p","content":"x".repeat(FEDERATION_HISTORY_BYTES),"created_at":0}]),
        json!([{"id":"live","from_peer":"p","content":"poison","created_at":0}]),
        json!([history()[0], history()[0]]),
        json!([{"id":"h","from_peer":"p","content":"x","created_at":0,"targets":["pi"]}]),
    ] {
        req["initial_history"] = bad;
        assert!(dispatch(&state, "origin", req.clone()).await.is_err());
    }
    assert!(state.store.list_rooms().unwrap().is_empty());
    assert!(state.store.list_deliveries(None, 10).unwrap().is_empty());
    req["initial_history"] = Value::Null;
    dispatch(&state, "origin", req).await.unwrap();
}

#[tokio::test]
async fn explicit_unmapped_checkout_rejects_before_publication_and_allows_corrected_retry() {
    let state = hub();
    let mut req = request("origin", "live", "delivery");
    req["initial_history"] = json!(history());
    req["session_strategy"] = json!({"kind":"new", "cwd":"/another-host/unmapped-project"});
    req["workspace_git_remote"] = json!("https://example.invalid/another/project.git");
    let result = dispatch(&state, "origin", req.clone()).await;
    assert!(
        matches!(&result, Err(flock_core::FlockError::InvalidRequest(reason)) if reason.contains("workspace")),
        "{result:?}"
    );
    assert!(state.store.list_rooms().unwrap().is_empty());
    assert!(state.store.list_deliveries(None, 10).unwrap().is_empty());

    let checkout = tempfile::tempdir().unwrap();
    req["session_strategy"]["cwd"] = json!(checkout.path());
    req["workspace_git_remote"] = Value::Null;
    let first = dispatch(&state, "origin", req.clone()).await.unwrap();
    assert_eq!(
        first["deliveries"][0]["session_strategy"]["cwd"],
        json!(checkout.path())
    );
    let replay = dispatch(&state, "origin", req).await.unwrap();
    assert_eq!(first["remote_message_id"], replay["remote_message_id"]);
    assert_eq!(state.store.list_rooms().unwrap().len(), 1);
    assert_eq!(state.store.list_deliveries(None, 10).unwrap().len(), 1);
}

#[tokio::test]
async fn missing_channel_and_boundary_capabilities_fail_closed_before_queueing() {
    let state = hub();
    for (field, value, capability) in [
        ("channel_id", json!("c1"), CHANNELS_CAPABILITY),
        ("boundary", json!({"rev":4}), BOUNDARY_CAPABILITY),
    ] {
        let mut req = request("origin", "live", "delivery");
        req[field] = value;
        let error = dispatch(&state, "origin", req.clone()).await.unwrap_err();
        assert!(error.to_string().contains(capability), "{error}");
        req["capabilities"] = json!([capability]);
        // Local queue on this protocol revision cannot express the requested semantics either.
        assert!(dispatch(&state, "origin", req).await.is_err());
    }
    assert!(state.store.list_rooms().unwrap().is_empty());
    let mut main = request("origin", "live", "delivery");
    main["channel_id"] = json!(MAIN_CHANNEL_ID);
    main["capabilities"] = json!([CHANNELS_CAPABILITY]);
    dispatch(&state, "origin", main).await.unwrap();
}

#[test]
fn push_envelope_and_nested_room_semantics_are_never_silently_erased() {
    for (field, mut event) in [
        (
            "message",
            json!({"kind":"peer_reply", "origin_room_id":"r", "remote_room_id":"there",
            "remote_peer_id":"pi", "content":"answer", "message":message("there", "msg", "answer")}),
        ),
        (
            "delta",
            json!({"kind":"stream_delta", "origin_room_id":"r", "remote_peer_id":"pi",
            "delta":delta("msg", StreamDeltaKind::Text)}),
        ),
    ] {
        assert!(serde_json::from_value::<FederationPushEvent>(event.clone()).is_ok());
        let mut envelope = event.clone();
        envelope["channel_id"] = json!("c1");
        assert!(serde_json::from_value::<FederationPushEvent>(envelope).is_err());
        event[field]["boundary_id"] = json!("end");
        assert!(serde_json::from_value::<FederationPushEvent>(event).is_err());
    }
}

#[tokio::test]
async fn linking_the_same_message_to_a_second_source_does_not_transfer_delivery_ownership() {
    let state = hub();
    let first = dispatch(&state, "a", request("a", "m1", "d"))
        .await
        .unwrap();
    let room = first["remote_room_id"].as_str().unwrap();
    let mid = first["remote_message_id"].as_str().unwrap();
    state
        .store
        .link_federation_message("b", "m2", mid, room)
        .unwrap();
    assert!(
        state
            .store
            .federation_dispatch_by_origin("a", "a", room, "d")
            .unwrap()
            .is_some()
    );
    assert!(
        state
            .store
            .federation_dispatch_by_origin("b", "b", room, "d")
            .unwrap()
            .is_none()
    );
}

#[test]
fn summary_is_authoritative_monotonic_and_idempotent() {
    let mut replica = RoomSync::new("r", "a", 2);
    let row = |epoch, rev, key: &str| RoomSummary {
        room_id: "r".into(),
        authority_hub_id: "a".into(),
        authority_epoch: epoch,
        rev,
        idempotency_key: key.into(),
        summary: format!("update {rev}"),
    };
    assert!(replica.apply_summary("b", row(3, 1, "x")).is_err());
    assert!(replica.apply_summary("a", row(2, 4, "one")).unwrap());
    assert!(!replica.apply_summary("a", row(2, 4, "one")).unwrap());
    assert!(replica.apply_summary("a", row(2, 3, "stale")).is_err());
    assert!(replica.apply_summary("a", row(2, 4, "conflict")).is_err());
    assert!(replica.apply_summary("a", row(1, 999, "old")).is_err());
    assert!(replica.apply_summary("a", row(2, 5, "two")).unwrap());
    assert!(replica.apply_summary("a", row(2, 6, "one")).is_err());
    assert_eq!(replica.summary(), Some(&row(2, 5, "two")));
    assert!(replica.apply_summary("a", row(3, 1, "new")).unwrap());
    assert_eq!(replica.summary(), Some(&row(3, 1, "new")));
}

#[test]
fn legacy_channel_publication_json_fills_only_metadata_defaults() {
    let legacy = json!({
        "room_id": "r",
        "channel_id": "c1",
        "canonical_key_json": "[[\"node\",\"pi\"]]",
        "authority_hub_id": "a",
        "authority_epoch": 2,
    });
    let row: ChannelPublication = serde_json::from_value(legacy.clone()).unwrap();
    assert_eq!(row.channel.room_id, "r");
    assert_eq!(row.channel.channel_id, "c1");
    assert_eq!(row.channel.canonical_key_json, "[[\"node\",\"pi\"]]");
    assert_eq!(row.authority_hub_id, "a");
    assert_eq!(row.authority_epoch, 2);
    assert_eq!(row.channel.display_label, "");
    assert_eq!(row.channel.created_by, "");
    assert_eq!(row.channel.created_at, 0);

    for field in [
        "room_id",
        "channel_id",
        "canonical_key_json",
        "authority_hub_id",
        "authority_epoch",
    ] {
        let mut missing = legacy.clone();
        missing.as_object_mut().unwrap().remove(field);
        assert!(
            serde_json::from_value::<ChannelPublication>(missing).is_err(),
            "{field} must remain required"
        );
    }
}

#[test]
fn channel_publication_new_eight_field_json_roundtrips() {
    let mut authority = RoomSync::new("r", "a", 2);
    let row = authority
        .allocate_channel("a", r#"[["node","pi"]]"#)
        .unwrap();
    let encoded = serde_json::to_value(&row).unwrap();
    let object = encoded.as_object().unwrap();
    assert_eq!(object.len(), 8);
    for field in [
        "room_id",
        "channel_id",
        "canonical_key_json",
        "display_label",
        "created_by",
        "created_at",
        "authority_hub_id",
        "authority_epoch",
    ] {
        assert!(object.contains_key(field), "missing {field}");
    }
    assert_eq!(
        serde_json::from_value::<ChannelPublication>(encoded).unwrap(),
        row
    );
}

#[test]
fn channel_members_are_sorted_by_utf8_and_deduplicated_on_both_ends() {
    let mut authority = RoomSync::new("r", "a", 2);
    let mut replica = RoomSync::new("r", "a", 2);
    let wire = r#"[["node:a","z"],["node:a","é"],["é","a"],["中","b"]]"#;
    let unsorted = r#"[["中","b"],["node:a","é"],["é","a"],["node:a","z"],["é","a"]]"#;
    let row = authority.allocate_channel("a", wire).unwrap();
    assert_eq!(row.channel.canonical_key_json, wire);
    assert_eq!(authority.allocate_channel("a", unsorted).unwrap(), row);
    let mut incoming = row.clone();
    incoming.channel.canonical_key_json = unsorted.into();
    assert!(
        replica
            .apply_channel("a", &[CHANNELS_CAPABILITY.into()], incoming)
            .unwrap()
    );
    assert_eq!(replica.room_channels(), &[row]);
}

#[test]
fn malformed_channel_members_and_routed_peer_ids_are_rejected() {
    let mut authority = RoomSync::new("r", "a", 2);
    for key in [
        "[]",
        "{}",
        "null",
        "[1]",
        "[{}]",
        "[[]]",
        r#"[["node"]]"#,
        r#"[["node","a","b"]]"#,
        r#"[["node",3]]"#,
        r#"[[true,"a"]]"#,
        r#"[["","a"]]"#,
        r#"[["node",""]]"#,
        r#"[["n ode","a"]]"#,
        r#"[["node","a b"]]"#,
        r#"[["n\u0001","a"]]"#,
        r#"[["node","a\u007f"]]"#,
        r#"[["node","other:a"]]"#,
        r#"[["node","a"],["node","b:c"]]"#,
        r#"[["node","@alpha"]]"#,
        r#"[["node","aLl"]]"#,
        r#"[["node","HuMaN"]]"#,
    ] {
        assert!(authority.allocate_channel("a", key).is_err(), "{key}");
    }
    assert!(authority.room_channels().is_empty());
}

#[test]
fn only_authority_allocates_short_ids_and_both_room_channel_keys_are_unique() {
    let mut authority = RoomSync::new("r", "a", 2);
    let mut replica = RoomSync::new("r", "a", 2);
    let caps = [CHANNELS_CAPABILITY.to_string()];
    let key = r#"[["node","a"],["node","b"]]"#;
    assert!(replica.allocate_channel("other", key).is_err());
    let row = authority.allocate_channel("a", key).unwrap();
    assert_eq!(
        row,
        authority
            .allocate_channel("a", r#"[ ["node","b"], ["node","a"] ]"#)
            .unwrap()
    );
    assert_ne!(row.channel.channel_id, MAIN_CHANNEL_ID);
    assert!(row.channel.channel_id.len() <= 16);
    assert_eq!(row.channel.canonical_key_json, key);
    for id in [
        "",
        "main",
        "MAIN",
        "MaIn",
        &"x".repeat(65),
        "a b",
        "c:1",
        "é",
    ] {
        let mut invalid = row.clone();
        invalid.channel.channel_id = id.into();
        assert!(replica.apply_channel("a", &caps, invalid).is_err(), "{id}");
    }
    assert!(replica.room_channels().is_empty());
    let mut max_id = row.clone();
    max_id.channel.channel_id = "x".repeat(64);
    assert!(
        RoomSync::new("r", "a", 2)
            .apply_channel("a", &caps, max_id)
            .unwrap()
    );
    assert!(replica.apply_channel("a", &[], row.clone()).is_err());
    assert!(replica.apply_channel("b", &caps, row.clone()).is_err());
    assert!(replica.apply_channel("a", &caps, row.clone()).unwrap());
    assert!(!replica.apply_channel("a", &caps, row.clone()).unwrap());
    let mut conflict = row.clone();
    conflict.channel.channel_id = "c99".into();
    assert!(replica.apply_channel("a", &caps, conflict).is_err());
    let mut conflict = row.clone();
    conflict.channel.canonical_key_json = r#"[["node","c"]]"#.into();
    assert!(replica.apply_channel("a", &caps, conflict).is_err());
    let mut conflict = row.clone();
    conflict.channel.room_id = "other".into();
    assert!(replica.apply_channel("a", &caps, conflict).is_err());
    assert_eq!(replica.room_channels(), std::slice::from_ref(&row));
    let mut renewed = row.clone();
    renewed.authority_epoch += 1;
    assert!(replica.apply_channel("a", &caps, renewed.clone()).unwrap());
    assert!(replica.apply_channel("a", &caps, row).is_err());
    assert_eq!(replica.room_channels(), &[renewed]);
}

async fn serve(router: Router) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move {
        axum::serve(
            listener,
            router.into_make_service_with_connect_info::<std::net::SocketAddr>(),
        )
        .await
        .unwrap();
    });
    url
}

async fn enable(state: &Arc<HubState>, source: &str) -> String {
    state
        .federation
        .update_config(UpdateFederationConfigRequest {
            enabled: Some(true),
            discoverable: Some(false),
            ..Default::default()
        })
        .await
        .unwrap();
    let token = generate_federation_token();
    state
        .federation
        .add_paired_inbound_token("paired".into(), token.clone(), Some(source.into()))
        .await
        .unwrap();
    token
}

#[tokio::test]
async fn v1_history_and_streams_never_flatten_local_subsets_into_main() {
    let origin = hub();
    let store = &origin.store;
    let node = "worker-node";
    let token = enable(&origin, node).await;
    let writes = Arc::new(AtomicUsize::new(0));
    let counter = writes.clone();
    let receiver = serve(Router::new().fallback(post(move || async move {
        counter.fetch_add(1, Ordering::SeqCst);
        Json(json!({}))
    })))
    .await;
    let server = serve(flock_hub::build_router(origin.clone())).await;
    let room = "r";
    store.ensure_room(Some(room), None).unwrap();
    let worker = remote("worker", node, &receiver, generate_federation_token());
    link(&origin, room, &worker);
    let key = flock_core::RoomChannelKey::new(&[
        ("node".into(), "pi".into()),
        ("node".into(), "dsh".into()),
    ])
    .unwrap();
    let subset = store
        .ensure_room_channel(
            room,
            &key,
            "subset",
            "pi",
            flock_store::RoomChannelRole::Authority,
            None,
        )
        .unwrap();
    let child = message(room, "child", "subset");
    store
        .insert_message_in_channel(&child, &subset.channel_id)
        .unwrap();
    store
        .insert_message(&message(room, "main-only", "public"))
        .unwrap();
    origin
        .federation
        .mirror_local_message_to_federation(&origin, &child, &Default::default())
        .await;
    let mut progress = delta("child", StreamDeltaKind::Text);
    progress.room_id = Some(room.into());
    for id in [Some("child"), None] {
        progress.message_id = id.map(str::to_owned);
        origin
            .federation
            .mirror_stream_delta_to_federation(&origin, &progress)
            .await;
    }
    assert_eq!(writes.load(Ordering::SeqCst), 0);
    progress.message_id = Some("main-only".into());
    origin
        .federation
        .mirror_stream_delta_to_federation(&origin, &progress)
        .await;
    assert_eq!(writes.load(Ordering::SeqCst), 1);
    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    let get = |query: &str| {
        client
            .get(format!(
                "{server}/api/v1/federation/rooms/{room}/messages?{query}"
            ))
            .bearer_auth(&token)
    };
    let history: Value = get("limit=1")
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(history["messages"][0]["id"], "main-only");
    assert_eq!(history["has_more"], false);
    for invalid in ["after_message_id=child", "channel_id=c1"] {
        assert!(
            get(invalid)
                .send()
                .await
                .unwrap()
                .status()
                .is_client_error()
        );
    }
}

#[tokio::test]
async fn cloud_fallback_never_targets_subset_or_imported_sessions() {
    let state = hub();
    let store = &state.store;
    let room = "r";
    store.ensure_room(Some(room), None).unwrap();
    let key = flock_core::RoomChannelKey::new(&[
        ("local".into(), "pi".into()),
        ("local".into(), "dsh".into()),
    ])
    .unwrap();
    let subset = store
        .ensure_room_channel(
            room,
            &key,
            "subset",
            "pi",
            flock_store::RoomChannelRole::Authority,
            None,
        )
        .unwrap();
    for (id, peer, sid, channel) in [
        ("main", "dsh", "main-session", MAIN_CHANNEL_ID),
        ("child", "dsh", "subset-session", subset.channel_id.as_str()),
        ("hidden", "pi", "other-session", subset.channel_id.as_str()),
        ("msg-history-old", "codex", "old-session", MAIN_CHANNEL_ID),
    ] {
        let mut m = message(room, id, id);
        m.from_peer = peer.into();
        m.from_session = Some(sid.into());
        store.insert_message_in_channel(&m, channel).unwrap();
    }
    assert_eq!(store.list_room_participant_peers(room).unwrap(), ["dsh"]);
    for parent in [None, Some("child"), Some("main")] {
        assert_eq!(
            store
                .find_latest_peer_session_in_room(room, "dsh", parent)
                .unwrap()
                .as_deref(),
            Some("main-session")
        );
    }
    for peer in ["pi", "codex"] {
        assert!(
            store
                .find_latest_peer_session_in_room(room, peer, None)
                .unwrap()
                .is_none()
        );
    }
}

#[tokio::test]
async fn first_real_outbound_dispatch_sends_history_but_subsequent_dispatch_does_not() {
    let (a, b) = (hub(), hub());
    let origin = a.federation.config_snapshot().await.node_id;
    let dest = b.federation.config_snapshot().await.node_id;
    let token = enable(&b, &origin).await;
    let reverse = enable(&a, &dest).await;
    let callback = serve(flock_hub::build_router(a.clone())).await;
    b.store
        .upsert_remote_hub(&remote("sender", &origin, &callback, reverse))
        .unwrap();
    let url = serve(flock_hub::build_router(b.clone())).await;
    let peer = remote("other", &dest, &url, token);
    a.store.upsert_remote_hub(&peer).unwrap();
    let mut peers = flock_hub::federation::build_local_peer_descriptors(&b).await;
    peers.retain(|p| p.id == "chatgpt");
    peers[0].online = true;
    a.federation
        .sync_remote_peers_to_store(&a, &peer, &peers)
        .await;
    let target = a.store.get_peer("other:chatgpt").unwrap().unwrap();
    let room = a.store.ensure_room(None, None).unwrap().id;
    for (ctx, text) in [("before", "one"), ("after", "two")] {
        a.store.insert_message(&message(&room, ctx, ctx)).unwrap();
        let send = flock_hub::queue::validate_and_enqueue(&a, serde_json::from_value(json!({
            "room_id":room, "from_peer":"human", "targets":[{"peer_id":target.id}], "content":text
        })).unwrap()).await.unwrap();
        let msg = a.store.get_message(&send.message_id).unwrap().unwrap();
        a.federation
            .dispatch_message_to_remote(&a, &target, &msg, &send.deliveries[0], text)
            .await
            .unwrap();
    }
    let mapped = b.store.list_rooms().unwrap().pop().unwrap();
    let rows = b.store.list_room_messages(&mapped.id, 10).unwrap();
    assert_eq!(
        rows.iter().map(|r| r.content.as_str()).collect::<Vec<_>>(),
        ["before", "one", "two"]
    );
    assert_eq!(b.store.list_deliveries(None, 10).unwrap().len(), 2);
    // The wire id is B's id. Translating on both sides would lose the link.
    let expected = a
        .store
        .federation_local_message_id("other", &rows[1].id, &room)
        .unwrap()
        .unwrap();
    let mut rx = a.ui_tx.subscribe();
    let mut frame = delta(&rows[1].id, StreamDeltaKind::ToolResult);
    frame.room_id = Some(mapped.id);
    b.federation
        .mirror_stream_delta_to_federation(&b, &frame)
        .await;
    let received = timeout(Duration::from_secs(2), async {
        loop {
            if let WsUiEvent::StreamDelta(d) = rx.recv().await.unwrap() {
                break d;
            }
        }
    })
    .await
    .unwrap();
    assert_eq!(received.message_id, Some(expected));
}

type Socket = WebSocketStream<MaybeTlsStream<TcpStream>>;

async fn frame(socket: &mut Socket) -> FederationFrame {
    let msg = timeout(Duration::from_secs(3), socket.next())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    serde_json::from_str(msg.to_text().unwrap()).unwrap()
}

async fn connect(url: &str, token: &str) -> Socket {
    let mut req = format!("{}/ws/federation", url.replace("http://", "ws://"))
        .into_client_request()
        .unwrap();
    req.headers_mut()
        .insert("Authorization", format!("Bearer {token}").parse().unwrap());
    let (mut socket, _) = connect_async(req).await.unwrap();
    assert!(matches!(
        frame(&mut socket).await,
        FederationFrame::Hello { .. }
    ));
    socket
}

#[tokio::test]
async fn lost_ack_on_stale_link_evicts_without_http_and_reconnect_returns_the_same_delivery() {
    let (sender, receiver) = (hub(), hub());
    let origin = sender.federation.config_snapshot().await.node_id;
    let dest = receiver.federation.config_snapshot().await.node_id;
    let token = enable(&sender, &dest).await;
    let ws = serve(flock_hub::build_router(sender.clone())).await;
    let http_writes = Arc::new(AtomicUsize::new(0));
    let count = http_writes.clone();
    let http = serve(Router::new().fallback(post(move || async move {
        count.fetch_add(1, Ordering::SeqCst);
        Json(json!({}))
    })))
    .await;
    let other = remote("other", &dest, &http, generate_federation_token());
    let mut socket = connect(&ws, &token).await;
    let manager = &sender.federation;
    let old = manager.get_active_conn_for_hub(&other).await.unwrap();
    old.last_inbound_ms
        .store(now_unix_ms() - 16_000, Ordering::Relaxed);
    let body = request(&origin, "ask", "route");
    let rpc = |budget| {
        manager.rpc_to_hub(
            &sender,
            &other,
            "dispatch_message",
            "/api/v1/federation/dispatch",
            &body,
            budget,
        )
    };
    let (lost, executed) = tokio::join!(rpc(Duration::from_millis(750)), async {
        let FederationFrame::RpcRequest { params, .. } = frame(&mut socket).await else {
            panic!("expected dispatch")
        };
        dispatch(&receiver, &origin, params).await.unwrap()
        // Deliberately lose the response, not the write.
    });
    assert!(lost.unwrap_err().to_string().contains("timed out"));
    assert!(manager.get_active_conn_for_hub(&other).await.is_none());
    assert!(old.pending_rpcs.lock().unwrap().is_empty());
    assert_eq!(http_writes.load(Ordering::SeqCst), 0);
    drop(socket);
    let mut socket = connect(&ws, &token).await;
    let (ack, ()) = tokio::join!(rpc(Duration::from_secs(3)), async {
        let FederationFrame::RpcRequest { rpc_id, params, .. } = frame(&mut socket).await else {
            panic!("expected retry")
        };
        let result = dispatch(&receiver, &origin, params).await.unwrap();
        let reply = FederationFrame::RpcResponse {
            rpc_id,
            ok: true,
            result: Some(result),
            error: None,
        };
        socket
            .send(Message::Text(serde_json::to_string(&reply).unwrap().into()))
            .await
            .unwrap();
    });
    let ack = ack.unwrap();
    assert_eq!(ack["remote_delivery_id"], executed["remote_delivery_id"]);
    assert_eq!(ack["remote_message_id"], executed["remote_message_id"]);
    assert_eq!(receiver.store.list_deliveries(None, 20).unwrap().len(), 1);
    assert_eq!(http_writes.load(Ordering::SeqCst), 0);
}
