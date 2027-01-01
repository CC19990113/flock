//! Real room reader, deterministic waiter ordering, no timing sleeps.
use flock_core::{
    ChatMessage, DeliveryRecord, DeliveryStatus, HarnessKind, PeerEndpoint, PeerPermissions,
    PeerProfile,
};
use flock_hub::{HubState, inbox::ack_consumed_room_deliveries, queue::spawn_queue_worker};
use flock_store::FlockStore;
use futures_util::poll;
use serde_json::json;

#[tokio::test(flavor = "current_thread")]
async fn t03_bound_reply_has_exactly_one_receipt_even_with_anonymous_and_old_windows() {
    for anonymous_first in [true, false] {
        for sender in ["pi", "chatgpt"] {
            let state = HubState::new(FlockStore::open_in_memory().unwrap());
            let store = &state.store;
            for (id, kind) in [("chatgpt", HarnessKind::ChatGpt), ("pi", HarnessKind::Pi)] {
                store
                    .upsert_peer(&PeerProfile {
                        id: id.into(),
                        display_name: id.into(),
                        harness_kind: kind,
                        aliases: vec![],
                        capabilities: vec![],
                        description: String::new(),
                        endpoint: PeerEndpoint::Local,
                        permissions: PeerPermissions::default(),
                    })
                    .unwrap();
            }
            store.ensure_room(Some("R"), None).unwrap();
            store
                .set_room_members("R", &["chatgpt".into(), "pi".into()])
                .unwrap();
            let parent: ChatMessage = serde_json::from_value(json!({
                "id":"question","room_id":"R","from_peer":"chatgpt","from_session":"C2",
                "content":"need review","created_at":1
            }))
            .unwrap();
            store.insert_message(&parent).unwrap();
            // Synchronous attachment. On this current-thread runtime the worker cannot
            // run before all readers have observed the same publication.
            spawn_queue_worker(state.clone());
            let inbox = state.hub_inbox();
            let wait = |sid| {
                inbox.wait_room_messages(store, "R", Some("chatgpt"), sid, Some("question"), 30)
            };
            let mut anonymous = Box::pin(wait(None));
            let mut c1 = Box::pin(wait(Some("C1")));
            let mut c2 = Box::pin(wait(Some("C2")));
            let mut duplicate = Box::pin(wait(Some("C2")));
            if anonymous_first {
                assert!(poll!(&mut anonymous).is_pending());
                assert!(poll!(&mut c1).is_pending());
                assert!(poll!(&mut c2).is_pending());
            } else {
                assert!(poll!(&mut c2).is_pending());
                assert!(poll!(&mut c1).is_pending());
                assert!(poll!(&mut anonymous).is_pending());
            }
            assert!(poll!(&mut duplicate).is_pending());
            let msg: ChatMessage = serde_json::from_value(json!({
                "id":"answer","room_id":"R","from_peer":sender,"from_session":"C1",
                "reply_to":"question","content":"review","created_at":2
            }))
            .unwrap();
            let delivery: DeliveryRecord = serde_json::from_value(json!({
                "id":"receipt","message_id":"answer","room_id":"R","from_peer":sender,
                "target_peer":"chatgpt","target_session":"C2","status":"queued",
                "session_strategy":{"kind":"existing","session_id":"C2"},"created_at":2,"updated_at":2
            })).unwrap();
            store.insert_message(&msg).unwrap();
            store.insert_delivery(&delivery).unwrap();
            inbox.notify_room("R").await;
            let row = || store.get_delivery("receipt").unwrap().unwrap();
            assert_eq!(store.list_room_messages("R", 20).unwrap().len(), 2);
            if anonymous_first {
                let _observation = poll!(&mut anonymous);
                assert_eq!(row(), delivery, "anonymous reader must not ACK C2");
                let _old = poll!(&mut c1);
                assert_eq!(row(), delivery, "C1 must not ACK C2");
            }
            let page = poll!(&mut c2).map(|r| r.unwrap());
            let std::task::Poll::Ready(page) = page else {
                panic!("C2 lost its reply")
            };
            assert_eq!(page.messages, [msg]);
            assert_eq!(row().status, DeliveryStatus::Delivered);
            assert_eq!(row().target_session.as_deref(), Some("C2"));
            let done = row();
            assert!(poll!(&mut duplicate).is_pending(), "duplicate receipt");
            if !anonymous_first {
                let _observation = poll!(&mut anonymous);
                let _old = poll!(&mut c1);
            }
            for sid in [None, Some("C1"), Some("C2")] {
                ack_consumed_room_deliveries(&state, "chatgpt", sid, "R", &["answer".into()]).await;
                assert_eq!(row(), done);
            }
        }
    }
}

