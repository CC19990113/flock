//! A reply to a specific sender is not permission to reuse that session for other traffic.
use flock_core::{
    AdapterCapabilities, AdapterDispatchOutcome, AdapterDispatchRequest, AdapterRoutingContext,
    ChatMessage, DeliveryRecord, DeliveryStatus, DispatchPreference, FlockError, HarnessKind,
    HarnessRuntimeAdapter, PeerEndpoint, PeerPermissions, PeerProfile, Result, RunState,
    SendMessageRequest, SessionFilter, SessionRef, SessionStrategy, TargetRoute,
};
use flock_hub::HubState;
use flock_hub::inbox::{HubInbox, ack_consumed_room_deliveries};
use flock_hub::queue::{run_queue_tick, spawn_queue_worker, validate_and_enqueue};
use flock_store::FlockStore;
use futures_util::FutureExt;
use std::sync::{Arc, Mutex};
use std::time::Duration;

const AG: &str = "antigravity";
const SID: &str = "origin-s1";
const ROOM: &str = "room-b";

#[derive(Default)]
struct Runtime {
    calls: Mutex<Vec<AdapterDispatchRequest>>,
    offline: bool,
}

#[async_trait::async_trait]
impl HarnessRuntimeAdapter for Runtime {
    fn kind(&self) -> HarnessKind {
        HarnessKind::Antigravity
    }
    fn capabilities(&self) -> AdapterCapabilities {
        AdapterCapabilities::default()
    }
    async fn is_online(&self, _: &PeerProfile) -> bool {
        !self.offline
    }
    async fn list_sessions(&self, _: &PeerProfile, _: &SessionFilter) -> Result<Vec<SessionRef>> {
        Ok(vec![])
    }
    async fn resolve_auto_session(
        &self,
        _: &PeerProfile,
        _: &AdapterRoutingContext,
    ) -> Result<Option<String>> {
        Ok(None)
    }
    async fn refresh_session_states(
        &self,
        _: &PeerProfile,
        _: &[String],
    ) -> Result<Vec<SessionRef>> {
        Ok(vec![])
    }
    async fn is_session_idle(&self, _: &PeerProfile, _: &str) -> Result<bool> {
        Ok(true)
    }
    async fn can_resume_session(&self, _: &PeerProfile, sid: &str) -> bool {
        sid != "unresumable"
    }
    async fn dispatch(&self, req: AdapterDispatchRequest) -> Result<AdapterDispatchOutcome> {
        let actual_session_id = req.session_key.clone();
        self.calls.lock().unwrap().push(req);
        if actual_session_id == "dispatch-fails" {
            return Err(FlockError::Internal("session stopped".into()));
        }
        Ok(AdapterDispatchOutcome {
            actual_session_id,
            channel: "app".into(),
            delivered: true,
            defer_reason: None,
            direct_reply: None,
            token_usage: None,
        })
    }
}

struct Hub {
    state: Arc<HubState>,
    runtime: Arc<Runtime>,
    dir: tempfile::TempDir,
}

impl Hub {
    fn new() -> Self {
        Self::with_runtime(Runtime::default())
    }

