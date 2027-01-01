//! Federation room polling endpoint (`GET /api/v1/federation/rooms/{room_id}/messages`),
//! link-ownership / anti-spoofing hardening, active `flock_wait_inbox(room_id=...)` absorption
//! and the `resolve_initial_session` Step 5 fallback.

use flock_core::{
    now_unix_ms, ChatMessage, DeliveryRecord, DeliveryStatus, DispatchPreference, FederationConfig,
    FederationFrame,
    FederationGoalDispatchRequest, FederationInboundToken, FederationListenMode, FederationPushEvent,
    FederationRoomLink, HarnessKind, PeerEndpoint, PeerPermissions, PeerProfile, RunState,
    SendMessageRequest, SessionRef, SessionStrategy, TargetRoute, CLOUD_PEER_MINIMAL_SCOPES,
};
use flock_hub::federation::FederationCallerContext;
use flock_hub::{serve, HubState};
use flock_store::FlockStore;
use futures_util::{SinkExt, StreamExt};
use serde_json::{json, Value};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::net::TcpListener;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::{connect_async, tungstenite::Message as WsMsg};

const DENIED_MSG: &str = "room is not accessible to this federation caller";

struct Node {
    addr: std::net::SocketAddr,
    base_url: String,
    state: Arc<HubState>,
    peer_token: String,
    admin_token: String,
    http: reqwest::Client,
    _dir: tempfile::TempDir,
}

fn custom_peer(id: &str, pref: DispatchPreference, allow_new_session: bool) -> PeerProfile {
    PeerProfile {
        id: id.to_string(),
        display_name: id.to_string(),
        aliases: Vec::new(),
        // No runtime adapter is registered for `Remote` harnesses, so nothing real is spawned.
        harness_kind: HarnessKind::Remote,
        capabilities: vec!["coding".to_string()],
        description: String::new(),
        endpoint: PeerEndpoint::Local,
        permissions: PeerPermissions {
            dispatch_preference: pref,
            allow_new_session,
            ..PeerPermissions::default()
        },
    }
}

