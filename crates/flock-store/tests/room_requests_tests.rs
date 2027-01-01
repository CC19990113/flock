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

fn outcome_revision(store: &FlockStore, id: &str, expected: &str) -> u64 {
    let outcomes = store.room_request_outcomes("r", &[id]).unwrap();
    assert_eq!(outcomes[id].status, expected, "request {id}");
    outcomes[id].revision
}

fn receipt(msg: &ChatMessage, target: &str) -> DeliveryRecord {
    let mut row = task(msg, target);
    row.status = DeliveryStatus::Delivered;
    row.attempts = 1;
    row.delivered_at = Some(msg.created_at);
    if target == "human" {
        row.target_session = None;
    }
    row
}

fn set_attempt(store: &FlockStore, id: &str, status: DeliveryStatus, attempt: u32) {
    let at = (status == DeliveryStatus::Delivered).then_some(43);
    store
        .update_delivery(id, status, None, Some(attempt), None, None, Some(at))
        .unwrap()
        .unwrap();
}

#[test]
fn t10_outcome_needs_a_delivered_return_even_after_acceptance_and_progress() {
    let store = FlockStore::open_in_memory().unwrap();
    setup(&store);
    set_attempt(&store, "root-claude", DeliveryStatus::Delivered, 1);
    outcome_revision(&store, "root", "pending_answer");

    let progress = message("progress", "claude", Some("root"));
    publish(
        &store,
        &progress,
        "main",
        &[receipt(&progress, "human")],
        RequestOrigin {
            purpose: Some("progress"),
            ..Default::default()
        },
    )
    .unwrap();
    outcome_revision(&store, "root", "pending_answer");
    let result = message("result", "claude", Some("root"));
    let mut back = task(&result, "human");
    back.target_session = None;
    publish(
        &store,
        &result,
        "main",
        &[back],
        RequestOrigin {
            purpose: Some("final"),
            ..Default::default()
        },
    )
    .unwrap();
    let pending = outcome_revision(&store, "root", "pending_answer");
    let queued = store.get_delivery("result-human").unwrap().unwrap();
    let unknown = DeliveryRecord {
        status: DeliveryStatus::Dispatched,
        attempts: 1,
        wait_reason: Some(flock_store::DISPATCH_RESULT_UNKNOWN.into()),
        ..queued.clone()
    };
    store
        .update_delivery_if_current(&queued, &unknown, true)
        .unwrap()
        .unwrap();
    let unconfirmed = outcome_revision(&store, "root", "unconfirmed");
    assert!(unconfirmed > pending);
    set_attempt(&store, "result-human", DeliveryStatus::Failed, 1);
    let failed = outcome_revision(&store, "root", "failed");
    assert!(failed > unconfirmed);
    store.retry_delivery("result-human").unwrap().unwrap();
    let retry = outcome_revision(&store, "root", "pending_answer");
    assert!(retry > failed);
    set_attempt(&store, "result-human", DeliveryStatus::Delivered, 2);
    assert!(outcome_revision(&store, "root", "delivered") > retry);

    // Local Pull has no second ACK. An exact explicit return is still
    // evidence when the source remains Dispatched/local_pull_taken.
    let pull = message("pull", "human", None);
    let mut pending = task(&pull, "codex");
    pending.wait_reason = Some(flock_store::LOCAL_PULL_PENDING.into());
    publish(&store, &pull, "main", &[pending], Default::default()).unwrap();
    let row = store.pending_local_pull("codex").unwrap().pop().unwrap();
    let taken = DeliveryRecord {
        status: DeliveryStatus::Dispatched,
        attempts: 1,
        wait_reason: Some(flock_store::LOCAL_PULL_TAKEN.into()),
        ..row.clone()
    };
    store
        .update_delivery_if_current(&row, &taken, true)
        .unwrap()
        .unwrap();
    outcome_revision(&store, "pull", "unconfirmed");
    let result = message("pull-answer", "codex", Some("pull"));
    publish(
        &store,
        &result,
        "main",
        &[receipt(&result, "human")],
        Default::default(),
    )
    .unwrap();
    outcome_revision(&store, "pull", "delivered");
}

