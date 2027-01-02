use flock_core::{
    AdapterCapabilities, AdapterDispatchOutcome, AdapterDispatchRequest, AdapterRoutingContext, ChatMessage,
    DeliveryRecord, DeliveryStatus, DispatchPreference, HarnessKind, HarnessRuntimeAdapter,
    PeerEndpoint, PeerPermissions, PeerProfile, Result, SendMessageRequest, SessionFilter,
    SessionRef, SessionStrategy, TargetRoute,
};
use flock_hub::queue::{run_queue_tick, validate_and_enqueue};
use tokio::sync::{mpsc, oneshot};
use tokio::time::{Duration, timeout};

use flock_hub::{HubState, build_router};
use flock_store::FlockStore;
use reqwest::{Client, StatusCode};
use serde_json::Value;
use std::sync::Arc;

async fn serve(state: Arc<HubState>) -> String {
    serve_task(state).await.0
}

async fn serve_task(state: Arc<HubState>) -> (String, tokio::task::JoinHandle<()>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}/api/v1", listener.local_addr().unwrap());
    let task = tokio::spawn(async move {
        let service =
            build_router(state).into_make_service_with_connect_info::<std::net::SocketAddr>();
        axum::serve(listener, service).await.unwrap();
    });
    (base, task)
}

async fn get(url: &str) -> Value {
    Client::new().get(url).send().await.unwrap()
        .error_for_status().unwrap().json().await.unwrap()
}

#[tokio::test]
async fn s03_history_pages_keep_tied_rows_in_order_and_validate_room_cursors() {
    let store = FlockStore::open_in_memory().unwrap();
    let room = store.create_room(None, &["alpha".into()], None, None).unwrap();
    let other = store.create_room(None, &["alpha".into()], None, None).unwrap();
    for i in 0..=505 {
        store.insert_message(&ChatMessage {
            id: format!("m{i}"),
            room_id: if i == 0 { other.id.clone() } else { room.id.clone() },
            from_peer: "human".into(),
            from_session: None,
            content: format!("message {i}"),
            reply_to: None,
            hop_count: 0,
            attachments: vec![],
            created_at: 42,
            token_usage: None,
        }).unwrap();
    }
    let base = serve(HubState::new(store)).await;
    let url = format!("{base}/rooms/{}/messages", room.id);
    for (query, first, count, more) in [
        ("", 406, 100, true),
        ("limit=0", 505, 1, true),
        ("limit=999", 6, 500, true),
        ("after_message_id=m1&limit=501", 2, 500, true),
        ("before_message_id=m505&limit=500", 5, 500, true),
        ("before_message_id=m5&limit=2", 3, 2, true),
        ("before_message_id=m3&limit=2", 1, 2, false),
        ("after_message_id=m503&limit=2", 504, 2, false),
        ("after_message_id=m505", 0, 0, false),
        ("before_message_id=m1", 0, 0, false),
    ] {
        let page = get(&format!("{url}?{query}")).await;
        assert_eq!(page["room"]["id"], room.id);
        assert_eq!(page["has_more"], more, "{query}");
        let messages = page["messages"].as_array().unwrap();
        assert_eq!(messages.len(), count, "{query}");
        for (i, message) in messages.iter().enumerate() {
            assert_eq!(message["id"], format!("m{}", first + i), "{query}");
            assert_eq!(message["room_id"], room.id);
        }
    }
    for invalid in [
        "after_message_id=m1&before_message_id=m2",
        "after_message_id=", "before_message_id=%20",
        "after_message_id=m0", "before_message_id=m0",
        "after_message_id=unknown", "before_message_id=unknown",
    ] {
        let response = reqwest::get(format!("{url}?{invalid}")).await.unwrap();
        assert_eq!(response.status(), StatusCode::BAD_REQUEST, "{invalid}");
    }
}

async fn set_enabled(base: &str, room_id: &str, enabled: bool) {
    let url = format!("{base}/rooms/{room_id}/ai-handoff");
    let result = Client::new().put(&url).json(&serde_json::json!({"enabled": enabled}))
        .send().await.unwrap().error_for_status().unwrap().json::<Value>().await.unwrap();
    assert_eq!(result["enabled"], enabled);
    assert_eq!(result["room_id"], room_id);
    assert_eq!(get(&url).await, result);
}

#[tokio::test]
async fn s04_only_an_admin_can_opt_in_one_room() {
    let store = FlockStore::open_in_memory().unwrap();
    let first = store.create_room(None, &["alpha".into()], None, None).unwrap();
    let second = store.create_room(None, &["alpha".into()], None, None).unwrap();
    let base = serve(HubState::new(store)).await;
    let url = format!("{base}/rooms/{}/ai-handoff", first.id);
    assert_eq!(get(&url).await["enabled"], false);
    let denied = Client::new().put(&url).header("x-flock-peer", "alpha")
        .json(&serde_json::json!({"enabled": true})).send().await.unwrap();
    assert_eq!(denied.status(), StatusCode::FORBIDDEN);
    assert_eq!(get(&url).await["enabled"], false);
    set_enabled(&base, &first.id, true).await;
    assert_eq!(get(&format!("{base}/rooms/{}/ai-handoff", second.id)).await["enabled"], false);
    set_enabled(&base, &first.id, false).await;
    let missing = reqwest::get(format!("{base}/rooms/missing/ai-handoff")).await.unwrap();
    assert_eq!(missing.status(), StatusCode::NOT_FOUND);
}

type Turn = (AdapterDispatchRequest, oneshot::Sender<String>);

struct LocalAdapter(mpsc::UnboundedSender<Turn>);

#[async_trait::async_trait]
impl HarnessRuntimeAdapter for LocalAdapter {
    fn kind(&self) -> HarnessKind { HarnessKind::Pi }
    fn capabilities(&self) -> AdapterCapabilities { AdapterCapabilities::default() }

    async fn is_online(&self, peer: &PeerProfile) -> bool { peer.id != "offline" }

