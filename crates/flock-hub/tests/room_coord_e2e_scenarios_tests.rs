//! Room coordination scenarios. Real Hub, queue, SQLite and wait handlers.
//! Only the external harness is simulated. No background queue worker.

use axum::extract::{Path, Query, State};
use flock_core::room_context::{
    AuthorizedContext, MemberKey, advance_if_delivered, build_for_member,
};
use flock_core::{
    AdapterCapabilities, AdapterDispatchOutcome, AdapterDispatchRequest, AdapterRoutingContext,
    DeliveryRecord, DeliveryStatus, DispatchPreference, FlockError, HarnessKind,
    HarnessRuntimeAdapter, PeerEndpoint, PeerPermissions, PeerProfile, Result, RunState,
    SendMessageRequest, SessionFilter, SessionRef, SessionStrategy, TargetRoute, now_unix_secs,
};
use flock_hub::routes::{self, RoomWaitQuery};
use flock_hub::{
    HubState,
    queue::{run_queue_tick, validate_and_enqueue},
};
use flock_hub::{
    auth::AuthRole,
    mcp::{FlockMcpServer, WaitInboxParams, build_mcp_session_manager},
};
use flock_store::FlockStore;
use futures_util::poll;
use rmcp::{
    handler::server::wrapper::Parameters, service::RequestContext,
    transport::streamable_http_server::session::SessionManager,
};
use serde_json::Value;
use std::{
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::{
    sync::{Notify, Semaphore},
    time::timeout,
};

const A: &str = "room-a";
const B: &str = "room-b";
const WORKER: &str = "worker";
const READER: &str = "reader";
const LIMIT: Duration = Duration::from_secs(5);

fn main_channel_header(room: &str) -> String {
    format!("[Flock room={room} channel_id=main label=\"Main\"]\n")
}

struct Runtime {
    kind: HarnessKind,
    calls: Mutex<Vec<AdapterDispatchRequest>>,
    entered: Notify,
    permits: Semaphore,
}

#[async_trait::async_trait]
impl HarnessRuntimeAdapter for Runtime {
    fn kind(&self) -> HarnessKind {
        self.kind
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
        Ok(peer.id != READER)
    }

    async fn dispatch(&self, req: AdapterDispatchRequest) -> Result<AdapterDispatchOutcome> {
        let actual_session_id = if req.is_new_session {
            format!("new-{}", req.room_id)
        } else {
            req.session_key.clone()
        };
        let content = req.messages[0]
            .content
            .strip_prefix(&main_channel_header(&req.room_id))
            .expect("dispatch must identify the room and main channel");
        let answer = format!("answer to {content}");
        self.calls.lock().unwrap().push(req);
        self.entered.notify_one();
        timeout(LIMIT, self.permits.acquire())
            .await
            .expect("dispatch gate")
            .unwrap()
            .forget();
        Ok(AdapterDispatchOutcome {
            actual_session_id,
            delivered: true,
            channel: "app".into(),
            defer_reason: None,
            direct_reply: Some(answer),
            token_usage: None,
        })
    }
}

fn existing(session: &str) -> SessionStrategy {
    SessionStrategy::Existing {
        session_id: session.into(),
        fallback_to_new: false,
    }
}

struct Hub {
    state: Arc<HubState>,
    runtime: Arc<Runtime>,
}

impl Hub {
    fn attach(store: FlockStore, kind: HarnessKind) -> Self {
        let runtime = Arc::new(Runtime {
            kind,
            calls: Mutex::default(),
            entered: Notify::new(),
            permits: Semaphore::new(0),
        });
        let mut state = HubState::new(store);
        Arc::get_mut(&mut state)
            .unwrap()
            .runtime_adapters
            .insert(kind, runtime.clone());
        Self { state, runtime }
    }

    fn seed(store: FlockStore, kind: HarnessKind) -> Self {
        for id in [WORKER, READER] {
            store
                .upsert_peer(&PeerProfile {
                    id: id.into(),
                    display_name: id.into(),
                    aliases: vec![],
                    harness_kind: kind,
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
        for room in [A, B] {
            store.ensure_room(Some(room), None).unwrap();
            store
                .set_room_members(room, &[WORKER.into(), READER.into()])
                .unwrap()
                .unwrap();
        }
        for session in ["S1", "S2", "S3", "shared"] {
            store
                .upsert_session(&SessionRef {
                    peer_id: WORKER.into(),
                    session_id: session.into(),
                    run_state: RunState::Idle,
                    updated_at: now_unix_secs(),
                    title: None,
                    workspace_path: None,
                    summary: None,
                    stalled: false,
                    busy_since: None,
                })
                .unwrap();
        }
        Self::attach(store, kind)
    }

    async fn send(
        &self,
        room: &str,
        from: &str,
        to: &str,
        strategy: SessionStrategy,
        content: &str,
    ) -> DeliveryRecord {
        let mut sent = validate_and_enqueue(
            &self.state,
            SendMessageRequest {
                from_peer: Some(from.into()),
                from_session: (from == WORKER).then(|| "S1".into()),
                room_id: Some(room.into()),
                room_title: None,
                reply_to: None,
                attachments: None,
                targets: vec![TargetRoute {
                    peer_id: to.into(),
                    session_strategy: strategy,
                    model: None,
                }],
                content: content.into(),
            },
        )
        .await
        .unwrap();
        assert_eq!(sent.deliveries.len(), 1);
        sent.deliveries.remove(0)
    }

    fn row(&self, d: &DeliveryRecord) -> DeliveryRecord {
        self.state.store.get_delivery(&d.id).unwrap().unwrap()
    }

    async fn tick(&self) {
        timeout(LIMIT, run_queue_tick(&self.state))
            .await
            .expect("queue tick")
            .unwrap();
    }

    // The fixture owns the only long-lived Hub reference.
    async fn drain(&self) {
        timeout(LIMIT, async {
            while Arc::strong_count(&self.state) > 1 {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("hub tasks still running");
    }
}

// RoomHistoryParams has no cursor. S09 exercises Hub writes -> Store pagination.
#[tokio::test]
async fn s09_same_millisecond_pages_follow_insertion_order_and_reject_foreign_anchors() {
    let dir = tempfile::tempdir().unwrap();
    let h = Hub::seed(
        FlockStore::open(dir.path()).unwrap(),
        HarnessKind::DshDesktop,
    );
    // Room waits without an anchor start at the newest message.
    let anchor = h
        .send(A, WORKER, "human", SessionStrategy::Auto, "start")
        .await;
    let mut expected = Vec::new();
    for i in 0..405 {
        let d = h
            .send(A, "human", WORKER, existing("S2"), &format!("item {i}"))
            .await;
        expected.push(d.message_id);
        if i == 199 {
            h.send(B, "human", WORKER, existing("S2"), "other room")
                .await;
        }
    }
    h.drain().await;
    // Only the clock is normalized. Preserve the Hub-generated IDs and row order.
    let updated = rusqlite::Connection::open(dir.path().join("flock.db"))
        .unwrap()
        .execute(
            "UPDATE messages SET created_at = ?1 WHERE room_id IN (?2, ?3)",
            rusqlite::params![1234, A, B],
        )
        .unwrap();
    assert_eq!(updated, 407);
    let store = &h.state.store;
    let foreign = store.list_room_messages(B, 1).unwrap().pop().unwrap();
    assert!(
        matches!(store.list_room_messages_after(A, Some(&foreign.id), 200),
        Err(FlockError::InvalidRequest(reason)) if reason.contains("after_message_id"))
    );

    let mut actual: Vec<String> = vec![];
    for (size, more) in [(200, true), (200, true), (5, false), (0, false)] {
        let cursor = actual.last().unwrap_or(&anchor.message_id);
        let (page, has_more) = store
            .list_room_messages_after(A, Some(cursor), 500)
            .unwrap();
        assert_eq!((page.len(), has_more), (size, more));
        assert!(page.iter().all(|m| m.room_id == A && m.created_at == 1234));
        actual.extend(page.into_iter().map(|m| m.id));
    }
    assert_eq!(actual, expected);

    // The separate HTTP room wait handler also exposes an exclusive cursor.
    // Read as an observer so pagination never acknowledges the worker's tasks.
    let wait = |cursor| {
        routes::wait_room_messages(
            Path(A.into()),
            Query(RoomWaitQuery {
                exclude_peer: None,
                session_id: None,
                after_message_id: cursor,
                timeout_secs: Some(30),
            }),
            State(h.state.clone()),
        )
    };
    let error = timeout(LIMIT, wait(Some(foreign.id)))
        .await
        .unwrap()
        .unwrap_err();
    assert!(
        matches!(error.0, FlockError::InvalidRequest(reason) if reason.contains("after_message_id"))
    );
    let mut observed = Vec::new();
    for size in [200, 200, 5] {
        let cursor = observed.last().unwrap_or(&anchor.message_id);
        let page = timeout(LIMIT, wait(Some(cursor.clone())))
            .await
            .unwrap()
            .map_err(|e| e.0)
            .unwrap()
            .0;
        let messages = page["messages"].as_array().unwrap();
        assert_eq!(messages.len(), size);
        observed.extend(
            messages
                .iter()
                .map(|m| m["message_id"].as_str().unwrap().to_owned()),
        );
    }
    assert_eq!(observed, expected);
    assert_eq!(store.count_queued_deliveries(Some(WORKER)).unwrap(), 406);
}

// Check the workspace sent to the adapter. The external process is simulated,
// so this makes no assertion about a running harness changing its own cwd.
async fn round_trips(shared: bool) {
    let dir = tempfile::tempdir().unwrap();
    let h = Hub::seed(FlockStore::open_in_memory().unwrap(), HarnessKind::ChatGpt);
    let mut expected = Vec::new();
    for (room, content) in [(A, "alpha question"), (B, "beta question")] {
        let path = dir.path().join(room);
        std::fs::create_dir(&path).unwrap();
        let cwd = path.to_str().unwrap().to_owned();
        h.state
            .store
            .set_room_workspace(room, Some(&cwd), None)
            .unwrap()
            .unwrap();
        let strategy = if shared {
            existing("shared")
        } else {
            SessionStrategy::New {
                title: None,
                cwd: Some(cwd.clone()),
            }
        };
        let d = h
            .send(room, "human", WORKER, strategy.clone(), content)
            .await;
        expected.push((room, content, cwd, strategy, d));
    }

    h.tick().await;
    timeout(LIMIT, h.runtime.entered.notified())
        .await
        .expect("first dispatch");
    if shared {
        // A second tick cannot enter the same session while its first call is held.
        h.tick().await;
        tokio::task::yield_now().await;
        assert_eq!(h.runtime.calls.lock().unwrap().len(), 1);
    }
    h.runtime.permits.add_permits(2);
    h.drain().await;
    h.tick().await;
    h.drain().await;

    let calls = h.runtime.calls.lock().unwrap();
    assert_eq!(calls.len(), 2);
    if !shared {
        assert_ne!(calls[0].session_key, calls[1].session_key);
    }
    for (room, content, cwd, strategy, d) in expected {
        let call = calls.iter().find(|r| r.room_id == room).unwrap();
        let session = if shared {
            "shared".to_string()
        } else {
            format!("new-{room}")
        };
        assert_eq!(call.peer.id, WORKER);
        assert_eq!(call.strategy, strategy);
        assert_eq!(call.is_new_session, !shared);
        if shared {
            assert_eq!(call.session_key, session);
        }
        assert_eq!(call.caller_workspace.as_deref(), Some(cwd.as_str()));
        let stored = h.state.store.get_room(room).unwrap().unwrap();
        assert_eq!(stored.default_cwd, Some(cwd));
        assert_eq!(call.messages.len(), 1);
        let request = &call.messages[0];
        assert_eq!(request.id, d.message_id);
        assert_eq!(request.room_id, room);
        assert_eq!(
            request.content,
            format!("{}{content}", main_channel_header(room))
        );

        let done = h.row(&d);
        assert_eq!(done.status, DeliveryStatus::Delivered);
        assert_eq!(done.attempts, 1);
        assert_eq!(done.target_session.as_ref(), Some(&session));
        let messages = h.state.store.list_room_messages(room, 10).unwrap();
        assert_eq!(messages.len(), 2);
        assert_eq!(messages[0].id, d.message_id);
        assert_eq!(messages[0].content, content);
        let reply = &messages[1];
        assert_eq!(reply.room_id, room);
        assert_eq!(reply.from_peer, WORKER);
        assert_eq!(reply.from_session.as_ref(), Some(&session));
        assert_eq!(reply.reply_to.as_ref(), Some(&d.message_id));
        assert_eq!(reply.content, format!("answer to {content}"));
    }
}

#[tokio::test]
async fn s05_existing_session_serializes_rooms_and_preserves_content_workspace_and_reply() {
    round_trips(true).await;
}

#[tokio::test]
async fn s05_new_session_control_passes_each_explicit_cwd() {
    round_trips(false).await;
}

async fn room_wait(h: &Hub, room: &str, session: Option<&str>, anchor: &str) -> Value {
    let query = RoomWaitQuery {
        exclude_peer: Some(WORKER.into()),
        session_id: session.map(str::to_owned),
        after_message_id: Some(anchor.into()),
        timeout_secs: Some(30),
    };
    let page = timeout(
        LIMIT,
        routes::wait_room_messages(Path(room.into()), Query(query), State(h.state.clone())),
    )
    .await
    .expect("room wait stalled")
    .map_err(|e| e.0)
    .unwrap()
    .0;
    assert_eq!(page["room_id"], room);
    assert_eq!(page["channel_id"], "main");
    assert_eq!(page["timed_out"], false);
    page
}

fn hits(page: &Value, id: &str) -> usize {
    page["messages"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|m| m["message_id"] == id)
        .count()
}

#[tokio::test]
async fn s05_same_session_room_waiters_wake_and_ack_independently() {
    let h = Hub::seed(
        FlockStore::open_in_memory().unwrap(),
        HarnessKind::DshDesktop,
    );
    let a = h
        .send(A, WORKER, "human", SessionStrategy::Auto, "anchor A")
        .await;
    let b = h
        .send(B, WORKER, "human", SessionStrategy::Auto, "anchor B")
        .await;
    {
        let mut wa = Box::pin(room_wait(&h, A, Some("shared"), &a.message_id));
        let mut wb = Box::pin(room_wait(&h, B, Some("shared"), &b.message_id));
        assert!(poll!(&mut wa).is_pending());
        assert!(poll!(&mut wb).is_pending());
        for room in [A, B] {
            assert!(
                h.state
                    .hub_inbox
                    .has_room_peer_waiter(room, WORKER, Some("shared"))
            );
        }
        let first = h
            .send(A, "human", WORKER, existing("shared"), "only A")
            .await;
        let page_a = wa.await;
        assert!(poll!(&mut wb).is_pending());
        assert_eq!(h.row(&first).status, DeliveryStatus::Delivered);

        let second = h
            .send(B, "human", WORKER, existing("shared"), "only B")
            .await;
        assert_eq!(h.row(&second).status, DeliveryStatus::Queued);
        let page_b = wb.await;
        for (page, d, content) in [(page_a, first, "only A"), (page_b, second, "only B")] {
            let messages = page["messages"].as_array().unwrap();
            assert_eq!(messages.len(), 1);
            assert_eq!(messages[0]["room_id"], d.room_id);
            assert_eq!(messages[0]["message_id"], d.message_id);
            assert_eq!(messages[0]["content"], content);
            let done = h.row(&d);
            assert_eq!(done.status, DeliveryStatus::Delivered);
            assert_eq!(done.target_session.as_deref(), Some("shared"));
        }
    }
    h.tick().await;
    h.drain().await;
    assert!(h.runtime.calls.lock().unwrap().is_empty());
}

#[tokio::test]
async fn s06_only_the_named_session_can_claim_and_advance_its_cursor() {
    for target_first in [false, true] {
        let h = Hub::seed(
            FlockStore::open_in_memory().unwrap(),
            HarnessKind::DshDesktop,
        );
        let start = h
            .send(A, WORKER, "human", SessionStrategy::Auto, "opening")
            .await;
        let d = h.send(A, WORKER, WORKER, existing("S2"), "handover").await;
        let end = h
            .send(A, READER, "human", SessionStrategy::Auto, "checkpoint")
            .await;
        let ask = h.state.store.get_message(&d.message_id).unwrap().unwrap();
        assert_eq!(ask.from_session.as_deref(), Some("S1"));
        let key = MemberKey {
            room_id: A.into(),
            peer_id: WORKER.into(),
            session_id: "S2".into(),
        };
        let prepared = build_for_member(&key, &d, &ask, None, 1024, |_| {
            Ok(AuthorizedContext {
                original: h.state.store.get_message(&start.message_id)?.unwrap(),
                history: vec![],
                references: vec![],
            })
        })
        .unwrap()
        .unwrap();
        assert!(advance_if_delivered(None, &prepared, &d).is_none());
        let mut order = [Some("S1"), Some("S3"), None, Some("S2")];
        if target_first {
            order.reverse();
        }
        let mut cursor = None;
        for sid in order {
            let before = h.row(&d);
            let page = room_wait(&h, A, sid, &start.message_id).await;
            assert_eq!(
                hits(&page, &end.message_id),
                1,
                "wait must be live for {sid:?}"
            );
            let after = h.row(&d);
            if sid == Some("S2") {
                assert_eq!(hits(&page, &d.message_id), 1);
                assert_eq!(before.status, DeliveryStatus::Queued);
                assert_eq!(after.status, DeliveryStatus::Delivered);
                assert_eq!(after.target_session.as_deref(), sid);
                cursor = Some(advance_if_delivered(cursor.as_ref(), &prepared, &after).unwrap());
            } else {
                assert_eq!(hits(&page, &d.message_id), 0, "observer {sid:?}");
                assert_eq!(after, before);
                assert!(advance_if_delivered(cursor.as_ref(), &prepared, &after).is_none());
            }
        }
        let cursor = cursor.unwrap();
        assert_eq!(cursor.member, key);
        assert_eq!(cursor.after_message_id, d.message_id);
        h.tick().await;
        h.drain().await;
        assert!(h.runtime.calls.lock().unwrap().is_empty());
    }
}

async fn pull(h: &Hub) -> Value {
    let server = FlockMcpServer::new(h.state.clone());
    let (_, transport) = build_mcp_session_manager().create_session().await.unwrap();
    let service = rmcp::service::serve_directly(server.clone(), transport, None);
    let mut ctx = RequestContext::new(rmcp::model::RequestId::Number(1), service.peer().clone());
    let (mut parts, _) = axum::http::Request::new(()).into_parts();
    parts.extensions.insert(AuthRole::Peer);
    ctx.extensions.insert(parts);
    let args = WaitInboxParams {
        channel_id: None,
        peer_id: Some(READER.into()),
        session_id: None,
        room_id: None,
        goal_id: None,
        after_message_id: None,
        timeout_secs: Some(30),
    };
    let mut wait = Box::pin(server.flock_wait_inbox(ctx, Parameters(args)));
    let mut probe = None;
    let result = match poll!(&mut wait) {
        std::task::Poll::Ready(result) => result,
        std::task::Poll::Pending => {
            assert!(h.state.hub_inbox.has_peer_waiter(READER));
            h.tick().await;
            // Wake an empty reader positively instead of accepting a timeout as zero.
            probe = Some(
                h.send(A, "human", READER, SessionStrategy::Auto, "live probe")
                    .await,
            );
            timeout(LIMIT, wait).await.expect("pull stalled")
        }
    }
    .unwrap();
    let page: Value = serde_json::from_str(&result.content[0].as_text().unwrap().text).unwrap();
    assert_eq!(page["peer_id"], READER);
    assert_eq!(page["timed_out"], false);
    if let Some(d) = probe {
        assert_eq!(hits(&page, &d.message_id), 1);
    }
    page
}

#[tokio::test]
async fn s08_reopen_recovers_only_untaken_work_and_never_replays_a_claim() {
    let dir = tempfile::tempdir().unwrap();
    let h = Hub::seed(
        FlockStore::open(dir.path()).unwrap(),
        HarnessKind::DshDesktop,
    );
    let taken = h
        .send(A, "human", READER, SessionStrategy::Auto, "already taken")
        .await;
    assert_eq!(hits(&pull(&h).await, &taken.message_id), 1);
    let claimed = h.row(&taken);
    assert_eq!(taken.status, DeliveryStatus::Queued);
    assert_eq!(claimed.status, DeliveryStatus::Dispatched);
    assert_eq!(claimed.attempts, 1);
    assert_eq!(
        claimed.wait_reason.as_deref(),
        Some(flock_store::LOCAL_PULL_TAKEN)
    );
    let pending = h
        .send(A, "human", READER, SessionStrategy::Auto, "still pending")
        .await;
    assert_eq!(h.row(&pending).delivered_at, None);
    h.drain().await;
    assert!(h.runtime.calls.lock().unwrap().is_empty());
    let old = Arc::downgrade(&h.state);
    drop(h);
    assert!(old.upgrade().is_none());

    // Reopen the same disk database with a new Hub and empty in-memory inbox.
    let h = Hub::attach(
        FlockStore::open(dir.path()).unwrap(),
        HarnessKind::DshDesktop,
    );
    let recovered = h.state.store.recover_deliveries_on_boot().unwrap();
    assert_eq!(recovered.len(), 1);
    assert_eq!(recovered[0].id, pending.id);
    assert_eq!(recovered[0].message_id, pending.message_id);
    assert_eq!(recovered[0].target_peer, READER);
    assert_eq!(h.row(&taken), claimed);
    let first = pull(&h).await;
    let second = pull(&h).await;
    for (page, count) in [(&first, 1), (&second, 0)] {
        assert_eq!(hits(page, &pending.message_id), count);
        assert_eq!(hits(page, &taken.message_id), 0);
    }
    assert_eq!(h.row(&taken), claimed);
    let restored = h.row(&pending);
    assert_eq!(restored.status, claimed.status);
    assert_eq!(restored.wait_reason, claimed.wait_reason);
    assert_eq!(restored.attempts, 1);
    h.drain().await;
    assert!(h.runtime.calls.lock().unwrap().is_empty());
}