    fn with_runtime(runtime: Runtime) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let mut state = HubState::new(FlockStore::open(dir.path()).unwrap());
        let runtime = Arc::new(runtime);
        let adapters = &mut Arc::get_mut(&mut state).unwrap().runtime_adapters;
        adapters.clear();
        adapters.insert(runtime.kind(), runtime.clone());
        for (id, kind) in [(AG, runtime.kind()), ("pi", HarnessKind::Pi)] {
            state
                .store
                .upsert_peer(&PeerProfile {
                    id: id.into(),
                    display_name: id.into(),
                    harness_kind: kind,
                    aliases: vec![],
                    capabilities: vec![],
                    description: String::new(),
                    endpoint: PeerEndpoint::Local,
                    permissions: PeerPermissions {
                        dispatch_preference: if id == AG {
                            DispatchPreference::CliOnly
                        } else {
                            DispatchPreference::AppFirst
                        },
                        debounce_ms: 0,
                        ..Default::default()
                    },
                })
                .unwrap();
        }
        for room in ["room-a", ROOM] {
            state.store.ensure_room(Some(room), None).unwrap();
        }
        Self {
            state,
            runtime,
            dir,
        }
    }

    fn seed(&self, id: &str, room: &str, peer: &str, sid: Option<&str>) {
        self.state
            .store
            .insert_message(&ChatMessage {
                id: id.into(),
                room_id: room.into(),
                from_peer: peer.into(),
                from_session: sid.map(str::to_owned),
                content: id.into(),
                reply_to: None,
                hop_count: 1,
                attachments: vec![],
                // Fixtures are historical, always before any live send's cursor.
                created_at: 1,
                token_usage: None,
            })
            .unwrap();
    }

    async fn ask(&self) -> String {
        self.seed("binding", "room-a", AG, Some(SID));
        let mut req = request(None, "question");
        req.from_peer = Some(AG.into());
        req.from_session = Some(SID.into());
        req.targets[0].peer_id = "pi".into();
        let id = validate_and_enqueue(&self.state, req)
            .await
            .unwrap()
            .message_id;
        assert_eq!(
            self.state
                .store
                .get_message(&id)
                .unwrap()
                .unwrap()
                .from_session
                .as_deref(),
            Some(SID)
        );
        id
    }

    async fn send(&self, parent: Option<&str>, text: &str) -> DeliveryRecord {
        let mut sent = validate_and_enqueue(&self.state, request(parent, text))
            .await
            .unwrap();
        assert_eq!(sent.deliveries.len(), 1);
        sent.deliveries.remove(0)
    }

    fn row(&self, d: &DeliveryRecord) -> DeliveryRecord {
        self.state.store.get_delivery(&d.id).unwrap().unwrap()
    }

    async fn wait_delivered(&self, d: &DeliveryRecord) {
        tokio::time::timeout(Duration::from_secs(5), async {
            while self.row(d).status != DeliveryStatus::Delivered {
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
    }
}

fn request(parent: Option<&str>, text: &str) -> SendMessageRequest {
    SendMessageRequest {
        from_peer: Some("pi".into()),
        from_session: Some("pi-session".into()),
        room_id: Some(ROOM.into()),
        room_title: None,
        targets: vec![TargetRoute {
            peer_id: AG.into(),
            session_strategy: SessionStrategy::Auto,
            model: None,
        }],
        content: text.into(),
        reply_to: parent.map(str::to_owned),
        attachments: None,
    }
}

#[tokio::test]
async fn cross_room_reply_dispatches_to_the_sender_without_a_new_session() {
    let h = Hub::new();
    let parent = h.ask().await;
    let d = h.send(Some(&parent), "answer").await;
    assert_eq!(d.target_session.as_deref(), Some(SID));
    run_queue_tick(&h.state).await.unwrap();
    // This current-thread test has not yielded to the spawned dispatch yet. Once
    // the worker claims a reply, a new room reader must not also take it.
    assert_eq!(h.row(&d).status, DeliveryStatus::Dispatched);
    let inbox = h.state.hub_inbox();
    let late =
        || inbox.wait_room_messages(&h.state.store, ROOM, Some(AG), Some(SID), Some(&parent), 5);
    assert!(futures_util::poll!(Box::pin(late())).is_pending());
    h.wait_delivered(&d).await;
    // A completed push must not be replayed by polling from the old cursor.
    assert!(futures_util::poll!(Box::pin(late())).is_pending());
    let unrelated = h.send(None, "new top-level task").await;
    assert_eq!(unrelated.target_session, None);
    assert_eq!(unrelated.session_strategy, SessionStrategy::Auto);
    let calls = h.runtime.calls.lock().unwrap();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].session_key, SID);
    assert!(!calls[0].is_new_session);
    assert_eq!(
        calls[0].strategy,
        SessionStrategy::Existing {
            session_id: SID.into(),
            fallback_to_new: false,
        }
    );
}

