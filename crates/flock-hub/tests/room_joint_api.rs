//! Loopback REST, MCP and UI WebSocket, with separate admin/peer credentials.
//! All messages, clocks and native session identifiers belong to this fixture.
#[path = "room_joint/mcp.rs"]
mod mcp;
use flock_core::{
    ChatMessage, DeliveryRecord, DeliveryStatus, DispatchPreference, HarnessKind, PeerEndpoint,
    PeerPermissions, PeerProfile,
};
use flock_hub::{HubState, build_router};
use flock_store::{FlockStore, LOCAL_PULL_PENDING, LOCAL_PULL_TAKEN};
use futures_util::{FutureExt, StreamExt};
use reqwest::{Client, RequestBuilder, StatusCode};
use serde_json::{Value, json};
use std::{sync::Arc, time::Duration};
use tokio::time::timeout;
use tokio_tungstenite::connect_async;

const ADMIN: &str = "joint-test-human";
const PEER: &str = "joint-test-peer";
const R: &str = "rooms/R";
const SEND: &str = "rooms/R/human-message";
const PREVIEW: &str = "rooms/R/human-message/preview";
const LIMIT: Duration = Duration::from_secs(15);

struct Hub {
    state: Arc<HubState>,
    client: Client,
    base: String,
    server: tokio::task::JoinHandle<()>,
}

impl Drop for Hub {
    fn drop(&mut self) {
        self.server.abort();
    }
}

impl Hub {
    async fn new() -> Self {
        Self::with_store(FlockStore::open_in_memory().unwrap()).await
    }

    async fn with_store(store: FlockStore) -> Self {
        // The fixture assigns "codex" its own peer ID, replacing the built-in alias.
        store.delete_peer("chatgpt").unwrap();
        for id in ["claude", "codex", "pi", "dsh"] {
            store
                .upsert_peer(&PeerProfile {
                    id: id.into(),
                    display_name: id.into(),
                    aliases: vec![format!("{id}-alias")],
                    harness_kind: HarnessKind::DshDesktop,
                    capabilities: vec![],
                    description: String::new(),
                    endpoint: PeerEndpoint::Local,
                    permissions: PeerPermissions {
                        dispatch_preference: DispatchPreference::CliOnly,
                        debounce_ms: 0,
                        ..Default::default()
                    },
                })
                .unwrap();
        }
        for room in ["R", "S"] {
            store.ensure_room(Some(room), None).unwrap();
            store
                .set_room_members(room, &["claude".into(), "codex".into(), "pi".into()])
                .unwrap();
        }
        let state = HubState::with_tokens(store, Some(PEER.into()), Some(ADMIN.into()));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let router = build_router(state.clone())
            .into_make_service_with_connect_info::<std::net::SocketAddr>();
        let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        Self {
            state,
            client: Client::builder().no_proxy().timeout(LIMIT).build().unwrap(),
            base,
            server,
        }
    }

    fn get(&self, path: &str) -> RequestBuilder {
        self.client
            .get(format!("{}/api/v1/{path}", self.base))
            .bearer_auth(ADMIN)
    }

    fn post(&self, path: &str, body: &Value) -> RequestBuilder {
        self.client
            .post(format!("{}/api/v1/{path}", self.base))
            .bearer_auth(ADMIN)
            .json(body)
    }

    fn wait(&self, path: &str, peer: &str) -> RequestBuilder {
        self.client
            .get(format!("{}/api/v1/{path}", self.base))
            .bearer_auth(PEER)
            .header("x-flock-peer", peer)
    }

    async fn tool(
        &self,
        peer: Option<&str>,
        name: &str,
        arguments: Value,
    ) -> Result<Value, String> {
        mcp::tool(&self.client, &self.base, PEER, peer, name, arguments).await
    }

    fn seed(&self, room: &str, id: &str, time: i64, reason: Option<&str>) -> DeliveryRecord {
        let msg:ChatMessage = serde_json::from_value(json!({
            "id":id,"room_id":room,"from_peer":"claude","from_session":"A1","content":"review",
            "attachments":[{"name":format!("{id}.txt"),"text":format!("review {id}")}],"created_at":time
        })).unwrap();
        let row:DeliveryRecord = serde_json::from_value(json!({
            "id":format!("delivery-{id}"),"message_id":id,"room_id":room,"from_peer":"claude",
            "target_peer":"codex","target_session":"C2","status":"queued","wait_reason":reason,
            "session_strategy":{"kind":"existing","session_id":"C2"},"created_at":time,"updated_at":time
        })).unwrap();
        self.state
            .store
            .insert_message_and_deliveries(&msg, std::slice::from_ref(&row))
            .unwrap();
        row
    }
}

