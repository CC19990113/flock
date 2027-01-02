use flock_core::{
    ChatMessage, DeliveryRecord, DeliveryStatus, RoomChannelKey, room_context::ContextError,
};
use flock_store::{
    FlockStore, RoomChannelRole, room_context::HandoffContext, room_requests::RequestOrigin,
};
use serde_json::json;

fn publish(
    store: &FlockStore,
    channel: &str,
    id: &str,
    content: &str,
    parent: Option<&str>,
    session: &str,
) -> (ChatMessage, DeliveryRecord) {
    let (sender, target) = if parent.is_some() {
        ("alpha", "beta")
    } else {
        ("human", "alpha")
    };
    let msg: ChatMessage = serde_json::from_value(json!({
        "room_id":"room", "id":id, "from_peer":sender, "from_session":parent.map(|_| "alpha-1"),
        "content":content, "created_at":42, "reply_to":parent.filter(|_| channel == "main")
    }))
    .unwrap();
    let d: DeliveryRecord = serde_json::from_value(json!({
        "id":format!("del-{id}"), "room_id":"room", "message_id":id, "from_peer":sender,
        "target_peer":target, "target_session":session, "status":"queued", "created_at":42, "updated_at":42
    })).unwrap();
    store
        .publish_room_request(
            &msg,
            Some(channel),
            None,
            "Review",
            "local",
            std::slice::from_ref(&d),
            None,
            &RequestOrigin {
                parent_message_id: parent,
                local_node_id: Some("local"),
                ..Default::default()
            },
        )
        .unwrap();
    (msg, d)
}

fn delivered(store: &FlockStore, d: &DeliveryRecord) -> DeliveryRecord {
    store
        .update_delivery(
            &d.id,
            DeliveryStatus::Delivered,
            None,
            None,
            None,
            None,
            Some(Some(43)),
        )
        .unwrap()
        .unwrap()
}

fn setup(store: &FlockStore) {
    store.ensure_room(Some("room"), None).unwrap();
    store
        .set_room_members("room", &["alpha".into(), "beta".into(), "gamma".into()])
        .unwrap();
    store.set_room_ai_handoff_enabled("room", true).unwrap();
    let (_, root) = publish(
        store,
        "main",
        "root",
        "Original question 🧩",
        None,
        "alpha-1",
    );
    delivered(store, &root);
}

fn ask(store: &FlockStore, id: &str, content: &str) -> (ChatMessage, DeliveryRecord) {
    publish(store, "main", id, content, Some("root"), "beta-1")
}

fn prepare(store: &FlockStore, (msg, d): &(ChatMessage, DeliveryRecord)) -> Option<HandoffContext> {
    store
        .prepare_handoff_context(d, msg, "main", "local", 1024)
        .unwrap()
}

#[test]
fn t16_only_live_turns_can_pin_the_original_and_immediate_reference() {
    let store = FlockStore::open_in_memory().unwrap();
    setup(&store);
    let upstream = ask(&store, "source", "Specific issue");
    let msg = serde_json::from_value(json!({
        "room_id":"room", "id":"nested", "from_peer":"beta", "from_session":"beta-1",
        "content":"Please verify", "created_at":42, "reply_to":"source"
    }))
    .unwrap();
    let route: DeliveryRecord = serde_json::from_value(json!({
        "id":"d-nested", "room_id":"room", "message_id":"nested", "from_peer":"beta",
        "target_peer":"gamma", "target_session":"gamma-1", "status":"queued", "created_at":42, "updated_at":42
    })).unwrap();
    store
        .publish_room_request(
            &msg,
            Some("main"),
            None,
            "Main",
            "local",
            std::slice::from_ref(&route),
            None,
            &Default::default(),
        )
        .unwrap();
    let nested = (msg, route);
    assert!(prepare(&store, &nested).is_none());
    delivered(&store, &upstream.1);
    let prompt = prepare(&store, &nested).unwrap();
    for expected in [
        "[Original root human]\nOriginal question 🧩",
        "[Reference source alpha]\nSpecific issue",
        "[Request nested beta]\nPlease verify",
    ] {
        assert_eq!(prompt.text().matches(expected).count(), 1);
    }
    store
        .set_room_members("room", &["alpha".into(), "beta".into()])
        .unwrap();
    assert!(prepare(&store, &nested).is_none());
}