#[tokio::test]
async fn only_one_room_reader_can_absorb_the_reply_and_push_cannot_replay_it() {
    let h = Hub::new();
    let parent = h.ask().await;
    let inbox = h.state.hub_inbox();
    let wait = |session| {
        inbox.wait_room_messages(
            &h.state.store,
            ROOM,
            Some(AG),
            Some(session),
            Some(&parent),
            5,
        )
    };
    let mut first = Box::pin(wait(SID));
    let mut second = Box::pin(wait(SID));
    let mut other = Box::pin(wait("other-session"));
    for waiter in [&mut first, &mut second, &mut other] {
        assert!(futures_util::poll!(waiter).is_pending());
    }
    let d = h.send(Some(&parent), "one reply").await;
    assert_eq!(d.status, DeliveryStatus::Queued);
    assert_eq!(d.target_session.as_deref(), Some(SID));
    run_queue_tick(&h.state).await.unwrap();
    assert_eq!(h.row(&d), d);
    assert!(futures_util::poll!(&mut other).is_pending());
    let page = first.await.unwrap();
    assert_eq!(page.messages.len(), 1);
    assert_eq!(page.messages[0].id, d.message_id);
    // Stop scans pending rows directly, without consulting the worker's waiter
    // guard. The read itself must close that window before the separate MCP ACK.
    let absorbed = h.row(&d);
    assert_eq!(absorbed.status, DeliveryStatus::Delivered);
    assert!(h.state.store.list_pending_deliveries().unwrap().is_empty());
    assert!(futures_util::poll!(&mut second).is_pending());
    drop(second);
    drop(other);
    run_queue_tick(&h.state).await.unwrap();
    assert_eq!(h.row(&d), absorbed);
    #[cfg(feature = "bundled-adapters")]
    {
        let adapter = h.state.antigravity_adapter();
        adapter.inbox().push_messages(SID, page.messages).await;
        assert_eq!(adapter.inbox().pending_count(SID).await, 1);
    }
    for _ in 0..2 {
        ack_consumed_room_deliveries(
            &h.state,
            AG,
            Some(SID),
            ROOM,
            std::slice::from_ref(&d.message_id),
        )
        .await;
    }
    let done = h.row(&d);
    assert_eq!(done, absorbed, "the MCP ACK must be idempotent");
    assert_eq!(done.target_session.as_deref(), Some(SID));
    assert!(done.delivered_at.is_some());
    assert_eq!(done.attempts, 0);
    assert_eq!(
        h.state
            .antigravity_adapter()
            .inbox()
            .pending_count(SID)
            .await,
        0
    );
    run_queue_tick(&h.state).await.unwrap();
    assert_eq!(h.row(&d), done);
    assert!(h.runtime.calls.lock().unwrap().is_empty());
    assert!(futures_util::poll!(Box::pin(wait(SID))).is_pending());
    assert!(futures_util::poll!(Box::pin(inbox.wait_peer_inbox(AG, 1))).is_pending());
}

#[tokio::test]
async fn recovered_reply_is_claimed_before_the_first_worker_tick() {
    let h = Hub::new();
    let parent = h.ask().await;
    let d = h.send(Some(&parent), "before restart").await;
    assert_eq!(d.status, DeliveryStatus::Queued);
    assert_eq!(d.target_session.as_deref(), Some(SID));
    drop(h.state);

    let state = HubState::new(FlockStore::open(h.dir.path()).unwrap());
    let recovered = state.store.recover_deliveries_on_boot().unwrap();
    assert!(recovered.contains(&d));
    spawn_queue_worker(state.clone());
    // On the current-thread runtime, don't yield to the spawned worker before reading.
    let inbox = state.hub_inbox();
    let read =
        || inbox.wait_room_messages(&state.store, ROOM, Some(AG), Some(SID), Some(&parent), 1);
    let page = read().now_or_never().expect("immediate read").unwrap();
    assert_eq!(page.messages.len(), 1);
    assert_eq!(page.messages[0].id, d.message_id);
    let claimed = state.store.get_delivery(&d.id).unwrap().unwrap();
    assert_eq!(claimed.status, DeliveryStatus::Delivered);
    assert!(read().now_or_never().is_none());
}