async fn expect(req: RequestBuilder, expected: StatusCode) -> Value {
    let result = req.send().await.unwrap();
    let status = result.status();
    let body = result.text().await.unwrap();
    assert_eq!(status, expected, "{body}");
    serde_json::from_str(&body).unwrap_or_else(|_| panic!("expected JSON: {body}"))
}

async fn ok(req: RequestBuilder) -> Value {
    expect(req, StatusCode::OK).await
}

fn assert_receipt(m: &Value, room: &str, id: &str, claimed: bool) {
    assert_eq!(m["id"], id);
    assert_eq!(m["message_id"], id);
    assert_eq!(m["room_id"], room);
    assert_eq!(m["channel_id"], "main");
    assert_eq!(m["actor"], "claude");
    assert_eq!(m["expected_reply_to"], "claude");
    assert_eq!(m["from_session"], "A1");
    assert_eq!(m["targets"], json!(["codex"]));
    assert_eq!(m["deliveries"][0]["target_session"], "C2");
    assert_eq!(m["attachments"][0]["text"], format!("review {id}"));
    assert_eq!(m["claimed_now"], claimed);
    assert_eq!(m["action_required"], claimed);
    if claimed {
        assert_eq!(m["pending_for"], json!([]));
    }
}

#[tokio::test]
async fn t12_mcp_rest_multi_room_pull_and_old_receipts_use_exact_page_ids() {
    let h = Hub::new().await;
    h.seed("R", "anchor", 1, None);
    let old = h.seed("R", "old", 2, None);
    h.seed("R", "r-pull", 3, Some(LOCAL_PULL_PENDING));
    h.seed("S", "s-pull", 4, Some(LOCAL_PULL_PENDING));
    let next = h.seed("R", "next", 5, None);
    for i in 0..1005 {
        h.seed("R", &format!("noise-{i}"), i + 6, None);
    }
    let history = ok(h.get("rooms/R/messages?after_message_id=anchor&limit=1")).await;
    assert_receipt(&history["messages"][0], "R", "old", false);
    assert_eq!(history["messages"][0]["pending_for"], json!(["codex"]));
    let mcp = h
        .tool(
            Some("codex"),
            "flock_room_history",
            json!({
                "room_id":"R","after_message_id":"anchor","limit":1
            }),
        )
        .await
        .unwrap();
    assert_eq!(history, mcp);
    let wait =
        "rooms/R/wait?exclude_peer=codex&session_id=C2&after_message_id=anchor&timeout_secs=1";
    expect(h.wait(wait, "pi"), StatusCode::FORBIDDEN).await;
    assert!(h.tool(Some("pi"),"flock_wait_inbox",json!({
        "room_id":"R","peer_id":"codex","session_id":"C2","after_message_id":"anchor","timeout_secs":1
    })).await.is_err());
    assert_eq!(h.state.store.get_delivery(&old.id).unwrap().unwrap(), old);
    let pull = h
        .tool(
            Some("codex"),
            "flock_wait_inbox",
            json!({
                "session_id":"C2","timeout_secs":1
            }),
        )
        .await
        .unwrap();
    assert_eq!(pull["messages"].as_array().unwrap().len(), 2, "{pull}");
    for (index, (room, id)) in [("R", "r-pull"), ("S", "s-pull")].into_iter().enumerate() {
        assert_receipt(&pull["messages"][index], room, id, true);
        assert_eq!(
            pull["messages"][index]["deliveries"][0]["wait_reason"],
            LOCAL_PULL_TAKEN
        );
    }
    assert!(
        h.state
            .store
            .pending_local_pull("codex")
            .unwrap()
            .is_empty()
    );
    let rest = ok(h.wait(wait, "codex-alias")).await;
    assert_receipt(&rest["messages"][0], "R", "old", true);
    assert_eq!(
        h.state.store.get_delivery(&old.id).unwrap().unwrap().status,
        DeliveryStatus::Delivered
    );
    let repeat = ok(h.wait(wait, "codex")).await;
    assert_receipt(&repeat["messages"][0], "R", "old", false);
    assert_eq!(
        h.state
            .store
            .get_delivery(&next.id)
            .unwrap()
            .unwrap()
            .status,
        DeliveryStatus::Delivered
    );
    h.seed("S", "mcp", 6, None);
    let mcp_wait = h
        .tool(
            Some("codex"),
            "flock_wait_inbox",
            json!({
                "room_id":"S","session_id":"C2","after_message_id":"s-pull","timeout_secs":1
            }),
        )
        .await
        .unwrap();
    assert_receipt(&mcp_wait["messages"][0], "S", "mcp", true);
}

