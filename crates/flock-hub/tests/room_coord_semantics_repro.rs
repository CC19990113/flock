//! Reproduce room semantics through the public send, history and wait entry points.
//! Only the external runtime is simulated. Each case has a fresh store and router.
use axum::{
    Json,
    extract::{Extension, Path, State},
    http::HeaderMap,
};
use flock_core::{
    AdapterCapabilities, AdapterDispatchOutcome, AdapterDispatchRequest, AdapterRoutingContext,
    DeliveryRecord, DeliveryStatus, DispatchPreference, FlockError, HarnessKind,
    HarnessRuntimeAdapter, PeerEndpoint, PeerPermissions, PeerProfile, RunState, SendMessageRequest,
    SendMessageResponse, SessionFilter, SessionRef, SessionStrategy, TargetRoute, now_unix_secs,
};
use flock_hub::{
    HubState,
    auth::AuthRole,
    build_router,
    queue::run_queue_tick,
    routes::{post_message, post_room_message},
};
use flock_store::FlockStore;
use serde_json::{Value, json};
use std::{
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::{sync::Notify, task::JoinHandle, time::timeout};

const LIMIT: Duration = Duration::from_secs(8);
const FINAL: &str = "Review complete";
const AUTHOR: &str = "claude";
const CODEX: &str = "chatgpt";
const THIRD: &str = "reader";

#[derive(Default)]
struct Runtime {
    calls: Mutex<Vec<AdapterDispatchRequest>>,
    entered: Notify,
    resume: Notify,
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
    async fn list_sessions(
        &self,
        _: &PeerProfile,
        _: &SessionFilter,
    ) -> flock_core::Result<Vec<SessionRef>> {
        Ok(vec![])
    }
    async fn resolve_auto_session(
        &self,
        _: &PeerProfile,
        _: &AdapterRoutingContext,
    ) -> flock_core::Result<Option<String>> {
        Ok(None)
    }
    async fn refresh_session_states(
        &self,
        _: &PeerProfile,
        _: &[String],
    ) -> flock_core::Result<Vec<SessionRef>> {
        Ok(vec![])
    }
    async fn is_session_idle(&self, _: &PeerProfile, _: &str) -> flock_core::Result<bool> {
        Ok(true)
    }
    async fn dispatch(
        &self,
        req: AdapterDispatchRequest,
    ) -> flock_core::Result<AdapterDispatchOutcome> {
        let session = req.session_key.clone();
        let summarize = req.peer.id == AUTHOR;
        self.calls.lock().unwrap().push(req);
        if summarize {
            self.entered.notify_one();
            timeout(LIMIT, self.resume.notified())
                .await
                .expect("missing CLI release");
        }
        Ok(AdapterDispatchOutcome {
            actual_session_id: session,
            delivered: true,
            channel: "cli".into(),
            defer_reason: None,
            direct_reply: summarize.then(|| FINAL.into()),
            token_usage: None,
        })
    }
}

struct Hub {
    state: Arc<HubState>,
    runtime: Arc<Runtime>,
    room: String,
    base: String,
    client: reqwest::Client,
    server: JoinHandle<()>,
}

impl Drop for Hub {
    fn drop(&mut self) {
        self.server.abort();
    }
}

fn sid(peer: &str) -> String {
    format!("work-{peer}")
}

impl Hub {
    async fn new() -> Self {
        let mut state = HubState::new(FlockStore::open_in_memory().unwrap());
        let runtime = Arc::new(Runtime::default());
        Arc::get_mut(&mut state)
            .unwrap()
            .runtime_adapters
            .insert(runtime.kind(), runtime.clone());
        let members = [AUTHOR, CODEX, THIRD].map(str::to_owned);
        for peer in &members {
            state
                .store
                .upsert_peer(&PeerProfile {
                    id: peer.clone(),
                    display_name: peer.clone(),
                    aliases: vec![],
                    harness_kind: runtime.kind(),
                    capabilities: vec![],
                    description: String::new(),
                    endpoint: PeerEndpoint::Local,
                    permissions: PeerPermissions {
                        debounce_ms: 0,
                        dispatch_preference: DispatchPreference::CliOnly,
                        ..Default::default()
                    },
                })
                .unwrap();
            state
                .store
                .upsert_session(&SessionRef {
                    peer_id: peer.clone(),
                    session_id: sid(peer),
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
        let room = state
            .store
            .create_room(None, &members, None, None)
            .unwrap()
            .id;
        let socket = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", socket.local_addr().unwrap());
        let app = build_router(state.clone())
            .into_make_service_with_connect_info::<std::net::SocketAddr>();
        let server = tokio::spawn(async move { axum::serve(socket, app).await.unwrap() });
        let client = reqwest::Client::builder()
            .no_proxy()
            .timeout(LIMIT)
            .build()
            .unwrap();
        Self {
            state,
            runtime,
            room,
            base,
            client,
            server,
        }
    }

    fn request(&self, target: &str, content: &str) -> SendMessageRequest {
        let session_strategy = if target == "human" {
            SessionStrategy::Auto
        } else {
            SessionStrategy::Existing {
                session_id: sid(target),
                fallback_to_new: false,
            }
        };
        SendMessageRequest {
            room_id: Some(self.room.clone()),
            room_title: None,
            from_peer: None,
            from_session: None,
            targets: vec![TargetRoute {
                peer_id: target.into(),
                session_strategy,
                model: None,
            }],
            content: content.into(),
            attachments: None,
            reply_to: None,
        }
    }

    async fn admin(&self, req: SendMessageRequest) -> flock_core::Result<SendMessageResponse> {
        post_room_message(
            Path(self.room.clone()),
            State(self.state.clone()),
            Extension(AuthRole::Admin),
            HeaderMap::new(),
            Json(req),
        )
        .await
        .map(|Json(sent)| sent)
        .map_err(|e| e.0)
    }

    async fn human(&self, target: &str, content: &str) -> SendMessageResponse {
        let mut req = self.request(target, content);
        req.from_peer = Some("human".into());
        self.admin(req).await.unwrap()
    }

    async fn get(&self, suffix: &str) -> Value {
        self.client
            .get(format!("{}/api/v1/rooms/{}/{suffix}", self.base, self.room))
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .json()
            .await
            .unwrap()
    }

    // Only a tool-level rejection can satisfy a negative case. Transport and JSON
    // failures must fail the test independently, including unrelated SSE events.
    async fn mcp(&self, peer: Option<&str>, name: &str, args: Value) -> Result<Value, String> {
        let mut url = format!("{}/mcp", self.base);
        if let Some(peer) = peer {
            url.push_str(&format!("?peer={peer}"));
        }
        let post = || {
            self.client
                .post(&url)
                .header("Accept", "application/json, text/event-stream")
        };
        let init = post()
            .json(&json!({
                "jsonrpc": "2.0", "id": 1, "method": "initialize",
                "params": {
                    "protocolVersion": "2025-03-26", "capabilities": {},
                    "clientInfo": {"name": "room-semantics", "version": "1"}
                }
            }))
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap();
        let session = init.headers().get("mcp-session-id").unwrap().clone();
        init.bytes().await.unwrap();
        let call = || post().header("Mcp-Session-Id", session.clone());
        call()
            .json(&json!({"jsonrpc": "2.0", "method": "notifications/initialized"}))
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap();
        let body = call()
            .json(&json!({
                "jsonrpc": "2.0", "id": 2, "method": "tools/call",
                "params": {"name": name, "arguments": args}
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
                .filter_map(|line| serde_json::from_str::<Value>(line.trim()).ok())
                .find(|response| response["id"] == 2)
                .expect("missing tools/call response")
        });
        assert_eq!(rpc["id"], 2);
        if let Some(error) = rpc.get("error") {
            return Err(error["message"].as_str().unwrap().to_owned());
        }
        let text = rpc["result"]["content"][0]["text"].as_str().unwrap();
        if rpc["result"]["isError"] == true {
            return Err(text.to_owned());
        }
        Ok(serde_json::from_str(text).unwrap())
    }

    async fn send(
        &self,
        peer: Option<&str>,
        req: &SendMessageRequest,
    ) -> Result<SendMessageResponse, String> {
        let result = self.mcp(peer, "flock_send", json!(req)).await?;
        Ok(serde_json::from_value(result).unwrap())
    }

    fn deliveries(&self) -> Vec<DeliveryRecord> {
        self.state.store.list_deliveries(None, 50).unwrap()
    }

    async fn tick(&self) {
        timeout(LIMIT, run_queue_tick(&self.state))
            .await
            .unwrap()
            .unwrap();
    }

    async fn delivered(&self, id: &str) {
        timeout(LIMIT, async {
            loop {
                let d = self.state.store.get_delivery(id).unwrap().unwrap();
                if d.status == DeliveryStatus::Delivered {
                    break;
                }
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("delivery did not complete");
    }
}

#[derive(Clone, Copy)]
enum DuringTurn {
    Nothing,
    ExplicitFinal,
    AskCodex,
    AskCodexWithParent,
}

async fn final_counts(action: DuringTurn) -> (usize, usize) {
    let h = Hub::new().await;
    let root = h.human(AUTHOR, "Summarize the review").await;
    h.tick().await;
    timeout(LIMIT, h.runtime.entered.notified()).await.unwrap();

    // Insert the tool call strictly inside the native turn, regardless of clock granularity.
    let mut expected_calls = vec![(AUTHOR.to_owned(), root.message_id.clone())];
    if !matches!(action, DuringTurn::Nothing) {
        let (target, text) = match action {
            DuringTurn::ExplicitFinal => ("human", FINAL),
            _ => (CODEX, "Can you check this?"),
        };
        let mut req = h.request(target, text);
        req.from_session = Some(sid(AUTHOR));
        if !matches!(action, DuringTurn::AskCodex) {
            req.reply_to = Some(root.message_id.clone());
        }
        let sent = h.send(Some(AUTHOR), &req).await.unwrap();
        assert_eq!(sent.deliveries.len(), 1);
        assert_eq!(sent.deliveries[0].target_peer, target);
        if target == CODEX {
            expected_calls.push((CODEX.to_owned(), sent.message_id));
            h.tick().await;
            h.delivered(&sent.deliveries[0].id).await;
        } else {
            assert_eq!(sent.deliveries[0].status, DeliveryStatus::Delivered);
        }
    }
    h.runtime.resume.notify_one();
    h.delivered(&root.deliveries[0].id).await;
    let calls: Vec<_> = h
        .runtime
        .calls
        .lock()
        .unwrap()
        .iter()
        .map(|call| (call.peer.id.clone(), call.messages[0].id.clone()))
        .collect();
    assert_eq!(calls, expected_calls);

    let history = h.get("messages").await;
    // Human observes the room after sending the request. Supplying exclude_peer
    // would register a peer waiter and apply its session and ACK eligibility.
    let wait = h
        .get(&format!(
            "wait?after_message_id={}&timeout_secs=1",
            root.message_id
        ))
        .await;
    let finals = |view: &Value, key: &str| {
        view["messages"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|msg| msg["from_peer"] == AUTHOR && msg["content"] == FINAL)
            .map(|msg| {
                assert_eq!(msg["reply_to"], root.message_id);
                assert_eq!(msg["from_session"], sid(AUTHOR));
                msg[key].as_str().unwrap().to_owned()
            })
            .collect::<Vec<_>>()
    };
    let saved = finals(&history, "id");
    let seen = finals(&wait, "message_id");
    if saved.len() == 1 && seen.len() == 1 {
        assert_eq!(saved, seen);
    }
    (saved.len(), seen.len())
}

#[tokio::test]
async fn rc05_intermediate_question_does_not_replace_native_final_for_human() {
    use DuringTurn::*;
    let counts = [
        final_counts(Nothing).await,
        final_counts(ExplicitFinal).await,
        final_counts(AskCodex).await,
        final_counts(AskCodexWithParent).await,
    ];
    assert_eq!(
        counts,
        [(1, 1); 4],
        "RC-05 (history, room wait): native, explicit, question without/with parent"
    );
}

// Look for the actor and return destination independently of future field names.
// The author alone says who spoke, and does not specify who owes whom a response.
fn directions(view: &Value, id: &str, actor: &str) -> (bool, bool) {
    fn names(value: &Value, peer: &str) -> bool {
        match value {
            Value::String(s) => s == peer || *s == sid(peer),
            Value::Array(items) => items.iter().any(|v| names(v, peer)),
            Value::Object(fields) => fields.values().any(|v| names(v, peer)),
            _ => false,
        }
    }
    let msg = view["messages"]
        .as_array()
        .unwrap()
        .iter()
        .find(|m| m["id"] == id || m["message_id"] == id)
        .expect("observer missing question");
    assert_eq!(msg["from_peer"], AUTHOR);
    assert_eq!(msg["from_session"], sid(AUTHOR));
    let has_route = |peer: &str| {
        msg.as_object().unwrap().iter().any(|(key, value)| {
            !matches!(key.as_str(), "from_peer" | "from_session" | "content")
                && names(value, peer)
        })
    };
    (has_route(actor), has_route(AUTHOR))
}

async fn observe(actor: &str, observer: &str) -> [(bool, bool); 4] {
    let h = Hub::new().await;
    let mut anchor = h.request("human", "Starting review");
    anchor.from_session = Some(sid(AUTHOR));
    let cursor = h.send(Some(AUTHOR), &anchor).await.unwrap().message_id;
    let mut question = h.request(actor, "Which check failed?");
    question.from_session = Some(sid(AUTHOR));
    let sent = h.send(Some(AUTHOR), &question).await.unwrap();
    let [delivery] = sent.deliveries.as_slice() else {
        panic!("expected one actor")
    };
    assert_eq!(delivery.target_peer, actor);
    assert_eq!(delivery.status, DeliveryStatus::Queued);

    let history = h
        .mcp(
            Some(observer),
            "flock_room_history",
            json!({"room_id": h.room}),
        )
        .await
        .unwrap();
    let waited = h
        .mcp(
            Some(observer),
            "flock_wait_inbox",
            json!({
                "room_id": h.room, "after_message_id": cursor,
                "session_id": sid(observer), "timeout_secs": 1
            }),
        )
        .await
        .unwrap();
    assert_eq!(waited["peer_id"], observer);
    let http_history = h.get("messages").await;
    let http_wait = h
        .get(&format!(
            "wait?exclude_peer={observer}&session_id={}&after_message_id={cursor}&timeout_secs=1",
            sid(observer)
        ))
        .await;
    assert_eq!(
        h.state.store.get_delivery(&delivery.id).unwrap().unwrap(),
        *delivery,
        "observer must leave the actor's pending delivery untouched"
    );
    h.tick().await;
    h.delivered(&delivery.id).await;
    let calls = h.runtime.calls.lock().unwrap();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].peer.id, actor);
    assert_eq!(calls[0].session_key, sid(actor));
    assert_eq!(calls[0].messages.len(), 1);
    assert_eq!(calls[0].messages[0].id, sent.message_id);
    [history, waited, http_history, http_wait]
        .map(|v| directions(&v, &sent.message_id, actor))
}

#[tokio::test]
async fn rc07_observers_can_identify_actor_and_return_peer_without_claiming() {
    let views = [observe(CODEX, THIRD).await, observe(THIRD, CODEX).await];
    assert_eq!(
        views,
        [[(true, true); 4]; 2],
        "RC-07 (actor, return peer) for both assignments: MCP history/wait, HTTP history/wait"
    );
}

async fn check_rejected(h: &Hub, rejected: bool) {
    // Exercise any erroneously enqueued work before recording all side effects.
    h.tick().await;
    let deliveries = h.deliveries();
    for d in &deliveries {
        h.delivered(&d.id).await;
    }
    let history = h.get("messages").await;
    let senders: Vec<_> = history["messages"]
        .as_array()
        .unwrap()
        .iter()
        .map(|m| (m["from_peer"].as_str().unwrap(), m["from_session"].as_str()))
        .collect();
    let executions = h.runtime.calls.lock().unwrap().len();
    assert_eq!(
        (rejected, senders, deliveries.len(), executions),
        (true, vec![], 0, 0),
        "RC-08 (rejected, stored sender/session, deliveries, executions)"
    );
}

#[tokio::test]
async fn rc08_missing_mcp_and_invalid_http_peer_rejected_but_known_senders_work() {
    let h = Hub::new().await;
    let mut req = h.request(THIRD, "Check this");
    let missing = h.send(None, &req).await;
    assert!(missing.as_ref().is_err_and(|e| e.contains("missing peer identity")));
    check_rejected(&h, missing.is_err()).await;

    for conflicting in [false, true] {
        let mut headers = HeaderMap::new();
        let mut peer_req = req.clone();
        if conflicting {
            headers.insert("x-flock-peer", AUTHOR.parse().unwrap());
            peer_req.from_peer = Some(CODEX.into());
        }
        let result = post_message(
            State(h.state.clone()),
            Extension(AuthRole::Peer),
            headers,
            Json(peer_req),
        )
        .await;
        assert!(matches!(&result, Err(e) if matches!(e.0, FlockError::PermissionDenied(_))));
        check_rejected(&h, result.is_err()).await;
    }

    let human = h.human(THIRD, "Manual review").await;
    req.from_session = Some(sid(AUTHOR));
    let inferred = h.send(None, &req).await.unwrap();
    for (sent, peer, session) in [
        (human, "human", None),
        (inferred, AUTHOR, Some(sid(AUTHOR))),
    ] {
        let msg = h.state.store.get_message(&sent.message_id).unwrap().unwrap();
        assert_eq!(msg.from_peer, peer);
        assert_eq!(msg.from_session, session);
        assert_eq!(sent.deliveries.len(), 1);
        assert_eq!(sent.deliveries[0].target_peer, THIRD);
    }
}

#[tokio::test]
async fn rc08_http_unowned_session_must_not_become_human() {
    let h = Hub::new().await;
    let mut req = h.request(THIRD, "Session-originated review");
    req.from_session = Some("unowned-session".into());
    let result = h.admin(req).await;
    if let Err(error) = &result {
        assert!(matches!(
            error,
            FlockError::PermissionDenied(_) | FlockError::InvalidRequest(_)
        ));
    }
    check_rejected(&h, result.is_err()).await;
}

#[tokio::test]
async fn rc08_mcp_caller_with_another_peers_session_must_not_send() {
    let h = Hub::new().await;
    let mut req = h.request(THIRD, "Cross-session review");
    req.from_session = Some(sid(CODEX));
    let result = h.send(Some(AUTHOR), &req).await;
    if let Err(error) = &result {
        assert!(error.contains("session") || error.contains("identity"));
    }
    check_rejected(&h, result.is_err()).await;
}

#[tokio::test]
async fn rc09_same_ack_for_two_requests_survives_but_replay_has_no_effect() {
    let h = Hub::new().await;
    // Separate queue ticks and completed calls establish two independent turns.
    let one = h.human(CODEX, "Review one").await;
    h.tick().await;
    h.delivered(&one.deliveries[0].id).await;
    let r1 = one.message_id;
    let mut reply = h.request("human", "收到");
    reply.from_session = Some(sid(CODEX));
    reply.reply_to = Some(r1.clone());
    let first = h.send(Some(CODEX), &reply).await.unwrap();

    let two = h.human(CODEX, "Review two").await;
    h.tick().await;
    h.delivered(&two.deliveries[0].id).await;
    let r2 = two.message_id;
    assert_ne!(r1, r2);
    {
        let calls = h.runtime.calls.lock().unwrap();
        assert_eq!(calls.len(), 2);
        for (call, id) in calls.iter().zip([&r1, &r2]) {
            assert_eq!(call.peer.id, CODEX);
            assert_eq!(call.messages.len(), 1);
            assert_eq!(&call.messages[0].id, id);
        }
    }
    let mut second = reply.clone();
    second.reply_to = Some(r2.clone());
    let independent = h.send(Some(CODEX), &second).await;
    let before_replay = h.deliveries();
    let retry = h.send(Some(CODEX), &reply).await;
    let deliveries = h.deliveries();
    let history = h.get("messages").await;
    let answers: Vec<_> = history["messages"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|m| m["from_peer"] == CODEX && m["content"] == "收到")
        .collect();
    let human: Vec<_> = deliveries
        .iter()
        .filter(|d| d.target_peer == "human")
        .collect();
    for answer in &answers {
        assert_eq!(answer["from_session"], sid(CODEX));
        let delivered = human.iter().filter(|d| {
            answer["id"] == d.message_id && d.status == DeliveryStatus::Delivered
        });
        assert_eq!(delivered.count(), 1);
    }
    let count = |parent: &str| answers.iter().filter(|m| m["reply_to"] == parent).count();
    let outcome = |result: &Result<SendMessageResponse, String>| match result {
        Ok(_) => "accepted",
        Err(e) if e.contains("duplicate or echoed") => "echo",
        Err(_) => panic!("unexpected MCP rejection"),
    };
    let second_status = outcome(&independent);
    let retry_status = outcome(&retry);
    if let Ok(replayed) = retry {
        assert_eq!(replayed.message_id, first.message_id);
    }
    assert_eq!(before_replay, deliveries, "replay changed deliveries");
    assert_eq!(
        (second_status, count(&r1), count(&r2), answers.len(), human.len()),
        ("accepted", 1, 1, 2, 2),
        "RC-09 (R2 status, R1 count, R2 count, total, Human deliveries), R1 replay={retry_status}"
    );
}
