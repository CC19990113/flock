//! Exercise the real Store and Hub with an adapter that acknowledges only
//! when the test releases a specific call. No sleeps determine race outcomes.
use flock_core::{
    AdapterCapabilities, AdapterDispatchOutcome, AdapterDispatchRequest, AdapterRoutingContext,
    ChatMessage, DeliveryRecord, DeliveryStatus, DispatchPreference, FlockError, HarnessKind,
    HarnessRuntimeAdapter, PeerEndpoint, PeerPermissions, PeerProfile, Result, SendMessageRequest,
    SessionFilter, SessionRef, SessionStrategy, TargetRoute, now_unix_ms,
};
use flock_hub::{
    HubState,
    queue::{ChannelSendRequest, run_queue_tick, validate_and_enqueue_channel},
};
use flock_store::{
    AWAITING_DISPATCH_START, DISPATCH_RESULT_UNKNOWN, FlockStore, LOCAL_PULL_PENDING,
    LOCAL_PULL_TAKEN,
};
use futures_util::FutureExt;
use std::{path::Path, sync::Arc, time::Duration};
use tokio::{
    sync::{mpsc, oneshot},
    time::timeout,
};

const LIMIT: Duration = Duration::from_secs(10);

struct Call {
    input: AdapterDispatchRequest,
    release: oneshot::Sender<Result<Option<String>>>,
}

struct Runtime(mpsc::UnboundedSender<Call>);

#[async_trait::async_trait]
impl HarnessRuntimeAdapter for Runtime {
    fn kind(&self) -> HarnessKind {
        HarnessKind::ChatGpt
    }

    fn capabilities(&self) -> AdapterCapabilities {
        AdapterCapabilities::default()
    }

    async fn is_online(&self, _: &PeerProfile) -> bool {
        true
    }

    async fn can_push_inbound(&self, peer: &PeerProfile) -> bool {
        peer.id != "reader"
    }

    async fn list_sessions(&self, _: &PeerProfile, _: &SessionFilter) -> Result<Vec<SessionRef>> {
        Ok(vec![])
    }

    async fn resolve_auto_session(
        &self,
        _: &PeerProfile,
        _: &AdapterRoutingContext,
    ) -> Result<Option<String>> {
        Ok(None)
    }

    async fn refresh_session_states(
        &self,
        _: &PeerProfile,
        _: &[String],
    ) -> Result<Vec<SessionRef>> {
        Ok(vec![])
    }

    async fn can_resume_session(&self, _: &PeerProfile, _: &str) -> bool {
        true
    }

    // A stale external idle signal must never override the live dispatch.
    async fn is_session_idle(&self, _: &PeerProfile, _: &str) -> Result<bool> {
        Ok(true)
    }

    async fn dispatch(&self, input: AdapterDispatchRequest) -> Result<AdapterDispatchOutcome> {
        let actual_session_id = if input.is_new_session {
            "discovered".to_owned()
        } else {
            input.session_key.clone()
        };
        let (release, result) = oneshot::channel();
        self.0.send(Call { input, release }).unwrap();
        Ok(AdapterDispatchOutcome {
            actual_session_id,
            delivered: true,
            channel: "app".into(),
            defer_reason: None,
            direct_reply: timeout(LIMIT, result).await.unwrap().unwrap()?,
            token_usage: None,
        })
    }
}

struct Hub {
    state: Arc<HubState>,
    starts: mpsc::UnboundedReceiver<Call>,
}

fn existing(sid: &str) -> SessionStrategy {
    SessionStrategy::Existing {
        session_id: sid.into(),
        fallback_to_new: false,
    }
}

impl Hub {
    fn open(dir: &Path) -> Self {
        let mut state = HubState::new(FlockStore::open(dir).unwrap());
        let (events, starts) = mpsc::unbounded_channel();
        Arc::get_mut(&mut state)
            .unwrap()
            .runtime_adapters
            .insert(HarnessKind::ChatGpt, Arc::new(Runtime(events)));
        Self { state, starts }
    }

