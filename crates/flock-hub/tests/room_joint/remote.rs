//! Shared by the full demo and the focused T20/T21 runner. Both hubs use
//! real loopback HTTP and WebSocket transports. Only the native DSH client
//! and CloudPull consumer are controlled by this test.
use flock_core::{
    DeliveryRecord, DeliveryStatus, DispatchPreference, FEDERATION_HISTORY_ID_PREFIX, HarnessKind,
    PeerEndpoint, PeerPermissions, PeerProfile, RemoteHubMode, RemoteHubRecord,
    UpdateFederationConfigRequest, generate_federation_token, now_unix_ms,
};
use flock_hub::{HubState, build_router, federation, queue::run_queue_tick};
use flock_store::FlockStore;
use futures_util::{SinkExt, StreamExt};
use reqwest::{Client, RequestBuilder};
use serde_json::{Value, json};
use std::{path::Path, sync::Arc, time::Duration};
use tokio::{
    net::{TcpListener, TcpStream},
    time::{sleep, timeout},
};
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream, connect_async, tungstenite::Message};

type Socket = WebSocketStream<MaybeTlsStream<TcpStream>>;
const LIMIT: Duration = Duration::from_secs(12);
const ROOM: &str = "R-remote";
const SEND: &str = "rooms/R-remote/human-message";
const TARGET: &str = "worker:dsh";
const INPUT: &str = "检查项目并给出最终结论";
const OUTPUT: &str = "远端复核完成，检查通过。";
struct Node {
    state: Arc<HubState>,
    base: String,
    admin: String,
    peer: String,
    http: Client,
    server: tokio::task::JoinHandle<()>,
}

impl Drop for Node {
    fn drop(&mut self) {
        self.server.abort();
    }
}

async fn ok(request: RequestBuilder) -> Value {
    let response = request.send().await.unwrap();
    let status = response.status();
    let body = response.text().await.unwrap();
    assert!(status.is_success(), "HTTP {status} {body}");
    serde_json::from_str(&body).unwrap()
}

async fn send_frame(ws: &mut Socket, value: Value) {
    ws.send(Message::Text(value.to_string().into()))
        .await
        .unwrap();
}

async fn frame(ws: &mut Socket, kind: &str) -> Value {
    timeout(LIMIT, async {
        loop {
            let raw = ws.next().await.unwrap().unwrap();
            if raw.is_text() {
                let v: Value = serde_json::from_str(raw.to_text().unwrap()).unwrap();
                if v["type"] == kind {
                    return v;
                }
            }
        }
    })
    .await
    .unwrap_or_else(|_| panic!("missing WS event {kind}"))
}

fn value<'a>(v: &'a Value, key: &str) -> &'a str {
    v[key]
        .as_str()
        .unwrap_or_else(|| panic!("missing {key} in {v}"))
}