    async fn list_sessions(&self, _: &PeerProfile, _: &SessionFilter) -> Result<Vec<SessionRef>> {
        Ok(vec![])
    }

    async fn resolve_auto_session(
        &self, _: &PeerProfile, _: &AdapterRoutingContext,
    ) -> Result<Option<String>> {
        Ok(None)
    }

    async fn refresh_session_states(&self, _: &PeerProfile, _: &[String]) -> Result<Vec<SessionRef>> {
        Ok(vec![])
    }

    async fn is_session_idle(&self, _: &PeerProfile, _: &str) -> Result<bool> {
        Ok(true)
    }

    async fn dispatch(&self, request: AdapterDispatchRequest) -> Result<AdapterDispatchOutcome> {
        let session = format!("session-{}", request.peer.id);
        let (tx, rx) = oneshot::channel();
        self.0.send((request, tx)).unwrap();
        Ok(AdapterDispatchOutcome {
            channel: "cli".into(),
            delivered: true,
            actual_session_id: session,
            direct_reply: Some(rx.await.unwrap()),
            defer_reason: None,
            token_usage: None,
        })
    }
}

struct RoomTest {
    state: Arc<HubState>,
    base: String,
    room: String,
    turns: mpsc::UnboundedReceiver<Turn>,
    server: tokio::task::JoinHandle<()>,
}

impl RoomTest {
    async fn new() -> Self {
        Self::with_store(FlockStore::open_in_memory().unwrap()).await
    }

    async fn with_store(store: FlockStore) -> Self {
        let members = ["alpha", "beta", "gamma", "offline", "cloud"].map(String::from);
        for id in &members {
            store.upsert_peer(&PeerProfile {
                id: id.clone(),
                display_name: id.clone(),
                aliases: if id == "beta" { vec!["reviewer".into()] } else { vec![] },
                harness_kind: HarnessKind::Pi,
                capabilities: vec![],
                description: String::new(),
                endpoint: if id == "cloud" {
                    PeerEndpoint::CloudPull { node_id: None, token_id: None }
                } else {
                    PeerEndpoint::Local
                },
                permissions: PeerPermissions {
                    debounce_ms: 0,
                    max_autonomous_hops: 6,
                    dispatch_preference: DispatchPreference::CliOnly,
                    ..Default::default()
                },
            }).unwrap();
        }
        let room = store.create_room(None, &members, None, None).unwrap().id;
        Self::launch(store, room).await
    }

    async fn launch(store: FlockStore, room: String) -> Self {
        let mut state = HubState::new(store);
        let (tx, turns) = mpsc::unbounded_channel();
        Arc::get_mut(&mut state)
            .unwrap()
            .runtime_adapters
            .insert(HarnessKind::Pi, Arc::new(LocalAdapter(tx)));
        let (base, server) = serve_task(state.clone()).await;
        Self {
            state,
            base,
            room,
            turns,
            server,
        }
    }

    async fn shutdown(self) -> String {
        self.server.abort();
        let _ = self.server.await;
        self.room
    }

    async fn send(&self, from: &str, target: &str, content: &str, parent: Option<&str>) -> DeliveryRecord {
        let response = validate_and_enqueue(&self.state, SendMessageRequest {
            room_id: Some(self.room.clone()),
            room_title: None,
            from_peer: Some(from.into()),
            from_session: (from != "human").then(|| format!("session-{from}")),
            content: content.into(),
            targets: vec![TargetRoute {
                peer_id: target.into(),
                session_strategy: SessionStrategy::Auto,
                model: None,
            }],
            reply_to: parent.map(String::from),
            attachments: None,
        }).await.unwrap();
        response.deliveries.into_iter().next().unwrap()
    }

    fn messages(&self) -> Vec<ChatMessage> {
        self.state.store.list_room_messages(&self.room, 100).unwrap()
    }

    fn deliveries(&self, message: &ChatMessage) -> Vec<DeliveryRecord> {
        self.state.store.list_deliveries_for_message(&message.id).unwrap()
    }

    async fn start(&mut self, delivery: &DeliveryRecord) -> oneshot::Sender<String> {
        let (request, tx) = timeout(Duration::from_secs(5), async {
            loop {
                run_queue_tick(&self.state).await.unwrap();
                tokio::select! {
                    Some(turn) = self.turns.recv() => break turn,
                    _ = tokio::time::sleep(Duration::from_millis(10)) => {}
                }
            }
        }).await.expect("queue did not dispatch");
        assert_eq!(request.peer.id, delivery.target_peer);
        assert_eq!(request.messages.len(), 1);
        assert_eq!(request.messages[0].id, delivery.message_id);
        if let Some(session) = delivery.target_session.as_ref() {
            assert_eq!(&request.session_key, session);
        }
        tx
    }

