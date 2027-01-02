//! A channel transfer has its own request, a verifiable source delivery,
//! and an independent stop scope. Exercise the real HTTP routes and SQLite.
use flock_core::{DispatchPreference, HarnessKind, PeerEndpoint, PeerPermissions, PeerProfile};
use flock_hub::{HubState, build_router};
use flock_store::FlockStore;
use reqwest::Client;
use serde_json::{Value, json};
use std::time::Duration;

async fn post(client: &Client, url: &str, body: &Value) -> Value {
    let res = client.post(url).json(body).send().await.unwrap();
    let status = res.status();
    let value = res.json::<Value>().await.unwrap();
    assert!(status.is_success(), "{status} {value}");
    value
}

fn route(peer: &str, session: &str) -> Value {
    json!({"peer_id":peer,"session_strategy":{"kind":"existing","session_id":session}})
}

async fn review_room() -> (
    std::sync::Arc<HubState>,
    String,
    String,
    Client,
    tokio::task::JoinHandle<()>,
) {
    let store = FlockStore::open_in_memory().unwrap();
    let members = ["review-lead", "review-helper", "observer"].map(String::from);
    for id in &members {
        store
            .upsert_peer(&PeerProfile {
                id: id.clone(),
                display_name: id.clone(),
                aliases: vec![],
                harness_kind: HarnessKind::Pi,
                capabilities: vec![],
                description: String::new(),
                endpoint: PeerEndpoint::Local,
                permissions: PeerPermissions {
                    debounce_ms: 0,
                    max_autonomous_hops: 6,
                    dispatch_preference: DispatchPreference::CliOnly,
                    ..Default::default()
                },
            })
            .unwrap();
    }
    for (peer, session) in [("review-lead", "lead-session"), ("review-helper", "C2")] {
        store
            .upsert_session(
                &serde_json::from_value(json!({
                    "peer_id":peer, "session_id":session, "updated_at":flock_core::now_unix_ms()
                }))
                .unwrap(),
            )
            .unwrap();
    }
    let room = store.create_room(None, &members, None, None).unwrap().id;
    let state = HubState::new(store);
    let socket = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}/api/v1", socket.local_addr().unwrap());
    let app =
        build_router(state.clone()).into_make_service_with_connect_info::<std::net::SocketAddr>();
    let server = tokio::spawn(async move { axum::serve(socket, app).await.unwrap() });
    let client = Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(10))
        .build()
        .unwrap();
    (state, base, room, client, server)
}

#[tokio::test]
async fn t16_same_transfer_text_is_scoped_to_the_source_request() {
    let (state, base, room, client, server) = review_room().await;
    let url = format!("{base}/rooms/{room}/messages");
    let ask = json!({
        "from_peer":"human", "content":"Review.",
        "targets":[route("review-lead","lead-session")]
    });
    let mut seen = Vec::new();
    for _ in 0..2 {
        let root = post(&client, &url, &ask).await;
        let handoff = json!({
            "from_peer":"review-lead","from_session":"lead-session",
            "content":"Check the edge cases in C2.",
            "parent_message_id":root["message_id"],
            "channel_peers":["review-helper","review-lead"],
            "targets":[route("review-helper","C2")]
        });
        let child = post(&client, &url, &handoff).await;
        assert_eq!(child["root_request_id"], root["message_id"]);
        assert_eq!(child["parent_turn_id"], root["deliveries"][0]["id"]);
        assert_eq!(child["deliveries"][0]["target_session"], "C2");
        let msg = state
            .store
            .get_message(child["message_id"].as_str().unwrap())
            .unwrap()
            .unwrap();
        assert_eq!(msg.reply_to, None);
        assert_eq!(msg.hop_count, 1);
        let replay = client.post(&url).json(&handoff).send().await.unwrap();
        assert!(replay.status().is_client_error());
        assert!(replay.text().await.unwrap().contains("duplicate or echoed"));
        seen.push(child);
    }
    assert_eq!(seen[0]["channel_id"], seen[1]["channel_id"]);
    assert_ne!(seen[0]["root_request_id"], seen[1]["root_request_id"]);
    assert_ne!(seen[0]["turn_id"], seen[1]["turn_id"]);
    assert_eq!(state.store.list_room_messages(&room, 10).unwrap().len(), 4);
    server.abort();
}

