use flock_core::{
    ChatMessage, DeliveryRecord, DeliveryStatus, FlockError, MAIN_CHANNEL_ID, Result,
    RoomChannelKey, SessionStrategy,
};
use flock_store::{
    AWAITING_DISPATCH_START, FlockStore, RoomChannelRole, room_requests::RequestOrigin,
};

fn message(id: &str, peer: &str, reply_to: Option<&str>) -> ChatMessage {
    ChatMessage {
        id: id.into(),
        room_id: "r".into(),
        from_peer: peer.into(),
        from_session: (peer != "human").then(|| format!("{peer}-2")),
        content: id.into(),
        reply_to: reply_to.map(str::to_string),
        hop_count: 0,
        attachments: Vec::new(),
        created_at: 42,
        token_usage: None,
    }
}

fn task(msg: &ChatMessage, target: &str) -> DeliveryRecord {
    DeliveryRecord {
        id: format!("{}-{target}", msg.id),
        room_id: msg.room_id.clone(),
        message_id: msg.id.clone(),
        from_peer: msg.from_peer.clone(),
        target_peer: target.into(),
        target_session: Some(format!("{target}-2")),
        session_strategy: SessionStrategy::Auto,
        status: DeliveryStatus::Queued,
        attempts: 0,
        last_error: None,
        debounce_until: None,
        next_retry_at: None,
        created_at: 42,
        updated_at: 42,
        delivered_at: None,
        lease_until: None,
        wait_reason: None,
        remote_delivery_id: None,
        remote_status: None,
        remote_wait_reason: None,
        model: None,
    }
}

fn publish(
    store: &FlockStore,
    msg: &ChatMessage,
    channel: &str,
    deliveries: &[DeliveryRecord],
    origin: RequestOrigin<'_>,
) -> Result<()> {
    store.publish_room_request(
        msg,
        Some(channel),
        None,
        "Review",
        "local",
        deliveries,
        None,
        &origin,
    )?;
    Ok(())
}

fn setup(store: &FlockStore) {
    store.ensure_room(Some("r"), None).unwrap();
    let root = message("root", "human", None);
    publish(
        store,
        &root,
        MAIN_CHANNEL_ID,
        &[task(&root, "claude")],
        Default::default(),
    )
    .unwrap();
}

fn pair() -> RoomChannelKey {
    RoomChannelKey::new(&[
        ("local".into(), "claude".into()),
        ("local".into(), "codex".into()),
    ])
    .unwrap()
}

fn channel(store: &FlockStore) {
    store
        .ensure_room_channel(
            "r",
            &pair(),
            "Review",
            "claude",
            RoomChannelRole::Authority,
            Some("review"),
        )
        .unwrap();
}

fn ask(store: &FlockStore) -> Result<()> {
    let msg = message("ask", "claude", None);
    publish(
        store,
        &msg,
        "review",
        &[task(&msg, "codex")],
        RequestOrigin {
            parent_message_id: Some("root"),
            ..Default::default()
        },
    )
}

#[test]
fn t13_human_quotes_are_independent_while_supplements_stop_with_the_root_after_restart() {
    let dir = tempfile::tempdir().unwrap();
    let store = FlockStore::open(dir.path()).unwrap();
    setup(&store);
    let supplement = RequestOrigin {
        supplement_request_id: Some("root"),
        ..Default::default()
    };
    let more = message("more", "human", Some("root"));
    publish(&store, &more, "main", &[task(&more, "claude")], supplement).unwrap();
    let quote = message("quote", "human", Some("more"));
    publish(
        &store,
        &quote,
        "main",
        &[task(&quote, "claude")],
        Default::default(),
    )
    .unwrap();
    drop(store);

    let store = FlockStore::open(dir.path()).unwrap();
    let (all, changed) = store
        .stop_room_request_with_changes("root")
        .unwrap()
        .unwrap();
    assert_eq!(all.len(), 2);
    assert_eq!(changed.len(), 2);
    assert!(
        changed
            .iter()
            .all(|d| d.status == DeliveryStatus::Cancelled)
    );
    assert!(
        store
            .stop_room_request_with_changes("root")
            .unwrap()
            .unwrap()
            .1
            .is_empty()
    );
    let requests = store
        .room_requests_for_messages("r", &["root".into(), "more".into(), "quote".into()])
        .unwrap();
    assert_eq!(requests["more"].request_id, "root");
    assert_eq!(
        requests["more"].parent_turn_id.as_deref(),
        Some("root-claude")
    );
    assert!(requests["more"].request_stopped && requests["root"].request_stopped);
    assert!(!requests["quote"].request_stopped);
    assert_eq!(requests["quote"].root_request_id, "quote");
    assert_eq!(
        store.get_delivery("quote-claude").unwrap().unwrap().status,
        DeliveryStatus::Queued
    );
    let next = message("next", "human", Some("root"));
    assert!(publish(&store, &next, "main", &[task(&next, "claude")], supplement).is_err());
    assert!(store.get_message("next").unwrap().is_none());
    publish(
        &store,
        &next,
        "main",
        &[task(&next, "claude")],
        Default::default(),
    )
    .unwrap();
    assert!(!store.request_is_stopped("next").unwrap());
    drop(store);

    let store = FlockStore::open(dir.path()).unwrap();
    assert!(store.request_is_stopped("more").unwrap());
    assert!(!store.request_is_stopped("next").unwrap());
    assert_eq!(
        store.get_delivery("more-claude").unwrap().unwrap().status,
        DeliveryStatus::Cancelled
    );
}