impl Node {
    async fn start(home: &Path) -> Self {
        std::fs::create_dir_all(home).unwrap();
        let store = FlockStore::open(home).unwrap();
        let admin = generate_federation_token();
        let peer = generate_federation_token();
        let mut state = HubState::with_tokens(store, Some(peer.clone()), Some(admin.clone()));
        Arc::get_mut(&mut state).unwrap().runtime_adapters.clear();
        state
            .federation
            .update_config(UpdateFederationConfigRequest {
                enabled: Some(true),
                discoverable: Some(false),
                ..Default::default()
            })
            .await
            .unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let app = build_router(state.clone())
            .into_make_service_with_connect_info::<std::net::SocketAddr>();
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        Self {
            state,
            base,
            admin,
            peer,
            http: Client::builder().no_proxy().timeout(LIMIT).build().unwrap(),
            server,
        }
    }
    async fn node_id(&self) -> String {
        self.state.federation.config_snapshot().await.node_id
    }
    async fn allow(&self, node: String) -> String {
        let token = generate_federation_token();
        self.state
            .federation
            .add_paired_inbound_token("demo".into(), token.clone(), Some(node))
            .await
            .unwrap();
        token
    }
    async fn link(&self, name: &str, other: &Self, dial: bool) -> RemoteHubRecord {
        let hub = RemoteHubRecord {
            id: name.into(),
            display_name: name.into(),
            peer_prefix: name.into(),
            mode: RemoteHubMode::Paired,
            remote_node_id: Some(other.node_id().await),
            url: other.base.clone(),
            auth_token: other.allow(self.node_id().await).await,
            os: None,
            fallback_urls: vec![],
            enabled: dial,
            auto_sync_peers: false,
            exposed_remote_peers: None,
            last_seen_at: None,
            last_error: None,
            created_at: 1,
            updated_at: 1,
        };
        self.state.store.upsert_remote_hub(&hub).unwrap();
        hub
    }
    async fn socket(&self, path: &str, auth: &str) -> Socket {
        connect_async(format!(
            "{}/ws/{path}?token={auth}",
            self.base.replace("http://", "ws://")
        ))
        .await
        .unwrap()
        .0
    }
    fn post(&self, path: &str, v: &Value) -> RequestBuilder {
        self.http
            .post(format!("{}/api/v1/{path}", self.base))
            .bearer_auth(&self.admin)
            .json(v)
    }
    async fn submit(&self, mut draft: Value) -> Value {
        let plan = ok(self.post(&format!("{SEND}/preview"), &draft)).await;
        assert_eq!(plan["channel_id"], "main");
        assert_eq!(
            plan["targets"].as_array().unwrap().len(),
            draft["targets"].as_array().unwrap().len()
        );
        draft["preview_fingerprint"] = plan["fingerprint"].clone();
        let sent = ok(self.post(SEND, &draft)).await;
        assert_eq!(sent["channel_id"], "main");
        assert_eq!(sent["message_id"], sent["request_id"]);
        let retry = ok(self.post(SEND, &draft)).await;
        assert_eq!(sent["message_id"], retry["message_id"]);
        assert_eq!(sent["deliveries"], retry["deliveries"]);
        run_queue_tick(&self.state).await.unwrap();
        sent
    }
    async fn wait_status(
        &self,
        message: &str,
        peer: &str,
        expected: DeliveryStatus,
    ) -> DeliveryRecord {
        let routes = || {
            self.state
                .store
                .list_deliveries_for_message(message)
                .unwrap()
        };
        timeout(LIMIT, async {
            loop {
                if let Some(row) = routes()
                    .into_iter()
                    .find(|d| d.target_peer == peer && d.status == expected)
                {
                    return row;
                }
                sleep(Duration::from_millis(15)).await;
            }
        })
        .await
        .unwrap_or_else(|_| panic!("expected {peer} {expected}, got {:?}", routes()))
    }
}

fn draft(op: &str, text: &str, session: &str) -> Value {
    json!({"op_id":op,"content":text,"targets":[TARGET],
        "routes":[{"peer_id":TARGET,"session_strategy":{"kind":"existing","session_id":session}}]})
}

async fn connect_adapter(worker: &Node, project: &Path) -> Socket {
    let mut peer = worker.state.store.get_peer("dsh").unwrap().unwrap();
    peer.permissions.debounce_ms = 0;
    peer.permissions.max_retries = 0;
    peer.permissions.dispatch_preference = DispatchPreference::AppOnly;
    worker.state.store.upsert_peer(&peer).unwrap();
    let mut client = worker.socket("adapter/dsh", &worker.peer).await;
    send_frame(
        &mut client,
        json!({"type":"hello","peer_id":"dsh","capabilities":["chat"]}),
    )
    .await;
    send_frame(
        &mut client,
        json!({"type":"sessions_snapshot","peer_id":"dsh","sessions":[
            {"peer_id":"dsh","session_id":"D2","workspace_path":project,"run_state":"idle"},
            {"peer_id":"dsh","session_id":"D3","workspace_path":project,"run_state":"busy"}
        ]}),
    )
    .await;
    timeout(LIMIT, async {
        while worker
            .state
            .store
            .get_session("dsh", "D3")
            .unwrap()
            .is_none()
        {
            sleep(Duration::from_millis(15)).await;
        }
    })
    .await
    .expect("adapter did not register its sessions");
    client
}

