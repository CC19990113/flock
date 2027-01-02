//! Persisted Pull must outlive a dropped subscriber and the 200-row memory cache.
use flock_core::{
    ChatMessage, DeliveryRecord, DeliveryStatus, HarnessKind, PeerEndpoint, PeerPermissions,
    PeerProfile, SendMessageRequest, SessionStrategy, TargetRoute,
};
use flock_hub::{
    HubState,
    queue::{run_queue_tick, validate_and_enqueue},
};
use flock_store::FlockStore;
use futures_util::{FutureExt, poll};
use std::{path::Path, sync::Arc};

fn open(dir: &Path) -> Arc<HubState> {
    let mut state = HubState::new(FlockStore::open(dir).unwrap());
    Arc::get_mut(&mut state).unwrap().runtime_adapters.clear();
    state
}

fn seed(state: &HubState) {
    state
        .store
        .upsert_peer(&PeerProfile {
            id: "pi".into(),
            display_name: "pi".into(),
            harness_kind: HarnessKind::Pi,
            aliases: vec![],
            capabilities: vec![],
            description: String::new(),
            endpoint: PeerEndpoint::Local,
            permissions: PeerPermissions::default(),
        })
        .unwrap();
    state.store.ensure_room(Some("R"), None).unwrap();
    state.store.set_room_members("R", &["pi".into()]).unwrap();
}

async fn enqueue(state: &Arc<HubState>, i: usize) -> DeliveryRecord {
    enqueue_with_strategy(state, i, SessionStrategy::Auto).await
}

async fn enqueue_with_strategy(
    state: &Arc<HubState>,
    i: usize,
    session_strategy: SessionStrategy,
) -> DeliveryRecord {
    let sent = validate_and_enqueue(
        state,
        SendMessageRequest {
            room_id: Some("R".into()),
            room_title: None,
            from_peer: Some("human".into()),
            from_session: None,
            reply_to: None,
            content: format!("work {i}"),
            attachments: None,
            targets: vec![TargetRoute {
                peer_id: "pi".into(),
                session_strategy,
                model: None,
            }],
        },
    )
    .await
    .unwrap();
    assert_eq!(sent.deliveries.len(), 1);
    sent.deliveries.into_iter().next().unwrap()
}

fn register(store: &FlockStore, sid: &str, path: &Path) {
    let session = serde_json::from_value(serde_json::json!({
        "peer_id":"pi", "session_id":sid, "workspace_path":path, "run_state":"idle"
    }))
    .unwrap();
    store.upsert_session(&session).unwrap();
}

fn pull(state: &HubState) -> Vec<ChatMessage> {
    state
        .hub_inbox
        .wait_peer_inbox("pi", 60)
        .now_or_never()
        .map(|p| p.messages)
        .unwrap_or_default()
}

