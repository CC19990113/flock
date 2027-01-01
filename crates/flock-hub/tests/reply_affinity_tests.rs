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
use flock_store::{FlockStore, LOCAL_PULL_PENDING, LOCAL_PULL_TAKEN};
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
    proposed: Option<String>,
    listed: Vec<SessionRef>,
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
        Ok(self.listed.clone())
    }
    async fn resolve_auto_session(
        &self,
        _: &PeerProfile,
        _: &AdapterRoutingContext,
    ) -> Result<Option<String>> {
        Ok(self.proposed.clone())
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

    fn without_runtime() -> Self {
        let mut h = Self::new();
        Arc::get_mut(&mut h.state).unwrap().runtime_adapters.clear();
        h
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
            state
                .store
                .set_room_members(room, &[AG.into(), "pi".into()])
                .unwrap();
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
        let id = validate_and_enqueue(&self.state, to_pi(None, "question"))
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

    async fn pull_reply(&self) -> DeliveryRecord {
        self.seed("parent", ROOM, "pi", Some("pi-session"));
        let mut sent = validate_and_enqueue(&self.state, to_pi(Some("parent"), "fast reply"))
            .await
            .unwrap();
        let d = sent.deliveries.remove(0);
        assert_eq!(d.status, DeliveryStatus::Queued);
        assert_eq!(d.wait_reason.as_deref(), Some(LOCAL_PULL_PENDING));
        assert_eq!(d.attempts, 0);
        assert_eq!(d.delivered_at, None);
        d
    }

    // Independent database, identical IDs, same in-memory inbox (including the MCP ACK path).
    fn mirror(&self, d: &DeliveryRecord, status: Option<DeliveryStatus>) -> Self {
        let mut other = Self::new();
        Arc::get_mut(&mut other.state).unwrap().hub_inbox = self.state.hub_inbox();
        for id in ["parent", &d.message_id] {
            let mut message = self.state.store.get_message(id).unwrap().unwrap();
            message.content = format!("other: {}", message.content);
            other.state.store.insert_message(&message).unwrap();
        }
        if let Some(status) = status {
            let mut copy = d.clone();
            copy.status = status;
            if status.is_pending() {
                copy.delivered_at = None;
                copy.attempts = 0;
            }
            other.state.store.insert_delivery(&copy).unwrap();
        }
        other
    }

    fn read_now(&self, peer: &str, sid: &str) -> Vec<ChatMessage> {
        self.state
            .hub_inbox
            .wait_room_messages(
                &self.state.store,
                ROOM,
                Some(peer),
                Some(sid),
                Some("parent"),
                1,
            )
            .now_or_never()
            .map(|page| page.unwrap().messages)
            .unwrap_or_default()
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

fn to_pi(parent: Option<&str>, text: &str) -> SendMessageRequest {
    let mut req = request(parent, text);
    req.from_peer = Some(AG.into());
    req.from_session = Some(SID.into());
    req.targets[0].peer_id = "pi".into();
    req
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
async fn t05_live_adapter_proof_resumes_the_only_allowed_session_before_background_refresh() {
    let project = tempfile::tempdir().unwrap();
    let listed = serde_json::from_value(serde_json::json!({
        "peer_id":AG, "session_id":SID, "workspace_path":project.path(), "run_state":"idle"
    }))
    .unwrap();
    let h = Hub::with_runtime(Runtime {
        proposed: Some(SID.into()),
        listed: vec![listed],
        ..Default::default()
    });
    let store = &h.state.store;
    let mut peer = store.get_peer(AG).unwrap().unwrap();
    peer.permissions.allow_new_session = false;
    store.upsert_peer(&peer).unwrap();
    store
        .set_room_workspace(ROOM, project.path().to_str(), None)
        .unwrap();
    let d = h.send(None, "work in the current project").await;
    assert_eq!(d.target_session.as_deref(), Some(SID));
    assert!(store.get_session(AG, SID).unwrap().is_none());
    run_queue_tick(&h.state).await.unwrap();
    h.wait_delivered(&d).await;
    let calls = h.runtime.calls.lock().unwrap();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].session_key, SID);
    assert_eq!(
        calls[0].caller_workspace.as_deref(),
        project.path().to_str()
    );
    assert!(!calls[0].is_new_session);
}

#[tokio::test]
async fn t05_no_new_permission_does_not_authorize_an_unrelated_adapter_fallback() {
    for workspace in ["missing", "foreign", "matching"] {
        let h = Hub::with_runtime(Runtime {
            proposed: Some(SID.into()),
            ..Default::default()
        });
        let store = &h.state.store;
        let mut ag = store.get_peer(AG).unwrap().unwrap();
        ag.permissions.allow_new_session = false;
        store.upsert_peer(&ag).unwrap();
        let project = tempfile::tempdir().unwrap();
        let unrelated = tempfile::tempdir().unwrap();
        let dir = if workspace == "matching" {
            project.path()
        } else {
            unrelated.path()
        };
        if workspace != "missing" {
            store
                .set_room_workspace(ROOM, project.path().to_str(), None)
                .unwrap();
        }
        store
            .upsert_session(
                &serde_json::from_value(serde_json::json!({
                    "peer_id":AG, "session_id":SID, "workspace_path":dir, "run_state":"idle"
                }))
                .unwrap(),
            )
            .unwrap();
        let row = h.send(None, workspace).await;
        if workspace == "matching" {
            assert_eq!(row.target_session.as_deref(), Some(SID));
            run_queue_tick(&h.state).await.unwrap();
            h.wait_delivered(&row).await;
            assert_eq!(h.runtime.calls.lock().unwrap().len(), 1);
        } else {
            assert_eq!(row.target_session, None, "{workspace}");
            run_queue_tick(&h.state).await.unwrap();
            assert_eq!(h.row(&row).attempts, 0);
            assert!(h.runtime.calls.lock().unwrap().is_empty());
        }
    }
}

#[tokio::test]
async fn t05_human_preview_freezes_only_an_authorized_cross_room_reply() {
    use flock_hub::room_policy::{HumanChannelMessageRequest, resolve_human_channel};
    let h = Hub::new();
    let parent = h.ask().await;
    let mut request: HumanChannelMessageRequest = serde_json::from_value(serde_json::json!({
        "op_id":"reconfirm", "content":"continue", "targets":[AG], "reply_to":parent
    }))
    .unwrap();
    let plan = resolve_human_channel(&h.state, ROOM, &request)
        .await
        .unwrap();
    assert_eq!(
        plan.plan.targets[0].session_strategy,
        SessionStrategy::Existing {
            session_id: SID.into(),
            fallback_to_new: false
        }
    );
    request.message.reply_to = None;
    let fresh = resolve_human_channel(&h.state, ROOM, &request)
        .await
        .unwrap();
    assert_eq!(
        fresh.plan.targets[0].session_strategy,
        SessionStrategy::Auto
    );
    assert_ne!(fresh.plan.fingerprint, plan.plan.fingerprint);
}

#[tokio::test]
async fn t05_missing_explicit_checkout_never_reuses_the_quoted_session() {
    let h = Hub::new();
    h.seed("parent", ROOM, AG, Some(SID));
    let mut req = request(Some("parent"), "new project");
    req.targets[0].session_strategy = SessionStrategy::New {
        title: None,
        cwd: Some(h.dir.path().join("missing").display().to_string()),
    };
    let result = validate_and_enqueue(&h.state, req).await;
    assert!(
        matches!(result, Err(FlockError::InvalidRequest(_))),
        "{result:?}"
    );
    assert!(h.state.store.list_deliveries(None, 1).unwrap().is_empty());
    assert_eq!(h.state.store.list_room_messages(ROOM, 10).unwrap().len(), 1);
}

#[tokio::test]
async fn t05_removed_checkout_does_not_start_in_an_alternate_directory() {
    let h = Hub::new();
    h.state
        .store
        .set_room_workspace(ROOM, h.dir.path().to_str(), None)
        .unwrap();
    let checkout = tempfile::tempdir().unwrap();
    let mut req = request(None, "must run here");
    req.targets[0].session_strategy = SessionStrategy::New {
        title: None,
        cwd: Some(checkout.path().display().to_string()),
    };
    let mut sent = validate_and_enqueue(&h.state, req).await.unwrap();
    let d = sent.deliveries.remove(0);
    checkout.close().unwrap();
    run_queue_tick(&h.state).await.unwrap();
    tokio::time::timeout(Duration::from_secs(4), async {
        while !h.row(&d).status.is_terminal() {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    assert!(h.runtime.calls.lock().unwrap().is_empty());
    assert_eq!(h.row(&d).status, DeliveryStatus::Failed);
    assert!(h.row(&d).last_error.unwrap().contains("workspace"));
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
    let reserved = h.row(&d);
    assert_eq!(reserved.status, DeliveryStatus::Dispatched);
    assert_eq!(
        reserved.wait_reason.as_deref(),
        Some(flock_store::AWAITING_DISPATCH_START)
    );
    assert_eq!(reserved.attempts, 0);
    let inbox = h.state.hub_inbox();
    let late =
        || inbox.wait_room_messages(&h.state.store, ROOM, Some(AG), Some(SID), Some(&parent), 5);
    assert!(futures_util::poll!(Box::pin(late())).is_pending());
    assert_eq!(h.row(&d), reserved);
    // Neither a late subscription nor a duplicate room receipt transfers
    // the already reserved reply away from the original push.
    ack_consumed_room_deliveries(
        &h.state,
        AG,
        Some(SID),
        ROOM,
        std::slice::from_ref(&d.message_id),
    )
    .await;
    assert_eq!(h.row(&d), reserved);
    h.wait_delivered(&d).await;
    assert_eq!(h.row(&d).attempts, 1);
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
    // The original question for Pi remains unread in its durable Pull inbox.
    let remaining = h.state.store.list_pending_deliveries().unwrap();
    assert_eq!(remaining.len(), 1);
    assert_eq!(remaining[0].message_id, parent);
    assert_eq!(remaining[0].target_peer, "pi");
    assert_eq!(
        remaining[0].wait_reason.as_deref(),
        Some(LOCAL_PULL_PENDING)
    );
    assert_eq!(remaining[0].attempts, 0);
    assert_eq!(remaining[0].delivered_at, None);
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
    let h = Hub::without_runtime();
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
async fn pull_only_reply_is_claimed_once_by_the_qualified_room_or_peer_reader() {
    for room_first in [true, false] {
        let h = Hub::new();
        let d = h.pull_reply().await;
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
        // A sessionless reader cannot take the durable copy for pi-session.
        assert!(inbox.wait_peer_inbox("pi", 1).now_or_never().is_none());
        assert_eq!(h.row(&d), d);
        let page = if room_first {
            room().await.unwrap()
        } else {
            inbox
                .wait_peer_inbox_for_session("pi", "pi-session", 1)
                .await
        };
        let taken = h.row(&d);
        if room_first {
            assert_eq!(taken.status, DeliveryStatus::Delivered);
            assert!(taken.delivered_at.is_some());
        } else {
            assert_eq!(taken.status, DeliveryStatus::Dispatched);
            assert_eq!(taken.wait_reason.as_deref(), Some(LOCAL_PULL_TAKEN));
            assert_eq!(taken.attempts, 1);
            assert_eq!(taken.delivered_at, None);
        }
        assert!(
            inbox
                .wait_peer_inbox_for_session("pi", "pi-session", 1)
                .now_or_never()
                .is_none()
        );
        assert_eq!(page.messages.len(), 1);
        assert_eq!(page.messages[0].id, d.message_id);
        assert!(futures_util::poll!(Box::pin(room())).is_pending());
        assert!(futures_util::poll!(Box::pin(inbox.wait_peer_inbox("pi", 1))).is_pending());
    }
}

async fn check_foreign_pull(status: Option<DeliveryStatus>) {
    let a = Hub::new();
    let d = a.pull_reply().await;
    let b = a.mirror(&d, status);
    let foreign = b.read_now("pi", "pi-session");
    let own = a.read_now("pi", "pi-session");
    assert_eq!((foreign.len(), own.len()), (0, 1));
    assert_eq!(own[0].id, d.message_id);
    assert_eq!(own[0].content, "fast reply");
    assert!(a.read_now("pi", "pi-session").is_empty());
    assert!(
        a.state
            .hub_inbox
            .wait_peer_inbox("pi", 1)
            .now_or_never()
            .is_none()
    );
}

#[tokio::test]
async fn foreign_delivered_row_cannot_take_the_owners_pull_reply() {
    check_foreign_pull(Some(DeliveryStatus::Delivered)).await;
}

#[tokio::test]
async fn foreign_reply_without_a_target_row_cannot_take_the_owners_pull_reply() {
    check_foreign_pull(None).await;
}

#[tokio::test]
async fn foreign_queued_row_cannot_take_the_owners_pull_reply() {
    check_foreign_pull(Some(DeliveryStatus::Queued)).await;
}

#[tokio::test]
async fn ordinary_foreign_history_is_readable_but_cannot_drain_a_pull_copy() {
    let a = Hub::new();
    a.seed("parent", ROOM, "pi", Some("pi-session"));
    let sent = validate_and_enqueue(&a.state, to_pi(None, "ordinary"))
        .await
        .unwrap();
    let d = &sent.deliveries[0];
    assert_eq!(d.status, DeliveryStatus::Queued);
    assert_eq!(d.wait_reason.as_deref(), Some(LOCAL_PULL_PENDING));
    assert_eq!(d.delivered_at, None);
    for status in [None, Some(DeliveryStatus::Delivered)] {
        let b = a.mirror(d, status);
        assert_eq!(b.read_now("pi", "pi-session")[0].content, "other: ordinary");
    }
    let page = a
        .state
        .hub_inbox
        .wait_peer_inbox_for_session("pi", "pi-session", 1)
        .now_or_never()
        .unwrap();
    let taken = a.row(d);
    assert_eq!(taken.wait_reason.as_deref(), Some(LOCAL_PULL_TAKEN));
    assert_eq!(taken.attempts, 1);
    assert_eq!(taken.delivered_at, None);
    assert_eq!(page.messages[0].id, d.message_id);
    assert_eq!(page.messages[0].content, "ordinary");
}

#[tokio::test]
async fn unattached_history_reader_cannot_claim_a_standalone_peer_copy() {
    let a = Hub::new();
    let mut b = Hub::new();
    Arc::get_mut(&mut b.state).unwrap().hub_inbox = a.state.hub_inbox();
    b.seed("parent", ROOM, "pi", Some("pi-session"));
    let mut event = b.state.store.get_message("parent").unwrap().unwrap();
    event.id = "event".into();
    event.from_peer = AG.into();
    event.from_session = Some(SID.into());
    event.created_at += 1;
    event.content = "history".into();
    b.state.store.insert_message(&event).unwrap();
    event.content = "standalone push".into();
    let inbox = a.state.hub_inbox();
    inbox.push_peer_messages("pi", vec![event.clone()]).await;
    assert_eq!(b.read_now("pi", "pi-session")[0].content, "history");
    let page = inbox.wait_peer_inbox("pi", 1).now_or_never().unwrap();
    assert_eq!(page.messages, [event]);
}

#[tokio::test]
async fn foreign_mcp_ack_cannot_consume_the_owners_unread_pull_reply() {
    let a = Hub::new();
    let d = a.pull_reply().await;
    let b = a.mirror(&d, Some(DeliveryStatus::Queued));
    ack_consumed_room_deliveries(
        &b.state,
        "pi",
        Some("pi-session"),
        ROOM,
        std::slice::from_ref(&d.message_id),
    )
    .await;
    // An inbox attached to a different Store cannot ACK either database.
    assert_eq!(b.row(&d).status, DeliveryStatus::Queued);
    assert_eq!(b.row(&d).delivered_at, None);
    assert_eq!(a.row(&d), d);
    assert_eq!(a.read_now("pi", "pi-session")[0].id, d.message_id);
    assert!(a.read_now("pi", "pi-session").is_empty());
}

async fn mirrored_queued_message() -> (Hub, Hub, DeliveryRecord) {
    let a = Hub::new();
    a.seed("parent", ROOM, AG, Some(SID));
    let d = a.send(None, "ordinary").await;
    assert_eq!(d.status, DeliveryStatus::Queued);
    assert_eq!(d.target_session.as_deref(), Some(SID));
    let b = a.mirror(&d, Some(DeliveryStatus::Queued));
    (a, b, d)
}

#[tokio::test]
async fn foreign_history_read_cannot_reserve_the_owners_delivery() {
    let (a, b, d) = mirrored_queued_message().await;
    assert_eq!(b.read_now(AG, SID)[0].content, "other: ordinary");
    run_queue_tick(&a.state).await.unwrap();
    assert_eq!(a.row(&d).status, DeliveryStatus::Dispatched);
    a.wait_delivered(&d).await;
}

#[tokio::test]
async fn foreign_mcp_ack_cannot_clear_the_owners_reservation() {
    let (a, b, d) = mirrored_queued_message().await;
    assert_eq!(a.read_now(AG, SID)[0].id, d.message_id);
    let ids = std::slice::from_ref(&d.message_id);
    ack_consumed_room_deliveries(&b.state, AG, Some(SID), ROOM, ids).await;
    // An inbox attached to a different Store cannot ACK either database.
    assert_eq!(b.row(&d).status, DeliveryStatus::Queued);
    assert_eq!(b.row(&d).delivered_at, None);
    run_queue_tick(&a.state).await.unwrap();
    assert_eq!(a.row(&d).status, DeliveryStatus::Queued);
    ack_consumed_room_deliveries(&a.state, AG, Some(SID), ROOM, ids).await;
    assert_eq!(a.row(&d).status, DeliveryStatus::Delivered);
    assert!(a.runtime.calls.lock().unwrap().is_empty());
}

#[tokio::test]
async fn foreign_publisher_cannot_stage_a_pull_copy_in_the_owners_inbox() {
    let a = Hub::new();
    let d = a.pull_reply().await;
    let b = a.mirror(&d, None);
    let req = to_pi(Some("parent"), "other reply");
    assert!(matches!(
        validate_and_enqueue(&b.state, req).await,
        Err(FlockError::Internal(_))
    ));
    assert!(matches!(
        run_queue_tick(&b.state).await,
        Err(FlockError::Internal(_))
    ));
    assert!(b.state.store.list_deliveries(None, 10).unwrap().is_empty());
    assert!(
        a.state
            .hub_inbox
            .wait_peer_inbox("pi", 1)
            .now_or_never()
            .is_none()
    );
    let page = a
        .state
        .hub_inbox
        .wait_peer_inbox_for_session("pi", "pi-session", 1)
        .await;
    assert_eq!(a.row(&d).wait_reason.as_deref(), Some(LOCAL_PULL_TAKEN));
    assert_eq!(page.messages.len(), 1);
    assert_eq!(page.messages[0].id, d.message_id);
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
    let h = Hub::without_runtime();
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

// Exercise the real adapter registration path on a loopback-only ephemeral port.
async fn reply_with_ws(h: &Hub, connected_peer: &str, sid: &str) -> DeliveryRecord {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let app = axum::Router::new()
        .route(
            "/ws/adapter/{peer_id}",
            axum::routing::get(flock_hub::ws::ws_adapter_handler),
        )
        .with_state(h.state.clone());
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let url = format!("ws://{addr}/ws/adapter/{connected_peer}");
    let (mut socket, _) = tokio_tungstenite::connect_async(url).await.unwrap();
    tokio::time::timeout(Duration::from_secs(5), async {
        while h.state.ws_bus.get_handle(connected_peer).await.is_none() {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    h.seed("binding", "room-a", AG, Some(sid));
    h.seed("parent", ROOM, AG, Some(sid));
    let d = h.send(Some("parent"), "answer").await;
    socket.close(None).await.unwrap();
    server.abort();
    d
}

fn idle_session(h: &Hub, sid: &str) {
    h.state
        .store
        .upsert_session(&SessionRef {
            peer_id: AG.into(),
            session_id: sid.into(),
            title: None,
            workspace_path: None,
            run_state: RunState::Idle,
            updated_at: 1,
            summary: None,
            stalled: false,
            busy_since: None,
        })
        .unwrap();
}

#[tokio::test]
async fn ws_without_runtime_can_pin_a_known_live_session() {
    let h = Hub::without_runtime();
    idle_session(&h, SID);
    let d = reply_with_ws(&h, AG, SID).await;
    assert_eq!(d.target_session.as_deref(), Some(SID));
    assert_eq!(
        d.session_strategy,
        SessionStrategy::Existing {
            session_id: SID.into(),
            fallback_to_new: false,
        }
    );
}

#[tokio::test]
async fn ws_without_runtime_cannot_pin_an_unknown_session() {
    let h = Hub::without_runtime();
    let d = reply_with_ws(&h, AG, SID).await;
    assert!(h.state.store.get_session(AG, SID).unwrap().is_none());
    assert_eq!(d.target_session, None);
    assert_eq!(d.session_strategy, SessionStrategy::Auto);
}

#[tokio::test]
async fn ws_for_another_peer_cannot_pin_a_known_session() {
    let h = Hub::without_runtime();
    idle_session(&h, SID);
    let d = reply_with_ws(&h, "pi", SID).await;
    assert_eq!(d.target_session, None);
    assert_eq!(d.session_strategy, SessionStrategy::Auto);
}

#[tokio::test]
async fn ws_cannot_override_an_online_runtimes_resume_rejection() {
    let h = Hub::new();
    idle_session(&h, "unresumable");
    let d = reply_with_ws(&h, AG, "unresumable").await;
    assert_eq!(d.target_session, None);
    assert_eq!(d.session_strategy, SessionStrategy::Auto);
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