#[tokio::test]
async fn detached_reader_cannot_return_an_unclaimed_local_reply() {
    let h = Hub::new();
    let parent = h.ask().await;
    let d = h.send(Some(&parent), "queued reply").await;
    let detached = HubInbox::new();
    let read =
        detached.wait_room_messages(&h.state.store, ROOM, Some(AG), Some(SID), Some(&parent), 1);
    assert!(read.now_or_never().is_none());
    assert_eq!(h.row(&d).status, DeliveryStatus::Queued);
}

#[tokio::test]
async fn a_waiter_on_another_store_cannot_authorize_or_hold_a_local_reply() {
    let mut h = Hub::new();
    Arc::get_mut(&mut h.state).unwrap().runtime_adapters.clear();
    h.seed("binding", "room-a", AG, Some(SID));
    h.seed("parent", ROOM, AG, Some(SID));
    let other = Hub::new();
    other.seed("parent", ROOM, AG, Some(SID));
    let inbox = h.state.hub_inbox();
    // Register before the first enqueue attaches the inbox to its owner.
    let mut wait = Box::pin(inbox.wait_room_messages(
        &other.state.store,
        ROOM,
        Some(AG),
        Some(SID),
        Some("parent"),
        5,
    ));
    assert!(futures_util::poll!(&mut wait).is_pending());
    let d = h.send(Some("parent"), "no local waiter").await;
    assert_eq!(d.session_strategy, SessionStrategy::Auto);
    assert_eq!(d.target_session, None);
    assert!(!inbox.has_room_peer_waiter(ROOM, AG, Some(SID)));

    let foreign = other.send(Some("parent"), "other store's reply").await;
    assert_eq!(foreign.target_session.as_deref(), Some(SID));
    assert!(futures_util::poll!(&mut wait).is_pending());
    assert_eq!(other.row(&foreign).status, DeliveryStatus::Queued);
}

#[tokio::test]
async fn the_exact_parent_wins_over_newer_room_history_only_for_its_reply() {
    let h = Hub::new();
    h.seed("binding", "room-a", AG, Some(SID));
    h.seed("original", ROOM, AG, Some(SID));
    h.seed("newer", ROOM, AG, Some("room-b-session"));
    let reply = h.send(Some("original"), "answer to original").await;
    assert_eq!(reply.target_session.as_deref(), Some(SID));
    let ordinary = h.send(None, "unrelated request").await;
    assert_eq!(ordinary.session_strategy, SessionStrategy::Auto);
    assert_eq!(ordinary.target_session.as_deref(), Some("room-b-session"));
}

#[tokio::test]
async fn cancelling_a_waiter_after_enqueue_keeps_the_reply_on_the_original_session() {
    let h = Hub::new();
    let parent = h.ask().await;
    let inbox = h.state.hub_inbox();
    let mut wait = Box::pin(inbox.wait_room_messages(
        &h.state.store,
        ROOM,
        Some(AG),
        Some(SID),
        Some(&parent),
        5,
    ));
    assert!(futures_util::poll!(&mut wait).is_pending());
    let d = h.send(Some(&parent), "cancelled before read").await;
    drop(wait);
    assert_eq!(h.row(&d).status, DeliveryStatus::Queued);
    run_queue_tick(&h.state).await.unwrap();
    h.wait_delivered(&d).await;
    let calls = h.runtime.calls.lock().unwrap();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].session_key, SID);
    assert!(!calls[0].is_new_session);
}

