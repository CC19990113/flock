use super::*;
use axum::{Json, Router, http::HeaderMap, routing::post};
use flock_core::{
    CreateFederationTokenRequest, DeliveryStatus, PeerProfile, UpdateFederationConfigRequest,
};
use flock_hub::{HubState, queue::validate_and_enqueue};
use flock_store::FlockStore;
use std::sync::Arc;
use tokio::net::TcpListener;

async fn listen(app: Router) -> String {
    let socket = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = socket.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(socket, app).await.unwrap() });
    format!("http://{addr}")
}

#[test]
fn credentials_only_go_to_secure_or_local_hubs() {
    for bad in [
        "http://example.com",
        "https://user@example.com",
        "https://host/?token=bad",
        "file:///tmp",
    ] {
        assert!(hub_url(bad).is_err());
    }
    assert_eq!(
        hub_url("https://host/path/").unwrap(),
        "https://host/path/api/v1/federation"
    );
    assert!(hub_url("http://[::1]:47200").is_ok());
}

async fn mock_gptbots() -> String {
    listen(
        Router::new()
            .route(
                "/v1/conversation",
                post(|headers: HeaderMap, Json(req): Json<Value>| async move {
                    assert_eq!(headers["authorization"], "Bearer mock-agent-key");
                    let user = req["user_id"].as_str().unwrap();
                    assert_eq!(user.len(), 32);
                    Json(json!({"conversation_id":format!("conv-{user}")}))
                }),
            )
            .route(
                "/v2/conversation/message",
                post(|headers: HeaderMap, Json(req): Json<Value>| async move {
                    assert_eq!(headers["authorization"], "Bearer mock-agent-key");
                    assert_eq!(req["response_mode"], "blocking");
                    assert_eq!(req["messages"][0]["role"], "user");
                    let input = &req["messages"][0]["content"][0];
                    assert_eq!(input["type"], "text");
                    assert!(
                        req["conversation_id"]
                            .as_str()
                            .unwrap()
                            .starts_with("conv-")
                    );
                    let output = if input["text"] == "empty" {
                        json!([])
                    } else {
                        json!([{"content":{"text":"第一段"}},{"content":{"text":input["text"]}}])
                    };
                    Json(json!({"conversation_id":req["conversation_id"],"output":output}))
                }),
            ),
    )
    .await
}

async fn fixture(dir: &std::path::Path) -> (Arc<HubState>, Bridge) {
    let store = FlockStore::open(dir).unwrap();
    let state = HubState::with_tokens(store, Some("local".into()), Some("admin".into()));
    state
        .federation
        .update_config(UpdateFederationConfigRequest {
            enabled: Some(true),
            ..Default::default()
        })
        .await
        .unwrap();
    let peer: PeerProfile = serde_json::from_value(json!({
        "id":"gptbots", "display_name":"GPTBots", "harness_kind":"cloud",
        "endpoint":{"kind":"cloud_pull","node_id":"gptbots"}
    }))
    .unwrap();
    state.store.upsert_peer(&peer).unwrap();
    let res = state
        .federation
        .create_inbound_token(CreateFederationTokenRequest {
            label: "bridge".into(),
            remote_node_id: Some("gptbots".into()),
            preset: Some("cloud-peer".into()),
            scopes: Some(vec!["cloud:inbox".into(), "cloud:reply".into()]),
        })
        .await
        .unwrap();
    let base = listen(flock_hub::build_router(state.clone())).await;
    (
        state,
        Bridge {
            client: Client::new(),
            hub: hub_url(&base).unwrap(),
            token: res.token,
            peer: "gptbots".into(),
            agent: Agent::GptBots(Api {
                endpoint: mock_gptbots().await,
                key: "mock-agent-key".into(),
            }),
            state_file: dir.join("state.json"),
            state: State::default(),
        },
    )
}

async fn send(state: &Arc<HubState>, room: &str, text: &str) {
    state.store.ensure_room(Some(room), Some(room)).unwrap();
    state
        .store
        .set_room_cloud_opt_in_peers(room, &["gptbots".into()])
        .unwrap();
    validate_and_enqueue(
        state,
        serde_json::from_value(json!({
            "room_id":room,"from_peer":"human","content":text,
            "targets":[{"peer_id":"gptbots","session_strategy":{"kind":"auto"}}]
        }))
        .unwrap(),
    )
    .await
    .unwrap();
}

