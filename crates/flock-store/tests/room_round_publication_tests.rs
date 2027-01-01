//! Exercise the actual transaction used by channel sends, tool handoffs,
//! callback publication and summary writes from independent connections.
use flock_core::{
    ChatMessage, DeliveryRecord, DeliveryStatus, FlockError, RoomChannelKey, SessionStrategy,
};
use flock_store::{FlockStore, RoomSummaryDraft, room_requests::RequestOrigin};
use std::sync::Barrier;

fn message(id: &str, peer: &str, parent: Option<&str>) -> ChatMessage {
    ChatMessage {
        id: id.into(),
        room_id: "room".into(),
        from_peer: peer.into(),
        from_session: (peer != "human").then(|| format!("{peer}-2")),
        content: id.into(),
        reply_to: parent.map(str::to_owned),
        hop_count: 0,
        attachments: vec![],
        created_at: 42,
        token_usage: None,
    }
}

fn delivery(msg: &ChatMessage, peer: &str) -> DeliveryRecord {
    DeliveryRecord {
        id: format!("{}-{peer}", msg.id),
        room_id: msg.room_id.clone(),
        message_id: msg.id.clone(),
        from_peer: msg.from_peer.clone(),
        target_peer: peer.into(),
        target_session: (peer != "human").then(|| format!("{peer}-2")),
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

fn root(store: &FlockStore, id: &str) {
    let msg = message(id, "human", None);
    store
        .publish_room_request(
            &msg,
            Some("main"),
            None,
            "Main",
            "node",
            &[delivery(&msg, "pi"), delivery(&msg, "dsh")],
            None,
            &Default::default(),
        )
        .unwrap();
}

fn setup(store: &FlockStore) {
    store.ensure_room(Some("room"), None).unwrap();
    store
        .set_room_members("room", &["pi".into(), "dsh".into(), "claude".into()])
        .unwrap();
    store.set_room_ai_handoff_enabled("room", true).unwrap();
    root(store, "root");
}

fn transfer(
    store: &FlockStore,
    id: &str,
    parent: &str,
    from: &str,
    to: &str,
    topic: &str,
) -> flock_core::Result<String> {
    let key = RoomChannelKey::new(&[("node".into(), from.into()), ("node".into(), to.into())])?;
    let msg = message(id, from, None);
    let (_, _, _, channel) = store.publish_room_request(
        &msg,
        None,
        Some(&key),
        "Review",
        "node",
        &[delivery(&msg, to)],
        Some((from, id, id)),
        &RequestOrigin {
            parent_message_id: Some(parent),
            local_node_id: Some("node"),
            round_topic: Some(topic),
            purpose: Some("handoff"),
            ..Default::default()
        },
    )?;
    Ok(channel)
}

fn draft(source: Option<&str>, text: &str) -> RoomSummaryDraft {
    RoomSummaryDraft {
        content: text.into(),
        conclusion: None,
        completed: vec![],
        open_issues: vec![],
        next_steps: vec![],
        source_message_id: source.map(str::to_owned),
    }
}

#[test]
fn t17_opposite_live_transfers_share_one_round_but_not_another_topic_or_request() {
    let dir = tempfile::tempdir().unwrap();
    let store = FlockStore::open(dir.path()).unwrap();
    setup(&store);
    let barrier = Barrier::new(2);
    let send = |id, from, to| {
        let db = FlockStore::attach_adapter(dir.path()).unwrap();
        barrier.wait();
        transfer(&db, id, "root", from, to, " review ").unwrap()
    };
    let channel = std::thread::scope(|scope| {
        let ab = scope.spawn(|| send("ab", "pi", "dsh"));
        let ba = scope.spawn(|| send("ba", "dsh", "pi"));
        let channel = ab.join().unwrap();
        assert_eq!(channel, ba.join().unwrap());
        channel
    });
    let rounds = store.list_room_rounds("room").unwrap();
    assert_eq!(rounds.len(), 1);
    let round = &rounds[0];
    assert_eq!(round.root_id, "root");
    assert_eq!(round.topic, "review");
    assert_eq!(
        round.canonical_participants_json,
        r#"[["node","dsh"],["node","pi"]]"#
    );
    assert!(matches!(round.coordinator_peer.as_str(), "pi" | "dsh"));
    for (id, from) in [("ab", "pi"), ("ba", "dsh")] {
        let req = store.room_request("room", id).unwrap().unwrap();
        assert_eq!(req.round_id.as_ref(), Some(&round.round_id));
        assert_eq!(req.round_authority_epoch, Some(1));
        assert_eq!(req.return_channel_id, "main");
        assert_eq!(req.return_session, Some(format!("{from}-2")));
        assert_eq!(req.parent_turn_id, Some(format!("root-{from}")));
        assert_eq!(store.get_message(id).unwrap().unwrap().reply_to, None);
    }
    assert_eq!(
        transfer(&store, "ab", "root", "pi", "dsh", "review").unwrap(),
        channel
    );
    assert_eq!(
        transfer(&store, "another", "root", "pi", "dsh", "cost").unwrap(),
        channel
    );
    root(&store, "next");
    assert_eq!(
        transfer(&store, "next-ask", "next", "pi", "dsh", "review").unwrap(),
        channel
    );
    assert_eq!(store.list_room_rounds("room").unwrap().len(), 3);
    assert_eq!(store.list_deliveries_for_message("ab").unwrap().len(), 1);
    // Manual claim of a child ID must resolve to the same root.
    let manual = store
        .claim_room_round(
            "room",
            "ab",
            "review",
            &[("node", "pi"), ("node", "dsh")],
            "dsh",
        )
        .unwrap();
    assert!(!manual.created);
    assert_eq!(&manual.round, round);
    store.ensure_room(Some("other"), None).unwrap();
    assert!(matches!(
        store.claim_room_round(
            "other",
            "ab",
            "review",
            &[("node", "pi"), ("node", "dsh")],
            "dsh"
        ),
        Err(FlockError::InvalidRequest(_))
    ));
}

#[test]
fn t17_return_to_coordinator_session_then_main_final_retains_round_and_single_delivery() {
    let store = FlockStore::open_in_memory().unwrap();
    setup(&store);
    let channel = transfer(&store, "ask", "root", "pi", "dsh", "review").unwrap();
    let member = message("candidate", "dsh", Some("ask"));
    store
        .publish_room_request(
            &member,
            Some(&channel),
            None,
            "Review",
            "node",
            &[delivery(&member, "pi")],
            None,
            &RequestOrigin {
                purpose: Some("answer"),
                ..Default::default()
            },
        )
        .unwrap();
    let round = store
        .room_request("room", "ask")
        .unwrap()
        .unwrap()
        .round_id
        .unwrap();
    let candidate = store.room_request("room", "candidate").unwrap().unwrap();
    assert_eq!(candidate.round_id.as_ref(), Some(&round));
    assert_eq!(candidate.return_session.as_deref(), Some("pi-2"));
    assert_eq!(candidate.return_channel_id, "main");
    let publish = |id| {
        let msg = message(id, "pi", Some("root"));
        store.publish_room_request(
            &msg,
            Some("main"),
            None,
            "Main",
            "node",
            &[delivery(&msg, "human")],
            None,
            &RequestOrigin {
                purpose: Some("final"),
                ..Default::default()
            },
        )
    };
    publish("answer").unwrap();
    assert!(matches!(publish("duplicate"), Err(FlockError::Conflict(_))));
    assert!(store.get_message("duplicate").unwrap().is_none());
    let answer = store.room_request("room", "answer").unwrap().unwrap();
    assert_eq!(answer.round_id, Some(round));
    assert_eq!(answer.return_peer, "human");
    assert_eq!(answer.turn_id.as_deref(), Some("root-pi"));
    assert_eq!(answer.purpose.as_deref(), Some("final"));
    assert_eq!(
        store.list_deliveries_for_message("answer").unwrap().len(),
        1
    );
    assert_eq!(store.get_room("room").unwrap().unwrap().summary_rev, 0);
}

#[test]
fn t17_mentions_are_opt_in_and_failed_publication_rolls_back_channel_round_and_op() {
    let dir = tempfile::tempdir().unwrap();
    let store = FlockStore::open(dir.path()).unwrap();
    setup(&store);
    let db = rusqlite::Connection::open(dir.path().join("flock.db")).unwrap();
    db.execute_batch(
        "CREATE TRIGGER abort_question BEFORE INSERT ON room_message_requests
        WHEN NEW.message_id='bad' BEGIN SELECT RAISE(ABORT,'simulated request failure'); END;",
    )
    .unwrap();
    assert!(transfer(&store, "bad", "root", "pi", "dsh", "review").is_err());
    assert!(store.list_room_rounds("room").unwrap().is_empty());
    assert_eq!(store.list_room_channels("room").unwrap().len(), 1);
    assert!(store.get_message("bad").unwrap().is_none());
    db.execute_batch("DROP TRIGGER abort_question").unwrap();
    store.set_room_ai_handoff_enabled("room", false).unwrap();
    let reply = message("disabled", "pi", Some("root"));
    store
        .publish_handoff_reply_on_node(&reply, 0, "node", |_| {
            panic!("disabled room must not hand off")
        })
        .unwrap();
    assert!(store.list_room_rounds("room").unwrap().is_empty());
    store.set_room_ai_handoff_enabled("room", true).unwrap();
    let reply = message("mention", "pi", Some("root"));
    store
        .publish_handoff_reply_on_node(&reply, 0, "node", |_| (vec![delivery(&reply, "dsh")], None))
        .unwrap();
    transfer(&store, "bad", "root", "pi", "dsh", "review").unwrap();
    let rounds = store.list_room_rounds("room").unwrap();
    assert_eq!(rounds.len(), 1);
    assert_eq!(rounds[0].coordinator_peer, "pi");
    assert_eq!(
        store
            .room_request("room", "mention")
            .unwrap()
            .unwrap()
            .round_id
            .as_ref(),
        Some(&rounds[0].round_id)
    );
}

#[test]
fn t18_concurrent_retry_and_proposal_check_source_and_persist_clear_authority() {
    let dir = tempfile::tempdir().unwrap();
    let store = FlockStore::open(dir.path()).unwrap();
    setup(&store);
    transfer(&store, "ask", "root", "pi", "dsh", "review").unwrap();
    let round = store.list_room_rounds("room").unwrap().remove(0);
    let barrier = Barrier::new(3);
    let race = |author| {
        let db = FlockStore::attach_adapter(dir.path()).unwrap();
        barrier.wait();
        db.write_room_summary(
            "room",
            author,
            Some(draft(Some("ask"), "result")),
            Some(0),
            Some("set".into()),
        )
    };
    std::thread::scope(|scope| {
        let a = scope.spawn(|| race("pi"));
        let b = scope.spawn(|| race("pi"));
        let proposal = scope.spawn(|| race("dsh"));
        let (a, changed_a) = a.join().unwrap().unwrap();
        let (b, changed_b) = b.join().unwrap().unwrap();
        assert_eq!(a, b);
        assert_ne!(changed_a, changed_b);
        assert_eq!(a.summary_rev, 1);
        assert!(matches!(
            proposal.join().unwrap(),
            Err(FlockError::PermissionDenied(_))
        ));
    });
    assert!(matches!(
        store.write_room_summary(
            "room",
            "pi",
            Some(draft(Some("ask"), "changed")),
            Some(0),
            Some("set".into())
        ),
        Err(FlockError::Conflict(_))
    ));
    let clear = |db: &FlockStore, author| {
        db.write_room_summary("room", author, None, Some(1), Some("clear".into()))
    };
    assert!(matches!(
        clear(&store, "dsh"),
        Err(FlockError::PermissionDenied(_))
    ));
    assert!(clear(&store, "pi").unwrap().1);
    drop(store);
    let db = FlockStore::open(dir.path()).unwrap();
    assert!(!clear(&db, "pi").unwrap().1);
    assert!(matches!(
        clear(&db, "dsh"),
        Err(FlockError::PermissionDenied(_))
    ));
    db.close_round("room", &round.round_id, "pi", Some(1))
        .unwrap();
    assert!(matches!(clear(&db, "pi"), Err(FlockError::Conflict(_))));
    assert!(matches!(
        db.write_room_summary(
            "room",
            "pi",
            Some(draft(Some("ask"), "late")),
            Some(2),
            None
        ),
        Err(FlockError::Conflict(_))
    ));
    let (human, _) = db
        .write_room_summary(
            "room",
            "human",
            Some(draft(Some("ask"), "edited")),
            Some(2),
            None,
        )
        .unwrap();
    assert_eq!(human.summary_rev, 3);
    assert_eq!(human.summary.unwrap().updated_by, "human");
    root(&db, "independent");
    let (independent, _) = db
        .write_room_summary(
            "room",
            "dsh",
            Some(draft(Some("independent"), "other")),
            Some(3),
            None,
        )
        .unwrap();
    assert_eq!(independent.summary_rev, 4);
}

#[test]
fn t18_closed_round_saves_late_callback_without_launching_more_work() {
    let store = FlockStore::open_in_memory().unwrap();
    setup(&store);
    let channel = transfer(&store, "ask", "root", "pi", "dsh", "review").unwrap();
    let round = store.list_room_rounds("room").unwrap().remove(0);
    store
        .close_round("room", &round.round_id, "pi", Some(1))
        .unwrap();
    let reply = message("late", "dsh", Some("ask"));
    // Routing was planned before the close. Revalidate both the return to
    // the coordinator and an extra @handoff inside the callback transaction.
    let (saved, rows, _) = store
        .publish_handoff_reply_with_return(&reply, 0, "node", Some(&delivery(&reply, "pi")), |_| {
            (vec![delivery(&reply, "claude")], None)
        })
        .unwrap();
    assert!(saved && rows.is_empty());
    assert_eq!(
        store.message_channel_id("room", "late").unwrap(),
        Some(channel)
    );
    let late = store.room_request("room", "late").unwrap().unwrap();
    assert_eq!(late.round_id, Some(round.round_id));
    assert_eq!(late.round_authority_epoch, Some(1));
    assert!(
        store
            .list_deliveries_for_message("late")
            .unwrap()
            .is_empty()
    );
    assert!(matches!(
        store.write_room_summary(
            "room",
            "pi",
            Some(draft(Some("late"), "late")),
            Some(0),
            None
        ),
        Err(FlockError::Conflict(_))
    ));
    assert_eq!(store.get_room("room").unwrap().unwrap().summary_rev, 0);
    assert!(matches!(
        transfer(&store, "retry", "root", "pi", "dsh", "review"),
        Err(FlockError::Conflict(_))
    ));
    assert!(store.get_message("retry").unwrap().is_none());
    transfer(&store, "new-topic", "root", "pi", "dsh", "design").unwrap();
    assert_eq!(store.list_room_rounds("room").unwrap().len(), 2);
}

#[test]
fn t18_a_fresh_round_can_publish_after_a_close_or_stop_without_a_human_reset() {
    for stop in [false, true] {
        let store = FlockStore::open_in_memory().unwrap();
        setup(&store);
        transfer(&store, "ask", "root", "pi", "dsh", "review").unwrap();
        let old = store.list_room_rounds("room").unwrap().remove(0);
        let write = |author, source, base| {
            store.write_room_summary(
                "room",
                author,
                Some(draft(source, "result")),
                Some(base),
                None,
            )
        };
        assert!(write("pi", Some("ask"), 0).unwrap().1);
        root(&store, "next");
        transfer(&store, "ask2", "next", "dsh", "pi", "review").unwrap();
        // A concurrent coordinator may not overwrite an active conclusion.
        assert!(matches!(
            write("dsh", Some("ask2"), 1),
            Err(FlockError::PermissionDenied(_))
        ));
        if stop {
            store.stop_room_request("root").unwrap().unwrap();
        } else {
            store
                .close_round("room", &old.round_id, "pi", Some(1))
                .unwrap();
        }
        for source in [None, Some("ask")] {
            assert!(write("pi", source, 1).is_err());
        }
        assert!(write("pi", Some("ask2"), 1).is_err());
        assert!(write("dsh", Some("ask2"), 0).is_err());
        assert!(
            store
                .write_room_summary("room", "dsh", None, Some(1), None)
                .is_err()
        );
        let (room, changed) = write("dsh", Some("ask2"), 1).unwrap();
        assert!(changed);
        assert_eq!(room.summary_rev, 2);
        let summary = room.summary.unwrap();
        assert_eq!(summary.updated_by, "dsh");
        assert_eq!(summary.source_message_id.as_deref(), Some("ask2"));
        assert!(write("pi", Some("ask"), 2).is_err());
    }
}

#[test]
fn t18_omitted_and_forged_round_fail_after_the_observed_epoch_changes() {
    let dir = tempfile::tempdir().unwrap();
    let store = FlockStore::open(dir.path()).unwrap();
    setup(&store);
    transfer(&store, "ask", "root", "pi", "dsh", "review").unwrap();
    let round = store.list_room_rounds("room").unwrap().remove(0);
    let db = rusqlite::Connection::open(dir.path().join("flock.db")).unwrap();
    db.execute(
        "UPDATE room_rounds SET authority_epoch=2 WHERE round_id=?1",
        [&round.round_id],
    )
    .unwrap();
    for binding in [
        None,
        Some((round.round_id.as_str(), 1)),
        Some((round.round_id.as_str(), 2)),
    ] {
        assert!(matches!(
            store.write_room_summary_guarded(
                "room",
                "pi",
                Some(draft(Some("ask"), "stale")),
                Some(0),
                None,
                flock_store::SummaryGuards {
                    round: binding,
                    ..Default::default()
                }
            ),
            Err(FlockError::Conflict(_))
        ));
    }
    for source in [None, Some("root")] {
        assert!(matches!(
            store.write_room_summary("room", "pi", Some(draft(source, "stale")), Some(0), None),
            Err(FlockError::Conflict(_))
        ));
    }
    assert_eq!(store.get_room("room").unwrap().unwrap().summary_rev, 0);
}
