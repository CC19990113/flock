//! Local queue reproductions. No worker runs until the test explicitly ticks the Hub.
use flock_core::{
    AdapterCapabilities, AdapterDispatchOutcome, AdapterDispatchRequest, AdapterRoutingContext,
    ChatMessage, DeliveryRecord, DeliveryStatus, DispatchPreference, FlockError, HarnessKind,
    HarnessRuntimeAdapter, PeerEndpoint, PeerPermissions, PeerProfile, Result, SendMessageRequest,
    SessionFilter, SessionRef, SessionStrategy, TargetRoute, WsUiEvent,
};
use flock_hub::{
    HubState, build_router,
    queue::{run_queue_tick, validate_and_enqueue},
};
use flock_store::FlockStore;
use futures_util::FutureExt;
use rusqlite::{Connection, OpenFlags};
use serde_json::{Value, json};
use std::{
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::{
    sync::{Notify, Semaphore, broadcast},
    time::timeout,
};

const LIMIT: Duration = Duration::from_secs(5);
const A: &str = "room-a";
const B: &str = "room-b";

// The adapter is the only simulated boundary. A permit releases one attempt.
struct Runtime {
    calls: Mutex<Vec<AdapterDispatchRequest>>,
    entered: Notify,
    permits: Semaphore,
    executed: Mutex<Vec<String>>,
    reply: bool,
    fail_beta: bool,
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
    async fn can_push_inbound(&self, _: &PeerProfile) -> bool {
        true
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
    async fn can_resume_session(&self, _: &PeerProfile, _: &str) -> bool {
        true
    }
    async fn dispatch(&self, req: AdapterDispatchRequest) -> Result<AdapterDispatchOutcome> {
        self.calls.lock().unwrap().push(req.clone());
        self.entered.notify_one();
        self.permits.acquire().await.unwrap().forget();
        if self.fail_beta && req.peer.id == "beta" {
            return Err(FlockError::Internal("beta unreachable".into()));
        }
        self.executed.lock().unwrap().push(req.peer.id);
        let header = format!(
            "[Flock room={} channel_id=main label=\"Main\"]\n",
            req.room_id
        );
        let input = req.messages[0]
            .content
            .strip_prefix(&header)
            .expect("main channel envelope");
        Ok(AdapterDispatchOutcome {
            actual_session_id: if req.is_new_session {
                format!("created-{input}")
            } else {
                req.session_key
            },
            delivered: true,
            channel: "app".into(),
            defer_reason: None,
            direct_reply: self.reply.then(|| format!("answer-{input}")),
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
    fn new(reply: bool, fail_beta: bool) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let mut state = HubState::new(FlockStore::open(dir.path()).unwrap());
        let runtime = Arc::new(Runtime {
            calls: Mutex::default(),
            entered: Notify::new(),
            permits: Semaphore::new(0),
            executed: Mutex::default(),
            reply,
            fail_beta,
        });
        Arc::get_mut(&mut state)
            .unwrap()
            .runtime_adapters
            .insert(runtime.kind(), runtime.clone());
        for id in ["alpha", "beta"] {
            state
                .store
                .upsert_peer(&PeerProfile {
                    id: id.into(),
                    display_name: id.into(),
                    aliases: vec![],
                    harness_kind: runtime.kind(),
                    capabilities: vec![],
                    description: String::new(),
                    endpoint: PeerEndpoint::Local,
                    permissions: PeerPermissions {
                        debounce_ms: 0,
                        max_retries: 1,
                        dispatch_preference: DispatchPreference::CliOnly,
                        ..Default::default()
                    },
                })
                .unwrap();
        }
        for room in [A, B] {
            state.store.ensure_room(Some(room), None).unwrap();
            state
                .store
                .add_room_members(room, &["alpha".into(), "beta".into()])
                .unwrap();
        }
        Self {
            state,
            runtime,
            dir,
        }
    }

    async fn enqueue(&self, req: SendMessageRequest) -> DeliveryRecord {
        let mut sent = validate_and_enqueue(&self.state, req).await.unwrap();
        assert_eq!(sent.deliveries.len(), 1);
        sent.deliveries.remove(0)
    }

    fn messages(&self, room: &str) -> Vec<ChatMessage> {
        self.state.store.list_room_messages(room, 20).unwrap()
    }

    fn rows(&self) -> Vec<DeliveryRecord> {
        self.state.store.list_deliveries(None, 20).unwrap()
    }

    fn calls(&self) -> Vec<AdapterDispatchRequest> {
        self.runtime.calls.lock().unwrap().clone()
    }

    fn woke_queue(&self) -> bool {
        self.state.queue_notify.notified().now_or_never().is_some()
    }

    async fn tick(&self) {
        timeout(LIMIT, run_queue_tick(&self.state))
            .await
            .unwrap()
            .unwrap();
    }

    async fn wait_for_calls(&self, n: usize) {
        timeout(LIMIT, async {
            while self.runtime.calls.lock().unwrap().len() < n {
                self.runtime.entered.notified().await;
            }
        })
        .await
        .expect("adapter entry barrier");
    }

    async fn finish(&self) {
        let mut events = self.state.ui_tx.subscribe();
        self.runtime.permits.add_permits(self.rows().len());
        timeout(LIMIT, async {
            while self
                .rows()
                .iter()
                .any(|d| d.status == DeliveryStatus::Dispatched)
            {
                events.recv().await.unwrap();
            }
        })
        .await
        .expect("terminal delivery barrier");
        assert!(
            self.rows()
                .iter()
                .all(|d| matches!(d.status, DeliveryStatus::Delivered | DeliveryStatus::Failed))
        );
    }
}

fn route(peer: &str, session_strategy: SessionStrategy) -> TargetRoute {
    TargetRoute {
        peer_id: peer.into(),
        session_strategy,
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

fn request(room: &str, targets: Vec<TargetRoute>, content: &str) -> SendMessageRequest {
    SendMessageRequest {
        from_peer: Some("human".into()),
        from_session: None,
        room_id: Some(room.into()),
        room_title: None,
        targets,
        content: content.into(),
        reply_to: None,
        attachments: None,
    }
}

fn assert_round_trip(h: &Hub, d: &DeliveryRecord, input: &str, session: &str) {
    let calls = h.calls();
    let matching: Vec<_> = calls
        .iter()
        .filter(|req| req.messages.iter().any(|m| m.id == d.message_id))
        .collect();
    assert_eq!(matching.len(), 1);
    let call = matching[0];
    assert_eq!(call.peer.id, "beta");
    assert_eq!(call.room_id, d.room_id);
    assert_eq!(call.messages.len(), 1);
    assert_eq!(call.messages[0].room_id, d.room_id);
    assert_eq!(
        call.messages[0].content,
        format!(
            "[Flock room={} channel_id=main label=\"Main\"]\n{input}",
            d.room_id
        )
    );
    assert_eq!(call.strategy, d.session_strategy);
    let done = h.state.store.get_delivery(&d.id).unwrap().unwrap();
    assert_eq!(done.status, DeliveryStatus::Delivered);
    assert_eq!(done.attempts, 1);
    assert_eq!(done.target_session.as_deref(), Some(session));
    let replies: Vec<_> = [A, B]
        .into_iter()
        .flat_map(|r| h.messages(r))
        .filter(|m| m.reply_to.as_deref() == Some(&d.message_id))
        .collect();
    assert_eq!(replies.len(), 1);
    let reply = &replies[0];
    assert_eq!(reply.room_id, d.room_id);
    assert_eq!(reply.from_peer, "beta");
    assert_eq!(reply.from_session.as_deref(), Some(session));
    assert_eq!(reply.content, format!("answer-{input}"));
}

#[tokio::test]
async fn rc01_existing_session_serializes_rooms_and_returns_each_reply() {
    for second_room in [A, B] {
        let h = Hub::new(true, false);
        let send = |room, text| request(room, vec![existing("beta", "shared")], text);
        let first = h.enqueue(send(A, "first")).await;
        let second = h.enqueue(send(second_room, "second")).await;
        h.tick().await;
        h.wait_for_calls(1).await;
        // A second tick while the first call is blocked must not reenter this session.
        h.tick().await;
        tokio::task::yield_now().await;
        assert_eq!(h.calls().len(), 1);
        h.finish().await;
        let calls = h.calls();
        assert!(
            calls
                .iter()
                .all(|c| !c.is_new_session && c.session_key == "shared")
        );
        // The room does not merge two independent request/return identities.
        assert_eq!(calls.len(), 2);
        assert_round_trip(&h, &first, "first", "shared");
        assert_round_trip(&h, &second, "second", "shared");
    }
}

#[tokio::test]
async fn rc01_independent_new_sessions_preserve_each_cwd_and_reply() {
    for second_dir in ["one", "two"] {
        let h = Hub::new(true, false);
        let cwd = |name: &str| h.dir.path().join(name).to_str().unwrap().to_owned();
        for name in ["one", "two"] {
            std::fs::create_dir(cwd(name)).unwrap();
        }
        let send = |name, text| {
            request(
                A,
                vec![route(
                    "beta",
                    SessionStrategy::New {
                        title: None,
                        cwd: Some(cwd(name)),
                    },
                )],
                text,
            )
        };
        let first = h.enqueue(send("one", "first")).await;
        let second = h.enqueue(send(second_dir, "second")).await;
        h.tick().await;
        h.finish().await;
        let calls = h.calls();
        assert_eq!(calls.len(), 2);
        assert!(calls.iter().all(|c| c.is_new_session));
        assert_ne!(calls[0].session_key, calls[1].session_key);
        for (d, name, text) in [(&first, "one", "first"), (&second, second_dir, "second")] {
            assert_eq!(
                d.session_strategy,
                SessionStrategy::New {
                    title: None,
                    cwd: Some(cwd(name)),
                }
            );
            assert_round_trip(&h, d, text, &format!("created-{text}"));
        }
    }
}

#[derive(Clone, Copy)]
enum Entry {
    Http,
    Mcp,
}

// Both entry points must reach the actual send handler. Only a parent-specific
// rejection counts as a negative result, never a transport or setup failure.
async fn send_reply(entry: Entry, base: &str, parent: &str) -> bool {
    let client = reqwest::Client::builder()
        .no_proxy()
        .timeout(LIMIT)
        .build()
        .unwrap();
    let mut req = request(
        A,
        vec![route(
            "beta",
            SessionStrategy::New {
                title: None,
                cwd: None,
            },
        )],
        "follow-up",
    );
    req.from_peer = Some("alpha".into());
    req.reply_to = Some(parent.into());
    if matches!(entry, Entry::Http) {
        let response = client
            .post(format!("{base}/api/v1/rooms/{A}/messages"))
            .header("x-flock-peer", "alpha")
            .json(&req)
            .send()
            .await
            .unwrap();
        let status = response.status();
        if status.is_success() {
            return true;
        }
        assert!(
            status.is_client_error() && response.text().await.unwrap().contains("reply_to"),
            "unexpected HTTP rejection ({status})"
        );
        return false;
    }

    let post = || {
        client
            .post(format!("{base}/mcp?peer=alpha"))
            .header("Accept", "application/json, text/event-stream")
    };
    let init = post()
        .json(&json!({
            "jsonrpc":"2.0", "id":1, "method":"initialize",
            "params":{"protocolVersion":"2025-03-26","capabilities":{},
                "clientInfo":{"name":"routing-tests","version":"1"}}
        }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();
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
        .json(&json!({
            "jsonrpc":"2.0", "id":2, "method":"tools/call",
            "params":{"name":"flock_send","arguments":{
                "room_id":A, "targets":req.targets, "content":req.content, "reply_to":parent
            }}
        }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .text()
        .await
        .unwrap();
    let rpc: Value = serde_json::from_str(&body).unwrap_or_else(|_| {
        body.lines()
            .filter_map(|line| line.strip_prefix("data:"))
            .filter_map(|s| serde_json::from_str::<Value>(s.trim()).ok())
            .find(|v| v["id"] == 2)
            .expect("missing MCP send response")
    });
    assert_eq!(rpc["id"], 2);
    if !rpc["error"].is_null() || rpc["result"]["isError"] == true {
        assert!(
            rpc.to_string().contains("reply_to"),
            "unexpected MCP rejection"
        );
        return false;
    }
    assert!(rpc["result"]["content"].is_array());
    true
}

fn publications(events: &mut broadcast::Receiver<WsUiEvent>) -> (usize, usize, usize) {
    let mut counts = (0, 0, 0);
    loop {
        match events.try_recv() {
            Ok(WsUiEvent::MessageCreated(_)) => counts.0 += 1,
            Ok(WsUiEvent::DeliveryUpdated(_)) => counts.1 += 1,
            Ok(WsUiEvent::RoomUpdated(_)) => counts.2 += 1,
            Ok(_) => {}
            Err(broadcast::error::TryRecvError::Empty) => return counts,
            Err(_) => panic!("lost UI events"),
        }
    }
}

async fn check_reply_scope(entry: Entry) {
    for foreign in [false, true] {
        let h = Hub::new(false, false);
        // Human recipients leave no adapter work or outstanding queue notification.
        let mut parents = Vec::new();
        for (room, sid) in [(A, "window-a"), (B, "window-b")] {
            let mut req = request(room, vec![route("human", SessionStrategy::Auto)], "parent");
            req.from_peer = Some("beta".into());
            req.from_session = Some(sid.into());
            let d = h.enqueue(req).await;
            assert_eq!(d.status, DeliveryStatus::Delivered);
            assert_eq!(h.messages(room)[0].from_session.as_deref(), Some(sid));
            parents.push(d.message_id);
        }
        let socket = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", socket.local_addr().unwrap());
        let app = build_router(h.state.clone())
            .into_make_service_with_connect_info::<std::net::SocketAddr>();
        let server = tokio::spawn(async move { axum::serve(socket, app).await.unwrap() });
        let bindings = || {
            [A, B].map(|room| {
                (
                    h.state.store.get_room(room).unwrap().unwrap().peer_sessions,
                    h.state.latest_active_room_peer_session(room, "beta"),
                )
            })
        };
        let before = (h.messages(A), h.messages(B), h.rows(), bindings());
        let mut events = h.state.ui_tx.subscribe();
        assert!(!h.woke_queue());
        let accepted = send_reply(entry, &base, &parents[usize::from(foreign)]).await;
        server.abort();
        let _ = server.await;
        let notices = publications(&mut events);
        let woke = h.woke_queue();
        h.tick().await;
        h.finish().await;
        assert_eq!(accepted, !foreign);
        if foreign {
            assert_eq!((h.messages(A), h.messages(B), h.rows(), bindings()), before);
            assert_eq!(notices, (0, 0, 0));
            assert!(!woke);
            assert!(h.calls().is_empty());
        } else {
            assert!(woke);
            assert_eq!((notices.0, notices.1), (1, 1));
            assert_eq!(h.messages(B), before.1);
            assert_eq!(h.messages(A).len(), 2);
            assert_eq!(h.rows().len(), 3);
            let calls = h.calls();
            assert_eq!(calls.len(), 1);
            let call = &calls[0];
            assert_eq!(call.room_id, A);
            assert_eq!(call.peer.id, "beta");
            assert_eq!(call.session_key, "window-a");
            assert_eq!(call.messages.len(), 1);
            let m = &call.messages[0];
            assert_eq!(m.from_peer, "alpha");
            assert_eq!(m.reply_to.as_deref(), Some(parents[0].as_str()));
            let d = h.rows().into_iter().find(|d| d.message_id == m.id).unwrap();
            assert_eq!(d.target_session.as_deref(), Some("window-a"));
            assert_eq!(d.status, DeliveryStatus::Delivered);
            assert_eq!(d.attempts, 1);
        }
    }
}

#[tokio::test]
async fn rc06_http_rejects_foreign_parent_before_routing() {
    check_reply_scope(Entry::Http).await;
}

#[tokio::test]
async fn rc06_mcp_rejects_foreign_parent_before_routing() {
    check_reply_scope(Entry::Mcp).await;
}

fn fanout() -> SendMessageRequest {
    request(
        A,
        vec![existing("alpha", "one"), existing("beta", "two")],
        "fanout",
    )
}

// Reopen the temporary database independently so uncommitted rows cannot count.
fn committed(h: &Hub) -> (usize, usize) {
    let db = Connection::open_with_flags(
        h.dir.path().join("flock.db"),
        OpenFlags::SQLITE_OPEN_READ_ONLY,
    )
    .unwrap();
    db.query_row(
        "SELECT (SELECT count(*) FROM messages WHERE room_id=?1),
                (SELECT count(*) FROM deliveries WHERE room_id=?1)",
        [A],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )
    .unwrap()
}

async fn check_committed_fanout(fail_beta: bool) {
    let h = Hub::new(false, fail_beta);
    let mut events = h.state.ui_tx.subscribe();
    assert!(!h.woke_queue());
    let sent = validate_and_enqueue(&h.state, fanout()).await.unwrap();
    assert_eq!(committed(&h), (1, 2));
    assert!(h.woke_queue());
    let notices = publications(&mut events);
    assert_eq!((notices.0, notices.1), (1, 2));
    assert_eq!(sent.deliveries.len(), 2);
    assert!(
        sent.deliveries
            .iter()
            .all(|d| d.status == DeliveryStatus::Queued)
    );
    assert!(h.calls().is_empty());

    h.tick().await;
    h.wait_for_calls(2).await;
    assert!(h.runtime.executed.lock().unwrap().is_empty());
    assert!(
        h.rows()
            .iter()
            .all(|d| d.status == DeliveryStatus::Dispatched)
    );
    h.finish().await;
    h.tick().await;
    assert_eq!(committed(&h), (1, 2));
    let calls = h.calls();
    assert_eq!(calls.len(), 2);
    for (peer, session) in [("alpha", "one"), ("beta", "two")] {
        let failed = fail_beta && peer == "beta";
        let d = h
            .rows()
            .into_iter()
            .find(|d| d.target_peer == peer)
            .unwrap();
        assert_eq!(d.message_id, sent.message_id);
        assert_eq!(d.attempts, 1);
        if failed {
            assert_eq!(d.status, DeliveryStatus::Failed);
            assert!(d.last_error.unwrap().contains("beta unreachable"));
        } else {
            assert_eq!(d.status, DeliveryStatus::Delivered);
            assert!(d.last_error.is_none());
        }
        let call = calls.iter().find(|c| c.peer.id == peer).unwrap();
        assert_eq!(call.session_key, session);
        assert_eq!(call.messages.len(), 1);
        assert_eq!(call.messages[0].id, sent.message_id);
        let executed = h.runtime.executed.lock().unwrap();
        assert_eq!(
            executed.iter().filter(|id| *id == peer).count(),
            usize::from(!failed)
        );
    }
}

#[tokio::test]
async fn rc13_second_insert_failure_must_leave_no_publication_or_work() {
    check_committed_fanout(false).await;
    let h = Hub::new(false, false);
    // Install only the fault. All message and delivery writes go through the Hub.
    Connection::open(h.dir.path().join("flock.db"))
        .unwrap()
        .execute_batch(
            "CREATE TRIGGER fail_second BEFORE INSERT ON deliveries
         WHEN (SELECT count(*) FROM deliveries WHERE message_id=NEW.message_id)=1
         BEGIN SELECT RAISE(ABORT, 'second delivery write failed'); END;",
        )
        .unwrap();
    let mut events = h.state.ui_tx.subscribe();
    assert!(!h.woke_queue());
    let error = validate_and_enqueue(&h.state, fanout()).await.unwrap_err();
    assert!(
        matches!(error, FlockError::Storage(ref reason)
        if reason.contains("second delivery write failed")),
        "second INSERT was not exercised"
    );

    // Capture publication independently of any events caused by the subsequent tick.
    let rows = committed(&h);
    let notices = publications(&mut events);
    let woke = h.woke_queue();
    h.tick().await;
    h.finish().await;
    let attempts: Vec<_> = h.calls().into_iter().map(|c| c.peer.id).collect();
    let executed = h.runtime.executed.lock().unwrap().clone();
    assert_eq!(
        (rows, notices, woke, attempts, executed),
        ((0, 0), (0, 0, 0), false, vec![], vec![]),
        "aborted send: (messages, deliveries), UI events, queue wake, attempts, executions"
    );
}

#[tokio::test]
async fn rc13_dispatch_failure_keeps_both_committed_target_results() {
    check_committed_fanout(true).await;
}
