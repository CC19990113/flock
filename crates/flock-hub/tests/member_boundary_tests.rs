use flock_core::{
    DispatchPreference, FederationPushEvent, FlockError, HarnessKind, PeerEndpoint,
    PeerPermissions, PeerProfile, Room, RunState, SendMessageRequest, SessionRef, SessionStrategy,
    TargetRoute,
};
use flock_hub::{
    HubState, build_router,
    federation::{FederationCallerContext, handle_federation_push_event, handle_federation_rpc},
    goal::GOAL_SYSTEM_PEER,
    queue::validate_and_enqueue,
};
use flock_store::FlockStore;
use reqwest::StatusCode;
use serde_json::{Value, json};
use std::sync::Arc;

fn hub() -> Arc<HubState> {
    let state = HubState::new(FlockStore::open_in_memory().unwrap());
    for id in ["author", "reviewer", "outside"] {
        state
            .store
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
                    ..Default::default()
                },
            })
            .unwrap();
    }
    state
}

fn room(state: &HubState) -> Room {
    state
        .store
        .create_room(None, &["author".into(), "reviewer".into()], None, None)
        .unwrap()
}

fn send(id: &str, from: &str, targets: &[&str]) -> SendMessageRequest {
    SendMessageRequest {
        room_id: Some(id.to_owned()),
        room_title: Some("Replacement title".into()),
        from_peer: Some(from.to_owned()),
        from_session: None,
        content: format!("{from} to {targets:?}"),
        targets: targets
            .iter()
            .map(|id| TargetRoute {
                peer_id: (*id).into(),
                session_strategy: SessionStrategy::Auto,
                model: None,
            })
            .collect(),
        attachments: None,
        reply_to: None,
    }
}

// Include delivered (not just queued) routes: human reports are delivered immediately.
fn snapshot(state: &HubState, room_id: &str) -> Value {
    json!({
        "rooms": state.store.list_rooms().unwrap(),
        "messages": state.store.list_room_messages(room_id, 100).unwrap(),
        "deliveries": state.store.list_deliveries(None, 100).unwrap(),
        "links": state.store.find_room_links_by_local(room_id).unwrap(),
    })
}

async fn denied(state: &Arc<HubState>, id: &str, req: SendMessageRequest, peer: &str) {
    let before = snapshot(state, id);
    let err = validate_and_enqueue(state, req).await.unwrap_err();
    assert!(
        matches!(&err, FlockError::PermissionDenied(why) if why.contains(peer) && why.contains(id)),
        "{err}"
    );
    assert_eq!(snapshot(state, id), before);
}

#[tokio::test]
async fn outside_targets_and_aliases_reject_the_whole_fanout_before_any_write() {
    let state = hub();
    let room = room(&state);
    assert!(room.title.starts_with("Room "));
    for targets in [
        &["outside"][..],
        &["  @OUTSIDE-ALIAS "],
        &["human", "outside"],
        &["reviewer", "human", "@outside-alias"],
    ] {
        denied(
            &state,
            &room.id,
            send(&room.id, "author", targets),
            "outside",
        )
        .await;
    }
}

#[tokio::test]
async fn nonmembers_cannot_send_even_to_human_or_broadcast() {
    let state = hub();
    let room = room(&state);
    for from in ["outside", " @OuTsiDe-Alias "] {
        for targets in [&["reviewer"][..], &["human"], &[]] {
            denied(&state, &room.id, send(&room.id, from, targets), "outside").await;
        }
    }
    denied(
        &state,
        &room.id,
        send(&room.id, "unknown", &["human"]),
        "unknown",
    )
    .await;

    state
        .store
        .upsert_session(&SessionRef {
            peer_id: "outside".into(),
            session_id: "outside-session".into(),
            title: None,
            workspace_path: None,
            run_state: RunState::Idle,
            updated_at: 1,
            summary: None,
            stalled: false,
            busy_since: None,
        })
        .unwrap();
    let mut inferred = send(&room.id, "", &["reviewer"]);
    inferred.from_peer = None;
    inferred.from_session = Some("outside-session".into());
    denied(&state, &room.id, inferred, "outside").await;
}

#[tokio::test]
async fn canonical_members_can_reply_broadcast_and_report_without_expansion() {
    let state = hub();
    let room = room(&state);
    for (from, targets, expected) in [
        ("@AUTHOR-alias", &[" @Reviewer-ALIAS "][..], "reviewer"),
        ("reviewer", &[], "author"),
        ("author", &["HuMaN"], "human"),
    ] {
        let sent = validate_and_enqueue(&state, send(&room.id, from, targets))
            .await
            .unwrap();
        assert_eq!(sent.deliveries.len(), 1);
        assert_eq!(sent.deliveries[0].target_peer, expected);
        assert!(room.members.contains(&sent.deliveries[0].from_peer));
        let stored = state.store.get_room(&room.id).unwrap().unwrap();
        assert_eq!(stored.members, room.members);
        assert_eq!(stored.title, "Replacement title");
    }
}