async fn capability_checks(origin: &Node, worker: &Node) -> Value {
    let store = &origin.state.store;
    store
        .upsert_peer(&PeerProfile {
            id: "cloud-test".into(),
            display_name: "Cloud".into(),
            aliases: vec![],
            harness_kind: HarnessKind::Cloud,
            capabilities: vec!["chat".into()],
            description: String::new(),
            endpoint: PeerEndpoint::CloudPull {
                node_id: Some("cloud-node".into()),
                token_id: None,
            },
            permissions: PeerPermissions {
                can_be_called: true,
                ..Default::default()
            },
        })
        .unwrap();
    store.ensure_room(Some(ROOM), None).unwrap();
    store
        .set_room_members(ROOM, &[TARGET.into(), "cloud-test".into(), "dsh".into()])
        .unwrap();
    store
        .set_room_cloud_opt_in_peers(ROOM, &["cloud-test".into()])
        .unwrap();
    for target in [TARGET, "cloud-test"] {
        let rejected = json!({"op_id":format!("unsupported-{target}"),"content":"subset",
            "channel_peers":["dsh",target],"targets":[target]});
        for suffix in ["/preview", ""] {
            let res = origin
                .post(&format!("{SEND}{suffix}"), &rejected)
                .send()
                .await
                .unwrap();
            let status = res.status();
            let text = res.text().await.unwrap();
            assert!(
                status.is_client_error() && text.contains("channel-aware"),
                "{status}: {text}"
            );
        }
    }
    assert_eq!(store.list_room_channels(ROOM).unwrap().len(), 1);
    assert!(store.list_room_messages(ROOM, 1).unwrap().is_empty());
    assert!(worker.state.store.list_rooms().unwrap().is_empty());
    let token = origin.allow("cloud-node".into()).await;
    let sent = origin
        .submit(json!({"op_id":"cloud-main","targets":["cloud-test"],"content":"cloud control"}))
        .await;
    // Explicitly unsupported fields must never be discarded by a legacy
    // deserializer before a reply is appended or an inbox lease is acquired.
    let inbox_url = format!(
        "{}/api/v1/federation/inbox?target_peer=cloud-test",
        origin.base
    );
    let unsupported = origin
        .http
        .get(format!("{inbox_url}&channel_id=c1"))
        .bearer_auth(&token)
        .send()
        .await
        .unwrap();
    assert!(unsupported.status().is_client_error());
    let unsupported = origin
        .http
        .post(format!("{}/api/v1/federation/reply", origin.base))
        .bearer_auth(&token)
        .json(&json!({"room_id":ROOM,"reply_to":sent["message_id"],
            "channel_id":"c1","content":"must not downgrade"}))
        .send()
        .await
        .unwrap();
    assert!(unsupported.status().is_client_error());
    assert_eq!(store.list_room_messages(ROOM, 10).unwrap().len(), 1);
    assert_eq!(
        store
            .list_deliveries_for_message(value(&sent, "message_id"))
            .unwrap()[0]
            .attempts,
        0
    );
    let inbox = ok(origin.http.get(&inbox_url).bearer_auth(&token)).await;
    assert_eq!(inbox["items"].as_array().unwrap().len(), 1);
    let item = &inbox["items"][0];
    assert_eq!(item["message_id"], sent["message_id"]);
    let ack = ok(origin
        .http
        .post(format!("{}/api/v1/federation/inbox/ack", origin.base))
        .bearer_auth(&token)
        .json(&json!({"target_peer":"cloud-test","delivery_id":item["delivery_id"]})))
    .await;
    assert_eq!(ack["acked_ids"], json!([item["delivery_id"]]));
    let delivered = origin
        .wait_status(
            value(&sent, "message_id"),
            "cloud-test",
            DeliveryStatus::Delivered,
        )
        .await;
    assert_eq!(delivered.attempts, 1);
    json!({"event":"capabilities","at":now_unix_ms(),"subset_rejected":[TARGET,"cloud-test"],
        "wrong_deliveries":0,"cloud_main_ack":item["delivery_id"],"cloud_claims":delivered.attempts})
}