#[test]
fn t06_outcomes_count_each_target_once_and_include_authenticated_remote_returns() {
    let store = FlockStore::open_in_memory().unwrap();
    store.ensure_room(Some("r"), None).unwrap();
    for id in ["partial", "failed"] {
        let q = message(id, "human", None);
        let mut first = task(&q, "west:pi");
        first.attempts = 1;
        first.status = if id == "partial" {
            DeliveryStatus::RemoteWaiting
        } else {
            DeliveryStatus::Failed
        };
        let mut second = task(&q, "claude");
        second.attempts = 1;
        second.status = DeliveryStatus::Failed;
        publish(&store, &q, "main", &[first, second], Default::default()).unwrap();
        assert!(
            store
                .room_request("r", id)
                .unwrap()
                .unwrap()
                .turn_id
                .is_none()
        );
    }
    // A v1 reply can arrive before the RPC provides a remote_delivery_id.
    // Even two different posts by the same sender satisfy only one target.
    for id in ["remote-answer", "remote-followup"] {
        let answer = message(id, "west:pi", Some("partial"));
        store
            .publish_federated_reply(
                &answer,
                Some(("west", id)),
                true,
                false,
                Some(receipt(&answer, "human")),
            )
            .unwrap();
    }
    let batch = store
        .room_request_outcomes("r", &["partial", "failed"])
        .unwrap();
    assert_eq!(batch["partial"].status, "partial_success");
    assert_eq!(batch["failed"].status, "failed");
    // Even a valid federation link and a transport ACK cannot establish an
    // authenticated return. A generic publication has no source attempt.
    let unproven = message("unproven", "human", None);
    let mut target = receipt(&unproven, "west:pi");
    target.remote_status = Some(DeliveryStatus::Delivered);
    publish(&store, &unproven, "main", &[target], Default::default()).unwrap();
    let linked = message("linked", "west:pi", Some("unproven"));
    store
        .publish_federated_message(
            Some(&linked),
            Some(("west", "linked")),
            &[receipt(&linked, "human")],
            None,
        )
        .unwrap();
    outcome_revision(&store, "unproven", "pending_answer");
}

#[test]
fn t20_a_legacy_ack_without_session_needs_an_authenticated_return_receipt() {
    let store = FlockStore::open_in_memory().unwrap();
    store.ensure_room(Some("r"), None).unwrap();
    for id in ["bare-ack", "ack-with-remote-id"] {
        let q = message(id, "human", None);
        let mut route = receipt(&q, "west:pi");
        route.target_session = None;
        if id == "ack-with-remote-id" {
            route.remote_delivery_id = Some("remote-id".into());
            route.remote_status = Some(DeliveryStatus::Delivered);
        }
        publish(&store, &q, "main", &[route.clone()], Default::default()).unwrap();
        let before = outcome_revision(&store, id, "pending_answer");
        let no_receipt = message(&format!("{id}-text"), "west:pi", Some(id));
        let changed = store
            .publish_federated_reply(&no_receipt, None, true, false, None)
            .unwrap();
        assert!(changed.is_empty());
        assert_eq!(store.get_delivery(&route.id).unwrap(), Some(route.clone()));
        outcome_revision(&store, id, "pending_answer");
        let answer = message(&format!("{id}-answer"), "west:pi", Some(id));
        let changed = store
            .publish_federated_reply(
                &answer,
                Some(("west", &answer.id)),
                true,
                false,
                Some(receipt(&answer, "human")),
            )
            .unwrap();
        assert!(outcome_revision(&store, id, "delivered") > before);
        assert_eq!(changed.len(), 2);
        let updated = store.get_delivery(&route.id).unwrap().unwrap();
        assert_eq!(updated, changed[1]);
        assert_eq!(updated.target_session, answer.from_session);
        assert!(updated.updated_at > route.updated_at);
        route.target_session = answer.from_session;
        route.updated_at = updated.updated_at;
        assert_eq!(updated, route);
    }
}

