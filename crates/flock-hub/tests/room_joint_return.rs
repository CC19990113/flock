//! These tests use the real queue and store. Only the native CLI is replaced.
//! The one-shot reply lets the test choose which publication wins the race.
use flock_core::{
    AdapterCapabilities, AdapterDispatchOutcome, AdapterDispatchRequest, AdapterRoutingContext,
    ChatMessage, DeliveryRecord, DeliveryStatus, DispatchPreference, HarnessKind,
    HarnessRuntimeAdapter, PeerEndpoint, PeerPermissions, PeerProfile, Result, RunState,
    SendMessageRequest, SessionFilter, SessionRef, SessionStrategy, TargetRoute, TokenUsage,
    now_unix_secs,
};
use flock_hub::{
    HubState, build_router,
    queue::{
        ChannelSendRequest, run_queue_tick, validate_and_enqueue, validate_and_enqueue_channel,
    },
};
use flock_store::FlockStore;
use futures_util::StreamExt;
use serde_json::Value;
use std::{sync::Arc, time::Duration};
use tokio::{
    sync::{mpsc, oneshot},
    time::timeout,
};
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream, connect_async};
use uuid::Uuid;

const ROOM: &str = "joint-return";
const AUTHOR: &str = "claude";
const SID: &str = "claude-current";
const OTHER: &str = "reviewer";
const HUMAN: &str = "human";
const FINAL: &str = "收到";
const LIMIT: Duration = Duration::from_secs(10);

struct Turn {
    input: AdapterDispatchRequest,
    finish: oneshot::Sender<()>,
}

struct Cli(mpsc::UnboundedSender<Turn>);

#[async_trait::async_trait]
impl HarnessRuntimeAdapter for Cli {
    fn kind(&self) -> HarnessKind {
        HarnessKind::Claude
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
    async fn refresh_session_states(
        &self,
        _: &PeerProfile,
        _: &[String],
    ) -> Result<Vec<SessionRef>> {
        Ok(vec![])
    }
    async fn resolve_auto_session(
        &self,
        _: &PeerProfile,
        _: &AdapterRoutingContext,
    ) -> Result<Option<String>> {
        Ok(None)
    }
    async fn is_session_idle(&self, _: &PeerProfile, _: &str) -> Result<bool> {
        Ok(true)
    }
    async fn dispatch(&self, input: AdapterDispatchRequest) -> Result<AdapterDispatchOutcome> {
        let actual_session_id = if input.is_new_session {
            "fresh".into()
        } else {
            input.session_key.clone()
        };
        let (finish, wait) = oneshot::channel();
        self.0.send(Turn { input, finish }).unwrap();
        timeout(LIMIT, wait).await.unwrap().unwrap();
        Ok(AdapterDispatchOutcome {
            actual_session_id,
            delivered: true,
            channel: "cli".into(),
            defer_reason: None,
            direct_reply: Some(FINAL.into()),
            token_usage: Some(usage()),
        })
    }
}

fn usage() -> TokenUsage {
    TokenUsage {
        input_tokens: 11,
        output_tokens: 2,
        total_tokens: 13,
        ..Default::default()
    }
}

fn existing(id: &str) -> SessionStrategy {
    SessionStrategy::Existing {
        session_id: id.into(),
        fallback_to_new: false,
    }
}

struct Hub {
    state: Arc<HubState>,
    starts: mpsc::UnboundedReceiver<Turn>,
}

impl Hub {
    fn new() -> Self {
        Self::from_store(FlockStore::open_in_memory().unwrap())
    }

    fn from_store(store: FlockStore) -> Self {
        let (tx, starts) = mpsc::unbounded_channel();
        let mut state = HubState::with_tokens(
            store,
            Some(Uuid::new_v4().to_string()),
            Some(Uuid::new_v4().to_string()),
        );
        let cli = Arc::new(Cli(tx));
        Arc::get_mut(&mut state)
            .unwrap()
            .runtime_adapters
            .insert(cli.kind(), cli.clone());
        for (id, session) in [(AUTHOR, SID), (OTHER, "review-1")] {
            state
                .store
                .upsert_peer(&PeerProfile {
                    id: id.into(),
                    display_name: id.into(),
                    aliases: vec![],
                    harness_kind: cli.kind(),
                    capabilities: vec![],
                    description: String::new(),
                    endpoint: PeerEndpoint::Local,
                    permissions: PeerPermissions {
                        debounce_ms: 0,
                        max_retries: 0,
                        dispatch_preference: DispatchPreference::CliOnly,
                        ..Default::default()
                    },
                })
                .unwrap();
            state
                .store
                .upsert_session(&SessionRef {
                    peer_id: id.into(),
                    session_id: session.into(),
                    run_state: RunState::Idle,
                    updated_at: now_unix_secs(),
                    title: None,
                    workspace_path: None,
                    summary: None,
                    stalled: false,
                    busy_since: None,
                })
                .unwrap();
        }
        state.store.ensure_room(Some(ROOM), None).unwrap();
        state
            .store
            .set_room_members(ROOM, &[AUTHOR.into(), OTHER.into()])
            .unwrap();
        Self { state, starts }
    }