#[tokio::test]
async fn t12_ai_without_an_attributable_identity_never_publishes_as_human() {
    let h = Hub::new().await;
    let payload = json!({"room_id":"R","from_session":"unowned","content":"report","targets":[{"peer_id":"codex"}]});
    expect(h.post("messages", &payload), StatusCode::FORBIDDEN).await;
    assert!(h.tool(None, "flock_send", payload.clone()).await.is_err());
    h.seed("R", "proof", 2, None);
    let mut wrong = payload;
    wrong["from_session"] = json!("A1");
    wrong["from_peer"] = json!("codex");
    let spoof = h
        .client
        .post(format!("{}/api/v1/messages", h.base))
        .bearer_auth(PEER)
        .header("x-flock-peer", "codex")
        .json(&wrong);
    expect(spoof, StatusCode::FORBIDDEN).await;
    assert!(h.tool(Some("codex"), "flock_send", wrong).await.is_err());
    let page = ok(h.get("rooms/R/messages")).await;
    assert_eq!(page["messages"].as_array().unwrap().len(), 1);
    assert_eq!(page["messages"][0]["id"], "proof");
}

#[tokio::test]
async fn t02_confirm_scoped_targets_revalidate_members_and_replay_once() {
    let h = Hub::new().await;
    let routing = json!([{"peer_id":"codex","session_strategy":{"kind":"existing","session_id":"C2"}},
        {"peer_id":"pi"},{"peer_id":"claude"}]);
    let mut draft = json!({"op_id":"choose","content":"user@pi https://example.test/@pi /a/@pi `@pi`\n> @pi\n~~~\n@pi\n~~~\n@codex-alias",
        "reply_strategy":"mention_only","channel_peers":["codex","claude"],"routes":routing});
    let selected = ok(h.post(PREVIEW, &draft)).await;
    assert_eq!(selected["mentioned_peers"], json!(["codex"]));
    assert_eq!(selected["targets"].as_array().unwrap().len(), 1);
    assert_eq!(
        selected["targets"][0]["session_strategy"]["session_id"],
        "C2"
    );
    assert!(selected["channel_id"].is_null());
    assert_eq!(h.state.store.list_room_channels("R").unwrap().len(), 1);
    draft["preview_fingerprint"] = selected["fingerprint"].clone();
    h.state
        .store
        .add_room_members("R", &["dsh".into()])
        .unwrap();
    expect(h.post(SEND, &draft), StatusCode::CONFLICT).await;
    assert!(h.state.store.list_room_messages("R", 1).unwrap().is_empty());
    assert_eq!(h.state.store.list_room_channels("R").unwrap().len(), 1);
    let confirmed = ok(h.post(PREVIEW, &draft)).await;
    draft["preview_fingerprint"] = confirmed["fingerprint"].clone();
    let (sent, again) = tokio::join!(ok(h.post(SEND, &draft)), ok(h.post(SEND, &draft)));
    assert_eq!(sent["message_id"], again["message_id"]);
    assert_eq!(sent["channel_id"], again["channel_id"]);
    assert_ne!(sent["channel_id"], "main");
    assert_eq!(sent["deliveries"].as_array().unwrap().len(), 1);
    assert_eq!(sent["deliveries"][0]["target_peer"], "codex");
    assert_eq!(sent["deliveries"][0]["target_session"], "C2");
    assert_eq!(h.state.store.list_room_messages("R", 20).unwrap().len(), 1);
    assert_eq!(h.state.store.list_deliveries(None, 20).unwrap().len(), 1);
    h.state
        .store
        .set_room_workspace("R", Some("C:/workspace/other"), None)
        .unwrap();
    let replay = ok(h.post(SEND, &draft)).await;
    assert_eq!(replay["message_id"], sent["message_id"]);
    draft["content"] = json!("changed @codex");
    expect(h.post(SEND, &draft), StatusCode::CONFLICT).await;
    let mut all = json!({"op_id":"both","content":"review","reply_strategy":"all","channel_id":sent["channel_id"]});
    let both = ok(h.post(PREVIEW, &all)).await;
    assert_eq!(both["channel_peers"], json!(["claude", "codex"]));
    assert_eq!(both["targets"].as_array().unwrap().len(), 2);
    all["preview_fingerprint"] = both["fingerprint"].clone();
    h.state.store.set_room_workspace("R", None, None).unwrap();
    expect(h.post(SEND, &all), StatusCode::CONFLICT).await;
    all["preview_fingerprint"] = ok(h.post(PREVIEW, &all)).await["fingerprint"].clone();
    let committed = ok(h.post(SEND, &all)).await;
    assert_eq!(committed["deliveries"].as_array().unwrap().len(), 2);
    for (i, id) in ["claude", "codex"].into_iter().enumerate() {
        assert_eq!(committed["deliveries"][i]["target_peer"], id);
    }
    let outside =
        json!({"op_id":"outside","content":"ask","targets":["pi"],"channel_id":sent["channel_id"]});
    for path in [PREVIEW, SEND] {
        expect(h.post(path, &outside), StatusCode::BAD_REQUEST).await;
    }
    assert_eq!(h.state.store.list_room_messages("R", 20).unwrap().len(), 2);
}