async fn close(state: Arc<HubState>) {
    let old = Arc::downgrade(&state);
    drop(state);
    tokio::time::timeout(std::time::Duration::from_secs(5), async {
        while old.strong_count() != 0 {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("previous daemon still attached");
}

#[tokio::test]
async fn t05_auto_does_not_pin_a_previous_projects_pull_reader_after_rebinding() {
    let root = tempfile::tempdir().unwrap();
    let first = tempfile::tempdir().unwrap();
    let next = tempfile::tempdir().unwrap();
    let state = open(root.path());
    seed(&state);
    let store = &state.store;
    let inbox = state.hub_inbox();
    store
        .set_room_workspace("R", first.path().to_str(), None)
        .unwrap();
    register(store, "first", first.path());
    let old = enqueue_with_strategy(
        &state,
        1,
        SessionStrategy::Existing {
            session_id: "first".into(),
            fallback_to_new: false,
        },
    )
    .await;
    let page = inbox
        .wait_peer_inbox_for_session("pi", "first", 30)
        .now_or_never()
        .unwrap();
    assert_eq!(page.messages[0].id, old.message_id);
    store
        .set_room_workspace("R", next.path().to_str(), None)
        .unwrap();
    register(store, "next", next.path());
    let new = enqueue(&state, 2).await;
    assert!(
        inbox
            .wait_peer_inbox_for_session("pi", "first", 30)
            .now_or_never()
            .is_none(),
        "the previous project claimed the new Auto operation: {new:?}"
    );
    let page = inbox
        .wait_peer_inbox_for_session("pi", "next", 30)
        .now_or_never()
        .unwrap();
    assert_eq!(page.messages[0].id, new.message_id);
    let taken = store.get_delivery(&new.id).unwrap().unwrap();
    assert_eq!(taken.target_session.as_deref(), Some("next"));
    assert_eq!(taken.attempts, 1);
}

#[tokio::test]
async fn t05_unresolved_pull_keeps_the_published_project_after_pause_rebind_and_reopen() {
    let root = tempfile::tempdir().unwrap();
    let first = tempfile::tempdir().unwrap();
    let next = tempfile::tempdir().unwrap();
    let state = open(root.path());
    seed(&state);
    state
        .store
        .set_room_workspace("R", first.path().to_str(), None)
        .unwrap();
    state.store.set_room_paused("R", true).unwrap();
    let pending = enqueue(&state, 1).await;
    assert_eq!(pending.target_session, None);
    state
        .store
        .set_room_workspace("R", next.path().to_str(), None)
        .unwrap();
    close(state).await;
    let state = open(root.path());
    state.store.set_room_paused("R", false).unwrap();
    register(&state.store, "first", first.path());
    register(&state.store, "next", next.path());
    let inbox = state.hub_inbox();
    let fresh = enqueue(&state, 2).await;
    let got = inbox
        .wait_peer_inbox_for_session("pi", "next", 30)
        .now_or_never()
        .unwrap();
    assert_eq!(
        got.messages.iter().map(|m| &m.id).collect::<Vec<_>>(),
        [&fresh.message_id]
    );
    let got = inbox
        .wait_peer_inbox_for_session("pi", "first", 30)
        .now_or_never()
        .unwrap();
    assert_eq!(
        got.messages.iter().map(|m| &m.id).collect::<Vec<_>>(),
        [&pending.message_id]
    );
}

#[tokio::test]
async fn t05_moved_session_cannot_ack_auto_work_from_its_prior_project() {
    let root = tempfile::tempdir().unwrap();
    let first = tempfile::tempdir().unwrap();
    let next = tempfile::tempdir().unwrap();
    let state = open(root.path());
    seed(&state);
    let store = &state.store;
    let inbox = state.hub_inbox();
    store
        .set_room_workspace("R", first.path().to_str(), None)
        .unwrap();
    register(store, "moving", first.path());
    let mut reader =
        Box::pin(inbox.wait_room_messages(store, "R", Some("pi"), Some("moving"), None, 30));
    assert!(poll!(&mut reader).is_pending());
    let d = enqueue(&state, 1).await;
    assert_eq!(d.target_session.as_deref(), Some("moving"));
    let mut page = reader.now_or_never().unwrap().unwrap();
    assert_eq!(page.messages.len(), 1);
    register(store, "moving", next.path());
    page.acknowledge(&state, "main", Some("moving")).await;
    assert_eq!(page.formatted(store)[0]["claimed_now"], false);
    assert!(
        inbox
            .wait_peer_inbox_for_session("pi", "moving", 30)
            .now_or_never()
            .is_none()
    );
    assert_eq!(store.get_delivery(&d.id).unwrap().unwrap(), d);
    register(store, "moving", first.path());
    let got = inbox
        .wait_peer_inbox_for_session("pi", "moving", 30)
        .now_or_never()
        .unwrap();
    assert_eq!(got.messages[0].id, d.message_id);
}

#[tokio::test]
async fn t05_auto_project_rechecked_at_the_persistent_take_and_start() {
    for pull in [true, false] {
        let root = tempfile::tempdir().unwrap();
        let first = tempfile::tempdir().unwrap();
        let next = tempfile::tempdir().unwrap();
        let state = open(root.path());
        seed(&state);
        let store = &state.store;
        if !pull {
            let mut peer = store.get_peer("pi").unwrap().unwrap();
            peer.permissions.dispatch_preference = flock_core::DispatchPreference::CliOnly;
            store.upsert_peer(&peer).unwrap();
        }
        store
            .set_room_workspace("R", first.path().to_str(), None)
            .unwrap();
        register(store, "moving", first.path());
        let d = enqueue(&state, 1).await;
        assert_eq!(d.target_session.as_deref(), Some("moving"));
        let claimed = DeliveryRecord {
            status: DeliveryStatus::Dispatched,
            attempts: if pull { 1 } else { 0 },
            wait_reason: Some(
                if pull {
                    flock_store::LOCAL_PULL_TAKEN
                } else {
                    flock_store::AWAITING_DISPATCH_START
                }
                .into(),
            ),
            ..d.clone()
        };
        if pull {
            register(store, "moving", next.path());
            assert!(
                store
                    .update_delivery_if_current(&d, &claimed, true)
                    .unwrap()
                    .is_none()
            );
            assert_eq!(store.get_delivery(&d.id).unwrap().unwrap(), d);
            register(store, "moving", first.path());
            assert!(
                store
                    .update_delivery_if_current(&d, &claimed, true)
                    .unwrap()
                    .is_some()
            );
        } else {
            let reservation = store
                .update_delivery_if_current(&d, &claimed, true)
                .unwrap()
                .unwrap();
            let reserved = std::slice::from_ref(&reservation);
            register(store, "moving", next.path());
            assert!(store.start_reserved_deliveries(reserved).unwrap().is_none());
            assert_eq!(store.get_delivery(&d.id).unwrap().unwrap(), reservation);
            register(store, "moving", first.path());
            assert_eq!(
                store.start_reserved_deliveries(reserved).unwrap().unwrap()[0].attempts,
                1
            );
        }
    }
}

#[tokio::test]
async fn t05_unresolved_auto_pull_and_room_ack_require_the_intended_project() {
    let dir = tempfile::tempdir().unwrap();
    let project = tempfile::tempdir().unwrap();
    let other = tempfile::tempdir().unwrap();
    for room_first in [false, true] {
        let root = tempfile::tempdir_in(dir.path()).unwrap();
        let state = open(root.path());
        seed(&state);
        let store = &state.store;
        store
            .set_room_workspace("R", project.path().to_str(), None)
            .unwrap();
        register(store, "foreign", other.path());
        let inbox = state.hub_inbox();
        let mut reader =
            Box::pin(inbox.wait_room_messages(store, "R", Some("pi"), Some("foreign"), None, 30));
        if room_first {
            assert!(poll!(&mut reader).is_pending());
        }
        let d = enqueue(&state, 0).await;
        assert_eq!(d.target_session, None);
        if room_first {
            let mut page = reader.now_or_never().unwrap().unwrap();
            assert_eq!(
                page.messages.len(),
                1,
                "the observer still sees the room post"
            );
            page.acknowledge(&state, "main", Some("foreign")).await;
            assert_eq!(page.formatted(store)[0]["claimed_now"], false);
        }
        let mut wrong = Box::pin(inbox.wait_peer_inbox_for_session("pi", "foreign", 30));
        assert!(
            poll!(&mut wrong).is_pending(),
            "wrong project took the Pull"
        );
        assert!(pull(&state).is_empty(), "unscoped waiter took the Pull");
        assert_eq!(store.get_delivery(&d.id).unwrap().unwrap(), d);
        register(store, "right", project.path());
        let mut peer = store.get_peer("pi").unwrap().unwrap();
        peer.permissions.allow_reuse_session = false;
        store.upsert_peer(&peer).unwrap();
        let mut right = Box::pin(inbox.wait_peer_inbox_for_session("pi", "right", 30));
        assert!(
            poll!(&mut right).is_pending(),
            "disabled reuse bypassed by Pull"
        );
        peer.permissions.allow_reuse_session = true;
        store.upsert_peer(&peer).unwrap();
        let result = inbox
            .wait_peer_inbox_for_session("pi", "right", 30)
            .now_or_never()
            .unwrap();
        assert_eq!(result.messages.len(), 1);
        assert_eq!(result.messages[0].id, d.message_id);
        let taken = store.get_delivery(&d.id).unwrap().unwrap();
        assert_eq!(taken.target_session.as_deref(), Some("right"));
        assert_eq!(taken.attempts, 1);
        assert!(poll!(&mut wrong).is_pending());
        assert!(poll!(&mut right).is_pending());
    }
}

#[tokio::test]
async fn t05_wrong_peer_reader_neither_blocks_resolution_nor_steals_a_live_offer() {
    for matching_first in [false, true] {
        let root = tempfile::tempdir().unwrap();
        let project = tempfile::tempdir().unwrap();
        let state = open(root.path());
        seed(&state);
        let store = &state.store;
        let mut peer = store.get_peer("pi").unwrap().unwrap();
        peer.permissions.dispatch_preference = flock_core::DispatchPreference::CliOnly;
        store.upsert_peer(&peer).unwrap();
        store
            .set_room_workspace("R", project.path().to_str(), None)
            .unwrap();
        register(store, "foreign", root.path());
        let inbox = state.hub_inbox();
        let mut wrong = Box::pin(inbox.wait_peer_inbox_for_session("pi", "foreign", 30));
        assert!(poll!(&mut wrong).is_pending());
        let d = enqueue(&state, 1).await;
        assert_eq!(d.target_session, None);
        register(store, "right", project.path());
        let mut right = Box::pin(inbox.wait_peer_inbox_for_session("pi", "right", 30));
        if matching_first {
            assert!(poll!(&mut right).is_pending());
        }
        run_queue_tick(&state).await.unwrap();
        assert!(poll!(&mut wrong).is_pending());
        if matching_first {
            let page = right
                .now_or_never()
                .expect("wrong reader consumed the offer");
            assert_eq!(page.messages.len(), 1);
            assert_eq!(page.messages[0].id, d.message_id);
        }
        let row = store.get_delivery(&d.id).unwrap().unwrap();
        assert_eq!(row.target_session.as_deref(), Some("right"));
        if matching_first {
            assert_eq!(row.status, DeliveryStatus::Delivered);
        } else {
            assert!(row.status.is_pending());
            assert!(row.delivered_at.is_none());
        }
    }
}

#[tokio::test]
async fn t09_room_ack_cannot_reclaim_started_or_uncertain_push() {
    let dir = tempfile::tempdir().unwrap();
    let state = open(dir.path());
    seed(&state);
    let store = &state.store;
    let mut peer = store.get_peer("pi").unwrap().unwrap();
    peer.permissions.dispatch_preference = flock_core::DispatchPreference::CliOnly;
    store.upsert_peer(&peer).unwrap();
    let anchor = enqueue(&state, 0).await;
    let mut rows = vec![];
    for i in 1..=3 {
        let queued = enqueue_with_strategy(
            &state,
            i,
            SessionStrategy::Existing {
                session_id: "C2".into(),
                fallback_to_new: false,
            },
        )
        .await;
        let reservation = DeliveryRecord {
            status: DeliveryStatus::Dispatched,
            wait_reason: Some(flock_store::AWAITING_DISPATCH_START.into()),
            ..queued.clone()
        };
        let reserved = store
            .update_delivery_if_current(&queued, &reservation, true)
            .unwrap()
            .unwrap();
        if i < 3 {
            store
                .start_reserved_deliveries(&[reserved])
                .unwrap()
                .unwrap();
            if i == 1 {
                store.recover_deliveries_on_boot().unwrap();
            }
        }
        rows.push(store.get_delivery(&queued.id).unwrap().unwrap());
    }
    assert_eq!(
        rows[0].wait_reason.as_deref(),
        Some(flock_store::DISPATCH_RESULT_UNKNOWN)
    );
    assert_eq!(rows[1].attempts, 1);
    assert_eq!(rows[2].attempts, 0);
    let mut page = state
        .hub_inbox()
        .wait_room_messages(
            store,
            "R",
            Some("pi"),
            Some("C2"),
            Some(&anchor.message_id),
            30,
        )
        .await
        .unwrap();
    page.acknowledge(&state, "main", Some("C2")).await;
    let actions: Vec<_> = page
        .formatted(store)
        .into_iter()
        .map(|m| m["action_required"].as_bool().unwrap())
        .collect();
    assert_eq!(
        actions,
        [false, false, true],
        "only a reservation has not started yet"
    );
    for row in &rows[..2] {
        assert_eq!(&store.get_delivery(&row.id).unwrap().unwrap(), row);
    }
    let taken = store.get_delivery(&rows[2].id).unwrap().unwrap();
    assert_eq!(taken.status, DeliveryStatus::Delivered);
    assert_eq!(taken.attempts, 0);
}

#[tokio::test]
async fn t07_room_wait_from_tail_does_not_starve_older_pull() {
    let dir = tempfile::tempdir().unwrap();
    let state = open(dir.path());
    seed(&state);
    let inbox = state.hub_inbox();
    let strategy = SessionStrategy::Existing {
        session_id: "C2".into(),
        fallback_to_new: false,
    };
    let old = enqueue_with_strategy(&state, 1, strategy.clone()).await;
    let mut room =
        Box::pin(inbox.wait_room_messages(&state.store, "R", Some("pi"), Some("C2"), None, 60));
    assert!(poll!(&mut room).is_pending());
    let new = enqueue_with_strategy(&state, 2, strategy).await;

    // Poll the competing Pull first. The room reader can only see the second post.
    let page = inbox
        .wait_peer_inbox_for_session("pi", "C2", 60)
        .now_or_never()
        .expect("a waiter starting at the tail blocked an older unread Pull");
    assert_eq!(page.messages.len(), 1);
    assert_eq!(page.messages[0].id, old.message_id);
    let mut room_page = room.now_or_never().unwrap().unwrap();
    assert_eq!(room_page.messages.len(), 1);
    assert_eq!(room_page.messages[0].id, new.message_id);
    room_page.acknowledge(&state, "main", Some("C2")).await;
    let taken = state.store.get_delivery(&old.id).unwrap().unwrap();
    assert_eq!(
        taken.wait_reason.as_deref(),
        Some(flock_store::LOCAL_PULL_TAKEN)
    );
    assert_eq!(taken.attempts, 1);
    let seen = state.store.get_delivery(&new.id).unwrap().unwrap();
    assert_eq!(seen.status, DeliveryStatus::Delivered);
}

#[tokio::test]
async fn t08_same_timestamp_resume_releases_old_pull_and_dropped_reader_wakes_new_pull() {
    let dir = tempfile::tempdir().unwrap();
    let state = open(dir.path());
    seed(&state);
    let store = &state.store;
    let inbox = state.hub_inbox();
    let old = enqueue(&state, 1).await;
    assert!(old.target_session.is_none());
    let anchor = ChatMessage {
        id: "cursor".into(),
        ..store.get_message(&old.message_id).unwrap().unwrap()
    };
    store.insert_message(&anchor).unwrap();
    let new_message = ChatMessage {
        id: "after".into(),
        reply_to: Some(anchor.id.clone()),
        ..anchor.clone()
    };
    let new = DeliveryRecord {
        id: "bound".into(),
        message_id: new_message.id.clone(),
        target_session: Some("C2".into()),
        session_strategy: SessionStrategy::Existing {
            session_id: "C2".into(),
            fallback_to_new: false,
        },
        ..old.clone()
    };
    store.set_room_paused("R", true).unwrap();
    store
        .insert_message_and_deliveries(&new_message, &[new.clone()])
        .unwrap();
    store.set_global_paused(true).unwrap();
    // Both readers have the same identity, but only one can see the new reply.
    let mut eligible = Box::pin(inbox.wait_room_messages(
        store,
        "R",
        Some("pi"),
        Some("C2"),
        Some(&anchor.id),
        60,
    ));
    let mut tail = Box::pin(inbox.wait_room_messages(store, "R", Some("pi"), Some("C2"), None, 60));
    assert!(poll!(&mut eligible).is_pending());
    assert!(poll!(&mut tail).is_pending());
    let mut pull = Box::pin(inbox.wait_peer_inbox_for_session("pi", "C2", 60));
    assert!(poll!(&mut pull).is_pending());
    store.set_room_paused("R", false).unwrap();
    run_queue_tick(&state).await.unwrap();
    assert!(poll!(&mut pull).is_pending());
    store.set_global_paused(false).unwrap();
    run_queue_tick(&state).await.unwrap();
    let page = pull
        .now_or_never()
        .expect("old Pull stayed blocked after resume");
    assert_eq!(page.messages.len(), 1);
    assert_eq!(page.messages[0].id, old.message_id);
    let mut next = Box::pin(inbox.wait_peer_inbox_for_session("pi", "C2", 60));
    assert!(poll!(&mut next).is_pending());
    drop(eligible);
    let page = next
        .now_or_never()
        .expect("disconnected reader failed to wake Pull");
    assert_eq!(page.messages, [new_message]);
    assert!(poll!(&mut tail).is_pending());
    for item in [old, new] {
        let row = store.get_delivery(&item.id).unwrap().unwrap();
        assert_eq!(row.attempts, 1);
        assert_eq!(row.target_session.as_deref(), Some("C2"));
        assert_eq!(
            row.wait_reason.as_deref(),
            Some(flock_store::LOCAL_PULL_TAKEN)
        );
    }
}

#[tokio::test]
async fn t03_tail_or_foreign_waiter_does_not_block_older_push() {
    let dir = tempfile::tempdir().unwrap();
    let state = open(dir.path());
    seed(&state);
    let store = &state.store;
    let mut peer = store.get_peer("pi").unwrap().unwrap();
    peer.permissions.dispatch_preference = flock_core::DispatchPreference::CliOnly;
    store.upsert_peer(&peer).unwrap();
    let inbox = state.hub_inbox();
    let foreign = HubState::new(FlockStore::open_in_memory().unwrap());
    seed(&foreign);
    let mut other =
        Box::pin(inbox.wait_room_messages(&foreign.store, "R", Some("pi"), Some("C2"), None, 60));
    assert!(poll!(&mut other).is_pending());
    let d = enqueue_with_strategy(
        &state,
        1,
        SessionStrategy::Existing {
            session_id: "C2".into(),
            fallback_to_new: false,
        },
    )
    .await;
    let mut waiting = Box::pin(inbox.wait_room_messages(
        store,
        "R",
        Some("pi"),
        Some("C2"),
        Some(&d.message_id),
        60,
    ));
    assert!(poll!(&mut waiting).is_pending());
    run_queue_tick(&state).await.unwrap();
    // No runtime is installed. The worker must still reach its idle check.
    let row = store.get_delivery(&d.id).unwrap().unwrap();
    assert_eq!(row.status, DeliveryStatus::WaitingIdle);
    assert_eq!(row.attempts, 0);
    assert!(row.delivered_at.is_none());
}

#[tokio::test]
async fn t07_201_unread_in_order_across_restarts_without_replaying_taken_items() {
    let dir = tempfile::tempdir().unwrap();
    let state = open(dir.path());
    seed(&state);
    let mut subscriber = Box::pin(state.hub_inbox.wait_peer_inbox("pi", 60));
    assert!(poll!(&mut subscriber).is_pending());
    let first = enqueue(&state, 0).await;
    drop(subscriber); // notified but disconnected before taking
    assert!(!state.hub_inbox.has_peer_waiter("pi"));
    let mut rows = vec![first];
    for i in 1..201 {
        rows.push(enqueue(&state, i).await);
    }
    let stamped = rows
        .iter()
        .filter(|row| {
            let d = state.store.get_delivery(&row.id).unwrap().unwrap();
            d.delivered_at.is_some() || d.attempts != 0 || d.status == DeliveryStatus::Delivered
        })
        .count();
    close(state).await;

    let state = open(dir.path());
    state.store.recover_deliveries_on_boot().unwrap();
    run_queue_tick(&state).await.unwrap();
    let first = pull(&state);
    let second = pull(&state);
    assert_eq!(
        (stamped, first.len(), second.len()),
        (0, 200, 1),
        "early receipts and recovered Pull pages"
    );
    let ids: Vec<_> = first.iter().chain(&second).map(|m| m.id.as_str()).collect();
    assert_eq!(
        ids,
        rows.iter()
            .map(|d| d.message_id.as_str())
            .collect::<Vec<_>>()
    );
    assert!(pull(&state).is_empty());
    // Simulate loss of the response after the durable take. No completion
    // confirmation arrived, so an automatic replay would execute it twice.
    close(state).await;
    let state = open(dir.path());
    state.store.recover_deliveries_on_boot().unwrap();
    run_queue_tick(&state).await.unwrap();
    assert!(pull(&state).is_empty(), "replayed after restart");
    for row in rows {
        let d = state.store.get_delivery(&row.id).unwrap().unwrap();
        assert_eq!(d.status, DeliveryStatus::Dispatched);
        assert_eq!(d.attempts, 1);
        assert_eq!(d.delivered_at, None);
        assert!(d.wait_reason.as_deref().is_some_and(|s| !s.is_empty()));
    }
}
