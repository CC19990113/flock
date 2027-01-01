use flock_hub::HubState;
use flock_hub::federation::{FederationCallerContext, handle_federation_rpc};
use flock_store::FlockStore;
use serde_json::{Value, json};
use std::sync::Arc;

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

// Multi-target dispatches arrive as separate RPCs. A later RPC cannot invite a
// new target into an existing receiver room, even with the same message ID.
fn provision_receiver(
    receiver: &HubState,
    node: &str,
    hub: &str,
    sender: &str,
    origin_room: &str,
) {
    let room = receiver
        .store
        .create_room(
            None,
            &[sender.into(), "chatgpt".into(), "antigravity".into()],
            None,
            None,
        )
        .unwrap();
    receiver
        .store
        .upsert_federation_room_link(&flock_core::FederationRoomLink {
            local_room_id: room.id,
            remote_hub_id: hub.into(),
            remote_room_id: origin_room.into(),
            remote_peer_id: "human".into(),
            local_peer_id: "chatgpt".into(),
            origin_token_id: None,
            verified_node_id: Some(node.into()),
            updated_at: flock_core::now_unix_ms(),
        })
        .unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn concurrent_targets_share_one_room_and_message_but_distinct_sends_survive() {
    let origin = HubState::new(FlockStore::open_in_memory().unwrap());
    let receiver = HubState::new(FlockStore::open_in_memory().unwrap());
    let node_id = String::from("node-west");
    let room = origin.store.ensure_room(None, Some("Work")).unwrap();
    provision_receiver(&receiver, &node_id, &node_id, "remote:west:human", &room.id);
    let request = |peer, message, delivery| {
        json!({
            "origin_node_id": node_id,
            "origin_room_id": room.id,
            "origin_peer_id": "human",
            "origin_room_title": room.title,
            "target_peer_id": peer,
            "content": "the same text",
            "origin_message_id": message,
            "origin_delivery_id": delivery,
        })
    };
    let (first, second) = tokio::try_join!(
        tokio::spawn({
            let receiver = receiver.clone();
            let node_id = node_id.clone();
            let req = request("chatgpt", "origin-1", "delivery-1");
            async move { dispatch(&receiver, &node_id, req).await }
        }),
        tokio::spawn({
            let receiver = receiver.clone();
            let node_id = node_id.clone();
            let req = request("antigravity", "origin-1", "delivery-2");
            async move { dispatch(&receiver, &node_id, req).await }
        }),
    )
    .unwrap();
    assert_eq!(first["remote_room_id"], second["remote_room_id"]);
    assert_eq!(first["message_id"], second["message_id"]);
    assert_ne!(first["remote_delivery_id"], second["remote_delivery_id"]);
    let mapped_room = first["remote_room_id"].as_str().unwrap();
    assert_eq!(receiver.store.list_rooms().unwrap().len(), 1);
    assert_eq!(
        receiver
            .store
            .list_room_messages(mapped_room, 10)
            .unwrap()
            .len(),
        1
    );

    let retry = dispatch(
        &receiver,
        &node_id,
        request("chatgpt", "origin-1", "delivery-1"),
    )
    .await;
    assert_eq!(retry["remote_delivery_id"], first["remote_delivery_id"]);
    let deliveries = receiver.store.list_deliveries(None, 10).unwrap();
    assert_eq!(deliveries.len(), 2);
    for delivery in deliveries {
        assert_eq!(delivery.message_id, first["message_id"]);
        let origin = match delivery.target_peer.as_str() {
            "chatgpt" => "delivery-1",
            "antigravity" => "delivery-2",
            other => panic!("unexpected route {other}"),
        };
        assert_eq!(
            receiver
                .store
                .get_delivery_origin_meta(&delivery.id)
                .unwrap(),
            Some((node_id.clone(), origin.to_owned(), room.id.clone()))
        );
    }
    let next = dispatch(
        &receiver,
        &node_id,
        request("chatgpt", "origin-2", "delivery-3"),
    )
    .await;
    assert_eq!(next["remote_room_id"], first["remote_room_id"]);
    assert_ne!(next["message_id"], first["message_id"]);
    let messages = receiver.store.list_room_messages(mapped_room, 10).unwrap();
    assert_eq!(messages.len(), 2);
    assert!(messages.iter().all(|m| m.content == "the same text"));
}

#[tokio::test]
async fn incoming_dispatch_translates_a_parent_and_only_federation_can_drop_a_missing_one() {
    let origin = HubState::new(FlockStore::open_in_memory().unwrap());
    let receiver = HubState::new(FlockStore::open_in_memory().unwrap());
    let node_id = origin.federation.config_snapshot().await.node_id;
    let room = origin.store.ensure_room(None, None).unwrap();
    let request = |id: &str, parent: Option<&str>| {
        json!({
            "origin_node_id": node_id,
            "origin_room_id": room.id,
            "origin_peer_id": "human",
            "target_peer_id": "chatgpt",
            "origin_message_id": id,
            "content": id,
            "reply_to": parent,
        })
    };
    let root = dispatch(&receiver, &node_id, request("from-origin", None)).await;
    let mapped_room = root["remote_room_id"].as_str().unwrap();
    dispatch(&receiver, &node_id, request("known", Some("from-origin"))).await;
    dispatch(&receiver, &node_id, request("missing", Some("old-parent"))).await;
    let messages = receiver.store.list_room_messages(mapped_room, 10).unwrap();
    assert_eq!(
        messages[1].reply_to.as_deref(),
        root["remote_message_id"].as_str()
    );
    assert_eq!(messages[2].reply_to, None);

    let local = flock_hub::queue::validate_and_enqueue(
        &receiver,
        serde_json::from_value(json!({
            "from_peer": "human", "room_id": mapped_room, "targets": [{"peer_id":"chatgpt"}],
            "content": "a local reply", "reply_to": "old-parent",
        }))
        .unwrap(),
    )
    .await;
    assert!(
        local
            .unwrap_err()
            .to_string()
            .contains("reply_to must identify a message in this room")
    );
}

// Real authenticated routers, without supervisor/queue workers or any fixed ports.
async fn connect(local: &Arc<HubState>, remote: &Arc<HubState>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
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
    let router = flock_hub::build_router(remote.clone());
    tokio::spawn(async move {
        axum::serve(
            listener,
            router.into_make_service_with_connect_info::<std::net::SocketAddr>(),
        )
        .await
        .unwrap()
    });
    let hub = flock_core::RemoteHubRecord {
        id: "other".into(),
        remote_node_id: Some(remote.federation.config_snapshot().await.node_id),
        display_name: "Other".into(),
        os: None,
        url,
        fallback_urls: vec![],
        auth_token: token,
        peer_prefix: "other".into(),
        mode: flock_core::RemoteHubMode::Paired,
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
    flock_hub::federation::handle_federation_push_event(
        local,
        Some(&hub.id),
        None,
        None,
        flock_core::FederationPushEvent::PeersSnapshot {
            node_id: hub.remote_node_id.unwrap(),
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

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn queue_keeps_distinct_sends_in_one_debounce_window() {
    use flock_core::{DeliveryStatus, DispatchPreference};
    use tokio::time::{Duration, sleep, timeout};
    let (a, b) = pair().await;
    // Keep one route pending on B so we can check the returned remote delivery IDs
    // even when the other target acknowledges immediately via its pull inbox.
    let mut pending_peer = b.store.get_peer("chatgpt").unwrap().unwrap();
    pending_peer.permissions.dispatch_preference = DispatchPreference::CliOnly;
    b.store.upsert_peer(&pending_peer).unwrap();
    let room = a.store.ensure_room(None, None).unwrap();
    let node = a.federation.config_snapshot().await.node_id;
    provision_receiver(&b, &node, "other", "other:human", &room.id);
    let mut targets = vec![];
    for id in ["other:chatgpt", "other:antigravity"] {
        let mut peer = a.store.get_peer(id).unwrap().unwrap();
        peer.permissions.debounce_ms = 0;
        a.store.upsert_peer(&peer).unwrap();
        targets.push(json!({"peer_id":id}));
    }
    let mut originals = vec![];
    for _ in 0..2 {
        let sent = flock_hub::queue::validate_and_enqueue(
            &a,
            serde_json::from_value(json!({
                "from_peer":"human", "room_id":room.id, "targets":targets, "content":"identical",
            }))
            .unwrap(),
        )
        .await
        .unwrap();
        originals.push(a.store.get_message(&sent.message_id).unwrap().unwrap());
    }
    flock_hub::queue::run_queue_tick(&a).await.unwrap();
    let routes = timeout(Duration::from_secs(5), async {
        loop {
            let routes = a.store.list_deliveries(None, 10).unwrap();
            if routes.len() == 4
                && routes.iter().all(|d| {
                    matches!(
                        d.status,
                        DeliveryStatus::Delivered | DeliveryStatus::RemoteWaiting
                    )
                })
            {
                break routes;
            }
            sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap_or_else(|_| {
        panic!(
            "missing dispatch ACKs: {:?}",
            a.store.list_deliveries(None, 10)
        )
    });
    let rooms = b.store.list_rooms().unwrap();
    assert_eq!(rooms.len(), 1);
    let received = b.store.list_room_messages(&rooms[0].id, 10).unwrap();
    assert_eq!(received.len(), 2);
    let deliveries = b.store.list_deliveries(None, 10).unwrap();
    assert_eq!(deliveries.len(), 4);
    for (local, remote) in originals.iter().zip(&received) {
        assert_eq!(remote.content, "identical");
        assert_link(&a, local, remote);
        assert_link(&b, remote, local);
        for peer in ["chatgpt", "antigravity"] {
            let target = format!("other:{peer}");
            let origin = routes
                .iter()
                .find(|d| d.message_id == local.id && d.target_peer == target)
                .unwrap();
            let delivery = deliveries
                .iter()
                .find(|d| d.message_id == remote.id && d.target_peer == peer)
                .unwrap();
            assert_eq!(origin.attempts, 1);
            if peer == pending_peer.id {
                assert!(!delivery.status.is_terminal());
            }
            if delivery.status == DeliveryStatus::Delivered {
                assert_eq!(origin.status, DeliveryStatus::Delivered);
            } else {
                assert_eq!(origin.status, DeliveryStatus::RemoteWaiting);
                assert_eq!(origin.remote_delivery_id.as_ref(), Some(&delivery.id));
                assert_eq!(origin.remote_status, Some(delivery.status));
            }
            assert_eq!(
                b.store.get_delivery_origin_meta(&delivery.id).unwrap(),
                Some(("other".into(), origin.id.clone(), room.id.clone()))
            );
        }
    }
}

async fn send(
    hub: &Arc<HubState>,
    room: &str,
    parent: Option<&str>,
    attachments: Vec<flock_core::Attachment>,
) -> flock_core::ChatMessage {
    let sent = flock_hub::queue::validate_and_enqueue(
        hub,
        serde_json::from_value(json!({
            "from_peer":"human", "room_id":room, "targets":[{"peer_id":"other:chatgpt"}],
            "content":"question", "reply_to":parent, "attachments":attachments,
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

fn assert_link(hub: &HubState, local: &flock_core::ChatMessage, remote: &flock_core::ChatMessage) {
    assert_eq!(
        hub.store
            .federation_remote_message_id("other", &local.id, &local.room_id)
            .unwrap()
            .as_ref(),
        Some(&remote.id)
    );
    assert_eq!(
        hub.store
            .federation_local_message_id("other", &remote.id, &local.room_id)
            .unwrap()
            .as_ref(),
        Some(&local.id)
    );
}

#[tokio::test]
async fn dispatch_and_peer_reply_persist_both_ends_and_translate_followups() {
    let (a, b) = pair().await;
    let room = a.store.ensure_room(None, None).unwrap();
    let question = send(&a, &room.id, None, vec![]).await;
    let other_room = b.store.list_rooms().unwrap().pop().unwrap();
    let received = b
        .store
        .list_room_messages(&other_room.id, 10)
        .unwrap()
        .pop()
        .unwrap();
    assert_link(&a, &question, &received);
    assert_link(&b, &received, &question);
    let reply = flock_core::ChatMessage {
        id: "answer-1".into(),
        from_peer: "chatgpt".into(),
        content: "answer".into(),
        reply_to: Some(received.id.clone()),
        ..received.clone()
    };
    b.store.insert_message(&reply).unwrap();
    for _ in 0..2 {
        b.federation
            .mirror_local_message_to_federation(&b, &reply, &Default::default())
            .await;
    }
    let messages = a.store.list_room_messages(&room.id, 10).unwrap();
    assert_eq!(messages.len(), 2);
    let answer = &messages[1];
    assert_eq!(answer.reply_to.as_ref(), Some(&question.id));
    assert_link(&a, answer, &reply);
    assert_link(&b, &reply, answer);
    let followup = send(&a, &room.id, Some(&answer.id), vec![]).await;
    let last = b
        .store
        .list_room_messages(&other_room.id, 10)
        .unwrap()
        .pop()
        .unwrap();
    assert_eq!(last.reply_to, Some(reply.id));
    assert_link(&a, &followup, &last);
    a.store
        .add_room_members(&room.id, &["other:human".into(), "chatgpt".into()])
        .unwrap();
    let reverse = send(&b, &other_room.id, Some(&last.id), vec![]).await;
    let received = a
        .store
        .list_room_messages(&room.id, 10)
        .unwrap()
        .pop()
        .unwrap();
    assert_eq!(received.reply_to, Some(followup.id));
    assert_link(&b, &reverse, &received);
}

#[tokio::test]
async fn node_addressed_peer_reply_uses_the_same_links_as_dispatch() {
    let (a, b) = pair().await;
    let room = a.store.ensure_room(None, None).unwrap();
    send(&a, &room.id, None, vec![]).await;
    let other = b.store.list_rooms().unwrap().pop().unwrap();
    // A pre-upgrade parent exists in B's room but has no message link on A.
    let parent = flock_core::ChatMessage {
        id: "pre-upgrade-parent".into(),
        content: "local history".into(),
        ..b.store
            .list_room_messages(&other.id, 1)
            .unwrap()
            .pop()
            .unwrap()
    };
    b.store.insert_message(&parent).unwrap();
    let reply = flock_core::ChatMessage {
        id: "node-addressed-answer".into(),
        from_peer: "chatgpt".into(),
        content: "answer".into(),
        reply_to: Some(parent.id.clone()),
        ..parent
    };
    b.store.insert_message(&reply).unwrap();
    let node = a.federation.config_snapshot().await.node_id;
    b.federation
        .push_event_to_node(
            &b,
            &node,
            None,
            None,
            flock_core::FederationPushEvent::PeerReply {
                origin_room_id: room.id.clone(),
                remote_room_id: other.id,
                remote_peer_id: reply.from_peer.clone(),
                content: reply.content.clone(),
                from_session: None,
                reply_to: reply.reply_to.clone(),
                message: Some(reply.clone()),
                attachments: vec![],
            },
        )
        .await
        .unwrap();
    let messages = a.store.list_room_messages(&room.id, 10).unwrap();
    assert_eq!(messages.len(), 2);
    let answer = &messages[1];
    assert_eq!(answer.reply_to, None);
    assert_link(&a, answer, &reply);
    assert_link(&b, &reply, answer);
}

fn file(hub: &HubState, room: &str, bytes: &[u8]) -> flock_core::Attachment {
    let dir = hub.asset_paths.flock_home().join("attachments").join(room);
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("uploaded-report.bin");
    std::fs::write(&path, bytes).unwrap();
    flock_core::Attachment {
        name: "report.bin".into(),
        mime_type: Some("application/octet-stream".into()),
        uri: Some(path.to_string_lossy().into_owned()),
        text: None,
    }
}

fn check_file(hub: &HubState, msg: &flock_core::ChatMessage, bytes: &[u8]) {
    let att = &msg.attachments[0];
    assert_eq!(att.name, "report.bin");
    assert_eq!(att.mime_type.as_deref(), Some("application/octet-stream"));
    let path = std::path::Path::new(att.uri.as_deref().unwrap());
    assert_eq!(
        path.parent().unwrap(),
        hub.asset_paths
            .flock_home()
            .join("attachments")
            .join(&msg.room_id)
    );
    assert_eq!(std::fs::read(path).unwrap(), bytes);
    assert!(!msg.content.contains("uploaded-report.bin"));
}

#[tokio::test]
async fn attachments_are_pulled_into_each_receiving_room_and_cached() {
    let (a, b) = pair().await;
    exercise_attachments(a, b).await;
}

#[tokio::test]
async fn one_websocket_carries_reverse_pulls_and_peer_reply_acks() {
    use tokio::time::{Duration, sleep, timeout};
    let (a, b) = pair().await;
    // Only A can dial. B must use A's existing socket for pulls and replies.
    let mut origin = b.store.get_remote_hub("other").unwrap().unwrap();
    origin.url = "ws-only://no-http".into();
    b.store.upsert_remote_hub(&origin).unwrap();
    flock_hub::federation::spawn_federation_workers(a.clone());
    let target = a.store.get_remote_hub("other").unwrap().unwrap();
    timeout(Duration::from_secs(5), async {
        loop {
            if let Some(conn) = a.federation.get_active_conn_for_hub(&target).await
                && *conn.remote_node_id.read().await == target.remote_node_id
                && b.federation
                    .get_active_conn_for_hub(&origin)
                    .await
                    .is_some()
            {
                break;
            }
            sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("both ends completed Hello");
    exercise_attachments(a, b).await;
}

async fn exercise_attachments(a: Arc<HubState>, b: Arc<HubState>) {
    let room = a.store.ensure_room(None, None).unwrap();
    let bytes = (0..600_123).map(|i| i as u8).collect::<Vec<_>>();
    let att = file(&a, &room.id, &bytes);
    let text = flock_core::Attachment {
        name: "note.txt".into(),
        mime_type: Some("text/plain".into()),
        uri: None,
        text: Some("中文".into()),
    };
    send(&a, &room.id, None, vec![att.clone(), text.clone()]).await;
    let other = b.store.list_rooms().unwrap().pop().unwrap();
    let received = b
        .store
        .list_room_messages(&other.id, 10)
        .unwrap()
        .pop()
        .unwrap();
    check_file(&b, &received, &bytes);
    assert_eq!(received.attachments[1], text);
    send(&a, &room.id, None, vec![att]).await;
    let cached = b
        .store
        .list_room_messages(&other.id, 10)
        .unwrap()
        .pop()
        .unwrap();
    assert_eq!(cached.attachments[0], received.attachments[0]);
    let reply = flock_core::ChatMessage {
        id: "file-reply".into(),
        from_peer: "chatgpt".into(),
        content: "report".into(),
        reply_to: Some(received.id.clone()),
        attachments: vec![file(&b, &other.id, b"reply bytes")],
        ..cached
    };
    b.store.insert_message(&reply).unwrap();
    b.federation
        .mirror_local_message_to_federation(&b, &reply, &Default::default())
        .await;
    let mirrored = a
        .store
        .list_room_messages(&room.id, 10)
        .unwrap()
        .pop()
        .unwrap();
    assert_link(&b, &reply, &mirrored);
    check_file(&a, &mirrored, b"reply bytes");
    a.store
        .add_room_members(&room.id, &["other:human".into(), "chatgpt".into()])
        .unwrap();
    send(
        &b,
        &other.id,
        None,
        vec![file(&b, &other.id, b"reverse dispatch")],
    )
    .await;
    check_file(
        &a,
        &a.store
            .list_room_messages(&room.id, 10)
            .unwrap()
            .pop()
            .unwrap(),
        b"reverse dispatch",
    );
}

#[tokio::test]
async fn invalid_file_metadata_and_corrupt_chunks_never_publish_a_message() {
    let (a, b) = pair().await;
    let node = a.federation.config_snapshot().await.node_id;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let mut origin = b.store.get_remote_hub("other").unwrap().unwrap();
    origin.url = format!("http://{}", listener.local_addr().unwrap());
    b.store.upsert_remote_hub(&origin).unwrap();
    let router = axum::Router::new().route(
        "/api/v1/federation/attachment",
        axum::routing::post(|| async {
            axum::Json(json!({"data_b64":"YWJj"})) // abc
        }),
    );
    tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    provision_receiver(&b, &node, "other", "other:human", "source-room");
    let digest = flock_hub::webhook::sha256_hex(b"abc");
    for (name, size, hash) in [
        ("../escape", 3, digest.clone()),
        ("..\\escape", 3, digest.clone()),
        ("file", 2, digest.clone()),
        ("file", 21 * 1024 * 1024, digest.clone()),
        ("file", 3, "0".repeat(64)),
    ] {
        let error = handle_federation_rpc(&b,true,FederationCallerContext {verified_node_id:Some(&node),..Default::default()},
            "dispatch_message", json!({
                "origin_node_id":node,"origin_peer_id":"human","target_peer_id":"chatgpt",
                "origin_room_id":"source-room", "origin_message_id":"bad-file", "content":"file",
                "attachments":[{"transfer_id":uuid::Uuid::new_v4().to_string(),"size":size,"sha256":hash,"name":name}]
            })).await.unwrap_err();
        assert!(
            matches!(error, flock_core::FlockError::InvalidRequest(_)),
            "{error}"
        );
    }
    for room in b.store.list_rooms().unwrap() {
        assert!(b.store.list_room_messages(&room.id, 10).unwrap().is_empty());
        let dir = b.asset_paths.flock_home().join("attachments").join(room.id);
        assert!(!dir.exists() || std::fs::read_dir(dir).unwrap().next().is_none());
    }
    assert!(b.store.list_deliveries(None, 10).unwrap().is_empty());
}
