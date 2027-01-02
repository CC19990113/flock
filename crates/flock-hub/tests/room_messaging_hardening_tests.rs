//! End-to-end queue and room-inbox invariants with a temporary store and controlled runtime.
use flock_core::{
    AdapterCapabilities, AdapterDispatchOutcome, AdapterDispatchRequest, AdapterRoutingContext,
    ChatMessage, DeliveryRecord, DeliveryStatus, DispatchPreference, FlockError, HarnessKind,
    HarnessRuntimeAdapter, PeerEndpoint, PeerPermissions, PeerProfile, Result, RunState,
    SendMessageRequest, SendMessageResponse, SessionFilter, SessionRef, SessionStrategy,
    TargetRoute, now_unix_ms, now_unix_secs,
};
use flock_hub::inbox::ack_consumed_room_deliveries;
use flock_hub::queue::{run_queue_tick, validate_and_enqueue};
use flock_hub::{HubState, build_router};
use flock_store::{AWAITING_DISPATCH_START, DISPATCH_RESULT_UNKNOWN, FlockStore};
use serde_json::{Value, json};
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, AtomicUsize, Ordering},
};
use std::time::Duration;
use tokio::sync::Notify;
use tokio::time::{sleep, timeout};

const ROOM: &str = "workroom";
const LIMIT: Duration = Duration::from_secs(5);

// Yield during the idle probe so concurrent ticks both have a chance to read the same row.
// The one-shot gate also lets a consumer ACK or pause between the read and the claim.
#[derive(Default)]
struct Runtime {
    busy: AtomicBool,
    block_probe: AtomicBool,
    block_dispatch: AtomicBool,
    entered: Notify,
    resume: Notify,
    failures: AtomicUsize,
    calls: Mutex<Vec<AdapterDispatchRequest>>,
}

#[async_trait::async_trait]
impl HarnessRuntimeAdapter for Runtime {
    fn kind(&self) -> HarnessKind {
        HarnessKind::DshDesktop
    }
    fn capabilities(&self) -> AdapterCapabilities {
        AdapterCapabilities::default()
    }
    async fn is_online(&self, _: &PeerProfile) -> bool {
        true
    }
    async fn can_push_inbound(&self, peer: &PeerProfile) -> bool {
        peer.id != "reader"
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
        peer: &PeerProfile,
        sessions: &[String],
    ) -> Result<Vec<SessionRef>> {
        if peer.id == "alpha" && sessions == ["work"] {
            return Ok(vec![SessionRef {
                peer_id: peer.id.clone(),
                session_id: sessions[0].clone(),
                run_state: RunState::Busy,
                updated_at: now_unix_secs(),
                title: Some("live".into()),
                workspace_path: None,
                summary: None,
                stalled: false,
                busy_since: None,
            }]);
        }
        Ok(vec![])
    }
    async fn is_session_idle(&self, _: &PeerProfile, session: &str) -> Result<bool> {
        if self.block_probe.swap(false, Ordering::SeqCst) {
            self.entered.notify_one();
            self.resume.notified().await;
        }
        tokio::task::yield_now().await;
        Ok(session != "main" || !self.busy.load(Ordering::SeqCst))
    }
    async fn dispatch(&self, req: AdapterDispatchRequest) -> Result<AdapterDispatchOutcome> {
        let session = req.session_key.clone();
        self.calls.lock().unwrap().push(req);
        if self.block_dispatch.swap(false, Ordering::SeqCst) {
            self.entered.notify_one();
            self.resume.notified().await;
        }
        if self
            .failures
            .fetch_update(Ordering::SeqCst, Ordering::SeqCst, |n| n.checked_sub(1))
            .is_ok()
        {
            return Err(FlockError::Internal("temporary dispatch timeout".into()));
        }
        Ok(AdapterDispatchOutcome {
            actual_session_id: session,
            delivered: true,
            channel: "app".into(),
            defer_reason: None,
            direct_reply: None,
            token_usage: None,
        })
    }
}

struct Hub {
    state: Arc<HubState>,
    runtime: Arc<Runtime>,
    _dir: tempfile::TempDir,
}