#[tokio::test]
async fn gptbots_replies_into_original_room_and_recovers_pending_ack() {
    let dir = tempfile::tempdir().unwrap();
    let (state, mut bridge) = fixture(dir.path()).await;
    assert!(bridge.receive(true).await.unwrap().is_none());
    for (room, text) in [("one", "first"), ("one", "second"), ("two", "third")] {
        send(&state, room, text).await;
        let item = bridge.receive(true).await.unwrap().unwrap();
        let original = item.message_id.clone();
        let delivery = item.delivery_id.clone();
        bridge.deliver(item).await.unwrap();
        let messages = state.store.list_room_messages(room, 10).unwrap();
        let answer = messages
            .iter()
            .find(|m| m.reply_to.as_deref() == Some(&original))
            .unwrap();
        assert_eq!(answer.content, format!("第一段\n\n{text}"));
        assert_eq!(answer.from_peer, "gptbots");
        assert_eq!(
            state.store.get_delivery(&delivery).unwrap().unwrap().status,
            DeliveryStatus::Delivered
        );
        let saved = fs::read_to_string(&bridge.state_file).unwrap();
        assert!(
            !saved.contains("mock-agent-key")
                && !saved.contains(&bridge.token)
                && !saved.contains(text)
        );
        bridge.state = serde_json::from_str(&saved).unwrap();
        // Simulate losing the response from a successful ACK on a previous run.
        bridge.state.pending_ack = Some(delivery);
        bridge.acknowledge().await.unwrap();
        assert!(bridge.state.pending_ack.is_none());
    }
    assert_eq!(bridge.state.rooms.len(), 2);
    let mut ids = bridge.state.rooms.values();
    assert_ne!(ids.next(), ids.next());
}

#[tokio::test]
async fn empty_output_and_revoked_room_are_not_acknowledged() {
    let dir = tempfile::tempdir().unwrap();
    let (state, mut bridge) = fixture(dir.path()).await;
    for (room, text) in [("one", "empty"), ("two", "revoked")] {
        send(&state, room, text).await;
        let item = bridge.receive(true).await.unwrap().unwrap();
        let delivery = item.delivery_id.clone();
        if text == "revoked" {
            state.store.set_room_cloud_opt_in_peers(room, &[]).unwrap();
        }
        let err = bridge.deliver(item).await.unwrap_err().to_string();
        assert!(
            err.contains(if text == "empty" { "text reply" } else { "403" }),
            "{err}"
        );
        assert_eq!(
            state.store.get_delivery(&delivery).unwrap().unwrap().status,
            DeliveryStatus::Dispatched
        );
        assert_eq!(state.store.list_room_messages(room, 10).unwrap().len(), 1);
    }
}