#[tokio::test]
async fn t06_request_outcomes_follow_delivery_events_history_and_reconnect() {
    let h = Hub::new().await;
    let url = format!("{}/ws/ui?token={ADMIN}", h.base.replace("http://", "ws://"));
    let (mut socket, _) = connect_async(&url).await.unwrap();
    timeout(LIMIT, socket.next())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    let sent = ok(h.post(
        SEND,
        &json!({
            "op_id":"request-outcomes", "content":"independent reviews",
            "reply_strategy":"all", "targets":["claude","codex"]
        }),
    ))
    .await;
    let id = sent["request_id"].as_str().unwrap();
    let mut rows = h.state.store.list_deliveries_for_message(id).unwrap();
    assert_eq!(rows.len(), 2);
    let path = format!("{R}/messages?message_id={id}");
    let initial = ok(h.get(&path)).await;
    let question = &initial["messages"][0];
    assert!(question["turn_id"].is_null());
    assert_eq!(question["request_status"], "pending_answer");
    assert_eq!(sent["request_status"], question["request_status"]);
    assert_eq!(sent["request_status_rev"], question["request_status_rev"]);
    let mut rev = question["request_status_rev"].as_u64().unwrap();
    for (index, status, reason, expected) in [
        (0, DeliveryStatus::Failed, None, "pending_answer"),
        (
            1,
            DeliveryStatus::Dispatched,
            Some(flock_store::DISPATCH_RESULT_UNKNOWN),
            "unconfirmed",
        ),
        (1, DeliveryStatus::Failed, None, "failed"),
        (1, DeliveryStatus::Queued, None, "pending_answer"),
    ] {
        let old = &rows[index];
        let updated = if status == DeliveryStatus::Queued {
            h.state.store.retry_delivery(&old.id).unwrap().unwrap()
        } else {
            let next = DeliveryRecord {
                status,
                attempts: 1,
                wait_reason: reason.map(str::to_owned),
                ..old.clone()
            };
            h.state
                .store
                .update_delivery_if_current(old, &next, false)
                .unwrap()
                .unwrap()
        };
        assert_eq!(updated.status, status);
        rows[index] = updated.clone();
        h.state
            .broadcast_ui(flock_core::WsUiEvent::DeliveryUpdated(updated.clone()));
        let live = timeout(LIMIT, async {
            while let Some(Ok(frame)) = socket.next().await {
                if !frame.is_text() {
                    continue;
                }
                let e: Value = serde_json::from_str(frame.to_text().unwrap()).unwrap();
                if e["type"] == "delivery_updated"
                    && e["payload"]["id"] == updated.id
                    && e["payload"]["updated_at"] == updated.updated_at
                {
                    return e["payload"].clone();
                }
            }
            panic!("socket closed before delivery_updated");
        })
        .await
        .unwrap();
        let history = ok(h.get(&path)).await;
        for row in [&live, &history["messages"][0]] {
            assert_eq!(row["request_id"], id);
            assert_eq!(row["request_status"], expected, "{row}");
            assert_eq!(row["root_request_status"], expected);
            assert_eq!(row["request_status_rev"], live["request_status_rev"]);
            assert_eq!(row["request_status_rev"], row["root_request_status_rev"]);
        }
        let next_rev = live["request_status_rev"].as_u64().unwrap();
        assert!(next_rev > rev);
        rev = next_rev;
    }
    let (mut reconnect, _) = connect_async(&url).await.unwrap();
    let frame = timeout(LIMIT, reconnect.next())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    let snapshot: Value = serde_json::from_str(frame.to_text().unwrap()).unwrap();
    let targets: Vec<_> = snapshot["payload"]["deliveries"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|row| row["message_id"] == id)
        .collect();
    assert_eq!(targets.len(), 2);
    for target in targets {
        assert_eq!(target["request_status"], "pending_answer");
        assert_eq!(target["request_status_rev"], rev);
    }
    let running = DeliveryRecord {
        status: DeliveryStatus::Dispatched,
        attempts: 2,
        ..rows[1].clone()
    };
    let running = h
        .state
        .store
        .update_delivery_if_current(&rows[1], &running, true)
        .unwrap()
        .unwrap();
    // Neither a running target nor a failed target can be cancelled. A
    // second window must still receive the decision to stop the request.
    let stop = ok(h.post(&format!("requests/{id}/stop"), &json!({}))).await;
    assert_eq!(stop["stopped"], true);
    let event = timeout(LIMIT, async {
        while let Some(Ok(frame)) = reconnect.next().await {
            if !frame.is_text() {
                continue;
            }
            let e: Value = serde_json::from_str(frame.to_text().unwrap()).unwrap();
            if e["type"] == "delivery_updated" && e["payload"]["id"] == running.id {
                return e["payload"].clone();
            }
        }
        panic!("socket closed before stop");
    })
    .await
    .unwrap();
    assert_eq!(event["status"], "dispatched");
    assert_eq!(event["request_status"], "stopped");
    assert!(event["request_status_rev"].as_u64().unwrap() > rev);
}

