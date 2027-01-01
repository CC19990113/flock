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