#[tokio::test]
async fn gptbots_tool_can_dispatch_and_poll_but_has_no_inbox_scope() {
    let dir = tempfile::tempdir().unwrap();
    let (state, bridge) = fixture(dir.path()).await;
    let schema: Value = serde_json::from_str(include_str!(
        "../../../../adapters/gptbots-flock/openapi.json"
    ))
    .unwrap();
    let routes = schema["paths"].as_object().unwrap();
    let url = |operation: &str| {
        let route = routes
            .iter()
            .find(|(_, path)| {
                path.as_object()
                    .unwrap()
                    .values()
                    .any(|method| method["operationId"] == operation)
            })
            .unwrap()
            .0;
        format!(
            "{}{}",
            bridge.hub.trim_end_matches("/api/v1/federation"),
            route
        )
    };
    let tool = state
        .federation
        .create_inbound_token(CreateFederationTokenRequest {
            label: "tool".into(),
            remote_node_id: Some("gptbots".into()),
            preset: Some("cloud-peer".into()),
            scopes: Some(
                [
                    "federation:info",
                    "federation:peers",
                    "federation:dispatch",
                    "federation:rooms:read",
                ]
                .map(String::from)
                .to_vec(),
            ),
        })
        .await
        .unwrap()
        .token;
    let target:PeerProfile=serde_json::from_value(json!({
        "id":"test-target","display_name":"Local test target","harness_kind":"remote","endpoint":{"kind":"local"}
    })).unwrap();
    state.store.upsert_peer(&target).unwrap();
    for op in ["flockInfo", "flockPeers"] {
        assert_eq!(
            bridge
                .client
                .get(url(op))
                .bearer_auth(&tool)
                .send()
                .await
                .unwrap()
                .status(),
            200
        );
    }
    let fields = &schema["paths"]["/api/v1/federation/dispatch"]["post"]["requestBody"]["content"]
        ["application/json"]["schema"]["properties"];
    let body = json!({"origin_node_id":fields["origin_node_id"]["enum"][0],"origin_peer_id":fields["origin_peer_id"]["enum"][0],
        "origin_room_id":"task1","target_peer_id":"test-target","content":"hello"});
    let sent: Value = request(
        bridge
            .client
            .post(url("flockDispatch"))
            .bearer_auth(&tool)
            .json(&body),
        "dispatch",
    )
    .await
    .unwrap();
    let poll = url("flockPoll").replace("{room_id}", sent["remote_room_id"].as_str().unwrap());
    let result: Value = request(
        bridge
            .client
            .get(poll)
            .bearer_auth(&tool)
            .query(&[("after_message_id", sent["message_id"].as_str().unwrap())]),
        "poll",
    )
    .await
    .unwrap();
    assert_eq!(result["next_cursor"], sent["message_id"]);
    assert_eq!(
        bridge
            .client
            .get(format!("{}/inbox?target_peer=gptbots", bridge.hub))
            .bearer_auth(&tool)
            .send()
            .await
            .unwrap()
            .status(),
        403
    );
    assert_eq!(
        bridge
            .client
            .post(url("flockDispatch"))
            .bearer_auth(&bridge.token)
            .json(&body)
            .send()
            .await
            .unwrap()
            .status(),
        403
    );
}

#[tokio::test]
async fn grok_uses_only_final_text_and_resumes_only_with_opt_in() {
    let dir = tempfile::tempdir().unwrap();
    let (state, mut bridge) = fixture(dir.path()).await;
    let endpoint=listen(Router::new().route("/v1/responses",post(|headers:HeaderMap,Json(req):Json<Value>|async move{
        assert_eq!(headers["authorization"],"Bearer test-xai");
        assert_eq!(req["model"],"test-model");
        let text=req["input"][0]["content"].as_str().unwrap();
        assert_eq!(req["store"],text!="stateless");
        if text=="followup" {assert_eq!(req["previous_response_id"],"resp-first");}
        else {assert!(req.get("previous_response_id").is_none());}
        Json(json!({"id":format!("resp-{text}"),"status":"completed","output":[
            {"type":"reasoning","content":[{"type":"output_text","text":"private"}]},
            {"type":"message","role":"assistant","content":[{"type":"output_text","text":format!("answer-{text}")}]}
        ]}))
    }))).await;
    for (room, text) in [
        ("A", "first"),
        ("A", "followup"),
        ("B", "other"),
        ("A", "stateless"),
    ] {
        bridge.agent = Agent::Grok {
            api: Api {
                endpoint: endpoint.clone(),
                key: "test-xai".into(),
            },
            model: "test-model".into(),
            remember: text != "stateless",
        };
        send(&state, room, text).await;
        let item = bridge.receive(true).await.unwrap().unwrap();
        bridge.deliver(item).await.unwrap();
        assert!(
            state
                .store
                .list_room_messages(room, 10)
                .unwrap()
                .iter()
                .any(|msg| msg.content == format!("answer-{text}"))
        );
    }
}