#[test]
fn t17_cross_channel_review_records_real_turns_and_a_return_to_the_source_session() {
    let store = FlockStore::open_in_memory().unwrap();
    setup(&store);
    channel(&store);
    ask(&store).unwrap();
    let child = store.room_request("r", "ask").unwrap().unwrap();
    assert_eq!(child.request_id, "ask");
    assert_eq!(child.root_request_id, "root");
    assert_eq!(child.return_peer, "claude");
    assert_eq!(child.return_session.as_deref(), Some("claude-2"));
    assert_eq!(child.return_message_id, "root");
    assert_eq!(child.return_channel_id, "main");
    assert_eq!(child.turn_id.as_deref(), Some("ask-codex"));
    assert_eq!(child.parent_turn_id.as_deref(), Some("root-claude"));
    assert!(
        store
            .get_message("ask")
            .unwrap()
            .unwrap()
            .reply_to
            .is_none()
    );
    let review = message("reviewed", "codex", Some("ask"));
    publish(
        &store,
        &review,
        "review",
        &[task(&review, "claude")],
        Default::default(),
    )
    .unwrap();
    let reviewed = store.room_request("r", "reviewed").unwrap().unwrap();
    assert_eq!(reviewed.request_id, "ask");
    assert_eq!(reviewed.turn_id, child.turn_id);
    assert_eq!(reviewed.parent_turn_id, child.parent_turn_id);
    let answer = message("answer", "claude", Some("root"));
    publish(&store, &answer, "main", &[], Default::default()).unwrap();
    let answer = store.room_request("r", "answer").unwrap().unwrap();
    assert_eq!(answer.request_id, "root");
    assert_eq!(answer.return_peer, "human");
    assert_eq!(answer.return_channel_id, "main");
    assert_eq!(answer.turn_id.as_deref(), Some("root-claude"));
    let stopped = store.stop_room_request("ask").unwrap().unwrap();
    assert_eq!(stopped.len(), 2);
    assert!(!store.request_is_stopped("root").unwrap());
    assert!(!store.request_is_stopped("answer").unwrap());
}