    async fn finish(&self, delivery: &DeliveryRecord, tx: oneshot::Sender<String>, body: &str) {
        tx.send(body.into()).unwrap();
        timeout(Duration::from_secs(5), async {
            loop {
                let row = self.state.store.get_delivery(&delivery.id).unwrap().unwrap();
                if row.status.is_terminal() {
                    assert_eq!(row.status, DeliveryStatus::Delivered);
                    break;
                }
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        }).await.expect("reply did not complete");
    }
}

#[tokio::test]
async fn s04_default_off_then_deduplicate_tool_and_body_per_target() {
    let mut hub = RoomTest::new().await;
    let old = hub.send("human", "alpha", "old", None).await;
    let tx = hub.start(&old).await;
    hub.finish(&old, tx, "@beta ignored").await;
    let old_reply = hub.messages().pop().unwrap();
    let visible = hub.deliveries(&old_reply);
    assert_eq!(visible.len(), 1);
    assert_eq!(visible[0].target_peer, "human");
    assert_eq!(visible[0].status, DeliveryStatus::Delivered);
    assert!(visible[0].delivered_at.is_some());
    assert_eq!(hub.messages().len(), 2);

    set_enabled(&hub.base, &hub.room, true).await;
    let root = hub.send("human", "alpha", "review", None).await;
    let tx = hub.start(&root).await;
    let tool = hub.send("alpha", "beta", "please review", Some(&root.message_id)).await;
    hub.finish(&root, tx, "@reviewer @beta @gamma @gamma @cloud @offline").await;
    let messages = hub.messages();
    let reply = messages.iter().find(|m| m.content.starts_with("@reviewer")).unwrap();
    assert_eq!(reply.reply_to.as_ref(), Some(&root.message_id));
    assert_eq!(reply.hop_count, 1);
    let targets = hub.deliveries(reply);
    assert_eq!(targets.len(), 1);
    assert_eq!(targets[0].target_peer, "gamma");
    assert_eq!(targets[0].status, DeliveryStatus::Queued);
    let pending = hub.state.store.list_pending_deliveries().unwrap();
    assert_eq!(pending.len(), 2);
    assert!(pending.iter().any(|d| d.id == tool.id));
}

#[tokio::test]
async fn t16_body_then_late_tool_same_turn_starts_beta_once() {
    let mut hub = RoomTest::new().await;
    set_enabled(&hub.base, &hub.room, true).await;
    let root = hub.send("human", "alpha", "review", None).await;
    let tx = hub.start(&root).await;
    hub.finish(&root, tx, "@reviewer please review").await;
    let body = hub.messages().pop().unwrap();
    let child = hub.deliveries(&body).pop().unwrap();
    let tool = hub.send("alpha", "beta", "late tool request", Some(&root.message_id)).await;
    let url = format!("{}/rooms/{}/messages", hub.base, hub.room);
    let replay: Value = Client::new().post(&url).json(&serde_json::json!({
        "from_peer":"alpha", "from_session":"session-alpha", "purpose":"handoff",
        "parent_message_id":root.message_id, "channel_peers":["alpha", "beta"],
        "content":"late cross-channel tool request", "targets":[{"peer_id":"beta"}]
    })).send().await.unwrap().error_for_status().unwrap().json().await.unwrap();
    assert_eq!(replay["message_id"], body.id);
    assert_eq!(replay["channel_id"], "main");
    assert_eq!(replay["deliveries"][0]["id"], child.id);
    assert!(replay["hints"][0].as_str().unwrap().contains(&body.id));
    assert!(replay["hints"][0].as_str().unwrap().contains("main"));
    assert_eq!(hub.state.store.list_room_channels(&hub.room).unwrap().len(), 1);
    let pending = hub.state.store.list_pending_deliveries().unwrap();
    assert_eq!(pending.len(), 1, "{pending:?}");
    assert_eq!(tool.id, child.id);
    let tx = hub.start(&child).await;
    hub.finish(&child, tx, "verified").await;
    let resumed = hub.deliveries(&hub.messages().pop().unwrap()).pop().unwrap();
    assert_eq!(resumed.target_peer, "alpha");
    let tx = hub.start(&resumed).await;
    hub.finish(&resumed, tx, "final").await;
    assert!(hub.state.store.list_pending_deliveries().unwrap().is_empty());
    assert_eq!(hub.deliveries(&hub.messages().pop().unwrap())[0].target_peer, "human");
}

#[tokio::test]
async fn t16_late_multi_target_tool_and_an_independent_topic() {
    let mut hub = RoomTest::new().await;
    set_enabled(&hub.base, &hub.room, true).await;
    let root = hub.send("human", "alpha", "review", None).await;
    let tx = hub.start(&root).await;
    let text = "@beta review";
    hub.finish(&root, tx, text).await;
    let url = format!("{}/rooms/{}/messages", hub.base, hub.room);
    let mut request = serde_json::json!({
        "from_peer":"alpha", "from_session":"session-alpha",
        "reply_to":root.message_id, "content":text,
        "targets":[{"peer_id":"beta"},{"peer_id":"gamma"}]
    });
    let client = Client::new();
    let sent: Value = client.post(&url).json(&request).send().await.unwrap()
        .error_for_status().unwrap().json().await.unwrap();
    assert_eq!(sent["deliveries"].as_array().unwrap().len(), 1);
    assert_eq!(sent["deliveries"][0]["target_peer"], "gamma");
    let pending = hub.state.store.list_pending_deliveries().unwrap();
    assert_eq!(pending.len(), 2);
    assert_eq!(pending.iter().filter(|d| d.target_peer == "beta").count(), 1);
    request["round_topic"] = serde_json::json!("other");
    request["targets"] = serde_json::json!([{"peer_id":"beta"}]);
    let other: Value = client.post(&url).json(&request).send().await.unwrap()
        .error_for_status().unwrap().json().await.unwrap();
    assert_eq!(other["deliveries"][0]["target_peer"], "beta");
    assert_eq!(hub.state.store.list_pending_deliveries().unwrap().len(), 3);
    let rounds = hub.state.store.list_room_rounds(&hub.room).unwrap();
    assert!(rounds.iter().any(|r| r.topic == "other"));
    // The guard still rejects another tool replay of this same operation.
    assert!(client.post(&url).json(&request).send().await.unwrap().status().is_client_error());
}

#[tokio::test]
async fn t16_resumed_coordinator_can_start_another_review_on_the_same_root() {
    let mut hub = RoomTest::new().await;
    set_enabled(&hub.base, &hub.room, true).await;
    let root = hub.send("human", "alpha", "check", None).await;
    let tx = hub.start(&root).await;
    hub.finish(&root, tx, "@beta first").await;
    let first = hub.deliveries(&hub.messages().pop().unwrap()).pop().unwrap();
    let tx = hub.start(&first).await;
    hub.finish(&first, tx, "one more check needed").await;
    let resumed = hub.deliveries(&hub.messages().pop().unwrap()).pop().unwrap();
    let tx = hub.start(&resumed).await;
    let second = hub.send("alpha", "beta", "@beta first", Some(&root.message_id)).await;
    assert_ne!(first.id, second.id);
    hub.finish(&resumed, tx, "@beta second").await;
    let pending = hub.state.store.list_pending_deliveries().unwrap();
    assert_eq!(pending.len(), 1);
    assert_eq!(pending[0].id, second.id);
}

impl RoomTest {
    async fn review_turn(
        &mut self,
        enabled: bool,
    ) -> (DeliveryRecord, DeliveryRecord, oneshot::Sender<String>) {
        if enabled {
            set_enabled(&self.base, &self.room, true).await;
        }
        for peer in ["alpha", "beta"] {
            self.state
                .store
                .upsert_session(
                    &serde_json::from_value(serde_json::json!({
                        "peer_id":peer, "session_id":format!("session-{peer}"),
                        "updated_at":flock_core::now_unix_secs()
                    }))
                    .unwrap(),
                )
                .unwrap();
        }
        let root = self.send("human", "alpha", "check", None).await;
        let tx = self.start(&root).await;
        let ask = self
            .review_tool("alpha", "beta", &root.message_id, "review", "handoff")
            .await;
        self.finish(&root, tx, "").await;
        let turn = self.start(&ask).await;
        (root, ask, turn)
    }