#[tokio::test]
async fn t13_realtime_history_supplement_stop_and_independent_quote() {
    let h = Hub::new().await;
    let (mut socket, _) = connect_async(format!(
        "{}/ws/ui?token={ADMIN}",
        h.base.replace("http://", "ws://")
    ))
    .await
    .unwrap();
    timeout(LIMIT, socket.next())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    let single = json!({"op_id":"single","content":"review","targets":["claude"]});
    let plan = ok(h.post(PREVIEW, &single)).await;
    assert_eq!(plan["targets"].as_array().unwrap().len(), 1);
    let sent = ok(h.post(SEND, &single)).await;
    let request = sent["message_id"].as_str().unwrap();
    assert_eq!(sent["request_id"], request);
    let live = timeout(LIMIT, async {
        while let Some(Ok(frame)) = socket.next().await {
            if !frame.is_text() {
                continue;
            }
            let event: Value = serde_json::from_str(frame.to_text().unwrap()).unwrap();
            if event["type"] == "message_created" && event["payload"]["id"] == request {
                return event["payload"].clone();
            }
        }
        panic!("socket closed before message_created");
    })
    .await
    .unwrap();
    let history = ok(h.get("rooms/R/messages")).await;
    for message in [&live, &history["messages"][0]] {
        assert_eq!(message["request_id"], request, "{message}");
        assert_eq!(message["request_status"], "pending_answer");
        assert_eq!(message["root_request_id"], request);
        assert_eq!(message["channel_id"], "main");
        assert_eq!(message["targets"], json!(["claude"]));
    }
    let mut more =
        json!({"op_id":"supplement","content":"include logs","supplement_request_id":request});
    let supplement = ok(h.post(SEND, &more)).await;
    assert_eq!(supplement["request_id"], request);
    assert_ne!(supplement["message_id"], request);
    assert_eq!(supplement["execution_started"], false);
    assert_eq!(supplement["deliveries"][0]["target_peer"], "claude");
    let stop = ok(h.post(&format!("requests/{request}/stop"), &json!({}))).await;
    assert_eq!(stop["targets"].as_array().unwrap().len(), 2);
    for row in stop["targets"].as_array().unwrap() {
        assert_eq!(row["target_peer"], "claude");
        assert_eq!(row["stop_status"], "stopped");
    }
    more["op_id"] = json!("late");
    expect(h.post(SEND, &more), StatusCode::CONFLICT).await;
    let fresh = json!({"op_id":"independent","reply_to":request,"content":"separate review","targets":["claude"]});
    let next = ok(h.post(SEND, &fresh)).await;
    assert_ne!(next["request_id"], request);
    assert_eq!(next["request_id"], next["message_id"]);
    assert_eq!(next["deliveries"][0]["status"], "queued");
    let history = ok(h.get("rooms/R/messages")).await;
    assert_eq!(history["messages"][0]["request_stopped"], true);
    assert_eq!(history["messages"][1]["request_stopped"], true);
    assert_eq!(history["messages"][2]["request_stopped"], false);
    assert_eq!(history["messages"][0]["request_status"], "stopped");
    assert_eq!(history["messages"][1]["request_status"], "stopped");
    assert_eq!(history["messages"][2]["request_status"], "pending_answer");
}

