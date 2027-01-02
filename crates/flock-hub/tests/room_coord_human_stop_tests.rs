use flock_core::{
    ChatMessage, DeliveryStatus, DispatchPreference, HarnessKind, PeerEndpoint, PeerPermissions,
    PeerProfile, SessionStrategy,
};
use flock_hub::room_policy::{
    HumanMessageRequest, HumanReplyStrategy, resolve_human_targets,
};
use flock_hub::{HubState, auth::AuthRole, error::HubHttpError, routes};
use flock_store::FlockStore;
use axum::{Json, extract::{Extension, Path, State}};
use std::sync::Arc;

fn store_with_room() -> (FlockStore, String) {
    let store = FlockStore::open_in_memory().unwrap();
    for id in ["alpha", "beta"] {
        store
            .upsert_peer(&PeerProfile {
                id: id.into(),
                display_name: id.into(),
                aliases: vec![],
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
    store
        .create_room(
            Some("Planning"),
            &["alpha".into(), "beta".into()],
            None,
            None,
        )
        .unwrap();
    let room = store.list_rooms().unwrap().pop().unwrap();
    (store, room.id)
}

fn request(op_id: &str, content: &str, targets: &[&str]) -> HumanMessageRequest {
    HumanMessageRequest {
        op_id: op_id.into(),
        content: content.into(),
        targets: targets.iter().map(|target| (*target).into()).collect(),
        reply_to: None,
        reply_strategy: HumanReplyStrategy::Single,
        attachments: None,
    }
}

fn hub_with_room() -> (Arc<HubState>, String) {
    let (store, room_id) = store_with_room();
    (HubState::new(store), room_id)
}

fn unwrap_api<T>(result: Result<Json<T>, HubHttpError>) -> T {
    match result {
        Ok(Json(value)) => value,
        Err(_) => panic!("handler returned an error"),
    }
}

#[test]
fn human_mention_resolves_to_one_room_member() {
    let (store, room_id) = store_with_room();
    let plan = resolve_human_targets(
        &store,
        Some(&room_id),
        &request("op-1", "Please review this @beta", &[]),
    )
    .unwrap();

    assert_eq!(plan.targets.len(), 1);
    assert_eq!(plan.targets[0].peer_id, "beta");
    assert!(matches!(
        plan.targets[0].session_strategy,
        SessionStrategy::Auto
    ));
}

#[test]
fn conflicting_mention_and_quote_is_rejected() {
    let (store, room_id) = store_with_room();
    store
        .insert_message(&ChatMessage {
            id: "msg-parent".into(),
            room_id: room_id.clone(),
            from_peer: "alpha".into(),
            from_session: None,
            content: "Earlier update".into(),
            reply_to: None,
            hop_count: 0,
            attachments: vec![],
            created_at: 1,
            token_usage: None,
        })
        .unwrap();
    let mut req = request("op-2", "Replying to @beta", &[]);
    req.reply_to = Some("msg-parent".into());
    let err = resolve_human_targets(&store, Some(&room_id), &req).unwrap_err();
    assert!(err.to_string().contains("conflicting human target sources"));
}

#[test]
fn all_strategy_targets_every_room_member_without_broadcasting_human() {
    let (store, room_id) = store_with_room();
    let mut req = request("op-3", "All peers should review", &[]);
    req.reply_strategy = HumanReplyStrategy::All;
    let plan = resolve_human_targets(&store, Some(&room_id), &req).unwrap();
    let peers: Vec<_> = plan.targets.iter().map(|target| target.peer_id.as_str()).collect();
    assert_eq!(peers, ["alpha", "beta"]);
    assert!(peers.iter().all(|peer| *peer != "human"));
}

#[tokio::test]
async fn preview_is_read_only_and_commit_reuses_the_same_resolution() {
    let (state, room_id) = hub_with_room();
    let before_room = state.store.get_room(&room_id).unwrap().unwrap();
    let before_messages = state.store.list_room_messages(&room_id, 100).unwrap();
    let before_deliveries = state
        .store
        .list_deliveries_filtered(None, None, Some(&room_id), false, 100)
        .unwrap();
    let preview = unwrap_api(routes::preview_human_message(
        Path(room_id.clone()),
        State(state.clone()),
        Extension(AuthRole::Admin),
        Json(request("op-preview", "Review @beta", &[])),
    )
    .await);
    assert_eq!(preview["targets"][0]["peer_id"], "beta");
    assert_eq!(state.store.get_room(&room_id).unwrap().unwrap(), before_room);
    assert_eq!(state.store.list_room_messages(&room_id, 100).unwrap(), before_messages);
    assert_eq!(
        state
            .store
            .list_deliveries_filtered(None, None, Some(&room_id), false, 100)
            .unwrap(),
        before_deliveries
    );

    let response = unwrap_api(routes::post_human_message(
        Path(room_id.clone()),
        State(state.clone()),
        Extension(AuthRole::Admin),
        Json(request("op-preview", "Review @beta", &[])),
    )
    .await);
    assert_eq!(response.deliveries.len(), 1);
    assert_eq!(response.deliveries[0].target_peer, "beta");
}

#[tokio::test]
async fn same_op_id_is_idempotent_and_conflicting_reuse_is_rejected() {
    let (state, room_id) = hub_with_room();
    let first = unwrap_api(routes::post_human_message(
        Path(room_id.clone()),
        State(state.clone()),
        Extension(AuthRole::Admin),
        Json(request("op-idem", "Send once @beta", &[])),
    )
    .await);
    let second = unwrap_api(routes::post_human_message(
        Path(room_id.clone()),
        State(state.clone()),
        Extension(AuthRole::Admin),
        Json(request("op-idem", "Send once @beta", &[])),
    )
    .await);
    assert_eq!(first.message_id, second.message_id);
    assert_eq!(
        state.store.list_room_messages(&room_id, 100).unwrap().len(),
        1
    );
    assert_eq!(
        state
            .store
            .list_deliveries_filtered(None, None, Some(&room_id), false, 100)
            .unwrap()
            .len(),
        1
    );

    let err = match routes::post_human_message(
        Path(room_id),
        State(state),
        Extension(AuthRole::Admin),
        Json(request("op-idem", "Changed content @beta", &[])),
    )
    .await
    {
        Ok(_) => panic!("conflicting op_id should fail"),
        Err(err) => err.0,
    };
    assert!(err.to_string().contains("op_id was already used"));
}

#[tokio::test]
async fn stop_request_cancels_only_its_queued_deliveries() {
    let (state, room_id) = hub_with_room();
    let first = unwrap_api(routes::post_human_message(
        Path(room_id.clone()),
        State(state.clone()),
        Extension(AuthRole::Admin),
        Json(request("op-r1", "R1 @alpha", &[])),
    )
    .await);
    let second = unwrap_api(routes::post_human_message(
        Path(room_id.clone()),
        State(state.clone()),
        Extension(AuthRole::Admin),
        Json(request("op-r2", "R2 @beta", &[])),
    )
    .await);

    let stopped = unwrap_api(routes::stop_request(
        Path(first.message_id.clone()),
        State(state.clone()),
        Extension(AuthRole::Admin),
    )
    .await);
    assert_eq!(stopped["stopped"], true);
    assert_eq!(
        state
            .store
            .get_delivery(&first.deliveries[0].id)
            .unwrap()
            .unwrap()
            .status,
        DeliveryStatus::Cancelled
    );
    assert_eq!(
        state
            .store
            .get_delivery(&second.deliveries[0].id)
            .unwrap()
            .unwrap()
            .status,
        DeliveryStatus::Queued
    );
    assert!(state.store.request_is_stopped(&first.message_id).unwrap());
    assert!(!state.store.request_is_stopped(&second.message_id).unwrap());
}

#[tokio::test]
async fn room_pause_and_resume_only_move_the_room_pause_wait_reason() {
    let (state, room_id) = hub_with_room();
    let response = unwrap_api(routes::post_human_message(
        Path(room_id.clone()),
        State(state.clone()),
        Extension(AuthRole::Admin),
        Json(request("op-room-pause", "Pause me @alpha", &[])),
    )
    .await);
    unwrap_api(routes::pause_room(
        Path(room_id.clone()),
        State(state.clone()),
        Extension(AuthRole::Admin),
    )
    .await);
    let paused = state
        .store
        .get_delivery(&response.deliveries[0].id)
        .unwrap()
        .unwrap();
    assert_eq!(paused.status, DeliveryStatus::WaitingIdle);
    assert_eq!(paused.wait_reason.as_deref(), Some(flock_store::ROOM_PAUSED_REASON));
    assert!(!state.store.is_paused().unwrap());

    unwrap_api(routes::resume_room(
        Path(room_id),
        State(state.clone()),
        Extension(AuthRole::Admin),
    )
    .await);
    let resumed = state.store.get_delivery(&response.deliveries[0].id).unwrap().unwrap();
    assert_eq!(resumed.status, DeliveryStatus::Queued);
    assert_eq!(resumed.wait_reason, None);
}