async fn replay(
    origin: &Node,
    peer: &PeerProfile,
    delivery: &DeliveryRecord,
    expected: &DeliveryRecord,
) {
    let msg = origin
        .state
        .store
        .get_message(&delivery.message_id)
        .unwrap()
        .unwrap();
    let ack = origin
        .state
        .federation
        .dispatch_message_to_remote(&origin.state, peer, &msg, delivery, &msg.content)
        .await
        .unwrap();
    assert_eq!(
        ack.remote_delivery_id.as_deref(),
        Some(expected.id.as_str())
    );
    assert_eq!(ack.remote_status, Some(expected.status));
}

async fn reconnect(origin: &Node, link: &RemoteHubRecord) {
    let old = origin
        .state
        .federation
        .get_active_conn_for_hub(link)
        .await
        .unwrap();
    old.close_notify.notify_one();
    timeout(LIMIT, async {
        loop {
            if let Some(conn) = origin.state.federation.get_active_conn_for_hub(link).await
                && conn.conn_id != old.conn_id
            {
                assert!(old.disconnected.load(std::sync::atomic::Ordering::Acquire));
                return;
            }
            sleep(Duration::from_millis(15)).await;
        }
    })
    .await
    .expect("supervisor did not replace the severed connection");
}

pub async fn demo(path: &Path) -> Value {
    let origin = Node::start(&path.join("rooms.db")).await;
    let worker = Node::start(&path.join("remote.db")).await;
    let project = path.join("remote-project");
    std::fs::create_dir_all(&project).unwrap();
    let mut client = connect_adapter(&worker, &project).await;
    let link = origin.link("worker", &worker, true).await;
    worker.link("origin", &origin, false).await;
    let mut peers = federation::build_local_peer_descriptors(&worker.state).await;
    peers.retain(|p| p.id == "dsh");
    assert_eq!(peers.len(), 1);
    assert!(peers[0].online);
    origin
        .state
        .federation
        .sync_remote_peers_to_store(&origin.state, &link, &peers)
        .await;
    let store = &origin.state.store;
    let remote = &worker.state.store;
    let mut peer = store.get_peer(TARGET).unwrap().unwrap();
    peer.permissions.debounce_ms = 0;
    peer.permissions.max_retries = 0;
    store.upsert_peer(&peer).unwrap();
    federation::spawn_federation_workers(worker.state.clone());
    federation::spawn_federation_workers(origin.state.clone());
    timeout(LIMIT, async {
        while !origin.state.federation.is_remote_peer_online(&peer).await {
            sleep(Duration::from_millis(15)).await;
        }
    })
    .await
    .expect("no worker handshake");
    let mut events = vec![capability_checks(&origin, &worker).await];
    let mut ui = origin.socket("ui", &origin.admin).await;
    frame(&mut ui, "snapshot").await;
    store
        .insert_message(
            &serde_json::from_value(json!({
                "id":"old-mention","room_id":ROOM,"from_peer":"history-author",
                "content":"@dsh old mention","created_at":1
            }))
            .unwrap(),
        )
        .unwrap();
    let sent = origin.submit(draft("paired-first", INPUT, "D2")).await;
    let id = value(&sent, "message_id");
    let pending = origin
        .wait_status(id, TARGET, DeliveryStatus::RemoteWaiting)
        .await;
    let delivery = remote
        .get_delivery(pending.remote_delivery_id.as_deref().unwrap())
        .unwrap()
        .unwrap();
    assert_eq!(delivery.attempts, 0);
    assert_eq!(delivery.target_session.as_deref(), Some("D2"));
    let room = &delivery.room_id;
    assert_ne!(ROOM, room);
    let mid = &delivery.message_id;
    assert_eq!(
        store
            .federation_local_message_id("worker", mid, ROOM)
            .unwrap()
            .as_deref(),
        Some(id)
    );
    assert_eq!(
        remote
            .federation_local_message_id("origin", id, room)
            .unwrap()
            .as_ref(),
        Some(mid)
    );
    let history = remote.list_room_messages(room, 10).unwrap();
    let old = history
        .iter()
        .find(|m| m.content == "@dsh old mention")
        .unwrap();
    assert!(old.id.starts_with(FEDERATION_HISTORY_ID_PREFIX));
    assert!(
        remote
            .list_deliveries_for_message(&old.id)
            .unwrap()
            .is_empty()
    );
    assert!(
        !remote
            .get_room(room)
            .unwrap()
            .unwrap()
            .members
            .contains(&old.from_peer)
    );
    assert_eq!(remote.list_deliveries(None, 20).unwrap().len(), 1);
    events.push(
        json!({"event":"submit","at":now_unix_ms(),"from":"human","target":TARGET,
        "input":INPUT,"message_id":id,"request_id":sent["request_id"],"delivery_id":pending.id,
        "remote_room":room,"remote_message_id":mid,"remote_delivery_id":delivery.id,
        "history_read_only":history.len()-1,"status":pending.status}),
    );
    replay(&origin, &peer, &pending, &delivery).await;
    reconnect(&origin, &link).await;
    replay(&origin, &peer, &pending, &delivery).await;
    assert_eq!(
        remote.list_room_messages(room, 10).unwrap().len(),
        history.len()
    );
    assert_eq!(remote.list_deliveries(None, 10).unwrap().len(), 1);
    events.push(json!({"event":"reconnected","at":now_unix_ms(),"retries":2,
        "remote_delivery_id":delivery.id,"deliveries":1}));
    run_queue_tick(&worker.state).await.unwrap();
    let rpc = frame(&mut client, "rpc_request").await;
    assert_eq!(rpc["method"], "inject_prompt");
    let turn = &rpc["params"];
    // DSH now tracks a fresh callback id for each attempt of a delivery.
    assert!(!value(turn, "request_id").is_empty());
    assert_eq!(turn["turn_id"], delivery.id);
    assert_eq!(turn["channel_id"], "main");
    assert_eq!(turn["track_completion"], true);
    assert_eq!(turn["room_id"], room.as_str());
    assert_eq!(turn["message_id"], mid.as_str());
    assert_eq!(turn["session_id"], "D2");
    assert!(value(turn, "text").contains(INPUT));
    let session = remote.get_session("dsh", "D2").unwrap().unwrap();
    assert_eq!(session.workspace_path.as_deref(), project.to_str());
    send_frame(
        &mut client,
        json!({"type":"rpc_response","id":rpc["id"],"ok":true,
        "result":{"accepted":true}}),
    )
    .await;
    let started = worker
        .wait_status(mid, "dsh", DeliveryStatus::Delivered)
        .await;
    let received = origin
        .wait_status(id, TARGET, DeliveryStatus::Delivered)
        .await;
    assert_eq!(started.attempts, 1);
    assert_eq!(received.attempts, 1);
    events.push(
        json!({"event":"inject_prompt","at":now_unix_ms(),"turn":turn["turn_id"],
        "turn_id":delivery.id,"adapter_request_id":turn["request_id"],
        "session":turn["session_id"],"workspace":"remote-project","attempt":started.attempts,
        "remote_delivery_id":started.id,"status":received.status}),
    );
    // Same socket, session and parent, but not this injection. The following
    // stream frame is a barrier after the stale completion was consumed.
    send_frame(
        &mut client,
        json!({"type":"turn_completed","peer_id":"dsh","session_id":"D2",
        "room_id":room,"message_id":mid,"request_id":"previous-attempt",
        "turn_id":turn["turn_id"],"content":"stale completion"}),
    )
    .await;
    send_frame(
        &mut client,
        json!({"type":"stream_delta","peer_id":"dsh","session_id":"D2",
        "room_id":room,"message_id":mid,"kind":"text","delta":"正在远端检查"}),
    )
    .await;
    let event = frame(&mut ui, "stream_delta").await;
    let delta = &event["payload"];
    assert_eq!(delta["room_id"], ROOM);
    assert_eq!(delta["message_id"], id);
    assert_eq!(delta["channel_id"], "main");
    assert_eq!(delta["peer_id"], TARGET);
    assert_eq!(delta["session_id"], "D2");
    assert_eq!(delta["delta"], "正在远端检查");
    assert_eq!(
        remote.list_room_messages(room, 20).unwrap().len(),
        history.len()
    );
    events
        .push(json!({"event":"stale_completion_rejected","at":now_unix_ms(),"turn_id":started.id}));
    events.push(json!({"event":"stream_delta","at":now_unix_ms(),"frame":delta}));
    let progress_text = "正在核对远端结果";
    let sent_progress = super::mcp::tool(
        &worker.http,
        &worker.base,
        &worker.peer,
        Some("dsh"),
        "flock_send",
        json!({"room_id":room,"channel_id":"main","from_session":"D2","reply_to":mid,
            "targets":[{"peer_id":"human"}],"purpose":"progress","content":progress_text}),
    )
    .await
    .unwrap();
    let progress = frame(&mut ui, "message_created").await;
    let progress = &progress["payload"];
    assert_eq!(progress["purpose"], "progress");
    assert_eq!(progress["request_status"], "pending_answer");
    assert_eq!(progress["reply_to"], id);
    assert_eq!(progress["content"], progress_text);
    let progress_id = value(progress, "id");
    assert_eq!(
        store
            .room_request(ROOM, progress_id)
            .unwrap()
            .unwrap()
            .purpose
            .as_deref(),
        Some("progress")
    );
    assert!(
        store
            .list_deliveries_for_message(progress_id)
            .unwrap()
            .is_empty()
    );
    events.push(
        json!({"event":"progress","at":now_unix_ms(),"from":TARGET,"session":"D2",
        "message_id":progress_id,"remote_message_id":sent_progress["message_id"],
        "reply_to":id,"purpose":progress["purpose"],"human_receipts":0,
        "request_status":progress["request_status"],"revision":progress["request_status_rev"]}),
    );
    let done = json!({"type":"turn_completed","peer_id":"dsh","session_id":"D2",
        "room_id":room,"message_id":mid,"request_id":turn["request_id"],
        "turn_id":turn["turn_id"],"channel_id":"main","content":OUTPUT});
    send_frame(&mut client, done.clone()).await;
    send_frame(&mut client, done).await;
    let answer = frame(&mut ui, "message_created").await;
    let answer = &answer["payload"];
    assert_eq!(answer["reply_to"], id);
    assert_eq!(answer["room_id"], ROOM);
    assert_eq!(answer["channel_id"], "main");
    assert_eq!(answer["from_peer"], TARGET);
    assert_eq!(answer["from_session"], "D2");
    assert_eq!(answer["content"], OUTPUT);
    assert_eq!(answer["request_status"], "delivered");
    assert!(
        answer["request_status_rev"].as_u64().unwrap()
            > progress["request_status_rev"].as_u64().unwrap()
    );
    let page = super::mcp::tool(
        &origin.http,
        &origin.base,
        &origin.peer,
        Some("dsh"),
        "flock_room_history",
        json!({"room_id":ROOM,"channel_id":"main"}),
    )
    .await
    .unwrap();
    let finals: Vec<_> = page["messages"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|m| {
            m["reply_to"] == id && matches!(m["purpose"].as_str(), Some("answer" | "final"))
        })
        .collect();
    assert!(
        page["messages"]
            .as_array()
            .unwrap()
            .iter()
            .any(|m| m["id"] == progress_id && m["purpose"] == "progress" && m["reply_to"] == id)
    );
    assert_eq!(finals.len(), 1);
    assert_eq!(finals[0]["id"], answer["id"]);
    assert_eq!(finals[0]["request_status"], "delivered");
    assert_eq!(finals[0]["content"], OUTPUT);
    let lineage = store
        .room_request(ROOM, value(answer, "id"))
        .unwrap()
        .unwrap();
    assert_eq!(lineage.request_id, id);
    assert_eq!(lineage.root_request_id, id);
    assert_eq!(lineage.source_message_id.as_deref(), Some(id));
    assert_eq!(lineage.return_peer, "human");
    assert_eq!(lineage.return_channel_id, "main");
    assert_eq!(lineage.turn_id.as_deref(), Some(pending.id.as_str()));
    let back = store
        .list_deliveries_for_message(value(answer, "id"))
        .unwrap();
    assert_eq!(back.len(), 1);
    assert_eq!(back[0].target_peer, "human");
    assert_eq!(back[0].status, DeliveryStatus::Delivered);
    events.push(json!({"event":"final","at":now_unix_ms(),"from":TARGET,"session":"D2",
        "recipient":lineage.return_peer,"message_id":answer["id"],"reply_to":id,"content":OUTPUT,
        "request_id":lineage.request_id,"root_request_id":lineage.root_request_id,
        "turn_id":lineage.turn_id,"source_message_id":lineage.source_message_id,"count":finals.len(),
        "delivery_id":back[0].id,"status":back[0].status,"request_status":answer["request_status"],
        "revision":answer["request_status_rev"]}));
    replay(&origin, &peer, &pending, &started).await;
    run_queue_tick(&worker.state).await.unwrap();
    assert_eq!(
        remote.list_deliveries_for_message(mid).unwrap(),
        [started.clone()]
    );
    let (partial, d1, d3, claimed) = partial_and_stop(&origin, &worker, &link).await;
    // Recheck after a separate round trip to avoid a false pass if the
    // second completion was still in the adapter socket buffer.
    for (db, room_id, parent) in [(store, ROOM, id), (remote, room.as_str(), mid.as_str())] {
        let replies: Vec<_> = db
            .list_room_messages(room_id, 20)
            .unwrap()
            .into_iter()
            .filter(|m| m.reply_to.as_deref() == Some(parent))
            .collect();
        assert_eq!(replies.len(), 2);
        assert_eq!(replies.iter().filter(|m| m.content == OUTPUT).count(), 1);
        assert_eq!(
            replies
                .iter()
                .filter(|m| m.content == progress_text)
                .count(),
            1
        );
        for reply in replies {
            let request = db.room_request(room_id, &reply.id).unwrap().unwrap();
            match request.purpose.as_deref() {
                Some("answer" | "final") => assert_eq!(reply.content, OUTPUT),
                Some("progress") => assert_eq!(reply.content, progress_text),
                purpose => panic!("unexpected reply purpose {purpose:?}"),
            }
        }
    }
    let claims = events[0]["cloud_claims"].as_u64().unwrap() + u64::from(claimed);
    events.extend(partial);
    json!({"scenario":"1.1.6","room_id":ROOM,"channel_id":"main","nodes":["origin","worker"],
        "starts":{"worker:dsh/D2":started.attempts,"worker:dsh/D3":d3,"dsh/D1":d1},
        "cloud_claims":claims,"events":events})
}

