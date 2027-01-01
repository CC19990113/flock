//! Room channels are routing streams, not private conversations.
use flock_core::{
    AdapterCapabilities, AdapterDispatchOutcome, AdapterDispatchRequest, AdapterRoutingContext,
    ChannelParticipant, ChatMessage, DeliveryStatus, DispatchPreference, FlockError, HarnessKind,
    HarnessRuntimeAdapter, MAIN_CHANNEL_ID, PeerEndpoint, PeerPermissions, PeerProfile, Result,
    RemoteHubMode, RemoteHubRecord, SessionFilter, SessionRef, TokenUsage, WsUiEvent,
    canonical_channel_key, now_unix_ms,
};
use flock_hub::inbox::ack_consumed_channel_deliveries;
use flock_hub::queue::{
    ChannelSendRequest, ChannelSendResponse, format_batched_prompt, format_channel_prompt,
    run_queue_tick, validate_and_enqueue_channel,
};
use flock_hub::{HubState, build_router};
use flock_store::FlockStore;
use serde_json::{Value, json};
use std::sync::{
    Arc, Barrier, Mutex,
    atomic::{AtomicBool, AtomicUsize, Ordering},
};
use std::time::Duration;
use tokio::sync::Notify;
use tokio::time::{sleep, timeout};

const ROOM: &str = "design";
const SHARED: &str = "shared";
const LIMIT: Duration = Duration::from_secs(10);

fn fixture_message(id: &str) -> ChatMessage {
    ChatMessage {
        id: id.to_owned(),
        room_id: ROOM.into(),
        from_peer: "human".into(),
        from_session: None,
        content: id.into(),
        reply_to: None,
        hop_count: 0,
        attachments: Vec::new(),
        created_at: now_unix_ms(),
        token_usage: None,
    }
}

#[test]
fn canonical_pairs_are_unambiguous_and_main_is_not_the_full_set() {
    let peers = vec![
        ("节点".into(), "agent".into()),
        ("node".into(), "é".into()),
        ("node".into(), "a".into()),
        ("node".into(), "a".into()),
        ("node".into(), "human".into()),
    ];
    assert_eq!(
        canonical_channel_key(&peers).unwrap(),
        r#"[["node","a"],["node","é"],["节点","agent"]]"#
    );
    assert_ne!(
        canonical_channel_key(&[("n-x".into(), "y".into())]).unwrap(),
        canonical_channel_key(&[("n".into(), "x-y".into())]).unwrap(),
    );
    let store = FlockStore::open_in_memory().unwrap();
    store.ensure_room(Some(ROOM), None).unwrap();
    let members = ["a", "b", "c", "d"].map(String::from);
    store.add_room_members(ROOM, &members).unwrap();
    let all = members.map(|id| ("node".to_owned(), id));
    let full = store
        .ensure_room_channel(
            ROOM,
            &flock_core::RoomChannelKey::new(&all).unwrap(),
            "ABCD",
            "a",
            flock_store::RoomChannelRole::Authority,
            None,
        )
        .unwrap();
    assert_ne!(full.channel_id, MAIN_CHANNEL_ID);
    assert!(
        store
            .ensure_room_channel(
                ROOM,
                &flock_core::RoomChannelKey::new(&all).unwrap(),
                "ABCD",
                "a",
                flock_store::RoomChannelRole::Authority,
                Some("main")
            )
            .is_err()
    );
    let channels = store.list_room_channels(ROOM).unwrap();
    assert_eq!(channels.len(), 2);
    assert_eq!(channels[0].channel.channel_id, MAIN_CHANNEL_ID);
    assert_eq!(channels[0].message_count, 0);
    assert_eq!(channels[0].last_at, None);
    assert_ne!(channels[0].channel.canonical_key_json, full.canonical_key_json);
}

#[test]
fn old_database_migration_and_both_unique_keys_survive_reopen() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("flock.db");
    {
        let store = FlockStore::open(dir.path()).unwrap();
        store.ensure_room(Some(ROOM), None).unwrap();
        store.insert_message(&fixture_message("old")).unwrap();
    }
    // Simulate the exact v1 table shape without maintaining a second schema fixture.
    let sql = rusqlite::Connection::open(&path).unwrap();
    sql.execute_batch(
        "DROP INDEX idx_messages_room_channel_created;
        ALTER TABLE messages DROP COLUMN channel_id;
        DROP TABLE room_channels;",
    )
    .unwrap();
    drop(sql);
    let store = FlockStore::open(dir.path()).unwrap();
    assert_eq!(
        store.message_channel_id(ROOM, "old").unwrap().as_deref(),
        Some("main")
    );
    let pair = [("n".into(), "a".into()), ("n".into(), "b".into())];
    let ab = store
        .ensure_room_channel(
            ROOM,
            &flock_core::RoomChannelKey::new(&pair).unwrap(),
            "AB",
            "a",
            flock_store::RoomChannelRole::Authority,
            Some("s7"),
        )
        .unwrap();
    assert_eq!(ab.channel_id, "s7");
    assert_eq!(
        store
            .ensure_room_channel(
                ROOM,
                &flock_core::RoomChannelKey::new(&pair).unwrap(),
                "BA",
                "b",
                flock_store::RoomChannelRole::Authority,
                None
            )
            .unwrap(),
        ab
    );
    assert!(
        store
            .ensure_room_channel(
                ROOM,
                &flock_core::RoomChannelKey::new(&pair).unwrap(),
                "AB",
                "a",
                flock_store::RoomChannelRole::Authority,
                Some("s8")
            )
            .is_err()
    );
    let other = [("n".into(), "b".into()), ("n".into(), "c".into())];
    assert!(
        store
            .ensure_room_channel(
                ROOM,
                &flock_core::RoomChannelKey::new(&other).unwrap(),
                "BC",
                "b",
                flock_store::RoomChannelRole::Authority,
                Some("s7")
            )
            .is_err()
    );
    let sql = rusqlite::Connection::open(&path).unwrap();
    for (id, key) in [
        ("s7", r#"[["n","c"]]"#),
        ("s8", ab.canonical_key_json.as_str()),
        ("s9", "[]"),
    ] {
        let error = sql.execute(
            "INSERT INTO room_channels(room_id, channel_id, canonical_key_json, display_label, created_by, created_at)
             VALUES (?1, ?2, ?3, 'duplicate', 'b', 0)", rusqlite::params![ROOM, id, key],
        ).unwrap_err();
        assert_eq!(
            error.sqlite_error_code(),
            Some(rusqlite::ErrorCode::ConstraintViolation)
        );
    }
    let (not_null, default): (i64, String) = sql.query_row(
        "SELECT [notnull], dflt_value FROM pragma_table_info('messages') WHERE name='channel_id'",
        [], |r| Ok((r.get(0)?, r.get(1)?)),
    ).unwrap();
    assert_eq!((not_null, default.as_str()), (1, "'main'"));
    store.ensure_room(Some("other"), None).unwrap();
    store
        .ensure_room_channel(
            "other",
            &flock_core::RoomChannelKey::new(&pair).unwrap(),
            "AB",
            "a",
            flock_store::RoomChannelRole::Authority,
            Some("s7"),
        )
        .unwrap();
    store.delete_room(ROOM).unwrap();
    assert!(store.list_room_channels(ROOM).unwrap().is_empty());
    assert_eq!(store.list_room_channels("other").unwrap().len(), 2);
}