#[test]
fn t20_a_late_v1_reply_cannot_satisfy_a_retried_turn_even_after_ack() {
    let store = FlockStore::open_in_memory().unwrap();
    store.ensure_room(Some("r"), None).unwrap();
    let q = message("retry", "human", None);
    let mut route = receipt(&q, "west:pi");
    route.attempts = 2;
    route.remote_delivery_id = Some("new-attempt".into());
    route.remote_status = Some(DeliveryStatus::Delivered);
    publish(&store, &q, "main", &[route.clone()], Default::default()).unwrap();
    let before = outcome_revision(&store, "retry", "pending_answer");
    let answer = message("late", "west:pi", Some("retry"));
    let changed = store
        .publish_federated_reply(
            &answer,
            Some(("west", "old-attempt-reply")),
            true,
            false,
            Some(receipt(&answer, "human")),
        )
        .unwrap();
    assert!(outcome_revision(&store, "retry", "unconfirmed") > before);
    assert!(changed.is_empty());
    assert_eq!(store.get_message("late").unwrap(), Some(answer));
    let request = store.room_request("r", "late").unwrap().unwrap();
    assert_eq!(request.purpose.as_deref(), Some("message"));
    assert!(
        store
            .list_deliveries_for_message("late")
            .unwrap()
            .is_empty()
    );
    assert!(
        store
            .reconcile_federated_reply("r", "late", "west:pi")
            .unwrap()
            .is_none()
    );
    assert_eq!(store.get_delivery(&route.id).unwrap(), Some(route));
    outcome_revision(&store, "retry", "unconfirmed");
}

#[test]
fn t17_outcome_keeps_a_child_review_separate_from_the_coordinators_final() {
    let store = FlockStore::open_in_memory().unwrap();
    setup(&store);
    channel(&store);
    set_attempt(&store, "root-claude", DeliveryStatus::Delivered, 1);
    ask(&store).unwrap();
    set_attempt(&store, "ask-codex", DeliveryStatus::Delivered, 1);
    let review = message("reviewed", "codex", Some("ask"));
    let back = receipt(&review, "claude");
    let (published, _, _) = store
        .publish_handoff_reply_with_return(&review, 42, "local", Some(&back), |_| (vec![], None))
        .unwrap();
    assert!(published);
    let before = store.room_request_outcomes("r", &["root", "ask"]).unwrap();
    assert_eq!(before["ask"].status, "delivered");
    assert_eq!(before["root"].status, "pending_summary");
    let result = message("result", "claude", Some("root"));
    publish(
        &store,
        &result,
        "main",
        &[receipt(&result, "human")],
        RequestOrigin {
            purpose: Some("final"),
            ..Default::default()
        },
    )
    .unwrap();
    assert!(outcome_revision(&store, "root", "delivered") > before["root"].revision);
    outcome_revision(&store, "ask", "delivered");
}

#[test]
fn t06_a_ready_review_does_not_stand_in_for_a_second_independent_target() {
    let store = FlockStore::open_in_memory().unwrap();
    store.ensure_room(Some("r"), None).unwrap();
    channel(&store);
    let root = message("root", "human", None);
    publish(
        &store,
        &root,
        "main",
        &[receipt(&root, "claude"), receipt(&root, "pi")],
        Default::default(),
    )
    .unwrap();
    ask(&store).unwrap();
    set_attempt(&store, "ask-codex", DeliveryStatus::Delivered, 1);
    let review = message("review", "codex", Some("ask"));
    let back = receipt(&review, "claude");
    store
        .publish_handoff_reply_with_return(&review, 42, "local", Some(&back), |_| (vec![], None))
        .unwrap();
    outcome_revision(&store, "root", "pending_answer");
    for (peer, expected) in [("pi", "pending_summary"), ("claude", "delivered")] {
        let answer = message(&format!("{peer}-answer"), peer, Some("root"));
        publish(
            &store,
            &answer,
            "main",
            &[receipt(&answer, "human")],
            RequestOrigin {
                purpose: Some("final"),
                ..Default::default()
            },
        )
        .unwrap();
        outcome_revision(&store, "root", expected);
    }
}