    async fn review_tool(
        &self,
        from: &str,
        to: &str,
        parent: &str,
        text: &str,
        purpose: &str,
    ) -> DeliveryRecord {
        let response = self
            .post_review(from, to, parent, text, purpose, None)
            .await;
        let status = response.status();
        let saved: Value = response.json().await.unwrap();
        assert!(status.is_success(), "{status} {saved}");
        assert_eq!(saved["deliveries"].as_array().unwrap().len(), 1, "{saved}");
        serde_json::from_value(saved["deliveries"][0].clone()).unwrap()
    }

    async fn post_review(
        &self,
        from: &str,
        to: &str,
        parent: &str,
        text: &str,
        purpose: &str,
        attachment: Option<&str>,
    ) -> reqwest::Response {
        let url = format!("{}/rooms/{}/messages", self.base, self.room);
        let body = serde_json::json!({
            "from_peer":from, "from_session":format!("session-{from}"), "reply_to":parent,
            "attachments":attachment.map(|text| serde_json::json!([{"name":"review.txt", "text":text}])),
            "purpose":purpose, "content":text, "targets":[{"peer_id":to,
                "session_strategy":{"kind":"existing","session_id":format!("session-{to}")}}]
        });
        Client::new().post(&url).json(&body).send().await.unwrap()
    }

    async fn complete_review(&mut self, root: &DeliveryRecord, resumed: &DeliveryRecord) {
        assert_eq!(resumed.target_peer, "alpha");
        assert_eq!(resumed.target_session.as_deref(), Some("session-alpha"));
        run_queue_tick(&self.state).await.unwrap();
        let current = self.state.store.get_delivery(&resumed.id).unwrap().unwrap();
        assert_ne!(current.status, DeliveryStatus::Cancelled, "{current:?}");
        let tx = self.start(resumed).await;
        self.finish(resumed, tx, "final for human").await;
        let msg = self.messages().pop().unwrap();
        assert_eq!(msg.reply_to.as_ref(), Some(&root.message_id));
        assert_eq!(self.deliveries(&msg)[0].target_peer, "human");
        assert!(
            self.state
                .store
                .list_pending_deliveries()
                .unwrap()
                .is_empty()
        );
    }

    async fn start_mixed(
        &mut self,
        result: &ChatMessage,
    ) -> std::collections::HashMap<String, oneshot::Sender<String>> {
        let mut turns = std::collections::HashMap::new();
        timeout(Duration::from_secs(5), async {
            while turns.len() < 2 {
                run_queue_tick(&self.state).await.unwrap();
                tokio::select! {
                    Some((req, tx)) = self.turns.recv() => {
                        assert_eq!(req.messages[0].id, result.id);
                        assert!(turns.insert(req.peer.id, tx).is_none());
                    }
                    _ = tokio::time::sleep(Duration::from_millis(10)) => {}
                }
            }
        })
        .await
        .unwrap();
        turns
    }

    async fn stop(&self, root: &DeliveryRecord) {
        let url = format!("{}/requests/{}/stop", self.base, root.message_id);
        let result: Value = Client::new().post(url).send().await.unwrap()
            .error_for_status().unwrap().json().await.unwrap();
        assert_eq!(result["stopped"], true);
    }