#[test]
fn t16_tied_rows_receipts_and_restarts_keep_each_session_independent() {
    let dir = tempfile::tempdir().unwrap();
    let store = FlockStore::open(dir.path()).unwrap();
    setup(&store);
    let first = ask(&store, "z", "First request");
    let second = ask(&store, "a", "Next request");
    let late = prepare(&store, &first).unwrap();
    assert!(!late.text().contains("Next request"));
    let context = prepare(&store, &second).unwrap();
    assert!(context.text().contains("First request"));
    assert_eq!(context.text().matches("Next request").count(), 1);
    let mut fake = second.1.clone();
    fake.status = DeliveryStatus::Delivered;
    fake.delivered_at = Some(43);
    assert!(!store.confirm_handoff_context(&context, &fake).unwrap());
    assert_eq!(prepare(&store, &second).unwrap().text(), context.text());
    let receipt = delivered(&store, &second.1);
    assert!(store.confirm_handoff_context(&context, &receipt).unwrap());
    assert!(!store.confirm_handoff_context(&context, &receipt).unwrap());
    assert!(prepare(&store, &first).is_none());
    let stale = delivered(&store, &first.1);
    assert!(!store.confirm_handoff_context(&late, &stale).unwrap());
    drop(store);

    let store = FlockStore::open(dir.path()).unwrap();
    let third = ask(&store, "u", "Third request");
    let after = prepare(&store, &third).unwrap();
    assert!(after.text().contains("Original question 🧩"));
    assert!(!after.text().contains("First request"));
    assert!(!after.text().contains("Next request"));
    let independent = publish(
        &store,
        "main",
        "v",
        "Different session",
        Some("root"),
        "beta-2",
    );
    let different = prepare(&store, &independent).unwrap();
    assert!(different.text().contains("First request"));
    assert!(different.text().contains("Third request"));
}

#[test]
fn t16_subchannel_cannot_read_the_source_channel_or_another_nodes_history() {
    let store = FlockStore::open_in_memory().unwrap();
    setup(&store);
    ask(&store, "main-ask", "Private main text");
    let key = RoomChannelKey::new(&[
        ("local".into(), "alpha".into()),
        ("local".into(), "beta".into()),
    ])
    .unwrap();
    store
        .ensure_room_channel(
            "room",
            &key,
            "Review",
            "alpha",
            RoomChannelRole::Authority,
            Some("review"),
        )
        .unwrap();
    publish(
        &store,
        "review",
        "x",
        "Local history",
        Some("root"),
        "beta-1",
    );
    let (msg, d) = publish(
        &store,
        "review",
        "y",
        "Review request",
        Some("root"),
        "beta-1",
    );
    let context = store
        .prepare_handoff_context(&d, &msg, "review", "local", 1024)
        .unwrap()
        .unwrap();
    assert!(!context.text().contains("Original question"));
    assert!(!context.text().contains("Private main text"));
    assert!(context.text().contains("Local history"));
    assert_eq!(context.text().matches("Review request").count(), 1);
    for (channel, node) in [("review", "other"), ("main", "local")] {
        assert!(
            store
                .prepare_handoff_context(&d, &msg, channel, node, 1024)
                .unwrap()
                .is_none()
        );
    }
    let receipt = delivered(&store, &d);
    assert!(store.confirm_handoff_context(&context, &receipt).unwrap());
    let main = ask(&store, "after", "Continue on main");
    let main = prepare(&store, &main).unwrap();
    assert!(main.text().contains("Private main text"));
    assert!(!main.text().contains("Local history"));
}

#[test]
fn t16_byte_limit_pins_required_text_and_ignores_unrelated_or_unroutable_content() {
    let store = FlockStore::open_in_memory().unwrap();
    setup(&store);
    ask(&store, "long", &"早".repeat(512));
    publish(
        &store,
        "main",
        "other",
        "Unrelated question",
        None,
        "alpha-1",
    );
    ask(&store, "short", "Recent facts 🌏");
    let (msg, d) = ask(&store, "request", "Review this");
    let context = store
        .prepare_handoff_context(&d, &msg, "main", "local", 210)
        .unwrap()
        .unwrap();
    assert!(context.text().len() <= 210);
    for content in [
        "Original question 🧩",
        "Recent facts 🌏",
        "Review this",
        "[earlier history omitted]",
    ] {
        assert!(context.text().contains(content));
    }
    assert!(!context.text().contains('早'));
    assert!(!context.text().contains("Unrelated question"));
    assert!(matches!(
        store.prepare_handoff_context(&d, &msg, "main", "local", 4),
        Err(ContextError::BudgetTooSmall)
    ));
    let mut forged = d.clone();
    forged.target_peer = "gamma".into();
    assert!(prepare(&store, &(msg.clone(), forged)).is_none());
    let new = publish(
        &store,
        "main",
        "new",
        "Unbound",
        Some("root"),
        "__new__:room:new",
    );
    assert!(prepare(&store, &new).is_none());
    store.set_room_ai_handoff_enabled("room", false).unwrap();
    assert!(prepare(&store, &(msg, d)).is_none());
}