#[test]
fn t17_an_earlier_review_cannot_advance_the_retried_request() {
    let store = FlockStore::open_in_memory().unwrap();
    setup(&store);
    channel(&store);
    set_attempt(&store, "root-claude", DeliveryStatus::Dispatched, 1);
    ask(&store).unwrap();
    set_attempt(&store, "ask-codex", DeliveryStatus::Delivered, 1);
    set_attempt(&store, "root-claude", DeliveryStatus::Failed, 1);
    store.retry_delivery("root-claude").unwrap().unwrap();
    set_attempt(&store, "root-claude", DeliveryStatus::Dispatched, 2);
    let review = message("late-review", "codex", Some("ask"));
    let back = receipt(&review, "claude");
    store
        .publish_handoff_reply_with_return(&review, 42, "local", Some(&back), |_| (vec![], None))
        .unwrap();
    assert!(store.get_message("late-review").unwrap().is_some());
    assert!(
        store
            .list_deliveries_for_message("late-review")
            .unwrap()
            .is_empty()
    );
    outcome_revision(&store, "ask", "stopped");
    outcome_revision(&store, "root", "pending_answer");
    assert_eq!(
        store
            .continuation_parent("r", "late-review", "claude", Some("claude-2"))
            .unwrap(),
        None
    );
}

#[test]
fn t09_retry_retires_only_its_previous_reviews_and_unstarted_returns() {
    for manual in [true, false] {
        let dir = tempfile::tempdir().unwrap();
        let store = FlockStore::open(dir.path()).unwrap();
        store.ensure_room(Some("r"), None).unwrap();
        channel(&store);
        let root = message("root", "human", None);
        publish(
            &store,
            &root,
            "main",
            &[task(&root, "claude"), task(&root, "pi")],
            Default::default(),
        )
        .unwrap();
        set_attempt(&store, "root-claude", DeliveryStatus::Dispatched, 1);
        set_attempt(&store, "root-pi", DeliveryStatus::Dispatched, 1);
        ask(&store).unwrap();
        let other = message("other", "pi", Some("root"));
        publish(
            &store,
            &other,
            "main",
            &[task(&other, "codex")],
            Default::default(),
        )
        .unwrap();
        let quote = message("quote", "human", Some("root"));
        publish(
            &store,
            &quote,
            "main",
            &[task(&quote, "claude")],
            Default::default(),
        )
        .unwrap();
        set_attempt(&store, "ask-codex", DeliveryStatus::Delivered, 1);
        let result = message("review", "codex", Some("ask"));
        let back = task(&result, "claude");
        store
            .publish_handoff_reply_with_return(&result, 42, "local", Some(&back), |_| {
                (vec![], None)
            })
            .unwrap();
        let reserved = DeliveryRecord {
            status: DeliveryStatus::Dispatched,
            wait_reason: Some(AWAITING_DISPATCH_START.into()),
            ..back.clone()
        };
        let reserved = store
            .update_delivery_if_current(&back, &reserved, true)
            .unwrap()
            .unwrap();
        let previous = store.get_delivery("root-claude").unwrap().unwrap();
        let next = DeliveryRecord {
            status: DeliveryStatus::Queued,
            ..previous.clone()
        };
        let (retry, retired) = if manual {
            set_attempt(&store, "root-claude", DeliveryStatus::Failed, 1);
            store.retry_delivery_with_changes("root-claude").unwrap()
        } else {
            store
                .update_delivery_with_changes(&previous, &next, false)
                .unwrap()
        };
        assert_eq!(retry.unwrap().status, DeliveryStatus::Queued);
        assert!(
            retired
                .iter()
                .any(|d| d.id == back.id && d.status == DeliveryStatus::Cancelled)
        );
        assert!(
            store
                .start_reserved_deliveries(&[reserved])
                .unwrap()
                .is_none()
        );
        drop(store);
        let store = FlockStore::open(dir.path()).unwrap();
        assert!(store.request_is_stopped("ask").unwrap());
        assert!(!store.request_is_stopped("root").unwrap());
        assert_eq!(
            store.get_delivery(&back.id).unwrap().unwrap().status,
            DeliveryStatus::Cancelled
        );
        for id in ["other-codex", "quote-claude"] {
            assert_eq!(
                store.get_delivery(id).unwrap().unwrap().status,
                DeliveryStatus::Queued
            );
        }
        assert_eq!(
            store
                .continuation_parent("r", "review", "claude", Some("claude-2"))
                .unwrap(),
            None
        );
        set_attempt(&store, "root-claude", DeliveryStatus::Dispatched, 2);
        let new = message("new", "claude", Some("root"));
        publish(
            &store,
            &new,
            "main",
            &[task(&new, "codex")],
            Default::default(),
        )
        .unwrap();
        assert!(
            store
                .update_delivery_with_changes(&previous, &next, false)
                .unwrap()
                .0
                .is_none()
        );
        assert!(!store.request_is_stopped("new").unwrap());
        outcome_revision(&store, "root", "pending_answer");
    }
}

