//! Local routing and recovery probes. Only the external runtime is simulated.
use axum::extract::{Path, Query, State};
use flock_core::{
    AdapterCapabilities, AdapterDispatchOutcome, AdapterDispatchRequest, AdapterRoutingContext,
    DeliveryRecord, DeliveryStatus, DispatchPreference, HarnessKind, HarnessRuntimeAdapter,
    PeerEndpoint, PeerPermissions, PeerProfile, Result, SendMessageRequest, SessionFilter,
    SessionRef, SessionStrategy, TargetRoute,
};
use flock_hub::{
    HubState,
    auth::AuthRole,
    mcp::{FlockMcpServer, RoomHistoryParams, WaitInboxParams, build_mcp_session_manager},
    queue::{run_queue_tick, validate_and_enqueue},
    routes::{self, RoomWaitQuery},
};
use flock_store::FlockStore;
use futures_util::poll;
use rmcp::{
    RoleServer, handler::server::wrapper::Parameters, model::CallToolResult,
    service::RequestContext, transport::streamable_http_server::session::SessionManager,
};
use serde_json::{Value, json};
use std::{
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering::SeqCst},
    },
    time::Duration,
};
use tokio::{sync::Notify, time::timeout};

const ROOM: &str = "planning";
const PEER: &str = "worker";
const READER: &str = "reader";
const LIMIT: Duration = Duration::from_secs(5);

#[derive(Default)]
struct Gate {
    armed: AtomicBool,
    entered: Notify,
    release: Notify,
}

impl Gate {
    fn arm(&self) {
        self.armed.store(true, SeqCst);
    }

    async fn stop_once(&self) {
        if self.armed.swap(false, SeqCst) {
            self.entered.notify_one();
            timeout(LIMIT, self.release.notified())
                .await
                .expect("gate left closed");
        }
    }

    async fn reached(&self) {
        timeout(LIMIT, self.entered.notified())
            .await
            .expect("gate not reached");
    }
}

#[derive(Default)]
struct Runtime {
    busy: AtomicBool,
    probe: Gate,
    receipt: Gate,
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
        peer.id != READER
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
    async fn can_resume_session(&self, _: &PeerProfile, _: &str) -> bool {
        true
    }
    async fn is_session_idle(&self, peer: &PeerProfile, _: &str) -> Result<bool> {
        self.probe.stop_once().await;
        Ok(peer.id != READER && !self.busy.load(SeqCst))
    }
    async fn dispatch(&self, req: AdapterDispatchRequest) -> Result<AdapterDispatchOutcome> {
        let new = req.is_new_session;
        let actual = if new {
            "fresh".to_owned()
        } else {
            req.session_key.clone()
        };
        self.calls.lock().unwrap().push(req);
        self.receipt.stop_once().await;
        Ok(AdapterDispatchOutcome {
            actual_session_id: actual,
            delivered: true,
            channel: "app".into(),
            defer_reason: None,
            direct_reply: new.then(|| "workspace ready".into()),
            token_usage: None,
        })
    }
}

fn existing(sid: &str) -> SessionStrategy {
    SessionStrategy::Existing {
        session_id: sid.into(),
        fallback_to_new: false,
    }
}

struct Hub {
    state: Arc<HubState>,
    runtime: Arc<Runtime>,
}

impl Hub {
    fn attach(store: FlockStore) -> Self {
        let mut state = HubState::new(store);
        let runtime = Arc::new(Runtime::default());
        Arc::get_mut(&mut state)
            .unwrap()
            .runtime_adapters
            .insert(runtime.kind(), runtime.clone());
        Self { state, runtime }
    }

    fn seed(store: FlockStore) -> Self {
        for id in [PEER, READER] {
            store
                .upsert_peer(&PeerProfile {
                    id: id.into(),
                    display_name: id.into(),
                    aliases: vec![],
                    harness_kind: HarnessKind::DshDesktop,
                    capabilities: vec![],
                    description: String::new(),
                    endpoint: PeerEndpoint::Local,
                    permissions: PeerPermissions {
                        debounce_ms: 0,
                        max_retries: 0,
                        max_autonomous_hops: 4,
                        dispatch_preference: if id == READER {
                            DispatchPreference::AppFirst
                        } else {
                            DispatchPreference::CliOnly
                        },
                        ..Default::default()
                    },
                })
                .unwrap();
        }
        store.ensure_room(Some(ROOM), None).unwrap();
        store
            .set_room_members(ROOM, &[PEER.into(), READER.into()])
            .unwrap();
        Self::attach(store)
    }

    fn new() -> Self {
        Self::seed(FlockStore::open_in_memory().unwrap())
    }