#[test]
fn t05_invalid_origin_rolls_back_allocated_channel_message_delivery_and_operation() {
    let store = FlockStore::open_in_memory().unwrap();
    setup(&store);
    store.ensure_room(Some("s"), None).unwrap();
    let mut msg = message("wrong", "claude", None);
    msg.from_session = Some("claude-1".into());
    let send = |msg: &ChatMessage| {
        store.publish_room_request(
            msg,
            None,
            Some(&pair()),
            "Review",
            "local",
            &[task(msg, "codex")],
            Some(("claude", "op", "payload")),
            &RequestOrigin {
                parent_message_id: Some("root"),
                ..Default::default()
            },
        )
    };
    assert!(matches!(send(&msg), Err(FlockError::InvalidRequest(_))));
    assert_eq!(store.list_room_channels("r").unwrap().len(), 1);
    msg.from_session = Some("claude-2".into());
    msg.room_id = "s".into();
    assert!(matches!(send(&msg), Err(FlockError::InvalidRequest(_))));
    assert_eq!(store.list_room_channels("s").unwrap().len(), 1);
    assert!(store.get_message("wrong").unwrap().is_none());
    assert!(store.get_delivery("wrong-codex").unwrap().is_none());
    msg.room_id = "r".into();
    assert!(send(&msg).unwrap().0);
    assert!(!send(&msg).unwrap().0);
    assert_eq!(store.list_room_channels("r").unwrap().len(), 2);
    assert!(store.room_request("s", "wrong").unwrap().is_none());
    let more = message("more", "human", None);
    let supplement = RequestOrigin {
        supplement_request_id: Some("root"),
        ..Default::default()
    };
    let sub = store.message_channel_id("r", "wrong").unwrap().unwrap();
    assert!(publish(&store, &more, &sub, &[], supplement).is_err());
    let mut other = more.clone();
    other.room_id = "s".into();
    assert!(publish(&store, &other, "main", &[], supplement).is_err());
    assert!(store.get_message("more").unwrap().is_none());
}

#[test]
fn t01_unknown_history_never_gains_ownership_or_runs_an_automatic_handoff() {
    let store = FlockStore::open_in_memory().unwrap();
    store.ensure_room(Some("r"), None).unwrap();
    let legacy = message("legacy", "human", None);
    store
        .insert_message_and_deliveries(&legacy, &[task(&legacy, "claude")])
        .unwrap();
    assert!(store.room_request("r", "legacy").unwrap().is_none());
    assert!(store.stop_room_request("legacy").unwrap().is_none());
    store.set_room_ai_handoff_enabled("r", true).unwrap();
    let reply = message("after", "claude", Some("legacy"));
    store
        .publish_handoff_reply(&reply, 0, |snapshot| {
            assert!(snapshot.root_at.is_none());
            (vec![], None)
        })
        .unwrap();
    assert!(store.room_request("r", "after").unwrap().is_none());
    let quoted = message("fresh", "human", Some("legacy"));
    publish(
        &store,
        &quoted,
        "main",
        &[task(&quoted, "codex")],
        Default::default(),
    )
    .unwrap();
    assert_eq!(
        store
            .room_request("r", "fresh")
            .unwrap()
            .unwrap()
            .request_id,
        "fresh"
    );
    assert_eq!(store.stop_request("legacy").unwrap().unwrap().len(), 1);
    assert!(!store.request_is_stopped("fresh").unwrap());
}

#[test]
fn t09_stop_returns_running_and_remote_targets_without_falsely_cancelling_them() {
    let store = FlockStore::open_in_memory().unwrap();
    store.ensure_room(Some("r"), None).unwrap();
    let root = message("multi", "human", None);
    let mut running = task(&root, "claude");
    running.status = DeliveryStatus::Dispatched;
    let mut reserved = task(&root, "pi");
    reserved.status = DeliveryStatus::Dispatched;
    reserved.wait_reason = Some(AWAITING_DISPATCH_START.into());
    let mut remote = task(&root, "remote");
    remote.status = DeliveryStatus::RemoteWaiting;
    publish(
        &store,
        &root,
        "main",
        &[running, reserved, remote],
        Default::default(),
    )
    .unwrap();
    assert!(
        store
            .room_request("r", "multi")
            .unwrap()
            .unwrap()
            .turn_id
            .is_none()
    );
    let (all, changed) = store
        .stop_room_request_with_changes("multi")
        .unwrap()
        .unwrap();
    assert_eq!(all.len(), 3);
    assert_eq!(changed.len(), 1);
    assert_eq!(changed[0].target_peer, "pi");
    assert_eq!(changed[0].status, DeliveryStatus::Cancelled);
    assert_eq!(all[0].status, DeliveryStatus::Dispatched);
    assert_eq!(all[2].status, DeliveryStatus::RemoteWaiting);
    let reply = message("late", "claude", Some("multi"));
    publish(&store, &reply, "main", &[], Default::default()).unwrap();
    let late = store.room_request("r", "late").unwrap().unwrap();
    assert_eq!(late.turn_id.as_deref(), Some("multi-claude"));
    assert!(late.request_stopped);
}