impl Hub {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let mut state = HubState::new(FlockStore::open(dir.path()).unwrap());
        let runtime = Arc::new(Runtime::default());
        Arc::get_mut(&mut state)
            .unwrap()
            .runtime_adapters
            .insert(runtime.kind(), runtime.clone());
        for id in ["alpha", "beta", "reader"] {
            let pull = id == "reader";
            state
                .store
                .upsert_peer(&PeerProfile {
                    id: id.into(),
                    display_name: id.into(),
                    aliases: vec![format!("{id}-alias")],
                    harness_kind: runtime.kind(),
                    capabilities: vec![],
                    description: String::new(),
                    endpoint: PeerEndpoint::Local,
                    permissions: PeerPermissions {
                        max_autonomous_hops: 3,
                        debounce_ms: 0,
                        max_retries: 3,
                        retry_backoff_ms: 120,
                        dispatch_preference: if pull {
                            DispatchPreference::AppFirst
                        } else {
                            DispatchPreference::CliOnly
                        },
                        ..Default::default()
                    },
                })
                .unwrap();
        }
        state.store.ensure_room(Some(ROOM), None).unwrap();
        state
            .store
            .set_room_members(ROOM, &["alpha".into(), "beta".into(), "reader".into()])
            .unwrap();
        Self {
            state,
            runtime,
            _dir: dir,
        }
    }

    async fn http(&self) -> String {
        let socket = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", socket.local_addr().unwrap());
        let app = build_router(self.state.clone())
            .into_make_service_with_connect_info::<std::net::SocketAddr>();
        tokio::spawn(async move { axum::serve(socket, app).await.unwrap() });
        base
    }

    async fn send(&self, req: SendMessageRequest) -> SendMessageResponse {
        validate_and_enqueue(&self.state, req).await.unwrap()
    }

    async fn enqueue(&self, session: &str, content: &str) -> DeliveryRecord {
        self.send(request("human", vec![existing("beta", session)], content))
            .await
            .deliveries
            .remove(0)
    }

    fn row(&self, d: &DeliveryRecord) -> DeliveryRecord {
        self.state.store.get_delivery(&d.id).unwrap().unwrap()
    }

    fn message(&self, id: &str) -> ChatMessage {
        self.state.store.get_message(id).unwrap().unwrap()
    }

    async fn until(&self, d: &DeliveryRecord, status: DeliveryStatus) -> DeliveryRecord {
        timeout(LIMIT, async {
            loop {
                let row = self.row(d);
                if row.status == status {
                    return row;
                }
                sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .unwrap_or_else(|_| panic!("expected {status}, got {:?}", self.row(d)))
    }

    async fn tick(&self) {
        run_queue_tick(&self.state).await.unwrap();
    }

    fn calls(&self) -> Vec<AdapterDispatchRequest> {
        self.runtime.calls.lock().unwrap().clone()
    }

    fn seed(&self, id: &str, created_at: i64) {
        self.state
            .store
            .insert_message(&ChatMessage {
                id: id.into(),
                room_id: ROOM.into(),
                from_peer: "human".into(),
                from_session: None,
                content: id.into(),
                reply_to: None,
                hop_count: 0,
                attachments: vec![],
                created_at,
                token_usage: None,
            })
            .unwrap();
    }

    async fn wait(&self, peer: &str, session: &str, cursor: &str) -> Result<Vec<ChatMessage>> {
        self.state
            .hub_inbox()
            .wait_room_messages(
                &self.state.store,
                ROOM,
                Some(peer),
                Some(session),
                Some(cursor),
                1,
            )
            .await
            .map(|r| r.messages)
    }
}

fn route(peer: &str, strategy: SessionStrategy) -> TargetRoute {
    TargetRoute {
        peer_id: peer.into(),
        session_strategy: strategy,
        model: None,
    }
}

fn existing(peer: &str, session: &str) -> TargetRoute {
    route(
        peer,
        SessionStrategy::Existing {
            session_id: session.into(),
            fallback_to_new: false,
        },
    )
}

fn new_session(peer: &str) -> TargetRoute {
    route(
        peer,
        SessionStrategy::New {
            title: None,
            cwd: None,
        },
    )
}

fn request(from: &str, targets: Vec<TargetRoute>, content: &str) -> SendMessageRequest {
    SendMessageRequest {
        from_peer: Some(from.into()),
        from_session: None,
        room_id: Some(ROOM.into()),
        room_title: None,
        targets,
        content: content.into(),
        reply_to: None,
        attachments: None,
    }
}

async fn reach(deadline: i64) {
    sleep(Duration::from_millis(
        (deadline - now_unix_ms()).max(0) as u64 + 2,
    ))
    .await;
}

fn ids(messages: &[ChatMessage]) -> Vec<&str> {
    messages.iter().map(|m| m.id.as_str()).collect()
}

#[tokio::test]
async fn busy_session_debounces_in_order_while_another_session_progresses() {
    let h = Hub::new();
    let mut peer = h.state.store.get_peer("beta").unwrap().unwrap();
    peer.permissions.debounce_ms = 150;
    h.state.store.upsert_peer(&peer).unwrap();
    h.runtime.busy.store(true, Ordering::SeqCst);
    let a = h.enqueue("main", "first").await;
    let other = h.enqueue("side", "independent").await;
    h.tick().await;
    let parked = h.row(&a);
    assert_eq!(parked.status, DeliveryStatus::WaitingIdle);
    assert!(parked.wait_reason.unwrap().contains("busy"));
    assert_eq!(parked.attempts, 0);
    assert!(parked.debounce_until.is_none());
    reach(h.row(&other).debounce_until.unwrap()).await;
    h.tick().await;
    h.until(&other, DeliveryStatus::Delivered).await;
    assert_eq!(h.calls()[0].session_key, "side");
    assert_eq!(h.row(&a).status, DeliveryStatus::WaitingIdle);

    h.runtime.busy.store(false, Ordering::SeqCst);
    h.tick().await;
    let initial = h.row(&a).debounce_until.unwrap();
    sleep(Duration::from_millis(15)).await;
    let b = h.enqueue("main", "second").await;
    let c = h.enqueue("main", "third").await;
    h.tick().await;
    let extended = h.row(&c).debounce_until.unwrap();
    assert!(extended > initial);
    assert_eq!(h.row(&a).debounce_until, Some(initial));
    assert_eq!(h.calls().len(), 1);
    reach(extended).await;
    h.tick().await;
    h.until(&c, DeliveryStatus::Delivered).await;
    let calls = h.calls();
    assert_eq!(calls.len(), 4);
    let header = format!("[Flock room={ROOM} channel_id=main label=\"Main\"]\n");
    for (d, call) in [&a, &b, &c].into_iter().zip(&calls[1..]) {
        assert_eq!(call.session_key, "main");
        assert_eq!(call.messages.len(), 1);
        let m = &call.messages[0];
        assert_eq!(m.id, d.message_id);
        assert_eq!(m.created_at, d.created_at);
        let mut dispatch_copy = m.clone();
        dispatch_copy.content = dispatch_copy
            .content
            .strip_prefix(&header)
            .expect("each independent dispatch must have the exact main channel header")
            .to_owned();
        assert_eq!(&dispatch_copy, &h.message(&m.id));
        let done = h.row(d);
        assert_eq!(done.status, DeliveryStatus::Delivered);
        assert_eq!(done.attempts, 1);
        assert!(done.delivered_at.unwrap() >= extended);
        assert!(done.wait_reason.is_none());
    }
    assert!(
        calls[1..]
            .windows(2)
            .all(|w| w[0].messages[0].created_at <= w[1].messages[0].created_at)
    );
}

#[tokio::test]
async fn pause_and_resume_keep_order_and_dispatch_once() {
    let h = Hub::new();
    h.state.store.set_paused(true).unwrap();
    let a = h.enqueue("main", "one").await;
    let b = h.enqueue("main", "two").await;
    for _ in 0..2 {
        h.tick().await;
        for d in [&a, &b] {
            let parked = h.row(d);
            assert_eq!(parked.status, DeliveryStatus::WaitingIdle);
            assert!(parked.wait_reason.unwrap().contains("global_paused"));
            assert_eq!(parked.attempts, 0);
        }
    }
    assert!(h.calls().is_empty());
    h.state.store.set_paused(false).unwrap();
    h.tick().await;
    h.until(&b, DeliveryStatus::Delivered).await;
    h.tick().await;
    let calls = h.calls();
    assert_eq!(calls.len(), 2);
    assert_eq!(ids(&calls[0].messages), [a.message_id]);
    assert_eq!(ids(&calls[1].messages), [b.message_id]);
}

#[tokio::test]
async fn same_session_in_two_rooms_never_shares_a_prompt_or_reply_context() {
    let h = Hub::new();
    let first = h.enqueue("main", "first room").await;
    let mut req = request("human", vec![existing("beta", "main")], "other room");
    req.room_id = Some("other".into());
    let second = h.send(req).await.deliveries.remove(0);
    h.tick().await;
    h.until(&first, DeliveryStatus::Delivered).await;
    h.tick().await;
    h.until(&second, DeliveryStatus::Delivered).await;
    let batches = h.calls();
    assert_eq!(batches.len(), 2);
    for batch in batches {
        assert_eq!(batch.messages.len(), 1);
        assert_eq!(batch.messages[0].room_id, batch.room_id);
    }
}

#[tokio::test]
async fn racing_workers_claim_only_once() {
    let h = Hub::new();
    let d = h.enqueue("main", "only once").await;
    timeout(LIMIT, async {
        tokio::join!(h.tick(), h.tick(), h.tick());
    })
    .await
    .unwrap();
    let done = h.until(&d, DeliveryStatus::Delivered).await;
    assert_eq!(done.attempts, 1);
    assert_eq!(h.calls().len(), 1);
}

#[tokio::test]
async fn room_ack_during_idle_probe_cannot_be_overwritten_by_a_stale_tick() {
    let h = Hub::new();
    let d = h.enqueue("main", "read via room").await;
    h.runtime.block_probe.store(true, Ordering::SeqCst);
    let st = h.state.clone();
    let tick = tokio::spawn(async move { run_queue_tick(&st).await.unwrap() });
    timeout(LIMIT, h.runtime.entered.notified()).await.unwrap();
    timeout(
        LIMIT,
        ack_consumed_room_deliveries(
            &h.state,
            "beta",
            Some("main"),
            ROOM,
            std::slice::from_ref(&d.message_id),
        ),
    )
    .await
    .unwrap();
    let acked = h.row(&d);
    assert_eq!(acked.status, DeliveryStatus::Delivered);
    h.runtime.resume.notify_one();
    timeout(LIMIT, tick).await.unwrap().unwrap();
    tokio::task::yield_now().await;
    assert_eq!(h.row(&d), acked);
    assert!(h.calls().is_empty());
}

#[tokio::test]
async fn pause_during_idle_probe_prevents_the_pending_claim() {
    let h = Hub::new();
    let d = h.enqueue("main", "hold").await;
    h.runtime.block_probe.store(true, Ordering::SeqCst);
    let st = h.state.clone();
    let tick = tokio::spawn(async move { run_queue_tick(&st).await.unwrap() });
    timeout(LIMIT, h.runtime.entered.notified()).await.unwrap();
    h.state.store.set_paused(true).unwrap();
    h.runtime.resume.notify_one();
    timeout(LIMIT, tick).await.unwrap().unwrap();
    h.tick().await;
    assert_eq!(h.row(&d).status, DeliveryStatus::WaitingIdle);
    assert_eq!(h.row(&d).attempts, 0);
    assert!(h.calls().is_empty());
    h.state.store.set_paused(false).unwrap();
    h.tick().await;
    h.until(&d, DeliveryStatus::Delivered).await;
    assert_eq!(h.calls().len(), 1);
}

#[tokio::test]
async fn timeout_uses_exponential_backoff_and_stops_at_attempt_limit() {
    let h = Hub::new();
    h.runtime.failures.store(4, Ordering::SeqCst);
    let d = h.enqueue("main", "retry").await;
    for attempt in 1..=2 {
        let start = now_unix_ms();
        h.tick().await;
        let retry = h.until(&d, DeliveryStatus::Queued).await;
        assert_eq!(retry.attempts, attempt);
        assert!(retry.last_error.unwrap().contains("timeout"));
        let next = retry.next_retry_at.unwrap();
        assert!(next >= start + (120 << (attempt - 1)));
        assert!(run_queue_tick(&h.state).await.unwrap().is_some());
        assert_eq!(h.calls().len(), attempt as usize);
        reach(next).await;
    }
    h.tick().await;
    let failed = h.until(&d, DeliveryStatus::Failed).await;
    assert_eq!(failed.attempts, 3);
    assert!(failed.last_error.as_deref().unwrap().contains("timeout"));
    assert!(failed.next_retry_at.is_none_or(|ts| ts <= now_unix_ms()));
    assert!(h.state.store.list_pending_deliveries().unwrap().is_empty());
    h.tick().await;
    assert_eq!(h.row(&d), failed);
    assert_eq!(h.calls().len(), 3);
}

#[tokio::test]
async fn successful_retry_is_terminal_even_after_repeated_ack_and_manual_retry() {
    let h = Hub::new();
    h.runtime.failures.store(1, Ordering::SeqCst);
    let d = h.enqueue("main", "retry once").await;
    h.tick().await;
    reach(
        h.until(&d, DeliveryStatus::Queued)
            .await
            .next_retry_at
            .unwrap(),
    )
    .await;
    h.tick().await;
    let done = h.until(&d, DeliveryStatus::Delivered).await;
    assert_eq!(done.attempts, 2);
    assert!(done.last_error.is_none());
    assert!(done.next_retry_at.is_none_or(|ts| ts <= now_unix_ms()));
    assert!(h.state.store.list_pending_deliveries().unwrap().is_empty());
    for _ in 0..2 {
        ack_consumed_room_deliveries(
            &h.state,
            "beta",
            Some("main"),
            ROOM,
            std::slice::from_ref(&d.message_id),
        )
        .await;
    }
    let url = format!("{}/api/v1/deliveries/{}/retry", h.http().await, d.id);
    let response = reqwest::Client::new().post(url).send().await.unwrap();
    assert!(response.status().is_client_error() || response.status().is_success());
    if response.status().is_success() {
        assert_eq!(response.json::<DeliveryRecord>().await.unwrap(), done);
    }
    assert_eq!(h.row(&d), done);
    h.tick().await;
    assert_eq!(h.calls().len(), 2);
}

#[tokio::test]
async fn boot_recovery_handles_interrupted_dispatch_once_and_preserves_delivered() {
    let h = Hub::new();
    let done = h.enqueue("side", "completed").await;
    h.tick().await;
    let done = h.until(&done, DeliveryStatus::Delivered).await;
    let d = h.enqueue("main", "interrupted").await;
    let reserved = DeliveryRecord {
        status: DeliveryStatus::Dispatched,
        wait_reason: Some(AWAITING_DISPATCH_START.into()),
        ..d.clone()
    };
    h.state
        .store
        .update_delivery_if_current(&d, &reserved, true)
        .unwrap()
        .unwrap();
    // Legacy Dispatched without a reservation marker can already have
    // executed. Boot may only requeue the provably unstarted item above.
    let legacy = h.enqueue("main", "outcome unknown").await;
    h.state
        .store
        .update_delivery(
            &legacy.id,
            DeliveryStatus::Dispatched,
            None,
            Some(1),
            None,
            None,
            None,
        )
        .unwrap()
        .unwrap();
    let recovered = h.state.store.recover_deliveries_on_boot().unwrap();
    assert_eq!(recovered.len(), 1);
    assert_eq!(recovered[0].id, d.id);
    assert_eq!(recovered[0].status, DeliveryStatus::Queued);
    assert_eq!(recovered[0].attempts, 0);
    let uncertain = h.row(&legacy);
    assert_eq!(uncertain.status, DeliveryStatus::Dispatched);
    assert_eq!(uncertain.attempts, 1);
    assert_eq!(
        uncertain.wait_reason.as_deref(),
        Some(DISPATCH_RESULT_UNKNOWN)
    );
    h.state.store.recover_deliveries_on_boot().unwrap();
    assert_eq!(h.row(&d).attempts, recovered[0].attempts);
    assert_eq!(h.state.store.list_pending_deliveries().unwrap().len(), 1);
    h.tick().await;
    assert_eq!(h.until(&d, DeliveryStatus::Delivered).await.attempts, 1);
    assert_eq!(h.calls().len(), 2);
    assert_eq!(ids(&h.calls()[1].messages), [d.message_id]);
    assert_eq!(h.row(&done), done);
    assert_eq!(h.row(&legacy), uncertain);
}

#[tokio::test]
async fn autonomous_chain_stops_after_limit_and_human_restarts_at_zero() {
    let h = Hub::new();
    let start = h.enqueue("main", "start").await;
    let mut parent = start.message_id;
    assert_eq!(h.message(&parent).hop_count, 0);
    for (hop, from, to) in [
        (1, "beta", "alpha"),
        (2, "alpha", "beta"),
        (3, "beta", "alpha"),
        (4, "alpha", "beta"),
    ] {
        let mut req = request(
            from,
            vec![route(to, SessionStrategy::Auto)],
            &format!("round {hop}"),
        );
        req.reply_to = Some(parent.clone());
        let res = validate_and_enqueue(&h.state, req).await;
        if hop == 4 {
            assert!(matches!(
                res,
                Err(FlockError::HopLimitExceeded {
                    hops: 4,
                    max_hops: 3
                })
            ));
            assert_eq!(h.state.store.list_room_messages(ROOM, 20).unwrap().len(), 4);
        } else {
            parent = res.unwrap().message_id;
            assert_eq!(h.message(&parent).hop_count, hop);
        }
    }
    let mut req = request("human", vec![existing("beta", "main")], "start over");
    req.reply_to = Some(parent);
    let reset = h.send(req).await;
    assert_eq!(h.message(&reset.message_id).hop_count, 0);
    let reply = h
        .send(request("beta", vec![existing("alpha", "other")], "fresh"))
        .await;
    assert_eq!(h.message(&reply.message_id).hop_count, 1);
}

#[tokio::test]
async fn missing_parent_is_rejected_before_creating_a_room() {
    let h = Hub::new();
    let mut req = request("alpha", vec![existing("beta", "main")], "lost parent");
    req.room_id = Some("uncreated".into());
    req.reply_to = Some("absent".into());
    let res = validate_and_enqueue(&h.state, req).await;
    assert!(matches!(res,Err(FlockError::InvalidRequest(ref why)) if why.contains("reply_to")));
    assert!(h.state.store.get_room("uncreated").unwrap().is_none());
    assert!(h.state.store.list_pending_deliveries().unwrap().is_empty());
}

#[tokio::test]
async fn foreign_parent_cannot_supply_hops_or_target_session_even_for_human() {
    let h = Hub::new();
    let mut req = request("beta", vec![existing("alpha", "other")], "elsewhere");
    req.room_id = Some("separate".into());
    req.from_session = Some("foreign-session".into());
    let foreign = h.send(req).await;
    for from in ["alpha", "human"] {
        let mut req = request(from, vec![route("beta", SessionStrategy::Auto)], "here");
        req.reply_to = Some(foreign.message_id.clone());
        let res = validate_and_enqueue(&h.state, req).await;
        assert!(matches!(res,Err(FlockError::InvalidRequest(ref why)) if why.contains("reply_to")));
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
async fn self_only_alias_and_whitespace_do_not_bypass_echo_guard() {
    let h = Hub::new();
    for target in [
        route("alpha", SessionStrategy::Auto),
        existing("alpha-alias", "origin"),
        existing("alpha", " origin "),
    ] {
        let mut req = request("alpha-alias", vec![target], "do not echo");
        req.from_session = Some("origin".into());
        assert!(matches!(
            validate_and_enqueue(&h.state, req).await,
            Err(FlockError::EchoGuard(_))
        ));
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
async fn fanout_skips_only_self_and_coalesces_alias_duplicates() {
    let h = Hub::new();
    let mut req = request(
        "alpha-alias",
        vec![
            route("alpha", SessionStrategy::Auto),
            existing("beta", "main"),
            existing("alpha-alias", "origin"),
            existing("beta-alias", "main"),
            existing("alpha", "other"),
            new_session("alpha"),
        ],
        "fanout",
    );
    req.from_session = Some("origin".into());
    let sent = h.send(req).await;
    assert_eq!(sent.deliveries.len(), 3);
    assert_eq!(sent.deliveries[0].target_peer, "beta");
    assert_eq!(sent.deliveries[1].target_session.as_deref(), Some("other"));
    assert!(matches!(
        sent.deliveries[2].session_strategy,
        SessionStrategy::New { .. }
    ));
    h.tick().await;
    for d in &sent.deliveries {
        h.until(d, DeliveryStatus::Delivered).await;
    }
    assert_eq!(h.calls().len(), 3);
    assert!(
        h.calls()
            .iter()
            .all(|r| ids(&r.messages) == [sent.message_id.as_str()])
    );
}

#[tokio::test]
async fn duplicate_routes_via_alias_are_one_delivery() {
    let h = Hub::new();
    let sent = h
        .send(request(
            "human",
            vec![existing("beta", "main"), existing("beta-alias", "main")],
            "same address",
        ))
        .await;
    assert_eq!(sent.deliveries.len(), 1);
    h.tick().await;
    h.until(&sent.deliveries[0], DeliveryStatus::Delivered)
        .await;
    assert_eq!(ids(&h.calls()[0].messages), [sent.message_id]);
}

#[tokio::test]
async fn bad_cursors_return_one_error_without_replaying_or_acking_history() {
    let h = Hub::new();
    let mut req = request("human", vec![existing("alpha", "other")], "foreign");
    req.room_id = Some("separate".into());
    let foreign = h.send(req).await;
    let d = h.enqueue("main", "local").await;
    for cursor in ["absent", &foreign.message_id] {
        let result = h.wait("beta", "main", cursor).await;
        assert!(
            matches!(result,Err(FlockError::InvalidRequest(ref why)) if why.contains("after_message_id"))
        );
        assert_eq!(h.row(&d), d);
        assert!(!h.state.hub_inbox().has_room_waiter(ROOM));
    }
}

#[tokio::test]
async fn cursor_is_exclusive_even_when_more_than_two_hundred_rows_share_a_timestamp() {
    let h = Hub::new();
    let time = now_unix_ms();
    for i in 0..205 {
        h.seed(&format!("m-{i:03}"), time);
    }
    let history = h.state.store.list_room_messages(ROOM, 300).unwrap();
    assert_eq!(history.len(), 205);
    let mut seen = vec![];
    let mut cursor = history[0].id.clone();
    while seen.len() < 204 {
        let page = h.wait("beta", "main", &cursor).await.unwrap();
        assert!(!page.is_empty());
        assert!(page.iter().all(|m| m.created_at == time && m.id != cursor));
        cursor = page.last().unwrap().id.clone();
        seen.extend(page);
    }
    assert_eq!(seen, history[1..]);
}

#[tokio::test]
async fn parallel_waits_observe_the_same_order_without_leaking_registrations() {
    let h = Hub::new();
    h.seed("anchor", now_unix_ms() - 100);
    let inbox = h.state.hub_inbox();
    let wait = || {
        inbox.wait_room_messages(
            &h.state.store,
            ROOM,
            Some("beta"),
            Some("main"),
            Some("anchor"),
            3,
        )
    };
    let send = async {
        assert!(inbox.has_room_peer_waiter(ROOM, "beta", Some("main")));
        let time = now_unix_ms();
        h.seed("first", time);
        h.seed("second", time + 1);
        inbox.notify_room(ROOM).await;
    };
    let (a, b, c, ()) = timeout(LIMIT, async {
        tokio::join!(biased;wait(),wait(),wait(),send)
    })
    .await
    .unwrap();
    for result in [a, b, c] {
        let res = result.unwrap();
        assert!(!res.timed_out);
        assert_eq!(ids(&res.messages), ["first", "second"]);
    }
    assert!(!inbox.has_room_waiter(ROOM));
    assert!(!inbox.has_room_peer_waiter(ROOM, "beta", None));
}

#[tokio::test]
async fn room_consumption_drains_pull_copy_without_replaying_it() {
    let h = Hub::new();
    h.seed("anchor", now_unix_ms() - 100);
    let sent = h
        .send(request("human", vec![existing("reader", "read")], "pull"))
        .await;
    assert_eq!(sent.deliveries[0].status, DeliveryStatus::Queued);
    let messages = h.wait("reader", "read", "anchor").await.unwrap();
    assert_eq!(ids(&messages), [sent.message_id]);
    let pull = h.state.hub_inbox().wait_peer_inbox("reader", 1).await;
    assert!(pull.timed_out && pull.messages.is_empty());
}

async fn mcp_wait(base: &str, args: Value) -> Value {
    let url = format!("{base}/mcp?peer=beta");
    let client = reqwest::Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(8))
        .build()
        .unwrap();
    let post = || {
        client
            .post(&url)
            .header("Accept", "application/json, text/event-stream")
    };
    let init=post().json(&json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{
        "protocolVersion":"2025-03-26","capabilities":{},"clientInfo":{"name":"room-tests","version":"1"}
    }})).send().await.unwrap().error_for_status().unwrap();
    let session = init.headers().get("mcp-session-id").unwrap().clone();
    init.bytes().await.unwrap();
    post()
        .header("Mcp-Session-Id", session.clone())
        .json(&json!({"jsonrpc":"2.0","method":"notifications/initialized"}))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();
    let body = post()
        .header("Mcp-Session-Id", session)
        .json(&json!({"jsonrpc":"2.0","id":2,"method":"tools/call",
            "params":{"name":"flock_wait_inbox","arguments":args}}))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .text()
        .await
        .unwrap();
    wait_result(&body)
}

fn wait_result(body: &str) -> Value {
    let rpc: Value = serde_json::from_str(body).unwrap_or_else(|_| {
        body.lines()
            .filter_map(|line| line.strip_prefix("data:"))
            .filter_map(|s| serde_json::from_str::<Value>(s.trim()).ok())
            .find(|response| response["id"] == 2)
            .expect("missing MCP wait response")
    });
    assert_eq!(rpc["id"], 2);
    assert!(
        rpc.get("error").is_none(),
        "MCP wait failed: {}",
        rpc["error"]
    );
    assert_ne!(rpc["result"]["isError"], true, "{rpc}");
    serde_json::from_str(rpc["result"]["content"][0]["text"].as_str().unwrap()).unwrap()
}

#[tokio::test]
async fn mcp_timeout_reports_busy_and_pending_without_mutating_store() {
    let h = Hub::new();
    let base = h.http().await;
    let session = SessionRef {
        peer_id: "alpha".into(),
        session_id: "work".into(),
        run_state: RunState::Busy,
        updated_at: now_unix_secs(),
        title: None,
        workspace_path: None,
        summary: None,
        stalled: false,
        busy_since: None,
    };
    h.state.store.upsert_session(&session).unwrap();
    let sent = h
        .send(request("beta", vec![existing("alpha", "work")], "ask"))
        .await;
    let before = h.state.store.get_session("alpha", "work").unwrap();
    let rows = h.state.store.list_deliveries(None, 20).unwrap();
    let messages = h.state.store.list_room_messages(ROOM, 20).unwrap();
    let result = mcp_wait(
        &base,
        json!({"room_id":ROOM,"after_message_id":sent.message_id,"timeout_secs":1}),
    )
    .await;
    assert_eq!(result["timed_out"], true);
    assert_eq!(result["messages"], json!([]));
    let snap = &result["status_snapshot"];
    assert_eq!(snap["room_peers"][0]["run_state"], "busy");
    assert_eq!(
        snap["unresolved_deliveries"][0]["id"],
        sent.deliveries[0].id
    );
    assert!(snap["hint"].as_str().unwrap().contains("flock_wait_inbox"));
    assert_eq!(h.state.store.get_session("alpha", "work").unwrap(), before);
    assert_eq!(h.state.store.list_deliveries(None, 20).unwrap(), rows);
    assert_eq!(
        h.state.store.list_room_messages(ROOM, 20).unwrap(),
        messages
    );
    assert_eq!(h.state.active_waiters.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn mcp_alias_consumes_only_matching_session_and_leaves_new_session_queued() {
    let h = Hub::new();
    h.seed("anchor", now_unix_ms() - 100);
    let own = h
        .send(request("beta", vec![existing("alpha", "work")], "own"))
        .await;
    let other = h.enqueue("side", "other session").await;
    let new = h
        .send(request("human", vec![new_session("beta")], "fresh session"))
        .await;
    let receipt = h.enqueue("main", "for main").await;
    let result=mcp_wait(&h.http().await,json!({"room_id":ROOM,"peer_id":"beta-alias","session_id":"main","after_message_id":"anchor","timeout_secs":1})).await;
    assert_eq!(result["timed_out"], false);
    assert_eq!(result["peer_id"], "beta");
    assert_eq!(result["messages"][0]["message_id"], receipt.message_id);
    assert_eq!(result["messages"].as_array().unwrap().len(), 1);
    assert_eq!(h.row(&receipt).status, DeliveryStatus::Delivered);
    assert_eq!(h.row(&other), other);
    assert_eq!(h.row(&new.deliveries[0]), new.deliveries[0]);
    assert_eq!(h.row(&own.deliveries[0]), own.deliveries[0]);
}

#[tokio::test]
async fn same_peer_explicit_other_session_can_receive_without_self_replay() {
    let h = Hub::new();
    h.seed("anchor", now_unix_ms() - 100);
    let mut req = request("beta", vec![existing("beta-alias", "side")], "handover");
    req.from_session = Some("main".into());
    let sent = h.send(req).await;
    let url = format!(
        "{}/api/v1/rooms/{ROOM}/wait?after_message_id=anchor&exclude_peer=beta-alias&session_id=side&timeout_secs=1",
        h.http().await
    );
    let result: Value = reqwest::get(url)
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(result["timed_out"], false);
    assert_eq!(result["messages"][0]["message_id"], sent.message_id);
    assert_eq!(h.row(&sent.deliveries[0]).status, DeliveryStatus::Delivered);
    assert!(h.wait("beta", "main", "anchor").await.unwrap().is_empty());
}

#[tokio::test]
async fn waiter_on_wrong_session_does_not_absorb_auto_with_room_affinity() {
    let h = Hub::new();
    let previous = h.enqueue("main", "pinned").await;
    h.tick().await;
    h.until(&previous, DeliveryStatus::Delivered).await;
    let inbox = h.state.hub_inbox();
    let wait = inbox.wait_room_messages(
        &h.state.store,
        ROOM,
        Some("beta"),
        Some("side"),
        Some(&previous.message_id),
        1,
    );
    let send = async {
        assert!(inbox.has_room_peer_waiter(ROOM, "beta", Some("side")));
        h.send(request(
            "human",
            vec![route("beta", SessionStrategy::Auto)],
            "pinned reply",
        ))
        .await
    };
    let (result, sent) = tokio::join!(biased;wait,send);
    let d = &sent.deliveries[0];
    assert_eq!(d.target_session.as_deref(), Some("main"));
    assert_eq!(d.status, DeliveryStatus::Queued);
    assert!(result.unwrap().timed_out);
}

#[tokio::test]
async fn late_failure_cannot_requeue_a_message_consumed_during_dispatch() {
    let h = Hub::new();
    h.seed("anchor", now_unix_ms() - 100);
    h.runtime.failures.store(1, Ordering::SeqCst);
    h.runtime.block_dispatch.store(true, Ordering::SeqCst);
    let d = h.enqueue("main", "take over").await;
    h.tick().await;
    timeout(LIMIT, h.runtime.entered.notified()).await.unwrap();
    assert_eq!(h.row(&d).status, DeliveryStatus::Dispatched);
    let messages = h.wait("beta", "main", "anchor").await.unwrap();
    assert_eq!(ids(&messages), [d.message_id.as_str()]);
    ack_consumed_room_deliveries(
        &h.state,
        "beta",
        Some("main"),
        ROOM,
        std::slice::from_ref(&d.message_id),
    )
    .await;
    let acked = h.row(&d);
    h.runtime.resume.notify_one();
    timeout(LIMIT, async {
        while h.runtime.failures.load(Ordering::SeqCst) > 0 {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    assert_eq!(acked.status, DeliveryStatus::Delivered);
    assert_eq!(h.row(&d), acked);
    assert!(h.state.store.list_pending_deliveries().unwrap().is_empty());
    h.tick().await;
    assert_eq!(h.calls().len(), 1);
}

#[tokio::test]
async fn partial_mcp_ack_survives_late_success_and_retries_only_unread_messages_on_failure() {
    for fail in [false, true] {
        let h = Hub::new();
        let mut peer = h.state.store.get_peer("beta").unwrap().unwrap();
        peer.permissions.retry_backoff_ms = 0;
        h.state.store.upsert_peer(&peer).unwrap();
        // The two unread requests each fail independently on their first
        // attempt. The third is consumed by MCP before its runtime starts.
        h.runtime
            .failures
            .store(2 * usize::from(fail), Ordering::SeqCst);
        h.runtime.block_dispatch.store(true, Ordering::SeqCst);
        let a = h.enqueue("main", "first").await;
        let b = h.enqueue("main", "second").await;
        let c = h.enqueue("main", "third").await;
        h.tick().await;
        timeout(LIMIT, h.runtime.entered.notified()).await.unwrap();
        assert_eq!(h.calls().len(), 1);
        assert_eq!(ids(&h.calls()[0].messages), [&a.message_id]);
        for d in [&a, &b, &c] {
            assert_eq!(h.row(d).status, DeliveryStatus::Dispatched);
        }
        assert_eq!(h.row(&a).attempts, 1);
        for d in [&b, &c] {
            assert_eq!(h.row(d).attempts, 0);
            assert_eq!(
                h.row(d).wait_reason.as_deref(),
                Some(AWAITING_DISPATCH_START)
            );
        }

        let result = mcp_wait(
            &h.http().await,
            json!({
                "room_id":ROOM,"session_id":"main","after_message_id":b.message_id,"timeout_secs":1
            }),
        )
        .await;
        assert_eq!(result["messages"].as_array().unwrap().len(), 1);
        assert_eq!(result["messages"][0]["message_id"], c.message_id);
        let acked = h.row(&c);
        assert_eq!(acked.status, DeliveryStatus::Delivered);
        assert_eq!(acked.attempts, 0);
        assert!(acked.delivered_at.is_some());
        for d in [&a, &b] {
            assert_eq!(h.row(d).status, DeliveryStatus::Dispatched);
        }
        let mut events = h.state.ui_tx.subscribe();
        h.runtime.resume.notify_one();
        if fail {
            for d in [&a, &b] {
                let retry = h.until(d, DeliveryStatus::Queued).await;
                assert_eq!(retry.attempts, 1);
                assert!(retry.last_error.unwrap().contains("timeout"));
            }
            h.tick().await;
        }
        for d in [&a, &b] {
            let done = h.until(d, DeliveryStatus::Delivered).await;
            assert_eq!(done.attempts, if fail { 2 } else { 1 });
            assert!(done.last_error.is_none());
        }
        assert_eq!(h.row(&c), acked);
        while let Ok(event) = events.try_recv() {
            if let flock_core::WsUiEvent::DeliveryUpdated(row) = event {
                assert_ne!(row.id, c.id, "late adapter result rewrote the ACK");
            }
        }
        let calls = h.calls();
        assert_eq!(calls.len(), if fail { 4 } else { 2 });
        for pair in calls.chunks_exact(2) {
            assert_eq!(ids(&pair[0].messages), [&a.message_id]);
            assert_eq!(ids(&pair[1].messages), [&b.message_id]);
        }
        assert!(h.state.store.list_pending_deliveries().unwrap().is_empty());
    }
}

#[tokio::test]
async fn manual_cancel_and_retry_preserve_ack_during_backoff() {
    let h = Hub::new();
    let base = h.http().await;
    let client = reqwest::Client::new();
    let mut peer = h.state.store.get_peer("beta").unwrap().unwrap();
    peer.permissions.retry_backoff_ms = 60_000;
    h.state.store.upsert_peer(&peer).unwrap();
    h.runtime.failures.store(1, Ordering::SeqCst);
    let d = h.enqueue("main", "ack before retry").await;
    h.tick().await;
    let scheduled = h.until(&d, DeliveryStatus::Queued).await;
    assert!(scheduled.next_retry_at.unwrap() > now_unix_ms());
    ack_consumed_room_deliveries(
        &h.state,
        "beta",
        Some("main"),
        ROOM,
        std::slice::from_ref(&d.message_id),
    )
    .await;
    let done = h.row(&d);
    assert_eq!(done.status, DeliveryStatus::Delivered);
    assert!(done.last_error.is_none());
    for action in ["cancel", "retry", "cancel", "retry"] {
        let response = client
            .post(format!("{base}/api/v1/deliveries/{}/{action}", d.id))
            .send()
            .await
            .unwrap();
        assert_eq!(h.row(&d), done);
        if response.status().is_success() {
            assert_eq!(response.json::<DeliveryRecord>().await.unwrap(), done);
        } else {
            assert!(response.status().is_client_error());
        }
        assert!(run_queue_tick(&h.state).await.unwrap().is_none());
    }
    assert_eq!(h.calls().len(), 1);

    // Exercise both live routes too, so a missing endpoint cannot masquerade as protection.
    let pending = h.enqueue("side", "cancel me").await;
    let cancelled: DeliveryRecord = client
        .post(format!("{base}/api/v1/deliveries/{}/cancel", pending.id))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(cancelled.status, DeliveryStatus::Cancelled);
    let failed = h.enqueue("main", "manual retry").await;
    h.state
        .store
        .update_delivery(
            &failed.id,
            DeliveryStatus::Failed,
            None,
            Some(3),
            Some(Some("dispatch timeout")),
            None,
            None,
        )
        .unwrap();
    let retried: DeliveryRecord = client
        .post(format!("{base}/api/v1/deliveries/{}/retry", failed.id))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(retried.status, DeliveryStatus::Queued);
    assert!(retried.next_retry_at.is_none() && retried.last_error.is_none());
    assert_eq!(h.row(&d), done);
}

fn expire_debounce(h: &Hub, d: &DeliveryRecord) {
    let row = h.row(d);
    assert_eq!(row.status, DeliveryStatus::Debouncing);
    h.state
        .store
        .update_delivery(
            &d.id,
            DeliveryStatus::Debouncing,
            None,
            None,
            None,
            Some(Some(now_unix_ms() - 1)),
            None,
        )
        .unwrap()
        .unwrap();
}

#[tokio::test]
async fn busy_room_cannot_extend_another_rooms_debounce_on_the_same_session() {
    let h = Hub::new();
    let mut peer = h.state.store.get_peer("beta").unwrap().unwrap();
    peer.permissions.debounce_ms = 60_000;
    h.state.store.upsert_peer(&peer).unwrap();
    let mut noisy = vec![h.enqueue("main", "noisy first").await];
    let mut quiet = Vec::new();
    for text in ["quiet first", "quiet second"] {
        let mut req = request("human", vec![existing("beta", "main")], text);
        req.room_id = Some("quiet".into());
        quiet.push(h.send(req).await.deliveries.remove(0));
    }
    h.tick().await;
    for text in ["more", "still more"] {
        noisy.push(h.enqueue("main", text).await);
        h.tick().await;
    }
    assert!(h.calls().is_empty());
    for d in &quiet {
        expire_debounce(&h, d);
    }
    noisy.push(h.enqueue("main", "one more").await);
    assert!(run_queue_tick(&h.state).await.unwrap().is_some());
    for d in &quiet {
        assert!(matches!(
            h.row(d).status,
            DeliveryStatus::Dispatched | DeliveryStatus::Delivered
        ));
        h.until(d, DeliveryStatus::Delivered).await;
    }
    for d in &noisy {
        expire_debounce(&h, d);
    }
    h.tick().await;
    h.until(noisy.last().unwrap(), DeliveryStatus::Delivered)
        .await;
    let calls = h.calls();
    assert_eq!(calls.len(), quiet.len() + noisy.len());
    for (call, expected) in calls.iter().zip(quiet.iter().chain(&noisy)) {
        assert_eq!(call.room_id, expected.room_id);
        assert_eq!(call.session_key, "main");
        assert_eq!(ids(&call.messages), [expected.message_id.as_str()]);
        assert_eq!(call.messages[0].room_id, expected.room_id);
        assert_eq!(h.row(expected).attempts, 1);
    }
}

#[tokio::test]
async fn over_limit_history_fails_closed_and_a_recent_cursor_still_advances() {
    let h = Hub::new();
    let start = now_unix_ms() - 10_000;
    for i in 0..=3200 {
        h.seed(&format!("history-{i}"), start + i);
    }
    let result = h.wait("beta", "main", "history-0").await;
    assert!(
        matches!(result,Err(FlockError::InvalidRequest(ref reason)) if reason.contains("after_message_id") && reason.contains("limit"))
    );
    assert!(!h.state.hub_inbox().has_room_waiter(ROOM));
    let page = h.wait("beta", "main", "history-1").await.unwrap();
    assert_eq!(page.len(), 200);
    assert_eq!(page.first().unwrap().id, "history-2");
    assert_eq!(page.last().unwrap().id, "history-201");
    let tail = h.wait("beta", "main", "history-3199").await.unwrap();
    assert_eq!(ids(&tail), ["history-3200"]);
}

#[tokio::test]
async fn http_room_wait_blocks_sleep_until_completion_or_cancellation() {
    use axum::extract::{Path, Query, State};
    use flock_hub::routes::{RoomWaitQuery, wait_room_messages};

    let h = Hub::new();
    h.seed("anchor", now_unix_ms() - 100);
    let wait = |cursor: &str| {
        wait_room_messages(
            Path(ROOM.to_owned()),
            Query(RoomWaitQuery {
                after_message_id: Some(cursor.to_owned()),
                exclude_peer: Some("beta".into()),
                session_id: Some("main".into()),
                timeout_secs: Some(30),
            }),
            State(h.state.clone()),
        )
    };
    let mut pending = Box::pin(wait("anchor"));
    assert!(futures_util::poll!(&mut pending).is_pending());
    assert!(h.state.hub_inbox().has_room_waiter(ROOM));
    assert_eq!(h.state.active_waiters.load(Ordering::Acquire), 1);
    assert!(
        h.state
            .collect_sleep_blockers()
            .iter()
            .any(|b| b == "active_waiters")
    );
    drop(pending);
    assert!(!h.state.hub_inbox().has_room_waiter(ROOM));
    assert_eq!(h.state.active_waiters.load(Ordering::Acquire), 0);

    let d = h.enqueue("main", "ready").await;
    assert!(wait("unknown").await.is_err());
    assert_eq!(h.state.active_waiters.load(Ordering::Acquire), 0);
    assert_eq!(h.row(&d), d);
    let result = wait("anchor")
        .await
        .unwrap_or_else(|_| panic!("room wait should return the message after anchor"))
        .0;
    assert_eq!(result["messages"][0]["message_id"], d.message_id);
    assert_eq!(h.row(&d).status, DeliveryStatus::Delivered);
    assert_eq!(h.state.active_waiters.load(Ordering::Acquire), 0);
}

#[test]
fn mcp_wait_ignores_notifications_and_unrelated_responses() {
    let body = "data: {\"method\":\"notifications/progress\"}\n\ndata: {\"id\":1,\"result\":{}}\n\ndata: {\"id\":2,\"result\":{\"content\":[{\"text\":\"{}\"}]}}\n\n";
    assert_eq!(wait_result(body), json!({}));
}