    async fn enqueue(
        &self,
        room: &str,
        peer: &str,
        strategy: SessionStrategy,
        text: &str,
    ) -> DeliveryRecord {
        let sent = validate_and_enqueue(
            &self.state,
            SendMessageRequest {
                room_id: Some(room.into()),
                room_title: None,
                from_peer: Some("human".into()),
                from_session: None,
                content: text.into(),
                reply_to: None,
                attachments: None,
                targets: vec![TargetRoute {
                    peer_id: peer.into(),
                    session_strategy: strategy,
                    model: None,
                }],
            },
        )
        .await
        .unwrap();
        assert_eq!(sent.deliveries.len(), 1);
        sent.deliveries.into_iter().next().unwrap()
    }

    async fn work(&self, text: &str) -> DeliveryRecord {
        self.enqueue(ROOM, PEER, existing("S2"), text).await
    }

    fn row(&self, d: &DeliveryRecord) -> DeliveryRecord {
        self.state.store.get_delivery(&d.id).unwrap().unwrap()
    }

    fn starts(&self, d: &DeliveryRecord) -> usize {
        self.runtime
            .calls
            .lock()
            .unwrap()
            .iter()
            .flat_map(|call| &call.messages)
            .filter(|m| m.id == d.message_id)
            .count()
    }

    async fn tick(&self) {
        timeout(LIMIT, run_queue_tick(&self.state))
            .await
            .expect("queue tick stalled")
            .unwrap();
    }