#[tokio::test]
async fn permanent_input_errors_are_skipped_and_acked_without_calling_the_agent() {
    let dir = tempfile::tempdir().unwrap();
    let (state, mut bridge) = fixture(dir.path()).await;
    let program = dir.path().join("must-not-run");
    bridge.agent =
        Agent::Orca(orca::Chat::new("A".into(), "session".into(), Some(program)).unwrap());
    send(&state, "B", "wrong room").await;
    let wrong = bridge.receive(true).await.unwrap().unwrap();
    let wrong_id = wrong.delivery_id.clone();
    bridge.deliver(wrong).await.unwrap();
    assert_eq!(state.store.list_room_messages("B", 10).unwrap().len(), 1);
    state.store.ensure_room(Some("A"), None).unwrap();
    state
        .store
        .set_room_cloud_opt_in_peers("A", &["gptbots".into()])
        .unwrap();
    validate_and_enqueue(
        &state,
        serde_json::from_value(json!({
            "room_id":"A", "from_peer":"human", "content":"",
            "attachments":[{"name":"photo.png","mime_type":"image/png","uri":"file:///not-read"}],
            "targets":[{"peer_id":"gptbots","session_strategy":{"kind":"auto"}}]
        }))
        .unwrap(),
    )
    .await
    .unwrap();
    let image = bridge.receive(true).await.unwrap().unwrap();
    let image_id = image.delivery_id.clone();
    bridge.deliver(image).await.unwrap();
    for id in [wrong_id, image_id] {
        let delivery = state.store.get_delivery(&id).unwrap().unwrap();
        assert_eq!(delivery.status, DeliveryStatus::Delivered);
        assert!(delivery.lease_until.is_none());
    }
    assert_eq!(state.store.list_room_messages("A", 10).unwrap().len(), 1);
    assert!(bridge.receive(true).await.unwrap().is_none());
    assert!(bridge.state.pending_ack.is_none() && bridge.state.orca_requests.is_empty());
}

#[test]
fn orca_only_accepts_a_complete_final_reply_to_the_latest_prompt() {
    let chat = orca::Chat::new("A".into(), "session".into(), None).unwrap();
    let read = json!({"source":"chat","kind":"chat","state":"done","orcaSessionId":"session","entries":[
        {"kind":"message","role":"user","text":"prompt"},
        {"kind":"message","role":"assistant","text":"progress"},
        {"kind":"tool","name":"check"},
        {"kind":"message","role":"assistant","text":"answer"}
    ]});
    assert_eq!(chat.extract_reply(&read, "prompt").unwrap(), "answer");
    assert!(chat.extract_reply(&read, "other").is_err());
    for (field, value) in [
        ("state", json!("working")),
        ("state", Value::Null),
        ("source", json!("transcript")),
        ("kind", json!("terminal")),
        ("orcaSessionId", json!("other")),
    ] {
        let mut changed = read.clone();
        changed[field] = value;
        assert!(chat.extract_reply(&changed, "prompt").is_err(), "{field}");
    }
    for index in [0, 3] {
        let mut changed = read.clone();
        changed["entries"][index]["shortened"] = json!(true);
        assert!(chat.extract_reply(&changed, "prompt").is_err());
    }
    // Orca represents an oversized final entry with a system marker. Never fall back to progress.
    let mut changed = read;
    changed["entries"][3] = json!({"kind":"message","role":"system","shortened":true});
    assert!(chat.extract_reply(&changed, "prompt").is_err());
}

#[test]
fn credentials_rotate_without_losing_legacy_rooms_or_receipts() -> Result<()> {
    for grok in [false, true] {
        let dir = tempfile::tempdir()?;
        let agent = |key: &str, endpoint: &str, model: &str| {
            let api = Api {
                key: key.into(),
                endpoint: endpoint.into(),
            };
            if grok {
                Agent::Grok {
                    api,
                    model: model.into(),
                    remember: true,
                }
            } else {
                Agent::GptBots(api)
            }
        };
        let original = agent("old", "endpoint", "model");
        let rotated = agent("new", "endpoint", "model");
        let legacy = if grok {
            id_for(&["peer", "endpoint", "old", "model"])
        } else {
            id_for(&["peer", "endpoint", "old"])
        };
        let old_path = dir.path().join(format!("{legacy}.json"));
        fs::write(
            &old_path,
            br#"{"rooms":{"room":"saved"},"pending_ack":"delivery"}"#,
        )?;
        // An already rotated key cannot identify an unmigrated, unrelated legacy file.
        assert!(rotated.load_state(dir.path(), "peer")?.1.rooms.is_empty());
        let (path, _) = original.load_state(dir.path(), "peer")?;
        assert!(path.is_file() && !old_path.exists());
        let (new_path, state) = rotated.load_state(dir.path(), "peer")?;
        assert_eq!(path, new_path);
        assert_eq!(state.rooms["room"], "saved");
        assert_eq!(state.pending_ack.as_deref(), Some("delivery"));
        assert!(
            rotated
                .load_state(dir.path(), "other-peer")?
                .1
                .rooms
                .is_empty()
        );
        assert_ne!(
            rotated.state_id("peer"),
            agent("new", "other", "model").state_id("peer")
        );
        if grok {
            assert_ne!(
                rotated.state_id("peer"),
                agent("new", "endpoint", "other").state_id("peer")
            );
        }
    }
    Ok(())
}