    fn assert_blocked(&self, reason: &str) {
        let messages = self.messages();
        let notice = messages.last().unwrap();
        assert_eq!(notice.from_peer, "system");
        assert!(notice.content.contains(reason), "{}", notice.content);
        assert!(!notice.content.contains('@'));
        assert!(self.deliveries(notice).is_empty());
        assert!(self.deliveries(&messages[messages.len() - 2]).is_empty());
    }
}

#[tokio::test]
async fn t17_new_coordinator_can_resume_before_the_first_session_list_refresh() {
    let mut hub = RoomTest::new().await;
    let first = tempfile::tempdir().unwrap();
    hub.state
        .store
        .set_room_workspace(&hub.room, first.path().to_str(), None)
        .unwrap();
    let (root, ask, tx) = hub.review_turn(false).await;
    hub.finish(&ask, tx, "reviewed").await;
    let pending = hub.state.store.list_pending_deliveries().unwrap();
    assert_eq!(pending.len(), 1);
    let resumed = &pending[0];
    assert_eq!(
        hub.state
            .store
            .delivery_workspace(resumed)
            .unwrap()
            .as_deref(),
        first.path().to_str()
    );
    assert!(
        hub.state
            .store
            .delivery_session_matches(resumed, Some("session-alpha"))
            .unwrap()
    );
    hub.complete_review(&root, resumed).await;
}

#[tokio::test]
async fn t17_review_return_waits_for_the_coordinators_original_project_and_model() {
    for explicit in [false, true] {
        let mut hub = RoomTest::new().await;
        let first = tempfile::tempdir().unwrap();
        let later = tempfile::tempdir().unwrap();
        let models = |name: &str| [("alpha".to_owned(), name.to_owned())].into();
        hub.state
            .store
            .set_room_workspace(&hub.room, first.path().to_str(), None)
            .unwrap();
        hub.state
            .store
            .set_room_peer_models(&hub.room, &models("original"))
            .unwrap();
        let (root, ask, tx) = hub.review_turn(false).await;
        let mut session = hub
            .state
            .store
            .get_session("alpha", "session-alpha")
            .unwrap()
            .unwrap();
        session.workspace_path = Some(later.path().display().to_string());
        hub.state.store.upsert_session(&session).unwrap();
        hub.state
            .store
            .set_room_peer_models(&hub.room, &models("later"))
            .unwrap();
        if explicit {
            hub.review_tool("beta", "alpha", &ask.message_id, "reviewed", "final")
                .await;
        }
        hub.finish(&ask, tx, "reviewed").await;
        let pending = hub.state.store.list_pending_deliveries().unwrap();
        assert_eq!(pending.len(), 1);
        let resumed = &pending[0];
        assert_eq!(
            hub.state
                .store
                .delivery_workspace(resumed)
                .unwrap()
                .as_deref(),
            first.path().to_str()
        );
        assert_eq!(resumed.model.as_deref(), Some("original"));
        run_queue_tick(&hub.state).await.unwrap();
        let waiting = hub.state.store.get_delivery(&resumed.id).unwrap().unwrap();
        assert_eq!(waiting.status, DeliveryStatus::WaitingIdle);
        assert_eq!(waiting.attempts, 0);
        assert!(hub.turns.try_recv().is_err());
        session.workspace_path = Some(first.path().display().to_string());
        hub.state.store.upsert_session(&session).unwrap();
        hub.complete_review(&root, &waiting).await;
    }
}

#[tokio::test]
async fn t17_review_return_with_explicit_tool_and_native_mention_in_both_orders() {
    for native_first in [true, false] {
        let mut hub = RoomTest::new().await;
        let (root, ask, tx) = hub.review_turn(true).await;
        hub.state
            .store
            .upsert_session(
                &serde_json::from_value(serde_json::json!({
                    "peer_id":"alpha", "session_id":"newer-unrelated-window",
                    "updated_at":flock_core::now_unix_secs() + 10
                }))
                .unwrap(),
            )
            .unwrap();
        let text = "@alpha verified";
        let saved = if native_first {
            hub.finish(&ask, tx, text).await;
            let reply = hub.messages().pop().unwrap();
            assert_eq!(
                hub.deliveries(&reply)[0].session_strategy,
                SessionStrategy::Existing {
                    session_id: "session-alpha".into(),
                    fallback_to_new: false,
                }
            );
            hub.review_tool("beta", "alpha", &ask.message_id, text, "final")
                .await
        } else {
            let d = hub
                .review_tool("beta", "alpha", &ask.message_id, text, "final")
                .await;
            hub.finish(&ask, tx, text).await;
            d
        };
        let pending = hub.state.store.list_pending_deliveries().unwrap();
        assert_eq!(pending.len(), 1, "native_first={native_first} {pending:?}");
        assert_eq!(pending[0].id, saved.id);
        assert_eq!(
            hub.messages().iter().filter(|m| m.content == text).count(),
            1
        );
        assert!(!hub.messages().iter().any(|m| m.from_peer == "system"));
        hub.complete_review(&root, &pending[0]).await;
    }
}

#[tokio::test]
async fn t17_review_return_does_not_restart_already_finished_coordinator() {
    let mut hub = RoomTest::new().await;
    let (root, ask, tx) = hub.review_turn(true).await;
    let text = "@alpha verified";
    let saved = hub
        .review_tool("beta", "alpha", &ask.message_id, text, "final")
        .await;
    // The tool has already resumed the original coordinator and it has
    // finished before the reviewer's CLI exits. No in-flight budget guard
    // can hide a second launch when its transcript arrives.
    let resumed = hub.start(&saved).await;
    hub.finish(&saved, resumed, "done").await;
    let answer = hub.messages().pop().unwrap();
    assert_eq!(answer.reply_to.as_ref(), Some(&root.message_id));
    assert_eq!(hub.deliveries(&answer)[0].target_peer, "human");
    hub.finish(&ask, tx, text).await;
    let pending = hub.state.store.list_pending_deliveries().unwrap();
    assert!(pending.is_empty(), "{pending:?}");
    assert_eq!(
        hub.messages().iter().filter(|m| m.content == text).count(),
        1
    );
}

#[tokio::test]
async fn t17_review_return_preserves_other_new_mentions() {
    for completed in [false, true] {
        let mut hub = RoomTest::new().await;
        let (_, ask, tx) = hub.review_turn(true).await;
        let text = "@alpha verified, @gamma please check";
        let saved = hub
            .review_tool("beta", "alpha", &ask.message_id, text, "final")
            .await;
        if completed {
            let resumed = hub.start(&saved).await;
            hub.finish(&saved, resumed, "done").await;
        }
        hub.finish(&ask, tx, text).await;
        let pending = hub.state.store.list_pending_deliveries().unwrap();
        assert_eq!(pending.len(), if completed { 1 } else { 2 }, "{pending:?}");
        assert_eq!(pending.iter().any(|d| d.id == saved.id), !completed);
        assert_eq!(
            pending.iter().filter(|d| d.target_peer == "gamma").count(),
            1
        );
        assert!(!hub.messages().iter().any(|m| m.from_peer == "system"));
    }
}

#[tokio::test]
async fn t17_review_return_native_first_with_another_mention() {
    let mut hub = RoomTest::new().await;
    let (root, ask, tx) = hub.review_turn(true).await;
    let text = "@gamma please check, @alpha verified";
    hub.finish(&ask, tx, text).await;
    let result = hub.messages().pop().unwrap();
    let rows = hub.deliveries(&result);
    assert_eq!(rows.len(), 2, "{rows:?}");
    let alpha = rows.iter().find(|d| d.target_peer == "alpha").unwrap();
    let gamma = rows.iter().find(|d| d.target_peer == "gamma").unwrap();
    let saved = hub
        .review_tool("beta", "alpha", &ask.message_id, text, "final")
        .await;
    assert_eq!(saved.id, alpha.id);
    assert_eq!(
        hub.messages().iter().filter(|m| m.content == text).count(),
        1
    );
    assert_eq!(hub.state.store.list_pending_deliveries().unwrap().len(), 2);
    let mut dispatches = hub.start_mixed(&result).await;
    hub.finish(alpha, dispatches.remove("alpha").unwrap(), "for the human")
        .await;
    let answer = hub.messages().pop().unwrap();
    assert_eq!(answer.reply_to.as_ref(), Some(&root.message_id));
    assert_eq!(hub.deliveries(&answer)[0].target_peer, "human");
    hub.finish(
        gamma,
        dispatches.remove("gamma").unwrap(),
        "for the reviewer",
    )
    .await;
    let detail = hub.messages().pop().unwrap();
    assert_eq!(detail.reply_to.as_ref(), Some(&result.id));
    let back = hub.deliveries(&detail).pop().unwrap();
    assert_eq!(back.target_peer, "beta");
    assert_eq!(back.target_session.as_deref(), Some("session-beta"));
    hub.stop(&root).await;
    assert_eq!(
        hub.state
            .store
            .get_delivery(&back.id)
            .unwrap()
            .unwrap()
            .status,
        DeliveryStatus::Cancelled
    );
    assert!(
        hub.state
            .store
            .list_pending_deliveries()
            .unwrap()
            .is_empty()
    );
}

#[tokio::test]
async fn t17_review_return_mixed_resumes_a_new_turn_for_later_mentions() {
    let mut hub = RoomTest::new().await;
    let (root, ask, tx) = hub.review_turn(true).await;
    hub.finish(&ask, tx, "@alpha verified, @gamma please check")
        .await;
    let result = hub.messages().pop().unwrap();
    let rows = hub.deliveries(&result);
    let alpha = rows.iter().find(|d| d.target_peer == "alpha").unwrap();
    let gamma = rows.iter().find(|d| d.target_peer == "gamma").unwrap();
    let mut turns = hub.start_mixed(&result).await;
    hub.finish(
        alpha,
        turns.remove("alpha").unwrap(),
        "@beta one more check",
    )
    .await;
    let next = hub.messages().pop().unwrap();
    assert_eq!(next.reply_to.as_ref(), Some(&root.message_id));
    let work = hub.deliveries(&next);
    assert_eq!(work.len(), 1);
    assert_eq!(work[0].target_peer, "beta");
    assert_ne!(work[0].id, ask.id);
    hub.finish(gamma, turns.remove("gamma").unwrap(), "").await;
    hub.stop(&root).await;
    assert!(
        hub.state
            .store
            .list_pending_deliveries()
            .unwrap()
            .is_empty()
    );
}

#[tokio::test]
async fn t17_review_return_mixed_and_standalone_cannot_both_be_confirmed() {
    for confirm_mixed in [true, false] {
        let mut hub = RoomTest::new().await;
        let (_, ask, tx) = hub.review_turn(true).await;
        let mixed = "@alpha verified, @gamma please check";
        let distinct = "other conclusion";
        hub.finish(&ask, tx, mixed).await;
        let (first, other) = if confirm_mixed {
            (mixed, distinct)
        } else {
            (distinct, mixed)
        };
        let accepted = hub
            .review_tool("beta", "alpha", &ask.message_id, first, "final")
            .await;
        let before = hub.messages();
        let pending = hub.state.store.list_pending_deliveries().unwrap();
        let rejected = hub
            .post_review("beta", "alpha", &ask.message_id, other, "final", None)
            .await;
        assert_eq!(rejected.status(), StatusCode::CONFLICT);
        let replay = hub
            .review_tool("beta", "alpha", &ask.message_id, first, "final")
            .await;
        assert_eq!(replay.id, accepted.id);
        assert_eq!(hub.messages(), before);
        assert_eq!(hub.state.store.list_pending_deliveries().unwrap(), pending);
    }
}

#[tokio::test]
async fn t17_review_return_keeps_single_target_attachment_in_both_orders() {
    for native_first in [false, true] {
        let mut hub = RoomTest::new().await;
        let (root, ask, tx) = hub.review_turn(true).await;
        let text = "@alpha verified";
        let send = || {
            hub.post_review(
                "beta",
                "alpha",
                &ask.message_id,
                text,
                "final",
                Some("proof"),
            )
        };
        let response = if native_first {
            hub.finish(&ask, tx, text).await;
            send().await
        } else {
            let response = send().await;
            hub.finish(&ask, tx, text).await;
            response
        };
        let saved: Value = response.error_for_status().unwrap().json().await.unwrap();
        let retry: Value = send()
            .await
            .error_for_status()
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(saved["message_id"], retry["message_id"]);
        let messages = hub.messages();
        let rows: Vec<_> = messages.iter().filter(|m| m.content == text).collect();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].attachments.len(), 1);
        assert_eq!(rows[0].attachments[0].text.as_deref(), Some("proof"));
        let pending = hub.state.store.list_pending_deliveries().unwrap();
        assert_eq!(pending.len(), 1);
        assert_eq!(saved["deliveries"][0]["id"], pending[0].id);
        hub.complete_review(&root, &pending[0]).await;
    }
}