#[test]
fn t16_handoff_budget_and_stop_follow_cross_channel_ownership_only() {
    let store = FlockStore::open_in_memory().unwrap();
    setup(&store);
    channel(&store);
    ask(&store).unwrap();
    store.set_room_ai_handoff_enabled("r", true).unwrap();
    let unrelated = message("other", "human", Some("ask"));
    publish(
        &store,
        &unrelated,
        "review",
        &[task(&unrelated, "pi")],
        Default::default(),
    )
    .unwrap();
    let reply = message("first", "codex", Some("ask"));
    store
        .publish_handoff_reply(&reply, 0, |snapshot| {
            assert_eq!(snapshot.depth, 1);
            assert_eq!(snapshot.root_at, Some(42));
            assert!(!snapshot.stopped);
            assert!(!snapshot.in_flight.contains_key("pi"));
            assert_eq!(snapshot.in_flight.get("claude"), Some(&1));
            (vec![], None)
        })
        .unwrap();
    store.stop_room_request("root").unwrap().unwrap();
    assert!(store.request_is_stopped("ask").unwrap());
    let late = message("second", "codex", Some("ask"));
    store
        .publish_handoff_reply(&late, 0, |snapshot| {
            assert!(snapshot.stopped);
            (vec![], None)
        })
        .unwrap();
    assert!(store.request_is_stopped("second").unwrap());
    let invalid = message("restart", "codex", Some("ask"));
    assert!(
        publish(
            &store,
            &invalid,
            "review",
            &[task(&invalid, "pi")],
            Default::default()
        )
        .is_err()
    );
    assert!(store.get_message("restart").unwrap().is_none());
    assert!(!store.request_is_stopped("other").unwrap());
}

#[test]
fn t09_concurrent_stop_and_cross_channel_transfer_leave_no_pending_descendant() {
    let dir = tempfile::tempdir().unwrap();
    let store = FlockStore::open(dir.path()).unwrap();
    setup(&store);
    channel(&store);
    let other = FlockStore::attach_adapter(dir.path()).unwrap();
    let barrier = std::sync::Barrier::new(2);
    let committed = std::thread::scope(|scope| {
        let writer = scope.spawn(|| {
            barrier.wait();
            ask(&other)
        });
        barrier.wait();
        store.stop_room_request("root").unwrap().unwrap();
        writer.join().unwrap()
    });
    match committed {
        Ok(()) => {
            assert_eq!(
                store.get_delivery("ask-codex").unwrap().unwrap().status,
                DeliveryStatus::Cancelled
            );
            assert!(store.request_is_stopped("ask").unwrap());
        }
        Err(FlockError::InvalidRequest(err)) => {
            assert!(err.contains("stopped"));
            assert!(store.get_message("ask").unwrap().is_none());
        }
        Err(err) => panic!("{err}"),
    }
    assert!(store.list_pending_deliveries().unwrap().is_empty());
}

#[test]
fn t16_native_handoff_survives_reopen_and_is_scoped_to_attempt_topic_and_session() {
    let dir = tempfile::tempdir().unwrap();
    let store = FlockStore::open(dir.path()).unwrap();
    setup(&store);
    channel(&store);
    store.set_room_ai_handoff_enabled("r", true).unwrap();
    let attempt = |db: &FlockStore, n| {
        db.update_delivery("root-claude", DeliveryStatus::Dispatched, Some("claude-2"),
            Some(n), None, None, None).unwrap().unwrap();
    };
    attempt(&store, 1);
    let body = message("body", "claude", Some("root"));
    store.publish_handoff_reply(&body, 42, |_| (vec![task(&body, "codex")], None)).unwrap();
    drop(store);
    let store = FlockStore::open(dir.path()).unwrap();
    let tool = message("tool", "claude", Some("root"));
    let send = |session: &str, topic: &str| {
        let mut target = task(&tool, "codex");
        target.target_session = Some(session.to_owned());
        target.session_strategy = SessionStrategy::Existing {
            session_id: session.to_owned(),
            fallback_to_new: false,
        };
        store.publish_room_request(&tool, Some("main"), None, "Review", "local",
            &[target], None, &RequestOrigin {round_topic: Some(topic), ..Default::default()})
    };
    assert!(matches!(send("C1", "review"), Err(FlockError::Conflict(_))));
    ask(&store).unwrap();
    assert!(store.get_message("ask").unwrap().is_none());
    let (created, saved, rows, _) = send("codex-2", " review ").unwrap();
    assert!(!created);
    assert_eq!(saved.id, body.id);
    assert_eq!(rows[0].id, "body-codex");
    assert!(send("codex-2", "security").unwrap().0);
    attempt(&store, 2);
    let second = message("attempt2", "claude", Some("root"));
    store.publish_handoff_reply(&second, 42, |s| {
        assert!(s.previous.is_empty(), "the first attempt should not suppress a retry");
        (vec![task(&second, "codex")], None)
    }).unwrap();
    assert_eq!(store.list_deliveries_for_message("attempt2").unwrap().len(), 1);
}