    fn seed(dir: &Path, debounce_ms: u64) -> Self {
        let hub = Self::open(dir);
        for peer in ["worker", "reader"] {
            hub.state
                .store
                .upsert_peer(&PeerProfile {
                    id: peer.into(),
                    display_name: peer.into(),
                    aliases: vec![],
                    harness_kind: HarnessKind::ChatGpt,
                    capabilities: vec![],
                    description: String::new(),
                    endpoint: PeerEndpoint::Local,
                    permissions: PeerPermissions {
                        debounce_ms,
                        max_retries: 3,
                        retry_backoff_ms: 0,
                        dispatch_preference: if peer == "reader" {
                            DispatchPreference::AppFirst
                        } else {
                            DispatchPreference::CliOnly
                        },
                        ..Default::default()
                    },
                })
                .unwrap();
        }
        for room in ["R", "S"] {
            let cwd = dir.join(room);
            std::fs::create_dir(&cwd).unwrap();
            let store = &hub.state.store;
            store.ensure_room(Some(room), None).unwrap();
            store
                .set_room_members(room, &["worker".into(), "reader".into()])
                .unwrap();
            store.set_room_workspace(room, cwd.to_str(), None).unwrap();
        }
        hub
    }

    async fn work(&self, room: &str, body: &str, strategy: SessionStrategy) -> DeliveryRecord {
        self.send(room, body, "worker", strategy, false, None).await
    }

    async fn send(
        &self,
        room: &str,
        body: &str,
        peer: &str,
        strategy: SessionStrategy,
        subset: bool,
        model: Option<&str>,
    ) -> DeliveryRecord {
        let mut req = ChannelSendRequest::from(SendMessageRequest {
            room_id: Some(room.into()),
            room_title: None,
            from_peer: Some("human".into()),
            from_session: None,
            targets: vec![TargetRoute {
                peer_id: peer.into(),
                session_strategy: strategy,
                model: model.map(str::to_owned),
            }],
            content: body.into(),
            reply_to: None,
            attachments: None,
        });
        if subset {
            req.channel_peers = Some(vec!["reader".into(), "worker".into()]);
        }
        let mut sent = validate_and_enqueue_channel(&self.state, req)
            .await
            .unwrap();
        assert_eq!(sent.response.deliveries.len(), 1);
        assert_eq!(sent.channel_id != "main", subset);
        sent.response.deliveries.remove(0)
    }

    fn row(&self, d: &DeliveryRecord) -> DeliveryRecord {
        self.state.store.get_delivery(&d.id).unwrap().unwrap()
    }