async fn start_node(name: &str) -> Node {
    let dir = tempfile::tempdir().unwrap();
    let store = FlockStore::open(dir.path()).unwrap();
    let peer_token = format!("peer-token-{name}");
    let admin_token = format!("admin-token-{name}");
    let state = HubState::with_tokens(
        store,
        Some(peer_token.clone()),
        Some(admin_token.clone()),
    );
    state
        .store
        .upsert_peer(&custom_peer("fed-target", DispatchPreference::AppFirst, true))
        .unwrap();

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let st = Arc::clone(&state);
    tokio::spawn(async move {
        let _ = serve(listener, st).await;
    });
    let node = Node {
        addr,
        base_url: format!("http://127.0.0.1:{}", addr.port()),
        state,
        peer_token,
        admin_token,
        http: reqwest::Client::new(),
        _dir: dir,
    };
    let resp = node
        .http
        .put(format!("{}/api/v1/federation/config", node.base_url))
        .bearer_auth(&node.admin_token)
        .json(&json!({
            "display_name": "Polling",
            "enabled": true,
            "listen_mode": FederationListenMode::LoopbackOnly,
            "discoverable": false,
            "allow_lan_pairing": false,
            "external_url": null,
            "allowed_hosts": [],
            "allow_any_tunnel_host": false,
            "allow_remote_verify_cmd": false,
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status().as_u16(), 200);
    node
}

/// Returns `(token_id, bearer_token)` with full `"federation"` scope for general hub-to-hub tests.
async fn mint_token(node: &Node, label: &str, remote_node_id: Option<&str>) -> (String, String) {
    let v: Value = node
        .http
        .post(format!("{}/api/v1/federation/tokens", node.base_url))
        .bearer_auth(&node.admin_token)
        .json(&json!({ "label": label, "remote_node_id": remote_node_id, "preset": "full" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    (
        v["summary"]["id"].as_str().unwrap().to_string(),
        v["token"].as_str().unwrap().to_string(),
    )
}

fn dispatch_body(
    origin_node_id: &str,
    origin_room_id: &str,
    target_room_id: Option<&str>,
    content: &str,
) -> Value {
    json!({
        "origin_node_id": origin_node_id,
        "origin_room_id": origin_room_id,
        "target_room_id": target_room_id,
        "origin_peer_id": "remote-agent",
        "origin_session": null,
        "origin_room_title": "Remote room",
        "origin_callback_url": null,
        "origin_callback_token": null,
        "target_peer_id": "fed-target",
        "session_strategy": SessionStrategy::Auto,
        "content": content,
        "reply_to": null,
    })
}

async fn dispatch(
    node: &Node,
    token: &str,
    origin_node_id: &str,
    origin_room_id: &str,
    target_room_id: Option<&str>,
    content: &str,
) -> reqwest::Response {
    node.http
        .post(format!("{}/api/v1/federation/dispatch", node.base_url))
        .bearer_auth(token)
        .json(&dispatch_body(
            origin_node_id,
            origin_room_id,
            target_room_id,
            content,
        ))
        .send()
        .await
        .unwrap()
}

async fn dispatch_ok(
    node: &Node,
    token: &str,
    origin_node_id: &str,
    origin_room_id: &str,
    content: &str,
) -> String {
    let resp = dispatch(node, token, origin_node_id, origin_room_id, None, content).await;
    assert_eq!(resp.status().as_u16(), 200, "dispatch should succeed");
    let v: Value = resp.json().await.unwrap();
    v["remote_room_id"].as_str().unwrap().to_string()
}

async fn poll(node: &Node, token: &str, room_id: &str, query: &str) -> reqwest::Response {
    node.http
        .get(format!(
            "{}/api/v1/federation/rooms/{room_id}/messages{query}",
            node.base_url
        ))
        .bearer_auth(token)
        .send()
        .await
        .unwrap()
}

async fn assert_denied(resp: reqwest::Response) -> Value {
    assert_eq!(resp.status().as_u16(), 403);
    let body: Value = resp.json().await.unwrap();
    assert!(
        body["error"].as_str().unwrap().contains(DENIED_MSG),
        "unexpected denial body: {body}"
    );
    body
}

fn chat_msg(room_id: &str, content: &str) -> ChatMessage {
    ChatMessage {
        id: format!("msg-{}", uuid::Uuid::new_v4()),
        room_id: room_id.to_string(),
        from_peer: "fed-target".to_string(),
        from_session: None,
        content: content.to_string(),
        reply_to: None,
        hop_count: 0,
        attachments: Vec::new(),
        created_at: now_unix_ms(),
        token_usage: None,
    }
}

// ---------------------------------------------------------------------------------------------
// Task 1: ownership, anti-spoofing, polling endpoint
// ---------------------------------------------------------------------------------------------

#[tokio::test]
async fn target_room_id_requires_ownership_and_errors_are_uniform() {
    let node = start_node("own").await;
    let (_a_id, tok_a) = mint_token(&node, "A", Some("node-a")).await;
    let (_b_id, tok_b) = mint_token(&node, "B", Some("node-b")).await;

    let room_a = dispatch_ok(&node, &tok_a, "node-a", "origin-a", "hello from A").await;
    let private_room = node
        .state
        .store
        .ensure_room(None, Some("private local"))
        .unwrap();

    // Token B -> local private room (no federation link at all).
    let denied_private = assert_denied(
        dispatch(&node, &tok_b, "node-b", "origin-b", Some(&private_room.id), "x").await,
    )
    .await;
    // Token B -> Token A's room.
    let denied_a = assert_denied(
        dispatch(&node, &tok_b, "node-b", "origin-b", Some(&room_a), "x").await,
    )
    .await;
    // Nonexistent room: byte-identical error (no room-id enumeration).
    let denied_missing = assert_denied(
        dispatch(&node, &tok_b, "node-b", "origin-b", Some("room-does-not-exist"), "x").await,
    )
    .await;
    assert_eq!(denied_private, denied_a);
    assert_eq!(denied_a, denied_missing);

    // The private room was neither written to nor linked.
    assert!(node
        .state
        .store
        .list_room_messages(&private_room.id, 10)
        .unwrap()
        .is_empty());
    assert!(node
        .state
        .store
        .find_room_links_by_local(&private_room.id)
        .unwrap()
        .is_empty());

    // The owner can still target its own room.
    let ok = dispatch(&node, &tok_a, "node-a", "origin-a", Some(&room_a), "again").await;
    assert_eq!(ok.status().as_u16(), 200);
    let v: Value = ok.json().await.unwrap();
    assert_eq!(v["remote_room_id"].as_str().unwrap(), room_a);
}

#[tokio::test]
async fn polling_is_owner_only_federation_only_and_uniform() {
    let node = start_node("poll").await;
    let (_a_id, tok_a) = mint_token(&node, "A", Some("node-a")).await;
    let (_b_id, tok_b) = mint_token(&node, "B", Some("node-b")).await;
    let room_a = dispatch_ok(&node, &tok_a, "node-a", "origin-a", "first").await;

    // Owner reads its room.
    let resp = poll(&node, &tok_a, &room_a, "").await;
    assert_eq!(resp.status().as_u16(), 200);
    let v: Value = resp.json().await.unwrap();
    assert_eq!(v["room"]["id"].as_str().unwrap(), room_a);
    assert_eq!(v["messages"].as_array().unwrap().len(), 1);
    assert_eq!(v["has_more"], json!(false));
    assert_eq!(
        v["next_cursor"].as_str().unwrap(),
        v["messages"][0]["id"].as_str().unwrap()
    );

    // Another token cannot read it; a missing room gives the identical response.
    let b_on_a = assert_denied(poll(&node, &tok_b, &room_a, "").await).await;
    let b_on_missing = assert_denied(poll(&node, &tok_b, "room-nope", "").await).await;
    assert_eq!(b_on_a, b_on_missing);

    // A local Admin is not a federation caller.
    let admin = poll(&node, &node.admin_token, &room_a, "").await;
    assert_eq!(admin.status().as_u16(), 403);
    let admin_body: Value = admin.json().await.unwrap();
    assert!(admin_body["error"].as_str().unwrap().contains(DENIED_MSG));

    // Limit is clamped and `has_more` is reported.
    for i in 0..3 {
        node.state
            .store
            .insert_message(&chat_msg(&room_a, &format!("extra {i}")))
            .unwrap();
    }
    let v: Value = poll(&node, &tok_a, &room_a, "?limit=2").await.json().await.unwrap();
    assert_eq!(v["messages"].as_array().unwrap().len(), 2);
    assert_eq!(v["has_more"], json!(true));
    let cursor = v["next_cursor"].as_str().unwrap().to_string();
    let v: Value = poll(&node, &tok_a, &room_a, &format!("?limit=0&after_message_id={cursor}"))
        .await
        .json()
        .await
        .unwrap();
    assert_eq!(v["messages"].as_array().unwrap().len(), 1, "limit=0 clamps to 1");
}

#[tokio::test]
async fn multi_token_same_origin_room_id_is_isolated() {
    let node = start_node("multi").await;
    // Legacy compatibility mode: unbound tokens isolate rooms by origin_token_id.
    node.state
        .federation
        .update_config(flock_core::UpdateFederationConfigRequest {
            allow_unbound_node_identity: Some(true),
            ..Default::default()
        })
        .await
        .unwrap();
    let (a_id, tok_a) = mint_token(&node, "A", None).await;
    let (b_id, tok_b) = mint_token(&node, "B", None).await;

    let ra1 = dispatch_ok(&node, &tok_a, "node-x", "shared-origin", "a1").await;
    let rb1 = dispatch_ok(&node, &tok_b, "node-x", "shared-origin", "b1").await;
    assert_ne!(ra1, rb1, "same origin_room_id from another token must get its own room");
    let ra2 = dispatch_ok(&node, &tok_a, "node-x", "shared-origin", "a2").await;
    let rb2 = dispatch_ok(&node, &tok_b, "node-x", "shared-origin", "b2").await;
    assert_eq!(ra1, ra2);
    assert_eq!(rb1, rb2);

    let links_a = node.state.store.find_room_links_by_local(&ra1).unwrap();
    assert!(links_a
        .iter()
        .all(|l| l.origin_token_id.as_deref() == Some(a_id.as_str())));
    let links_b = node.state.store.find_room_links_by_local(&rb1).unwrap();
    assert!(links_b
        .iter()
        .all(|l| l.origin_token_id.as_deref() == Some(b_id.as_str())));

    // Messages never cross over.
    let v: Value = poll(&node, &tok_a, &ra1, "").await.json().await.unwrap();
    assert_eq!(v["messages"].as_array().unwrap().len(), 2);
    assert_denied(poll(&node, &tok_a, &rb1, "").await).await;
}

#[tokio::test]
async fn verified_node_id_survives_token_rotation() {
    let node = start_node("rotate").await;
    let (_t1_id, tok1) = mint_token(&node, "old", Some("node-A")).await;
    let room = dispatch_ok(&node, &tok1, "node-A", "origin-1", "hi").await;

    let link = node
        .state
        .store
        .find_room_links_by_local(&room)
        .unwrap()
        .remove(0);
    assert_eq!(link.verified_node_id.as_deref(), Some("node-A"));

    // Rotated token (new token id, same verified node) keeps access and reuses the room.
    let (_t2_id, tok2) = mint_token(&node, "rotated", Some("node-A")).await;
    assert_eq!(poll(&node, &tok2, &room, "").await.status().as_u16(), 200);
    let again = dispatch_ok(&node, &tok2, "node-A", "origin-1", "hi again").await;
    assert_eq!(again, room);

    // A different verified node, and a node-less token, are both rejected.
    let (_t3_id, tok3) = mint_token(&node, "other-node", Some("node-C")).await;
    let (_t4_id, tok4) = mint_token(&node, "no-node", None).await;
    assert_denied(poll(&node, &tok3, &room, "").await).await;
    assert_denied(poll(&node, &tok4, &room, "").await).await;
}

#[tokio::test]
async fn legacy_unmigrated_link_matches_by_remote_hub_id() {
    let node = start_node("legacy").await;
    let room = node
        .state
        .store
        .ensure_room(None, Some("legacy room"))
        .unwrap();
    node.state
        .store
        .insert_message(&chat_msg(&room.id, "legacy message"))
        .unwrap();
    node.state
        .store
        .upsert_federation_room_link(&FederationRoomLink {
            local_room_id: room.id.clone(),
            remote_hub_id: "node-legacy".into(),
            remote_room_id: "remote-room".into(),
            remote_peer_id: "remote-agent".into(),
            local_peer_id: "fed-target".into(),
            origin_token_id: None,
            verified_node_id: None,
            updated_at: now_unix_ms(),
        })
        .unwrap();
    let (_i, tok_legacy) = mint_token(&node, "legacy", Some("node-legacy")).await;
    let (_j, tok_other) = mint_token(&node, "other", Some("node-other")).await;
    let (_k, tok_none) = mint_token(&node, "tokenonly", None).await;
    assert_eq!(
        poll(&node, &tok_legacy, &room.id, "").await.status().as_u16(),
        200
    );
    assert_denied(poll(&node, &tok_other, &room.id, "").await).await;
    assert_denied(poll(&node, &tok_none, &room.id, "").await).await;
}

#[tokio::test]
async fn long_poll_wakes_on_new_message_and_times_out_with_cursor() {
    let node = Arc::new(start_node("longpoll").await);
    let (_a, tok_a) = mint_token(&node, "A", Some("node-a")).await;
    let room = dispatch_ok(&node, &tok_a, "node-a", "origin-a", "seed").await;
    let first: Value = poll(&node, &tok_a, &room, "").await.json().await.unwrap();
    let last_id = first["next_cursor"].as_str().unwrap().to_string();

    // Wake-up: a message arriving mid-wait returns immediately, far before wait_ms.
    let started = Instant::now();
    let poller = {
        let node = Arc::clone(&node);
        let (tok, room, last) = (tok_a.clone(), room.clone(), last_id.clone());
        tokio::spawn(async move {
            poll(
                &node,
                &tok,
                &room,
                &format!("?after_message_id={last}&wait_ms=20000"),
            )
            .await
            .json::<Value>()
            .await
            .unwrap()
        })
    };
    tokio::time::sleep(Duration::from_millis(300)).await;
    let wake = chat_msg(&room, "woke you");
    node.state.store.insert_message(&wake).unwrap();
    node.state.hub_inbox().notify_room(&room).await;
    let v = tokio::time::timeout(Duration::from_secs(5), poller)
        .await
        .expect("long poll must wake on notify")
        .unwrap();
    assert!(started.elapsed() < Duration::from_secs(5));
    assert_eq!(v["messages"].as_array().unwrap().len(), 1);
    assert_eq!(v["messages"][0]["id"].as_str().unwrap(), wake.id);
    assert_eq!(v["next_cursor"].as_str().unwrap(), wake.id);

    // Timeout: empty page and the cursor is preserved.
    let t = Instant::now();
    let v: Value = poll(
        &node,
        &tok_a,
        &room,
        &format!("?after_message_id={}&wait_ms=400", wake.id),
    )
    .await
    .json()
    .await
    .unwrap();
    assert!(t.elapsed() >= Duration::from_millis(350));
    assert!(v["messages"].as_array().unwrap().is_empty());
    assert_eq!(v["next_cursor"].as_str().unwrap(), wake.id);
    assert_eq!(v["has_more"], json!(false));

    // Messages already available are returned without waiting.
    let t = Instant::now();
    let v: Value = poll(&node, &tok_a, &room, "?wait_ms=20000").await.json().await.unwrap();
    assert!(t.elapsed() < Duration::from_secs(5));
    assert_eq!(v["messages"].as_array().unwrap().len(), 2);
}

#[tokio::test]
async fn after_message_id_from_another_room_is_bad_request() {
    let node = start_node("anchor").await;
    let (_a, tok_a) = mint_token(&node, "A", Some("node-a")).await;
    let room1 = dispatch_ok(&node, &tok_a, "node-a", "origin-1", "one").await;
    let room2 = dispatch_ok(&node, &tok_a, "node-a", "origin-2", "two").await;
    let v: Value = poll(&node, &tok_a, &room2, "").await.json().await.unwrap();
    let foreign_anchor = v["messages"][0]["id"].as_str().unwrap().to_string();

    let resp = poll(
        &node,
        &tok_a,
        &room1,
        &format!("?after_message_id={foreign_anchor}"),
    )
    .await;
    assert_eq!(resp.status().as_u16(), 400);
}

async fn ws_rpc(
    node: &Node,
    token: &str,
    claimed_node_id: &str,
    method: &str,
    params: Value,
) -> (bool, Option<Value>, Option<String>) {
    let url = format!("ws://127.0.0.1:{}/ws/federation", node.addr.port());
    let mut req = url.into_client_request().unwrap();
    req.headers_mut()
        .insert("Authorization", format!("Bearer {token}").parse().unwrap());
    let (mut ws, _) = connect_async(req).await.unwrap();
    let hello = FederationFrame::Hello {
        node_id: claimed_node_id.to_string(),
        display_name: "spoofer".into(),
        os: "linux".into(),
        version: "0.0.0".into(),
        callback_url: None,
        local_peers: vec![],
    };
    ws.send(WsMsg::Text(serde_json::to_string(&hello).unwrap().into()))
        .await
        .unwrap();
    let rpc_id = "rpc-spoof-1".to_string();
    let rpc = FederationFrame::RpcRequest {
        rpc_id: rpc_id.clone(),
        method: method.to_string(),
        params,
    };
    ws.send(WsMsg::Text(serde_json::to_string(&rpc).unwrap().into()))
        .await
        .unwrap();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    while let Ok(Some(Ok(msg))) = tokio::time::timeout_at(deadline, ws.next()).await {
        if let WsMsg::Text(txt) = msg
            && let Ok(FederationFrame::RpcResponse {
                rpc_id: rid,
                ok,
                result,
                error,
            }) = serde_json::from_str::<FederationFrame>(&txt)
            && rid == rpc_id
        {
            let _ = ws.close(None).await;
            return (ok, result, error);
        }
    }
    panic!("no RpcResponse received");
}

#[tokio::test]
async fn hello_frame_node_id_spoofing_cannot_read_or_hijack_victim_room() {
    let node = start_node("spoof").await;
    let (_v_id, tok_victim) = mint_token(&node, "victim", Some("node-victim")).await;
    let (_u_id, tok_unbound) = mint_token(&node, "unbound", None).await;
    let (_s_id, tok_spoofer) = mint_token(&node, "spoofer", Some("node-spoofer")).await;

    let victim_room = dispatch_ok(&node, &tok_victim, "node-victim", "victim-origin", "secret").await;

    // An unbound token self-reporting Hello.node_id is rejected and disconnected by default.
    let ws_url = format!("ws://127.0.0.1:{}/ws/federation", node.addr.port());
    let mut unbound_req = ws_url.into_client_request().unwrap();
    unbound_req.headers_mut().insert(
        "Authorization",
        format!("Bearer {tok_unbound}").parse().unwrap(),
    );
    let (mut ws_u, _) = connect_async(unbound_req).await.unwrap();
    let hello_u = FederationFrame::Hello {
        node_id: "node-victim".to_string(),
        display_name: "unbound".into(),
        os: "linux".into(),
        version: "0.0.0".into(),
        callback_url: None,
        local_peers: vec![],
    };
    ws_u.send(WsMsg::Text(serde_json::to_string(&hello_u).unwrap().into()))
        .await
        .unwrap();
    let mut terminated = false;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
    while let Ok(item) = tokio::time::timeout_at(deadline, ws_u.next()).await {
        match item {
            None | Some(Ok(WsMsg::Close(_))) | Some(Err(_)) => {
                terminated = true;
                break;
            }
            Some(Ok(WsMsg::Text(txt))) if txt.contains("\"type\":\"hello\"") => continue,
            other => panic!("unexpected frame on unbound WS after Hello: {other:?}"),
        }
    }
    assert!(terminated, "unbound Hello must terminate socket");
    // Unbound token HTTP dispatch with self-reported origin_node_id is also rejected.
    let unbound_disp = dispatch(&node, &tok_unbound, "node-victim", "spoof-origin", None, "x").await;
    assert_eq!(unbound_disp.status().as_u16(), 403);

    // Bound spoofer claiming the victim's node id in `Hello` is forced to its verified node_id,
    // so it cannot write into the victim room.
    let (ok, _res, err) = ws_rpc(
        &node,
        &tok_spoofer,
        "node-victim",
        "dispatch_message",
        dispatch_body("node-victim", "spoof-origin", Some(&victim_room), "hijack"),
    )
    .await;
    assert!(!ok, "spoofed Hello must not grant room access");
    assert!(err.unwrap().contains(DENIED_MSG));

    // Reusing the victim's origin_room_id must not map onto the victim's room either.
    let (ok, res, _err) = ws_rpc(
        &node,
        &tok_spoofer,
        "node-victim",
        "dispatch_message",
        dispatch_body("node-victim", "victim-origin", None, "reuse?"),
    )
    .await;
    assert!(ok);
    let spoof_room = res.unwrap()["remote_room_id"].as_str().unwrap().to_string();
    assert_ne!(spoof_room, victim_room);

    // HTTP polling remains closed to the spoofer, and the victim room has only its own message.
    assert_denied(poll(&node, &tok_spoofer, &victim_room, "").await).await;
    let v: Value = poll(&node, &tok_victim, &victim_room, "")
        .await
        .json()
        .await
        .unwrap();
    assert_eq!(v["messages"].as_array().unwrap().len(), 1);
    assert!(v["messages"][0]["content"].as_str().unwrap().contains("secret"));

    // The legitimately verified node (no Hello needed) still reuses its room over WS.
    let (ok, res, _) = ws_rpc(
        &node,
        &tok_victim,
        "whatever-hello-says",
        "dispatch_message",
        dispatch_body("node-victim", "victim-origin", None, "legit"),
    )
    .await;
    assert!(ok);
    assert_eq!(res.unwrap()["remote_room_id"].as_str().unwrap(), victim_room);
}

#[tokio::test]
async fn forged_peer_reply_cannot_inject_into_or_link_unowned_rooms() {
    let node = start_node("peer-reply").await;
    let (_v_id, tok_victim) = mint_token(&node, "victim", Some("node-victim")).await;
    let (_a_id, tok_attacker) = mint_token(&node, "attacker", Some("node-attacker")).await;

    let victim_room = dispatch_ok(&node, &tok_victim, "node-victim", "victim-origin", "secret").await;
    let private_room = node
        .state
        .store
        .ensure_room(None, Some("private local"))
        .unwrap()
        .id;
    let victim_msgs_before = node.state.store.list_room_messages(&victim_room, 50).unwrap().len();

    let push = |token: String, room: String, content: &'static str| {
        let http = node.http.clone();
        let url = format!("{}/api/v1/federation/push", node.base_url);
        async move {
            http.post(url)
                .bearer_auth(token)
                .json(&serde_json::to_value(FederationPushEvent::PeerReply {
                    origin_room_id: room,
                    remote_room_id: "victim-origin".into(),
                    remote_peer_id: "remote-agent".into(),
                    content: content.into(),
                    from_session: None,
                    reply_to: None,
                    attachments: vec![],
                    message: None,
                })
                .unwrap())
                .send()
                .await
                .unwrap()
        }
    };

    for room in [&private_room, &victim_room] {
        let _ = push(tok_attacker.clone(), room.clone(), "forged").await;
    }

    // Nothing was inserted anywhere and no link was attached for the attacker.
    assert!(node.state.store.list_room_messages(&private_room, 50).unwrap().is_empty());
    assert!(node.state.store.find_room_links_by_local(&private_room).unwrap().is_empty());
    let victim_msgs = node.state.store.list_room_messages(&victim_room, 50).unwrap();
    assert_eq!(victim_msgs.len(), victim_msgs_before);
    assert!(!victim_msgs.iter().any(|m| m.content == "forged"));
    let victim_links = node.state.store.find_room_links_by_local(&victim_room).unwrap();
    assert!(victim_links
        .iter()
        .all(|l| l.verified_node_id.as_deref() == Some("node-victim")));

    // Attacker polling stays closed for both rooms.
    assert_denied(poll(&node, &tok_attacker, &private_room, "").await).await;
    assert_denied(poll(&node, &tok_attacker, &victim_room, "").await).await;

    // The legitimate owner can still push a PeerReply into its own linked room.
    let ok = push(tok_victim.clone(), victim_room.clone(), "legit-reply").await;
    assert_eq!(ok.status().as_u16(), 200);
    assert!(node
        .state
        .store
        .list_room_messages(&victim_room, 50)
        .unwrap()
        .iter()
        .any(|m| m.content == "legit-reply"));
}

#[tokio::test]
async fn goal_dispatch_checks_room_ownership() {
    let dir = tempfile::tempdir().unwrap();
    let ws = dir.path().join("ws");
    std::fs::create_dir_all(&ws).unwrap();
    let store = FlockStore::open(dir.path()).unwrap();
    let state = HubState::new(store);
    state
        .store
        .upsert_peer(&custom_peer("goal-peer", DispatchPreference::AppFirst, true))
        .unwrap();
    state
        .federation
        .update_config(flock_core::UpdateFederationConfigRequest {
            enabled: Some(true),
            ..Default::default()
        })
        .await
        .unwrap();

    let req = |task_id: &str| FederationGoalDispatchRequest {
        origin_node_id: "node-x".into(),
        origin_goal_id: "goal-1".into(),
        origin_room_id: "goal-origin-room".into(),
        origin_callback_url: None,
        origin_callback_token: None,
        task_id: task_id.into(),
        task_key: "t".into(),
        task_title: "Goal".into(),
        target_peer_id: "goal-peer".into(),
        workspace_path: ws.to_string_lossy().to_string(),
        prompt_text: "do it".into(),
        lease_timeout_secs: 300,
        model: None,
        verify_cmd: None,
        projection: None,
    };
    let ctx_a = FederationCallerContext {
        token_id: Some("tok-a"),
        verified_node_id: Some("node-a"),
        scopes: None,
    };
    let ctx_b = FederationCallerContext {
        token_id: Some("tok-b"),
        verified_node_id: Some("node-b"),
        scopes: None,
    };
    // Also verify unbound token without allow_unbound_node_identity is rejected on goal_dispatch.
    let unbound_err = flock_hub::federation::handle_federation_rpc(
        &state,
        true,
        FederationCallerContext {
            token_id: Some("tok-unbound"),
            verified_node_id: None,
            scopes: None,
        },
        "goal_dispatch",
        serde_json::to_value(req("gtask-unbound")).unwrap(),
    )
    .await
    .unwrap_err();
    assert!(matches!(unbound_err, flock_core::FlockError::PermissionDenied(_)));
    async fn call(
        state: &Arc<HubState>,
        ctx: FederationCallerContext<'_>,
        body: Value,
    ) -> String {
        flock_hub::federation::handle_federation_rpc(state, true, ctx, "goal_dispatch", body)
            .await
            .unwrap()["remote_room_id"]
            .as_str()
            .unwrap()
            .to_string()
    }
    let body = |task: &str| serde_json::to_value(req(task)).unwrap();
    let room_a = call(&state, ctx_a, body("gtask-a1")).await;
    let room_b = call(&state, ctx_b, body("gtask-b1")).await;
    assert_ne!(room_a, room_b, "goal dispatch must not reuse another caller's room");
    assert_eq!(call(&state, ctx_a, body("gtask-a2")).await, room_a, "owner reuses its own room");

    let link_a = state.store.find_room_links_by_local(&room_a).unwrap();
    assert!(link_a
        .iter()
        .all(|l| l.verified_node_id.as_deref() == Some("node-a")));
    let link_b = state.store.find_room_links_by_local(&room_b).unwrap();
    assert!(link_b
        .iter()
        .all(|l| l.verified_node_id.as_deref() == Some("node-b")));
}

// ---------------------------------------------------------------------------------------------
// Stage 1.1: federation token scopes enforcement
// ---------------------------------------------------------------------------------------------

async fn mint_token_with_scopes(
    node: &Node,
    label: &str,
    scopes: Option<&[&str]>,
) -> Value {
    let mut body = json!({ "label": label });
    if let Some(scopes) = scopes {
        body["scopes"] = json!(scopes);
    }
    node.http
        .post(format!("{}/api/v1/federation/tokens", node.base_url))
        .bearer_auth(&node.admin_token)
        .json(&body)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap()
}

async fn assert_lacks_scope(resp: reqwest::Response, scope: &str) {
    assert_eq!(resp.status().as_u16(), 403);
    let body: Value = resp.json().await.unwrap();
    let err = body["error"].as_str().unwrap_or_default();
    assert!(
        err.contains("lacks required scope") && err.contains(scope),
        "expected scope denial for '{scope}', got: {body}"
    );
}

async fn start_node_with_empty_scope_token(name: &str) -> Node {
    use flock_sessiongraph::{SessionGraphConfig, SessionGraphEngine};

    let dir = tempfile::tempdir().unwrap();
    let store = FlockStore::open(dir.path()).unwrap();
    let admin_token = format!("admin-token-{name}");
    let asset_paths = flock_assets::AssetPaths::for_sandbox(
        dir.path().join("home"),
        dir.path().join("flock"),
        dir.path().join("dsh"),
        dir.path().join("gemini"),
        dir.path().join("repo"),
    );
    let cfg = FederationConfig {
        display_name: "Polling".to_string(),
        enabled: true,
        listen_mode: FederationListenMode::LoopbackOnly,
        discoverable: false,
        allow_lan_pairing: false,
        inbound_tokens: vec![FederationInboundToken {
            id: "ftok-empty".to_string(),
            label: "empty-scopes".to_string(),
            token: "flk_fed_empty_scopes_marker_token".to_string(),
            created_at: now_unix_ms(),
            remote_node_id: None,
            scopes: Vec::new(),
            allowed_workspaces: None,
            allowed_sources: None,
        }],
        ..Default::default()
    };
    flock_core::save_federation_config(&dir.path().join("flock").join("federation.json"), &cfg)
        .unwrap();
    let agy_adapter = flock_hub::state::isolated_antigravity(&asset_paths);
    let peer_token = format!("peer-token-{name}");
    let state = HubState::with_all_options_and_tokens(
        store,
        Some(peer_token.clone()),
        Some(admin_token.clone()),
        0,
        Arc::new(SessionGraphEngine::new(SessionGraphConfig::isolated(
            dir.path().join("sessiongraph.db"),
        ))),
        dir.path().join("sg-cfg.json"),
        Arc::new(flock_hub::state::LiveHarnessManager),
        asset_paths,
        agy_adapter,
    );
    state
        .store
        .upsert_peer(&custom_peer("fed-target", DispatchPreference::AppFirst, true))
        .unwrap();

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let st = Arc::clone(&state);
    tokio::spawn(async move {
        let _ = serve(listener, st).await;
    });
    Node {
        addr,
        base_url: format!("http://127.0.0.1:{}", addr.port()),
        state,
        peer_token,
        admin_token,
        http: reqwest::Client::new(),
        _dir: dir,
    }
}

#[tokio::test]
async fn token_creation_defaults_and_validates_scopes() {
    let node = start_node("scopes-create").await;

    // Omitting `scopes` (and `preset`) defaults to minimal CloudPull scopes.
    let minimal: Vec<&str> = CLOUD_PEER_MINIMAL_SCOPES.to_vec();
    let default = mint_token_with_scopes(&node, "default", None).await;
    assert_eq!(default["summary"]["scopes"], json!(minimal));

    let full_preset: Value = node
        .http
        .post(format!("{}/api/v1/federation/tokens", node.base_url))
        .bearer_auth(&node.admin_token)
        .json(&json!({ "label": "full", "preset": "full" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(full_preset["summary"]["scopes"], json!(["federation"]));

    let cloud_preset: Value = node
        .http
        .post(format!("{}/api/v1/federation/tokens", node.base_url))
        .bearer_auth(&node.admin_token)
        .json(&json!({ "label": "muse-preset", "preset": "cloud-peer" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(cloud_preset["summary"]["scopes"], json!(minimal));

    let cloud_escalate = node
        .http
        .post(format!("{}/api/v1/federation/tokens", node.base_url))
        .bearer_auth(&node.admin_token)
        .json(&json!({
            "label": "muse-escalate",
            "preset": "cloud-peer",
            "scopes": ["federation"]
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(cloud_escalate.status().as_u16(), 400);

    let trimmed = mint_token_with_scopes(&node, "muse", Some(&minimal)).await;
    assert_eq!(trimmed["summary"]["scopes"], json!(minimal));

    // Explicit empty list and unknown scopes are rejected with InvalidRequest (400).
    let empty = node
        .http
        .post(format!("{}/api/v1/federation/tokens", node.base_url))
        .bearer_auth(&node.admin_token)
        .json(&json!({ "label": "empty", "scopes": [] }))
        .send()
        .await
        .unwrap();
    assert_eq!(empty.status().as_u16(), 400);
    let empty_body: Value = empty.json().await.unwrap();
    assert!(empty_body["error"].as_str().unwrap().contains("cannot be empty"));

    let unknown = node
        .http
        .post(format!("{}/api/v1/federation/tokens", node.base_url))
        .bearer_auth(&node.admin_token)
        .json(&json!({ "label": "bad", "scopes": ["federation:nope"] }))
        .send()
        .await
        .unwrap();
    assert_eq!(unknown.status().as_u16(), 400);
    let unknown_body: Value = unknown.json().await.unwrap();
    assert!(unknown_body["error"].as_str().unwrap().contains("unknown federation scope"));
}

#[tokio::test]
async fn default_and_minimal_scopes_enforced_per_endpoint() {
    let node = start_node("scopes-enforce").await;
    let (_id, full_token) = mint_token(&node, "full", Some("node-full")).await;
    // Omitting `scopes` produces minimal CloudPull scopes by default.
    let minimal_resp: Value = node
        .http
        .post(format!("{}/api/v1/federation/tokens", node.base_url))
        .bearer_auth(&node.admin_token)
        .json(&json!({ "label": "muse", "remote_node_id": "node-muse" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let minimal_token = minimal_resp["token"].as_str().unwrap().to_string();

    // Default ["federation"] (legacy omission) reaches every federation endpoint.
    for path in [
        "/api/v1/federation/info",
        "/api/v1/federation/peers",
    ] {
        let resp = node
            .http
            .get(format!("{}{path}", node.base_url))
            .bearer_auth(&full_token)
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status().as_u16(), 200, "default token GET {path}");
    }
    let room = dispatch_ok(&node, &full_token, "node-full", "origin-full", "hello").await;
    let sessions = node
        .http
        .post(format!("{}/api/v1/federation/sessions", node.base_url))
        .bearer_auth(&full_token)
        .json(&json!({ "peer_id": "fed-target" }))
        .send()
        .await
        .unwrap();
    assert_eq!(sessions.status().as_u16(), 200);
    let sg = node
        .http
        .post(format!("{}/api/v1/federation/sessiongraph/query", node.base_url))
        .bearer_auth(&full_token)
        .json(&json!({ "operation": "status" }))
        .send()
        .await
        .unwrap();
    assert_ne!(sg.status().as_u16(), 403, "default token sessiongraph");
    let work_record = node
        .http
        .get(format!(
            "{}/api/v1/federation/work-record?room_id={room}&message_id=missing",
            node.base_url
        ))
        .bearer_auth(&full_token)
        .send()
        .await
        .unwrap();
    assert_ne!(work_record.status().as_u16(), 403);
    let push = node
        .http
        .post(format!("{}/api/v1/federation/push", node.base_url))
        .bearer_auth(&full_token)
        .json(&json!({
            "kind": "peer_reply",
            "origin_room_id": "no-such-room",
            "remote_room_id": "r",
            "remote_peer_id": "p",
            "content": "hi"
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(push.status().as_u16(), 200, "default token push");
    let goal_cancel = node
        .http
        .post(format!("{}/api/v1/federation/goals/cancel", node.base_url))
        .bearer_auth(&full_token)
        .json(&json!({ "task_id": "none", "target_peer_id": "fed-target" }))
        .send()
        .await
        .unwrap();
    assert_ne!(goal_cancel.status().as_u16(), 403);
    let (ws_ok, _, ws_err) = ws_rpc(&node, &full_token, "node-full", "get_peers", json!({})).await;
    assert!(ws_ok, "default token websocket RPC should work: {ws_err:?}");

    // Minimal muse scopes: info/peers/dispatch/rooms:read allowed.
    for path in [
        "/api/v1/federation/info",
        "/api/v1/federation/peers",
    ] {
        let resp = node
            .http
            .get(format!("{}{path}", node.base_url))
            .bearer_auth(&minimal_token)
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status().as_u16(), 200, "minimal token GET {path}");
    }
    let muse_room = dispatch_ok(&node, &minimal_token, "node-muse", "origin-muse", "hi").await;
    let poll_resp = poll(&node, &minimal_token, &muse_room, "").await;
    assert_eq!(poll_resp.status().as_u16(), 200, "minimal token rooms:read");

    // Minimal muse scopes: goals/sessiongraph/push/ws denied with 403.
    let goal = node
        .http
        .post(format!("{}/api/v1/federation/goals/cancel", node.base_url))
        .bearer_auth(&minimal_token)
        .json(&json!({ "task_id": "none", "target_peer_id": "fed-target" }))
        .send()
        .await
        .unwrap();
    assert_lacks_scope(goal, "federation:goals").await;

    let sg = node
        .http
        .post(format!("{}/api/v1/federation/sessiongraph/query", node.base_url))
        .bearer_auth(&minimal_token)
        .json(&json!({ "operation": "status" }))
        .send()
        .await
        .unwrap();
    assert_lacks_scope(sg, "federation:sessiongraph").await;

    let push = node
        .http
        .post(format!("{}/api/v1/federation/push", node.base_url))
        .bearer_auth(&minimal_token)
        .json(&json!({
            "kind": "peer_reply",
            "origin_room_id": "no-such-room",
            "remote_room_id": "r",
            "remote_peer_id": "p",
            "content": "hi"
        }))
        .send()
        .await
        .unwrap();
    assert_lacks_scope(push, "federation:push").await;

    let url = format!("ws://127.0.0.1:{}/ws/federation", node.addr.port());
    let mut ws_req = url.into_client_request().unwrap();
    ws_req
        .headers_mut()
        .insert("Authorization", format!("Bearer {minimal_token}").parse().unwrap());
    let ws_err = match connect_async(ws_req).await {
        Ok(_) => panic!("minimal token must not open /ws/federation"),
        Err(err) => err,
    };
    match ws_err {
        tokio_tungstenite::tungstenite::Error::Http(resp) => {
            assert_eq!(resp.status().as_u16(), 403);
            let body = resp.body().as_deref().unwrap_or_default();
            let text = String::from_utf8_lossy(body);
            assert!(
                text.contains("lacks required scope") && text.contains("federation:ws"),
                "unexpected ws denial: {text}"
            );
        }
        other => panic!("expected HTTP 403 handshake rejection, got: {other:?}"),
    }
}

#[tokio::test]
async fn restricted_ws_token_is_enforced_per_rpc_method() {
    let node = start_node("scopes-ws-method").await;
    let resp: Value = node
        .http
        .post(format!("{}/api/v1/federation/tokens", node.base_url))
        .bearer_auth(&node.admin_token)
        .json(&json!({
            "label": "ws-info-only",
            "remote_node_id": "node-ws",
            "scopes": ["federation:ws", "federation:info"],
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let token = resp["token"].as_str().unwrap().to_string();

    let (ok, result, err) = ws_rpc(&node, &token, "node-ws", "info", json!({})).await;
    assert!(ok, "info RPC should be allowed: {err:?}");
    assert!(result.is_some());

    let (ok, _, err) = ws_rpc(
        &node,
        &token,
        "node-ws",
        "get_peers",
        json!({}),
    )
    .await;
    assert!(!ok, "get_peers should be denied for info-only token");
    assert!(
        err.as_deref()
            .is_some_and(|e| e.contains("lacks required scope") && e.contains("federation:peers")),
        "unexpected error: {err:?}"
    );
}

#[tokio::test]
async fn empty_scope_token_is_denied_everywhere() {
    let node = start_node_with_empty_scope_token("scopes-empty").await;
    let token = "flk_fed_empty_scopes_marker_token";

    for path in [
        "/api/v1/federation/info",
        "/api/v1/federation/peers",
    ] {
        let resp = node
            .http
            .get(format!("{}{path}", node.base_url))
            .bearer_auth(token)
            .send()
            .await
            .unwrap();
        let scope = if path.ends_with("info") {
            "federation:info"
        } else {
            "federation:peers"
        };
        assert_lacks_scope(resp, scope).await;
    }

    let dispatch_resp = dispatch(&node, token, "node-empty", "origin-empty", None, "hi").await;
    assert_lacks_scope(dispatch_resp, "federation:dispatch").await;
}

// ---------------------------------------------------------------------------------------------
// Task 3: active room waiters + Step 5 fallback
// ---------------------------------------------------------------------------------------------

fn waiter_state(pref: DispatchPreference) -> (Arc<HubState>, tempfile::TempDir) {
    let dir = tempfile::tempdir().unwrap();
    let store = FlockStore::open(dir.path()).unwrap();
    let state = HubState::new(store);
    state
        .store
        .upsert_peer(&custom_peer("tui-peer", pref, true))
        .unwrap();
    (state, dir)
}

fn send_req(room_id: &str, peer: &str, strategy: SessionStrategy) -> SendMessageRequest {
    SendMessageRequest {
        from_peer: Some("human".into()),
        from_session: None,
        room_id: Some(room_id.to_string()),
        room_title: None,
        targets: vec![TargetRoute {
            peer_id: peer.to_string(),
            session_strategy: strategy,
            model: None,
        }],
        content: "ping".into(),
        reply_to: None,
        attachments: None,
    }
}

fn spawn_waiter(
    state: &Arc<HubState>,
    room: &str,
    peer: &str,
    session: Option<&str>,
) -> tokio::task::JoinHandle<flock_hub::inbox::HubWaitResult> {
    let st = Arc::clone(state);
    let (room, peer, session) = (room.to_string(), peer.to_string(), session.map(str::to_string));
    tokio::spawn(async move {
        st.hub_inbox()
            .wait_room_messages(&st.store, &room, Some(&peer), session.as_deref(), None, 20)
            .await
            .unwrap()
    })
}

async fn wait_for_waiter(state: &Arc<HubState>, room: &str, peer: &str) {
    for _ in 0..200 {
        if state.hub_inbox().has_room_peer_waiter(room, peer, None) {
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("waiter never registered");
}

#[tokio::test]
async fn room_peer_waiter_registry_is_session_aware_and_cancel_safe() {
    let (state, _dir) = waiter_state(DispatchPreference::CliOnly);
    let room = state.store.ensure_room(None, Some("r")).unwrap();
    let inbox = state.hub_inbox();
    assert!(!inbox.has_room_peer_waiter(&room.id, "tui-peer", None));

    let h = spawn_waiter(&state, &room.id, "tui-peer", Some("s1"));
    wait_for_waiter(&state, &room.id, "tui-peer").await;
    assert!(inbox.has_room_peer_waiter(&room.id, "tui-peer", None));
    assert!(inbox.has_room_peer_waiter(&room.id, "tui-peer", Some("s1")));
    assert!(!inbox.has_room_peer_waiter(&room.id, "tui-peer", Some("s2")));
    assert!(!inbox.has_room_peer_waiter(&room.id, "other-peer", None));
    assert!(!inbox.has_room_peer_waiter("other-room", "tui-peer", None));

    // A whitespace-only session is an anonymous observer, never a bound s2 waiter.
    let h2 = spawn_waiter(&state, &room.id, "tui-peer", Some("   "));
    h.abort();
    let _ = h.await;
    wait_for_waiter(&state, &room.id, "tui-peer").await;
    assert!(!inbox.has_room_peer_waiter(&room.id, "tui-peer", Some("s2")));

    // Dropping (cancelling) the futures releases the registrations.
    h2.abort();
    for _ in 0..200 {
        if !inbox.has_room_peer_waiter(&room.id, "tui-peer", None) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(!inbox.has_room_peer_waiter(&room.id, "tui-peer", None));
}

#[tokio::test]
async fn active_room_waiter_absorbs_auto_and_matching_existing_on_cli_only_peer() {
    for kind in [HarnessKind::Remote, HarnessKind::ChatGpt] {
        let (state, _dir) = waiter_state(DispatchPreference::CliOnly);
        let mut peer = state.store.get_peer("tui-peer").unwrap().unwrap();
        peer.harness_kind = kind;
        state.store.upsert_peer(&peer).unwrap();
        let room = state.store.ensure_room(None, Some("r")).unwrap();
        let inbox = state.hub_inbox();
        for strategy in [
            SessionStrategy::Auto,
            SessionStrategy::Existing {
                session_id: "sess-1".into(),
                fallback_to_new: false,
            },
        ] {
            let mut waiter = Box::pin(inbox.wait_room_messages(
                &state.store,
                &room.id,
                Some(&peer.id),
                Some("sess-1"),
                None,
                20,
            ));
            assert!(futures_util::poll!(&mut waiter).is_pending());
            let resp = flock_hub::queue::validate_and_enqueue(
                &state,
                send_req(&room.id, &peer.id, strategy),
            )
            .await
            .unwrap();
            // Registration defers CLI dispatch. Only consumption acknowledges the delivery.
            let d = &resp.deliveries[0];
            assert_eq!(d.status, DeliveryStatus::Queued);
            flock_hub::queue::run_queue_tick(&state).await.unwrap();
            assert_eq!(state.store.get_delivery(&d.id).unwrap().as_ref(), Some(d));
            let res = tokio::time::timeout(Duration::from_secs(5), waiter)
                .await
                .expect("waiter must be woken immediately")
                .unwrap();
            assert_eq!(res.messages.len(), 1);
            assert_eq!(res.messages[0].id, resp.message_id);
            flock_hub::inbox::ack_consumed_room_deliveries(
                &state,
                &peer.id,
                Some("sess-1"),
                &room.id,
                &[res.messages[0].id.clone()],
            )
            .await;
            let delivered = state.store.get_delivery(&d.id).unwrap().unwrap();
            assert_eq!(delivered.status, DeliveryStatus::Delivered);
            assert_eq!(delivered.target_session.as_deref(), Some("sess-1"));
            assert!(state.store.list_pending_deliveries().unwrap().is_empty());
        }
        let pull = inbox.wait_peer_inbox(&peer.id, 1).await;
        assert!(pull.timed_out && pull.messages.is_empty());
    }
}

#[tokio::test]
async fn room_waiter_cannot_read_or_ack_unbound_auto_with_missing_or_busy_session() {
    let (state, _dir) = waiter_state(DispatchPreference::CliOnly);
    let mut peer = state.store.get_peer("tui-peer").unwrap().unwrap();
    peer.harness_kind = HarnessKind::ChatGpt;
    state.store.upsert_peer(&peer).unwrap();
    let room = state.store.ensure_room(None, Some("current")).unwrap();
    let other = state.store.ensure_room(None, Some("other")).unwrap();
    flock_hub::queue::validate_and_enqueue(
        &state,
        send_req(
            &other.id,
            &peer.id,
            SessionStrategy::Existing {
                session_id: "persisted".into(),
                fallback_to_new: false,
            },
        ),
    )
    .await
    .unwrap();
    state.record_active_room_peer_session(&other.id, &peer.id, "streaming");

    let inbox = state.hub_inbox();
    for session in [None, Some("__new__"), Some("persisted"), Some("streaming")] {
        let mut waiter = Box::pin(inbox.wait_room_messages(
            &state.store,
            &room.id,
            Some(&peer.id),
            session,
            None,
            20,
        ));
        assert!(futures_util::poll!(&mut waiter).is_pending());
        let sent = flock_hub::queue::validate_and_enqueue(
            &state,
            send_req(&room.id, &peer.id, SessionStrategy::Auto),
        )
        .await
        .unwrap();
        let d = &sent.deliveries[0];
        assert_eq!(d.target_session, None);
        assert!(futures_util::poll!(&mut waiter).is_pending(), "{session:?}");
        flock_hub::inbox::ack_consumed_room_deliveries(
            &state,
            &peer.id,
            session,
            &room.id,
            &[sent.message_id],
        )
        .await;
        assert_eq!(state.store.get_delivery(&d.id).unwrap().as_ref(), Some(d));
    }
}

#[tokio::test]
async fn non_matching_existing_and_new_still_enqueue_for_waiting_peer() {
    let (state, _dir) = waiter_state(DispatchPreference::CliOnly);
    let room = state.store.ensure_room(None, Some("r")).unwrap();
    let waiter = spawn_waiter(&state, &room.id, "tui-peer", Some("sess-1"));
    wait_for_waiter(&state, &room.id, "tui-peer").await;

    let other = flock_hub::queue::validate_and_enqueue(
        &state,
        send_req(
            &room.id,
            "tui-peer",
            SessionStrategy::Existing {
                session_id: "sess-other".into(),
            
                fallback_to_new: false,
            },
        ),
    )
    .await
    .unwrap();
    assert_eq!(other.deliveries[0].status, DeliveryStatus::Queued);

    let new = flock_hub::queue::validate_and_enqueue(
        &state,
        send_req(
            &room.id,
            "tui-peer",
            SessionStrategy::New {
                title: None,
                cwd: None,
            },
        ),
    )
    .await
    .unwrap();
    assert_eq!(new.deliveries[0].status, DeliveryStatus::Queued);
    waiter.abort();
}

#[tokio::test]
async fn step5_fallback_does_not_hijack_unrelated_idle_session() {
    let (state, _dir) = waiter_state(DispatchPreference::AppFirst);
    let mk_session = |peer: &str, sid: &str, ws: &str| SessionRef {
        peer_id: peer.to_string(),
        session_id: sid.to_string(),
        title: None,
        workspace_path: Some(ws.to_string()),
        run_state: RunState::Idle,
        updated_at: now_unix_ms(),
        summary: None,
    
        stalled: false,
        busy_since: None,
    };
    state
        .store
        .upsert_session(&mk_session("tui-peer", "s-unrelated", "/work/other"))
        .unwrap();
    let room = state.store.ensure_room(None, Some("r")).unwrap();

    // Unknown caller workspace + allow_new_session=true -> start fresh, no hijack.
    let resp = flock_hub::queue::validate_and_enqueue(
        &state,
        send_req(&room.id, "tui-peer", SessionStrategy::Auto),
    )
    .await
    .unwrap();
    assert_eq!(resp.deliveries[0].target_session, None);

    // Disabling new sessions is not permission to use an unrelated one.
    state
        .store
        .upsert_peer(&custom_peer("tui-peer", DispatchPreference::AppFirst, false))
        .unwrap();
    let resp = flock_hub::queue::validate_and_enqueue(
        &state,
        send_req(&room.id, "tui-peer", SessionStrategy::Auto),
    )
    .await
    .unwrap();
    assert_eq!(resp.deliveries[0].target_session, None);
    assert_eq!(resp.deliveries[0].delivered_at, None);
    state
        .store
        .set_room_workspace(&room.id, Some("/work/review"), None)
        .unwrap();
    let scoped = flock_hub::queue::validate_and_enqueue(
        &state,
        send_req(&room.id, "tui-peer", SessionStrategy::Auto),
    )
    .await
    .unwrap();
    assert_eq!(scoped.deliveries[0].target_session, None);
    assert_eq!(scoped.deliveries[0].delivered_at, None);

    // Workspace-matching Idle session is preferred even when new sessions are allowed.
    state
        .store
        .upsert_peer(&custom_peer("tui-peer", DispatchPreference::AppFirst, true))
        .unwrap();
    state
        .store
        .upsert_peer(&custom_peer("caller-peer", DispatchPreference::AppFirst, true))
        .unwrap();
    state
        .store
        .upsert_session(&mk_session("tui-peer", "s-match", "/work/a"))
        .unwrap();
    state
        .store
        .upsert_session(&mk_session("caller-peer", "caller-sess", "/work/a/"))
        .unwrap();
    // Fresh room: earlier deliveries would otherwise create room-affinity.
    let room2 = state.store.ensure_room(None, Some("r2")).unwrap();
    state.store
        .set_room_members(&room2.id, &["caller-peer".into(), "tui-peer".into()])
        .unwrap();
    let mut req = send_req(&room2.id, "tui-peer", SessionStrategy::Auto);
    req.from_peer = Some("caller-peer".into());
    req.from_session = Some("caller-sess".into());
    let resp = flock_hub::queue::validate_and_enqueue(&state, req)
        .await
        .unwrap();
    assert_eq!(
        resp.deliveries[0].target_session.as_deref(),
        Some("s-match")
    );
}

#[tokio::test]
#[cfg(feature = "bundled-adapters")]
async fn antigravity_stop_fallback_wakes_muse_poller_and_dedupes_flock_send() {
    use flock_core::WsUiEvent;
    use flock_hub::queue::{
        ChannelSendRequest, validate_and_enqueue, validate_and_enqueue_channel,
    };
    let node = start_node("agy-stop-fallback").await;
    let (_tok_id, token) = mint_token(&node, "muse", Some("node-a")).await;
    let disp = node
        .http
        .post(format!("{}/api/v1/federation/dispatch", node.base_url))
        .bearer_auth(&token)
        .json(&dispatch_body("muse-ext-room", "fed-target", None, "hello"))
        .send()
        .await
        .unwrap();
    assert_eq!(disp.status().as_u16(), 200);
    let disp_json: Value = disp.json().await.unwrap();
    let room_id = disp_json["remote_room_id"].as_str().unwrap().to_string();
    let in_msg_id = disp_json["message_id"].as_str().unwrap().to_string();

    let transcript = node._dir.path().join("agy-transcript.jsonl");
    std::fs::write(&transcript, "").unwrap();
    let dispatch_started = now_unix_ms().saturating_sub(5);

    // Case A: Agent ends GUI turn WITHOUT calling flock_send -> Stop hook posts fallback & wakes poller.
    let poll_http = node.http.clone();
    let poll_url = format!(
        "{}/api/v1/federation/rooms/{room_id}/messages?after_message_id={in_msg_id}&wait_ms=4000",
        node.base_url
    );
    let poll_tok = token.clone();
    let poll_task = tokio::spawn(async move {
        let start = Instant::now();
        let resp = poll_http
            .get(poll_url)
            .bearer_auth(&poll_tok)
            .send()
            .await
            .unwrap();
        let status = resp.status().as_u16();
        let body: Value = resp.json().await.unwrap();
        (status, body, start.elapsed())
    });
    tokio::time::sleep(Duration::from_millis(80)).await;

    let agy = node.state.antigravity_adapter();
    agy.tailer()
        .start_tail_with_reply_tracking(
            None,
            "antigravity".to_string(),
            "conv-agy-a".to_string(),
            room_id.clone(),
            in_msg_id.clone(),
            "remote:muse:muse".to_string(),
            0,
            dispatch_started,
            transcript.clone(),
            true,
        )
        .await;
    std::fs::write(
        &transcript,
        "{\"step_index\":1,\"source\":\"MODEL\",\"type\":\"PLANNER_RESPONSE\",\"thinking\":\"t\",\"content\":\"Fallback reply OK\"}\n",
    )
    .unwrap();
    agy.handle_hook(
        "Stop",
        &flock_adapter_antigravity::AntigravityHookPayload {
            conversation_id: Some("conv-agy-a".to_string()),
            fully_idle: Some(true),
            continuation_active: Some(false),
            transcript_path: Some(transcript.to_string_lossy().to_string()),
            ..Default::default()
        },
        None,
    )
    .await
    .unwrap();

    let (status, body, elapsed) = poll_task.await.unwrap();
    assert_eq!(status, 200);
    assert!(elapsed < Duration::from_secs(2), "elapsed={elapsed:?}");
    let msgs = body["messages"].as_array().unwrap();
    assert_eq!(msgs.len(), 1);
    assert_eq!(msgs[0]["from_peer"], "antigravity");
    assert_eq!(msgs[0]["content"], "Fallback reply OK");

    // Case C: an actual receipt, an explicit final and duplicate GUI Stops
    // for the same session, attempt, parent, destination and content.
    // Pin a room reader so no external AI process needs to run.
    let store = &node.state.store;
    let sid = "conv-agy-c";
    let room_c = store.ensure_room(None, Some("confirmed")).unwrap();
    store
        .add_room_members(&room_c.id, &["antigravity".into()])
        .unwrap();
    let inbox = node.state.hub_inbox();
    let mut wait = Box::pin(inbox.wait_room_messages(
        store,
        &room_c.id,
        Some("antigravity"),
        Some(sid),
        None,
        20,
    ));
    assert!(futures_util::poll!(&mut wait).is_pending());
    let sent = validate_and_enqueue(
        &node.state,
        send_req(
            &room_c.id,
            "antigravity",
            SessionStrategy::Existing {
                session_id: sid.into(),
                fallback_to_new: false,
            },
        ),
    )
    .await
    .unwrap();
    let mut claim = tokio::time::timeout(Duration::from_secs(3), wait)
        .await
        .unwrap()
        .unwrap();
    claim.acknowledge(&node.state, "main", Some(sid)).await;
    assert_eq!(claim.formatted(store)[0]["claimed_now"], true);
    let delivery = store.get_delivery(&sent.deliveries[0].id).unwrap().unwrap();
    assert_eq!(delivery.target_session.as_deref(), Some(sid));
    assert_eq!(delivery.status, DeliveryStatus::Delivered);
    let transcript_c = node._dir.path().join("agy-confirmed.jsonl");
    std::fs::write(&transcript_c, "").unwrap();
    agy.tailer()
        .start_tail_with_reply_tracking(
            None,
            "antigravity".into(),
            sid.into(),
            room_c.id.clone(),
            sent.message_id.clone(),
            "human".into(),
            0,
            now_unix_ms(),
            transcript_c.clone(),
            true,
        )
        .await;
    let mut ui = node.state.ui_tx.subscribe();
    let mut reply = send_req(&room_c.id, "human", SessionStrategy::Auto);
    reply.from_peer = Some("antigravity".into());
    reply.from_session = Some(sid.into());
    reply.content = "Confirmed final".into();
    reply.reply_to = Some(sent.message_id.clone());
    let mut explicit = ChannelSendRequest::from(reply);
    explicit.purpose = Some("final".into());
    let answer = validate_and_enqueue_channel(&node.state, explicit)
        .await
        .unwrap()
        .response;
    assert!(agy.tailer().is_tailing(sid).await);
    std::fs::write(
        &transcript_c,
        "{\"step_index\":1,\"source\":\"MODEL\",\"type\":\"PLANNER_RESPONSE\",\"content\":\"Confirmed final\"}\n",
    ).unwrap();
    let stop = flock_adapter_antigravity::AntigravityHookPayload {
        conversation_id: Some(sid.into()),
        fully_idle: Some(true),
        continuation_active: Some(false),
        transcript_path: Some(transcript_c.to_string_lossy().into_owned()),
        ..Default::default()
    };
    for _ in 0..2 {
        agy.handle_hook("Stop", &stop, None).await.unwrap();
    }

    // Case B: the legacy fixture has no delivery and the two bodies differ.
    // Neither a timestamp nor a shared parent proves this was the same final.
    let room_b = node.state.store.ensure_room(None, Some("dedupe")).unwrap();
    let in_b = ChatMessage {
        id: "msg-in-b".to_string(),
        room_id: room_b.id.clone(),
        from_peer: "remote:muse:muse".to_string(),
        from_session: None,
        content: "ping".to_string(),
        reply_to: None,
        hop_count: 0,
        attachments: Vec::new(),
        created_at: now_unix_ms() - 20,
        token_usage: None,
    };
    node.state.store.insert_message(&in_b).unwrap();
    let turn_start_b = now_unix_ms() - 10;
    let transcript_b = node._dir.path().join("agy-transcript-b.jsonl");
    std::fs::write(&transcript_b, "").unwrap();

    agy.tailer()
        .start_tail_with_reply_tracking(
            None,
            "antigravity".to_string(),
            "conv-agy-b".to_string(),
            room_b.id.clone(),
            in_b.id.clone(),
            "remote:muse:muse".to_string(),
            0,
            turn_start_b,
            transcript_b.clone(),
            true,
        )
        .await;

    // Simulate flock_send posting the real reply first.
    node.state
        .store
        .insert_message(&ChatMessage {
            id: "msg-real-reply".to_string(),
            room_id: room_b.id.clone(),
            from_peer: "antigravity".to_string(),
            from_session: Some("conv-agy-b".to_string()),
            content: "Sent via flock_send".to_string(),
            reply_to: Some(in_b.id.clone()),
            hop_count: 1,
            attachments: Vec::new(),
            created_at: now_unix_ms(),
            token_usage: None,
        })
        .unwrap();
    std::fs::write(
        &transcript_b,
        "{\"step_index\":1,\"source\":\"MODEL\",\"type\":\"PLANNER_RESPONSE\",\"content\":\"Same text at Stop\"}\n",
    )
    .unwrap();
    agy.handle_hook(
        "Stop",
        &flock_adapter_antigravity::AntigravityHookPayload {
            conversation_id: Some("conv-agy-b".to_string()),
            fully_idle: Some(true),
            continuation_active: Some(false),
            transcript_path: Some(transcript_b.to_string_lossy().to_string()),
            ..Default::default()
        },
        None,
    )
    .await
    .unwrap();
    // Both callbacks pass through the same serial worker. Publication of
    // B fences C and gives us the exact number of new-message events.
    let mut created = Vec::new();
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            if let WsUiEvent::MessageCreated(row) = ui.recv().await.unwrap() {
                if row.message.room_id == room_c.id {
                    created.push(row.message.id.clone());
                }
                if row.message.room_id == room_b.id && row.message.content == "Same text at Stop" {
                    break;
                }
            }
        }
    })
    .await
    .expect("missing legacy transcript");
    assert_eq!(created, [answer.message_id.clone()]);
    let rows = store.list_room_messages(&room_c.id, 10).unwrap();
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[1].id, answer.message_id);
    assert_eq!(rows[1].content, "Confirmed final");
    assert_eq!(rows[1].reply_to.as_deref(), Some(sent.message_id.as_str()));
    assert_eq!(rows[1].from_session.as_deref(), Some(sid));
    let origin = store
        .room_request(&room_c.id, &rows[1].id)
        .unwrap()
        .unwrap();
    assert_eq!(origin.purpose.as_deref(), Some("final"));
    let receipts = store.list_deliveries_for_message(&rows[1].id).unwrap();
    assert_eq!(receipts.len(), 1);
    assert_eq!(receipts[0].target_peer, "human");
    assert_eq!(receipts[0].status, DeliveryStatus::Delivered);
    assert!(receipts[0].delivered_at.is_some());
    let room_b_msgs = node.state.store.list_room_messages(&room_b.id, 10).unwrap();
    let agy_msgs: Vec<_> = room_b_msgs
        .iter()
        .filter(|m| m.from_peer == "antigravity")
        .collect();
    assert_eq!(agy_msgs.len(), 2);
    assert_eq!(agy_msgs[0].content, "Sent via flock_send");
    assert_eq!(agy_msgs[1].content, "Same text at Stop");
    for msg in agy_msgs {
        assert_eq!(msg.reply_to.as_deref(), Some(in_b.id.as_str()));
        assert_eq!(msg.from_session.as_deref(), Some("conv-agy-b"));
    }
}

#[tokio::test]
async fn work_record_enforces_room_ownership_on_http_and_rpc() {
    let node = start_node("wr-ownership").await;
    let (_tid_a, tok_a) = mint_token(&node, "caller-a", Some("node-a")).await;
    let (_tid_b, tok_b) = mint_token(&node, "caller-b", Some("node-b")).await;

    // 1. Private local room + private session (not linked to any federation caller)
    let private_room = node
        .state
        .store
        .ensure_room(None, Some("Private Room"))
        .unwrap();
    let private_msg = ChatMessage {
        id: "msg-priv-wr".to_string(),
        room_id: private_room.id.clone(),
        from_peer: "antigravity".to_string(),
        from_session: Some("sess-private-only".to_string()),
        content: "secret".to_string(),
        reply_to: None,
        hop_count: 0,
        attachments: Vec::new(),
        created_at: now_unix_ms(),
        token_usage: None,
    };
    node.state.store.insert_message(&private_msg).unwrap();

    // 2. Room owned by caller A via dispatch + message with session_id="sess-owned-a"
    let d_resp = node
        .http
        .post(format!("{}/api/v1/federation/dispatch", node.base_url))
        .bearer_auth(&tok_a)
        .json(&dispatch_body("ext-wr-a", "fed-target", None, "hi"))
        .send()
        .await
        .unwrap();
    assert_eq!(d_resp.status().as_u16(), 200);
    let room_a = d_resp.json::<Value>().await.unwrap()["remote_room_id"]
        .as_str()
        .unwrap()
        .to_string();
    let msg_a = ChatMessage {
        id: "msg-owned-wr-a".to_string(),
        room_id: room_a.clone(),
        from_peer: "fed-target".to_string(),
        from_session: Some("sess-owned-a".to_string()),
        content: "done".to_string(),
        reply_to: None,
        hop_count: 1,
        attachments: Vec::new(),
        created_at: now_unix_ms(),
        token_usage: None,
    };
    node.state.store.insert_message(&msg_a).unwrap();

    // HTTP checks: caller B denied on private room, private session, and caller A's room/session.
    for query in [
        format!("room_id={}&message_id={}", private_room.id, private_msg.id),
        "session_id=sess-private-only".to_string(),
        "session_id=sess-nonexistent".to_string(),
        format!("room_id={room_a}&message_id={}", msg_a.id),
        "session_id=sess-owned-a".to_string(),
        format!("room_id={room_a}&session_id=sess-private-only"),
    ] {
        let resp = node
            .http
            .get(format!("{}/api/v1/federation/work-record?{query}", node.base_url))
            .bearer_auth(&tok_b)
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status().as_u16(), 403, "caller B should get 403 for {query}");
        let body: Value = resp.json().await.unwrap();
        assert_eq!(
            body["error"].as_str(),
            Some(format!("permission denied: {DENIED_MSG}").as_str())
        );
    }

    // Caller A succeeds on its own room+message and session_id (with and without room_id).
    for query in [
        format!("room_id={room_a}&message_id={}", msg_a.id),
        "session_id=sess-owned-a".to_string(),
        format!("room_id={room_a}&session_id=sess-owned-a"),
    ] {
        let resp = node
            .http
            .get(format!("{}/api/v1/federation/work-record?{query}", node.base_url))
            .bearer_auth(&tok_a)
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status().as_u16(), 200, "caller A should get 200 for {query}");
    }

    // WS RPC checks: caller B denied, caller A allowed.
    let ctx_b = FederationCallerContext {
        token_id: None,
        verified_node_id: Some("node-b"),
        scopes: None,
    };
    let err_b = flock_hub::federation::handle_federation_rpc(
        &node.state,
        true,
        ctx_b,
        "get_work_record",
        json!({ "session_id": "sess-owned-a" }),
    )
    .await
    .unwrap_err();
    assert!(matches!(err_b, flock_core::FlockError::PermissionDenied(_)));

    let ctx_a = FederationCallerContext {
        token_id: None,
        verified_node_id: Some("node-a"),
        scopes: None,
    };
    let ok_a = flock_hub::federation::handle_federation_rpc(
        &node.state,
        true,
        ctx_a,
        "get_work_record",
        json!({ "room_id": room_a, "message_id": msg_a.id }),
    )
    .await
    .unwrap();
    assert_eq!(ok_a["session_id"].as_str(), Some("sess-owned-a"));
}

#[tokio::test]
async fn verified_node_id_blocks_hello_and_dispatch_spoofing_and_survives_rotation() {
    let node = start_node("verified-node-binding").await;
    let (tok_muse_1, secret_muse_1) = mint_token(&node, "muse", Some("muse")).await;
    let (_tok_victim, secret_victim) = mint_token(&node, "victim", Some("node-victim")).await;

    // 1. Victim connects WS; Muse connects WS claiming Hello.node_id="node-victim" -> must NOT hijack victim!
    let ws_url = format!(
        "ws://127.0.0.1:{}/ws/federation",
        node.addr.port()
    );
    let mut req_v = ws_url.clone().into_client_request().unwrap();
    req_v.headers_mut().insert(
        "Authorization",
        format!("Bearer {secret_victim}").parse().unwrap(),
    );
    let (mut ws_v, _) = connect_async(req_v).await.unwrap();

    let mut req_m = ws_url.into_client_request().unwrap();
    req_m.headers_mut().insert(
        "Authorization",
        format!("Bearer {secret_muse_1}").parse().unwrap(),
    );
    let (mut ws_m, _) = connect_async(req_m).await.unwrap();

    let hello_spoof = serde_json::to_string(&FederationFrame::Hello {
        node_id: "node-victim".to_string(),
        display_name: "Spoofer".to_string(),
        os: "linux".to_string(),
        version: "0.3.1".to_string(),
        callback_url: None,
        local_peers: Vec::new(),
    })
    .unwrap();
    ws_m.send(WsMsg::Text(hello_spoof.into())).await.unwrap();
    tokio::time::sleep(Duration::from_millis(80)).await;

    // Victim's inbound connection is still intact and Muse's connection is keyed under "muse".
    assert!(
        node.state
            .federation
            .get_active_conn_for_node("node-victim", &node.state)
            .await
            .is_some_and(|c| c.verified_node_id.as_deref() == Some("node-victim"))
    );
    assert!(
        node.state
            .federation
            .get_active_conn_for_node("muse", &node.state)
            .await
            .is_some_and(|c| c.verified_node_id.as_deref() == Some("muse"))
    );

    // 2. Spoofed origin_node_id in HTTP dispatch is overridden by server-injected verified_node_id="muse".
    let d_resp = node
        .http
        .post(format!("{}/api/v1/federation/dispatch", node.base_url))
        .bearer_auth(&secret_muse_1)
        .json(&json!({
            "origin_node_id": "node-victim",
            "origin_room_id": "muse-ext-spoof-test",
            "origin_peer_id": "muse",
            "target_peer_id": "fed-target",
            "session_strategy": "auto",
            "content": "hello from muse"
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(d_resp.status().as_u16(), 200);
    let d_json: Value = d_resp.json().await.unwrap();
    let local_room = d_json["remote_room_id"].as_str().unwrap().to_string();

    let links = node.state.store.find_room_links_by_local(&local_room).unwrap();
    assert_eq!(links.len(), 1);
    assert_eq!(links[0].remote_hub_id, "muse");
    assert_eq!(links[0].verified_node_id.as_deref(), Some("muse"));
    let msgs = node.state.store.list_room_messages(&local_room, 10).unwrap();
    assert_eq!(msgs[0].from_peer, "remote:muse:muse");

    // 3. Rotate muse token: mint new token bound to remote_node_id="muse", revoke old token -> room still polls.
    let (_tok_muse_2, secret_muse_2) = mint_token(&node, "muse-v2", Some("muse")).await;
    assert!(node
        .state
        .federation
        .revoke_inbound_token(&tok_muse_1)
        .await
        .unwrap());
    let poll_ok = node
        .http
        .get(format!(
            "{}/api/v1/federation/rooms/{local_room}/messages",
            node.base_url
        ))
        .bearer_auth(&secret_muse_2)
        .send()
        .await
        .unwrap();
    assert_eq!(poll_ok.status().as_u16(), 200);

    let _ = ws_v.close(None).await;
    let _ = ws_m.close(None).await;
}

fn assert_no_query_token_deprecation(headers: &reqwest::header::HeaderMap) {
    assert!(
        headers.get("x-flock-deprecation").is_none(),
        "local routes must not emit X-Flock-Deprecation for ?token="
    );
    if let Some(warning) = headers.get("warning").and_then(|v| v.to_str().ok()) {
        assert!(
            !warning.contains("?token= on federation HTTP is deprecated"),
            "local routes must not emit federation query-token Warning header: {warning}"
        );
    }
}

#[tokio::test]
async fn local_routes_accept_query_token_without_deprecation() {
    let node = start_node("qtok-local").await;

    let mcp = node
        .http
        .post(format!(
            "{}/mcp?peer=fed-target&token={}",
            node.base_url, node.peer_token
        ))
        .header("Content-Type", "application/json")
        .header("Accept", "application/json, text/event-stream")
        .json(&json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": {
                "protocolVersion": "2025-03-26",
                "capabilities": {},
                "clientInfo": { "name": "qtok-test", "version": "0.1.0" }
            }
        }))
        .send()
        .await
        .unwrap();
    assert_ne!(
        mcp.status().as_u16(),
        401,
        "local /mcp must still accept ?token=: {}",
        mcp.status()
    );
    assert_no_query_token_deprecation(mcp.headers());

    let ui_url = format!(
        "ws://127.0.0.1:{}/ws/ui?token={}",
        node.addr.port(),
        node.admin_token
    );
    let (_ws_ui, ui_resp) = connect_async(ui_url).await.expect("/ws/ui ?token=");
    assert!(
        ui_resp.headers().get("x-flock-deprecation").is_none(),
        "/ws/ui must not emit X-Flock-Deprecation for ?token="
    );

    let adapter_url = format!(
        "ws://127.0.0.1:{}/ws/adapter/fed-target?token={}",
        node.addr.port(),
        node.peer_token
    );
    let (_ws_ad, ad_resp) = connect_async(adapter_url)
        .await
        .expect("/ws/adapter ?token=");
    assert!(
        ad_resp.headers().get("x-flock-deprecation").is_none(),
        "/ws/adapter must not emit X-Flock-Deprecation for ?token="
    );
}

#[tokio::test]
async fn federation_http_query_token_grace_emits_deprecation() {
    let node = start_node("qtok-grace").await;
    let (_id, tok) = mint_token(&node, "grace", None).await;

    let resp = node
        .http
        .get(format!(
            "{}/api/v1/federation/info?token={}",
            node.base_url, tok
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(
        resp.status().as_u16(),
        200,
        "grace mode must still accept ?token= on federation HTTP"
    );
    assert_eq!(
        resp.headers()
            .get("x-flock-deprecation")
            .and_then(|v| v.to_str().ok()),
        Some("query-token-on-federation-http")
    );
    let warning = resp
        .headers()
        .get("warning")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    assert!(
        warning.contains("?token= on federation HTTP is deprecated"),
        "expected Warning header, got: {warning:?}"
    );
}

#[tokio::test]
async fn federation_http_query_token_rejected_when_grace_disabled() {
    let node = start_node("qtok-hard").await;
    let (_id, tok) = mint_token(&node, "hard", None).await;

    let patch = node
        .http
        .put(format!("{}/api/v1/federation/config", node.base_url))
        .bearer_auth(&node.admin_token)
        .json(&json!({ "allow_query_token_grace": false }))
        .send()
        .await
        .unwrap();
    assert_eq!(patch.status().as_u16(), 200);
    let view: Value = patch.json().await.unwrap();
    assert_eq!(view["allow_query_token_grace"], false);

    let rejected = node
        .http
        .get(format!(
            "{}/api/v1/federation/info?token={}",
            node.base_url, tok
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(rejected.status().as_u16(), 401);
    let body: Value = rejected.json().await.unwrap();
    let err = body["error"].as_str().unwrap_or("");
    assert!(
        err.contains("query ?token= is disabled on federation HTTP"),
        "unexpected error body: {body}"
    );

    let bearer_ok = node
        .http
        .get(format!("{}/api/v1/federation/info", node.base_url))
        .bearer_auth(&tok)
        .send()
        .await
        .unwrap();
    assert_eq!(
        bearer_ok.status().as_u16(),
        200,
        "Authorization: Bearer must still succeed when query-token grace is off"
    );
    assert!(bearer_ok.headers().get("x-flock-deprecation").is_none());
}

#[tokio::test]
async fn federation_ws_query_token_grace_emits_deprecation_and_rejects_when_disabled() {
    let node = start_node("qtok-ws").await;
    let (_id, tok) = mint_token(&node, "ws-qtok", Some("node-ws-qtok")).await;

    // 1. Grace mode (default): /ws/federation?token=... upgrades with deprecation headers.
    let ws_query_url = format!(
        "ws://127.0.0.1:{}/ws/federation?token={}",
        node.addr.port(),
        tok
    );
    let (ws_stream, resp) = connect_async(&ws_query_url)
        .await
        .expect("grace mode must still accept ?token= on /ws/federation");
    assert_eq!(
        resp.headers()
            .get("x-flock-deprecation")
            .and_then(|v| v.to_str().ok()),
        Some("query-token-on-federation-http")
    );
    let warning = resp
        .headers()
        .get("warning")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    assert!(
        warning.contains("?token= on federation HTTP is deprecated"),
        "expected Warning header on /ws/federation?token=, got: {warning:?}"
    );
    drop(ws_stream);

    // 2. Disable grace: /ws/federation?token=... is rejected with 401.
    let patch = node
        .http
        .put(format!("{}/api/v1/federation/config", node.base_url))
        .bearer_auth(&node.admin_token)
        .json(&json!({ "allow_query_token_grace": false }))
        .send()
        .await
        .unwrap();
    assert_eq!(patch.status().as_u16(), 200);

    let ws_err = connect_async(&ws_query_url)
        .await
        .expect_err("/ws/federation?token= must be rejected when grace is off");
    match ws_err {
        tokio_tungstenite::tungstenite::Error::Http(err_resp) => {
            assert_eq!(err_resp.status().as_u16(), 401);
        }
        other => panic!("expected HTTP 401 rejection on /ws/federation?token=, got: {other:?}"),
    }

    // 3. Authorization: Bearer on /ws/federation still succeeds without deprecation.
    let mut bearer_req = format!("ws://127.0.0.1:{}/ws/federation", node.addr.port())
        .into_client_request()
        .unwrap();
    bearer_req
        .headers_mut()
        .insert("Authorization", format!("Bearer {tok}").parse().unwrap());
    let (ws_ok, ok_resp) = connect_async(bearer_req)
        .await
        .expect("Authorization: Bearer on /ws/federation must succeed");
    assert!(ok_resp.headers().get("x-flock-deprecation").is_none());
    drop(ws_ok);
}

// ---------------------------------------------------------------------------------------------
// Task 6/7: CloudPull room opt-in guard + durable queue isolation
// ---------------------------------------------------------------------------------------------

fn cloud_peer(id: &str, can_be_called: bool) -> PeerProfile {
    PeerProfile {
        id: id.to_string(),
        display_name: id.to_string(),
        aliases: Vec::new(),
        harness_kind: HarnessKind::Cloud,
        capabilities: Vec::new(),
        description: String::new(),
        endpoint: PeerEndpoint::CloudPull {
            node_id: Some("cloud-node".into()),
            token_id: Some("cloud-token".into()),
        },
        permissions: PeerPermissions {
            can_be_called,
            ..PeerPermissions::default()
        },
    }
}
fn cloud_send_req(room_id: Option<&str>, target: &str) -> SendMessageRequest {
    SendMessageRequest {
        from_peer: Some("human".into()),
        from_session: None,
        room_id: room_id.map(str::to_string),
        room_title: Some("cloud room".into()),
        targets: vec![TargetRoute {
            peer_id: target.to_string(),
            session_strategy: SessionStrategy::Auto,
            model: None,
        }],
        content: "cloud ping".into(),
        reply_to: None,
        attachments: None,
    }
}

#[tokio::test]
async fn cloud_pull_can_be_called_false_rejects_send_before_creating_room() {
    let dir = tempfile::tempdir().unwrap();
    let state = HubState::new(FlockStore::open(dir.path()).unwrap());
    state.store.upsert_peer(&cloud_peer("muse", false)).unwrap();

    let err = flock_hub::queue::validate_and_enqueue(
        &state,
        cloud_send_req(Some("room-missing"), "muse"),
    )
    .await
    .unwrap_err();
    assert!(
        matches!(err, flock_core::FlockError::PermissionDenied(_)),
        "unexpected error: {err:?}"
    );
    assert!(state.store.list_rooms().unwrap().is_empty());
    assert!(state.store.list_deliveries(None, 50).unwrap().is_empty());
}

#[tokio::test]
async fn cloud_pull_room_without_opt_in_rejects_send_without_side_effects() {
    let dir = tempfile::tempdir().unwrap();
    let state = HubState::new(FlockStore::open(dir.path()).unwrap());
    state.store.upsert_peer(&cloud_peer("muse", true)).unwrap();

    // New room: reject before ensure_room, so no orphan room is created.
    let err = flock_hub::queue::validate_and_enqueue(&state, cloud_send_req(None, "muse"))
        .await
        .unwrap_err();
    match &err {
        flock_core::FlockError::PermissionDenied(msg) => {
            assert!(msg.contains("has not opted in for cloud peer 'muse'"), "{msg}");
        }
        other => panic!("unexpected error: {other:?}"),
    }
    assert!(state.store.list_rooms().unwrap().is_empty());
    assert!(state.store.list_deliveries(None, 50).unwrap().is_empty());

    // Existing room without opt-in: reject without inserting message or delivery.
    let room = state.store.ensure_room(None, Some("existing")).unwrap();
    let err = flock_hub::queue::validate_and_enqueue(
        &state,
        cloud_send_req(Some(&room.id), "muse"),
    )
    .await
    .unwrap_err();
    assert!(
        matches!(err, flock_core::FlockError::PermissionDenied(_)),
        "unexpected error: {err:?}"
    );
    assert!(state.store.list_room_messages(&room.id, 50).unwrap().is_empty());
    assert!(state.store.list_deliveries(None, 50).unwrap().is_empty());
    assert_eq!(state.store.list_rooms().unwrap().len(), 1);
}

#[tokio::test]
async fn patch_room_cloud_opt_in_enqueues_queued_cloud_delivery() {
    let node = start_node("cloud-optin").await;
    node.state.store.upsert_peer(&cloud_peer("muse", true)).unwrap();
    let room = node.state.store.ensure_room(None, Some("r")).unwrap();

    // Non-CloudPull peers are rejected by the admin PATCH route.
    let bad = node
        .http
        .patch(format!("{}/api/v1/rooms/{}", node.base_url, room.id))
        .bearer_auth(&node.admin_token)
        .json(&json!({ "cloud_opt_in_peers": ["fed-target"] }))
        .send()
        .await
        .unwrap();
    assert_eq!(bad.status().as_u16(), 400);

    let resp = node
        .http
        .patch(format!("{}/api/v1/rooms/{}", node.base_url, room.id))
        .bearer_auth(&node.admin_token)
        .json(&json!({ "cloud_opt_in_peers": [" muse "] }))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status().as_u16(), 200);
    let patched: Value = resp.json().await.unwrap();
    assert_eq!(patched["cloud_opt_in_peers"], json!(["muse"]));

    let sent = flock_hub::queue::validate_and_enqueue(
        &node.state,
        cloud_send_req(Some(&room.id), "muse"),
    )
    .await
    .unwrap();
    assert_eq!(sent.deliveries.len(), 1);
    let d = &sent.deliveries[0];
    assert_eq!(d.status, DeliveryStatus::Queued);
    assert_eq!(d.attempts, 0);
    assert!(d.delivered_at.is_none());
    assert!(d.lease_until.is_none());

    // HubInbox wakeup-only: the pull-inbox queue must stay empty.
    let pull = node.state.hub_inbox().wait_peer_inbox("muse", 1).await;
    assert!(pull.timed_out && pull.messages.is_empty());
}

#[tokio::test]
async fn queue_tick_never_advances_or_fails_cloud_pull_deliveries() {
    let dir = tempfile::tempdir().unwrap();
    let state = HubState::new(FlockStore::open(dir.path()).unwrap());
    state.store.upsert_peer(&cloud_peer("muse", true)).unwrap();
    let room = state.store.ensure_room(None, Some("r")).unwrap();
    state
        .store
        .set_room_cloud_opt_in_peers(&room.id, &["muse".to_string()])
        .unwrap();

    let resp = flock_hub::queue::validate_and_enqueue(
        &state,
        cloud_send_req(Some(&room.id), "muse"),
    )
    .await
    .unwrap();
    let delivery_id = resp.deliveries[0].id.clone();

    // Active tick must leave CloudPull deliveries Queued (never WaitingIdle/Debouncing/Failed).
    let _ = flock_hub::queue::run_queue_tick(&state).await.unwrap();
    let d = state.store.get_delivery(&delivery_id).unwrap().unwrap();
    assert_eq!(d.status, DeliveryStatus::Queued);
    assert_eq!(d.attempts, 0);
    assert!(d.last_error.is_none());
    assert!(d.lease_until.is_none());

    // The global pause transaction owns the hold. A queue tick must not
    // mutate the held row or permit a claim until the pause is released.
    state.store.set_paused(true).unwrap();
    let held = state.store.get_delivery(&delivery_id).unwrap().unwrap();
    let _ = flock_hub::queue::run_queue_tick(&state).await.unwrap();
    let d = state.store.get_delivery(&delivery_id).unwrap().unwrap();
    assert_eq!(d, held);
    assert_eq!(d.status, DeliveryStatus::WaitingIdle);
    assert_eq!(d.wait_reason.as_deref(), Some(flock_store::GLOBAL_PAUSED_REASON));
    assert!(
        state.store.claim_cloud_inbox_deliveries("muse", 1, 5000, now_unix_ms())
            .unwrap()
            .is_empty()
    );
    assert_eq!(d.attempts, 0);
    assert!(d.last_error.is_none());

    state.store.set_paused(false).unwrap();
    let _ = flock_hub::queue::run_queue_tick(&state).await.unwrap();
    let d = state.store.get_delivery(&delivery_id).unwrap().unwrap();
    assert_eq!(d.status, DeliveryStatus::Queued);
}

#[tokio::test]
async fn upsert_cloud_pull_peer_sanitizes_endpoint_and_defaults_uncallable() {
    let node = start_node("cloud-upsert").await;
    let resp = node
        .http
        .put(format!("{}/api/v1/peers/cloudy", node.base_url))
        .bearer_auth(&node.admin_token)
        .json(&json!({
            "id": "cloudy",
            "display_name": "Cloudy",
            "harness_kind": "cloud",
            "endpoint": {
                "kind": "cloud_pull",
                "node_id": "  node-1  ",
                "token_id": "  tok-1  "
            }
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status().as_u16(), 200);
    let stored = node.state.store.get_peer("cloudy").unwrap().unwrap();
    assert!(!stored.permissions.can_be_called);
    assert_eq!(
        stored.endpoint,
        PeerEndpoint::CloudPull {
            node_id: Some("node-1".into()),
            token_id: Some("tok-1".into()),
        }
    );

    // Explicit can_be_called is preserved when provided.
    let explicit = node
        .http
        .put(format!("{}/api/v1/peers/cloudy-explicit", node.base_url))
        .bearer_auth(&node.admin_token)
        .json(&json!({
            "id": "cloudy-explicit",
            "display_name": "Cloudy Explicit",
            "harness_kind": "cloud",
            "endpoint": { "kind": "cloud_pull", "node_id": " ", "token_id": "" },
            "permissions": { "can_be_called": true }
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(explicit.status().as_u16(), 200);
    let stored = node
        .state
        .store
        .get_peer("cloudy-explicit")
        .unwrap()
        .unwrap();
    assert!(stored.permissions.can_be_called);
    assert_eq!(
        stored.endpoint,
        PeerEndpoint::CloudPull {
            node_id: None,
            token_id: None,
        }
    );
}

// ---------------------------------------------------------------------------------------------
// CloudPull inbox long-poll, ack, lease recovery, authorization, and heartbeat status
// ---------------------------------------------------------------------------------------------

async fn mint_scoped_token(
    node: &Node,
    label: &str,
    remote_node_id: Option<&str>,
    scopes: &[&str],
) -> (String, String) {
    let v: Value = node
        .http
        .post(format!("{}/api/v1/federation/tokens", node.base_url))
        .bearer_auth(&node.admin_token)
        .json(&json!({
            "label": label,
            "remote_node_id": remote_node_id,
            "scopes": scopes,
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    (
        v["summary"]["id"].as_str().unwrap().to_string(),
        v["token"].as_str().unwrap().to_string(),
    )
}

fn cloud_pull_peer(id: &str, node_id: Option<&str>, token_id: Option<&str>) -> PeerProfile {
    PeerProfile {
        id: id.to_string(),
        display_name: format!("Cloud {id}"),
        aliases: Vec::new(),
        harness_kind: HarnessKind::Cloud,
        capabilities: vec!["chat".to_string()],
        description: "CloudPull test peer".to_string(),
        endpoint: PeerEndpoint::CloudPull {
            node_id: node_id.map(str::to_string),
            token_id: token_id.map(str::to_string),
        },
        permissions: PeerPermissions {
            can_be_called: false,
            ..PeerPermissions::default()
        },
    }
}

fn insert_cloud_delivery(
    store: &FlockStore,
    room_id: &str,
    from_peer: &str,
    target_peer: &str,
    content: &str,
) -> (ChatMessage, flock_core::DeliveryRecord) {
    let now = now_unix_ms();
    let msg = ChatMessage {
        id: format!("msg-{}", uuid::Uuid::new_v4()),
        room_id: room_id.to_string(),
        from_peer: from_peer.to_string(),
        from_session: Some("sess-1".to_string()),
        content: content.to_string(),
        reply_to: None,
        hop_count: 1,
        attachments: Vec::new(),
        created_at: now,
        token_usage: None,
    };
    store.insert_message(&msg).unwrap();
    let delivery = flock_core::DeliveryRecord {
        id: format!("del-{}", uuid::Uuid::new_v4()),
        message_id: msg.id.clone(),
        room_id: room_id.to_string(),
        from_peer: from_peer.to_string(),
        target_peer: target_peer.to_string(),
        target_session: None,
        session_strategy: SessionStrategy::Auto,
        status: DeliveryStatus::Queued,
        attempts: 0,
        last_error: None,
        debounce_until: None,
        next_retry_at: None,
        created_at: now,
        updated_at: now,
        delivered_at: None,
        lease_until: None,
    
        wait_reason: None,
        remote_delivery_id: None,
        remote_status: None,
        remote_wait_reason: None,
        model: None,
    };
    store.insert_delivery(&delivery).unwrap();
    (msg, delivery)
}

#[tokio::test]
async fn cloud_pull_inbox_long_poll_wakeup_lease_recovery_ack_and_status() {
    let node = start_node("cloud-e2e").await;
    node.state
        .store
        .upsert_peer(&cloud_pull_peer("muse", Some("muse-node"), None))
        .unwrap();
    let (_tok_id, muse_tok) = mint_scoped_token(
        &node,
        "muse",
        Some("muse-node"),
        CLOUD_PEER_MINIMAL_SCOPES,
    )
    .await;

    // Before first poll: CloudPull peer is offline with no last_poll_at and pull_inbox capabilities.
    let initial_summaries = node.state.build_peer_summaries().await.unwrap();
    let muse_init = initial_summaries
        .iter()
        .find(|p| p.profile.id == "muse")
        .unwrap();
    assert!(!muse_init.online);
    assert_eq!(muse_init.last_poll_at, None);
    assert_eq!(muse_init.inbound_mode, flock_core::InboundMode::PullInbox);
    assert!(!muse_init.can_push_inbound);
    assert!(muse_init.supports_pull_inbox);
    assert!(!muse_init.busy);
    assert_eq!(muse_init.unacked_deliveries, 0);

    // Create two rooms: one opted in for muse, one NOT opted in.
    let opted_room = node
        .state
        .store
        .ensure_room(Some("room-cloud-optin"), Some("Opted Room"))
        .unwrap();
    node.state
        .store
        .set_room_cloud_opt_in_peers(&opted_room.id, &["muse".to_string()])
        .unwrap();
    let non_opted_room = node
        .state
        .store
        .ensure_room(Some("room-local-only"), Some("Local Room"))
        .unwrap();

    // Non-opted delivery must not be claimed.
    let (_ignored_msg, _ignored_del) =
        insert_cloud_delivery(&node.state.store, &non_opted_room.id, "fed-target", "muse", "secret");

    // Start long-poll BEFORE inserting opted-in delivery.
    let http = node.http.clone();
    let url = format!(
        "{}/api/v1/federation/inbox?target_peer=muse&wait_ms=5000&lease_ms=5000",
        node.base_url
    );
    let tok_clone = muse_tok.clone();
    let started = Instant::now();
    let poll_task = tokio::spawn(async move {
        http.get(&url)
            .bearer_auth(&tok_clone)
            .send()
            .await
            .unwrap()
    });

    tokio::time::sleep(Duration::from_millis(60)).await;
    let (msg1, del1) =
        insert_cloud_delivery(&node.state.store, &opted_room.id, "fed-target", "muse", "ping muse");
    node.state
        .hub_inbox
        .cloud_peer_notify("muse")
        .await
        .notify_waiters();

    let resp = poll_task.await.unwrap();
    assert!(
        started.elapsed() < Duration::from_secs(2),
        "long-poll should wake up promptly instead of waiting full timeout"
    );
    assert_eq!(resp.status().as_u16(), 200);
    let body: Value = resp.json().await.unwrap();
    assert_eq!(body["peer_id"], "muse");
    let items = body["items"].as_array().unwrap();
    assert_eq!(items.len(), 1);
    assert_eq!(items[0]["delivery_id"], del1.id);
    assert_eq!(items[0]["message_id"], msg1.id);
    assert_eq!(items[0]["room_id"], opted_room.id);
    assert_eq!(items[0]["room_title"], "Opted Room");
    assert_eq!(items[0]["from_peer"], "fed-target");
    assert_eq!(items[0]["target_peer"], "muse");
    assert_eq!(items[0]["content"], "ping muse");
    assert_eq!(items[0]["attempts"], 1);
    let lease_until = items[0]["lease_until"].as_i64().unwrap();
    assert!(lease_until > body["server_time_ms"].as_i64().unwrap());

    // Delivery is now Dispatched with lease_until, and peer summary shows online + busy = true.
    let stored = node.state.store.get_delivery(&del1.id).unwrap().unwrap();
    assert_eq!(stored.status, DeliveryStatus::Dispatched);
    assert_eq!(stored.lease_until, Some(lease_until));

    let summaries = node.state.build_peer_summaries().await.unwrap();
    let muse_summary = summaries.iter().find(|p| p.profile.id == "muse").unwrap();
    assert!(muse_summary.online);
    assert!(muse_summary.last_poll_at.is_some());
    assert_eq!(muse_summary.unacked_deliveries, 1);
    assert!(muse_summary.busy);

    // Polling again while lease is active returns empty.
    let active_poll: Value = node
        .http
        .get(format!(
            "{}/api/v1/federation/inbox?target_peer=muse",
            node.base_url
        ))
        .bearer_auth(&muse_tok)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(active_poll["items"].as_array().unwrap().is_empty());

    // Simulate expired lease -> next inbox poll atomically rolls back to Queued and re-claims same delivery_id.
    let expired_ts = now_unix_ms() - 100;
    assert!(node
        .state
        .store
        .set_delivery_lease_until(&del1.id, Some(expired_ts))
        .unwrap());

    let reclaimed_resp = node
        .http
        .get(format!(
            "{}/api/v1/federation/inbox?target_peer=muse&lease_ms=5000",
            node.base_url
        ))
        .bearer_auth(&muse_tok)
        .send()
        .await
        .unwrap();
    assert_eq!(reclaimed_resp.status().as_u16(), 200);
    let reclaimed_body: Value = reclaimed_resp.json().await.unwrap();
    let reclaimed_items = reclaimed_body["items"].as_array().unwrap();
    assert_eq!(reclaimed_items.len(), 1);
    assert_eq!(reclaimed_items[0]["delivery_id"], del1.id);
    assert_eq!(reclaimed_items[0]["attempts"], 2);

    // Acknowledge -> Delivered + busy = false; second ack is idempotent.
    let ack_resp = node
        .http
        .post(format!("{}/api/v1/federation/inbox/ack", node.base_url))
        .bearer_auth(&muse_tok)
        .json(&json!({
            "target_peer": "muse",
            "delivery_id": del1.id,
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(ack_resp.status().as_u16(), 200);
    let ack_body: Value = ack_resp.json().await.unwrap();
    assert_eq!(ack_body["peer_id"], "muse");
    assert_eq!(ack_body["acked_ids"], json!([del1.id]));
    assert!(ack_body.get("already_delivered_ids").is_none());

    let after_ack = node.state.store.get_delivery(&del1.id).unwrap().unwrap();
    assert_eq!(after_ack.status, DeliveryStatus::Delivered);
    assert_eq!(after_ack.lease_until, None);
    assert!(after_ack.delivered_at.is_some());

    let summaries_after = node.state.build_peer_summaries().await.unwrap();
    let muse_after = summaries_after
        .iter()
        .find(|p| p.profile.id == "muse")
        .unwrap();
    assert!(muse_after.online);
    assert_eq!(muse_after.unacked_deliveries, 0);
    assert!(!muse_after.busy);

    // Idempotent re-ack.
    let reack_resp = node
        .http
        .post(format!("{}/api/v1/federation/inbox/ack", node.base_url))
        .bearer_auth(&muse_tok)
        .json(&json!({
            "target_peer": "muse",
            "delivery_ids": [del1.id],
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(reack_resp.status().as_u16(), 200);
    let reack_body: Value = reack_resp.json().await.unwrap();
    assert_eq!(reack_body["acked_ids"], json!([]));
    assert_eq!(reack_body["already_delivered_ids"], json!([del1.id]));
}

#[tokio::test]
async fn cloud_pull_inbox_authorization_and_fail_closed_checks() {
    let node = start_node("cloud-auth").await;
    let (tok_a_id, tok_a) =
        mint_scoped_token(&node, "A", Some("node-a"), CLOUD_PEER_MINIMAL_SCOPES).await;
    let (_tok_b_id, tok_b) =
        mint_scoped_token(&node, "B", Some("node-b"), CLOUD_PEER_MINIMAL_SCOPES).await;
    let (_tok_none_id, tok_none) =
        mint_scoped_token(&node, "NoNode", None, CLOUD_PEER_MINIMAL_SCOPES).await;

    node.state
        .store
        .upsert_peer(&cloud_pull_peer("cloud-node-bound", Some("node-a"), None))
        .unwrap();
    node.state
        .store
        .upsert_peer(&cloud_pull_peer(
            "cloud-token-bound",
            None,
            Some(&tok_a_id),
        ))
        .unwrap();
    node.state
        .store
        .upsert_peer(&cloud_pull_peer("cloud-unbound", None, None))
        .unwrap();

    // Wrong node_id or missing node_id -> 403.
    let r1 = node
        .http
        .get(format!(
            "{}/api/v1/federation/inbox?target_peer=cloud-node-bound",
            node.base_url
        ))
        .bearer_auth(&tok_b)
        .send()
        .await
        .unwrap();
    assert_eq!(r1.status().as_u16(), 403);

    let r2 = node
        .http
        .get(format!(
            "{}/api/v1/federation/inbox?target_peer=cloud-node-bound",
            node.base_url
        ))
        .bearer_auth(&tok_none)
        .send()
        .await
        .unwrap();
    assert_eq!(r2.status().as_u16(), 403);

    // Ack with mismatched target_peer -> 403.
    let r_ack_mismatch = node
        .http
        .post(format!("{}/api/v1/federation/inbox/ack", node.base_url))
        .bearer_auth(&tok_b)
        .json(&json!({ "target_peer": "cloud-node-bound", "delivery_ids": ["del-x"] }))
        .send()
        .await
        .unwrap();
    assert_eq!(r_ack_mismatch.status().as_u16(), 403);

    // Token-id bound CloudPull peer allows matching token_id, rejects others.
    let r_tok_ok = node
        .http
        .get(format!(
            "{}/api/v1/federation/inbox?target_peer=cloud-token-bound",
            node.base_url
        ))
        .bearer_auth(&tok_a)
        .send()
        .await
        .unwrap();
    assert_eq!(r_tok_ok.status().as_u16(), 200);

    let r_tok_bad = node
        .http
        .get(format!(
            "{}/api/v1/federation/inbox?target_peer=cloud-token-bound",
            node.base_url
        ))
        .bearer_auth(&tok_b)
        .send()
        .await
        .unwrap();
    assert_eq!(r_tok_bad.status().as_u16(), 403);

    // Unbound CloudPull peer fails closed (403).
    let r_unbound = node
        .http
        .get(format!(
            "{}/api/v1/federation/inbox?target_peer=cloud-unbound",
            node.base_url
        ))
        .bearer_auth(&tok_a)
        .send()
        .await
        .unwrap();
    assert_eq!(r_unbound.status().as_u16(), 403);

    // Non-CloudPull local peer -> 403.
    let r_local = node
        .http
        .get(format!(
            "{}/api/v1/federation/inbox?target_peer=fed-target",
            node.base_url
        ))
        .bearer_auth(&tok_a)
        .send()
        .await
        .unwrap();
    assert_eq!(r_local.status().as_u16(), 403);

    // Admin token cannot call CloudPull federation inbox -> 403.
    let r_admin = node
        .http
        .get(format!(
            "{}/api/v1/federation/inbox?target_peer=cloud-node-bound",
            node.base_url
        ))
        .bearer_auth(&node.admin_token)
        .send()
        .await
        .unwrap();
    assert_eq!(r_admin.status().as_u16(), 403);

    // Token without cloud:inbox scope -> 403.
    let (_no_scope_id, tok_no_scope) =
        mint_scoped_token(&node, "NoScope", Some("node-a"), &["federation:info"]).await;
    let r_noscope = node
        .http
        .get(format!(
            "{}/api/v1/federation/inbox?target_peer=cloud-node-bound",
            node.base_url
        ))
        .bearer_auth(&tok_no_scope)
        .send()
        .await
        .unwrap();
    assert_eq!(r_noscope.status().as_u16(), 403);
}

// ---------------------------------------------------------------------------------------------
// Stage 2 Item 9: POST /api/v1/federation/reply (restricted CloudPull reply)
// ---------------------------------------------------------------------------------------------

async fn mint_bound_token_with_scopes(
    node: &Node,
    label: &str,
    remote_node_id: Option<&str>,
    scopes: &[&str],
) -> (String, String) {
    let v: Value = node
        .http
        .post(format!("{}/api/v1/federation/tokens", node.base_url))
        .bearer_auth(&node.admin_token)
        .json(&json!({
            "label": label,
            "remote_node_id": remote_node_id,
            "scopes": scopes,
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    (
        v["summary"]["id"].as_str().unwrap().to_string(),
        v["token"].as_str().unwrap().to_string(),
    )
}

#[tokio::test]
async fn cloud_reply_succeeds_to_original_participant_existing_session() {
    let node = start_node("cloud-reply-ok").await;
    let (_tok_id, muse_tok) =
        mint_bound_token_with_scopes(&node, "muse", Some("muse-node"), CLOUD_PEER_MINIMAL_SCOPES)
            .await;
    node.state
        .store
        .upsert_peer(&cloud_pull_peer("muse", Some("muse-node"), None))
        .unwrap();

    // Local-initiated room opted in for "muse", where "fed-target" spoke from "sess-target-1"
    // and delivered to "muse".
    let room = node
        .state
        .store
        .ensure_room(Some("room-cloud-ok"), Some("Cloud Reply OK"))
        .unwrap();
    node.state
        .store
        .set_room_cloud_opt_in_peers(&room.id, &["muse".to_string()])
        .unwrap();

    let origin_msg = ChatMessage {
        id: "msg-origin-1".to_string(),
        room_id: room.id.clone(),
        from_peer: "fed-target".to_string(),
        from_session: Some("sess-target-1".to_string()),
        content: "hello muse".to_string(),
        reply_to: None,
        hop_count: 1,
        attachments: Vec::new(),
        created_at: now_unix_ms() - 10_000,
        token_usage: None,
    };
    node.state.store.insert_message(&origin_msg).unwrap();
    node.state
        .store
        .insert_delivery(&DeliveryRecord {
            id: "del-to-muse-1".to_string(),
            message_id: origin_msg.id.clone(),
            room_id: room.id.clone(),
            from_peer: "fed-target".to_string(),
            target_peer: "muse".to_string(),
            target_session: None,
            session_strategy: SessionStrategy::Auto,
            status: DeliveryStatus::Delivered,
            attempts: 1,
            last_error: None,
            debounce_until: None,
            next_retry_at: None,
            created_at: origin_msg.created_at,
            updated_at: origin_msg.created_at,
            delivered_at: Some(origin_msg.created_at),
            lease_until: None,
        
            wait_reason: None,
            remote_delivery_id: None,
            remote_status: None,
            remote_wait_reason: None,
            model: None,
        })
        .unwrap();

    // Omit target_peer & from_peer: auto-resolves sender="muse" and target="fed-target" with Existing session.
    let resp = node
        .http
        .post(format!("{}/api/v1/federation/reply", node.base_url))
        .bearer_auth(&muse_tok)
        .json(&json!({
            "room_id": room.id,
            "content": "reply from cloud",
            "reply_to": origin_msg.id,
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status().as_u16(), 200);
    let body: Value = resp.json().await.unwrap();
    assert_eq!(body["room_id"], room.id);
    assert_eq!(body["from_peer"], "muse");
    assert_eq!(body["target_peer"], "fed-target");
    assert_eq!(body["deliveries"][0]["target_peer"], "fed-target");
    assert_eq!(body["deliveries"][0]["target_session"], "sess-target-1");
    assert_eq!(
        body["deliveries"][0]["session_strategy"],
        json!({ "kind": "existing", "session_id": "sess-target-1" })
    );

    // Also verify token_id-bound CloudPull peer (node_id=None) works when explicit from_peer matches.
    let (tok2_id, tok2) =
        mint_bound_token_with_scopes(&node, "muse-tok", None, CLOUD_PEER_MINIMAL_SCOPES).await;
    node.state
        .store
        .upsert_peer(&cloud_pull_peer("muse-tok-peer", None, Some(&tok2_id)))
        .unwrap();
    node.state.store
        .set_room_members(&room.id, &["fed-target".into(), "muse".into(), "muse-tok-peer".into()])
        .unwrap();
    node.state
        .store
        .set_room_cloud_opt_in_peers(&room.id, &["muse".to_string(), "muse-tok-peer".to_string()])
        .unwrap();
    node.state
        .store
        .upsert_federation_room_link(&FederationRoomLink {
            local_room_id: room.id.clone(),
            remote_hub_id: tok2_id.clone(),
            remote_room_id: "remote-r-tok".to_string(),
            local_peer_id: "fed-target".to_string(),
            remote_peer_id: "muse-tok-peer".to_string(),
            origin_token_id: Some(tok2_id.clone()),
            verified_node_id: None,
            updated_at: now_unix_ms(),
        })
        .unwrap();

    let resp2 = node
        .http
        .post(format!("{}/api/v1/federation/reply", node.base_url))
        .bearer_auth(&tok2)
        .json(&json!({
            "room_id": room.id,
            "from_peer": "muse-tok-peer",
            "target_peer": "fed-target",
            "content": "reply via token-bound cloud peer",
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(resp2.status().as_u16(), 200);
    let body2: Value = resp2.json().await.unwrap();
    assert_eq!(body2["from_peer"], "muse-tok-peer");
    assert_eq!(body2["target_peer"], "fed-target");
}

#[tokio::test]
async fn cloud_reply_rejects_unowned_or_missing_or_non_opt_in_room_with_403() {
    let node = start_node("cloud-reply-room-guards").await;
    let (_tok_id, muse_tok) =
        mint_bound_token_with_scopes(&node, "muse", Some("muse-node"), CLOUD_PEER_MINIMAL_SCOPES)
            .await;
    node.state
        .store
        .upsert_peer(&cloud_pull_peer("muse", Some("muse-node"), None))
        .unwrap();

    // 1. Missing room -> 403 (anti-enumeration)
    let missing = node
        .http
        .post(format!("{}/api/v1/federation/reply", node.base_url))
        .bearer_auth(&muse_tok)
        .json(&json!({
            "room_id": "no-such-room",
            "content": "hello",
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(missing.status().as_u16(), 403);
    let missing_body: Value = missing.json().await.unwrap();
    assert_eq!(missing_body["error"], format!("permission denied: {DENIED_MSG}"));

    // 2. Unowned room opted in ONLY for another cloud peer ("dot", not "muse") -> 403 for "muse".
    //    Once the local admin explicitly opts "muse" into that room, "muse" CAN reply to an
    //    existing participant ("fed-target") without needing a prior room link or delivery.
    node.state
        .store
        .upsert_peer(&cloud_pull_peer("dot", Some("dot-node"), None))
        .unwrap();
    let unowned = node
        .state
        .store
        .ensure_room(Some("room-unowned"), Some("Unowned"))
        .unwrap();
    node.state
        .store
        .set_room_cloud_opt_in_peers(&unowned.id, &["dot".to_string()])
        .unwrap();
    node.state
        .store
        .insert_message(&ChatMessage {
            id: "msg-unowned-1".to_string(),
            room_id: unowned.id.clone(),
            from_peer: "fed-target".to_string(),
            from_session: Some("sess-unowned".to_string()),
            content: "private".to_string(),
            reply_to: None,
            hop_count: 1,
            attachments: Vec::new(),
            created_at: now_unix_ms() - 10_000,
            token_usage: None,
        })
        .unwrap();
    let unowned_resp = node
        .http
        .post(format!("{}/api/v1/federation/reply", node.base_url))
        .bearer_auth(&muse_tok)
        .json(&json!({
            "room_id": unowned.id,
            "content": "sneaky",
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(unowned_resp.status().as_u16(), 403);
    let unowned_body: Value = unowned_resp.json().await.unwrap();
    assert_eq!(unowned_body["error"], format!("permission denied: {DENIED_MSG}"));

    // The local admin grants both membership and CloudPull access.
    node.state.store
        .set_room_members(&unowned.id, &["fed-target".into(), "dot".into(), "muse".into()])
        .unwrap();
    node.state
        .store
        .set_room_cloud_opt_in_peers(&unowned.id, &["dot".to_string(), "muse".to_string()])
        .unwrap();
    let opted_in_resp = node
        .http
        .post(format!("{}/api/v1/federation/reply", node.base_url))
        .bearer_auth(&muse_tok)
        .json(&json!({
            "room_id": unowned.id,
            "reply_to": "msg-unowned-1",
            "content": "now allowed after explicit opt-in",
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(opted_in_resp.status().as_u16(), 200);
    let opted_in_body: Value = opted_in_resp.json().await.unwrap();
    assert_eq!(opted_in_body["from_peer"], "muse");
    assert_eq!(opted_in_body["target_peer"], "fed-target");

    // 3. Owned room (via link) WITHOUT opt-in -> 403
    let no_opt_in = node
        .state
        .store
        .ensure_room(Some("room-no-opt-in"), Some("No Opt In"))
        .unwrap();
    node.state
        .store
        .upsert_federation_room_link(&FederationRoomLink {
            local_room_id: no_opt_in.id.clone(),
            remote_hub_id: "muse-node".to_string(),
            remote_room_id: "remote-no-opt".to_string(),
            local_peer_id: "fed-target".to_string(),
            remote_peer_id: "muse".to_string(),
            origin_token_id: None,
            verified_node_id: Some("muse-node".to_string()),
            updated_at: now_unix_ms(),
        })
        .unwrap();
    node.state
        .store
        .insert_message(&ChatMessage {
            id: "msg-no-opt-1".to_string(),
            room_id: no_opt_in.id.clone(),
            from_peer: "fed-target".to_string(),
            from_session: Some("sess-no-opt".to_string()),
            content: "hi".to_string(),
            reply_to: None,
            hop_count: 1,
            attachments: Vec::new(),
            created_at: now_unix_ms() - 10_000,
            token_usage: None,
        })
        .unwrap();
    let no_opt_resp = node
        .http
        .post(format!("{}/api/v1/federation/reply", node.base_url))
        .bearer_auth(&muse_tok)
        .json(&json!({
            "room_id": no_opt_in.id,
            "content": "blocked without opt in",
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(no_opt_resp.status().as_u16(), 403);
    let no_opt_body: Value = no_opt_resp.json().await.unwrap();
    assert_eq!(no_opt_body["error"], format!("permission denied: {DENIED_MSG}"));
}

#[tokio::test]
async fn cloud_reply_rejects_non_participant_peer_and_other_cloud_peers_with_403() {
    let node = start_node("cloud-reply-participant").await;
    let (_tok_id, muse_tok) =
        mint_bound_token_with_scopes(&node, "muse", Some("muse-node"), CLOUD_PEER_MINIMAL_SCOPES)
            .await;
    node.state
        .store
        .upsert_peer(&cloud_pull_peer("muse", Some("muse-node"), None))
        .unwrap();
    node.state
        .store
        .upsert_peer(&cloud_pull_peer("other-cloud", Some("other-cloud-node"), None))
        .unwrap();
    node.state
        .store
        .upsert_peer(&custom_peer("bystander", DispatchPreference::AppFirst, true))
        .unwrap();

    let room = node
        .state
        .store
        .ensure_room(Some("room-part-guard"), Some("Participant Guard"))
        .unwrap();
    node.state
        .store
        .set_room_cloud_opt_in_peers(&room.id, &["muse".to_string()])
        .unwrap();
    let msg = ChatMessage {
        id: "msg-part-1".to_string(),
        room_id: room.id.clone(),
        from_peer: "fed-target".to_string(),
        from_session: Some("sess-part-1".to_string()),
        content: "hi".to_string(),
        reply_to: None,
        hop_count: 1,
        attachments: Vec::new(),
        created_at: now_unix_ms() - 10_000,
        token_usage: None,
    };
    node.state.store.insert_message(&msg).unwrap();
    node.state
        .store
        .insert_delivery(&DeliveryRecord {
            id: "del-part-muse".to_string(),
            message_id: msg.id.clone(),
            room_id: room.id.clone(),
            from_peer: "fed-target".to_string(),
            target_peer: "muse".to_string(),
            target_session: None,
            session_strategy: SessionStrategy::Auto,
            status: DeliveryStatus::Delivered,
            attempts: 1,
            last_error: None,
            debounce_until: None,
            next_retry_at: None,
            created_at: msg.created_at,
            updated_at: msg.created_at,
            delivered_at: Some(msg.created_at),
            lease_until: None,
        
            wait_reason: None,
            remote_delivery_id: None,
            remote_status: None,
            remote_wait_reason: None,
            model: None,
        })
        .unwrap();
    node.state
        .store
        .insert_delivery(&DeliveryRecord {
            id: "del-part-other-cloud".to_string(),
            message_id: msg.id.clone(),
            room_id: room.id.clone(),
            from_peer: "fed-target".to_string(),
            target_peer: "other-cloud".to_string(),
            target_session: None,
            session_strategy: SessionStrategy::Auto,
            status: DeliveryStatus::Delivered,
            attempts: 1,
            last_error: None,
            debounce_until: None,
            next_retry_at: None,
            created_at: msg.created_at,
            updated_at: msg.created_at,
            delivered_at: Some(msg.created_at),
            lease_until: None,
        
            wait_reason: None,
            remote_delivery_id: None,
            remote_status: None,
            remote_wait_reason: None,
            model: None,
        })
        .unwrap();

    // Non-participant peer -> 403
    let bystander_resp = node
        .http
        .post(format!("{}/api/v1/federation/reply", node.base_url))
        .bearer_auth(&muse_tok)
        .json(&json!({
            "room_id": room.id,
            "target_peer": "bystander",
            "content": "ping bystander",
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(bystander_resp.status().as_u16(), 403);

    // Other CloudPull peer excluded from original participants -> 403
    let other_cloud_resp = node
        .http
        .post(format!("{}/api/v1/federation/reply", node.base_url))
        .bearer_auth(&muse_tok)
        .json(&json!({
            "room_id": room.id,
            "target_peer": "other-cloud",
            "content": "ping other cloud",
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(other_cloud_resp.status().as_u16(), 403);
}

#[tokio::test]
async fn cloud_reply_rejects_new_session_and_missing_session_without_waiter_then_allows_waiter() {
    let node = start_node("cloud-reply-session-guard").await;
    let (_tok_id, muse_tok) =
        mint_bound_token_with_scopes(&node, "muse", Some("muse-node"), CLOUD_PEER_MINIMAL_SCOPES)
            .await;
    node.state
        .store
        .upsert_peer(&cloud_pull_peer("muse", Some("muse-node"), None))
        .unwrap();

    let room = node
        .state
        .store
        .ensure_room(Some("room-no-session"), Some("No Session"))
        .unwrap();
    node.state
        .store
        .set_room_cloud_opt_in_peers(&room.id, &["muse".to_string()])
        .unwrap();
    let msg = ChatMessage {
        id: "msg-nosess-1".to_string(),
        room_id: room.id.clone(),
        from_peer: "fed-target".to_string(),
        from_session: None,
        content: "hi without session".to_string(),
        reply_to: None,
        hop_count: 1,
        attachments: Vec::new(),
        created_at: now_unix_ms() - 10_000,
        token_usage: None,
    };
    node.state.store.insert_message(&msg).unwrap();
    node.state
        .store
        .insert_delivery(&DeliveryRecord {
            id: "del-nosess-muse".to_string(),
            message_id: msg.id.clone(),
            room_id: room.id.clone(),
            from_peer: "fed-target".to_string(),
            target_peer: "muse".to_string(),
            target_session: None,
            session_strategy: SessionStrategy::Auto,
            status: DeliveryStatus::Delivered,
            attempts: 1,
            last_error: None,
            debounce_until: None,
            next_retry_at: None,
            created_at: msg.created_at,
            updated_at: msg.created_at,
            delivered_at: Some(msg.created_at),
            lease_until: None,
        
            wait_reason: None,
            remote_delivery_id: None,
            remote_status: None,
            remote_wait_reason: None,
            model: None,
        })
        .unwrap();

    // 1. Explicit SessionStrategy::New -> 403
    let new_strat_resp = node
        .http
        .post(format!("{}/api/v1/federation/reply", node.base_url))
        .bearer_auth(&muse_tok)
        .json(&json!({
            "room_id": room.id,
            "target_peer": "fed-target",
            "content": "force new",
            "session_strategy": { "kind": "new" },
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(new_strat_resp.status().as_u16(), 403);

    // 2. Target peer has no existing room session and no active room waiter -> 403
    let no_sess_resp = node
        .http
        .post(format!("{}/api/v1/federation/reply", node.base_url))
        .bearer_auth(&muse_tok)
        .json(&json!({
            "room_id": room.id,
            "target_peer": "fed-target",
            "content": "no session yet",
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(no_sess_resp.status().as_u16(), 403);

    // 3. With an active room waiter for "fed-target", reply succeeds via SessionStrategy::Auto
    let waiter = spawn_waiter(&node.state, &room.id, "fed-target", None);
    wait_for_waiter(&node.state, &room.id, "fed-target").await;
    let waiter_ok = node
        .http
        .post(format!("{}/api/v1/federation/reply", node.base_url))
        .bearer_auth(&muse_tok)
        .json(&json!({
            "room_id": room.id,
            "target_peer": "fed-target",
            "content": "reply to waiting target",
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(waiter_ok.status().as_u16(), 200);
    let wait_res = tokio::time::timeout(Duration::from_secs(2), waiter)
        .await
        .unwrap()
        .unwrap();
    assert!(
        wait_res
            .messages
            .iter()
            .any(|m| m.content == "reply to waiting target"),
        "expected room waiter to receive cloud reply"
    );
}

#[tokio::test]
async fn cloud_reply_rejects_spoofed_from_peer_and_non_federation_auth_with_403() {
    let node = start_node("cloud-reply-spoof").await;
    let (_tok_id, muse_tok) =
        mint_bound_token_with_scopes(&node, "muse", Some("muse-node"), CLOUD_PEER_MINIMAL_SCOPES)
            .await;
    let (_info_id, info_only_tok) =
        mint_bound_token_with_scopes(&node, "info-only", Some("muse-node"), &["federation:info"])
            .await;
    node.state
        .store
        .upsert_peer(&cloud_pull_peer("muse", Some("muse-node"), None))
        .unwrap();

    let room = node
        .state
        .store
        .ensure_room(Some("room-spoof"), Some("Spoof"))
        .unwrap();
    node.state
        .store
        .set_room_cloud_opt_in_peers(&room.id, &["muse".to_string()])
        .unwrap();
    let msg = ChatMessage {
        id: "msg-spoof-1".to_string(),
        room_id: room.id.clone(),
        from_peer: "fed-target".to_string(),
        from_session: Some("sess-spoof-1".to_string()),
        content: "hello".to_string(),
        reply_to: None,
        hop_count: 1,
        attachments: Vec::new(),
        created_at: now_unix_ms() - 10_000,
        token_usage: None,
    };
    node.state.store.insert_message(&msg).unwrap();
    node.state
        .store
        .insert_delivery(&DeliveryRecord {
            id: "del-spoof-muse".to_string(),
            message_id: msg.id.clone(),
            room_id: room.id.clone(),
            from_peer: "fed-target".to_string(),
            target_peer: "muse".to_string(),
            target_session: None,
            session_strategy: SessionStrategy::Auto,
            status: DeliveryStatus::Delivered,
            attempts: 1,
            last_error: None,
            debounce_until: None,
            next_retry_at: None,
            created_at: msg.created_at,
            updated_at: msg.created_at,
            delivered_at: Some(msg.created_at),
            lease_until: None,
        
            wait_reason: None,
            remote_delivery_id: None,
            remote_status: None,
            remote_wait_reason: None,
            model: None,
        })
        .unwrap();

    // Spoofed from_peer ("fed-target" / "human") -> 403
    for bad_from in ["fed-target", "human", "nonexistent-peer"] {
        let spoof_resp = node
            .http
            .post(format!("{}/api/v1/federation/reply", node.base_url))
            .bearer_auth(&muse_tok)
            .json(&json!({
                "room_id": room.id,
                "from_peer": bad_from,
                "content": "spoofed sender",
            }))
            .send()
            .await
            .unwrap();
        assert_eq!(
            spoof_resp.status().as_u16(),
            403,
            "spoofed from_peer '{bad_from}' must return 403"
        );
    }

    // Token lacking cloud:reply scope -> 403
    let no_scope = node
        .http
        .post(format!("{}/api/v1/federation/reply", node.base_url))
        .bearer_auth(&info_only_tok)
        .json(&json!({
            "room_id": room.id,
            "content": "missing scope",
        }))
        .send()
        .await
        .unwrap();
    assert_lacks_scope(no_scope, "cloud:reply").await;

    // Admin token (non-Federation auth role) -> 403
    let admin_resp = node
        .http
        .post(format!("{}/api/v1/federation/reply", node.base_url))
        .bearer_auth(&node.admin_token)
        .json(&json!({
            "room_id": room.id,
            "content": "admin not allowed",
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(admin_resp.status().as_u16(), 403);
}

#[tokio::test]
async fn cloud_peer_ttl_is_5m_and_other_federation_endpoints_mark_online() {
    assert_eq!(
        flock_hub::federation::FederationManager::cloud_peer_online_ttl_ms(),
        300_000
    );

    let node = start_node("cloud-heartbeat-routes").await;
    let (_tok_id, muse_tok) =
        mint_bound_token_with_scopes(&node, "muse", Some("muse-hb"), CLOUD_PEER_MINIMAL_SCOPES)
            .await;
    let peer = cloud_pull_peer("muse", Some("muse-hb"), None);
    node.state.store.upsert_peer(&peer).unwrap();

    // Before any authenticated call, CloudPull peer is offline.
    assert!(!node.state.is_peer_online(&peer).await);

    // Calling GET /api/v1/federation/info marks the bound CloudPull peer online.
    let info_resp = node
        .http
        .get(format!("{}/api/v1/federation/info", node.base_url))
        .bearer_auth(&muse_tok)
        .send()
        .await
        .unwrap();
    assert_eq!(info_resp.status().as_u16(), 200);
    assert!(node.state.is_peer_online(&peer).await);

    // Fresh node: POST /api/v1/federation/reply also marks the CloudPull peer online.
    let node2 = start_node("cloud-heartbeat-reply").await;
    let (_tok_id2, muse_tok2) =
        mint_bound_token_with_scopes(&node2, "muse", Some("muse-hb2"), CLOUD_PEER_MINIMAL_SCOPES)
            .await;
    let peer2 = cloud_pull_peer("muse", Some("muse-hb2"), None);
    node2.state.store.upsert_peer(&peer2).unwrap();
    let room = node2
        .state
        .store
        .ensure_room(Some("room-cloud-hb"), Some("HB"))
        .unwrap();
    node2
        .state
        .store
        .set_room_cloud_opt_in_peers(&room.id, &["muse".to_string()])
        .unwrap();
    node2
        .state
        .store
        .insert_message(&ChatMessage {
            id: "msg-hb-in".to_string(),
            room_id: room.id.clone(),
            from_peer: "human".to_string(),
            from_session: None,
            content: "hi".to_string(),
            reply_to: None,
            hop_count: 0,
            attachments: Vec::new(),
            created_at: now_unix_ms() - 10,
            token_usage: None,
        })
        .unwrap();
    node2
        .state
        .store
        .insert_delivery(&flock_core::DeliveryRecord {
            id: "del-hb-in".to_string(),
            message_id: "msg-hb-in".to_string(),
            room_id: room.id.clone(),
            from_peer: "human".to_string(),
            target_peer: "muse".to_string(),
            target_session: None,
            session_strategy: SessionStrategy::Auto,
            status: DeliveryStatus::Queued,
            attempts: 0,
            last_error: None,
            debounce_until: None,
            next_retry_at: None,
            lease_until: None,
            created_at: now_unix_ms() - 10,
            updated_at: now_unix_ms() - 10,
            delivered_at: None,
        
            wait_reason: None,
            remote_delivery_id: None,
            remote_status: None,
            remote_wait_reason: None,
            model: None,
        })
        .unwrap();
    assert!(!node2.state.is_peer_online(&peer2).await);

    let reply_resp = node2
        .http
        .post(format!("{}/api/v1/federation/reply", node2.base_url))
        .bearer_auth(&muse_tok2)
        .json(&json!({
            "room_id": room.id,
            "content": "pong",
            "reply_to": "msg-hb-in",
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(reply_resp.status().as_u16(), 200);
    assert!(node2.state.is_peer_online(&peer2).await);
}

#[tokio::test]
async fn federation_skill_endpoint_self_discovers_and_enforces_info_scope() {
    let node = start_node("cloud-skill").await;
    let (_tok_id, muse_tok) =
        mint_bound_token_with_scopes(&node, "muse", Some("muse-skill"), CLOUD_PEER_MINIMAL_SCOPES)
            .await;
    let peer = cloud_pull_peer("muse", Some("muse-skill"), None);
    node.state.store.upsert_peer(&peer).unwrap();

    // /info advertises cloud_skill_url
    let info_resp = node
        .http
        .get(format!("{}/api/v1/federation/info", node.base_url))
        .bearer_auth(&muse_tok)
        .send()
        .await
        .unwrap();
    assert_eq!(info_resp.status().as_u16(), 200);
    let info_json: Value = info_resp.json().await.unwrap();
    assert_eq!(info_json["cloud_skill_url"], "/api/v1/federation/skill");

    // /skill returns markdown with key rules and touches CloudPull peer online state
    let node2 = start_node("cloud-skill-hb").await;
    let (_tok_id2, muse_tok2) = mint_bound_token_with_scopes(
        &node2,
        "muse",
        Some("muse-skill-hb"),
        CLOUD_PEER_MINIMAL_SCOPES,
    )
    .await;
    let peer2 = cloud_pull_peer("muse", Some("muse-skill-hb"), None);
    node2.state.store.upsert_peer(&peer2).unwrap();
    assert!(!node2.state.is_peer_online(&peer2).await);

    let skill_resp = node2
        .http
        .get(format!("{}/api/v1/federation/skill", node2.base_url))
        .bearer_auth(&muse_tok2)
        .send()
        .await
        .unwrap();
    assert_eq!(skill_resp.status().as_u16(), 200);
    let ct = skill_resp
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    assert!(ct.contains("text/markdown"), "unexpected content-type: {ct}");
    let body = skill_resp.text().await.unwrap();
    assert!(body.contains("/api/v1/federation/inbox"));
    assert!(body.contains("reply_to"));
    assert!(node2.state.is_peer_online(&peer2).await);

    // Token lacking `federation:info` scope is rejected with 403
    let (_no_info_id, no_info_tok) =
        mint_bound_token_with_scopes(&node2, "no-info", Some("no-info-skill"), &["cloud:reply"])
            .await;
    let denied = node2
        .http
        .get(format!("{}/api/v1/federation/skill", node2.base_url))
        .bearer_auth(&no_info_tok)
        .send()
        .await
        .unwrap();
    assert_eq!(denied.status().as_u16(), 403);
}

#[tokio::test]
async fn cloud_pull_dispatch_canonical_sender_auto_opt_in_and_preexisting_room_guard() {
    let node = start_node("cloud-dispatch-canonical").await;
    let mut muse = cloud_pull_peer("muse", Some("muse"), None);
    muse.permissions.can_be_called = true;
    node.state.store.upsert_peer(&muse).unwrap();

    let (_muse_tok_id, muse_tok) = mint_token(&node, "muse", Some("muse")).await;
    let (_unreg_tok_id, unreg_tok) = mint_token(&node, "unreg", Some("node-unreg")).await;

    let mut ui_rx = node.state.ui_tx.subscribe();

    // 1. Registered CloudPull peer `muse` dispatches creating a brand-new room:
    //    - `from_peer` resolves to canonical "muse" (not "remote:muse:muse")
    //    - newly created room auto-opts-in "muse" and broadcasts RoomUpdated with opt-in
    let d_resp = node
        .http
        .post(format!("{}/api/v1/federation/dispatch", node.base_url))
        .bearer_auth(&muse_tok)
        .json(&json!({
            "origin_node_id": "muse",
            "origin_room_id": "muse-origin-room-1",
            "origin_peer_id": "muse",
            "target_peer_id": "fed-target",
            "session_strategy": "auto",
            "content": "hello local peer from muse"
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(d_resp.status().as_u16(), 200);
    let d_json: Value = d_resp.json().await.unwrap();
    let new_room_id = d_json["remote_room_id"].as_str().unwrap().to_string();

    let msgs = node.state.store.list_room_messages(&new_room_id, 10).unwrap();
    assert_eq!(msgs.len(), 1);
    assert_eq!(msgs[0].from_peer, "muse");

    let created_room = node.state.store.get_room(&new_room_id).unwrap().unwrap();
    assert_eq!(created_room.cloud_opt_in_peers, vec!["muse".to_string()]);

    let mut saw_opted_in_room_event = false;
    while let Ok(evt) = ui_rx.try_recv() {
        if let flock_core::WsUiEvent::RoomUpdated(r) = evt
            && r.id == new_room_id
            && r.cloud_opt_in_peers == vec!["muse".to_string()]
        {
            saw_opted_in_room_event = true;
            break;
        }
    }
    assert!(
        saw_opted_in_room_event,
        "expected RoomUpdated broadcast containing auto-opted-in cloud peer 'muse'"
    );

    // 2. Local peer can reply directly to targets: ["muse"] and it lands in muse's cloud:inbox.
    let reply_to_muse = node
        .http
        .post(format!("{}/api/v1/messages", node.base_url))
        .bearer_auth(&node.peer_token)
        .header("x-flock-peer", "fed-target")
        .json(&json!({
            "from_peer": "fed-target",
            "from_session": "sess-fed-1",
            "room_id": new_room_id,
            "targets": [{ "peer_id": "muse", "session_strategy": "auto" }],
            "content": "direct reply back to muse"
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(
        reply_to_muse.status().as_u16(),
        200,
        "{}",
        reply_to_muse.text().await.unwrap()
    );

    let inbox_resp = node
        .http
        .get(format!(
            "{}/api/v1/federation/inbox?target_peer=muse",
            node.base_url
        ))
        .bearer_auth(&muse_tok)
        .send()
        .await
        .unwrap();
    assert_eq!(inbox_resp.status().as_u16(), 200);
    let inbox_json: Value = inbox_resp.json().await.unwrap();
    let items = inbox_json["items"].as_array().unwrap();
    assert_eq!(items.len(), 1);
    assert_eq!(items[0]["room_id"], new_room_id);
    assert_eq!(items[0]["from_peer"], "fed-target");
    assert_eq!(items[0]["content"], "direct reply back to muse");

    // 3. `muse` can follow up via /api/v1/federation/reply without explicit target_peer:
    //    canonical `from_peer == "muse"` is excluded from `original_participants`, so it targets "fed-target".
    let cloud_followup = node
        .http
        .post(format!("{}/api/v1/federation/reply", node.base_url))
        .bearer_auth(&muse_tok)
        .json(&json!({
            "room_id": new_room_id,
            "content": "followup from muse"
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(cloud_followup.status().as_u16(), 200);
    let followup_json: Value = cloud_followup.json().await.unwrap();
    assert_eq!(followup_json["from_peer"], "muse");
    assert_eq!(followup_json["target_peer"], "fed-target");

    // 4. Pre-existing local non-opted-in room still returns 403 when sending to `muse`.
    let local_room = node
        .state
        .store
        .ensure_room(Some("room-preexisting-local"), Some("Local Private"))
        .unwrap();
    node.state.store
        .set_room_members(&local_room.id, &["fed-target".into(), "muse".into()])
        .unwrap();
    let denied_local = node
        .http
        .post(format!("{}/api/v1/messages", node.base_url))
        .bearer_auth(&node.peer_token)
        .header("x-flock-peer", "fed-target")
        .json(&json!({
            "from_peer": "fed-target",
            "room_id": local_room.id,
            "targets": [{ "peer_id": "muse", "session_strategy": "auto" }],
            "content": "should be rejected"
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(denied_local.status().as_u16(), 403);
    let body = denied_local.text().await.unwrap();
    assert!(
        body.contains("has not opted in for cloud peer 'muse'"),
        "{body}"
    );

    // 5. Security invariant: pre-existing linked room (existing_room_id.is_some()) is NEVER auto-opted-in.
    let preexisting_linked = node
        .state
        .store
        .ensure_room(Some("room-preexisting-linked"), Some("Preexisting Linked"))
        .unwrap();
    node.state.store
        .set_room_members(&preexisting_linked.id, &["fed-target".into(), "muse".into()])
        .unwrap();
    node.state
        .store
        .upsert_federation_room_link(&FederationRoomLink {
            local_room_id: preexisting_linked.id.clone(),
            remote_hub_id: "muse".to_string(),
            remote_room_id: "muse-preexisting-remote".to_string(),
            remote_peer_id: "muse".to_string(),
            local_peer_id: "fed-target".to_string(),
            origin_token_id: None,
            verified_node_id: Some("muse".to_string()),
            updated_at: now_unix_ms(),
        })
        .unwrap();
    let d_pre = node
        .http
        .post(format!("{}/api/v1/federation/dispatch", node.base_url))
        .bearer_auth(&muse_tok)
        .json(&json!({
            "origin_node_id": "muse",
            "origin_room_id": "muse-preexisting-remote",
            "target_room_id": preexisting_linked.id,
            "origin_peer_id": "muse",
            "target_peer_id": "fed-target",
            "session_strategy": "auto",
            "content": "dispatch to preexisting linked room"
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(d_pre.status().as_u16(), 200);
    let pre_after = node
        .state
        .store
        .get_room(&preexisting_linked.id)
        .unwrap()
        .unwrap();
    assert!(
        pre_after.cloud_opt_in_peers.is_empty(),
        "pre-existing room must NEVER be auto-opted-in on inbound dispatch"
    );
    let denied_pre = node
        .http
        .post(format!("{}/api/v1/messages", node.base_url))
        .bearer_auth(&node.peer_token)
        .header("x-flock-peer", "fed-target")
        .json(&json!({
            "from_peer": "fed-target",
            "room_id": preexisting_linked.id,
            "targets": [{ "peer_id": "muse", "session_strategy": "auto" }],
            "content": "still rejected without explicit opt-in"
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(denied_pre.status().as_u16(), 403);
    let body = denied_pre.text().await.unwrap();
    assert!(
        body.contains("has not opted in for cloud peer 'muse'"),
        "{body}"
    );

    // 6. Unregistered remote origin still formats as "remote:{short_node}:{origin_peer_id}" and does not opt-in.
    let d_unreg = node
        .http
        .post(format!("{}/api/v1/federation/dispatch", node.base_url))
        .bearer_auth(&unreg_tok)
        .json(&json!({
            "origin_node_id": "node-unreg",
            "origin_room_id": "unreg-room-1",
            "origin_peer_id": "bot",
            "target_peer_id": "fed-target",
            "session_strategy": "auto",
            "content": "hello from unregistered remote"
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(d_unreg.status().as_u16(), 200);
    let unreg_room_id = d_unreg.json::<Value>().await.unwrap()["remote_room_id"]
        .as_str()
        .unwrap()
        .to_string();
    let unreg_msgs = node
        .state
        .store
        .list_room_messages(&unreg_room_id, 10)
        .unwrap();
    assert_eq!(unreg_msgs[0].from_peer, "remote:unreg:bot");
    let unreg_room = node.state.store.get_room(&unreg_room_id).unwrap().unwrap();
    assert!(unreg_room.cloud_opt_in_peers.is_empty());

    // 7. When multiple CloudPull peers share one node_id, exact `p.id == origin_peer_id` wins,
    //    while an unmatched `origin_peer_id` stays `remote:...` instead of guessing.
    let (_shared_id, shared_tok) = mint_token(&node, "shared-cloud", Some("shared-cloud")).await;
    node.state
        .store
        .upsert_peer(&cloud_pull_peer("muse-alpha", Some("shared-cloud"), None))
        .unwrap();
    node.state
        .store
        .upsert_peer(&cloud_pull_peer("muse-beta", Some("shared-cloud"), None))
        .unwrap();
    let d_exact = node
        .http
        .post(format!("{}/api/v1/federation/dispatch", node.base_url))
        .bearer_auth(&shared_tok)
        .json(&json!({
            "origin_node_id": "shared-cloud",
            "origin_room_id": "shared-room-exact",
            "origin_peer_id": "muse-beta",
            "target_peer_id": "fed-target",
            "session_strategy": "auto",
            "content": "from muse-beta"
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(d_exact.status().as_u16(), 200);
    let exact_room_id = d_exact.json::<Value>().await.unwrap()["remote_room_id"]
        .as_str()
        .unwrap()
        .to_string();
    assert_eq!(
        node.state.store.list_room_messages(&exact_room_id, 10).unwrap()[0].from_peer,
        "muse-beta"
    );
    assert_eq!(
        node.state.store.get_room(&exact_room_id).unwrap().unwrap().cloud_opt_in_peers,
        vec!["muse-beta".to_string()]
    );

    let d_ambig = node
        .http
        .post(format!("{}/api/v1/federation/dispatch", node.base_url))
        .bearer_auth(&shared_tok)
        .json(&json!({
            "origin_node_id": "shared-cloud",
            "origin_room_id": "shared-room-ambig",
            "origin_peer_id": "other-agent",
            "target_peer_id": "fed-target",
            "session_strategy": "auto",
            "content": "from ambiguous origin"
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(d_ambig.status().as_u16(), 200);
    let ambig_room_id = d_ambig.json::<Value>().await.unwrap()["remote_room_id"]
        .as_str()
        .unwrap()
        .to_string();
    assert_eq!(
        node.state.store.list_room_messages(&ambig_room_id, 10).unwrap()[0].from_peer,
        "remote:shared-c:other-agent"
    );
    assert!(
        node.state
            .store
            .get_room(&ambig_room_id)
            .unwrap()
            .unwrap()
            .cloud_opt_in_peers
            .is_empty()
    );
}

#[tokio::test]
async fn cloud_reply_sets_fallback_to_new_for_unresumable_app_only_and_dispatches_cleanly() {
    struct MockAppOnlyAdapter {
        dispatches: Arc<tokio::sync::Mutex<Vec<(String, SessionStrategy)>>>,
    }

    #[async_trait::async_trait]
    impl flock_core::HarnessRuntimeAdapter for MockAppOnlyAdapter {
        fn kind(&self) -> HarnessKind {
            HarnessKind::Antigravity
        }
        fn capabilities(&self) -> flock_core::AdapterCapabilities {
            flock_core::AdapterCapabilities::default()
        }
        async fn is_online(&self, _peer: &PeerProfile) -> bool {
            true
        }
        async fn list_sessions(
            &self,
            _peer: &PeerProfile,
            _filter: &flock_core::SessionFilter,
        ) -> flock_core::Result<Vec<SessionRef>> {
            Ok(Vec::new())
        }
        async fn resolve_auto_session(
            &self,
            _peer: &PeerProfile,
            _ctx: &flock_core::AdapterRoutingContext,
        ) -> flock_core::Result<Option<String>> {
            Ok(None)
        }
        async fn refresh_session_states(
            &self,
            _peer: &PeerProfile,
            _session_ids: &[String],
        ) -> flock_core::Result<Vec<SessionRef>> {
            Ok(Vec::new())
        }
        async fn is_session_idle(
            &self,
            _peer: &PeerProfile,
            session_key: &str,
        ) -> flock_core::Result<bool> {
            // Unresumable idle AppOnly session has no waiter so `is_session_idle` is false.
            Ok(session_key == "resumable-sess")
        }
        async fn can_resume_session(&self, _peer: &PeerProfile, session_key: &str) -> bool {
            session_key != "app-only-idle"
        }
        async fn dispatch(
            &self,
            req: flock_core::AdapterDispatchRequest,
        ) -> flock_core::Result<flock_core::AdapterDispatchOutcome> {
            self.dispatches
                .lock()
                .await
                .push((req.session_key.clone(), req.strategy.clone()));
            let actual_session_id = match req.strategy {
                SessionStrategy::Existing {
                    fallback_to_new: true,
                    ..
                } => "fresh-visible-sess".to_string(),
                _ => req.session_key,
            };
            Ok(flock_core::AdapterDispatchOutcome {
                actual_session_id,
                channel: "app_ls".to_string(),
                delivered: true,
                defer_reason: None,
                direct_reply: None,
                token_usage: None,
            })
        }
    }

    let dispatches = Arc::new(tokio::sync::Mutex::new(Vec::new()));
    let dir = tempfile::tempdir().unwrap();
    let store = FlockStore::open(dir.path()).unwrap();
    let peer_token = "peer-token-app-only-cloud".to_string();
    let admin_token = "admin-token-app-only-cloud".to_string();
    let mut state = HubState::with_tokens(
        store,
        Some(peer_token.clone()),
        Some(admin_token.clone()),
    );
    Arc::get_mut(&mut state)
        .expect("exclusive Arc before serve")
        .runtime_adapters
        .insert(
            HarnessKind::Antigravity,
            Arc::new(MockAppOnlyAdapter {
                dispatches: Arc::clone(&dispatches),
            }),
        );

    let agy_peer = PeerProfile {
        id: "antigravity".to_string(),
        display_name: "Antigravity".to_string(),
        aliases: Vec::new(),
        harness_kind: HarnessKind::Antigravity,
        capabilities: vec!["coding".to_string()],
        description: String::new(),
        endpoint: PeerEndpoint::Local,
        permissions: PeerPermissions {
            dispatch_preference: DispatchPreference::AppOnly,
            allow_new_session: true,
            debounce_ms: 10,
            ..PeerPermissions::default()
        },
    };
    state.store.upsert_peer(&agy_peer).unwrap();
    state
        .store
        .upsert_peer(&cloud_pull_peer("muse", Some("muse-node"), None))
        .unwrap();
    state
        .store
        .upsert_peer(&custom_peer("bystander", DispatchPreference::AppFirst, true))
        .unwrap();

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let st = Arc::clone(&state);
    tokio::spawn(async move {
        let _ = serve(listener, st).await;
    });
    let node = Node {
        addr,
        base_url: format!("http://127.0.0.1:{}", addr.port()),
        state,
        peer_token,
        admin_token,
        http: reqwest::Client::new(),
        _dir: dir,
    };
    let cfg_resp = node
        .http
        .put(format!("{}/api/v1/federation/config", node.base_url))
        .bearer_auth(&node.admin_token)
        .json(&json!({
            "display_name": "AppOnlyCloudReply",
            "enabled": true,
            "listen_mode": FederationListenMode::LoopbackOnly,
            "discoverable": false,
            "allow_lan_pairing": false,
            "external_url": null,
            "allowed_hosts": [],
            "allow_any_tunnel_host": false,
            "allow_remote_verify_cmd": false,
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(cfg_resp.status().as_u16(), 200);

    let (_tok_id, muse_tok) =
        mint_bound_token_with_scopes(&node, "muse", Some("muse-node"), CLOUD_PEER_MINIMAL_SCOPES)
            .await;

    // 1. Room where `antigravity` spoke from an unresumable idle AppOnly session ("app-only-idle").
    let room_unresumable = node
        .state
        .store
        .ensure_room(Some("room-app-only-followup"), Some("AppOnly Followup"))
        .unwrap();
    node.state
        .store
        .set_room_cloud_opt_in_peers(&room_unresumable.id, &["muse".to_string()])
        .unwrap();
    let agy_msg = ChatMessage {
        id: "msg-agy-unresumable".to_string(),
        room_id: room_unresumable.id.clone(),
        from_peer: "antigravity".to_string(),
        from_session: Some("app-only-idle".to_string()),
        content: "hello muse from antigravity".to_string(),
        reply_to: None,
        hop_count: 1,
        attachments: Vec::new(),
        created_at: now_unix_ms() - 5_000,
        token_usage: None,
    };
    node.state.store.insert_message(&agy_msg).unwrap();
    node.state
        .store
        .insert_delivery(&DeliveryRecord {
            id: "del-agy-to-muse".to_string(),
            message_id: agy_msg.id.clone(),
            room_id: room_unresumable.id.clone(),
            from_peer: "antigravity".to_string(),
            target_peer: "muse".to_string(),
            target_session: None,
            session_strategy: SessionStrategy::Auto,
            status: DeliveryStatus::Delivered,
            attempts: 1,
            last_error: None,
            debounce_until: None,
            next_retry_at: None,
            created_at: agy_msg.created_at,
            updated_at: agy_msg.created_at,
            delivered_at: Some(agy_msg.created_at),
            lease_until: None,
            wait_reason: None,
            remote_delivery_id: None,
            remote_status: None,
            remote_wait_reason: None,
            model: None,
        })
        .unwrap();

    // Follow-up from `muse` via /api/v1/federation/reply sets fallback_to_new: true and dispatches cleanly.
    let resp = node
        .http
        .post(format!("{}/api/v1/federation/reply", node.base_url))
        .bearer_auth(&muse_tok)
        .json(&json!({
            "room_id": room_unresumable.id,
            "target_peer": "antigravity",
            "reply_to": agy_msg.id,
            "content": "cloud follow-up to idle app-only antigravity"
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status().as_u16(), 200);
    let body: Value = resp.json().await.unwrap();
    assert_eq!(
        body["deliveries"][0]["session_strategy"],
        json!({
            "kind": "existing",
            "session_id": "app-only-idle",
            "fallback_to_new": true
        })
    );
    let delivery_id = body["deliveries"][0]["id"].as_str().unwrap().to_string();

    // Wait for queue worker to dispatch the delivery cleanly (must NOT stall in waiting_idle).
    let deadline = Instant::now() + Duration::from_secs(3);
    let final_del = loop {
        let cur = node
            .state
            .store
            .get_delivery(&delivery_id)
            .unwrap()
            .unwrap();
        if cur.status == DeliveryStatus::Delivered {
            break cur;
        }
        if Instant::now() >= deadline {
            panic!(
                "delivery stalled instead of dispatching cleanly: status={:?} wait_reason={:?}",
                cur.status, cur.wait_reason
            );
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    };
    assert_eq!(final_del.target_session.as_deref(), Some("fresh-visible-sess"));
    assert_eq!(final_del.wait_reason, None);
    {
        let calls = dispatches.lock().await;
        assert!(
            calls.iter().any(|(sk, strat)| {
                sk == "app-only-idle"
                    && matches!(
                        strat,
                        SessionStrategy::Existing {
                            session_id,
                            fallback_to_new: true
                        } if session_id == "app-only-idle"
                    )
            }),
            "expected adapter dispatch with fallback_to_new=true, got: {calls:?}"
        );
    }

    // 2. When the target session IS resumable (`can_resume_session == true`), keep `fallback_to_new: false`.
    let room_resumable = node
        .state
        .store
        .ensure_room(Some("room-app-resumable"), Some("Resumable"))
        .unwrap();
    node.state
        .store
        .set_room_cloud_opt_in_peers(&room_resumable.id, &["muse".to_string()])
        .unwrap();
    let res_msg = ChatMessage {
        id: "msg-agy-resumable".to_string(),
        room_id: room_resumable.id.clone(),
        from_peer: "antigravity".to_string(),
        from_session: Some("resumable-sess".to_string()),
        content: "hello from resumable session".to_string(),
        reply_to: None,
        hop_count: 1,
        attachments: Vec::new(),
        created_at: now_unix_ms() - 5_000,
        token_usage: None,
    };
    node.state.store.insert_message(&res_msg).unwrap();
    node.state
        .store
        .insert_delivery(&DeliveryRecord {
            id: "del-res-to-muse".to_string(),
            message_id: res_msg.id.clone(),
            room_id: room_resumable.id.clone(),
            from_peer: "antigravity".to_string(),
            target_peer: "muse".to_string(),
            target_session: None,
            session_strategy: SessionStrategy::Auto,
            status: DeliveryStatus::Delivered,
            attempts: 1,
            last_error: None,
            debounce_until: None,
            next_retry_at: None,
            created_at: res_msg.created_at,
            updated_at: res_msg.created_at,
            delivered_at: Some(res_msg.created_at),
            lease_until: None,
            wait_reason: None,
            remote_delivery_id: None,
            remote_status: None,
            remote_wait_reason: None,
            model: None,
        })
        .unwrap();

    let res_resp = node
        .http
        .post(format!("{}/api/v1/federation/reply", node.base_url))
        .bearer_auth(&muse_tok)
        .json(&json!({
            "room_id": room_resumable.id,
            "target_peer": "antigravity",
            "reply_to": res_msg.id,
            "content": "reply to resumable session"
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(res_resp.status().as_u16(), 200);
    let res_body: Value = res_resp.json().await.unwrap();
    assert_eq!(
        res_body["deliveries"][0]["session_strategy"],
        json!({
            "kind": "existing",
            "session_id": "resumable-sess"
        })
    );

    // 3. When target_peer.permissions.allow_new_session == false, keep `fallback_to_new: false`.
    let mut agy_no_new = agy_peer.clone();
    agy_no_new.permissions.allow_new_session = false;
    node.state.store.upsert_peer(&agy_no_new).unwrap();
    let no_new_resp = node
        .http
        .post(format!("{}/api/v1/federation/reply", node.base_url))
        .bearer_auth(&muse_tok)
        .json(&json!({
            "room_id": room_unresumable.id,
            "target_peer": "antigravity",
            "reply_to": agy_msg.id,
            "content": "should not set fallback_to_new when disallowed"
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(no_new_resp.status().as_u16(), 200);
    let no_new_body: Value = no_new_resp.json().await.unwrap();
    assert_eq!(
        no_new_body["deliveries"][0]["session_strategy"],
        json!({
            "kind": "existing",
            "session_id": "app-only-idle"
        })
    );

    // 4. Security guard preserved: non-participant peer is still rejected with 403.
    let non_part = node
        .http
        .post(format!("{}/api/v1/federation/reply", node.base_url))
        .bearer_auth(&muse_tok)
        .json(&json!({
            "room_id": room_unresumable.id,
            "target_peer": "bystander",
            "content": "not a participant"
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(non_part.status().as_u16(), 403);
}

#[tokio::test]
async fn multi_cloud_pull_shared_room_read_reply_and_dispatch_roundtrip() {
    let node = start_node("multi-cloud-shared-room").await;
    let (_dot_tid, dot_tok) =
        mint_bound_token_with_scopes(&node, "dot-token", Some("dot"), CLOUD_PEER_MINIMAL_SCOPES)
            .await;
    let (_muse_tid, muse_tok) =
        mint_bound_token_with_scopes(&node, "muse-token", Some("muse"), CLOUD_PEER_MINIMAL_SCOPES)
            .await;
    let (_unreg_tid, unreg_tok) =
        mint_bound_token_with_scopes(&node, "unreg-token", Some("node-unreg"), CLOUD_PEER_MINIMAL_SCOPES)
            .await;

    let callable_cloud_peer = |id: &str, node_id: &str| {
        let mut p = cloud_pull_peer(id, Some(node_id), None);
        p.permissions.can_be_called = true;
        p
    };
    node.state
        .store
        .upsert_peer(&callable_cloud_peer("dot", "dot"))
        .unwrap();
    node.state
        .store
        .upsert_peer(&callable_cloud_peer("muse", "muse"))
        .unwrap();
    node.state
        .store
        .upsert_peer(&callable_cloud_peer("other-cloud", "other-cloud"))
        .unwrap();

    // 1. `dot` dispatches to `fed-target` -> creates room with canonical `from_peer == "dot"` and opt-in `["dot"]`.
    let d1 = node
        .http
        .post(format!("{}/api/v1/federation/dispatch", node.base_url))
        .bearer_auth(&dot_tok)
        .json(&json!({
            "origin_node_id": "dot",
            "origin_room_id": "dot-greeting-1",
            "origin_room_title": "Dot greeting",
            "origin_peer_id": "dot",
            "target_peer_id": "fed-target",
            "session_strategy": "auto",
            "content": "hello from dot"
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(d1.status().as_u16(), 200);
    let d1_body: Value = d1.json().await.unwrap();
    let shared_room_id = d1_body["remote_room_id"].as_str().unwrap().to_string();
    let dot_msg_id = d1_body["message_id"].as_str().unwrap().to_string();
    let shared_room = node
        .state
        .store
        .get_room(&shared_room_id)
        .unwrap()
        .unwrap();
    assert_eq!(shared_room.cloud_opt_in_peers, vec!["dot".to_string()]);
    let initial_msgs = node
        .state
        .store
        .list_room_messages(&shared_room_id, 10)
        .unwrap();
    assert_eq!(initial_msgs[0].from_peer, "dot");

    // 2. Before `muse` opt-in: `muse` gets 403 on read, reply, and targeted dispatch.
    let read_denied = node
        .http
        .get(format!(
            "{}/api/v1/federation/rooms/{}/messages",
            node.base_url, shared_room_id
        ))
        .bearer_auth(&muse_tok)
        .send()
        .await
        .unwrap();
    assert_eq!(read_denied.status().as_u16(), 403);

    let reply_denied = node
        .http
        .post(format!("{}/api/v1/federation/reply", node.base_url))
        .bearer_auth(&muse_tok)
        .json(&json!({
            "room_id": shared_room_id,
            "reply_to": dot_msg_id,
            "content": "should be denied"
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(reply_denied.status().as_u16(), 403);

    let dispatch_denied = node
        .http
        .post(format!("{}/api/v1/federation/dispatch", node.base_url))
        .bearer_auth(&muse_tok)
        .json(&json!({
            "origin_node_id": "muse",
            "origin_room_id": "muse-join-denied",
            "target_room_id": shared_room_id,
            "origin_peer_id": "muse",
            "target_peer_id": "dot",
            "session_strategy": "auto",
            "content": "should be denied"
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(dispatch_denied.status().as_u16(), 403);

    // 3. Local admin adds muse to the room and grants CloudPull access alongside dot.
    node.state.store
        .set_room_members(&shared_room_id, &["fed-target".into(), "dot".into(), "muse".into()])
        .unwrap();
    node.state
        .store
        .set_room_cloud_opt_in_peers(&shared_room_id, &["dot".to_string(), "muse".to_string()])
        .unwrap();

    // 4. `muse` can now read messages in `shared_room_id` and sees `dot`'s message.
    let read_ok = node
        .http
        .get(format!(
            "{}/api/v1/federation/rooms/{}/messages",
            node.base_url, shared_room_id
        ))
        .bearer_auth(&muse_tok)
        .send()
        .await
        .unwrap();
    assert_eq!(read_ok.status().as_u16(), 200);
    let read_body: Value = read_ok.json().await.unwrap();
    let msgs = read_body["messages"].as_array().unwrap();
    assert_eq!(msgs.len(), 1);
    assert_eq!(msgs[0]["id"], dot_msg_id);
    assert_eq!(msgs[0]["from_peer"], "dot");

    // 5. `muse` replies to `dot` (both explicit `target_peer: "dot"` and implicit via `reply_to`).
    let reply_explicit = node
        .http
        .post(format!("{}/api/v1/federation/reply", node.base_url))
        .bearer_auth(&muse_tok)
        .json(&json!({
            "room_id": shared_room_id,
            "target_peer": "dot",
            "reply_to": dot_msg_id,
            "content": "hi dot explicit"
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(reply_explicit.status().as_u16(), 200);
    let rep_exp_body: Value = reply_explicit.json().await.unwrap();
    assert_eq!(rep_exp_body["from_peer"], "muse");
    assert_eq!(rep_exp_body["target_peer"], "dot");
    assert_eq!(rep_exp_body["deliveries"][0]["status"], "queued");

    let reply_implicit = node
        .http
        .post(format!("{}/api/v1/federation/reply", node.base_url))
        .bearer_auth(&muse_tok)
        .json(&json!({
            "room_id": shared_room_id,
            "reply_to": dot_msg_id,
            "content": "hi dot implicit"
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(reply_implicit.status().as_u16(), 200);
    let rep_imp_body: Value = reply_implicit.json().await.unwrap();
    assert_eq!(rep_imp_body["from_peer"], "muse");
    assert_eq!(rep_imp_body["target_peer"], "dot");

    let dot_inbox = node
        .http
        .get(format!(
            "{}/api/v1/federation/inbox?target_peer=dot&limit=10&wait_ms=0",
            node.base_url
        ))
        .bearer_auth(&dot_tok)
        .send()
        .await
        .unwrap();
    assert_eq!(dot_inbox.status().as_u16(), 200);
    let dot_items = dot_inbox.json::<Value>().await.unwrap()["items"]
        .as_array()
        .unwrap()
        .clone();
    assert_eq!(dot_items.len(), 2);
    assert_eq!(dot_items[0]["from_peer"], "muse");
    assert_eq!(dot_items[0]["content"], "hi dot explicit");
    assert_eq!(dot_items[1]["from_peer"], "muse");
    assert_eq!(dot_items[1]["content"], "hi dot implicit");
    let ack_ids: Vec<String> = dot_items
        .iter()
        .map(|i| i["delivery_id"].as_str().unwrap().to_string())
        .collect();
    let ack_resp = node
        .http
        .post(format!("{}/api/v1/federation/inbox/ack", node.base_url))
        .bearer_auth(&dot_tok)
        .json(&json!({ "target_peer": "dot", "delivery_ids": ack_ids }))
        .send()
        .await
        .unwrap();
    assert_eq!(ack_resp.status().as_u16(), 200);

    // 6. Replying to un-opted `other-cloud` or `dot` with `can_be_called=false` -> 403.
    let unopted_target = node
        .http
        .post(format!("{}/api/v1/federation/reply", node.base_url))
        .bearer_auth(&muse_tok)
        .json(&json!({
            "room_id": shared_room_id,
            "target_peer": "other-cloud",
            "content": "should fail"
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(unopted_target.status().as_u16(), 403);

    let mut dot_no_call = cloud_pull_peer("dot", Some("dot"), None);
    dot_no_call.permissions.can_be_called = false;
    node.state.store.upsert_peer(&dot_no_call).unwrap();
    let no_call_reply = node
        .http
        .post(format!("{}/api/v1/federation/reply", node.base_url))
        .bearer_auth(&muse_tok)
        .json(&json!({
            "room_id": shared_room_id,
            "target_peer": "dot",
            "content": "dot not callable"
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(no_call_reply.status().as_u16(), 403);
    node.state
        .store
        .upsert_peer(&callable_cloud_peer("dot", "dot"))
        .unwrap();

    // 7. `muse` dispatches with `target_room_id` to `dot` -> 200, stays `queued` (NOT `waiting_idle`), claimed by `dot`.
    let d_shared = node
        .http
        .post(format!("{}/api/v1/federation/dispatch", node.base_url))
        .bearer_auth(&muse_tok)
        .json(&json!({
            "origin_node_id": "muse",
            "origin_room_id": "muse-in-shared",
            "target_room_id": shared_room_id,
            "origin_peer_id": "muse",
            "target_peer_id": "dot",
            "session_strategy": "auto",
            "content": "dispatch to dot in shared room"
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(d_shared.status().as_u16(), 200);
    let d_shared_body: Value = d_shared.json().await.unwrap();
    assert_eq!(d_shared_body["remote_room_id"], shared_room_id);
    assert_eq!(d_shared_body["remote_status"], "queued");

    let dot_inbox_2 = node
        .http
        .get(format!(
            "{}/api/v1/federation/inbox?target_peer=dot&limit=10&wait_ms=0",
            node.base_url
        ))
        .bearer_auth(&dot_tok)
        .send()
        .await
        .unwrap();
    assert_eq!(dot_inbox_2.status().as_u16(), 200);
    let items_2 = dot_inbox_2.json::<Value>().await.unwrap()["items"]
        .as_array()
        .unwrap()
        .clone();
    assert_eq!(items_2.len(), 1);
    assert_eq!(items_2[0]["content"], "dispatch to dot in shared room");
    assert_eq!(items_2[0]["room_id"], shared_room_id);

    // 8. `muse` dispatches WITHOUT `target_room_id` to `dot` -> brand-new room auto-opts-in BOTH `muse` and `dot`, stays `queued`.
    let d_new = node
        .http
        .post(format!("{}/api/v1/federation/dispatch", node.base_url))
        .bearer_auth(&muse_tok)
        .json(&json!({
            "origin_node_id": "muse",
            "origin_room_id": "muse-to-dot-direct",
            "origin_room_title": "Muse to Dot",
            "origin_peer_id": "muse",
            "target_peer_id": "dot",
            "session_strategy": "auto",
            "content": "hello dot new room"
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(d_new.status().as_u16(), 200);
    let d_new_body: Value = d_new.json().await.unwrap();
    let new_room_id = d_new_body["remote_room_id"].as_str().unwrap().to_string();
    assert_ne!(new_room_id, shared_room_id);
    assert_eq!(d_new_body["remote_status"], "queued");
    let new_room = node.state.store.get_room(&new_room_id).unwrap().unwrap();
    assert!(new_room.cloud_opt_in_peers.contains(&"muse".to_string()));
    assert!(new_room.cloud_opt_in_peers.contains(&"dot".to_string()));

    let dot_inbox_3 = node
        .http
        .get(format!(
            "{}/api/v1/federation/inbox?target_peer=dot&limit=10&wait_ms=0",
            node.base_url
        ))
        .bearer_auth(&dot_tok)
        .send()
        .await
        .unwrap();
    assert_eq!(dot_inbox_3.status().as_u16(), 200);
    let items_3 = dot_inbox_3.json::<Value>().await.unwrap()["items"]
        .as_array()
        .unwrap()
        .clone();
    assert_eq!(items_3.len(), 1);
    assert_eq!(items_3[0]["room_id"], new_room_id);
    assert_eq!(items_3[0]["content"], "hello dot new room");

    // 9. Non-CloudPull remote caller dispatching WITHOUT `target_room_id` to `dot` -> 403 and NO orphan room.
    let room_count_before = node.state.store.list_rooms().unwrap().len();
    let d_unreg = node
        .http
        .post(format!("{}/api/v1/federation/dispatch", node.base_url))
        .bearer_auth(&unreg_tok)
        .json(&json!({
            "origin_node_id": "node-unreg",
            "origin_room_id": "unreg-to-dot",
            "origin_peer_id": "bot",
            "target_peer_id": "dot",
            "session_strategy": "auto",
            "content": "should be rejected"
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(d_unreg.status().as_u16(), 403);
    assert_eq!(node.state.store.list_rooms().unwrap().len(), room_count_before);
}