async fn partial_and_stop(
    origin: &Node,
    worker: &Node,
    link: &RemoteHubRecord,
) -> (Vec<Value>, u32, u32, u32) {
    let store = &origin.state.store;
    let mut peer = store.get_peer("dsh").unwrap().unwrap();
    peer.permissions.max_retries = 0;
    peer.permissions.debounce_ms = 0;
    store.upsert_peer(&peer).unwrap();
    let mut client = origin.socket("adapter/dsh", &origin.peer).await;
    send_frame(
        &mut client,
        json!({"type":"hello","peer_id":"dsh","capabilities":["chat"]}),
    )
    .await;
    send_frame(
        &mut client,
        json!({"type":"sessions_snapshot","peer_id":"dsh","sessions":[
            {"peer_id":"dsh","session_id":"D1","run_state":"idle"}
        ]}),
    )
    .await;
    timeout(LIMIT, async {
        while store.get_session("dsh", "D1").unwrap().is_none() {
            sleep(Duration::from_millis(15)).await;
        }
    })
    .await
    .unwrap();
    let mut request = draft("paired-partial", "对照不同目标的回执", "D3");
    request["reply_strategy"] = json!("all");
    request["targets"] = json!([TARGET, "dsh", "cloud-test"]);
    request["routes"]
        .as_array_mut()
        .unwrap()
        .push(json!({"peer_id":"dsh",
        "session_strategy":{"kind":"existing","session_id":"D1"}}));
    let sent = origin.submit(request).await;
    let id = value(&sent, "message_id");
    let rpc = frame(&mut client, "rpc_request").await;
    assert_eq!(rpc["method"], "inject_prompt");
    assert_eq!(rpc["params"]["session_id"], "D1");
    send_frame(
        &mut client,
        json!({"type":"rpc_response","id":rpc["id"],"ok":false,
        "error":"controlled local failure"}),
    )
    .await;
    let failed = origin.wait_status(id, "dsh", DeliveryStatus::Failed).await;
    let pending = origin
        .wait_status(id, TARGET, DeliveryStatus::RemoteWaiting)
        .await;
    let remote = worker
        .state
        .store
        .get_delivery(pending.remote_delivery_id.as_deref().unwrap())
        .unwrap()
        .unwrap();
    assert_eq!(remote.target_session.as_deref(), Some("D3"));
    assert_eq!(remote.attempts, 0);
    let token = origin.allow("cloud-node".into()).await;
    let claimed = ok(origin
        .http
        .get(format!(
            "{}/api/v1/federation/inbox?target_peer=cloud-test",
            origin.base
        ))
        .bearer_auth(&token))
    .await;
    assert_eq!(claimed["items"][0]["message_id"], id);
    ok(origin
        .http
        .post(format!("{}/api/v1/federation/inbox/ack", origin.base))
        .bearer_auth(&token)
        .json(
            &json!({"target_peer":"cloud-test","delivery_id":claimed["items"][0]["delivery_id"]}),
        ))
    .await;
    let delivered = origin
        .wait_status(id, "cloud-test", DeliveryStatus::Delivered)
        .await;
    assert_eq!(failed.attempts, 1);
    assert_eq!(delivered.attempts, 1);
    let partial = json!({"event":"partial","at":now_unix_ms(),"request_id":id,
        "targets":[{"peer":delivered.target_peer,"status":delivered.status,"attempts":delivered.attempts},
            {"peer":failed.target_peer,"status":failed.status,"attempts":failed.attempts},
            {"peer":pending.target_peer,"status":pending.status,"attempts":remote.attempts}]});
    let conn = origin
        .state
        .federation
        .get_active_conn_for_hub(link)
        .await
        .unwrap();
    conn.close_notify.notify_one();
    timeout(LIMIT, async {
        while !conn.disconnected.load(std::sync::atomic::Ordering::Acquire) {
            sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("still connected");
    let stop = ok(origin.post(&format!("requests/{id}/stop"), &json!({}))).await;
    let targets = stop["targets"].as_array().unwrap();
    assert_eq!(targets.len(), 3);
    for (target, expected) in [
        (TARGET, "unconfirmed"),
        ("dsh", "already_failed"),
        ("cloud-test", "already_received"),
    ] {
        let row = targets.iter().find(|d| d["target_peer"] == target).unwrap();
        assert_eq!(row["stop_status"], expected, "{stop}");
    }
    assert!(store.request_is_stopped(id).unwrap());
    (
        vec![
            partial,
            json!({"event":"disconnected_stop","at":now_unix_ms(),"request_id":id,"targets":targets}),
        ],
        failed.attempts,
        remote.attempts,
        delivered.attempts,
    )
}