    async fn until(&self, d: &DeliveryRecord, status: DeliveryStatus) -> DeliveryRecord {
        timeout(LIMIT, async {
            loop {
                let row = self.row(d);
                if row.status == status {
                    return row;
                }
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap_or_else(|_| panic!("expected {status}, got {:?}", self.row(d)))
    }

    async fn tick(&self) {
        timeout(LIMIT, run_queue_tick(&self.state))
            .await
            .unwrap()
            .unwrap();
    }

    async fn started(&mut self, d: &DeliveryRecord) -> Call {
        let call = timeout(LIMIT, self.starts.recv()).await.unwrap().unwrap();
        assert_eq!(call.input.messages.len(), 1);
        assert_eq!(call.input.messages[0].id, d.message_id);
        let row = self.row(d);
        assert_eq!(row.status, DeliveryStatus::Dispatched);
        assert!(row.wait_reason.is_none());
        assert_eq!(row.attempts, 1);
        call
    }

    fn no_start(&mut self) {
        assert!(matches!(
            self.starts.try_recv(),
            Err(mpsc::error::TryRecvError::Empty)
        ));
    }

    fn pull(&self, session: &str) -> Vec<ChatMessage> {
        self.state
            .hub_inbox
            .wait_peer_inbox_for_session("reader", session, 10)
            .now_or_never()
            .map(|r| r.messages)
            .unwrap_or_default()
    }
}

#[tokio::test]
async fn t04_same_millisecond_requests_keep_deadlines_models_workspaces_and_parents() {
    let dir = tempfile::tempdir().unwrap();
    let mut hub = Hub::seed(dir.path(), 60_000);
    let mut inputs = vec![];
    for (room, body, subset, model) in [
        ("R", "main first", false, "model-x"),
        ("R", "main second", false, "model-x"),
        ("R", "subset", true, "model-y"),
        ("S", "elsewhere", false, "model-z"),
    ] {
        let d = hub
            .send(room, body, "worker", existing("C2"), subset, Some(model))
            .await;
        inputs.push((d, body, model));
    }
    // Both message and delivery ordering must survive timestamp ties.
    let db = rusqlite::Connection::open(dir.path().join("flock.db")).unwrap();
    let timestamp = now_unix_ms() - 20;
    for table in ["messages", "deliveries"] {
        assert_eq!(
            db.execute(&format!("UPDATE {table} SET created_at=?1"), [timestamp])
                .unwrap(),
            4
        );
    }
    hub.tick().await;
    let expire = |hub: &Hub, d: &DeliveryRecord| {
        let row = hub.row(d);
        assert_eq!(row.status, DeliveryStatus::Debouncing);
        let next = DeliveryRecord {
            debounce_until: Some(timestamp),
            ..row.clone()
        };
        hub.state
            .store
            .update_delivery_if_current(&row, &next, true)
            .unwrap()
            .unwrap();
    };
    expire(&hub, &inputs[0].0);
    let pending = hub.row(&inputs[1].0);
    tokio::join!(hub.tick(), hub.tick());
    let first = hub.started(&inputs[0].0).await;
    assert_eq!(
        hub.row(&inputs[1].0),
        pending,
        "a later request must keep its own deadline"
    );
    for (d, _, _) in &inputs[1..] {
        expire(&hub, d);
    }
    hub.tick().await;
    hub.no_start();
    for (d, _, _) in &inputs[1..] {
        assert_eq!(hub.row(d).status, DeliveryStatus::Debouncing);
    }
    let mut first = Some(first);
    for (i, (d, body, model)) in inputs.iter().enumerate() {
        if i == 1 {
            hub.tick().await;
        }
        let call = match first.take() {
            Some(first) => first,
            None => hub.started(d).await,
        };
        let channel = hub
            .state
            .store
            .message_channel_id(&d.room_id, &d.message_id)
            .unwrap()
            .unwrap();
        assert_eq!(call.input.session_key, "C2");
        assert_eq!(call.input.room_id, d.room_id);
        assert_eq!(call.input.model.as_deref(), Some(*model));
        assert_eq!(
            call.input.caller_workspace.as_deref(),
            dir.path().join(&d.room_id).to_str()
        );
        let prompt = &call.input.messages[0];
        assert_eq!(prompt.created_at, timestamp);
        assert!(
            prompt
                .content
                .starts_with(&format!("[Flock room={} channel_id={channel} ", d.room_id))
        );
        assert_eq!(prompt.content.split_once('\n').unwrap().1, *body);
        hub.tick().await;
        hub.no_start();
        let answer = format!("answer {body}");
        call.release.send(Ok(Some(answer.clone()))).unwrap();
        assert_eq!(hub.until(d, DeliveryStatus::Delivered).await.attempts, 1);
        let replies = hub
            .state
            .store
            .list_room_messages_in_channel(&d.room_id, &channel, 20)
            .unwrap();
        let replies: Vec<_> = replies
            .iter()
            .filter(|m| m.reply_to.as_ref() == Some(&d.message_id))
            .collect();
        assert_eq!(replies.len(), 1);
        assert_eq!(replies[0].content, answer);
        assert_eq!(replies[0].from_session.as_deref(), Some("C2"));
    }
    let after = hub
        .state
        .hub_inbox
        .wait_room_messages_in_channel(
            &hub.state.store,
            "R",
            "main",
            None,
            None,
            Some(&inputs[0].0.message_id),
            1,
        )
        .await
        .unwrap();
    assert_eq!(after.messages.len(), 3);
    assert_eq!(after.messages[0].id, inputs[1].0.message_id);
    assert_eq!(
        after.messages[1].reply_to.as_ref(),
        Some(&inputs[0].0.message_id)
    );
    assert_eq!(
        after.messages[2].reply_to.as_ref(),
        Some(&inputs[1].0.message_id)
    );
    hub.no_start();
}

#[tokio::test]
async fn t08_pull_keeps_bound_session_across_both_pause_orders_and_reboot() {
    for room_first in [true, false] {
        let dir = tempfile::tempdir().unwrap();
        let mut hub = Hub::seed(dir.path(), 0);
        let pause = |hub: &Hub, room: bool, paused: bool| {
            if room {
                hub.state.store.set_room_paused("R", paused).unwrap();
            } else {
                hub.state.store.set_global_paused(paused).unwrap();
            }
        };
        let mut rows = vec![];
        for (i, text) in ["before", "during", "both"].into_iter().enumerate() {
            if i > 0 {
                pause(&hub, (i == 1) == room_first, true);
            }
            rows.push(
                hub.send("R", text, "reader", existing("C2"), false, None)
                    .await,
            );
        }
        hub.tick().await;
        assert!(hub.pull("C2").is_empty());
        hub.no_start();
        drop(hub);
        let mut hub = Hub::open(dir.path());
        hub.state.store.recover_deliveries_on_boot().unwrap();
        pause(&hub, room_first, false);
        hub.tick().await;
        assert!(hub.pull("C2").is_empty());
        for d in &rows {
            let row = hub.row(d);
            assert_eq!(row.status, DeliveryStatus::WaitingIdle);
            assert_eq!(row.attempts, 0);
            assert!(row.delivered_at.is_none());
        }
        pause(&hub, !room_first, false);
        hub.tick().await;
        for d in &rows {
            assert_eq!(hub.row(d).wait_reason.as_deref(), Some(LOCAL_PULL_PENDING));
        }
        assert!(hub.pull("C1").is_empty());
        assert!(hub.pull("").is_empty());
        let messages = hub.pull("C2");
        assert_eq!(messages.len(), 3);
        for (message, d) in messages.iter().zip(&rows) {
            assert_eq!(message.id, d.message_id);
            let row = hub.row(d);
            assert_eq!(row.wait_reason.as_deref(), Some(LOCAL_PULL_TAKEN));
            assert_eq!(row.attempts, 1);
            assert_eq!(row.target_session.as_deref(), Some("C2"));
        }
        hub.tick().await;
        assert!(hub.pull("C2").is_empty());
        hub.no_start();
    }
}

#[tokio::test]
async fn t09_pause_cancel_and_stop_between_reservation_and_runtime_receipt() {
    for fail in [true, false] {
        let dir = tempfile::tempdir().unwrap();
        let mut hub = Hub::seed(dir.path(), 0);
        let active = hub.work("R", "running", existing("C2")).await;
        let cancelled = hub.work("R", "cancel", existing("C2")).await;
        let held = hub.work("R", "resume", existing("C2")).await;
        let other = hub.work("S", "other room", existing("C2")).await;
        hub.tick().await;
        let first = hub.started(&active).await;
        let stale = hub.row(&cancelled);
        assert_eq!(stale.wait_reason.as_deref(), Some(AWAITING_DISPATCH_START));
        assert_eq!(stale.attempts, 0);
        hub.state.store.set_room_paused("R", true).unwrap();
        let stopped = hub.state.store.cancel_delivery(&stale.id).unwrap().unwrap();
        assert_eq!(stopped.status, DeliveryStatus::Cancelled);
        hub.state
            .store
            .stop_request(&active.message_id)
            .unwrap()
            .unwrap();
        assert_eq!(hub.row(&active).status, DeliveryStatus::Dispatched);
        assert_eq!(hub.row(&held).status, DeliveryStatus::WaitingIdle);
        assert!(
            hub.state
                .store
                .start_reserved_deliveries(&[stale])
                .unwrap()
                .is_none()
        );
        if fail {
            first
                .release
                .send(Err(FlockError::Internal("runtime rejected work".into())))
                .unwrap();
        } else {
            first.release.send(Ok(None)).unwrap();
        }
        let other_call = hub.started(&other).await;
        let final_row = hub.row(&active);
        assert_eq!(
            final_row.status,
            if fail {
                DeliveryStatus::Failed
            } else {
                DeliveryStatus::Delivered
            }
        );
        assert_eq!(final_row.attempts, 1);
        assert!(final_row.next_retry_at.is_none());
        assert_eq!(final_row.last_error.is_some(), fail);
        hub.state.store.set_room_paused("R", false).unwrap();
        hub.tick().await;
        hub.no_start();
        other_call.release.send(Ok(None)).unwrap();
        hub.until(&other, DeliveryStatus::Delivered).await;
        hub.tick().await;
        let resumed = hub.started(&held).await;
        resumed.release.send(Ok(None)).unwrap();
        hub.until(&held, DeliveryStatus::Delivered).await;
        hub.tick().await;
        assert_eq!(hub.row(&cancelled), stopped);
        assert_eq!(hub.row(&active), final_row);
        hub.no_start();
    }
}

#[tokio::test]
async fn t04_native_id_discovered_after_new_blocks_same_session_until_receipt() {
    let dir = tempfile::tempdir().unwrap();
    let mut hub = Hub::seed(dir.path(), 0);
    let new = SessionStrategy::New {
        title: None,
        cwd: Some(dir.path().join("R").to_str().unwrap().into()),
    };
    let first = hub.work("R", "new", new).await;
    hub.tick().await;
    let running = hub.started(&first).await;
    assert!(running.input.is_new_session);
    let row = hub.row(&first);
    // Simulate the adapter discovery callback while its dispatch is suspended.
    let bound = DeliveryRecord {
        target_session: Some("discovered".into()),
        ..row.clone()
    };
    hub.state
        .store
        .update_delivery_if_current(&row, &bound, false)
        .unwrap()
        .unwrap();
    let next = hub.work("R", "same session", existing("discovered")).await;
    tokio::join!(hub.tick(), hub.tick());
    assert_eq!(hub.row(&next).attempts, 0);
    assert_eq!(hub.row(&next).status, DeliveryStatus::Queued);
    hub.no_start();
    running.release.send(Ok(None)).unwrap();
    let done = hub.until(&first, DeliveryStatus::Delivered).await;
    assert_eq!(done.target_session.as_deref(), Some("discovered"));
    hub.tick().await;
    let call = hub.started(&next).await;
    call.release.send(Ok(None)).unwrap();
    hub.until(&next, DeliveryStatus::Delivered).await;
    hub.no_start();
}

#[tokio::test]
async fn t09_unknown_execution_is_not_replayed_or_reported_as_cancelled() {
    let dir = tempfile::tempdir().unwrap();
    let mut hub = Hub::seed(dir.path(), 0);
    let d = hub.work("R", "unknown result", existing("C2")).await;
    hub.tick().await;
    let call = hub.started(&d).await;
    call.release
        .send(Err(FlockError::Internal(
            flock_core::antigravity::SIDECAR_DELIVERY_UNCERTAIN.into(),
        )))
        .unwrap();
    timeout(LIMIT, async {
        while hub.row(&d).wait_reason.is_none() {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    let unknown = hub.row(&d);
    assert_eq!(unknown.status, DeliveryStatus::Dispatched);
    assert_eq!(
        unknown.wait_reason.as_deref(),
        Some(DISPATCH_RESULT_UNKNOWN)
    );
    assert!(unknown.next_retry_at.is_none());
    assert!(unknown.delivered_at.is_none());
    hub.state
        .store
        .stop_request(&d.message_id)
        .unwrap()
        .unwrap();
    hub.state.store.recover_deliveries_on_boot().unwrap();
    hub.tick().await;
    assert_eq!(hub.row(&d), unknown);
    hub.no_start();
}

#[tokio::test]
async fn t09_remote_reservation_pauses_before_rpc_and_does_not_replay_lost_receipt() {
    use axum::{Json, Router, http::StatusCode, routing::post};
    use serde_json::Value;
    let dir = tempfile::tempdir().unwrap();
    let mut hub = Hub::seed(dir.path(), 0);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let (tx, mut wire) = mpsc::unbounded_channel();
    let app = Router::new().route(
        "/api/v1/federation/dispatch",
        post(move |Json(body): Json<Value>| {
            let tx = tx.clone();
            async move {
                let (release, done) = oneshot::channel::<()>();
                tx.send((body, release)).unwrap();
                done.await.unwrap();
                // The adapter may already have accepted the command, but
                // the response gateway cannot confirm a definitive result.
                StatusCode::BAD_GATEWAY
            }
        }),
    );
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let mut peer = hub.state.store.get_peer("worker").unwrap().unwrap();
    peer.endpoint = PeerEndpoint::Remote {
        url,
        auth_ref: None,
        remote_hub_id: None,
        remote_peer_id: Some("worker".into()),
        remote_harness_kind: Some(HarnessKind::ChatGpt),
    };
    hub.state.store.upsert_peer(&peer).unwrap();
    let first = hub.work("R", "remote first", existing("C2")).await;
    let second = hub.work("R", "remote second", existing("C2")).await;
    hub.tick().await;
    let (body, release) = timeout(LIMIT, wire.recv()).await.unwrap().unwrap();
    assert_eq!(body["origin_delivery_id"], first.id);
    assert_eq!(hub.row(&first).attempts, 1);
    assert_eq!(hub.row(&second).attempts, 0);
    assert_eq!(
        hub.row(&second).wait_reason.as_deref(),
        Some(AWAITING_DISPATCH_START)
    );
    hub.state.store.set_room_paused("R", true).unwrap();
    release.send(()).unwrap();
    timeout(LIMIT, async {
        while hub.row(&first).wait_reason.is_none() {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    let unknown = hub.row(&first);
    assert_eq!(unknown.status, DeliveryStatus::Dispatched);
    assert_eq!(
        unknown.wait_reason.as_deref(),
        Some(DISPATCH_RESULT_UNKNOWN)
    );
    assert!(unknown.next_retry_at.is_none());
    hub.tick().await;
    assert_eq!(hub.row(&second).status, DeliveryStatus::WaitingIdle);
    assert!(matches!(
        wire.try_recv(),
        Err(mpsc::error::TryRecvError::Empty)
    ));
    hub.state.store.set_room_paused("R", false).unwrap();
    hub.tick().await;
    let (body, release) = timeout(LIMIT, wire.recv()).await.unwrap().unwrap();
    assert_eq!(body["origin_delivery_id"], second.id);
    assert_eq!(hub.row(&second).attempts, 1);
    release.send(()).unwrap();
    timeout(LIMIT, async {
        while hub.row(&second).wait_reason.is_none() {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    hub.tick().await;
    assert_eq!(hub.row(&first), unknown);
    assert_eq!(
        hub.row(&second).wait_reason.as_deref(),
        Some(DISPATCH_RESULT_UNKNOWN)
    );
    assert!(matches!(
        wire.try_recv(),
        Err(mpsc::error::TryRecvError::Empty)
    ));
    hub.no_start();
    server.abort();
}