#[tokio::test]
async fn t15_channel_search_source_jump_and_tied_history_pages_after_main_flood() {
    let h = Hub::new().await;
    let store = &h.state.store;
    let key = flock_core::RoomChannelKey::new(&[
        ("here".to_owned(), "codex".to_owned()),
        ("here".to_owned(), "claude".to_owned()),
    ])
    .unwrap();
    let assigned = store
        .ensure_room_channel(
            "R",
            &key,
            "review",
            "here",
            flock_store::RoomChannelRole::Authority,
            None,
        )
        .unwrap();
    let channel = &assigned.channel_id;
    let insert = |id: &str, channel: &str| {
        let message:ChatMessage = serde_json::from_value(json!({
            "id":id,"room_id":"R","from_peer":"claude","content":format!("review {id}"),"created_at":10
        })).unwrap();
        store.insert_message_in_channel(&message, channel).unwrap();
    };
    insert("source", channel);
    for i in 0..530 {
        insert(&format!("main-{i}"), "main");
    }
    let page = ok(h.get(&format!("{R}/messages?channel_id={channel}&limit=1"))).await;
    assert_eq!(page["messages"][0]["id"], "source");
    assert_eq!(page["has_more"], false);
    let source = ok(h.get(&format!("{R}/messages?message_id=source"))).await;
    assert_eq!(source, page);
    let search = ok(h.get(&format!(
        "messages/search?q=review&room_id=R&channel_id={channel}&limit=1"
    )))
    .await;
    assert_eq!(search[0]["message"], page["messages"][0]);
    expect(
        h.get("rooms/S/messages?message_id=source"),
        StatusCode::NOT_FOUND,
    )
    .await;
    expect(
        h.get("rooms/R/messages?message_id=source&channel_id=main"),
        StatusCode::NOT_FOUND,
    )
    .await;
    expect(
        h.get("rooms/R/messages?after_message_id=source&channel_id=main"),
        StatusCode::BAD_REQUEST,
    )
    .await;
    for i in 1..8 {
        insert(&format!("tied-{i}"), channel);
    }
    let expected = [
        "source", "tied-1", "tied-2", "tied-3", "tied-4", "tied-5", "tied-6", "tied-7",
    ];
    let mut backwards = Vec::new();
    let mut before = String::new();
    loop {
        let result = ok(h.get(&format!(
            "{R}/messages?channel_id={channel}&limit=3{before}"
        )))
        .await;
        let rows = result["messages"].as_array().unwrap();
        assert!(!rows.is_empty() && backwards.len() < expected.len());
        let ids = rows.iter().map(|m| m["id"].as_str().unwrap().to_owned());
        backwards.splice(0..0, ids);
        if result["has_more"] != true {
            break;
        }
        before = format!("&before_message_id={}", backwards[0]);
    }
    assert_eq!(backwards, expected);
    let mut forwards = vec!["source".to_owned()];
    loop {
        let page = h
            .tool(
                Some("pi"),
                "flock_room_history",
                json!({
                    "room_id":"R","channel_id":channel,"limit":3,"after_message_id":forwards.last()
                }),
            )
            .await
            .unwrap();
        let rows = page["messages"].as_array().unwrap();
        assert!(!rows.is_empty() && forwards.len() < expected.len());
        forwards.extend(rows.iter().map(|m| m["id"].as_str().unwrap().to_owned()));
        if page["has_more"] != true {
            break;
        }
    }
    assert_eq!(forwards, expected);
}

#[tokio::test]
async fn t21_human_preview_and_send_refuse_unsupported_subchannel_transport() {
    let h = Hub::new().await;
    let mut peer = h.state.store.get_peer("codex").unwrap().unwrap();
    peer.endpoint = PeerEndpoint::CloudPull {
        node_id: Some("remote".into()),
        token_id: None,
    };
    h.state.store.upsert_peer(&peer).unwrap();
    let draft = json!({"op_id":"no-downgrade","content":"review","targets":["codex"],
        "channel_peers":["claude","codex"]});
    for path in [PREVIEW, SEND] {
        let error = expect(h.post(path, &draft), StatusCode::BAD_REQUEST).await;
        assert!(error.to_string().contains("channel-aware"), "{error}");
    }
    assert!(h.state.store.list_room_messages("R", 1).unwrap().is_empty());
    assert!(h.state.store.list_deliveries(None, 1).unwrap().is_empty());
    assert_eq!(h.state.store.list_room_channels("R").unwrap().len(), 1);
}

#[tokio::test]
async fn t02_preview_and_send_reject_a_temporary_session_as_existing() {
    let h = Hub::new().await;
    for key in ["__new__", "__new__:R:pending", "  __new__  "] {
        let body = json!({
            "op_id":"temporary","content":"review","targets":["codex"],
            "routes":[{"peer_id":"codex","session_strategy":{"kind":"existing","session_id":key}}]
        });
        for path in [PREVIEW, SEND] {
            expect(h.post(path, &body), StatusCode::BAD_REQUEST).await;
        }
    }
    assert!(
        h.state
            .store
            .get_message_op("human", "temporary")
            .unwrap()
            .is_none()
    );
    assert!(h.state.store.list_room_messages("R", 5).unwrap().is_empty());
    assert!(h.state.store.list_deliveries(None, 5).unwrap().is_empty());
}

#[tokio::test]
async fn t02_session_binding_change_requires_reconfirmation_even_with_the_same_targets() {
    let h = Hub::new().await;
    let mut body = json!({
        "op_id":"session-rebind","content":"review","targets":["codex-alias"],
        "routes":[{"peer_id":"codex","session_strategy":{"kind":"existing","session_id":"C2"}}]
    });
    let bind = |path: &str| {
        let session = serde_json::from_value(json!({
            "peer_id":"codex", "session_id":"C2", "workspace_path":path, "run_state":"idle"
        }))
        .unwrap();
        h.state.store.upsert_session(&session).unwrap();
    };
    bind("project-a");
    let preview = ok(h.post(PREVIEW, &body)).await;
    assert_eq!(preview["workspaces"]["codex"], "project-a");
    body["preview_fingerprint"] = preview["fingerprint"].clone();
    bind("project-b");
    expect(h.post(SEND, &body), StatusCode::CONFLICT).await;
    assert!(
        h.state
            .store
            .get_message_op("human", "session-rebind")
            .unwrap()
            .is_none()
    );
    assert!(h.state.store.list_room_messages("R", 5).unwrap().is_empty());
    assert!(h.state.store.list_deliveries(None, 5).unwrap().is_empty());
    let fresh = ok(h.post(PREVIEW, &body)).await;
    assert_eq!(fresh["workspaces"]["codex"], "project-b");
    assert_ne!(preview["fingerprint"], fresh["fingerprint"]);
    body["preview_fingerprint"] = fresh["fingerprint"].clone();
    let sent = ok(h.post(SEND, &body)).await;
    assert_eq!(sent["deliveries"][0]["target_session"], "C2");
    assert_eq!(sent["deliveries"].as_array().unwrap().len(), 1);
}