    // This fixture has one owner and no background worker. Wait for the spawned
    // dispatch and message mirrors to drop their references before checking zeroes.
    async fn drain_tasks(&self) {
        timeout(LIMIT, async {
            while Arc::strong_count(&self.state) != 1 {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("hub task still running");
    }

    async fn pause(&self, paused: bool) {
        let state = State(self.state.clone());
        let response = if paused {
            routes::control_pause(state).await
        } else {
            routes::control_resume(state).await
        }
        .map_err(|e| e.0)
        .unwrap()
        .0;
        assert_eq!(response["paused"], paused);
        assert_eq!(self.state.store.is_paused().unwrap(), paused);
    }

    async fn cancel(&self, d: &DeliveryRecord) -> DeliveryStatus {
        let row = routes::cancel_delivery(Path(d.id.clone()), State(self.state.clone()))
            .await
            .map_err(|e| e.0)
            .unwrap()
            .0;
        assert_eq!(row.status, self.row(d).status);
        row.status
    }
}

fn payload(res: CallToolResult) -> Value {
    serde_json::from_str(&res.content[0].as_text().unwrap().text).unwrap()
}

// Use the same role-bearing request context as the in-process MCP tool tests.
async fn context(server: &FlockMcpServer, role: AuthRole) -> RequestContext<RoleServer> {
    let (_, transport) = build_mcp_session_manager().create_session().await.unwrap();
    let service = rmcp::service::serve_directly(server.clone(), transport, None);
    let mut ctx = RequestContext::new(rmcp::model::RequestId::Number(1), service.peer().clone());
    let (mut parts, _) = axum::http::Request::new(()).into_parts();
    parts.extensions.insert(role);
    ctx.extensions.insert(parts);
    ctx
}

async fn send(
    server: &FlockMcpServer,
    from: &str,
    target: &str,
    strategy: SessionStrategy,
    parent: Option<&str>,
    text: &str,
) -> std::result::Result<Value, rmcp::ErrorData> {
    let role = if from == "human" {
        AuthRole::Admin
    } else {
        AuthRole::Peer
    };
    let args = json!({
        "room_id": ROOM, "from_peer": from, "from_session": (from == PEER).then_some("S1"),
        "targets": [{"peer_id": target, "session_strategy": strategy}],
        "reply_to": parent, "content": text
    });
    server
        .flock_send(
            context(server, role).await,
            Parameters(serde_json::from_value(args).unwrap()),
        )
        .await
        .map(payload)
}

fn delivery(h: &Hub, response: &Value) -> DeliveryRecord {
    let rows = response["deliveries"].as_array().unwrap();
    assert_eq!(rows.len(), 1);
    let d = h
        .state
        .store
        .get_delivery(rows[0]["id"].as_str().unwrap())
        .unwrap()
        .unwrap();
    assert_eq!(d.message_id, response["message_id"]);
    d
}

async fn wait(
    server: &FlockMcpServer,
    ctx: RequestContext<RoleServer>,
    sid: Option<&str>,
    cursor: &str,
) -> Value {
    let args = WaitInboxParams {
        channel_id: None,
        peer_id: Some(PEER.into()),
        session_id: sid.map(str::to_owned),
        room_id: Some(ROOM.into()),
        goal_id: None,
        after_message_id: Some(cursor.into()),
        timeout_secs: Some(30),
    };
    payload(
        timeout(LIMIT, server.flock_wait_inbox(ctx, Parameters(args)))
            .await
            .expect("wait marker missing")
            .unwrap(),
    )
}

async fn http_wait(h: &Hub, sid: Option<&str>, cursor: &str) -> Value {
    let query = RoomWaitQuery {
        exclude_peer: Some(PEER.into()),
        session_id: sid.map(str::to_owned),
        after_message_id: Some(cursor.into()),
        timeout_secs: Some(30),
    };
    timeout(
        LIMIT,
        routes::wait_room_messages(Path(ROOM.into()), Query(query), State(h.state.clone())),
    )
    .await
    .expect("wait marker missing")
    .map_err(|e| e.0)
    .unwrap()
    .0
}

fn hits(page: &Value, id: &str) -> usize {
    page["messages"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|m| m["message_id"] == id)
        .count()
}

async fn anchor(server: &FlockMcpServer) -> String {
    send(
        server,
        PEER,
        "human",
        SessionStrategy::Auto,
        None,
        "opening",
    )
    .await
    .unwrap()["message_id"]
        .as_str()
        .unwrap()
        .to_owned()
}

// A different sender's room event completes even an ineligible wait without sleeping.
async fn marker(server: &FlockMcpServer) -> String {
    send(
        server,
        READER,
        "human",
        SessionStrategy::Auto,
        None,
        "checkpoint",
    )
    .await
    .unwrap()["message_id"]
        .as_str()
        .unwrap()
        .to_owned()
}

async fn new_window(reply: bool) {
    let h = Hub::new();
    let w2 = tempfile::tempdir().unwrap();
    let strategy = SessionStrategy::New {
        title: None,
        cwd: Some(w2.path().to_str().unwrap().to_owned()),
    };
    let (sent, observed, old_hits) = {
        let server = FlockMcpServer::new(h.state.clone());
        let cursor = anchor(&server).await;
        let mut old = Box::pin(wait(
            &server,
            context(&server, AuthRole::Peer).await,
            Some("S1"),
            &cursor,
        ));
        assert!(poll!(&mut old).is_pending());
        assert!(
            h.state
                .hub_inbox
                .has_room_peer_waiter(ROOM, PEER, Some("S1"))
        );
        let result = send(
            &server,
            "human",
            PEER,
            strategy.clone(),
            reply.then_some(cursor.as_str()),
            "new workspace",
        )
        .await
        .unwrap();
        let sent = delivery(&h, &result);
        let history = payload(
            server
                .flock_room_history(
                    context(&server, AuthRole::Peer).await,
                    Parameters(RoomHistoryParams {
                        channel_id: None,
                        after_message_id: None,
                        before_message_id: None,
                        message_id: None,
                        room_id: ROOM.into(),
                        limit: None,
                    }),
                )
                .await
                .unwrap(),
        );
        assert!(
            history["messages"]
                .as_array()
                .unwrap()
                .iter()
                .any(|m| m["id"] == sent.message_id)
        );
        assert_eq!(sent, h.row(&sent), "history changed the delivery");
        let end = marker(&server).await;
        let page = old.await;
        assert_eq!(hits(&page, &end), 1);
        let observed = h.row(&sent);
        let old_hits = hits(&page, &sent.message_id);
        (sent, observed, old_hits)
    };
    h.tick().await;
    h.drain_tasks().await;
    h.tick().await;
    h.drain_tasks().await;
    let done = h.row(&sent);
    let history = h.state.store.list_room_messages(ROOM, 20).unwrap();
    let replies: Vec<_> = history
        .iter()
        .filter(|m| m.reply_to.as_deref() == Some(&sent.message_id))
        .collect();
    assert_eq!(
        (
            sent.target_session.as_deref(),
            sent.status,
            observed.status,
            h.starts(&sent),
            replies.len()
        ),
        (None, DeliveryStatus::Queued, DeliveryStatus::Queued, 1, 1),
        "RC-02 reply={reply}, S1 hits={old_hits}: initial target/status, after S1, runtime starts, replies"
    );
    assert_eq!(sent, observed);
    assert_eq!(sent.session_strategy, strategy);
    assert_eq!(done.status, DeliveryStatus::Delivered);
    assert_eq!(done.attempts, 1);
    assert_eq!(done.target_session.as_deref(), Some("fresh"));
    assert_eq!(replies[0].from_session.as_deref(), Some("fresh"));
    assert_eq!(replies[0].from_peer, PEER);
    let calls = h.runtime.calls.lock().unwrap();
    assert_eq!(calls.len(), 1);
    assert!(calls[0].is_new_session);
    assert_eq!(calls[0].strategy, strategy);
    assert_eq!(calls[0].room_id, ROOM);
}

#[tokio::test]
async fn rc02_new_workspace_bypasses_old_room_waiter() {
    new_window(false).await;
}

// Compatibility boundary: legacy reply affinity rewrites an explicit New before wait.
#[tokio::test]
async fn rc02_explicit_new_with_parent_keeps_new_workspace() {
    new_window(true).await;
}

#[tokio::test]
async fn rc02_existing_old_window_can_claim() {
    let h = Hub::new();
    let server = FlockMcpServer::new(h.state.clone());
    let cursor = anchor(&server).await;
    let mut old = Box::pin(wait(
        &server,
        context(&server, AuthRole::Peer).await,
        Some("S1"),
        &cursor,
    ));
    assert!(poll!(&mut old).is_pending());
    let sent = delivery(
        &h,
        &send(
            &server,
            "human",
            PEER,
            existing("S1"),
            None,
            "old workspace",
        )
        .await
        .unwrap(),
    );
    assert_eq!(sent.status, DeliveryStatus::Queued);
    assert_eq!(hits(&old.await, &sent.message_id), 1);
    assert_eq!(h.row(&sent).status, DeliveryStatus::Delivered);
    assert_eq!(h.row(&sent).target_session.as_deref(), Some("S1"));
    h.tick().await;
    assert_eq!(h.starts(&sent), 0);
}

#[tokio::test]
async fn t03_anonymous_room_and_pull_observers_cannot_suppress_bound_worker() {
    let h = Hub::new();
    let inbox = h.state.hub_inbox();
    let mut room =
        Box::pin(inbox.wait_room_messages(&h.state.store, ROOM, Some(PEER), None, None, 30));
    let mut old =
        Box::pin(inbox.wait_room_messages(&h.state.store, ROOM, Some(PEER), Some("S1"), None, 30));
    let mut pull = Box::pin(inbox.wait_peer_inbox(PEER, 30));
    assert!(poll!(&mut room).is_pending());
    assert!(poll!(&mut old).is_pending());
    assert!(poll!(&mut pull).is_pending());
    let d = h.work("only the addressed S2 worker may act").await;
    h.tick().await;
    h.drain_tasks().await;
    let done = h.row(&d);
    assert_eq!(done.status, DeliveryStatus::Delivered);
    assert_eq!(done.attempts, 1);
    assert_eq!(done.target_session.as_deref(), Some("S2"));
    assert_eq!(h.starts(&d), 1);
    assert!(poll!(&mut old).is_pending());
    assert!(poll!(&mut pull).is_pending());
    let std::task::Poll::Ready(Ok(mut observed)) = poll!(&mut room) else {
        panic!("anonymous history observer lost the room event");
    };
    observed.acknowledge(&h.state, "main", None).await;
    assert_eq!(
        observed.formatted(&h.state.store)[0]["action_required"],
        false
    );
    assert_eq!(h.row(&d), done);
}

#[tokio::test]
async fn t03_unacknowledged_observation_does_not_reserve_a_new_attempt() {
    let h = Hub::new();
    let inbox = h.state.hub_inbox();
    let mut room =
        Box::pin(inbox.wait_room_messages(&h.state.store, ROOM, Some(PEER), Some("S2"), None, 30));
    assert!(poll!(&mut room).is_pending());
    let d = h.work("ack lost before pause and resume").await;
    let mut page = room.await.unwrap();
    assert_eq!(page.messages[0].id, d.message_id);
    h.tick().await;
    assert_eq!(h.row(&d), d);
    h.pause(true).await;
    h.pause(false).await;
    let resumed = h.row(&d);
    assert!(resumed.updated_at > d.updated_at);
    assert_eq!(resumed.status, DeliveryStatus::Queued);
    page.acknowledge(&h.state, "main", Some("S2")).await;
    assert_eq!(h.row(&d), resumed);
    assert_eq!(page.formatted(&h.state.store)[0]["action_required"], false);
    h.tick().await;
    h.drain_tasks().await;
    assert_eq!(h.row(&d).status, DeliveryStatus::Delivered);
    assert_eq!(h.starts(&d), 1);
}

#[tokio::test]
async fn rc03_self_echo_has_no_message_or_delivery() {
    let h = Hub::new();
    let server = FlockMcpServer::new(h.state.clone());
    let err = send(&server, PEER, PEER, existing("S1"), None, "echo")
        .await
        .unwrap_err();
    assert!(err.message.contains("own session"));
    assert!(
        h.state
            .store
            .list_room_messages(ROOM, 10)
            .unwrap()
            .is_empty()
    );
    assert!(h.state.store.list_deliveries(None, 10).unwrap().is_empty());
    assert!(h.runtime.calls.lock().unwrap().is_empty());
}

#[tokio::test]
async fn rc03_only_s2_claims_in_either_listener_order() {
    for observer_first in [true, false] {
        let h = Hub::new();
        let server = FlockMcpServer::new(h.state.clone());
        let cursor = anchor(&server).await;
        let d = delivery(
            &h,
            &send(&server, PEER, PEER, existing("S2"), None, "handover")
                .await
                .unwrap(),
        );
        let end = marker(&server).await;
        let order = if observer_first {
            ["S1", "S3", "S2"]
        } else {
            ["S2", "S3", "S1"]
        };
        let mut claims = [0; 3];
        for sid in order {
            let before = h.row(&d);
            let page = wait(
                &server,
                context(&server, AuthRole::Peer).await,
                Some(sid),
                &cursor,
            )
            .await;
            assert_eq!(hits(&page, &end), 1);
            let after = h.row(&d);
            if sid == "S2" {
                assert_eq!(before.status, DeliveryStatus::Queued);
                assert_eq!(after.status, DeliveryStatus::Delivered);
                assert_eq!(after.target_session.as_deref(), Some(sid));
            } else {
                assert_eq!(before, after);
            }
            let index = match sid {
                "S1" => 0,
                "S2" => 1,
                _ => 2,
            };
            claims[index] = hits(&page, &d.message_id);
        }
        assert_eq!(claims, [0, 1, 0]);
        h.tick().await;
        assert_eq!(h.starts(&d), 0);
    }
}

#[tokio::test]
async fn rc03_http_session_disambiguates_same_peer_wait() {
    let h = Hub::new();
    let server = FlockMcpServer::new(h.state.clone());
    let cursor = anchor(&server).await;
    let d = delivery(
        &h,
        &send(&server, PEER, PEER, existing("S2"), None, "for second")
            .await
            .unwrap(),
    );
    marker(&server).await;
    // DSH tools.ts omits session_id. Exercise that query shape, without running JS.
    for sid in [None, Some("S3")] {
        assert_eq!(hits(&http_wait(&h, sid, &cursor).await, &d.message_id), 0);
        assert_eq!(h.row(&d), d);
    }
    assert_eq!(
        hits(&http_wait(&h, Some("S2"), &cursor).await, &d.message_id),
        1
    );
    assert_eq!(h.row(&d).status, DeliveryStatus::Delivered);
}

async fn missing_identity(mcp: bool) {
    let h = Hub::new();
    let server = FlockMcpServer::new(h.state.clone());
    let cursor = anchor(&server).await;
    let d = h.work("human to S2").await;
    marker(&server).await;
    let page = if mcp {
        wait(
            &server,
            context(&server, AuthRole::Peer).await,
            None,
            &cursor,
        )
        .await
    } else {
        http_wait(&h, None, &cursor).await
    };
    let after_unknown = h.row(&d);
    let named = http_wait(&h, Some("S2"), &cursor).await;
    assert_eq!(hits(&named, &d.message_id), 1);
    assert_eq!(h.row(&d).status, DeliveryStatus::Delivered);
    assert_eq!(
        (after_unknown.status, after_unknown.delivered_at.is_some()),
        (d.status, false),
        "RC-03 missing identity: targeted hits={}, status and stamp before S2",
        hits(&page, &d.message_id)
    );
}

#[tokio::test]
async fn rc03_http_missing_identity_cannot_sign_for_s2() {
    missing_identity(false).await;
}

#[tokio::test]
async fn rc03_mcp_missing_identity_cannot_sign_for_s2() {
    missing_identity(true).await;
}

async fn pull(h: &Hub, d: &DeliveryRecord) -> usize {
    // Register a real pull waiter before the tick. A new live item ends an
    // otherwise empty poll and proves the reopened reader is working.
    let server = FlockMcpServer::new(h.state.clone());
    let ctx = context(&server, AuthRole::Peer).await;
    let args = WaitInboxParams {
        channel_id: None,
        peer_id: Some(READER.into()),
        room_id: None,
        goal_id: None,
        session_id: None,
        after_message_id: None,
        timeout_secs: Some(30),
    };
    let mut wait = Box::pin(server.flock_wait_inbox(ctx, Parameters(args)));
    let page = match poll!(&mut wait) {
        std::task::Poll::Ready(result) => payload(result.unwrap()),
        std::task::Poll::Pending => {
            assert!(h.state.hub_inbox.has_peer_waiter(READER));
            h.tick().await;
            let marker = h
                .enqueue(ROOM, READER, SessionStrategy::Auto, "live probe")
                .await;
            let page = payload(
                timeout(LIMIT, wait)
                    .await
                    .expect("pull marker missing")
                    .unwrap(),
            );
            assert_eq!(hits(&page, &marker.message_id), 1);
            page
        }
    };
    assert_eq!(page["timed_out"], false);
    assert_eq!(page["peer_id"], READER);
    hits(&page, &d.message_id)
}

#[tokio::test]
async fn rc11_live_pull_returns_original_once() {
    let h = Hub::new();
    let d = h
        .enqueue(ROOM, READER, SessionStrategy::Auto, "live work")
        .await;
    assert_eq!(pull(&h, &d).await, 1);
    assert_eq!(pull(&h, &d).await, 0);
    assert_eq!(h.starts(&d), 0);
}

async fn restart(taken: bool) {
    let dir = tempfile::tempdir().unwrap();
    let h = Hub::seed(FlockStore::open(dir.path()).unwrap());
    let d = h
        .enqueue(ROOM, READER, SessionStrategy::Auto, "durable work")
        .await;
    let enqueued = h.row(&d);
    let before = if taken { pull(&h, &d).await } else { 0 };
    assert_eq!(before, usize::from(taken));
    let at_crash = h.row(&d);
    h.drain_tasks().await;
    assert_eq!(h.starts(&d), 0);
    let old = Arc::downgrade(&h.state);
    drop(h);
    assert!(old.upgrade().is_none());

    // Same path, new connection, new inbox. Run the boot recovery used by spawn_queue_worker.
    let h = Hub::attach(FlockStore::open(dir.path()).expect("reopen database"));
    let persisted = h.row(&d);
    let recovered = h.state.store.recover_deliveries_on_boot().unwrap();
    let pending = recovered.iter().filter(|row| row.id == d.id).count();
    let first = pull(&h, &d).await;
    let second = pull(&h, &d).await;
    h.drain_tasks().await;
    assert_eq!(h.starts(&d), 0);
    assert_eq!(persisted.message_id, d.message_id);
    assert_eq!(persisted.target_peer, READER);
    if taken {
        assert_eq!(
            (pending, before, first, second),
            (0, 1, 0, 0),
            "RC-11 replay after take"
        );
        let claim = |row: &DeliveryRecord| {
            (
                row.status,
                row.attempts,
                row.lease_until,
                row.delivered_at.is_some(),
            )
        };
        assert_eq!(claim(&persisted), claim(&at_crash));
        assert_ne!(
            claim(&enqueued),
            claim(&persisted),
            "RC-11 no durable distinction between enqueue and unconfirmed take (status, attempts, lease, delivered)"
        );
    } else {
        assert_eq!(
            (
                enqueued.delivered_at.is_some(),
                enqueued.attempts,
                pending,
                first,
                second
            ),
            (false, 0, 1, 1, 0),
            "RC-11 untouched: stamped, attempts, recovered rows, first pull, second pull"
        );
    }
}

#[tokio::test]
async fn rc11_restart_before_take_restores_one_pending_item() {
    restart(false).await;
}

#[tokio::test]
async fn rc11_restart_after_take_preserves_claim_without_replay() {
    restart(true).await;
}

#[derive(Clone, Copy, Debug)]
enum Control {
    Pause,
    Cancel,
}

impl Control {
    async fn apply(self, h: &Hub, d: &DeliveryRecord) {
        match self {
            Self::Pause => h.pause(true).await,
            Self::Cancel => {
                h.cancel(d).await;
            }
        }
    }
}

async fn before_claim(debounce: bool, control: Control) {
    let h = Hub::new();
    let mut peer = h.state.store.get_peer(PEER).unwrap().unwrap();
    if debounce {
        peer.permissions.debounce_ms = 60_000;
        h.state.store.upsert_peer(&peer).unwrap();
    } else {
        h.runtime.busy.store(true, SeqCst);
    }
    let d = h.work("first item").await;
    let sibling = h.work("same batch").await;
    h.tick().await;
    let phase = if debounce {
        DeliveryStatus::Debouncing
    } else {
        DeliveryStatus::WaitingIdle
    };
    assert_eq!((h.row(&d).status, h.row(&sibling).status), (phase, phase));
    assert_eq!((h.starts(&d), h.starts(&sibling)), (0, 0));

    // Make the next tick ready and suspend its live idle probe after reading
    // the pending snapshot. Only the deadline is adjusted, never the claim.
    if debounce {
        for item in [&d, &sibling] {
            h.state
                .store
                .update_delivery(
                    &item.id,
                    phase,
                    None,
                    None,
                    None,
                    Some(Some(flock_core::now_unix_ms() - 1)),
                    None,
                )
                .unwrap()
                .unwrap();
        }
        peer.permissions.debounce_ms = 0;
        h.state.store.upsert_peer(&peer).unwrap();
    }
    h.runtime.busy.store(false, SeqCst);
    let gate = &h.runtime.probe;
    gate.arm();
    tokio::join!(h.tick(), async {
        gate.reached().await;
        control.apply(&h, &d).await;
        gate.release.notify_one();
    });
    h.drain_tasks().await;
    assert_eq!(
        (h.starts(&d), h.row(&d).attempts),
        (0, 0),
        "stale snapshot started first item"
    );
    let expected = match control {
        Control::Pause => {
            assert_eq!(h.starts(&sibling), 0);
            h.tick().await;
            assert_eq!(h.row(&d).status, DeliveryStatus::WaitingIdle);
            h.pause(false).await;
            (DeliveryStatus::Delivered, 1)
        }
        Control::Cancel => (DeliveryStatus::Cancelled, 0),
    };
    h.tick().await;
    h.drain_tasks().await;
    assert_eq!((h.row(&d).status, h.starts(&d)), expected);
    assert_eq!(
        (h.row(&sibling).status, h.starts(&sibling)),
        (DeliveryStatus::Delivered, 1)
    );
    let calls = h.runtime.calls.lock().unwrap();
    let started = calls
        .iter()
        .map(|call| {
            assert_eq!(call.messages.len(), 1);
            call.messages[0].id.as_str()
        })
        .collect::<Vec<_>>();
    let expected = match control {
        Control::Pause => vec![d.message_id.as_str(), sibling.message_id.as_str()],
        Control::Cancel => vec![sibling.message_id.as_str()],
    };
    assert_eq!(started, expected);
}

#[tokio::test]
async fn rc12_debounce_control_wins_against_old_snapshot() {
    for control in [Control::Cancel, Control::Pause] {
        before_claim(true, control).await;
    }
}

#[tokio::test]
async fn rc12_pause_then_cancel_during_debounce_resumes_only_sibling() {
    let h = Hub::new();
    let mut peer = h.state.store.get_peer(PEER).unwrap().unwrap();
    peer.permissions.debounce_ms = 60_000;
    h.state.store.upsert_peer(&peer).unwrap();
    let d = h.work("withdraw").await;
    let sibling = h.work("keep").await;
    h.tick().await;
    for item in [&d, &sibling] {
        let row = h.row(item);
        assert_eq!(row.status, DeliveryStatus::Debouncing);
        assert!(row.debounce_until.unwrap() > flock_core::now_unix_ms());
    }
    h.pause(true).await;
    assert_eq!(h.cancel(&d).await, DeliveryStatus::Cancelled);
    h.tick().await;
    assert_eq!(h.row(&sibling).status, DeliveryStatus::WaitingIdle);
    assert_eq!((h.starts(&d), h.starts(&sibling)), (0, 0));
    peer.permissions.debounce_ms = 0;
    h.state.store.upsert_peer(&peer).unwrap();
    h.pause(false).await;
    h.tick().await;
    h.drain_tasks().await;
    assert_eq!(
        (h.row(&d).status, h.starts(&d)),
        (DeliveryStatus::Cancelled, 0)
    );
    assert_eq!(
        (h.row(&sibling).status, h.starts(&sibling)),
        (DeliveryStatus::Delivered, 1)
    );
}

#[tokio::test]
async fn rc12_busy_control_wins_against_old_snapshot() {
    for control in [Control::Cancel, Control::Pause] {
        before_claim(false, control).await;
    }
}

async fn between_batches(control: Control) {
    let h = Hub::new();
    let first = h.work("started").await;
    // Same session, distinct rooms: one claim pass, two serial runtime calls.
    let second = h
        .enqueue("review", PEER, existing("S2"), "not started")
        .await;
    let gate = &h.runtime.receipt;
    gate.arm();
    h.tick().await;
    gate.reached().await;
    assert_eq!((h.starts(&first), h.starts(&second)), (1, 0));
    assert_eq!(h.row(&first).status, DeliveryStatus::Dispatched);
    assert_eq!(h.row(&second).status, DeliveryStatus::Dispatched);
    control.apply(&h, &second).await;
    let decision = h.row(&second).status;
    gate.release.notify_one();
    h.drain_tasks().await;
    let before_resume = h.starts(&second);
    let held_status = h.row(&second).status;
    if matches!(control, Control::Pause) {
        h.pause(false).await;
    }
    h.tick().await;
    h.drain_tasks().await;
    assert_eq!(
        (h.row(&first).status, h.starts(&first)),
        (DeliveryStatus::Delivered, 1)
    );
    let expected = match control {
        Control::Pause => (1, DeliveryStatus::Delivered),
        Control::Cancel => (0, DeliveryStatus::Cancelled),
    };
    assert_eq!(
        (before_resume, h.starts(&second), h.row(&second).status),
        (0, expected.0, expected.1),
        "RC-12 {control:?} after claim: decision={decision:?}, held={held_status:?}, starts before resume/total, final state"
    );
}

#[tokio::test]
async fn rc12_pause_after_claim_prevents_next_batch_start() {
    between_batches(Control::Pause).await;
}

#[tokio::test]
async fn rc12_cancel_after_claim_prevents_next_batch_start() {
    between_batches(Control::Cancel).await;
}

#[tokio::test]
async fn rc12_dispatch_wins_before_pause_or_cancel() {
    for control in [Control::Pause, Control::Cancel] {
        let h = Hub::new();
        let d = h.work("already running").await;
        let gate = &h.runtime.receipt;
        gate.arm();
        h.tick().await;
        gate.reached().await;
        assert_eq!((h.starts(&d), h.row(&d).attempts), (1, 1));
        control.apply(&h, &d).await;
        let during = h.row(&d);
        gate.release.notify_one();
        h.drain_tasks().await;
        if matches!(control, Control::Pause) {
            h.pause(false).await;
        }
        h.tick().await;
        h.drain_tasks().await;
        let done = h.row(&d);
        assert_eq!((h.starts(&d), done.attempts), (1, 1));
        assert_eq!(
            (during.status, done.status),
            (DeliveryStatus::Dispatched, DeliveryStatus::Delivered),
            "RC-12 {control:?}: no stop acknowledgement, runtime reported success"
        );
        assert!(done.delivered_at.is_some());
        h.cancel(&d).await;
        assert_eq!(h.row(&d), done, "late cancel rewrote a completed attempt");
    }
}

#[tokio::test]
async fn rc12_paused_room_wait_is_observational_until_resume() {
    let h = Hub::new();
    let server = FlockMcpServer::new(h.state.clone());
    let cursor = anchor(&server).await;
    let mut waiter = Box::pin(http_wait(&h, Some("S2"), &cursor));
    assert!(poll!(&mut waiter).is_pending());
    let d = h.work("wait boundary").await;
    h.pause(true).await;
    let end = marker(&server).await;
    let page = waiter.await;
    assert_eq!(hits(&page, &end), 1);
    let held = h.row(&d);
    assert_eq!(
        held.wait_reason.as_deref(),
        Some(flock_store::GLOBAL_PAUSED_REASON)
    );
    assert_eq!(held.attempts, 0);
    h.pause(false).await;
    let page = http_wait(&h, Some("S2"), &cursor).await;
    assert_eq!(hits(&page, &d.message_id), 1);
    assert_eq!(h.row(&d).status, DeliveryStatus::Delivered);
    assert_eq!(h.starts(&d), 0);
    assert_eq!(
        (held.status, held.delivered_at.is_some()),
        (DeliveryStatus::WaitingIdle, false),
        "RC-12 room ACK while paused: status, stamped"
    );
}

#[tokio::test]
async fn rc12_cancelled_room_wait_does_not_revive_delivery() {
    let h = Hub::new();
    let server = FlockMcpServer::new(h.state.clone());
    let cursor = anchor(&server).await;
    let mut waiter = Box::pin(http_wait(&h, Some("S2"), &cursor));
    assert!(poll!(&mut waiter).is_pending());
    let d = h.work("cancel boundary").await;
    assert_eq!(h.cancel(&d).await, DeliveryStatus::Cancelled);
    let end = marker(&server).await;
    assert_eq!(hits(&waiter.await, &end), 1);
    h.tick().await;
    let row = h.row(&d);
    assert_eq!(
        (row.status, row.delivered_at, row.attempts, h.starts(&d)),
        (DeliveryStatus::Cancelled, None, 0, 0)
    );
}

async fn offered_pull(control: Control) {
    let h = Hub::new();
    // This is the pending offer path for a push-capable peer with a live pull waiter.
    let mut waiter = Box::pin(h.state.hub_inbox.wait_peer_inbox(PEER, 30));
    assert!(poll!(&mut waiter).is_pending());
    assert!(h.state.hub_inbox.has_peer_waiter(PEER));
    let d = h
        .enqueue(ROOM, PEER, SessionStrategy::Auto, "offered")
        .await;
    assert_eq!(d.status, DeliveryStatus::Queued);
    control.apply(&h, &d).await;
    let early = match poll!(&mut waiter) {
        std::task::Poll::Pending => 0,
        std::task::Poll::Ready(page) => page
            .messages
            .iter()
            .filter(|m| m.id == d.message_id)
            .count(),
    };
    let held = h.row(&d);
    let mut total = early;
    if matches!(control, Control::Pause) {
        h.pause(false).await;
        if early == 0 {
            h.tick().await;
            let page = timeout(LIMIT, waiter).await.expect("no offer on resume");
            total += page
                .messages
                .iter()
                .filter(|m| m.id == d.message_id)
                .count();
        }
    }
    h.tick().await;
    h.drain_tasks().await;
    let expected = match control {
        Control::Pause => {
            assert_eq!(
                held.wait_reason.as_deref(),
                Some(flock_store::GLOBAL_PAUSED_REASON)
            );
            assert_eq!(held.attempts, 0);
            assert_eq!(held.delivered_at, None);
            (DeliveryStatus::WaitingIdle, 1, DeliveryStatus::Delivered)
        }
        Control::Cancel => (DeliveryStatus::Cancelled, 0, DeliveryStatus::Cancelled),
    };
    assert_eq!(
        (early, held.status, total, h.row(&d).status, h.starts(&d)),
        (0, expected.0, expected.1, expected.2, 0),
        "RC-12 {control:?}: early pull, held status, total pulls, final status, push starts"
    );
}

#[tokio::test]
async fn rc12_pause_before_pull_drain_defers_take() {
    offered_pull(Control::Pause).await;
}

#[tokio::test]
async fn rc12_cancel_before_pull_drain_invalidates_offer() {
    offered_pull(Control::Cancel).await;
}