#[tokio::test]
async fn only_a_new_room_can_bootstrap_autonomously() {
    let state = hub();
    let empty = state.store.ensure_room(None, None).unwrap();
    denied(
        &state,
        &empty.id,
        send(&empty.id, "author", &["reviewer"]),
        "author",
    )
    .await;

    for id in [None, Some("first-call")] {
        let mut req = send("", "@author-alias", &["reviewer-alias"]);
        req.room_id = id.map(str::to_owned);
        let sent = validate_and_enqueue(&state, req).await.unwrap();
        let room = state.store.get_room(&sent.room_id).unwrap().unwrap();
        assert_eq!(room.members, ["author", "reviewer"]);
        validate_and_enqueue(&state, send(&room.id, "reviewer", &["author"]))
            .await
            .unwrap();
        denied(
            &state,
            &room.id,
            send(&room.id, "reviewer", &["outside"]),
            "outside",
        )
        .await;
    }
}

#[tokio::test]
async fn human_and_internal_goal_sends_can_add_a_target() {
    let state = hub();
    for from in ["human", GOAL_SYSTEM_PEER, "goal-system"] {
        let room = room(&state);
        let sent = validate_and_enqueue(&state, send(&room.id, from, &["@outside-alias"]))
            .await
            .unwrap();
        let message = state.store.get_message(&sent.message_id).unwrap().unwrap();
        assert_eq!(message.from_peer, from);
        assert_eq!(message.hop_count, 0);
        let stored = state.store.get_room(&room.id).unwrap().unwrap();
        assert_eq!(stored.members, ["author", "reviewer", "outside"]);
    }
}

#[tokio::test]
async fn a_goal_named_alias_does_not_make_a_registered_peer_the_system_worker() {
    let state = hub();
    let room = room(&state);
    let mut peer = state.store.get_peer("outside").unwrap().unwrap();
    peer.aliases.push("goal-system".into());
    state.store.upsert_peer(&peer).unwrap();
    denied(
        &state,
        &room.id,
        send(&room.id, "goal-system", &["human"]),
        "outside",
    )
    .await;
}

#[tokio::test]
async fn only_admin_patch_can_admit_a_peer_and_unlock_the_same_http_send() {
    let state = hub();
    let socket = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let rooms = format!("http://{}/api/v1/rooms", socket.local_addr().unwrap());
    let app =
        build_router(state.clone()).into_make_service_with_connect_info::<std::net::SocketAddr>();
    let server = tokio::spawn(async move { axum::serve(socket, app).await.unwrap() });
    let http = reqwest::Client::new();
    let room: Room = http
        .post(&rooms)
        .json(&json!({"members":["@author-alias"]}))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(room.members, ["author"]);
    let url = format!("{rooms}/{}", room.id);
    let members = json!({"members":["author", "@OUTSIDE-alias"]});
    let post = || {
        http.post(format!("{url}/messages"))
            .header("x-flock-peer", "author")
            .json(&send(&room.id, "@author-alias", &["outside-alias"]))
    };
    let before = snapshot(&state, &room.id);
    assert_eq!(post().send().await.unwrap().status(), StatusCode::FORBIDDEN);
    let peer_edit = http
        .patch(&url)
        .header("x-flock-peer", "author")
        .json(&members)
        .send()
        .await
        .unwrap();
    assert_eq!(peer_edit.status(), StatusCode::FORBIDDEN);
    assert_eq!(snapshot(&state, &room.id), before);
    let updated: Room = http
        .patch(&url)
        .json(&members)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(updated.members, ["author", "outside"]);
    assert_eq!(post().send().await.unwrap().status(), StatusCode::OK);
    assert_eq!(state.store.list_deliveries(None, 10).unwrap().len(), 1);
    server.abort();
}

async fn dispatch(state: &Arc<HubState>, from: &str, target: &str) -> flock_core::Result<Value> {
    handle_federation_rpc(
        state,
        true,
        FederationCallerContext {
            verified_node_id: Some("node-west"),
            ..Default::default()
        },
        "dispatch_message",
        json!({
            "origin_node_id":"node-west", "origin_room_id":"west-room",
            "origin_peer_id":from, "target_peer_id":target,
            "content":format!("{from} to {target}"),
        }),
    )
    .await
}

#[tokio::test]
async fn federation_checks_the_mapped_room_before_link_or_message_writes() {
    let state = hub();
    let first = dispatch(&state, "worker", "author").await.unwrap();
    let id = first["remote_room_id"].as_str().unwrap();
    dispatch(&state, "worker", "@author-alias").await.unwrap();
    let before = snapshot(&state, id);
    for (from, target) in [
        ("worker", "@outside-alias"),
        ("stranger", "author"),
        ("human", "outside"),
        ("flock-goal", "author"),
    ] {
        assert!(matches!(
            dispatch(&state, from, target).await,
            Err(FlockError::PermissionDenied(_))
        ));
        assert_eq!(snapshot(&state, id), before);
    }
    // A local reply using the origin room ID is remapped before checking members.
    denied(
        &state,
        id,
        send("west-room", "author", &["outside"]),
        "outside",
    )
    .await;

    // PeerReply bypasses enqueue. A remote sender cannot impersonate a local member.
    let pushed = handle_federation_push_event(
        &state,
        None,
        Some("node-west"),
        None,
        FederationPushEvent::PeerReply {
            origin_room_id: id.into(),
            remote_room_id: "west-room".into(),
            remote_peer_id: "author".into(),
            content: "not the local author".into(),
            from_session: None,
            reply_to: None,
            message: None,
            attachments: vec![],
        },
    )
    .await;
    assert!(matches!(pushed, Err(FlockError::PermissionDenied(_))));
    assert_eq!(snapshot(&state, id), before);
}