#[tokio::test]
async fn t17_review_return_mixed_reopens_without_replaying_or_sharing_late_attachments() {
    let dir = tempfile::tempdir().unwrap();
    let mut hub = RoomTest::with_store(FlockStore::open(dir.path()).unwrap()).await;
    let (root, ask, tx) = hub.review_turn(true).await;
    let text = "@alpha verified, @gamma please check";
    hub.finish(&ask, tx, text).await;
    let result = hub.messages().pop().unwrap();
    let rows = hub.deliveries(&result);
    assert_eq!(rows.len(), 2);
    let alpha = rows.iter().find(|d| d.target_peer == "alpha").unwrap();
    let mut room = hub.shutdown().await;
    for _ in 0..2 {
        let store = FlockStore::open(dir.path()).unwrap();
        store.recover_deliveries_on_boot().unwrap();
        let hub = RoomTest::launch(store, room).await;
        let rejected = hub
            .post_review(
                "beta",
                "alpha",
                &ask.message_id,
                text,
                "final",
                Some("private"),
            )
            .await;
        assert_eq!(rejected.status(), StatusCode::CONFLICT);
        assert_eq!(
            hub.state.store.get_message(&result.id).unwrap().unwrap(),
            result
        );
        let saved = hub
            .review_tool("beta", "alpha", &ask.message_id, text, "final")
            .await;
        assert_eq!(saved.id, alpha.id);
        assert_eq!(hub.state.store.list_pending_deliveries().unwrap().len(), 2);
        assert_eq!(
            hub.state
                .store
                .continuation_parent(&hub.room, &result.id, "alpha", Some("session-alpha"),)
                .unwrap()
                .as_deref(),
            Some(root.message_id.as_str())
        );
        for (peer, sid) in [("alpha", "other-window"), ("gamma", "session-gamma")] {
            assert_eq!(
                hub.state
                    .store
                    .continuation_parent(&hub.room, &result.id, peer, Some(sid))
                    .unwrap(),
                None
            );
        }
        room = hub.shutdown().await;
    }
    let hub = RoomTest::launch(FlockStore::open(dir.path()).unwrap(), room).await;
    hub.stop(&root).await;
    hub.shutdown().await;
    let store = FlockStore::open(dir.path()).unwrap();
    store.recover_deliveries_on_boot().unwrap();
    assert!(store.list_pending_deliveries().unwrap().is_empty());
    for row in rows {
        assert_eq!(
            store.get_delivery(&row.id).unwrap().unwrap().status,
            DeliveryStatus::Cancelled
        );
    }
}