#[tokio::test]
async fn grok_restarts_only_stale_rooms_and_clears_the_id_before_retrying() -> Result<()> {
    use axum::http::StatusCode;
    use std::sync::Mutex;
    let dir = tempfile::tempdir()?;
    let (hub, mut bridge) = fixture(dir.path()).await;
    let calls = Arc::new(Mutex::new(Vec::new()));
    let log = calls.clone();
    let handler = move |Json(req): Json<Value>| {
        let log = log.clone();
        async move {
            let text = req["input"][0]["content"].as_str().unwrap();
            let previous = req["previous_response_id"].as_str();
            log.lock()
                .unwrap()
                .push((text.to_owned(), previous.map(str::to_owned)));
            assert_eq!(req["store"], true);
            match (text, previous) {
                ("expired" | "retry-fails", Some(_)) | ("no-history", _) => (
                    StatusCode::NOT_FOUND,
                    Json(
                        json!({"error":{"code":"previous_response_not_found", "message":"private detail"}}),
                    ),
                ),
                ("retry-fails", None) => (StatusCode::SERVICE_UNAVAILABLE, Json(json!({}))),
                ("bad-model", _) => (
                    StatusCode::NOT_FOUND,
                    Json(json!({"error":{"message":"model not found"}})),
                ),
                ("rate-limit", _) => (
                    StatusCode::TOO_MANY_REQUESTS,
                    Json(json!({"error":{"code":"previous_response_expired"}})),
                ),
                _ => (
                    StatusCode::OK,
                    Json(json!({
                        "id":format!("new-{text}"),"status":"completed",
                        "output":[{"type":"message","role":"assistant","content":[{"type":"output_text","text":format!("answer-{text}")}]}]
                    })),
                ),
            }
        }
    };
    bridge.agent = Agent::Grok {
        api: Api {
            endpoint: listen(Router::new().route("/v1/responses", post(handler))).await,
            key: "mock".into(),
        },
        model: "test".into(),
        remember: true,
    };
    let untouched = id_for(&[&bridge.hub, &bridge.peer, "unrelated"]);
    bridge
        .state
        .rooms
        .insert(untouched.clone(), "untouched".into());
    for (room, prior, expected_calls, success) in [
        ("expired", true, vec![Some("old"), None], true),
        ("local-expiry", true, vec![None], true),
        ("retry-fails", true, vec![Some("old"), None], false),
        ("bad-model", true, vec![Some("old")], false),
        ("rate-limit", true, vec![Some("old")], false),
        ("no-history", false, vec![None], false),
    ] {
        let key = id_for(&[&bridge.hub, &bridge.peer, room]);
        if prior {
            bridge.state.rooms.insert(key.clone(), "old".into());
        }
        if room == "local-expiry" {
            bridge
                .state
                .grok_expires_at
                .insert(key.clone(), now_unix_secs() - 1);
        }
        bridge.save()?;
        send(&hub, room, room).await;
        let item = bridge.receive(true).await?.unwrap();
        let id = item.delivery_id.clone();
        let result = bridge.deliver(item).await;
        assert_eq!(result.is_ok(), success, "{room}: {result:?}");
        if let Err(err) = result {
            assert!(!format!("{err:#}").contains("private detail"));
        }
        let expected: Vec<_> = expected_calls
            .into_iter()
            .map(|id| (room.to_string(), id.map(String::from)))
            .collect();
        assert_eq!(
            std::mem::take(&mut *calls.lock().unwrap()),
            expected,
            "{room}"
        );
        bridge.state = serde_json::from_slice(&fs::read(&bridge.state_file)?)?;
        assert_eq!(bridge.state.rooms[&untouched], "untouched");
        let delivery = hub.store.get_delivery(&id)?.unwrap();
        if success {
            assert_eq!(delivery.status, DeliveryStatus::Delivered);
            assert_eq!(bridge.state.rooms[&key], format!("new-{room}"));
            assert!(bridge.state.grok_expires_at[&key] > now_unix_secs());
            assert_eq!(hub.store.list_room_messages(room, 10)?.len(), 2);
        } else {
            assert_eq!(delivery.status, DeliveryStatus::Dispatched);
            assert_eq!(hub.store.list_room_messages(room, 10)?.len(), 1);
            if matches!(room, "bad-model" | "rate-limit") {
                assert_eq!(bridge.state.rooms[&key], "old");
            } else {
                assert!(!bridge.state.rooms.contains_key(&key));
            }
        }
    }
    Ok(())
}

