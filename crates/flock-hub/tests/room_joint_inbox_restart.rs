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
                session_strategy: SessionStrategy::Auto,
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