#[tokio::test]
async fn t10_final_cannot_be_redirected_by_a_transfer_parent() {
    let (state, base, room, client, server) = review_room().await;
    let url = format!("{base}/rooms/{room}/messages");
    let root = post(
        &client,
        &url,
        &json!({
            "from_peer":"human", "content":"Review.",
            "targets":[route("review-lead","lead-session")]
        }),
    )
    .await;
    let mut final_reply = json!({
        "from_peer":"review-lead","from_session":"lead-session",
        "content":"Final conclusion.","purpose":"final",
        "parent_message_id":root["message_id"],
        "channel_peers":["review-helper","review-lead"],
        "targets":[{"peer_id":"human"}]
    });
    let rejected = client.post(&url).json(&final_reply).send().await.unwrap();
    assert!(
        rejected.status().is_client_error(),
        "{}",
        rejected.text().await.unwrap()
    );
    assert_eq!(state.store.list_room_channels(&room).unwrap().len(), 1);
    assert_eq!(state.store.list_room_messages(&room, 5).unwrap().len(), 1);
    final_reply.as_object_mut().unwrap().remove("channel_peers");
    let saved = post(&client, &url, &final_reply).await;
    assert_eq!(saved["channel_id"], "main");
    assert_eq!(saved["request_id"], root["message_id"]);
    let msg = state
        .store
        .get_message(saved["message_id"].as_str().unwrap())
        .unwrap()
        .unwrap();
    assert_eq!(msg.reply_to.as_deref(), root["message_id"].as_str());
    assert_eq!(saved["deliveries"][0]["status"], "delivered");
    assert_eq!(saved["deliveries"][0]["target_peer"], "human");
    let replay = post(&client, &url, &final_reply).await;
    assert_eq!(replay["message_id"], saved["message_id"]);
    assert_eq!(replay["deliveries"], saved["deliveries"]);

    let subset = post(
        &client,
        &url,
        &json!({
            "from_peer":"human", "content":"Review in the subset.",
            "channel_peers":["review-helper","review-lead"],
            "targets":[route("review-lead","lead-session")]
        }),
    )
    .await;
    assert_ne!(subset["channel_id"], "main");
    final_reply["parent_message_id"] = subset["message_id"].clone();
    final_reply["channel_id"] = json!("main");
    let rejected = client.post(&url).json(&final_reply).send().await.unwrap();
    assert!(rejected.status().is_client_error());
    final_reply.as_object_mut().unwrap().remove("channel_id");
    final_reply["reply_to"] = root["message_id"].clone();
    let conflicting = client.post(&url).json(&final_reply).send().await.unwrap();
    assert!(conflicting.status().is_client_error());
    final_reply.as_object_mut().unwrap().remove("reply_to");
    let answer = post(&client, &url, &final_reply).await;
    assert_eq!(answer["channel_id"], subset["channel_id"]);
    assert_eq!(answer["request_id"], subset["message_id"]);
    assert_ne!(answer["message_id"], saved["message_id"]);
    assert_eq!(state.store.list_room_messages(&room, 5).unwrap().len(), 4);
    server.abort();
}

#[tokio::test]
async fn t17_http_proves_transfer_origin_and_stops_only_the_selected_branch() {
    let (state, base, room, client, server) = review_room().await;
    let url = format!("{base}/rooms/{room}/messages");
    let main = post(
        &client,
        &url,
        &json!({
            "room_id":room,"from_peer":"human","content":"Please review the changes.",
            "targets":[route("review-lead","lead-session")]
        }),
    )
    .await;
    assert_eq!(main["request_id"], main["message_id"]);
    assert_eq!(main["channel_id"], "main");
    let root = main["message_id"].as_str().unwrap();
    let handoff = json!({
        "room_id":room,"from_peer":"review-lead","from_session":"lead-session",
        "content":"Check the edge cases in C2.",
        "targets":[route("review-helper","C2")],"parent_message_id":root,
        "channel_peers":["review-helper","review-lead"]
    });
    let mut invalid = handoff.clone();
    invalid["parent_message_id"] = json!("unowned");
    let rejected = client.post(&url).json(&invalid).send().await.unwrap();
    assert!(rejected.status().is_client_error());
    assert_eq!(state.store.list_room_channels(&room).unwrap().len(), 1);
    assert_eq!(state.store.list_room_messages(&room, 5).unwrap().len(), 1);
    let child = post(&client, &url, &handoff).await;
    assert_eq!(child["request_id"], child["message_id"]);
    assert_eq!(child["root_request_id"], root);
    assert_eq!(child["parent_turn_id"], main["deliveries"][0]["id"]);
    assert_eq!(child["turn_id"], child["deliveries"][0]["id"]);
    assert_eq!(child["return_peer"], "review-lead");
    assert_eq!(child["return_session"], "lead-session");
    assert_eq!(child["return_channel_id"], "main");
    assert_eq!(child["return_message_id"], root);
    assert_eq!(child["deliveries"][0]["target_session"], "C2");
    assert_ne!(child["channel_id"], "main");
    let id = child["message_id"].as_str().unwrap();
    assert!(
        state
            .store
            .get_message(id)
            .unwrap()
            .unwrap()
            .reply_to
            .is_none()
    );
    let answer = post(
        &client,
        &url,
        &json!({
            "room_id":room,"from_peer":"review-helper","from_session":"C2",
            "reply_to":id,"content":"The review is complete.",
            "targets":[route("review-lead","lead-session")]
        }),
    )
    .await;
    assert_eq!(answer["channel_id"], child["channel_id"]);
    assert_eq!(answer["request_id"], id);
    assert_eq!(answer["turn_id"], child["turn_id"]);
    assert_eq!(answer["root_request_id"], root);
    let final_reply = post(
        &client,
        &url,
        &json!({
            "room_id":room,"from_peer":"review-lead","from_session":"lead-session",
            "reply_to":root,"content":"Final conclusion.","targets":[{"peer_id":"human"}]
        }),
    )
    .await;
    assert_eq!(final_reply["channel_id"], "main");
    assert_eq!(final_reply["request_id"], root);
    assert_eq!(final_reply["return_peer"], "human");
    let stop = post(&client, &format!("{base}/requests/{id}/stop"), &json!({})).await;
    assert_eq!(stop["targets"].as_array().unwrap().len(), 2);
    assert!(
        stop["targets"]
            .as_array()
            .unwrap()
            .iter()
            .all(|t| t["stop_status"] == "stopped")
    );
    assert!(!state.store.request_is_stopped(root).unwrap());
    assert!(state.store.request_is_stopped(id).unwrap());
    let history = client
        .get(format!(
            "{url}?channel_id={}",
            child["channel_id"].as_str().unwrap()
        ))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json::<Value>()
        .await
        .unwrap();
    let rows = history
        .as_array()
        .or_else(|| history["messages"].as_array())
        .unwrap();
    assert_eq!(rows.len(), 2);
    for row in rows {
        assert_eq!(row["request_id"], id);
        assert_eq!(row["root_request_id"], root);
        assert_eq!(row["request_stopped"], true);
    }
    server.abort();
}