#[tokio::test(flavor = "current_thread")]
async fn human_observes_published_replies_without_a_session_or_a_second_receipt() {
    for registered in [false, true] {
        let state = HubState::new(FlockStore::open_in_memory().unwrap());
        let store = &state.store;
        store.ensure_room(Some("R"), None).unwrap();
        if registered {
            store
                .upsert_peer(&PeerProfile {
                    id: "human".into(),
                    display_name: "person".into(),
                    harness_kind: HarnessKind::ChatGpt,
                    aliases: vec![],
                    capabilities: vec![],
                    description: String::new(),
                    endpoint: PeerEndpoint::Local,
                    permissions: PeerPermissions::default(),
                })
                .unwrap();
        }
        spawn_queue_worker(state.clone());
        let inbox = state.hub_inbox();
        let mut wait =
            Box::pin(inbox.wait_room_messages(store, "R", Some("human"), None, None, 30));
        assert!(poll!(&mut wait).is_pending());
        for msg in [
            json!({"id":"question", "room_id":"R", "from_peer":"human","content":"need review","created_at":1}),
            json!({"id":"answer", "room_id":"R", "from_peer":"chatgpt","reply_to":"question","content":"review","created_at":2}),
        ] {
            store
                .insert_message(&serde_json::from_value(msg).unwrap())
                .unwrap();
        }
        let delivery: DeliveryRecord = serde_json::from_value(json!({
            "id":"receipt","message_id":"answer","room_id":"R","from_peer":"chatgpt",
            "target_peer":"human","status":"delivered","delivered_at":2,
            "session_strategy":{"kind":"auto"},"created_at":2,"updated_at":2
        }))
        .unwrap();
        store.insert_delivery(&delivery).unwrap();
        inbox.notify_room("R").await;
        let std::task::Poll::Ready(Ok(mut page)) = poll!(&mut wait) else {
            panic!("missing human reply, registered={registered}");
        };
        assert_eq!(page.messages.len(), 1);
        assert_eq!(page.messages[0].id, "answer");
        page.acknowledge(&state, flock_core::MAIN_CHANNEL_ID, None)
            .await;
        assert_eq!(page.formatted(store)[0]["action_required"], false);
        assert_eq!(store.get_delivery("receipt").unwrap().unwrap(), delivery);
    }
}

#[tokio::test(flavor = "current_thread")]
async fn t03_ack_requires_the_readers_store_session_channel_and_attempt() {
    let saved: DeliveryRecord = serde_json::from_value(json!({
        "id":"receipt","message_id":"task","room_id":"R","from_peer":"human",
        "target_peer":"chatgpt","target_session":"C2","status":"queued",
        "session_strategy":{"kind":"existing","session_id":"C2"},"created_at":2,"updated_at":2
    }))
    .unwrap();
    let open = || {
        let hub = HubState::new(FlockStore::open_in_memory().unwrap());
        let store = &hub.store;
        store.ensure_room(Some("R"), None).unwrap();
        store
            .upsert_peer(&PeerProfile {
                id: "chatgpt".into(),
                display_name: "agent".into(),
                harness_kind: HarnessKind::ChatGpt,
                aliases: vec![],
                capabilities: vec![],
                description: String::new(),
                endpoint: PeerEndpoint::Local,
                permissions: PeerPermissions::default(),
            })
            .unwrap();
        store.set_room_members("R", &["chatgpt".into()]).unwrap();
        for (id, created_at) in [("anchor", 1), ("task", 2)] {
            store.insert_message(&serde_json::from_value(json!({
                "id":id,"room_id":"R","from_peer":"human","content":id,"created_at":created_at
            })).unwrap()).unwrap();
        }
        store.insert_delivery(&saved).unwrap();
        spawn_queue_worker(hub.clone());
        hub
    };
    let (owner, other) = (open(), open());
    let wait = || {
        owner.hub_inbox.wait_room_messages(
            &owner.store,
            "R",
            Some("chatgpt"),
            Some("C2"),
            Some("anchor"),
            30,
        )
    };
    let mut page = wait().await.unwrap();
    let row = || owner.store.get_delivery("receipt").unwrap().unwrap();
    for (hub, channel, session) in [
        (&other, "main", Some("C2")),
        (&owner, "different", Some("C2")),
        (&owner, "main", None),
        (&owner, "main", Some("C1")),
    ] {
        page.acknowledge(hub, channel, session).await;
        assert_eq!(row(), saved);
        assert_eq!(other.store.get_delivery("receipt").unwrap().unwrap(), saved);
        assert_eq!(page.formatted(&owner.store)[0]["action_required"], false);
    }

    // Recreate a queued record with the same ID, owner and target, but a new attempt.
    let next = DeliveryRecord {
        attempts: 1,
        ..saved.clone()
    };
    let updated = owner
        .store
        .update_delivery_if_current(&saved, &next, true)
        .unwrap()
        .unwrap();
    page.acknowledge(&owner, "main", Some("C2")).await;
    assert_eq!(row(), updated);
    assert_eq!(page.formatted(&owner.store)[0]["action_required"], false);

    let mut fresh = wait().await.unwrap();
    fresh.acknowledge(&owner, "main", Some("C2")).await;
    assert_eq!(row().status, DeliveryStatus::Delivered);
    assert_eq!(row().attempts, 1);
    assert_eq!(fresh.formatted(&owner.store)[0]["action_required"], true);
    assert_eq!(fresh.formatted(&other.store)[0]["action_required"], false);
    assert_eq!(other.store.get_delivery("receipt").unwrap().unwrap(), saved);
}