#[tokio::test]
async fn t17_review_return_mention_still_checks_stop_and_budget() {
    for stop in [false, true] {
        let mut hub = RoomTest::new().await;
        let (root, ask, tx) = hub.review_turn(true).await;
        if stop {
            hub.stop(&root).await;
        } else {
            let mut alpha = hub.state.store.get_peer("alpha").unwrap().unwrap();
            alpha.permissions.max_autonomous_hops = 0;
            hub.state.store.upsert_peer(&alpha).unwrap();
        }
        hub.finish(&ask, tx, "@alpha verified").await;
        hub.assert_blocked(if stop { "stopped" } else { "budget" });
        assert!(
            hub.state
                .store
                .list_pending_deliveries()
                .unwrap()
                .is_empty()
        );
    }
}

#[tokio::test]
async fn t17_review_return_for_explicit_request_with_automatic_mentions_off() {
    let mut hub = RoomTest::new().await;
    let (root, ask, tx) = hub.review_turn(false).await;
    hub.finish(&ask, tx, "verified, @gamma").await;
    let pending = hub.state.store.list_pending_deliveries().unwrap();
    assert_eq!(pending.len(), 1);
    hub.complete_review(&root, &pending[0]).await;
}

#[tokio::test]
async fn t17_review_return_remains_local_and_stoppable_with_automatic_mentions_off() {
    for stop in [false, true] {
        let mut hub = RoomTest::new().await;
        let (root, ask, tx) = hub.review_turn(false).await;
        hub.finish(&ask, tx, "review result").await;
        let back = hub
            .state
            .store
            .list_pending_deliveries()
            .unwrap()
            .pop()
            .unwrap();
        if stop {
            hub.stop(&root).await;
        } else {
            let mut peer = hub.state.store.get_peer("alpha").unwrap().unwrap();
            peer.endpoint = PeerEndpoint::CloudPull {
                node_id: None,
                token_id: None,
            };
            hub.state.store.upsert_peer(&peer).unwrap();
            hub.state
                .store
                .set_room_cloud_opt_in_peers(&hub.room, &["alpha".into()])
                .unwrap();
            assert!(
                hub.state
                    .store
                    .claim_cloud_inbox_deliveries("alpha", 10, 60_000, flock_core::now_unix_ms(),)
                    .unwrap()
                    .is_empty()
            );
        }
        run_queue_tick(&hub.state).await.unwrap();
        let row = hub.state.store.get_delivery(&back.id).unwrap().unwrap();
        assert_eq!(row.status, DeliveryStatus::Cancelled, "{row:?}");
        assert_eq!(row.attempts, 0);
        assert!(hub.turns.try_recv().is_err());
    }
}

#[tokio::test]
async fn s07_late_reply_cannot_restart_r1_but_r2_can_quote_it() {
    let mut hub = RoomTest::new().await;
    set_enabled(&hub.base, &hub.room, true).await;
    let r1 = hub.send("human", "alpha", "R1", None).await;
    let tx = hub.start(&r1).await;
    hub.stop(&r1).await;
    let r2 = hub.send("human", "alpha", "R2", Some(&r1.message_id)).await;
    hub.finish(&r1, tx, "late @beta").await;
    hub.assert_blocked("stopped");
    let pending = hub.state.store.list_pending_deliveries().unwrap();
    assert_eq!(pending.len(), 1);
    assert_eq!(pending[0].id, r2.id);

    let tx = hub.start(&r2).await;
    hub.finish(&r2, tx, "@beta proceed").await;
    let reply = hub.messages().pop().unwrap();
    assert_eq!(reply.reply_to.as_ref(), Some(&r2.message_id));
    let children = hub.deliveries(&reply);
    assert_eq!(children.len(), 1);
    assert_eq!(children[0].target_peer, "beta");
    hub.stop(&r1).await;
    assert_eq!(hub.state.store.list_pending_deliveries().unwrap().len(), 1);
    hub.stop(&r2).await;
    let child = hub.state.store.get_delivery(&children[0].id).unwrap().unwrap();
    assert_eq!(child.status, DeliveryStatus::Cancelled);
    assert!(hub.state.store.list_pending_deliveries().unwrap().is_empty());
}