#[test]
fn grok_expiry_requires_evidence_about_the_previous_response() {
    let error = json!({"error":{"message":"Previous response with id abc not found"}});
    assert!(stale_grok_response(400, &error));
    assert!(stale_grok_response(
        410,
        &json!({"param":"previous_response_id","code":"expired"})
    ));
    for code in [401, 403, 429, 500] {
        assert!(!stale_grok_response(code, &error));
    }
    assert!(!stale_grok_response(
        404,
        &json!({"error":"Endpoint not found"})
    ));
    assert!(!stale_grok_response(
        400,
        &json!({"error":{"message":"previous_response_id cannot be combined with conversation"}})
    ));
}

#[tokio::test]
async fn pending_ack_recovers_from_cancelled_or_missing_delivery_but_keeps_peer_errors() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let (state, mut bridge) = fixture(dir.path()).await;

    // 1. Unknown/purged delivery (HTTP 404 "unknown delivery '<id>'") clears pending_ack.
    bridge.state.pending_ack = Some("del-missing-1".into());
    bridge.save()?;
    bridge.acknowledge().await?;
    assert!(bridge.state.pending_ack.is_none());

    // 2. Cancelled delivery (HTTP 400 "delivery '<id>' is in terminal status 'cancelled'") clears pending_ack.
    send(&state, "room-cancel", "hello").await;
    let item = bridge.receive(true).await?.unwrap();
    let del_id = item.delivery_id.clone();
    state.store.update_delivery(
        &del_id,
        DeliveryStatus::Cancelled,
        None,
        None,
        None,
        None,
        None,
    )?;
    bridge.state.pending_ack = Some(del_id);
    bridge.save()?;
    bridge.acknowledge().await?;
    assert!(bridge.state.pending_ack.is_none());

    // Subsequent deliveries are no longer blocked.
    send(&state, "room-next", "after recovery").await;
    let next = bridge.receive(true).await?.unwrap();
    assert_eq!(next.room_id, "room-next");

    // 3. Unknown target peer (HTTP 404 "unknown target peer '...'") must NOT clear pending_ack.
    bridge.peer = "nonexistent-peer".into();
    bridge.state.pending_ack = Some("del-keep-1".into());
    assert!(bridge.acknowledge().await.is_err());
    assert_eq!(bridge.state.pending_ack.as_deref(), Some("del-keep-1"));

    // 4. Unit checks for permanent_ack_error matching boundaries.
    assert!(permanent_ack_error(
        404,
        &json!({"error": "not found: unknown delivery 'del-1'"}),
        "del-1"
    ));
    assert!(!permanent_ack_error(
        404,
        &json!({"error": "not found: unknown delivery 'del-2'"}),
        "del-1"
    ));
    assert!(!permanent_ack_error(
        404,
        &json!({"error": "not found: unknown target peer 'gptbots'"}),
        "del-1"
    ));
    assert!(permanent_ack_error(
        400,
        &json!({"error": "invalid request: delivery 'del-1' is in terminal status 'failed'"}),
        "del-1"
    ));
    assert!(!permanent_ack_error(
        403,
        &json!({"error": "delivery 'del-1' does not belong to target_peer 'gptbots'"}),
        "del-1"
    ));
    assert!(!permanent_ack_error(
        500,
        &json!({"error": "unknown delivery 'del-1'"}),
        "del-1"
    ));
    Ok(())
}