    async fn send(
        &self,
        target: &str,
        session_strategy: SessionStrategy,
        text: &str,
        parent: Option<&str>,
    ) -> DeliveryRecord {
        self.send_as(SID, target, session_strategy, text, parent)
            .await
    }

    async fn send_as(
        &self,
        session: &str,
        target: &str,
        session_strategy: SessionStrategy,
        text: &str,
        parent: Option<&str>,
    ) -> DeliveryRecord {
        let human = target == AUTHOR;
        let req = SendMessageRequest {
            room_id: Some(ROOM.into()),
            room_title: None,
            from_peer: Some(if human { HUMAN } else { AUTHOR }.into()),
            from_session: (!human).then(|| session.into()),
            targets: vec![TargetRoute {
                peer_id: target.into(),
                session_strategy,
                model: None,
            }],
            content: text.into(),
            reply_to: parent.map(str::to_owned),
            attachments: None,
        };
        let mut sent = validate_and_enqueue(&self.state, req).await.unwrap();
        assert_eq!(sent.deliveries.len(), 1);
        let d = sent.deliveries.remove(0);
        assert_eq!(d.target_peer, target);
        assert_eq!(d.message_id, sent.message_id);
        if target == HUMAN {
            assert_eq!(d.status, DeliveryStatus::Delivered);
        }
        d
    }

    async fn start(&mut self, d: &DeliveryRecord) -> Turn {
        run_queue_tick(&self.state).await.unwrap();
        let turn = timeout(LIMIT, self.starts.recv()).await.unwrap().unwrap();
        assert_eq!(turn.input.peer.id, AUTHOR);
        assert_eq!(turn.input.room_id, ROOM);
        assert_eq!(turn.input.messages.len(), 1);
        assert_eq!(turn.input.messages[0].id, d.message_id);
        turn
    }