#[test]
fn concurrent_ab_and_ba_converge_across_sqlite_connections() {
    let dir = tempfile::tempdir().unwrap();
    let left = FlockStore::open(dir.path()).unwrap();
    left.ensure_room(Some(ROOM), None).unwrap();
    let right = FlockStore::open(dir.path()).unwrap();
    let gate = Arc::new(Barrier::new(2));
    let run = |store: FlockStore, ids: [&'static str; 2]| {
        let gate = Arc::clone(&gate);
        std::thread::spawn(move || {
            let pair: [ChannelParticipant; 2] = ids.map(|p| ("node".into(), p.into()));
            gate.wait();
            store
                .ensure_room_channel(
                    ROOM,
                    &flock_core::RoomChannelKey::new(&pair).unwrap(),
                    "pair",
                    ids[0],
                    flock_store::RoomChannelRole::Authority,
                    None,
                )
                .unwrap()
        })
    };
    let a = run(left.clone(), ["a", "b"]);
    let b = run(right, ["b", "a"]);
    assert_eq!(a.join().unwrap(), b.join().unwrap());
    assert_eq!(left.list_room_channels(ROOM).unwrap().len(), 2);
}

#[derive(Default)]
struct Recorder {
    calls: Mutex<Vec<AdapterDispatchRequest>>,
    running: AtomicUsize,
    maximum: AtomicUsize,
    block_first: AtomicBool,
    block_resolution: AtomicBool,
    entered: Notify,
    release: Notify,
    reply: AtomicBool,
    usage: AtomicBool,
}

#[async_trait::async_trait]
impl HarnessRuntimeAdapter for Recorder {
    fn kind(&self) -> HarnessKind {
        HarnessKind::DshDesktop
    }
    fn capabilities(&self) -> AdapterCapabilities {
        AdapterCapabilities::default()
    }
    async fn is_online(&self, _: &PeerProfile) -> bool {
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
        if self.block_resolution.swap(false, Ordering::SeqCst) {
            self.entered.notify_one();
            self.release.notified().await;
        }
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
    async fn dispatch(&self, req: AdapterDispatchRequest) -> Result<AdapterDispatchOutcome> {
        let running = self.running.fetch_add(1, Ordering::SeqCst) + 1;
        self.maximum.fetch_max(running, Ordering::SeqCst);
        let session = req.session_key.clone();
        self.calls.lock().unwrap().push(req);
        if self.block_first.swap(false, Ordering::SeqCst) {
            self.entered.notify_one();
            self.release.notified().await;
        }
        tokio::task::yield_now().await;
        self.running.fetch_sub(1, Ordering::SeqCst);
        Ok(AdapterDispatchOutcome {
            actual_session_id: session,
            delivered: true,
            channel: "app".into(),
            defer_reason: None,
            direct_reply: self
                .reply
                .load(Ordering::SeqCst)
                .then(|| "adapter answer".into()),
            token_usage: self
                .usage
                .load(Ordering::SeqCst)
                .then(|| TokenUsage::estimate_from_text("prompt", "answer")),
        })
    }
}

struct Hub {
    state: Arc<HubState>,
    recorder: Arc<Recorder>,
    _home: tempfile::TempDir,
}

impl Hub {
    fn new() -> Self {
        let home = tempfile::tempdir().unwrap();
        let mut state = HubState::new(FlockStore::open(home.path()).unwrap());
        let recorder = Arc::new(Recorder::default());
        Arc::get_mut(&mut state)
            .unwrap()
            .runtime_adapters
            .insert(recorder.kind(), recorder.clone());
        for id in ["alpha", "beta", "gamma", "delta"] {
            state
                .store
                .upsert_peer(&PeerProfile {
                    id: id.into(),
                    display_name: id.into(),
                    aliases: vec![format!("{id}-alias")],
                    harness_kind: recorder.kind(),
                    capabilities: vec![],
                    description: String::new(),
                    endpoint: PeerEndpoint::Local,
                    permissions: PeerPermissions {
                        debounce_ms: 0,
                        dispatch_preference: DispatchPreference::CliOnly,
                        max_autonomous_hops: 4,
                        ..Default::default()
                    },
                })
                .unwrap();
        }
        state.store.ensure_room(Some(ROOM), None).unwrap();
        state
            .store
            .add_room_members(
                ROOM,
                &[
                    "alpha".into(),
                    "beta".into(),
                    "gamma".into(),
                    "delta".into(),
                ],
            )
            .unwrap();
        Self {
            state,
            recorder,
            _home: home,
        }
    }

    fn block_project_resolution(&self) {
        // Only a known checkout is eligible for adapter Auto resolution.
        self.state
            .store
            .set_room_workspace(ROOM, self._home.path().to_str(), None)
            .unwrap()
            .unwrap();
        self.recorder.block_resolution.store(true, Ordering::SeqCst);
    }

    async fn send(&self, content: &str, fields: Value) -> Result<ChannelSendResponse> {
        let mut body = request(content);
        body.as_object_mut()
            .unwrap()
            .extend(fields.as_object().unwrap().clone());
        let req: ChannelSendRequest = serde_json::from_value(body).unwrap();
        validate_and_enqueue_channel(&self.state, req).await
    }

    fn status(&self, send: &ChannelSendResponse) -> DeliveryStatus {
        self.state
            .store
            .get_delivery(&send.response.deliveries[0].id)
            .unwrap()
            .unwrap()
            .status
    }

    fn message(&self, send: &ChannelSendResponse) -> ChatMessage {
        self.state
            .store
            .get_message(&send.response.message_id)
            .unwrap()
            .unwrap()
    }