#[tokio::test(flavor = "current_thread")]
async fn t03_remote_namesake_in_a_channel_does_not_authorize_a_local_receipt() {
    let hub = HubState::new(FlockStore::open_in_memory().unwrap());
    let store = &hub.store;
    store.ensure_room(Some("R"), None).unwrap();
    store
        .upsert_peer(&PeerProfile {
            id: "chatgpt".into(),
            display_name: "agent".into(),
            harness_kind: HarnessKind::ChatGpt,
            aliases: vec![],
            capabilities: vec![],
            description: String::new(),
            endpoint: PeerEndpoint::Local,
            permissions: PeerPermissions::default(),
        })
        .unwrap();
    store
        .set_room_members("R", &["chatgpt".into(), "pi".into()])
        .unwrap();
    let local = hub.federation.config_snapshot().await.node_id;
    spawn_queue_worker(hub.clone());
    for (node, allowed) in [("remote-node", false), (local.as_str(), true)] {
        let key = flock_core::RoomChannelKey::new(&[(node.into(), "chatgpt".into())]).unwrap();
        let channel = store
            .ensure_room_channel(
                "R",
                &key,
                "review",
                "human",
                flock_store::RoomChannelRole::Authority,
                None,
            )
            .unwrap()
            .channel_id;
        let mut wait = Box::pin(hub.hub_inbox.wait_room_messages_in_channel(
            store,
            "R",
            &channel,
            Some("chatgpt"),
            Some("C2"),
            None,
            30,
        ));
        assert!(poll!(&mut wait).is_pending());
        let message: ChatMessage = serde_json::from_value(json!({
            "id":node,"room_id":"R","from_peer":"human","content":"review","created_at":2
        }))
        .unwrap();
        let delivery: DeliveryRecord = serde_json::from_value(json!({
            "id":node,"message_id":node,"room_id":"R","from_peer":"human",
            "target_peer":"chatgpt","target_session":"C2","status":"queued",
            "session_strategy":{"kind":"existing","session_id":"C2"},"created_at":2,"updated_at":2
        }))
        .unwrap();
        store.insert_message_in_channel(&message, &channel).unwrap();
        store.insert_delivery(&delivery).unwrap();
        hub.hub_inbox.notify_channel("R", &channel).await;
        let std::task::Poll::Ready(Ok(mut page)) = poll!(&mut wait) else {
            panic!("missing observation");
        };
        page.acknowledge(&hub, &channel, Some("C2")).await;
        assert_eq!(page.formatted(store)[0]["action_required"], allowed);
        let current = store.get_delivery(node).unwrap().unwrap();
        if allowed {
            assert_eq!(current.status, DeliveryStatus::Delivered);
        } else {
            assert_eq!(current, delivery);
        }
    }
}