#[tokio::test]
async fn s07_nested_question_returns_through_original_sessions() {
    let mut hub = RoomTest::new().await;
    set_enabled(&hub.base, &hub.room, true).await;
    let mut parent = hub.send("human", "alpha", "investigate", None).await;
    let original = parent.message_id.clone();
    let mut question_to_beta = None;
    for (i, (body, target)) in [
        ("@beta question", "beta"),
        ("@gamma detail", "gamma"),
        ("@beta answer", "beta"),
        ("@alpha summary", "alpha"),
    ].into_iter().enumerate() {
        let tx = hub.start(&parent).await;
        hub.finish(&parent, tx, body).await;
        let reply = hub.messages().pop().unwrap();
        assert_eq!(reply.content, body);
        // Gamma returns to beta's question. When beta resumes, its summary
        // answers alpha's original question, not gamma's intermediate reply.
        if i == 3 {
            assert_eq!(reply.reply_to, question_to_beta);
        } else {
            assert_eq!(reply.reply_to.as_ref(), Some(&parent.message_id));
        }
        if i == 0 {
            question_to_beta = Some(reply.id.clone());
        }
        assert_eq!(reply.hop_count, i as u32 + 1);
        let mut children = hub.deliveries(&reply);
        assert_eq!(children.len(), 1);
        parent = children.pop().unwrap();
        assert_eq!(parent.target_peer, target);
        if i >= 2 {
            assert_eq!(parent.target_session, Some(format!("session-{target}")));
        }
    }
    let tx = hub.start(&parent).await;
    hub.finish(&parent, tx, "done").await;
    let final_reply = hub.messages().pop().unwrap();
    assert_eq!(final_reply.reply_to, Some(original));
    let deliveries = hub.deliveries(&final_reply);
    assert_eq!(deliveries.len(), 1);
    assert_eq!(deliveries[0].target_peer, "human");
    assert_eq!(deliveries[0].status, DeliveryStatus::Delivered);
    assert!(hub.state.store.list_pending_deliveries().unwrap().is_empty());
    assert_eq!(hub.messages().len(), 6);
}

#[tokio::test]
async fn s07_ancestor_stop_while_child_runs_blocks_grandchild() {
    let mut hub = RoomTest::new().await;
    set_enabled(&hub.base, &hub.room, true).await;
    let root = hub.send("human", "alpha", "R1", None).await;
    let tx = hub.start(&root).await;
    hub.finish(&root, tx, "@beta investigate").await;
    let child = hub.deliveries(&hub.messages().pop().unwrap()).pop().unwrap();
    let tx = hub.start(&child).await;
    hub.stop(&root).await;
    hub.finish(&child, tx, "@gamma check").await;
    hub.assert_blocked("stopped");
    assert!(hub.state.store.list_pending_deliveries().unwrap().is_empty());
}

#[tokio::test]
async fn s04_pause_and_hop_exhaustion_emit_only_inert_notices() {
    let mut hub = RoomTest::new().await;
    set_enabled(&hub.base, &hub.room, true).await;
    let root = hub.send("human", "alpha", "pause", None).await;
    let tx = hub.start(&root).await;
    let room_url = format!("{}/rooms/{}", hub.base, hub.room);
    Client::new().post(format!("{room_url}/pause")).send().await.unwrap()
        .error_for_status().unwrap();
    hub.finish(&root, tx, "@beta first").await;
    hub.assert_blocked("paused");
    Client::new().post(format!("{room_url}/resume")).send().await.unwrap()
        .error_for_status().unwrap();
    let mut beta = hub.state.store.get_peer("beta").unwrap().unwrap();
    beta.permissions.max_autonomous_hops = 0;
    hub.state.store.upsert_peer(&beta).unwrap();
    let root = hub.send("human", "alpha", "limit", None).await;
    let tx = hub.start(&root).await;
    hub.finish(&root, tx, "@beta second").await;
    hub.assert_blocked("budget");
    assert!(hub.state.store.list_pending_deliveries().unwrap().is_empty());
}

#[tokio::test]
async fn s04_queued_local_handoff_cannot_be_claimed_by_cloud_after_rebinding() {
    let mut hub = RoomTest::new().await;
    set_enabled(&hub.base, &hub.room, true).await;
    let root = hub.send("human", "alpha", "local", None).await;
    let tx = hub.start(&root).await;
    hub.finish(&root, tx, "@beta review").await;
    let mut peer = hub.state.store.get_peer("beta").unwrap().unwrap();
    peer.endpoint = PeerEndpoint::CloudPull { node_id: None, token_id: None };
    hub.state.store.upsert_peer(&peer).unwrap();
    hub.state.store.set_room_cloud_opt_in_peers(&hub.room, &["beta".into()]).unwrap();
    let claims = hub.state.store.claim_cloud_inbox_deliveries(
        "beta", 10, 60_000, flock_core::now_unix_ms(),
    ).unwrap();
    assert!(claims.is_empty());
    run_queue_tick(&hub.state).await.unwrap();
    assert!(hub.state.store.list_pending_deliveries().unwrap().is_empty());
}

#[tokio::test]
async fn s04_human_tool_reply_does_not_suppress_a_different_body_target() {
    let mut hub = RoomTest::new().await;
    set_enabled(&hub.base, &hub.room, true).await;
    let root = hub.send("human", "alpha", "status", None).await;
    let tx = hub.start(&root).await;
    hub.send("alpha", "human", "progress", Some(&root.message_id)).await;
    hub.finish(&root, tx, "@beta follow up").await;
    let reply = hub.messages().pop().unwrap();
    assert_eq!(reply.content, "@beta follow up");
    let children = hub.deliveries(&reply);
    assert_eq!(children.len(), 1);
    assert_eq!(children[0].target_peer, "beta");
    set_enabled(&hub.base, &hub.room, false).await;
    run_queue_tick(&hub.state).await.unwrap();
    let child = hub.state.store.get_delivery(&children[0].id).unwrap().unwrap();
    assert_eq!(child.status, DeliveryStatus::Cancelled);
}