#[test]
fn t16_cross_channel_tool_and_body_share_a_turn_but_independent_quotes_do_not() {
    let store = FlockStore::open_in_memory().unwrap();
    setup(&store);
    channel(&store);
    ask(&store).unwrap();
    store.set_room_ai_handoff_enabled("r", true).unwrap();
    let reply = message("fallback", "claude", Some("root"));
    store
        .publish_handoff_reply(&reply, 42, |snapshot| {
            assert_eq!(snapshot.previous, ["codex"]);
            (vec![], None)
        })
        .unwrap();
    let transcript = store.room_request("r", "fallback").unwrap().unwrap();
    assert_eq!(transcript.purpose.as_deref(), Some("message"));
    assert_eq!(transcript.root_request_id, "root");
    // A real answer may still have no local route, e.g. a remote
    // requester. Prior handoffs alone cannot decide its purpose.
    let direct = message("remote-answer", "claude", Some("root"));
    store
        .publish_handoff_reply_with_updates(
            &direct,
            42,
            "local",
            flock_store::NativeReplyRoute::Direct(None),
            &mut Vec::new(),
            |snapshot| {
                assert_eq!(snapshot.previous, ["codex"]);
                (vec![], None)
            },
        )
        .unwrap();
    let answer = store.room_request("r", "remote-answer").unwrap().unwrap();
    assert_eq!(answer.purpose.as_deref(), Some("answer"));
    let quoted = message("quote", "human", Some("root"));
    publish(
        &store,
        &quoted,
        "main",
        &[task(&quoted, "claude")],
        Default::default(),
    )
    .unwrap();
    let next = message("fallback2", "claude", Some("quote"));
    store
        .publish_handoff_reply(&next, 42, |snapshot| {
            assert!(snapshot.previous.is_empty());
            (vec![task(&next, "codex")], None)
        })
        .unwrap();
    assert_eq!(
        store
            .room_request("r", "fallback2")
            .unwrap()
            .unwrap()
            .root_request_id,
        "quote"
    );
}

#[test]
fn t20_federated_additional_target_preserves_one_request_and_never_reopens_it() {
    let store = FlockStore::open_in_memory().unwrap();
    store.ensure_room(Some("r"), None).unwrap();
    let question = message("question", "human", None);
    store
        .publish_federated_message(
            Some(&question),
            Some(("hub", "external")),
            &[task(&question, "claude")],
            Some(("hub", "origin-1", "remote")),
        )
        .unwrap();
    let one = store.room_request("r", "question").unwrap().unwrap();
    assert_eq!(one.turn_id.as_deref(), Some("question-claude"));
    store
        .publish_federated_message(
            None,
            None,
            &[task(&question, "codex")],
            Some(("hub", "origin-2", "remote")),
        )
        .unwrap();
    let multi = store.room_request("r", "question").unwrap().unwrap();
    assert_eq!(multi.request_id, one.request_id);
    assert!(multi.turn_id.is_none());
    let reply = message("response", "codex", Some("question"));
    store
        .publish_federated_message(Some(&reply), Some(("hub", "reply")), &[], None)
        .unwrap();
    let result = store.room_request("r", "response").unwrap().unwrap();
    assert_eq!(result.turn_id.as_deref(), Some("question-codex"));
    assert_eq!(result.request_id, one.request_id);
    assert_eq!(
        store.stop_room_request("question").unwrap().unwrap().len(),
        2
    );
    assert!(
        store
            .publish_federated_message(
                None,
                None,
                &[task(&question, "pi")],
                Some(("hub", "origin-3", "remote"))
            )
            .is_err()
    );
    assert!(store.get_delivery("question-pi").unwrap().is_none());
}