#[tokio::test]
async fn t02_sender_identity_is_consistent_across_admin_and_peer_transports() {
    let h = Hub::new().await;
    let send = json!({"room_id":"R","content":"check","targets":[{"peer_id":"codex"}]});
    for (sender, header) in [
        ("flock-goal", None),
        ("goal-system", None),
        ("not-registered", None),
        ("claude", Some("pi")),
        ("human", Some("pi")),
    ] {
        let mut body = send.clone();
        body["from_peer"] = json!(sender);
        let mut req = h.post("messages", &body);
        if let Some(peer) = header {
            req = req.header("x-flock-peer", peer);
        }
        expect(req, StatusCode::FORBIDDEN).await;
        assert!(
            mcp::tool(
                &h.client,
                &h.base,
                ADMIN,
                header,
                "flock_send",
                body.clone()
            )
            .await
            .is_err()
        );
        assert!(h.tool(header, "flock_send", body).await.is_err());
    }
    for path in [PREVIEW, SEND] {
        let spoof = json!({"op_id":"spoof","content":"review","targets":["codex"]});
        expect(
            h.post(path, &spoof).header("x-flock-peer", "claude"),
            StatusCode::FORBIDDEN,
        )
        .await;
        let response = h
            .client
            .post(format!("{}/api/v1/{path}", h.base))
            .bearer_auth(PEER)
            .header("x-flock-peer", "claude")
            .json(&json!({"op_id":"spoof","content":"review","targets":["codex"]}))
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::FORBIDDEN);
    }
    assert!(h.state.store.list_room_messages("R", 5).unwrap().is_empty());
    assert!(h.state.store.list_deliveries(None, 5).unwrap().is_empty());
    let mut body = send.clone();
    body["from_peer"] = json!("human");
    let by_admin = mcp::tool(&h.client, &h.base, ADMIN, None, "flock_send", body)
        .await
        .unwrap();
    let implicit = ok(h.post("messages", &send)).await;
    for sent in [by_admin, implicit] {
        let id = sent["message_id"].as_str().unwrap();
        assert_eq!(
            h.state.store.get_message(id).unwrap().unwrap().from_peer,
            "human"
        );
    }
}

#[tokio::test]
async fn t05_human_new_directory_and_incompatible_parent_references() {
    let h = Hub::new().await;
    h.seed("R", "old-parent", 1, None);
    h.seed("S", "other-parent", 2, None);
    let dir = tempfile::tempdir().unwrap();
    let cwd = dir.path().to_str().unwrap();
    let mut body = json!({"op_id":"new-directory","targets":["claude"],"reply_to":"other-parent",
        "content":"review this project",
        "routes":[{"peer_id":"claude","session_strategy":{"kind":"new","cwd":cwd}}]});
    for path in [PREVIEW, SEND] {
        expect(h.post(path, &body), StatusCode::BAD_REQUEST).await;
    }
    body["reply_to"] = json!("old-parent");
    body["channel_peers"] = json!(["claude", "codex"]);
    for path in [PREVIEW, SEND] {
        expect(h.post(path, &body), StatusCode::BAD_REQUEST).await;
    }
    assert_eq!(h.state.store.list_room_messages("R", 10).unwrap().len(), 1);
    assert_eq!(h.state.store.list_room_messages("S", 10).unwrap().len(), 1);
    assert_eq!(h.state.store.list_deliveries(None, 10).unwrap().len(), 2);
    assert_eq!(h.state.store.list_room_channels("R").unwrap().len(), 1);
    assert!(
        h.state
            .store
            .get_message_op("human", "new-directory")
            .unwrap()
            .is_none()
    );
    body.as_object_mut().unwrap().remove("channel_peers");
    let plan = ok(h.post(PREVIEW, &body)).await;
    assert_eq!(plan["workspaces"]["claude"], cwd);
    body["preview_fingerprint"] = plan["fingerprint"].clone();
    let sent = ok(h.post(SEND, &body)).await;
    let row = &sent["deliveries"][0];
    assert_eq!(row["session_strategy"]["kind"], "new");
    assert_eq!(row["session_strategy"]["cwd"], cwd);
    assert_ne!(row["target_session"], "A1");
    assert_eq!(sent["request_id"], sent["message_id"]);
    assert_eq!(h.state.store.list_room_messages("R", 10).unwrap().len(), 2);
}

