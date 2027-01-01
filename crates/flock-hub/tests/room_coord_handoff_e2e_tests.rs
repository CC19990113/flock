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
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}/api/v1", listener.local_addr().unwrap());
    tokio::spawn(async move {
        let service = build_router(state).into_make_service_with_connect_info::<std::net::SocketAddr>();
        axum::serve(listener, service).await.unwrap();
    });
    base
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
}

impl RoomTest {
    async fn new() -> Self {
        let store = FlockStore::open_in_memory().unwrap();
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
        let mut state = HubState::new(store);
        let (tx, turns) = mpsc::unbounded_channel();
        Arc::get_mut(&mut state).unwrap().runtime_adapters
            .insert(HarnessKind::Pi, Arc::new(LocalAdapter(tx)));
        let base = serve(state.clone()).await;
        Self { state, base, room, turns }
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