#[tokio::test]
async fn pull_only_reply_is_readable_once_even_though_enqueue_already_marked_it_delivered() {
    for room_first in [true, false] {
        let h = Hub::new();
        h.seed("parent", ROOM, "pi", Some("pi-session"));
        let mut req = request(Some("parent"), "fast reply");
        req.from_peer = Some(AG.into());
        req.from_session = Some(SID.into());
        req.targets[0].peer_id = "pi".into();
        let sent = validate_and_enqueue(&h.state, req).await.unwrap();
        assert_eq!(sent.deliveries[0].status, DeliveryStatus::Delivered);
        let inbox = h.state.hub_inbox();
        let room = || {
            inbox.wait_room_messages(
                &h.state.store,
                ROOM,
                Some("pi"),
                Some("pi-session"),
                Some("parent"),
                1,
            )
        };
        let page = if room_first {
            room().await.unwrap()
        } else {
            inbox.wait_peer_inbox("pi", 1).await
        };
        assert_eq!(page.messages.len(), 1);
        assert_eq!(page.messages[0].id, sent.message_id);
        assert!(futures_util::poll!(Box::pin(room())).is_pending());
        assert!(futures_util::poll!(Box::pin(inbox.wait_peer_inbox("pi", 1))).is_pending());
    }
}

#[tokio::test]
async fn transient_peer_offer_and_room_reader_share_one_pending_reply() {
    for room_first in [true, false] {
        let h = Hub::new();
        let mut pi = h.state.store.get_peer("pi").unwrap().unwrap();
        pi.permissions.dispatch_preference = DispatchPreference::CliOnly;
        h.state.store.upsert_peer(&pi).unwrap();
        h.seed("parent", ROOM, "pi", None);
        let inbox = h.state.hub_inbox();
        let mut peer = Box::pin(inbox.wait_peer_inbox("pi", 5));
        assert!(futures_util::poll!(&mut peer).is_pending());
        let mut req = request(Some("parent"), "pending reply");
        req.from_peer = Some(AG.into());
        req.from_session = Some(SID.into());
        req.targets[0].peer_id = "pi".into();
        let sent = validate_and_enqueue(&h.state, req).await.unwrap();
        let d = &sent.deliveries[0];
        assert_eq!(d.status, DeliveryStatus::Queued);
        assert_eq!(d.target_session, None);
        let mut room = Box::pin(inbox.wait_room_messages(
            &h.state.store,
            ROOM,
            Some("pi"),
            Some("pi-session"),
            Some("parent"),
            5,
        ));
        let page = if room_first {
            let page = room.await.unwrap();
            assert!(futures_util::poll!(&mut peer).is_pending());
            page
        } else {
            let page = peer.await;
            assert!(futures_util::poll!(&mut room).is_pending());
            page
        };
        assert_eq!(page.messages.len(), 1);
        assert_eq!(page.messages[0].id, d.message_id);
        assert_eq!(h.row(d).status, DeliveryStatus::Delivered);
    }
}