#[tokio::test]
async fn t06_second_insert_rolls_back_everything_and_same_confirmed_operation_can_retry() {
    let dir = tempfile::tempdir().unwrap();
    let h = Hub::with_store(FlockStore::open(dir.path()).unwrap()).await;
    let sql = rusqlite::Connection::open(dir.path().join("flock.db")).unwrap();
    let mut body = json!({"op_id":"atomic-publish","content":"review both","reply_strategy":"all",
        "channel_peers":["claude","codex"]});
    let plan = ok(h.post(PREVIEW, &body)).await;
    assert_eq!(plan["targets"].as_array().unwrap().len(), 2);
    body["preview_fingerprint"] = plan["fingerprint"].clone();
    sql.execute_batch(
        "CREATE TRIGGER fail_second BEFORE INSERT ON deliveries
        WHEN (SELECT count(*) FROM deliveries WHERE message_id=NEW.message_id)=1
        BEGIN SELECT RAISE(ABORT, 'second delivery write failed'); END;",
    )
    .unwrap();
    let mut events = h.state.ui_tx.subscribe();
    let result = expect(h.post(SEND, &body), StatusCode::INTERNAL_SERVER_ERROR).await;
    assert!(
        result.to_string().contains("second delivery write failed"),
        "{result}"
    );
    assert!(h.state.store.list_room_messages("R", 5).unwrap().is_empty());
    assert_eq!(h.state.store.list_room_channels("R").unwrap().len(), 1);
    assert!(h.state.store.list_deliveries(None, 5).unwrap().is_empty());
    assert!(
        h.state
            .store
            .get_message_op("human", "atomic-publish")
            .unwrap()
            .is_none()
    );
    assert!(events.try_recv().is_err());
    assert!(h.state.queue_notify.notified().now_or_never().is_none());
    sql.execute_batch("DROP TRIGGER fail_second;").unwrap();
    let retried = ok(h.post(SEND, &body)).await;
    let duplicate = ok(h.post(SEND, &body)).await;
    assert_eq!(retried["message_id"], duplicate["message_id"]);
    assert_eq!(retried["channel_id"], duplicate["channel_id"]);
    assert_eq!(retried["request_id"], retried["message_id"]);
    assert_eq!(h.state.store.list_room_messages("R", 5).unwrap().len(), 1);
    assert_eq!(h.state.store.list_room_channels("R").unwrap().len(), 2);
    assert_eq!(h.state.store.list_deliveries(None, 5).unwrap().len(), 2);
    let rows = retried["deliveries"].as_array().unwrap();
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0]["target_peer"], "claude");
    assert_eq!(rows[1]["target_peer"], "codex");
}

#[tokio::test]
async fn t02_legacy_human_operation_replays_but_cannot_change_channel() {
    let h = Hub::new().await;
    let mut body = json!({"op_id":"before-upgrade","content":"review","targets":["claude"]});
    let original = flock_hub::queue::validate_and_enqueue_human(
        &h.state,
        "R",
        serde_json::from_value(body.clone()).unwrap(),
    )
    .await
    .unwrap();
    let retried = ok(h.post(SEND, &body)).await;
    assert_eq!(retried["message_id"], original.message_id);
    assert_eq!(retried["channel_id"], "main");
    body["channel_peers"] = json!(["claude", "codex"]);
    expect(h.post(SEND, &body), StatusCode::CONFLICT).await;
    assert_eq!(h.state.store.list_room_messages("R", 5).unwrap().len(), 1);
    assert_eq!(h.state.store.list_deliveries(None, 5).unwrap().len(), 1);
    assert_eq!(h.state.store.list_room_channels("R").unwrap().len(), 1);
}

#[tokio::test]
async fn t12_antigravity_native_wait_cannot_assume_the_last_registered_session() {
    let h = Hub::new().await;
    let session = serde_json::from_value(json!({
        "peer_id":"antigravity","session_id":"ag-other-window","run_state":"idle"
    }))
    .unwrap();
    h.state.store.upsert_session(&session).unwrap();
    for arguments in [
        json!({"timeout_secs":1}),
        json!({"timeout_secs":1, "session_id":"  "}),
        json!({"timeout_secs":1, "session_id":"__new__"}),
        json!({"timeout_secs":1, "session_id":"__new__:pending"}),
    ] {
        let error = h
            .tool(Some("antigravity"), "flock_wait_inbox", arguments)
            .await
            .unwrap_err();
        assert!(error.contains("requires an explicit session_id"), "{error}");
    }
}