#[test]
fn t05_outcome_rejects_an_old_attempt_and_a_provisional_session_mismatch() {
    let store = FlockStore::open_in_memory().unwrap();
    setup(&store);
    set_attempt(&store, "root-claude", DeliveryStatus::Dispatched, 1);
    let old = message("old", "claude", Some("root"));
    publish(
        &store,
        &old,
        "main",
        &[receipt(&old, "human")],
        Default::default(),
    )
    .unwrap();

    // Attempt 1 has the right session. Attempt 2's tool speaks before
    // discovery and reports a different session than the adapter binds.
    let prior = store.get_delivery("root-claude").unwrap().unwrap();
    let next = DeliveryRecord {
        target_session: None,
        attempts: 2,
        ..prior.clone()
    };
    store
        .update_delivery_if_current(&prior, &next, true)
        .unwrap()
        .unwrap();
    let provisional = ChatMessage {
        from_session: Some("wrong-session".into()),
        ..message("provisional", "claude", Some("root"))
    };
    publish(
        &store,
        &provisional,
        "main",
        &[receipt(&provisional, "human")],
        Default::default(),
    )
    .unwrap();
    store
        .update_delivery(
            "root-claude",
            DeliveryStatus::Delivered,
            Some("claude-2"),
            Some(2),
            None,
            None,
            Some(Some(43)),
        )
        .unwrap()
        .unwrap();
    outcome_revision(&store, "root", "pending_answer");
    let current = message("current", "claude", Some("root"));
    publish(
        &store,
        &current,
        "main",
        &[receipt(&current, "human")],
        Default::default(),
    )
    .unwrap();
    outcome_revision(&store, "root", "delivered");
}

#[test]
fn t09_outcome_revision_survives_retry_restart_stop_and_late_answer() {
    let dir = tempfile::tempdir().unwrap();
    let store = FlockStore::open(dir.path()).unwrap();
    setup(&store);
    set_attempt(&store, "root-claude", DeliveryStatus::Failed, 1);
    let failed = outcome_revision(&store, "root", "failed");
    store.retry_delivery("root-claude").unwrap().unwrap();
    let retry = outcome_revision(&store, "root", "pending_answer");
    assert!(retry > failed);
    set_attempt(&store, "root-claude", DeliveryStatus::Dispatched, 2);
    store.stop_room_request("root").unwrap().unwrap();
    let stopped = outcome_revision(&store, "root", "stopped");
    assert!(stopped > retry);
    drop(store);

    let store = FlockStore::open(dir.path()).unwrap();
    assert_eq!(outcome_revision(&store, "root", "stopped"), stopped);
    set_attempt(&store, "root-claude", DeliveryStatus::Delivered, 2);
    let late = message("late", "claude", Some("root"));
    publish(
        &store,
        &late,
        "main",
        &[receipt(&late, "human")],
        Default::default(),
    )
    .unwrap();
    assert!(store.get_message("late").unwrap().is_some());
    assert!(outcome_revision(&store, "root", "stopped") >= stopped);
}