#[tokio::test]
async fn a_stale_peer_offer_cannot_consume_a_retargeted_reply() {
    let h = Hub::new();
    let mut pi = h.state.store.get_peer("pi").unwrap().unwrap();
    pi.permissions.dispatch_preference = DispatchPreference::CliOnly;
    h.state.store.upsert_peer(&pi).unwrap();
    h.seed("parent", ROOM, "pi", None);
    let inbox = h.state.hub_inbox();
    let mut peer = Box::pin(inbox.wait_peer_inbox("pi", 5));
    assert!(futures_util::poll!(&mut peer).is_pending());
    let mut req = request(Some("parent"), "reply before session discovery");
    req.from_peer = Some(AG.into());
    req.from_session = Some(SID.into());
    req.targets[0].peer_id = "pi".into();
    let sent = validate_and_enqueue(&h.state, req).await.unwrap();
    let d = &sent.deliveries[0];
    assert_eq!(d.target_session, None);
    drop(peer);
    // With no active peer waiter, the worker can now resolve a concrete target.
    h.seed("discovered", ROOM, "pi", Some("pi-session"));
    run_queue_tick(&h.state).await.unwrap();
    let bound = h.row(d);
    assert_eq!(bound.target_session.as_deref(), Some("pi-session"));
    assert!(bound.status.is_pending());
    assert!(futures_util::poll!(Box::pin(inbox.wait_peer_inbox("pi", 5))).is_pending());
    assert_eq!(h.row(d), bound);
    let page = inbox
        .wait_room_messages(
            &h.state.store,
            ROOM,
            Some("pi"),
            Some("pi-session"),
            Some("parent"),
            1,
        )
        .await
        .unwrap();
    assert_eq!(page.messages[0].id, d.message_id);
    assert_eq!(h.row(d).status, DeliveryStatus::Delivered);
}

#[tokio::test]
async fn a_remote_peer_does_not_get_the_local_cross_room_exception_or_ack() {
    let h = Hub::new();
    let mut peer = h.state.store.get_peer(AG).unwrap().unwrap();
    peer.endpoint = PeerEndpoint::Remote {
        url: "https://remote.invalid".into(),
        auth_ref: None,
        remote_hub_id: None,
        remote_peer_id: None,
        remote_harness_kind: None,
    };
    h.state.store.upsert_peer(&peer).unwrap();
    h.seed("binding", "room-a", AG, Some(SID));
    h.seed("parent", ROOM, AG, Some(SID));
    let d = h.send(Some("parent"), "remote answer").await;
    assert_eq!(d.session_strategy, SessionStrategy::Auto);
    assert_eq!(d.target_session, None);
    ack_consumed_room_deliveries(
        &h.state,
        AG,
        Some(SID),
        ROOM,
        std::slice::from_ref(&d.message_id),
    )
    .await;
    assert_eq!(h.row(&d), d);
}