    async fn finish(&mut self, d: &DeliveryRecord, turn: Turn, sid: &str) -> ChatMessage {
        turn.finish.send(()).unwrap();
        let done = timeout(LIMIT, async {
            loop {
                let row = self.state.store.get_delivery(&d.id).unwrap().unwrap();
                if row.status.is_terminal() {
                    break row;
                }
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
        assert_eq!(done.status, DeliveryStatus::Delivered, "{done:?}");
        assert_eq!(done.target_session.as_deref(), Some(sid));
        assert_eq!(done.attempts, 1);
        assert!(
            self.starts.try_recv().is_err(),
            "unexpected second dispatch"
        );
        self.final_for(&d.message_id, sid)
    }

    fn final_for(&self, parent: &str, session: &str) -> ChatMessage {
        let history = self.state.store.list_room_messages(ROOM, 32).unwrap();
        let finals: Vec<_> = history
            .iter()
            .filter(|m| {
                m.from_peer == AUTHOR && m.content == FINAL && m.reply_to.as_deref() == Some(parent)
            })
            .collect();
        assert_eq!(finals.len(), 1, "final for {parent} in {history:?}");
        assert_eq!(finals[0].from_session.as_deref(), Some(session));
        assert_eq!(finals[0].token_usage, Some(usage()));
        finals[0].clone()
    }

    fn assert_human_receipt(&self, d: &DeliveryRecord) {
        let rows = self.state.store.list_deliveries(None, 32).unwrap();
        let receipts: Vec<_> = rows
            .iter()
            .filter(|row| row.message_id == d.message_id)
            .collect();
        assert_eq!(receipts, [d]);
        assert_eq!(d.target_peer, HUMAN);
        assert_eq!(d.status, DeliveryStatus::Delivered);
    }

    async fn explicit_final(&self, parent: &str, content: &str) -> DeliveryRecord {
        let mut req = ChannelSendRequest::from(SendMessageRequest {
            room_id: Some(ROOM.into()),
            room_title: None,
            from_peer: Some(AUTHOR.into()),
            from_session: Some(SID.into()),
            targets: vec![TargetRoute {
                peer_id: HUMAN.into(),
                session_strategy: SessionStrategy::Auto,
                model: None,
            }],
            content: content.into(),
            reply_to: Some(parent.into()),
            attachments: None,
        });
        req.purpose = Some("final".into());
        let mut result = validate_and_enqueue_channel(&self.state, req)
            .await
            .unwrap();
        assert_eq!(result.response.deliveries.len(), 1);
        result.response.deliveries.remove(0)
    }
}

type UiSocket = WebSocketStream<MaybeTlsStream<tokio::net::TcpStream>>;

async fn next_message(ws: &mut UiSocket, kind: &str) -> Value {
    timeout(LIMIT, async {
        loop {
            let event = ws.next().await.unwrap().unwrap();
            if event.is_text() {
                let frame: Value = serde_json::from_str(event.to_text().unwrap()).unwrap();
                if matches!(
                    frame["type"].as_str(),
                    Some("message_created" | "message_updated")
                ) {
                    assert_eq!(frame["type"], kind, "unexpected message event: {frame}");
                }
                if frame["type"] == kind {
                    return frame["payload"].clone();
                }
            }
        }
    })
    .await
    .unwrap()
}

#[tokio::test]
async fn t10_ws_promotes_or_reclassifies_the_original_row_and_refreshes_late_usage_once() {
    let mut h = Hub::new();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let router =
        build_router(h.state.clone()).into_make_service_with_connect_info::<std::net::SocketAddr>();
    let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    let token = h.state.admin_token.as_deref().unwrap();
    let (mut socket, _) = connect_async(format!("ws://{addr}/ws/ui?token={token}"))
        .await
        .unwrap();
    next_message(&mut socket, "snapshot").await;
    for (name, body, first) in [
        ("promote", FINAL, false),
        ("different", "updated", false),
        ("usage", FINAL, true),
    ] {
        let d = h.send(AUTHOR, existing(SID), name, None).await;
        assert_eq!(
            next_message(&mut socket, "message_created").await["id"],
            d.message_id
        );
        let turn = h.start(&d).await;
        let tool = if first {
            let tool = h.explicit_final(&d.message_id, body).await;
            let frame = next_message(&mut socket, "message_created").await;
            assert_eq!(frame["purpose"], "final");
            assert_eq!(frame["id"], tool.message_id);
            assert!(frame["token_usage"].is_null());
            Some(tool)
        } else {
            None
        };
        let native = h.finish(&d, turn, SID).await;
        let frame = next_message(
            &mut socket,
            if first {
                "message_updated"
            } else {
                "message_created"
            },
        )
        .await;
        assert_eq!(frame["id"], native.id);
        assert_eq!(frame["channel_id"], "main");
        assert_eq!(frame["turn_id"], d.id);
        assert_eq!(frame["request_id"], d.message_id);
        assert_eq!(frame["token_usage"]["total_tokens"], 13);
        assert_eq!(frame["purpose"], if first { "final" } else { "answer" });
        let tool = match tool {
            Some(tool) => tool,
            None => {
                let tool = h.explicit_final(&d.message_id, body).await;
                let amended = next_message(&mut socket, "message_updated").await;
                assert_eq!(amended["id"], native.id);
                assert_eq!(amended["token_usage"]["total_tokens"], 13);
                assert_eq!(
                    amended["purpose"],
                    if body == FINAL { "final" } else { "message" }
                );
                if body != FINAL {
                    let final_frame = next_message(&mut socket, "message_created").await;
                    assert_eq!(final_frame["id"], tool.message_id);
                    assert_eq!(final_frame["purpose"], "final");
                    assert_eq!(final_frame["content"], body);
                }
                tool
            }
        };
        assert_eq!(tool.message_id == native.id, body == FINAL);
        h.assert_human_receipt(&tool);
        assert_eq!(h.explicit_final(&d.message_id, body).await, tool);
    }
    // A fourth message is a deterministic fence for any redundant broadcasts.
    let fence = h.send(AUTHOR, existing(SID), "fence", None).await;
    assert_eq!(
        next_message(&mut socket, "message_created").await["id"],
        fence.message_id
    );
    socket.close(None).await.unwrap();
    server.abort();
    let _ = server.await;
}

#[tokio::test]
async fn t05_confirmed_existing_session_cannot_move_the_request_to_another_workspace() {
    use axum::{
        Extension, Json,
        extract::{Path, State},
    };
    use flock_hub::{
        auth::AuthRole, room_policy::resolve_human_channel, routes::post_human_channel_message,
    };

    let mut h = Hub::new();
    let project = tempfile::tempdir().unwrap();
    let other = tempfile::tempdir().unwrap();
    let mut session = h.state.store.get_session(AUTHOR, SID).unwrap().unwrap();
    session.workspace_path = Some(project.path().display().to_string());
    h.state.store.upsert_session(&session).unwrap();
    let mut draft = serde_json::from_value(serde_json::json!({
        "op_id":"pin-existing", "content":"inspect", "targets":[AUTHOR],
        "routes":[{"peer_id":AUTHOR, "session_strategy":existing(SID)}]
    }))
    .unwrap();
    let preview = resolve_human_channel(&h.state, ROOM, &draft).await.unwrap();
    assert_eq!(preview.workspaces[AUTHOR], session.workspace_path);
    draft.preview_fingerprint = Some(preview.plan.fingerprint);
    let Json(sent) = post_human_channel_message(
        Path(ROOM.into()),
        State(h.state.clone()),
        Extension(AuthRole::Admin),
        Default::default(),
        Json(draft),
    )
    .await
    .unwrap_or_else(|error| panic!("{}", error.0));
    let id = sent["deliveries"][0]["id"].as_str().unwrap();
    session.workspace_path = Some(other.path().display().to_string());
    h.state.store.upsert_session(&session).unwrap();
    run_queue_tick(&h.state).await.unwrap();
    let waiting = h.state.store.get_delivery(id).unwrap().unwrap();
    assert_eq!(waiting.status, DeliveryStatus::WaitingIdle);
    assert!(
        waiting
            .wait_reason
            .as_deref()
            .unwrap()
            .contains("workspace")
    );
    assert_eq!(waiting.attempts, 0);
    assert!(h.starts.try_recv().is_err());
    session.workspace_path = Some(project.path().display().to_string());
    h.state.store.upsert_session(&session).unwrap();
    let turn = h.start(&waiting).await;
    assert_eq!(turn.input.session_key, SID);
    assert_eq!(turn.input.caller_workspace, session.workspace_path);
    h.finish(&waiting, turn, SID).await;
}

#[tokio::test]
async fn t05_confirmed_project_is_pinned_across_queue_delay_or_disappearance() {
    use axum::{
        Extension, Json,
        extract::{Path, State},
    };
    use flock_hub::{
        auth::AuthRole, room_policy::resolve_human_channel, routes::post_human_channel_message,
    };

    for remove in [false, true] {
        let mut h = Hub::new();
        let room = tempfile::tempdir().unwrap();
        let later = tempfile::tempdir().unwrap();
        let confirmed = room.path().display().to_string();
        h.state
            .store
            .set_room_workspace(ROOM, Some(&confirmed), None)
            .unwrap();
        let mut draft = serde_json::from_value(serde_json::json!({
            "op_id":"confirm-workspace", "content":"inspect", "targets":[AUTHOR],
        }))
        .unwrap();
        let preview = resolve_human_channel(&h.state, ROOM, &draft).await.unwrap();
        assert_eq!(preview.workspaces[AUTHOR].as_ref(), Some(&confirmed));
        draft.preview_fingerprint = Some(preview.plan.fingerprint);
        let Json(sent) = post_human_channel_message(
            Path(ROOM.into()),
            State(h.state.clone()),
            Extension(AuthRole::Admin),
            Default::default(),
            Json(draft),
        )
        .await
        .unwrap_or_else(|error| panic!("{}", error.0));
        let id = sent["deliveries"][0]["id"].as_str().unwrap();
        let d = h.state.store.get_delivery(id).unwrap().unwrap();
        h.state
            .store
            .set_room_workspace(ROOM, later.path().to_str(), None)
            .unwrap();
        if remove {
            room.close().unwrap();
            run_queue_tick(&h.state).await.unwrap();
            timeout(LIMIT, async {
                loop {
                    assert!(
                        h.starts.try_recv().is_err(),
                        "must not fall back to the later checkout"
                    );
                    let current = h.state.store.get_delivery(id).unwrap().unwrap();
                    if current.status == DeliveryStatus::Failed {
                        assert!(current.last_error.as_deref().unwrap().contains("workspace"));
                        break;
                    }
                    tokio::task::yield_now().await;
                }
            })
            .await
            .unwrap();
        } else {
            let turn = h.start(&d).await;
            assert_eq!(turn.input.caller_workspace.as_ref(), Some(&confirmed));
            assert_eq!(
                turn.input.strategy,
                SessionStrategy::New {
                    title: None,
                    cwd: Some(confirmed)
                }
            );
            h.finish(&d, turn, "fresh").await;
        }
    }
}

#[tokio::test]
async fn t05_auto_push_retains_the_published_project_when_the_room_moves() {
    let mut h = Hub::new();
    let first = tempfile::tempdir().unwrap();
    let later = tempfile::tempdir().unwrap();
    h.state
        .store
        .set_room_workspace(ROOM, first.path().to_str(), None)
        .unwrap();
    let d = h
        .send(OTHER, SessionStrategy::Auto, "only the first project", None)
        .await;
    assert!(d.target_session.is_none());
    h.state
        .store
        .set_room_workspace(ROOM, later.path().to_str(), None)
        .unwrap();
    run_queue_tick(&h.state).await.unwrap();
    let turn = timeout(LIMIT, h.starts.recv()).await.unwrap().unwrap();
    assert_eq!(turn.input.messages[0].id, d.message_id);
    assert!(turn.input.is_new_session);
    assert_eq!(
        turn.input.caller_workspace.as_deref(),
        first.path().to_str()
    );
    turn.finish.send(()).unwrap();
}

#[tokio::test]
async fn t05_legacy_broadcast_checks_the_project_before_reusing_a_session() {
    for move_session in [false, true] {
        let mut h = Hub::new();
        let first = tempfile::tempdir().unwrap();
        let later = tempfile::tempdir().unwrap();
        h.state
            .store
            .set_room_members(ROOM, &[AUTHOR.into()])
            .unwrap();
        let mut session = h.state.store.get_session(AUTHOR, SID).unwrap().unwrap();
        session.workspace_path = Some(first.path().display().to_string());
        h.state.store.upsert_session(&session).unwrap();
        h.state
            .store
            .set_room_workspace(ROOM, first.path().to_str(), None)
            .unwrap();
        h.send(HUMAN, SessionStrategy::Auto, "earlier work", None)
            .await;
        let broadcast = |content: &str| SendMessageRequest {
            room_id: Some(ROOM.into()),
            room_title: None,
            from_peer: None,
            from_session: None,
            targets: vec![],
            content: content.into(),
            reply_to: None,
            attachments: None,
        };
        let before = validate_and_enqueue(&h.state, broadcast("same project"))
            .await
            .unwrap();
        assert_eq!(before.deliveries[0].target_session.as_deref(), Some(SID));
        let turn = h.start(&before.deliveries[0]).await;
        h.finish(&before.deliveries[0], turn, SID).await;
        let expected = if move_session {
            session.workspace_path = Some(later.path().display().to_string());
            h.state.store.upsert_session(&session).unwrap();
            first.path()
        } else {
            h.state
                .store
                .set_room_workspace(ROOM, later.path().to_str(), None)
                .unwrap();
            later.path()
        };
        let after = validate_and_enqueue(&h.state, broadcast("review only this checkout"))
            .await
            .unwrap();
        assert_eq!(after.deliveries.len(), 1);
        let turn = h.start(&after.deliveries[0]).await;
        assert_eq!(turn.input.caller_workspace.as_deref(), expected.to_str());
        assert!(turn.input.is_new_session);
        h.finish(&after.deliveries[0], turn, "fresh").await;
    }
}

#[tokio::test]
async fn t04_queued_model_does_not_follow_later_room_changes() {
    for original in [None, Some("selected")] {
        let mut h = Hub::new();
        if let Some(model) = original {
            h.state
                .store
                .set_room_peer_models(ROOM, &[(AUTHOR.to_owned(), model.to_owned())].into())
                .unwrap();
        }
        let d = h
            .send(AUTHOR, existing(SID), "use the current model", None)
            .await;
        h.state
            .store
            .set_room_peer_models(ROOM, &[(AUTHOR.to_owned(), "later".to_owned())].into())
            .unwrap();
        let turn = h.start(&d).await;
        assert_eq!(turn.input.model.as_deref(), original);
        h.finish(&d, turn, SID).await;
    }
}

#[tokio::test]
async fn t13_supplement_rechecks_the_original_session_project_and_model() {
    use flock_hub::room_policy::resolve_human_channel;

    let h = Hub::new();
    let first = tempfile::tempdir().unwrap();
    let other = tempfile::tempdir().unwrap();
    let mut session = h.state.store.get_session(AUTHOR, SID).unwrap().unwrap();
    session.workspace_path = Some(first.path().display().to_string());
    h.state.store.upsert_session(&session).unwrap();
    let d = h.send(AUTHOR, existing(SID), "inspect here", None).await;
    let draft = serde_json::from_value(serde_json::json!({
        "op_id":"supplement-project", "content":"include tests", "supplement_request_id":d.message_id,
    })).unwrap();
    session.workspace_path = Some(other.path().display().to_string());
    h.state.store.upsert_session(&session).unwrap();
    assert!(matches!(
        resolve_human_channel(&h.state, ROOM, &draft).await,
        Err(flock_core::FlockError::Conflict(_))
    ));
    session.workspace_path = Some(first.path().display().to_string());
    h.state.store.upsert_session(&session).unwrap();
    h.state
        .store
        .set_room_peer_models(ROOM, &[(AUTHOR.to_owned(), "later".to_owned())].into())
        .unwrap();
    let preview = resolve_human_channel(&h.state, ROOM, &draft).await.unwrap();
    assert_eq!(preview.workspaces[AUTHOR], session.workspace_path);
    assert_eq!(preview.plan.targets[0].model, d.model);
    let mut draft = draft;
    draft.preview_fingerprint = Some(preview.plan.fingerprint);
    let axum::Json(response) = flock_hub::routes::post_human_channel_message(
        axum::extract::Path(ROOM.into()),
        axum::extract::State(h.state.clone()),
        axum::Extension(flock_hub::auth::AuthRole::Admin),
        Default::default(),
        axum::Json(draft),
    )
    .await
    .unwrap_or_else(|error| panic!("{}", error.0));
    let id = response["deliveries"][0]["id"].as_str().unwrap();
    let stored = h.state.store.get_delivery(id).unwrap().unwrap();
    assert_eq!(stored.target_session, d.target_session);
    assert_eq!(stored.model, d.model);
    assert_eq!(
        h.state.store.delivery_workspace(&stored).unwrap(),
        session.workspace_path
    );
}

#[tokio::test]
async fn t05_rebind_skips_stale_history_but_a_direct_reply_returns_to_its_author() {
    let mut h = Hub::new();
    let current = tempfile::tempdir().unwrap();
    let prior = tempfile::tempdir().unwrap();
    let mut session = h.state.store.get_session(AUTHOR, SID).unwrap().unwrap();
    session.workspace_path = Some(prior.path().display().to_string());
    h.state.store.upsert_session(&session).unwrap();
    h.state
        .store
        .set_room_workspace(ROOM, prior.path().to_str(), None)
        .unwrap();
    let parent = h
        .send(HUMAN, SessionStrategy::Auto, "earlier review", None)
        .await;
    h.state
        .store
        .set_room_workspace(ROOM, current.path().to_str(), None)
        .unwrap();

    let fresh = h
        .send(AUTHOR, SessionStrategy::Auto, "new review", None)
        .await;
    assert!(fresh.target_session.is_none());
    let turn = h.start(&fresh).await;
    assert!(turn.input.is_new_session);
    assert_eq!(
        turn.input.caller_workspace.as_deref(),
        current.path().to_str()
    );
    h.finish(&fresh, turn, "fresh").await;

    let followup = h
        .send(
            AUTHOR,
            SessionStrategy::Auto,
            "explain",
            Some(&parent.message_id),
        )
        .await;
    assert_eq!(followup.target_session.as_deref(), Some(SID));
    let turn = h.start(&followup).await;
    assert_eq!(turn.input.session_key, SID);
    assert_eq!(
        turn.input.caller_workspace.as_deref(),
        prior.path().to_str()
    );
    h.finish(&followup, turn, SID).await;
}

#[tokio::test]
async fn t05_auto_uses_project_directory_when_the_caller_has_another_checkout() {
    let mut h = Hub::new();
    let room = tempfile::tempdir().unwrap();
    let caller = tempfile::tempdir().unwrap();
    let mut session = h.state.store.get_session(AUTHOR, SID).unwrap().unwrap();
    session.workspace_path = Some(caller.path().display().to_string());
    h.state.store.upsert_session(&session).unwrap();
    h.state
        .store
        .set_room_workspace(ROOM, room.path().to_str(), None)
        .unwrap();
    let d = h
        .send(OTHER, SessionStrategy::Auto, "review this project", None)
        .await;
    run_queue_tick(&h.state).await.unwrap();
    let turn = timeout(LIMIT, h.starts.recv()).await.unwrap().unwrap();
    assert_eq!(turn.input.messages[0].id, d.message_id);
    assert!(turn.input.is_new_session);
    assert_eq!(turn.input.caller_workspace.as_deref(), room.path().to_str());
    turn.finish.send(()).unwrap();
}

#[tokio::test]
async fn t05_new_with_cwd_overrides_resumable_parent() {
    let mut h = Hub::new();
    let parent = h
        .send(HUMAN, SessionStrategy::Auto, "old thread", None)
        .await;
    let dir = tempfile::tempdir().unwrap();
    let strategy = SessionStrategy::New {
        title: None,
        cwd: Some(dir.path().to_str().unwrap().into()),
    };
    let d = h
        .send(
            AUTHOR,
            strategy.clone(),
            "work here",
            Some(&parent.message_id),
        )
        .await;
    assert_eq!(d.session_strategy, strategy);
    assert_eq!(d.target_session, None);
    let turn = h.start(&d).await;
    assert!(turn.input.is_new_session);
    assert_eq!(turn.input.strategy, strategy);
    assert_eq!(turn.input.messages[0].reply_to, Some(parent.message_id));
    h.finish(&d, turn, "fresh").await;
}

#[tokio::test]
async fn t05_auto_still_resumes_the_exact_parent() {
    let mut h = Hub::new();
    let parent = h
        .send(HUMAN, SessionStrategy::Auto, "old thread", None)
        .await;
    let d = h
        .send(
            AUTHOR,
            SessionStrategy::Auto,
            "continue",
            Some(&parent.message_id),
        )
        .await;
    assert_eq!(d.target_session.as_deref(), Some(SID));
    let turn = h.start(&d).await;
    assert!(!turn.input.is_new_session);
    assert_eq!(turn.input.session_key, SID);
    h.finish(&d, turn, SID).await;
}

async fn intermediate(target: &str, text: &str, linked: bool) {
    let mut h = Hub::new();
    let d = h.send(AUTHOR, existing(SID), "summarize", None).await;
    let turn = h.start(&d).await;
    let parent = linked.then_some(d.message_id.as_str());
    let strategy = if target == HUMAN {
        SessionStrategy::Auto
    } else {
        existing("review-1")
    };
    let mid = h.send(target, strategy, text, parent).await;
    let answer = h.finish(&d, turn, SID).await;
    assert_ne!(answer.id, mid.message_id);
    let saved = h.state.store.get_message(&mid.message_id).unwrap().unwrap();
    assert_eq!(saved.content, text);
    assert_eq!(saved.reply_to.as_deref(), parent);
    assert_eq!(saved.from_session.as_deref(), Some(SID));
    assert!(saved.token_usage.is_none());
}

#[tokio::test]
async fn t10_progress_to_human_preserves_native_answer() {
    intermediate(HUMAN, "halfway through the review", true).await;
}

#[tokio::test]
async fn t10_question_to_peer_preserves_native_answer() {
    intermediate(OTHER, "can you review?", true).await;
}

#[tokio::test]
async fn t10_unlinked_post_preserves_native_answer() {
    intermediate(HUMAN, "unrelated announcement", false).await;
}

#[tokio::test]
async fn t10_explicit_first_deduplicates_only_within_each_request() {
    let mut h = Hub::new();
    let mut answers = Vec::new();
    for task in ["inspect A", "inspect B"] {
        let d = h.send(AUTHOR, existing(SID), task, None).await;
        let turn = h.start(&d).await;
        let explicit = h
            .send(HUMAN, SessionStrategy::Auto, FINAL, Some(&d.message_id))
            .await;
        let answer = h.finish(&d, turn, SID).await;
        assert_eq!(answer.id, explicit.message_id);
        h.assert_human_receipt(&explicit);
        answers.push(answer);
    }
    assert_ne!(answers[0].reply_to, answers[1].reply_to);
    assert_ne!(answers[0].id, answers[1].id);
}

#[tokio::test]
async fn t10_native_first_late_explicit_returns_the_same_result() {
    let mut h = Hub::new();
    let d = h.send(AUTHOR, existing(SID), "inspect", None).await;
    let turn = h.start(&d).await;
    let native = h.finish(&d, turn, SID).await;
    let explicit = h
        .send(HUMAN, SessionStrategy::Auto, FINAL, Some(&d.message_id))
        .await;
    assert_eq!(explicit.message_id, native.id);
    assert_eq!(h.final_for(&d.message_id, SID), native);
    h.assert_human_receipt(&explicit);
}

#[tokio::test]
async fn t10_new_session_known_only_at_completion_matches_tool_in_both_orders() {
    for explicit_first in [false, true] {
        let mut h = Hub::new();
        let dir = tempfile::tempdir().unwrap();
        let d = h
            .send(
                AUTHOR,
                SessionStrategy::New {
                    title: None,
                    cwd: Some(dir.path().to_str().unwrap().into()),
                },
                "inspect",
                None,
            )
            .await;
        let turn = h.start(&d).await;
        assert!(turn.input.is_new_session);
        let tool = if explicit_first {
            Some(
                h.send_as(
                    "fresh",
                    HUMAN,
                    SessionStrategy::Auto,
                    FINAL,
                    Some(&d.message_id),
                )
                .await,
            )
        } else {
            None
        };
        let native = h.finish(&d, turn, "fresh").await;
        let tool = match tool {
            Some(row) => row,
            None => {
                h.send_as(
                    "fresh",
                    HUMAN,
                    SessionStrategy::Auto,
                    FINAL,
                    Some(&d.message_id),
                )
                .await
            }
        };
        assert_eq!(
            tool.message_id, native.id,
            "explicit_first={explicit_first}"
        );
        assert_eq!(h.final_for(&d.message_id, "fresh").id, native.id);
        h.assert_human_receipt(&tool);
    }
}

#[tokio::test]
async fn t10_native_insert_failure_reopens_and_publishes_without_rerunning_adapter() {
    let dir = tempfile::tempdir().unwrap();
    let store = FlockStore::open(dir.path()).unwrap();
    let mut hub = Hub::from_store(store);
    let db = flock_store::database::status(dir.path())
        .unwrap()
        .location
        .path;
    let db = rusqlite::Connection::open(db).unwrap();
    let d = hub.send(AUTHOR, existing(SID), "commit once", None).await;
    let turn = hub.start(&d).await;
    db.execute_batch(
        "CREATE TRIGGER fail_native BEFORE INSERT ON messages
        WHEN NEW.from_peer='claude' BEGIN SELECT RAISE(ABORT,'injected result failure'); END;",
    )
    .unwrap();
    turn.finish.send(()).unwrap();
    timeout(LIMIT, async {
        loop {
            let row = hub.state.store.get_delivery(&d.id).unwrap().unwrap();
            if row.status == DeliveryStatus::Delivered {
                break;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    assert_eq!(
        hub.state.store.list_room_messages(ROOM, 10).unwrap().len(),
        1
    );
    assert_eq!(
        hub.state
            .store
            .pending_room_replies(i64::MAX)
            .unwrap()
            .len(),
        1
    );
    assert!(hub.starts.try_recv().is_err());
    db.execute_batch("DROP TRIGGER fail_native;").unwrap();
    drop(db);
    drop(hub);
    let mut reopened = Hub::from_store(FlockStore::open(dir.path()).unwrap());
    reopened.state.store.recover_deliveries_on_boot().unwrap();
    let (a, b) = tokio::join!(
        run_queue_tick(&reopened.state),
        run_queue_tick(&reopened.state)
    );
    a.unwrap();
    b.unwrap();
    run_queue_tick(&reopened.state).await.unwrap();
    assert!(
        reopened
            .state
            .store
            .pending_room_replies(i64::MAX)
            .unwrap()
            .is_empty()
    );
    let answer = reopened.final_for(&d.message_id, SID);
    let receipts = reopened
        .state
        .store
        .list_deliveries_for_message(&answer.id)
        .unwrap();
    assert_eq!(receipts.len(), 1);
    reopened.assert_human_receipt(&receipts[0]);
    assert_eq!(
        reopened
            .state
            .store
            .get_delivery(&d.id)
            .unwrap()
            .unwrap()
            .attempts,
        1
    );
    assert!(reopened.starts.try_recv().is_err());
}