    async fn delivered(&self, send: &ChannelSendResponse) {
        timeout(LIMIT, async {
            while self.status(send) != DeliveryStatus::Delivered {
                sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .unwrap();
    }

    async fn http(&self) -> String {
        let socket = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", socket.local_addr().unwrap());
        let app = build_router(self.state.clone())
            .into_make_service_with_connect_info::<std::net::SocketAddr>();
        tokio::spawn(async move { axum::serve(socket, app).await.unwrap() });
        base
    }
}

fn request(content: &str) -> Value {
    json!({"room_id": ROOM, "from_peer":"human", "content":content,
        "targets":[{"peer_id":"beta", "session_strategy":{"kind":"existing", "session_id":SHARED}}]})
}

fn pair() -> Value {
    json!({"channel_peers":["alpha", "beta"]})
}

#[test]
fn peer_status_summary_exposes_remote_node_id_separately_from_hub_id() {
    let h = Hub::new();
    h.state
        .store
        .upsert_remote_hub(&RemoteHubRecord {
            id: "west".into(),
            remote_node_id: Some("node-west".into()),
            display_name: "West".into(),
            os: None,
            url: "http://127.0.0.1".into(),
            fallback_urls: vec![],
            auth_token: String::new(),
            peer_prefix: "west".into(),
            mode: RemoteHubMode::Manual,
            enabled: true,
            auto_sync_peers: true,
            exposed_remote_peers: None,
            last_seen_at: None,
            last_error: None,
            created_at: 0,
            updated_at: 0,
        })
        .unwrap();
    h.state
        .store
        .upsert_peer(&PeerProfile {
            id: "west:alpha".into(),
            display_name: "West Alpha".into(),
            aliases: vec![],
            harness_kind: HarnessKind::Remote,
            capabilities: vec![],
            description: String::new(),
            endpoint: PeerEndpoint::Remote {
                url: "http://127.0.0.1".into(),
                auth_ref: None,
                remote_hub_id: Some("west".into()),
                remote_peer_id: Some("alpha".into()),
                remote_harness_kind: Some(HarnessKind::DshDesktop),
            },
            permissions: PeerPermissions::default(),
        })
        .unwrap();

    let peers = h.state.build_peer_summaries_passive().unwrap();
    let remote = peers.iter().find(|p| p.profile.id == "west:alpha").unwrap();
    let json = serde_json::to_value(remote).unwrap();
    assert_eq!(json["remote_node_id"], "node-west");
    assert_eq!(json["endpoint"]["remote_hub_id"], "west");
    assert_eq!(json["endpoint"]["remote_peer_id"], "alpha");
}

#[tokio::test]
async fn replies_inherit_full_channel_not_the_wakeup_subset_and_reject_conflicts() {
    let h = Hub::new();
    let abc = h
        .send(
            "parent",
            json!({"channel_peers":["alpha", "beta", "gamma"]}),
        )
        .await
        .unwrap();
    let reply = h
        .send(
            "only beta",
            json!({"from_peer":"alpha", "reply_to":abc.response.message_id}),
        )
        .await
        .unwrap();
    assert_eq!(reply.channel_id, abc.channel_id);
    assert_eq!(reply.response.deliveries.len(), 1);
    assert_eq!(reply.response.deliveries[0].target_peer, "beta");
    let again = h.send("same channel", json!({"reply_to":reply.response.message_id,
        "channel_id":abc.channel_id, "channel_peers":["gamma", "@BETA-alias", "human", "alpha", "alpha"]})).await.unwrap();
    assert_eq!(again.channel_id, abc.channel_id);
    for conflict in [
        json!({"channel_id":"main"}),
        pair(),
        json!({"channel_id":"unknown"}),
        json!({"channel_id":""}),
        json!({"channel_id":"   "}),
        json!({"channel_id":abc.channel_id.to_ascii_uppercase()}),
        json!({"channel_id":format!(" {} ", abc.channel_id)}),
        json!({"channel_peers":[]}),
        json!({"channel_peers":["", "alpha"]}),
        json!({"channel_peers":["   ", "alpha"]}),
        json!({"channel_peers":["@HuMaN"]}),
        json!({"channel_peers":["@BETA-alias", "@delta-alias", "ALPHA"]}),
        json!({"channel_peers":["alpha", "beta", "missing"]}),
    ] {
        let mut fields = conflict;
        fields["reply_to"] = json!(abc.response.message_id);
        assert!(matches!(
            h.send("no", fields).await,
            Err(FlockError::InvalidRequest(_))
        ));
    }
    let mut wrong_parent = fixture_message("wrong-parent");
    wrong_parent.reply_to = Some(abc.response.message_id.clone());
    assert!(
        h.state
            .store
            .insert_message_in_channel(&wrong_parent, "main")
            .is_err()
    );
    wrong_parent.reply_to = Some("missing".into());
    assert!(h.state.store.insert_message(&wrong_parent).is_err());
    assert_eq!(h.state.store.list_room_channels(ROOM).unwrap().len(), 2);
    let fanout = h
        .send(
            "subset broadcast",
            json!({"channel_id":abc.channel_id, "targets":[]}),
        )
        .await
        .unwrap();
    assert_eq!(
        fanout
            .response
            .deliveries
            .iter()
            .map(|d| d.target_peer.as_str())
            .collect::<Vec<_>>(),
        ["alpha", "beta", "gamma"]
    );
    let main = h.send("main", json!({})).await.unwrap();
    assert_eq!(main.channel_id, "main");
    assert!(
        h.send(
            "conflict",
            json!({"reply_to":main.response.message_id, "channel_peers":["alpha", "beta"]})
        )
        .await
        .is_err()
    );
    assert!(
        h.send(
            "bad room",
            json!({"room_id":"missing", "channel_id":abc.channel_id})
        )
        .await
        .is_err()
    );
    assert!(h.state.store.get_room("missing").unwrap().is_none());
}

#[tokio::test]
async fn message_created_ui_events_include_the_persisted_subset_channel_for_send_and_reply() {
    let h = Hub::new();
    let mut events = h.state.ui_tx.subscribe();
    let sent = h
        .send(
            "subset send",
            json!({"from_peer":"alpha", "channel_peers":["alpha", "beta"]}),
        )
        .await
        .unwrap();
    let created = timeout(LIMIT, async {
        loop {
            if let Ok(WsUiEvent::MessageCreated(message)) = events.recv().await {
                break message;
            }
        }
    })
    .await
    .unwrap();
    let frame = serde_json::to_value(WsUiEvent::MessageCreated(created)).unwrap();
    assert_eq!(frame["type"], "message_created");
    assert_eq!(frame["payload"]["id"], sent.response.message_id);
    assert_eq!(frame["payload"]["channel_id"], sent.channel_id);
    assert_ne!(sent.channel_id, MAIN_CHANNEL_ID);

    let reply = h
        .send(
            "subset reply",
            json!({"from_peer":"alpha", "reply_to":sent.response.message_id}),
        )
        .await
        .unwrap();
    let reply_created = timeout(LIMIT, async {
        loop {
            if let Ok(WsUiEvent::MessageCreated(message)) = events.recv().await {
                break message;
            }
        }
    })
    .await
    .unwrap();
    assert_eq!(reply_created.message.id, reply.response.message_id);
    assert_eq!(reply_created.channel_id, sent.channel_id);
    assert_eq!(
        h.state
            .store
            .message_channel_id(ROOM, &reply.response.message_id)
            .unwrap()
            .as_deref(),
        Some(reply_created.channel_id.as_str())
    );
}

#[tokio::test]
async fn t02_unnamed_observer_and_sender_must_also_belong_to_the_channel_and_room() {
    let h = Hub::new();
    let sent = h.send("open", pair()).await.unwrap();
    let outsider = json!({"from_peer":"gamma","channel_id":sent.channel_id});
    assert!(matches!(h.send("outsider", outsider).await, Err(FlockError::PermissionDenied(_))));
    h.state.store.set_room_members(ROOM, &["beta".into(), "gamma".into()]).unwrap();
    for request in [json!({"channel_id":sent.channel_id}), pair(),
        json!({"channel_peers":["beta","delta"]})] {
        assert!(matches!(h.send("stale subset", request).await, Err(FlockError::PermissionDenied(_))));
    }
    assert_eq!(h.state.store.list_room_channels(ROOM).unwrap().len(), 2);
    assert_eq!(h.state.store.list_room_messages(ROOM, 10).unwrap().len(), 1);
    assert_eq!(h.state.store.list_deliveries(None, 10).unwrap().len(), 1);
}

#[tokio::test]
async fn member_removed_before_final_gate_check_leaves_no_channel_message_or_delivery() {
    let h = Hub::new();
    h.block_project_resolution();
    let mut body = request("must be rejected");
    body.as_object_mut().unwrap().extend(
        json!({
            "from_peer":"alpha",
            "channel_peers":["alpha", "beta"],
            "targets":[{"peer_id":"beta", "session_strategy":{"kind":"auto"}}]
        })
        .as_object()
        .unwrap()
        .clone(),
    );
    let req: ChannelSendRequest = serde_json::from_value(body).unwrap();
    let state = Arc::clone(&h.state);
    let send = validate_and_enqueue_channel(&state, req);
    tokio::pin!(send);
    tokio::select! {
        entered = timeout(LIMIT, h.recorder.entered.notified()) => entered.unwrap(),
        result = &mut send => panic!("route did not wait: {result:?}"),
    }
    h.state
        .store
        .set_room_members(ROOM, &["alpha".to_owned()])
        .unwrap();
    h.recorder.release.notify_one();
    assert!(matches!(
        timeout(LIMIT, send).await.unwrap(),
        Err(FlockError::PermissionDenied(_))
    ));
    assert_eq!(h.state.store.list_room_channels(ROOM).unwrap().len(), 1);
    assert!(h.state.store.list_room_messages(ROOM, 20).unwrap().is_empty());
    assert!(h.state.store.list_deliveries(None, 20).unwrap().is_empty());
}

#[tokio::test]
async fn failed_second_delivery_rolls_back_subset_message_and_first_delivery() {
    let h = Hub::new();
    let baseline = h.send("main", json!({})).await.unwrap();
    let mut message = h.message(&baseline);
    message.id = "failed-publication".into();
    let mut delivery = baseline.response.deliveries[0].clone();
    delivery.id = "duplicate-delivery".into();
    delivery.message_id = message.id.clone();
    let key = flock_core::RoomChannelKey::new(&[("node".into(), "beta".into())]).unwrap();
    let store = &h.state.store;
    let result = store.publish_message_with_deliveries(
        &message,
        None,
        Some(&key),
        "Beta",
        "node",
        &[delivery.clone(), delivery],
    );
    assert!(matches!(result, Err(FlockError::Storage(_))));
    assert!(store.room_channel_by_key(ROOM, &key).unwrap().is_none());
    assert!(store.get_message(&message.id).unwrap().is_none());
    assert!(store.get_delivery("duplicate-delivery").unwrap().is_none());
    assert_eq!(store.list_deliveries(None, 20).unwrap().len(), 1);
}

#[tokio::test]
async fn hop_and_echo_guards_use_channel_history_before_limit() {
    let h = Hub::new();
    let ab = h
        .send(
            "first",
            json!({"from_peer":"alpha", "channel_peers":["alpha", "beta"]}),
        )
        .await
        .unwrap();
    assert_eq!(h.message(&ab).hop_count, 1);
    let main = h.send("first", json!({"from_peer":"alpha"})).await.unwrap();
    assert_eq!(h.message(&main).hop_count, 1);
    for n in 0..15 {
        h.send(&format!("noise {n}"), json!({})).await.unwrap();
    }
    for hop in 2..=4 {
        let next = h
            .send(
                &format!("hop {hop}"),
                json!({"from_peer":"alpha", "channel_peers":["beta", "alpha"]}),
            )
            .await
            .unwrap();
        assert_eq!(h.message(&next).hop_count, hop);
        assert_eq!(next.channel_id, ab.channel_id);
    }
    h.send("reset only main", json!({})).await.unwrap();
    assert!(matches!(
        h.send(
            "over",
            json!({"from_peer":"alpha", "channel_id":ab.channel_id})
        )
        .await,
        Err(FlockError::HopLimitExceeded { .. })
    ));
    let ac = h
        .send(
            "another",
            json!({"from_peer":"gamma", "channel_peers":["alpha", "gamma"],
                "targets":[{"peer_id":"alpha"}]}),
        )
        .await
        .unwrap();
    assert_eq!(h.message(&ac).hop_count, 1);
}

#[tokio::test]
async fn concurrent_first_sends_use_publication_order_for_channel_cursor_and_hops() {
    let h = Hub::new();
    h.block_project_resolution();
    let delayed = h.send(
        "slow route",
        json!({
            "from_peer":"alpha", "channel_peers":["beta", "alpha", "gamma"],
            "targets":[{"peer_id":"beta", "session_strategy":{"kind":"auto"}}]
        }),
    );
    tokio::pin!(delayed);
    tokio::select! {
        entered = timeout(LIMIT, h.recorder.entered.notified()) => entered.unwrap(),
        result = &mut delayed => panic!("route did not wait: {result:?}"),
    }
    // Let a different sender win the first allocation while this route awaits its adapter.
    let first = h
        .send(
            "first published",
            json!({
                "from_peer":"gamma", "channel_peers":["alpha", "beta", "gamma"]
            }),
        )
        .await
        .unwrap();
    h.send("unrelated", json!({})).await.unwrap();
    h.recorder.release.notify_one();
    let second = timeout(LIMIT, delayed).await.unwrap().unwrap();
    assert_eq!(first.channel_id, second.channel_id);
    assert_eq!(h.message(&second).hop_count, 2);
    let read = h
        .state
        .hub_inbox()
        .wait_room_messages_in_channel(
            &h.state.store,
            ROOM,
            &first.channel_id,
            None,
            None,
            Some(&first.response.message_id),
            1,
        )
        .await
        .unwrap();
    assert_eq!(read.messages, [h.message(&second)]);
}

#[tokio::test]
async fn shared_existing_session_orders_room_and_channel_batches_under_one_claim() {
    let h = Hub::new();
    h.recorder.block_first.store(true, Ordering::SeqCst);
    let main = h.send("main one", json!({})).await.unwrap();
    let other = h
        .send("main two", json!({"room_id":"other"}))
        .await
        .unwrap();
    let ab = h.send("ab one", pair()).await.unwrap();
    let ab2 = h.send("ab two", pair()).await.unwrap();
    let bc = h
        .send("bc one", json!({"channel_peers":["beta", "gamma"]}))
        .await
        .unwrap();
    let (first, second) = tokio::join!(run_queue_tick(&h.state), run_queue_tick(&h.state));
    first.unwrap();
    second.unwrap();
    timeout(LIMIT, h.recorder.entered.notified()).await.unwrap();
    let late = h.send("later", json!({})).await.unwrap();
    run_queue_tick(&h.state).await.unwrap();
    tokio::task::yield_now().await;
    assert_eq!(h.recorder.calls.lock().unwrap().len(), 1);
    h.recorder.release.notify_one();
    for sent in [&main, &other, &ab, &ab2, &bc] {
        h.delivered(sent).await;
    }
    run_queue_tick(&h.state).await.unwrap();
    h.delivered(&late).await;
    assert_eq!(h.recorder.maximum.load(Ordering::SeqCst), 1);
    let calls = h.recorder.calls.lock().unwrap();
    // Both AB requests own separate reply destinations even in one channel.
    assert_eq!(calls.len(), 6);
    for (call, sent) in calls.iter().zip([&main, &other, &ab, &ab2, &bc, &late]) {
        assert_eq!(call.session_key, SHARED);
        assert_eq!(call.room_id, sent.response.room_id);
        assert_eq!(call.messages.len(), 1);
        assert_eq!(call.messages[0].id, sent.response.message_id);
        assert_eq!(call.messages[0].room_id, call.room_id);
    }
    for i in [0, 1, 5] {
        assert!(
            calls[i].messages[0]
                .content
                .starts_with(&format!("[Flock room={} channel_id=main", calls[i].room_id))
        );
    }
    for i in [2, 3] {
        let header = &calls[i].messages[0].content;
        assert!(header.starts_with(&format!("[Flock room={ROOM} channel_id={}", ab.channel_id)));
        assert!(header.contains("alpha, beta"));
    }
    assert!(
        calls[4].messages[0]
            .content
            .contains(&format!("channel_id={}", bc.channel_id))
    );
    assert_eq!(h.message(&ab).content, "ab one");
    assert!(format_batched_prompt(&calls[0].messages).contains("channel_id=main"));
}

#[tokio::test]
async fn independent_channel_debounce_does_not_extend_a_ready_sibling() {
    let h = Hub::new();
    let mut peer = h.state.store.get_peer("beta").unwrap().unwrap();
    peer.permissions.debounce_ms = 60_000;
    h.state.store.upsert_peer(&peer).unwrap();
    let quiet = h.send("ready", pair()).await.unwrap();
    let busy = h.send("still waiting", json!({})).await.unwrap();
    run_queue_tick(&h.state).await.unwrap();
    assert_eq!(h.status(&quiet), DeliveryStatus::Debouncing);
    h.state
        .store
        .update_delivery(
            &quiet.response.deliveries[0].id,
            DeliveryStatus::Debouncing,
            None,
            None,
            None,
            Some(Some(now_unix_ms() - 1)),
            None,
        )
        .unwrap();
    h.send("reset main only", json!({})).await.unwrap();
    run_queue_tick(&h.state).await.unwrap();
    h.delivered(&quiet).await;
    assert_eq!(h.status(&busy), DeliveryStatus::Debouncing);
    assert_eq!(h.recorder.calls.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn direct_adapter_reply_stays_in_parent_channel() {
    let h = Hub::new();
    h.recorder.reply.store(true, Ordering::SeqCst);
    let ab = h.send("turn", pair()).await.unwrap();
    run_queue_tick(&h.state).await.unwrap();
    h.delivered(&ab).await;
    let messages = h
        .state
        .store
        .list_room_messages_in_channel(ROOM, &ab.channel_id, 2)
        .unwrap();
    assert_eq!(messages.len(), 2);
    assert_eq!(messages[1].reply_to.as_ref(), Some(&ab.response.message_id));
    assert_eq!(messages[1].content, "adapter answer");
    assert!(
        h.state
            .store
            .list_room_messages_in_channel(ROOM, "main", 1)
            .unwrap()
            .is_empty()
    );
}

#[tokio::test]
async fn registered_ab_waiter_never_absorbs_or_acks_main_or_bc() {
    let h = Hub::new();
    let anchor = h.send("anchor", pair()).await.unwrap();
    let base = h.http().await;
    let url = format!(
        "{base}/api/v1/rooms/{ROOM}/wait?exclude_peer=beta&session_id={SHARED}&channel_id={}&after_message_id={}&timeout_secs=8",
        anchor.channel_id, anchor.response.message_id
    );
    let wait = tokio::spawn(async move {
        client()
            .get(url)
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .json::<Value>()
            .await
            .unwrap()
    });
    let inbox = h.state.hub_inbox();
    timeout(LIMIT, async {
        while !inbox.has_channel_peer_waiter(ROOM, &anchor.channel_id, "beta", Some(SHARED)) {
            sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap();
    assert!(!inbox.has_room_peer_waiter(ROOM, "beta", Some(SHARED)));
    let main = h.send("not AB", json!({})).await.unwrap();
    // The old AC fixture addressed beta outside the channel. It must now
    // be rejected before it allocates a channel or leaves any delivery.
    let channels = h.state.store.list_room_channels(ROOM).unwrap().len();
    let messages = h.state.store.list_room_messages(ROOM, 20).unwrap().len();
    let deliveries = h.state.store.list_deliveries(None, 20).unwrap().len();
    assert!(matches!(
        h.send("outside AC", json!({"channel_peers":["alpha", "gamma"]})).await,
        Err(FlockError::InvalidRequest(reason)) if reason.contains("not a participant")
    ));
    assert_eq!(h.state.store.list_room_channels(ROOM).unwrap().len(), channels);
    assert_eq!(h.state.store.list_room_messages(ROOM, 20).unwrap().len(), messages);
    assert_eq!(h.state.store.list_deliveries(None, 20).unwrap().len(), deliveries);
    // The same beta session is legitimately addressed in a different channel.
    let bc = h
        .send("still not AB", json!({"channel_peers":["beta", "gamma"]}))
        .await
        .unwrap();
    assert_ne!(bc.channel_id, anchor.channel_id);
    assert_eq!(bc.response.deliveries[0].target_peer, "beta");
    assert!(matches!(
        inbox
            .wait_room_messages_in_channel(
                &h.state.store,
                ROOM,
                &anchor.channel_id,
                Some("beta"),
                Some(SHARED),
                Some(&main.response.message_id),
                1
            )
            .await,
        Err(FlockError::InvalidRequest(_))
    ));
    assert!(!wait.is_finished());
    let ab = h.send("yes AB", pair()).await.unwrap();
    let response = wait.await.unwrap();
    assert_eq!(response["channel_id"], ab.channel_id);
    assert_eq!(response["messages"].as_array().unwrap().len(), 1);
    assert_eq!(
        response["messages"][0]["message_id"],
        ab.response.message_id
    );
    assert_eq!(h.status(&ab), DeliveryStatus::Delivered);
    ack_consumed_channel_deliveries(
        &h.state,
        "beta",
        Some(SHARED),
        ROOM,
        &ab.channel_id,
        &[
            main.response.message_id.clone(),
            bc.response.message_id.clone(),
        ],
    )
    .await;
    assert_eq!(h.status(&main), DeliveryStatus::Queued);
    assert_eq!(h.status(&bc), DeliveryStatus::Queued);
    assert_eq!(h.status(&anchor), DeliveryStatus::Queued);
    // A second AB wait holds only newer AB work. The old anchor is behind
    // its cursor and must reach the adapter along with main and BC.
    let mut held = Box::pin(inbox.wait_room_messages_in_channel(
        &h.state.store,
        ROOM,
        &ab.channel_id,
        Some("beta"),
        Some(SHARED),
        Some(&ab.response.message_id),
        30,
    ));
    assert!(futures_util::poll!(&mut held).is_pending());
    let next_ab = h.send("next AB", pair()).await.unwrap();
    run_queue_tick(&h.state).await.unwrap();
    h.delivered(&anchor).await;
    h.delivered(&main).await;
    h.delivered(&bc).await;
    assert_eq!(h.status(&next_ab), DeliveryStatus::Queued);
    {
        let calls = h.recorder.calls.lock().unwrap();
        let inputs: Vec<_> = calls
            .iter()
            .flat_map(|r| r.messages.iter().map(|m| &m.id))
            .collect();
        assert_eq!(
            inputs,
            [
                &anchor.response.message_id,
                &main.response.message_id,
                &bc.response.message_id
            ]
        );
    }
    let mut page = timeout(LIMIT, held).await.unwrap().unwrap();
    assert_eq!(page.messages, [h.message(&next_ab)]);
    page.acknowledge(&h.state, &ab.channel_id, Some(SHARED))
        .await;
    assert_eq!(h.status(&next_ab), DeliveryStatus::Delivered);
    run_queue_tick(&h.state).await.unwrap();
    assert_eq!(h.recorder.calls.lock().unwrap().len(), 3);
    assert!(!inbox.has_channel_peer_waiter(ROOM, &ab.channel_id, "beta", None));
}

fn client() -> reqwest::Client {
    reqwest::Client::builder()
        .no_proxy()
        .timeout(LIMIT)
        .build()
        .unwrap()
}

async fn tool(base: &str, peer: &str, name: &str, args: Value) -> Value {
    let client = client();
    let post = || {
        client
            .post(format!("{base}/mcp?peer={peer}"))
            .header("Accept", "application/json, text/event-stream")
    };
    let init = post().json(&json!({"jsonrpc":"2.0", "id":1, "method":"initialize", "params":{
        "protocolVersion":"2025-03-26", "capabilities":{}, "clientInfo":{"name":"channels-test", "version":"1"}
    }})).send().await.unwrap().error_for_status().unwrap();
    let sid = init.headers()["mcp-session-id"].clone();
    init.bytes().await.unwrap();
    post()
        .header("Mcp-Session-Id", sid.clone())
        .json(&json!({"jsonrpc":"2.0", "method":"notifications/initialized"}))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();
    let body = post()
        .header("Mcp-Session-Id", sid)
        .json(&json!({"jsonrpc":"2.0", "id":2, "method":"tools/call",
        "params":{"name":name, "arguments":args}}))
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
            .unwrap()
    });
    assert!(
        rpc.get("error").is_none() && rpc["result"]["isError"] != true,
        "{rpc}"
    );
    serde_json::from_str(rpc["result"]["content"][0]["text"].as_str().unwrap()).unwrap()
}

#[tokio::test]
async fn room_readers_see_all_channels_and_filters_precede_limit_over_mcp_and_http() {
    let h = Hub::new();
    let base = h.http().await;
    let room_url = format!("{base}/api/v1/rooms/{ROOM}");
    let status = client()
        .get(format!("{base}/api/v1/status"))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json::<Value>()
        .await
        .unwrap();
    assert_eq!(status["local_node_id"], h.state.federation.config_snapshot().await.node_id);
    let mut body = request("first");
    body["channel_peers"] = json!(["alpha", "beta"]);
    let first = client()
        .post(format!("{room_url}/messages"))
        .json(&body)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json::<Value>()
        .await
        .unwrap();
    let mut second = request("second");
    second["from_peer"] = json!("alpha");
    second["channel_id"] = first["channel_id"].clone();
    second["channel_peers"] = json!(["beta", "alpha"]);
    let sent = tool(&base, "alpha", "flock_send", second).await;
    assert_ne!(sent["channel_id"], "main");
    assert_eq!(sent["channel_id"], first["channel_id"]);
    for i in 0..4 {
        h.send(&format!("noise {i}"), json!({})).await.unwrap();
    }
    let all = tool(
        &base,
        "delta",
        "flock_room_history",
        json!({"room_id": ROOM}),
    )
    .await;
    assert_eq!(all["messages"].as_array().unwrap().len(), 6);
    let filtered = tool(
        &base,
        "delta",
        "flock_room_history",
        json!({"room_id":ROOM, "channel_id":sent["channel_id"], "limit":1}),
    )
    .await;
    assert_eq!(filtered["messages"].as_array().unwrap().len(), 1);
    let latest = &filtered["messages"][0];
    assert_eq!(latest["id"], sent["message_id"]);
    assert_eq!(latest["channel_id"], sent["channel_id"]);
    let waited = tool(
        &base,
        "beta",
        "flock_wait_inbox",
        json!({"room_id":ROOM, "channel_id":sent["channel_id"],
        "session_id":SHARED, "after_message_id":first["message_id"], "timeout_secs":1}),
    )
    .await;
    assert_eq!(waited["messages"].as_array().unwrap().len(), 1);
    assert_eq!(waited["messages"][0]["channel_id"], sent["channel_id"]);
    let http = client()
        .get(format!(
            "{room_url}/messages?channel_id={}&limit=1",
            sent["channel_id"].as_str().unwrap()
        ))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json::<Value>()
        .await
        .unwrap();
    // The first read preceded the claim. A later snapshot must report the new
    // state while preserving every non-delivery field from the MCP projection.
    assert_eq!(waited["messages"][0]["claimed_now"], true);
    assert_eq!(waited["messages"][0]["action_required"], true);
    assert_eq!(latest["pending_for"], json!(["beta"]));
    let current = &http["messages"][0];
    assert_eq!(current["pending_for"], json!([]));
    assert_eq!(current["action_required"], false);
    assert_eq!(current["deliveries"][0]["status"], "delivered");
    let after = tool(
        &base,
        "delta",
        "flock_room_history",
        json!({"room_id": ROOM, "channel_id": sent["channel_id"], "limit": 1}),
    )
    .await;
    assert_eq!(http["messages"], after["messages"]);
    let mut stable = latest.clone();
    // Claiming advances the shared evidence revision. It cannot deliver
    // the answer. All other fields still have to agree byte-for-byte.
    assert_eq!(current["request_status"], "pending_answer");
    assert_eq!(current["root_request_status_rev"], current["request_status_rev"]);
    assert_eq!(latest["root_request_status_rev"], latest["request_status_rev"]);
    assert!(current["request_status_rev"].as_u64().unwrap() > latest["request_status_rev"].as_u64().unwrap());
    for key in [
        "deliveries", "pending_for", "requires_action_for", "request_status_rev",
        "root_request_status_rev",
    ] {
        stable[key] = current[key].clone();
    }
    assert_eq!(current, &stable);
    // Provisioned replica metadata is selectable by ID but has no history yet.
    h.state
        .store
        .ensure_room_channel(
            ROOM,
            &flock_core::RoomChannelKey::new(&[("node".into(), "delta".into())]).unwrap(),
            "D",
            "alpha",
            flock_store::RoomChannelRole::Replica,
            Some("reserved"),
        )
        .unwrap();
    let response = client()
        .get(format!("{room_url}/channels"))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json::<Value>()
        .await
        .unwrap();
    let channels = response["channels"].as_array().unwrap();
    assert_eq!(channels.len(), 2);
    assert_eq!(channels[0]["channel_id"], "main");
    assert_eq!(channels[0]["message_count"], 4);
    assert_eq!(channels[1]["channel_id"], sent["channel_id"]);
    assert_eq!(channels[1]["message_count"], 2);
    assert_eq!(channels[1]["last_at"], latest["created_at"]);
}

#[test]
fn reject_reserved_channel_ids_and_noncanonical_participants() {
    let store = FlockStore::open_in_memory().unwrap();
    store.ensure_room(Some(ROOM), None).unwrap();
    assert!(canonical_channel_key(&[("n\u{feff}".into(), "alpha".into())]).is_err());
    for peer in ["@alpha", "a:b", "a b", "a\u{feff}b", "all", "human", ""] {
        assert!(
            canonical_channel_key(&[("node".into(), peer.into())]).is_err(),
            "{peer}"
        );
    }
    let peers = [("n".into(), "alpha".into())];
    for id in ["mAiN", "", " ", "a b"] {
        assert!(
            store
                .ensure_room_channel(
                    ROOM,
                    &flock_core::RoomChannelKey::new(&peers).unwrap(),
                    "A",
                    "alpha",
                    flock_store::RoomChannelRole::Authority,
                    Some(id)
                )
                .is_err()
        );
    }
}

#[tokio::test]
async fn linked_room_needs_authority_mapping_before_local_use() {
    let h = Hub::new();
    let sql = rusqlite::Connection::open(h._home.path().join("flock.db")).unwrap();
    sql.execute("INSERT INTO federation_room_links(local_room_id, remote_hub_id, remote_room_id,
        remote_peer_id, local_peer_id, updated_at) VALUES (?1, 'other-hub', 'remote-room', 'gamma', 'beta', 0)", [ROOM]).unwrap();
    assert!(matches!(
        h.send("no authority", pair()).await,
        Err(FlockError::InvalidRequest(_))
    ));
    assert_eq!(h.state.store.list_room_channels(ROOM).unwrap().len(), 1);
    let assigned = h
        .state
        .store
        .ensure_room_channel(
            ROOM,
            &flock_core::RoomChannelKey::new(&[(
                h.state.federation.config_snapshot().await.node_id,
                "beta".into(),
            )]).unwrap(),
            "B",
            "alpha",
            flock_store::RoomChannelRole::Replica,
            Some("assigned"),
        )
        .unwrap();
    let sent = h
        .send("existing mapping", json!({"channel_id":"assigned"}))
        .await
        .unwrap();
    assert_eq!(sent.channel_id, assigned.channel_id);
}

#[tokio::test]
async fn main_only_runtime_and_ws_prompts_have_the_same_explicit_header() {
    let h = Hub::new();
    let sent = h.send("raw text", json!({})).await.unwrap();
    run_queue_tick(&h.state).await.unwrap();
    h.delivered(&sent).await;
    let raw = h.message(&sent);
    assert_eq!(raw.content, "raw text");
    let header = format!("[Flock room={ROOM} channel_id=main label=\"Main\"]\n");
    assert!(format_batched_prompt(std::slice::from_ref(&raw)).starts_with(&header));
    let subset = format_channel_prompt(&[raw], "s7", "alpha, beta");
    assert!(subset.starts_with("[Flock room=design channel_id=s7 label=\"alpha, beta\"]\n"));
    assert_eq!(
        h.recorder.calls.lock().unwrap()[0].messages[0].content,
        format!("{header}raw text")
    );
}

#[tokio::test]
async fn existing_session_whitespace_cannot_create_an_independent_owner() {
    let h = Hub::new();
    h.recorder.block_first.store(true, Ordering::SeqCst);
    let main = h.send("first", json!({})).await.unwrap();
    run_queue_tick(&h.state).await.unwrap();
    timeout(LIMIT, h.recorder.entered.notified()).await.unwrap();
    let ab = h.send("second", json!({"channel_peers":["alpha", "beta"], "targets":[{
        "peer_id":"@BETA-alias", "session_strategy":{"kind":"existing", "session_id":" shared "}
    }]})).await.unwrap();
    assert_eq!(
        ab.response.deliveries[0].target_session.as_deref(),
        Some(SHARED)
    );
    run_queue_tick(&h.state).await.unwrap();
    tokio::task::yield_now().await;
    assert_eq!(h.recorder.calls.lock().unwrap().len(), 1);
    h.recorder.release.notify_one();
    h.delivered(&main).await;
    run_queue_tick(&h.state).await.unwrap();
    h.delivered(&ab).await;
    assert_eq!(h.recorder.maximum.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn fallback_deduplicates_by_stream_even_after_more_than_fifty_messages() {
    let h = Hub::new();
    h.recorder.reply.store(true, Ordering::SeqCst);
    h.recorder.block_first.store(true, Ordering::SeqCst);
    let ab = h.send("question", pair()).await.unwrap();
    run_queue_tick(&h.state).await.unwrap();
    timeout(LIMIT, h.recorder.entered.notified()).await.unwrap();
    let posted = explicit_answer(&h, &ab).await;
    for i in 0..51 {
        h.state
            .store
            .insert_message_in_channel(&fixture_message(&format!("later-{i}")), &ab.channel_id)
            .unwrap();
    }
    h.recorder.release.notify_one();
    h.delivered(&ab).await;
    let history = h
        .state
        .store
        .list_room_messages_in_channel(ROOM, &ab.channel_id, 100)
        .unwrap();
    assert_eq!(history.iter().filter(|m| m.from_peer == "beta").count(), 1);
    assert_eq!(history[1].id, posted.response.message_id);
    assert_eq!(history[1].content, "adapter answer");
    assert_eq!(posted.response.deliveries[0].target_peer, "human");
}

// Use the real explicit return path. A raw history insert carries neither
// turn identity nor recipient evidence, so it cannot suppress an answer.
async fn explicit_answer(h: &Hub, question: &ChannelSendResponse) -> ChannelSendResponse {
    h.send("adapter answer", json!({
        "from_peer":"beta", "from_session":SHARED, "reply_to":question.response.message_id,
        "channel_id":question.channel_id, "purpose":"final",
        "targets":[{"peer_id":"human","session_strategy":{"kind":"auto"}}]
    })).await.unwrap()
}

#[tokio::test]
async fn raw_history_with_same_parent_cannot_claim_a_completion_or_its_usage() {
    let h = Hub::new();
    h.recorder.reply.store(true, Ordering::SeqCst);
    h.recorder.usage.store(true, Ordering::SeqCst);
    h.recorder.block_first.store(true, Ordering::SeqCst);
    let ab = h.send("question", pair()).await.unwrap();
    run_queue_tick(&h.state).await.unwrap();
    timeout(LIMIT, h.recorder.entered.notified()).await.unwrap();
    let mut posted = fixture_message("posted");
    posted.from_peer = "beta".into();
    posted.from_session = Some(SHARED.into());
    posted.reply_to = Some(ab.response.message_id.clone());
    h.state.store.insert_message_in_channel(&posted, &ab.channel_id).unwrap();
    h.recorder.release.notify_one();
    h.delivered(&ab).await;
    let rows = h.state.store.list_room_messages_in_channel(ROOM, &ab.channel_id, 10).unwrap();
    assert_eq!(rows.len(), 3);
    assert_eq!(rows[1], posted);
    assert_eq!(rows[2].content, "adapter answer");
    assert!(rows[2].token_usage.is_some());
    assert_eq!(rows[2].reply_to.as_deref(), Some(ab.response.message_id.as_str()));
}

#[tokio::test]
async fn another_stream_neither_suppresses_fallback_nor_receives_its_usage() {
    for reply in [true, false] {
        let h = Hub::new();
        h.recorder.reply.store(reply, Ordering::SeqCst);
        h.recorder.usage.store(true, Ordering::SeqCst);
        h.recorder.block_first.store(true, Ordering::SeqCst);
        let ab = h.send("usage", pair()).await.unwrap();
        run_queue_tick(&h.state).await.unwrap();
        timeout(LIMIT, h.recorder.entered.notified()).await.unwrap();
        let mut other = fixture_message("other-stream");
        other.from_peer = "beta".into();
        other.from_session = Some(SHARED.into());
        if !reply {
            let actual = explicit_answer(&h, &ab).await;
            assert_eq!(actual.channel_id, ab.channel_id);
        }
        h.state.store.insert_message(&other).unwrap();
        h.recorder.release.notify_one();
        h.delivered(&ab).await;
        assert!(
            h.state
                .store
                .get_message(&other.id)
                .unwrap()
                .unwrap()
                .token_usage
                .is_none()
        );
        let history = h
            .state
            .store
            .list_room_messages_in_channel(ROOM, &ab.channel_id, 3)
            .unwrap();
        assert_eq!(history.len(), 2);
        assert_eq!(history[1].content, "adapter answer");
        assert!(history[1].token_usage.is_some());
    }
}

#[tokio::test]
async fn remote_and_cloud_cannot_claim_channel_even_after_endpoint_change() {
    let h = Hub::new();
    let ab = h.send("local", pair()).await.unwrap();
    h.state
        .store
        .set_room_cloud_opt_in_peers(ROOM, &["beta".into()])
        .unwrap();
    let mut peer = h.state.store.get_peer("beta").unwrap().unwrap();
    for endpoint in [
        PeerEndpoint::Remote {
            url: "http://127.0.0.1:1".into(),
            auth_ref: None,
            remote_hub_id: None,
            remote_peer_id: None,
            remote_harness_kind: None,
        },
        PeerEndpoint::CloudPull {
            node_id: Some("other-node".into()),
            token_id: None,
        },
    ] {
        peer.endpoint = endpoint;
        h.state.store.upsert_peer(&peer).unwrap();
        assert!(matches!(
            h.send("no fallback", json!({"reply_to":ab.response.message_id}))
                .await,
            Err(FlockError::InvalidRequest(_))
        ));
    }
    let main = h.send("still supported", json!({})).await.unwrap();
    let claims = h
        .state
        .store
        .claim_cloud_inbox_deliveries("beta", 1, 60_000, now_unix_ms())
        .unwrap();
    assert_eq!(claims.len(), 1);
    assert_eq!(claims[0].1.id, main.response.message_id);
    assert!(
        h.state
            .store
            .ack_cloud_deliveries(
                "beta",
                &[ab.response.deliveries[0].id.clone()],
                now_unix_ms()
            )
            .is_err()
    );
    run_queue_tick(&h.state).await.unwrap();
    assert_eq!(h.status(&ab), DeliveryStatus::Failed);
    assert!(h.recorder.calls.lock().unwrap().is_empty());
}