#[tokio::test]
async fn a_failed_pinned_reply_retries_only_the_original_session() {
    let h = Hub::new();
    let sid = "dispatch-fails";
    h.seed("binding", "room-a", AG, Some(sid));
    h.seed("parent", ROOM, AG, Some(sid));
    let mut peer = h.state.store.get_peer(AG).unwrap().unwrap();
    peer.permissions.max_retries = 2;
    peer.permissions.retry_backoff_ms = 0;
    h.state.store.upsert_peer(&peer).unwrap();
    let d = h.send(Some("parent"), "answer").await;
    for expected in [DeliveryStatus::Queued, DeliveryStatus::Failed] {
        run_queue_tick(&h.state).await.unwrap();
        assert_eq!(h.row(&d).status, DeliveryStatus::Dispatched);
        tokio::time::timeout(Duration::from_secs(5), async {
            while h.row(&d).status == DeliveryStatus::Dispatched {
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
        let row = h.row(&d);
        assert_eq!(row.status, expected);
        assert_eq!(row.target_session.as_deref(), Some(sid));
        assert!(row.delivered_at.is_none());
    }
    let calls = h.runtime.calls.lock().unwrap();
    assert_eq!(calls.len(), 2);
    for call in calls.iter() {
        assert!(!call.is_new_session);
        assert_eq!(call.session_key, sid);
        assert_eq!(
            call.strategy,
            SessionStrategy::Existing {
                session_id: sid.into(),
                fallback_to_new: false,
            }
        );
    }
}

#[tokio::test]
async fn cross_room_reply_without_runtime_needs_ws_evidence_or_an_exact_waiter() {
    let mut h = Hub::new();
    Arc::get_mut(&mut h.state).unwrap().runtime_adapters.clear();
    let parent = h.ask().await;
    assert!(h.state.store.get_session(AG, SID).unwrap().is_none());
    let d = h.send(Some(&parent), "no adapter or waiter").await;
    assert_eq!(d.session_strategy, SessionStrategy::Auto);
    assert_eq!(d.target_session, None);

    let inbox = h.state.hub_inbox();
    let mut wait = Box::pin(inbox.wait_room_messages(
        &h.state.store,
        ROOM,
        Some(AG),
        Some(SID),
        Some(&d.message_id),
        1,
    ));
    assert!(futures_util::poll!(&mut wait).is_pending());
    let pinned = h.send(Some(&parent), "exact waiter").await;
    assert_eq!(pinned.target_session.as_deref(), Some(SID));
    assert_eq!(wait.await.unwrap().messages[0].id, pinned.message_id);
}

#[tokio::test]
async fn offline_runtime_cannot_authorize_cross_room_reuse() {
    let h = Hub::with_runtime(Runtime {
        offline: true,
        ..Default::default()
    });
    let parent = h.ask().await;
    let d = h.send(Some(&parent), "offline adapter").await;
    assert_eq!(d.session_strategy, SessionStrategy::Auto);
    assert_eq!(d.target_session, None);
}

#[tokio::test]
async fn exact_room_waiter_can_take_a_reply_without_adapter_resume() {
    let h = Hub::new();
    let sid = "unresumable";
    h.state.record_active_room_peer_session("room-a", AG, sid);
    h.seed("parent", ROOM, AG, Some(sid));
    let inbox = h.state.hub_inbox();
    let mut wait = Box::pin(inbox.wait_room_messages(
        &h.state.store,
        ROOM,
        Some(AG),
        Some(sid),
        Some("parent"),
        1,
    ));
    assert!(futures_util::poll!(&mut wait).is_pending());
    let d = h.send(Some("parent"), "answer").await;
    assert_eq!(d.target_session.as_deref(), Some(sid));
    assert_eq!(wait.await.unwrap().messages[0].id, d.message_id);
    ack_consumed_room_deliveries(
        &h.state,
        AG,
        Some(sid),
        ROOM,
        std::slice::from_ref(&d.message_id),
    )
    .await;
    assert_eq!(h.row(&d).status, DeliveryStatus::Delivered);
}

#[tokio::test]
async fn unrelated_or_cancelled_waiters_cannot_authorize_an_unresumable_session() {
    let h = Hub::new();
    let sid = "unresumable";
    h.seed("binding", "room-a", AG, Some(sid));
    h.seed("parent", ROOM, AG, Some(sid));
    let inbox = h.state.hub_inbox();
    let wait = |session| {
        inbox.wait_room_messages(&h.state.store, ROOM, Some(AG), session, Some("parent"), 5)
    };
    let mut exact = Box::pin(wait(Some(sid)));
    assert!(futures_util::poll!(&mut exact).is_pending());
    drop(exact);
    let mut unscoped = Box::pin(wait(None));
    let mut different = Box::pin(wait(Some("other")));
    assert!(futures_util::poll!(&mut unscoped).is_pending());
    assert!(futures_util::poll!(&mut different).is_pending());
    let d = h.send(Some("parent"), "no exact waiter").await;
    assert_eq!(d.target_session, None);
    assert_eq!(d.session_strategy, SessionStrategy::Auto);
}

#[tokio::test]
async fn archived_binding_does_not_pin_a_normal_auto_reply() {
    let h = Hub::new();
    let parent = h.ask().await;
    h.state
        .store
        .update_room("room-a", None, Some(true))
        .unwrap();
    let d = h.send(Some(&parent), "ordinary reply").await;
    assert_eq!(d.target_session.as_deref(), Some(SID));
    assert_eq!(d.session_strategy, SessionStrategy::Auto);
    h.state.store.update_room(ROOM, None, Some(true)).unwrap();
    let res = validate_and_enqueue(&h.state, request(Some(&parent), "archived")).await;
    assert!(matches!(res, Err(FlockError::InvalidRequest(_))));
}

#[tokio::test]
async fn disabled_reuse_cannot_be_overridden_by_a_reply() {
    let h = Hub::new();
    let parent = h.ask().await;
    let mut peer = h.state.store.get_peer(AG).unwrap().unwrap();
    peer.permissions.allow_reuse_session = false;
    h.state.store.upsert_peer(&peer).unwrap();
    let d = h.send(Some(&parent), "answer").await;
    assert_eq!(d.target_session, None);
    assert_eq!(d.session_strategy, SessionStrategy::Auto);
}

#[tokio::test]
async fn unrelated_auto_and_nonmatching_parents_do_not_bypass_isolation() {
    let h = Hub::new();
    h.seed("different-peer", ROOM, "human", Some("not-the-sender"));
    h.seed("no-session", ROOM, AG, None);
    let parent = h.ask().await;
    let inbox = h.state.hub_inbox();
    let mut waiter = Box::pin(inbox.wait_room_messages(
        &h.state.store,
        ROOM,
        Some(AG),
        Some(SID),
        Some(&parent),
        5,
    ));
    assert!(futures_util::poll!(&mut waiter).is_pending());
    for (id, text) in [
        (None, "unrelated"),
        (Some("different-peer"), "wrong peer"),
        (Some("no-session"), "no sender session"),
    ] {
        let d = h.send(id, text).await;
        assert_eq!(d.target_session, None);
        assert_eq!(d.session_strategy, SessionStrategy::Auto);
        assert!(futures_util::poll!(&mut waiter).is_pending());
    }
}

#[tokio::test]
async fn foreign_missing_or_empty_parent_is_rejected_before_publication() {
    let h = Hub::new();
    h.seed("foreign", "room-a", AG, Some(SID));
    for parent in ["foreign", "missing", ""] {
        let result = validate_and_enqueue(&h.state, request(Some(parent), "invalid")).await;
        assert!(matches!(result, Err(FlockError::InvalidRequest(_))));
    }
    assert!(
        h.state
            .store
            .list_room_messages(ROOM, 10)
            .unwrap()
            .is_empty()
    );
}

#[tokio::test]
async fn invalid_or_unavailable_sender_is_not_reselected_from_history() {
    for (sid, cross_room) in [
        ("offline", true),
        ("unresumable", true),
        ("__new__", true),
        ("__new__:other", true),
        ("invalid/path", true),
        ("   ", true),
        ("foreign-owner", true),
        ("offline", false),
        ("invalid/path", false),
        ("unresumable", false),
    ] {
        let h = Hub::new();
        if cross_room {
            h.seed("binding", "room-a", AG, Some(sid));
        }
        h.seed("parent", ROOM, AG, Some(sid));
        if matches!(sid, "offline" | "foreign-owner") {
            h.state
                .store
                .upsert_session(&SessionRef {
                    peer_id: if sid == "offline" { AG } else { "pi" }.into(),
                    session_id: sid.into(),
                    title: None,
                    workspace_path: None,
                    run_state: if sid == "offline" {
                        RunState::Offline
                    } else {
                        RunState::Idle
                    },
                    updated_at: 1,
                    summary: None,
                    stalled: false,
                    busy_since: None,
                })
                .unwrap();
        }
        let d = h.send(Some("parent"), "answer").await;
        assert_eq!(d.target_session, None, "{sid}");
        if sid == "offline" {
            let inbox = h.state.hub_inbox();
            let wait = inbox.wait_room_messages(
                &h.state.store,
                ROOM,
                Some(AG),
                Some(sid),
                Some("parent"),
                1,
            );
            assert!(futures_util::poll!(Box::pin(wait)).is_pending());
            assert_eq!(h.row(&d), d);
        }
    }
}
